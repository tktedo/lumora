//! ICS(会計ソフト)との連携
//! - ICSの科目名称一覧CSV・仕訳CSVの取込(科目コード・枝番の対応づけ)
//! - 外部(Claudeなど)で作った仕訳のJSON取込
//! - 確定済みの仕訳を「db仕訳形式」の仕訳インポートCSVとして出力

use crate::db::{
    is_taxable_code, legacy_alias, suggest_tax, tax_included, transitional_pct, Account, Db, Entry, EntryLine,
    NewEntry, NewLine, SubAccount, TAX_CODES,
};
use crate::registry::Client;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// 諸口の科目コード・名称
const SHOKUCHI_CODE: i64 = 999;
const SHOKUCHI_NAME: &str = "諸　　　　　口";

/// 自動で確定させない確信度の下限(自動仕訳と同じ)
const REVIEW_THRESHOLD: f64 = 0.8;

/// db仕訳形式の仕訳インポートCSVの列(ICSの「仕訳インポート用フォーマット」と同じ)
const EXPORT_HEADER: &str = "\"日付\",\"決修\",\"伝票番号\",\"借方部門ｺｰﾄﾞ\",\"借方工事ｺｰﾄﾞ\",\"借方ｺｰﾄﾞ\",\"借方名称\",\"借方枝番\",\"借方枝番摘要\",\"借方枝番ｶﾅ\",\"貸方部門ｺｰﾄﾞ\",\"貸方工事ｺｰﾄﾞ\",\"貸方ｺｰﾄﾞ\",\"貸方名称\",\"貸方枝番\",\"貸方枝番摘要\",\"貸方枝番ｶﾅ\",\"金額\",\"摘要\",\"税区分\",\"対価\",\"仕入区分\",\"売上業種区分\",\"仕訳区分\",\"ﾀﾞﾐｰ1\",\"ﾀﾞﾐｰ2\",\"ﾀﾞﾐｰ3\",\"税額\",\"ﾀﾞﾐｰ5\",\"手形番号\",\"手形期日\",\"付箋番号\",\"付箋コメント\",\"免税事業者等\",\"インボイス登録番号\"";

// ---------- 文字コード・CSV ----------

/// UTF-8(BOM付き含む)でなければShift-JIS(CP932)として読む
pub fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::SHIFT_JIS.decode(bytes).0.into_owned(),
    }
}

/// 1行をCSVのフィールドに分ける(二重引用符に対応)
pub(crate) fn split_csv(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// 空白(全角含む)を除いた科目名。ICSの「消　耗　品　費」と「消耗品費」を同じものとして比べる
fn normalize(name: &str) -> String {
    name.chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}').collect()
}

// ---------- ICSの科目・枝番の取込 ----------

#[derive(Serialize)]
pub struct IcsAccount {
    pub code: i64,
    pub name: String,
}

#[derive(Serialize)]
pub struct IcsMapEntry {
    pub account_id: i64,
    pub ics_code: i64,
}

#[derive(Serialize)]
pub struct IcsInfo {
    pub company_code: String,
    pub company_name: String,
    pub accounts: Vec<IcsAccount>,
    pub map: Vec<IcsMapEntry>,
}

#[derive(Serialize)]
pub struct AccountImportResult {
    pub accounts: usize,
    pub auto_mapped: usize,
}

#[derive(Serialize)]
pub struct BranchImportResult {
    pub linked: usize,
    pub created: usize,
    pub skipped: Vec<String>,
}

/// ICSの「科目名称一覧」CSVから (入力コード, 科目名称) を取り出す。ページが変わるたびの見出し行は読み飛ばす
pub fn parse_ics_accounts(text: &str) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = Vec::new();
    for line in text.lines() {
        let c = split_csv(line);
        if c.len() < 4 {
            continue;
        }
        let (Ok(_seq), Ok(code)) = (c[0].trim().parse::<i64>(), c[1].trim().parse::<i64>()) else { continue };
        let name = c[3].trim_end().to_string();
        if code == SHOKUCHI_CODE || name.is_empty() || out.iter().any(|(k, _)| *k == code) {
            continue;
        }
        out.push((code, name));
    }
    out
}

