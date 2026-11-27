use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 顧問先(事務所全体で共通のレジストリDBに保存)
#[derive(Serialize, Clone)]
pub struct Client {
    pub id: i64,
    pub name: String,
    /// "法人" または "個人"
    pub kind: String,
    /// 決算月(個人は12)
    pub fiscal_end_month: i64,
    /// 証憑(領収書・請求書など)の保存先フォルダ
    pub evidence_dir: String,
    /// 顧問先ID(資料の表紙のQRコードの番号)。空なら振り分けの対象にしない
    pub client_code: String,
    /// 使っている会計ソフト: "mf" / "ics" / "none"(Lumoraだけ)。空は未設定
    pub software: String,
    /// 仕訳を入力できる期間(会計期間)。両方空なら制限なし
    pub period_from: String,
    pub period_to: String,
}

impl Client {
    /// 日付が入力可能期間に入っているか確認する(期間が未設定なら常にOK)
    pub fn check_date(&self, date: &str) -> Result<(), String> {
        if self.period_from.is_empty() || self.period_to.is_empty() {
            return Ok(());
        }
        if date < self.period_from.as_str() || date > self.period_to.as_str() {
            return Err(format!(
                "{date} は会計期間({}〜{})の外です。期間は顧問先の「概要」タブで変更できます",
                self.period_from, self.period_to
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub struct NewClient {
    pub name: String,
    pub kind: String,
    pub fiscal_end_month: i64,
    pub evidence_dir: String,
    #[serde(default)]
    pub client_code: String,
    #[serde(default)]
    pub software: String,
    #[serde(default)]
    pub period_from: String,
    #[serde(default)]
    pub period_to: String,
}

pub struct Registry {
    conn: Connection,
}

fn valid_ymd(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && (1..=12).contains(&s[5..7].parse::<u32>().unwrap_or(0))
        && (1..=31).contains(&s[8..10].parse::<u32>().unwrap_or(0))
}

fn validate(c: &NewClient) -> Result<(), String> {
    let (name, kind, month, dir) = (&c.name, c.kind.as_str(), c.fiscal_end_month, &c.evidence_dir);
    let (pf, pt) = (c.period_from.trim(), c.period_to.trim());
    if pf.is_empty() != pt.is_empty() {
        return Err("会計期間は開始日と終了日の両方を入力してください".into());
    }
    if !pf.is_empty() {
        if !valid_ymd(pf) || !valid_ymd(pt) {
            return Err("会計期間の日付が不正です".into());
        }
        if pf > pt {
            return Err("会計期間の開始日は終了日より前にしてください".into());
        }
    }
    if !["", "mf", "ics", "none"].contains(&c.software.as_str()) {
        return Err("使用ソフトの指定が不正です".into());
    }
    let code = c.client_code.trim();
    if !code.is_empty() && !code.chars().all(|ch| ch.is_ascii_digit()) {
        return Err("顧問先IDは数字で入力してください(資料の表紙の番号)".into());
    }
    if name.trim().is_empty() {
        return Err("顧問先名を入力してください".into());
    }
    if kind != "法人" && kind != "個人" {
        return Err("区分は「法人」か「個人」を指定してください".into());
    }
    if !(1..=12).contains(&month) {
        return Err("決算月は1〜12で指定してください".into());
    }
    if dir.trim().is_empty() {
        return Err("証憑の保存先フォルダを指定してください".into());
    }
    Ok(())
}

impl Registry {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS clients (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                fiscal_end_month INTEGER NOT NULL,
                evidence_dir TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now','localtime')),
                period_from TEXT NOT NULL DEFAULT '',
                period_to TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );",
        )?;
        // 会計期間の列がない旧DBに追加
        let has: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('clients') WHERE name = 'period_from'",
            [],
            |r| r.get(0),
        )?;
        if has == 0 {
            conn.execute_batch(
                "ALTER TABLE clients ADD COLUMN period_from TEXT NOT NULL DEFAULT '';
                 ALTER TABLE clients ADD COLUMN period_to TEXT NOT NULL DEFAULT '';",
            )?;
        }
        // 顧問先IDの列がない旧DBに追加
        let has_code: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('clients') WHERE name = 'client_code'",
            [],
            |r| r.get(0),
        )?;
        if has_code == 0 {
            conn.execute_batch("ALTER TABLE clients ADD COLUMN client_code TEXT NOT NULL DEFAULT '';")?;
        }
        let has_sw: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('clients') WHERE name = 'software'",
            [],
            |r| r.get(0),
        )?;
        if has_sw == 0 {
            conn.execute_batch("ALTER TABLE clients ADD COLUMN software TEXT NOT NULL DEFAULT '';")?;
        }
        Ok(Self { conn })
    }

    pub fn get_setting(&self, key: &str) -> Option<String> {
        self.conn
            .query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0))
            .ok()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list(&self) -> rusqlite::Result<Vec<Client>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, kind, fiscal_end_month, evidence_dir, period_from, period_to, client_code, software FROM clients ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Client {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                fiscal_end_month: r.get(3)?,
                evidence_dir: r.get(4)?,
                period_from: r.get(5)?,
                period_to: r.get(6)?,
                client_code: r.get(7)?,
                software: r.get(8)?,
            })
        })?;
        rows.collect()
    }

    pub fn get(&self, id: i64) -> Result<Client, String> {
        self.list()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| "顧問先が見つかりません".to_string())
    }

    /// 顧問先IDが、ほかの顧問先とかぶっていないか(空は対象外)
    fn check_code_unique(&self, code: &str, except: Option<i64>) -> Result<(), String> {
        let code = code.trim().trim_start_matches('0');
        if code.is_empty() {
            return Ok(());
        }
        for c in self.list().map_err(|e| e.to_string())? {
            if Some(c.id) != except && c.client_code.trim().trim_start_matches('0') == code {
                return Err(format!("顧問先ID {code} は「{}」で使われています", c.name));
            }
        }
        Ok(())
    }

    pub fn add(&self, c: &NewClient) -> Result<i64, String> {
        validate(c)?;
        self.check_code_unique(&c.client_code, None)?;
        self.conn
            .execute(
                "INSERT INTO clients (name, kind, fiscal_end_month, evidence_dir, period_from, period_to, client_code, software) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![c.name.trim(), c.kind, c.fiscal_end_month, c.evidence_dir.trim(), c.period_from.trim(), c.period_to.trim(), c.client_code.trim(), c.software],
            )
            .map_err(|e| e.to_string())?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update(&self, id: i64, c: &NewClient) -> Result<(), String> {
        validate(c)?;
        self.check_code_unique(&c.client_code, Some(id))?;
        self.conn
            .execute(
                "UPDATE clients SET name=?1, kind=?2, fiscal_end_month=?3, evidence_dir=?4, period_from=?5, period_to=?6, client_code=?7, software=?8 WHERE id=?9",
                params![c.name.trim(), c.kind, c.fiscal_end_month, c.evidence_dir.trim(), c.period_from.trim(), c.period_to.trim(), c.client_code.trim(), c.software, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 顧問先を一覧から外す(顧問先のデータファイルは消さない)
    pub fn delete(&self, id: i64) -> Result<(), String> {
        self.conn.execute("DELETE FROM clients WHERE id = ?1", params![id]).map_err(|e| e.to_string())?;
        Ok(())
    }
}
