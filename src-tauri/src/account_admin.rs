//! 勘定科目・補助科目の設定(追加・名前や税区分の変更・使用の切り替え・削除)。
//! 仕訳で使っている科目は削除できない。プログラムが名前で探している科目は、名前の変更・削除ができない。

use crate::db::Db;
use rusqlite::params;

/// 消費税の集計・年度繰越・自動仕訳などが、名前で探している科目
pub const PROTECTED: [&str; 8] = ["仮払消費税", "仮受消費税", "未確定勘定", "繰越利益剰余金", "元入金", "事業主貸", "事業主借", "諸口"];

fn s(e: rusqlite::Error) -> String {
    e.to_string()
}

/// 税区分の種類(税率の付かないもの)
const TAX_KINDS_PLAIN: [&str; 7] = ["対象外", "対象外仕", "対象外売", "非売", "非仕", "非売-有証", "非仕-有証"];
/// 税区分の種類(税率が付くもの)
const TAX_KINDS_RATED: [&str; 5] = ["課売", "課仕", "課売-返還", "課仕-返還", "課売-貸倒"];
/// 選べる税率の表記(8%(軽)は軽減税率)
const TAX_RATES: [&str; 3] = ["10%", "8%(軽)", "8%"];

/// 税区分の文字(例: "課仕 8%(軽)")が、設定できる組み合わせか確認する
fn check_tax_class(tax_class: &str) -> Result<(), String> {
    let t = tax_class.trim();
    if TAX_KINDS_PLAIN.contains(&t) {
        return Ok(());
    }
    if let Some((kind, rate)) = t.split_once(' ') {
        if TAX_KINDS_RATED.contains(&kind) && TAX_RATES.contains(&rate) {
            return Ok(());
        }
    }
    Err(format!("税区分「{t}」は設定できません"))
}

/// インボイスの既定値: "" / "registered" / "unregistered"
fn check_invoice(v: &str) -> Result<(), String> {
    if matches!(v, "" | "registered" | "unregistered") {
        Ok(())
    } else {
        Err("インボイスの指定が正しくありません".into())
    }
}

/// 科目コードの振り始め(区分ごと): 資産100番台・負債200番台・純資産300番台・収益400番台・費用420番台
fn code_band(report: &str, category: &str) -> i64 {
    const ASSET: [&str; 10] = [
        "現金及び預金", "売上債権", "有価証券", "棚卸資産", "その他流動資産", "有形固定資産", "無形固定資産", "投資その他の資産", "繰延資産", "諸口",
    ];
    const EQUITY: [&str; 11] = [
        "資本金", "資本準備金", "その他資本剰余金", "利益準備金", "積立金等", "評価・換算差額等", "新株予約権", "新株式申込証拠金", "自己株式",
        "自己株式申込証拠金", "繰越利益剰余金",
    ];
    if report == "貸借対照表" {
        if ASSET.contains(&category) {
            100
        } else if EQUITY.contains(&category) {
            300
        } else {
            200
        }
    } else if ["売上高", "営業外収益", "特別利益"].contains(&category) {
        400
    } else {
        420
    }
}

impl Db {
    fn account_name(&self, id: i64) -> Result<String, String> {
        self.conn
            .query_row("SELECT name FROM accounts WHERE id = ?1", params![id], |r| r.get(0))
            .map_err(|_| "勘定科目が見つかりません".to_string())
    }

    /// 勘定科目を使っている仕訳の明細の数
    fn account_usage(&self, id: i64) -> Result<i64, String> {
        let lines: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM entry_lines WHERE account_id = ?1", params![id], |r| r.get(0))
            .map_err(s)?;
        let old: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE debit_account_id = ?1 OR credit_account_id = ?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(s)?;
        Ok(lines.max(old))
    }

    /// ICSの基本の科目コード(標準の科目表のコード)。名前 → コード
    fn standard_codes() -> std::collections::HashMap<String, String> {
        crate::db::MASTER_ACCOUNTS
            .lines()
            .skip(1)
            .filter_map(|l| {
                let c: Vec<&str> = l.split('\t').collect();
                (c.len() >= 6 && !c[5].trim().is_empty()).then(|| (c[3].to_string(), c[5].trim().to_string()))
            })
            .collect()
    }