/// ICSの仕訳CSV(どの形式でも可)から (科目コード, 枝番, 枝番摘要) の組を取り出す
pub fn parse_ics_branches(text: &str) -> Vec<(i64, i64, String)> {
    let mut set: BTreeSet<(i64, i64, String)> = BTreeSet::new();
    let mut idx: Option<[usize; 6]> = None;
    for line in text.lines() {
        let c = split_csv(line);
        if idx.is_none() {
            let find = |n: &str| c.iter().position(|h| h == n);
            if let (Some(a), Some(b), Some(d), Some(e), Some(f), Some(g)) = (
                find("借方ｺｰﾄﾞ"),
                find("借方枝番"),
                find("借方枝番摘要"),
                find("貸方ｺｰﾄﾞ"),
                find("貸方枝番"),
                find("貸方枝番摘要"),
            ) {
                idx = Some([a, b, d, e, f, g]);
            }
            continue;
        }
        let ix = idx.unwrap();
        for (code_i, br_i, name_i) in [(ix[0], ix[1], ix[2]), (ix[3], ix[4], ix[5])] {
            let (Some(code), Some(br), Some(name)) = (c.get(code_i), c.get(br_i), c.get(name_i)) else { continue };
            let (Ok(code), Ok(br)) = (code.trim().parse::<i64>(), br.trim().parse::<i64>()) else { continue };
            let name = name.trim().to_string();
            if code != SHOKUCHI_CODE && !name.is_empty() {
                set.insert((code, br, name));
            }
        }
    }
    set.into_iter().collect()
}

impl Db {
    fn ics_meta_get(&self, key: &str) -> rusqlite::Result<String> {
        Ok(self
            .conn
            .query_row("SELECT value FROM ics_meta WHERE key = ?1", params![key], |r| r.get(0))
            .optional()?
            .unwrap_or_default())
    }