    /// 標準の科目に、ICSの基本の科目コードを振る(1回だけ)。そのコードを別の科目が使っていたら、その科目は振り直す。
    /// 以前、並び順の連番で振っていたコードは、これで標準のコードに置き換わる
    pub fn apply_standard_codes(&self) -> rusqlite::Result<()> {
        if self.get_meta("codes_std_v1")?.is_some() {
            return Ok(());
        }
        for (name, std) in Self::standard_codes() {
            let me: Option<(i64, String)> = self
                .conn
                .query_row("SELECT id, COALESCE(search_key, '') FROM accounts WHERE name = ?1", params![name], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok();
            let Some((id, code)) = me else { continue };
            if code == std {
                continue;
            }
            self.conn.execute("UPDATE accounts SET search_key = '' WHERE search_key = ?1 AND id <> ?2", params![std, id])?;
            self.conn.execute("UPDATE accounts SET search_key = ?2 WHERE id = ?1", params![id, std])?;
        }
        self.set_meta("codes_std_v1", "1")
    }

    /// ICSの科目コードを、その科目のコードにする(標準の科目は、基本のコードのまま。標準の科目が使っているコードは取らない)
    pub fn claim_ics_code(&self, account_id: i64, ics_code: i64) -> rusqlite::Result<()> {
        let std = Self::standard_codes();
        let name: String = self.conn.query_row("SELECT name FROM accounts WHERE id = ?1", params![account_id], |r| r.get(0))?;
        if std.contains_key(&name) {
            return Ok(());
        }
        let code = ics_code.to_string();
        let holder: Option<(i64, String)> = self
            .conn
            .query_row("SELECT id, name FROM accounts WHERE search_key = ?1 AND id <> ?2", params![code, account_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok();
        if let Some((hid, hname)) = holder {
            if std.get(&hname) == Some(&code) {
                return Ok(());
            }
            self.conn.execute("UPDATE accounts SET search_key = '' WHERE id = ?1", params![hid])?;
        }
        self.conn.execute("UPDATE accounts SET search_key = ?2 WHERE id = ?1", params![account_id, code])?;
        Ok(())
    }

    /// コードが空・重複している科目に、科目コードを振る(同じ分類の最大のコードの次から、空いている番号)。
    /// 標準の科目にコードがないもの、ICSなどの取込で作った科目(手本の科目と同じコードになる)を、重ならない番号にする
    pub fn ensure_account_codes(&self) -> rusqlite::Result<usize> {
        let mut stmt = self.conn.prepare("SELECT id, report, category, COALESCE(search_key, '') FROM accounts ORDER BY sort_order, id")?;
        let rows: Vec<(i64, String, String, String)> =
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
        // 残すコード(空・重複でないもの)。数字のコードは、並びの前後から番号を決めるのに使う
        let mut num: Vec<Option<i64>> = Vec::new();
        let mut todo = Vec::new();
        for (i, (_, _, _, key)) in rows.iter().enumerate() {
            let k = key.trim().to_string();
            if k.is_empty() || !used.insert(k.clone()) {
                todo.push(i);
                num.push(None);
            } else {
                num.push(k.parse::<i64>().ok());
            }
        }
        for &i in &todo {
            let (id, report, category, _) = &rows[i];
            // 並びで直前の科目のコードの次から、空いている番号(直前がなければ、区分の振り始め)
            let prev = (0..i).rev().find(|&j| rows[j].1 == *report && num[j].is_some()).and_then(|j| num[j]);
            let mut n = prev.unwrap_or(0).max(code_band(report, category)) + 1;
            while used.contains(&n.to_string()) {
                n += 1;
            }
            used.insert(n.to_string());
            num[i] = Some(n);
            self.conn.execute("UPDATE accounts SET search_key = ?2 WHERE id = ?1", params![id, n.to_string()])?;
        }
        Ok(todo.len())
    }

    fn check_name(&self, name: &str, except: Option<i64>) -> Result<String, String> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("科目名を入力してください".into());
        }
        let dup: Option<i64> = self
            .conn
            .query_row("SELECT id FROM accounts WHERE name = ?1", params![name], |r| r.get(0))
            .ok();
        if dup.is_some() && dup != except {
            return Err(format!("「{name}」という科目がすでにあります"));
        }
        Ok(name)
    }

    /// 勘定科目を追加する。区分・決算書科目は指定されたグループのもの。並びは、同じ分類の最後
    pub fn add_account(&self, report: &str, category: &str, statement_item: &str, name: &str, tax_class: &str) -> Result<i64, String> {
        let name = self.check_name(name, None)?;
        let last: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(sort_order) FROM accounts WHERE report = ?1 AND category = ?2",
                params![report, category],
                |r| r.get(0),
            )
            .map_err(s)?;
        let last = last.ok_or("分類が見つかりません")?;
        self.conn.execute("UPDATE accounts SET sort_order = sort_order + 1 WHERE sort_order > ?1", params![last]).map_err(s)?;
        self.conn
            .execute(
                "INSERT INTO accounts (name, report, category, statement_item, tax_class, search_key, sort_order)
                 VALUES (?1, ?2, ?3, ?4, ?5, '', ?6)",
                params![name, report, category, statement_item, tax_class, last + 1],
            )
            .map_err(s)?;
        let id = self.conn.last_insert_rowid();
        self.ensure_account_codes().map_err(s)?;
        Ok(id)
    }

    /// 勘定科目の名前・税区分・検索キー・使用の有無を更新する
    pub fn update_account(&self, id: i64, name: &str, tax_class: &str, search_key: &str, enabled: bool, default_invoice: &str) -> Result<(), String> {
        check_invoice(default_invoice)?;
        let old = self.account_name(id)?;
        check_tax_class(tax_class)?;
        let name = self.check_name(name, Some(id))?;
        if name != old && PROTECTED.contains(&old.as_str()) {
            return Err(format!("「{old}」は、消費税の集計や年度繰越で使うため、名前を変えられません"));
        }
        let code = search_key.trim();
        if code.is_empty() {
            return Err("科目コードを入力してください".into());
        }
        let dup: Option<String> = self
            .conn
            .query_row("SELECT name FROM accounts WHERE search_key = ?1 AND id <> ?2", params![code, id], |r| r.get(0))
            .ok();
        if let Some(other) = dup {
            return Err(format!("科目コード「{code}」は、「{other}」で使っています"));
        }
        self.conn
            .execute(
                "UPDATE accounts SET name = ?2, tax_class = ?3, search_key = ?4, enabled = ?5, default_invoice = ?6 WHERE id = ?1",
                params![id, name, tax_class.trim(), search_key.trim(), enabled as i64, default_invoice],
            )
            .map_err(s)?;
        Ok(())
    }

    /// 勘定科目を削除する(仕訳で使っている科目・名前で探している科目は削除できない)。補助科目も一緒に消える
    pub fn delete_account(&self, id: i64) -> Result<(), String> {
        let name = self.account_name(id)?;
        if PROTECTED.contains(&name.as_str()) {
            return Err(format!("「{name}」は、消費税の集計や年度繰越で使うため、削除できません。使わないときは「使用」のチェックを外してください"));
        }
        let n = self.account_usage(id)?;
        if n > 0 {
            return Err(format!("「{name}」は{n}件の仕訳で使っているため、削除できません。使わないときは「使用」のチェックを外してください"));
        }
        let prior: i64 = self.conn.query_row("SELECT COUNT(*) FROM prior_pl WHERE account_id = ?1", params![id], |r| r.get(0)).map_err(s)?;
        if prior > 0 {
            return Err(format!("「{name}」は、前期比較用に取り込んだ集計で使っているため、削除できません"));
        }
        self.conn.execute("DELETE FROM sub_accounts WHERE account_id = ?1", params![id]).map_err(s)?;
        self.conn.execute("DELETE FROM ics_account_map WHERE account_id = ?1", params![id]).map_err(s)?;
        self.conn.execute("DELETE FROM accounts WHERE id = ?1", params![id]).map_err(s)?;
        Ok(())
    }