    pub fn ics_info(&self) -> rusqlite::Result<IcsInfo> {
        let mut stmt = self.conn.prepare("SELECT code, name FROM ics_accounts ORDER BY code")?;
        let accounts = stmt
            .query_map([], |r| Ok(IcsAccount { code: r.get(0)?, name: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt = self.conn.prepare("SELECT account_id, ics_code FROM ics_account_map")?;
        let map = stmt
            .query_map([], |r| Ok(IcsMapEntry { account_id: r.get(0)?, ics_code: r.get(1)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(IcsInfo {
            company_code: self.ics_meta_get("company_code")?,
            company_name: self.ics_meta_get("company_name")?,
            accounts,
            map,
        })
    }

    pub fn save_ics_meta(&self, company_code: &str, company_name: &str) -> Result<(), String> {
        let code = company_code.trim();
        if !code.is_empty() && !code.chars().all(|c| c.is_ascii_digit()) {
            return Err("会社コードは数字で入力してください".into());
        }
        for (k, v) in [("company_code", code), ("company_name", company_name.trim())] {
            self.conn
                .execute(
                    "INSERT INTO ics_meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![k, v],
                )
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn set_ics_map(&self, account_id: i64, ics_code: Option<i64>) -> Result<(), String> {
        let r = match ics_code {
            Some(code) => self.conn.execute(
                "INSERT INTO ics_account_map (account_id, ics_code) VALUES (?1, ?2)
                 ON CONFLICT(account_id) DO UPDATE SET ics_code = excluded.ics_code",
                params![account_id, code],
            ),
            None => self
                .conn
                .execute("DELETE FROM ics_account_map WHERE account_id = ?1", params![account_id]),
        };
        r.map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn set_sub_ics_branch(&self, sub_id: i64, branch: Option<i64>) -> Result<(), String> {
        if let Some(b) = branch {
            if !(1..=9999).contains(&b) {
                return Err("枝番は1〜9999で入力してください".into());
            }
        }
        self.conn
            .execute("UPDATE sub_accounts SET ics_branch = ?2 WHERE id = ?1", params![sub_id, branch])
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// ICSの科目一覧を入れ替え、名称が一致する科目は自動で対応づける(すでにある対応は変えない)
    pub fn import_ics_accounts(&self, list: &[(i64, String)]) -> Result<AccountImportResult, String> {
        let s = |e: rusqlite::Error| e.to_string();
        self.conn.execute_batch("BEGIN").map_err(s)?;
        let r = (|| -> rusqlite::Result<usize> {
            self.conn.execute("DELETE FROM ics_accounts", [])?;
            for (code, name) in list {
                self.conn
                    .execute("INSERT INTO ics_accounts (code, name) VALUES (?1, ?2)", params![code, name])?;
            }
            // 一覧から消えたコードへの対応は外す
            self.conn.execute(
                "DELETE FROM ics_account_map WHERE ics_code NOT IN (SELECT code FROM ics_accounts)",
                [],
            )?;
            let by_name: HashMap<String, i64> = list
                .iter()
                .map(|(code, name)| (legacy_alias(&normalize(name)).to_string(), *code))
                .collect();
            let mapped: BTreeSet<i64> = {
                let mut stmt = self.conn.prepare("SELECT account_id FROM ics_account_map")?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let mut n = 0;
            for a in self.accounts()? {
                if mapped.contains(&a.id) {
                    continue;
                }
                if let Some(code) = by_name.get(&normalize(&a.name)) {
                    self.conn.execute(
                        "INSERT INTO ics_account_map (account_id, ics_code) VALUES (?1, ?2)",
                        params![a.id, code],
                    )?;
                    n += 1;
                }
            }
            Ok(n)
        })();
        match r {
            Ok(n) => {
                self.conn.execute_batch("COMMIT").map_err(s)?;
                Ok(AccountImportResult { accounts: list.len(), auto_mapped: n })
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e.to_string())
            }
        }
    }

    /// ICSの科目コード → このアプリの科目(対応づけがあるもの。複数ならIDの小さい方)
    fn account_for_ics_code(&self, code: i64) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT account_id FROM ics_account_map WHERE ics_code = ?1 ORDER BY account_id LIMIT 1",
                params![code],
                |r| r.get(0),
            )
            .optional()
    }

    /// ICSの仕訳CSVに出てくる枝番(番号と名称)を、補助科目に取り込む
    pub fn import_ics_branches(&self, list: &[(i64, i64, String)]) -> Result<BranchImportResult, String> {
        let s = |e: rusqlite::Error| e.to_string();
        let mut res = BranchImportResult { linked: 0, created: 0, skipped: Vec::new() };
        for (code, branch, name) in list {
            let Some(account_id) = self.account_for_ics_code(*code).map_err(s)? else {
                let msg = format!("科目コード{code}は対応づけがないため枝番{branch}({name})を取り込めません");
                if !res.skipped.contains(&msg) {
                    res.skipped.push(msg);
                }
                continue;
            };
            // 同じ枝番番号がすでに別の補助科目に付いている場合は触らない
            let taken: Option<String> = self
                .conn
                .query_row(
                    "SELECT name FROM sub_accounts WHERE account_id = ?1 AND ics_branch = ?2",
                    params![account_id, branch],
                    |r| r.get(0),
                )
                .optional()
                .map_err(s)?;
            if let Some(n) = taken {
                if n != *name {
                    res.skipped.push(format!("枝番{branch}はすでに「{n}」に設定されています(ICS上は「{name}」)"));
                }
                continue;
            }
            match self.sub_by_name(account_id, name).map_err(s)? {
                Some(sub_id) => {
                    self.set_sub_ics_branch(sub_id, Some(*branch))?;
                    res.linked += 1;
                }
                None => {
                    self.conn
                        .execute(
                            "INSERT INTO sub_accounts (account_id, name, ics_branch) VALUES (?1, ?2, ?3)",
                            params![account_id, name, branch],
                        )
                        .map_err(s)?;
                    res.created += 1;
                }
            }
        }
        Ok(res)
    }
}

// ---------- 外部で作った仕訳(JSON)の取込 ----------

#[derive(Deserialize)]
struct ImpSide {
    account: String,
    #[serde(default)]
    sub: String,
}

#[derive(Deserialize)]
struct ImpLine {
    side: String,
    account: String,
    #[serde(default)]
    sub: String,
    amount: i64,
    #[serde(default)]
    tax_code: Option<String>,
    #[serde(default)]
    tax_rate: Option<i64>,
    #[serde(default)]
    invoice_status: Option<String>,
}

#[derive(Deserialize)]
struct ImpEntry {
    date: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    debit: Option<ImpSide>,
    #[serde(default)]
    credit: Option<ImpSide>,
    #[serde(default)]
    amount: Option<i64>,
    #[serde(default)]
    lines: Vec<ImpLine>,
    #[serde(default)]
    tax_code: Option<String>,
    #[serde(default)]
    tax_rate: Option<i64>,
    #[serde(default)]
    invoice_status: Option<String>,
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default)]
    needs_review: Option<bool>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    evidence_file: Option<String>,
}

#[derive(Serialize, Default)]
pub struct ImportResult {
    pub imported: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// 科目名からこのアプリの科目を探す(アプリの科目名 → 空白を除いた比較 → ICSの科目名)
fn resolve_account(db: &Db, accounts: &[Account], ics: &IcsInfo, name: &str) -> Result<Account, String> {
    let name = name.trim();
    if let Some(a) = accounts.iter().find(|a| a.name == name) {
        return Ok(a.clone());
    }
    let key = legacy_alias(&normalize(name)).to_string();
    if let Some(a) = accounts.iter().find(|a| normalize(&a.name) == key) {
        return Ok(a.clone());
    }
    if let Some(ia) = ics.accounts.iter().find(|a| normalize(&a.name) == normalize(name)) {
        if let Some(id) = db.account_for_ics_code(ia.code).map_err(|e| e.to_string())? {
            if let Some(a) = accounts.iter().find(|a| a.id == id) {
                return Ok(a.clone());
            }
        }
    }
    Err(format!("科目「{name}」が見つかりません"))
}

fn resolve_sub(db: &Db, account_id: i64, sub: &str) -> Result<Option<i64>, String> {
    let sub = sub.trim();
    if sub.is_empty() {
        return Ok(None);
    }
    if let Some(id) = db.sub_by_name(account_id, sub).map_err(|e| e.to_string())? {
        return Ok(Some(id));
    }
    db.add_sub_account(account_id, sub).map(Some)
}

/// 証憑フォルダの下からファイル名が一致するファイルを探す
fn find_file(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    if depth > 6 {
        return None;
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(f) = find_file(&p, name, depth + 1) {
                return Some(f);
            }
        } else if p.file_name().map(|n| n.to_string_lossy() == name).unwrap_or(false) {
            return Some(p);
        }
    }
    None
}

fn norm_tax(code: Option<&str>) -> Result<Option<String>, String> {
    match code {
        None | Some("") => Ok(None),
        Some(c) if TAX_CODES.contains(&c) => Ok(Some(c.to_string())),
        Some(c) => Err(format!("税区分「{c}」が不正です")),
    }
}

fn build_entry(db: &Db, accounts: &[Account], ics: &IcsInfo, e: &ImpEntry) -> Result<NewEntry, String> {
    let desc = if e.description.trim().is_empty() { "(摘要なし)" } else { e.description.trim() };
    if !e.lines.is_empty() {
        let mut lines = Vec::new();
        for l in &e.lines {
            let acc = resolve_account(db, accounts, ics, &l.account)?;
            let sub_id = resolve_sub(db, acc.id, &l.sub)?;
            let code = norm_tax(l.tax_code.as_deref())?.unwrap_or_else(|| "out_of_scope".into());
            let taxable = is_taxable_code(&code);
            lines.push(NewLine {
                side: l.side.clone(),
                account_id: acc.id,
                sub_id,
                amount: l.amount,
                tax_rate: if taxable { l.tax_rate.unwrap_or(acc.default_tax_rate).max(8) } else { 0 },
                tax_code: code,
                tax_amount: None,
                invoice_status: l.invoice_status.clone().filter(|v| !v.is_empty()),
            });
        }
        return Ok(NewEntry { date: e.date.trim().to_string(), description: desc.to_string(), lines });
    }
    let (Some(d), Some(c), Some(amount)) = (&e.debit, &e.credit, e.amount) else {
        return Err("借方(debit)・貸方(credit)・金額(amount)、または明細(lines)が必要です".into());
    };
    let da = resolve_account(db, accounts, ics, &d.account)?;
    let ca = resolve_account(db, accounts, ics, &c.account)?;
    let (ds, cs) = (resolve_sub(db, da.id, &d.sub)?, resolve_sub(db, ca.id, &c.sub)?);
    let (sug_code, sug_rate) = suggest_tax(&da, &ca);
    let code = norm_tax(e.tax_code.as_deref())?.unwrap_or(sug_code);
    let rate = if is_taxable_code(&code) {
        match e.tax_rate {
            Some(r @ (8 | 10)) => r,
            _ if matches!(sug_rate, 8 | 10) => sug_rate,
            _ => 10,
        }
    } else {
        0
    };
    let invoice = e
        .invoice_status
        .as_deref()
        .filter(|v| matches!(*v, "registered" | "unregistered") && matches!(code.as_str(), "taxable_purchase" | "purchase_return"));
    Ok(NewEntry::simple(
        e.date.trim(),
        desc,
        (da.id, ds),
        (ca.id, cs),
        amount,
        &code,
        rate,
        None,
        invoice,
    ))
}

/// Claudeなどで作った仕訳(JSON配列)を取り込む。取り込んだ仕訳は未確定で、確認画面に出る
pub fn import_entries(db: &Db, client: &Client, json: &str) -> Result<ImportResult, String> {
    let json = json.trim_start_matches('\u{feff}');
    let items: Vec<ImpEntry> = match serde_json::from_str::<serde_json::Value>(json) {
        Ok(serde_json::Value::Array(_)) => serde_json::from_str(json).map_err(|e| format!("JSONの形式が不正です: {e}"))?,
        Ok(v) if v.get("entries").map(|x| x.is_array()).unwrap_or(false) => {
            serde_json::from_value(v["entries"].clone()).map_err(|e| format!("JSONの形式が不正です: {e}"))?
        }
        Ok(_) => return Err("JSONは仕訳の配列(または {\"entries\": [...]})にしてください".into()),
        Err(e) => return Err(format!("JSONを読み込めません: {e}")),
    };
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let ics = db.ics_info().map_err(|e| e.to_string())?;
    let mut res = ImportResult::default();
    for (i, e) in items.iter().enumerate() {
        let label = format!("{}件目({} {})", i + 1, e.date, e.description);
        let result = (|| -> Result<bool, String> {
            client.check_date(e.date.trim())?;
            // 証憑との関連づけ。すでに仕訳が付いている証憑なら二重に取り込まない
            let mut evidence_id: Option<i64> = None;
            if let Some(file) = e.evidence_file.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
                match db.find_evidence(file).map_err(|e| e.to_string())? {
                    Some((_, Some(_))) => return Ok(false),
                    Some((id, None)) => evidence_id = Some(id),
                    None => {
                        let found = if Path::new(file).is_file() {
                            Some(PathBuf::from(file))
                        } else {
                            let name = Path::new(file).file_name().map(|n| n.to_string_lossy().to_string());
                            name.and_then(|n| find_file(Path::new(&client.evidence_dir), &n, 0))
                        };
                        let found = found.ok_or_else(|| format!("証憑ファイル「{file}」が見つかりません"))?;
                        let path = found.to_string_lossy().to_string();
                        let name = found.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        db.insert_evidence(&path, &name).map_err(|e| e.to_string())?;
                        evidence_id = db.evidence_id_by_path(&path).map_err(|e| e.to_string())?;
                    }
                }
            }
            let entry = build_entry(db, &accounts, &ics, e)?;
            let review = e.needs_review.unwrap_or(false) || e.confidence.map(|c| c < REVIEW_THRESHOLD).unwrap_or(false);
            let entry_id = db.add_entry(&entry, "evidence", evidence_id, review, e.confidence, e.note.as_deref())?;
            if let Some(id) = evidence_id {
                db.set_evidence_status(id, "done", None, None, Some(entry_id)).map_err(|e| e.to_string())?;
            }
            Ok(true)
        })();
        match result {
            Ok(true) => res.imported += 1,
            Ok(false) => res.skipped += 1,
            Err(msg) => res.errors.push(format!("{label}: {msg}")),
        }
    }
    Ok(res)
}

// ---------- ICSへのエクスポート(db仕訳形式) ----------

#[derive(Serialize, Default, Debug)]
pub struct ExportResult {
    pub entries: usize,
    pub rows: usize,
    pub warnings: Vec<String>,
}

/// 西暦の日付(YYYY-MM-DD)をICSの和暦表記(R8.3.1)にする
fn wareki(date: &str) -> Option<(char, i64, i64, i64)> {
    let y: i64 = date.get(0..4)?.parse().ok()?;
    let m: i64 = date.get(5..7)?.parse().ok()?;
    let d: i64 = date.get(8..10)?.parse().ok()?;
    let (era, year) = if date >= "2019-05-01" {
        ('R', y - 2018)
    } else if date >= "1989-01-08" {
        ('H', y - 1988)
    } else {
        ('S', y - 1925)
    };
    Some((era, year, m, d))
}

fn wareki_str(date: &str) -> String {
    wareki(date).map(|(e, y, m, d)| format!("{e}{y}.{m}.{d}")).unwrap_or_else(|| date.to_string())
}

/// 見出しの期間表記「自  8年 3月 1日」
fn period_str(date: &str) -> String {
    wareki(date).map(|(_, y, m, d)| format!("{y:>2}年{m:>2}月{d:>2}日")).unwrap_or_default()
}

fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Shift-JISに変換できない文字を全角の？に置き換える
pub(crate) fn sjis_safe(s: &str, warnings: &mut Vec<String>) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let mut buf = [0u8; 4];
        if encoding_rs::SHIFT_JIS.encode(c.encode_utf8(&mut buf)).2 {
            let msg = format!("Shift-JISに変換できない文字「{c}」を「？」に置き換えました");
            if !warnings.contains(&msg) {
                warnings.push(msg);
            }
            out.push('？');
        } else if c != '\r' && c != '\n' {
            out.push(c);
        } else {
            out.push(' ');
        }
    }
    out
}

/// ICSの税区分コード。税率はマスターの設定(日付と科目で決まる)に任せる11を基本にする
fn ics_tax_code(line: Option<&EntryLine>, date: &str, pl_involved: bool) -> String {
    let Some(l) = line else {
        // 税区分なし: 損益科目が絡むときは「不課税」を明示する(貸借のみの振替は基本設定に任せる)
        return if pl_involved { "4".into() } else { String::new() };
    };
    match l.tax_code.as_str() {
        "nontax_sale" | "nontax_purchase" => "2".into(),
        "out_of_scope" => if pl_involved { "4".into() } else { String::new() },
        _ => match l.tax_rate {
            8 => if date >= "2019-10-01" { "305".into() } else { "215".into() },
            _ => "11".into(),
        },
    }
}

/// 免税事業者等(インボイス未登録の仕入れ)の区分。経過措置の割合ごとのコード
/// 101=80% / 102=50% / 103=70%(ICSの出力例で確認)。30%のコードは未確認のため日付からの自動判定(1)にする
fn ics_exempt_code(line: Option<&EntryLine>, date: &str, setting: &crate::db::TaxSetting) -> String {
    let Some(l) = line else { return String::new() };
    if l.tax_code != "taxable_purchase" || l.invoice_status.as_deref() != Some("unregistered") {
        return String::new();
    }
    if setting.status != "taxable" || setting.calc != "standard" {
        return String::new();
    }
    if setting.small_amount_rule && l.amount < 10_000 {
        return String::new();
    }
    match transitional_pct(date) {
        100 => String::new(),
        80 => "101".into(),
        70 => "103".into(),
        50 => "102".into(),
        _ => "1".into(),
    }
}

/// 枝番の番号と枝番摘要の列
fn branch_cols(b: &Option<(i64, &str)>, warnings: &mut Vec<String>) -> (String, String) {
    match b {
        Some((n, name)) => (n.to_string(), q(&sjis_safe(name, warnings))),
        None => (String::new(), String::new()),
    }
}

struct Side<'a> {
    code: i64,
    name: &'a str,
    branch: Option<(i64, &'a str)>,
}

pub fn build_export(
    db: &Db,
    client: &Client,
    from: &str,
    to: &str,
) -> Result<(Vec<u8>, ExportResult), String> {
    let info = db.ics_info().map_err(|e| e.to_string())?;
    if info.company_code.is_empty() {
        return Err("ICSの会社コードが未設定です。「ICS連携」タブで設定してください".into());
    }
    let accounts: HashMap<i64, Account> =
        db.accounts().map_err(|e| e.to_string())?.into_iter().map(|a| (a.id, a)).collect();
    let subs: HashMap<i64, SubAccount> =
        db.sub_accounts().map_err(|e| e.to_string())?.into_iter().map(|s| (s.id, s)).collect();
    let ics_names: HashMap<i64, &str> = info.accounts.iter().map(|a| (a.code, a.name.as_str())).collect();
    let map: HashMap<i64, i64> = info.map.iter().map(|m| (m.account_id, m.ics_code)).collect();

    let mut entries: Vec<Entry> = db
        .entries()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|e| e.confirmed && !e.source.starts_with("ics") && e.date.as_str() >= from && e.date.as_str() <= to)
        .collect();
    entries.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id)));
    if entries.is_empty() {
        return Err("出力できる確定済みの仕訳がありません(期間と確定状態を確認してください)".into());
    }

    let mut problems: BTreeSet<String> = BTreeSet::new();
    let mut result = ExportResult::default();
    // 行(借方側・貸方側・金額・税の行)
    let mut body: Vec<String> = Vec::new();

    let side_of = |l: &EntryLine, problems: &mut BTreeSet<String>| -> Option<Side<'_>> {
        let acc = accounts.get(&l.account_id)?;
        let Some(&code) = map.get(&l.account_id) else {
            problems.insert(format!("科目「{}」がICSの科目に対応づけされていません", acc.name));
            return None;
        };
        let name = ics_names.get(&code).copied().unwrap_or("");
        let branch = match l.sub_id {
            None => None,
            Some(sid) => {
                let sub = subs.get(&sid)?;
                match sub.ics_branch {
                    Some(b) => Some((b, sub.name.as_str())),
                    None => {
                        problems.insert(format!("補助科目「{} / {}」にICSの枝番が設定されていません", acc.name, sub.name));
                        None
                    }
                }
            }
        };
        Some(Side { code, name, branch })
    };

    for e in &entries {
        let setting = db
            .tax_setting_at(client.fiscal_end_month, &e.date)
            .map_err(|er| er.to_string())?;
        let debits: Vec<&EntryLine> = e.lines.iter().filter(|l| l.side == "debit").collect();
        let credits: Vec<&EntryLine> = e.lines.iter().filter(|l| l.side == "credit").collect();
        let compound = !(debits.len() == 1 && credits.len() == 1);
        let slip = if compound { e.id.to_string() } else { String::new() };
        let closing_flag = if e.closing { "1" } else { "0" };
        let desc: String = e.description.chars().take(40).collect();
        if e.description.chars().count() > 40 {
            result.warnings.push(format!("{} の摘要を40文字に切り詰めました", e.date));
        }

        // (借方, 貸方, 金額, 税区分を決める行) の組
        let mut pairs: Vec<(Option<Side<'_>>, Option<Side<'_>>, i64, Vec<&EntryLine>)> = Vec::new();
        if !compound {
            let taxed = e.lines.iter().find(|l| l.tax_code != "out_of_scope");
            pairs.push((
                side_of(debits[0], &mut problems),
                side_of(credits[0], &mut problems),
                debits[0].amount,
                taxed.into_iter().collect(),
            ));
        } else {
            let shokuchi = || Side { code: SHOKUCHI_CODE, name: SHOKUCHI_NAME, branch: None };
            for l in &debits {
                pairs.push((side_of(l, &mut problems), Some(shokuchi()), l.amount, vec![*l]));
            }
            for l in &credits {
                pairs.push((Some(shokuchi()), side_of(l, &mut problems), l.amount, vec![*l]));
            }
        }

        for (dr, cr, amount, taxed) in pairs {
            let (Some(dr), Some(cr)) = (dr, cr) else { continue };
            let tax_line = taxed.first().copied();
            let pl = |code: i64| {
                map.iter()
                    .find(|(_, c)| **c == code)
                    .and_then(|(id, _)| accounts.get(id))
                    .map(|a| a.report == "損益計算書")
                    .unwrap_or(false)
            };
            let pl_involved = pl(dr.code) || pl(cr.code);
            let tax_code = ics_tax_code(tax_line, &e.date, pl_involved);
            let exempt = ics_exempt_code(tax_line, &e.date, &setting);
            // 税額は、ICSの自動計算(税込金額から計算)と違うときだけ渡す
            let tax_amount = match tax_line {
                Some(l) if is_taxable_code(&l.tax_code) && l.tax_amount != tax_included(l.amount, l.tax_rate) => {
                    l.tax_amount.to_string()
                }
                _ => String::new(),
            };
            let mut w = Vec::new();
            let (dbn, dbm) = branch_cols(&dr.branch, &mut w);
            let (cbn, cbm) = branch_cols(&cr.branch, &mut w);
            let cols: Vec<String> = vec![
                wareki_str(&e.date),
                closing_flag.into(),
                slip.clone(),
                "\"\"".into(),
                "\"\"".into(),
                dr.code.to_string(),
                q(dr.name),
                dbn,
                dbm,
                String::new(),
                "\"\"".into(),
                "\"\"".into(),
                cr.code.to_string(),
                q(cr.name),
                cbn,
                cbm,
                String::new(),
                amount.to_string(),
                q(&sjis_safe(&desc, &mut w)),
                tax_code,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                tax_amount,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                exempt,
                String::new(),
            ];
            result.warnings.extend(w);
            body.push(cols.join(","));
        }
        result.entries += 1;
    }

    if !problems.is_empty() {
        let list: Vec<String> = problems.into_iter().take(30).collect();
        return Err(format!("ICSへ出力できません。次を設定してください:\n{}", list.join("\n")));
    }
    result.rows = body.len();
    result.warnings.sort();
    result.warnings.dedup();

    let name_line = format!("{:<28}", info.company_name);
    let mut out = String::new();
    out.push_str("\"法人\"\r\n\"db仕訳日記帳\"\r\n");
    out.push_str(&format!("{},{}\r\n", info.company_code, q(&sjis_safe(&name_line, &mut result.warnings))));
    out.push_str(&format!("\"自 {}\",\"至 {}\",\"月分\"\r\n", period_str(from), period_str(to)));
    out.push_str(EXPORT_HEADER);
    out.push_str("\r\n");
    for r in &body {
        out.push_str(r);
        out.push_str("\r\n");
    }
    let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(&out);
    Ok((bytes.into_owned(), result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wareki_conversion() {
        assert_eq!(wareki_str("2026-03-01"), "R8.3.1");
        assert_eq!(wareki_str("2019-04-30"), "H31.4.30");
        assert_eq!(period_str("2027-02-28"), " 9年 2月28日");
    }

    #[test]
    fn normalize_removes_fullwidth_spaces() {
        assert_eq!(normalize("消　耗　品　費"), "消耗品費");
        assert_eq!(normalize("現　　　　　金"), "現金");
    }

    #[test]
    fn parses_account_list_rows() {
        let text = "SEQ,入力コード,属性,科　目　名　称,５０音\n1,999,,諸　　　　　口,ｼｮｸﾁ\n3,101,,現　　　　　金,ｹﾞﾝｷﾝ\n2,,,未確定　科　目,ﾐｶｸﾃｲ\n";
        assert_eq!(parse_ics_accounts(text), vec![(101, "現　　　　　金".to_string())]);
    }

    #[test]
    fn parses_branches_from_journal_csv() {
        let text = "\"日付\",\"借方ｺｰﾄﾞ\",\"借方枝番\",\"借方枝番摘要\",\"貸方ｺｰﾄﾞ\",\"貸方枝番\",\"貸方枝番摘要\"\nR8.3.2,123,1,\"スクエア\",411,,\nR8.3.3,444,,,217,99,\"その他\"\n";
        let got = parse_ics_branches(text);
        assert_eq!(got, vec![(123, 1, "スクエア".to_string()), (217, 99, "その他".to_string())]);
    }

    #[test]
    fn exempt_code_follows_transitional_rate() {
        let setting = crate::db::TaxSetting {
            fiscal_year: 2027,
            status: "taxable".into(),
            method: "inclusive".into(),
            calc: "standard".into(),
            simplified_category: 0,
            invoice_registered: true,
            registration_number: String::new(),
            small_amount_rule: false,
        };
        let line = EntryLine {
            id: 1,
            side: "debit".into(),
            account_id: 1,
            account: String::new(),
            sub_id: None,
            sub: None,
            amount: 1_100_000,
            tax_code: "taxable_purchase".into(),
            tax_rate: 10,
            tax_amount: 100_000,
            invoice_status: Some("unregistered".into()),
        };
        assert_eq!(ics_exempt_code(Some(&line), "2026-09-30", &setting), "101");
        assert_eq!(ics_exempt_code(Some(&line), "2026-12-31", &setting), "103");
        assert_eq!(ics_exempt_code(Some(&line), "2029-01-01", &setting), "102");
    }
}

#[path = "ics_journal.rs"]
pub mod journal;
#[path = "ics_opening.rs"]
pub mod opening;

#[cfg(test)]
#[path = "ics_tests.rs"]
mod integration_tests;