    /// 補助科目の名前・検索キーを更新する
    pub fn update_sub_account(&self, id: i64, name: &str, search_key: &str, default_invoice: &str) -> Result<(), String> {
        check_invoice(default_invoice)?;
        let name = name.trim();
        if name.is_empty() {
            return Err("補助科目名を入力してください".into());
        }
        let account_id: i64 = self
            .conn
            .query_row("SELECT account_id FROM sub_accounts WHERE id = ?1", params![id], |r| r.get(0))
            .map_err(|_| "補助科目が見つかりません".to_string())?;
        if let Some(other) = self.sub_by_name(account_id, name).map_err(s)? {
            if other != id {
                return Err("同じ名前の補助科目がすでにあります".into());
            }
        }
        self.conn
            .execute(
                "UPDATE sub_accounts SET name = ?2, search_key = ?3, default_invoice = ?4 WHERE id = ?1",
                params![id, name, search_key.trim(), default_invoice],
            )
            .map_err(s)?;
        Ok(())
    }

    /// 補助科目を削除する(仕訳で使っているときは削除できない)
    pub fn delete_sub_account(&self, id: i64) -> Result<(), String> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM entry_lines WHERE sub_id = ?1", params![id], |r| r.get(0))
            .map_err(s)?;
        let old: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE debit_sub_id = ?1 OR credit_sub_id = ?1",
                params![id],
                |r| r.get(0),
            )
            .map_err(s)?;
        if n.max(old) > 0 {
            return Err(format!("この補助科目は{}件の仕訳で使っているため、削除できません", n.max(old)));
        }
        self.conn.execute("DELETE FROM sub_accounts WHERE id = ?1", params![id]).map_err(s)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{NewEntry, NewLine};

    fn temp_db(tag: &str) -> Db {
        let p = std::env::temp_dir().join(format!("lumora_acct_{tag}_{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&p);
        Db::open(&p).unwrap()
    }

    #[test]
    fn add_rename_disable_and_delete() {
        let db = temp_db("admin");
        let before = db.accounts().unwrap().len();
        let id = db.add_account("貸借対照表", "現金及び預金", "現金及び預金", " 手許現金 ", "対象外").unwrap();
        let a = db.accounts().unwrap().into_iter().find(|a| a.id == id).unwrap();
        assert_eq!((a.name.as_str(), a.enabled), ("手許現金", true));
        // 同じ分類の、最後の科目の次に入る
        let cat: Vec<_> = db.accounts().unwrap().into_iter().filter(|a| a.category == "現金及び預金").collect();
        assert_eq!(cat.last().unwrap().id, id);
        assert!(db.add_account("貸借対照表", "現金及び預金", "現金及び預金", "現金", "対象外").is_err());
        // 追加した科目には、重ならない科目コードが振られる。すべての科目にコードがあり、重複しない
        let all = db.accounts().unwrap();
        assert!(all.iter().all(|a| !a.search_key.is_empty()));
        let uniq: std::collections::HashSet<_> = all.iter().map(|a| a.search_key.clone()).collect();
        assert_eq!(uniq.len(), all.len());
        assert_eq!(a.search_key, "108"); // 同じ分類の、直前の科目(107)の次

        assert!(db.update_account(id, "手元現金", "対象外", "101", false, "").is_err()); // 現金と重複
        assert!(db.update_account(id, "手元現金", "対象外", "", false, "").is_err());
        // 税区分と税率(軽減8%など)
        assert!(db.update_account(id, "手元現金", "課仕 9%", "9", false, "").is_err());
        assert!(db.update_account(id, "手元現金", "対象外 10%", "9", false, "").is_err());
        let purchase = db.account_by_name("仕入高").unwrap().unwrap();
        db.update_account(purchase.id, &purchase.name, "課仕 8%(軽)", &purchase.search_key, true, "").unwrap();
        let p = db.account_by_name("仕入高").unwrap().unwrap();
        assert_eq!((p.default_tax_code.as_str(), p.default_tax_rate), ("taxable_purchase", 8));
        db.update_account(id, "手元現金", "対象外", "9", false, "").unwrap();
        let a = db.accounts().unwrap().into_iter().find(|a| a.id == id).unwrap();
        assert_eq!((a.name.as_str(), a.search_key.as_str(), a.enabled), ("手元現金", "9", false));
        // 名前で探している科目は、名前を変えられない・消せない
        let tax = db.account_by_name("仮払消費税").unwrap().unwrap().id;
        assert!(db.update_account(tax, "仮払税", "対象外", "", true, "").is_err());
        assert!(db.delete_account(tax).is_err());

        // ICSの基本の科目コード(標準の科目表のコード)
        let code = |n: &str| db.account_by_name(n).unwrap().unwrap().search_key;
        assert_eq!((code("受取手形").as_str(), code("普通預金").as_str(), code("繰越利益剰余金").as_str()), ("121", "105", "335"));
        // ICSの科目コードは、ICSで作った(標準でない)科目のコードになる。標準の科目が使っているコードは取らない
        let tpl = db.account_by_name("普通預金").unwrap().unwrap().id;
        let items = vec![
            crate::ics::journal::NewIcsAccount { code: 106, name: "普通預金２".into(), template_id: tpl },
            crate::ics::journal::NewIcsAccount { code: 105, name: "ゆうちょ銀行".into(), template_id: tpl },
        ];
        db.add_ics_accounts(&items).unwrap();
        assert_eq!((code("普通預金２").as_str(), code("普通預金").as_str()), ("106", "105"));
        assert_ne!(code("ゆうちょ銀行"), "105");
        let all = db.accounts().unwrap();
        let uniq: std::collections::HashSet<_> = all.iter().map(|a| a.search_key.clone()).collect();
        assert_eq!(uniq.len(), all.len());

        // 補助科目
        let sub = db.add_sub_account(id, "レジ").unwrap();
        db.update_sub_account(sub, "レジ2", "1", "").unwrap();
        assert!(db.add_sub_account(id, "予備").is_ok());
        assert!(db.update_sub_account(sub, "予備", "", "").is_err());

        // 仕訳で使っている科目・補助科目は削除できない
        let sales = db.account_by_name("売上高").unwrap().unwrap().id;
        let line = |side: &str, account_id: i64, sub_id: Option<i64>| NewLine {
            side: side.into(),
            account_id,
            sub_id,
            amount: 10,
            tax_code: "out_of_scope".into(),
            tax_rate: 0,
            tax_amount: None,
            invoice_status: None,
        };
        let e = NewEntry { date: "2026-01-05".into(), description: "テスト".into(), lines: vec![line("debit", id, Some(sub)), line("credit", sales, None)] };
        db.add_entry(&e, "manual", None, false, None, None).unwrap();
        assert!(db.delete_account(id).is_err());
        assert!(db.delete_sub_account(sub).is_err());
        let other = db.sub_accounts().unwrap().into_iter().find(|x| x.name == "予備").unwrap().id;
        db.delete_sub_account(other).unwrap();

        // 削除は、使っていない科目だけ。削除したあとに、マスタが入れ直されない
        let id2 = db.add_account("損益計算書", "売上高", "売上高", "雑収入テスト", "課売 10%").unwrap();
        db.delete_account(id2).unwrap();
        assert_eq!(db.accounts().unwrap().len(), before + 3); // 手許現金とICSの2科目
        let master = db.account_by_name("普通預金").unwrap().unwrap().id;
        db.delete_account(master).unwrap();
        let path = std::env::temp_dir().join(format!("lumora_acct_admin_{}.sqlite3", std::process::id()));
        let again = Db::open(&path).unwrap();
        assert!(again.account_by_name("普通預金").unwrap().is_none());
    }
}
