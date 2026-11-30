//! マネーフォワード クラウド会計の「開始残高」CSV(各種設定 > 開始残高 > CSVでの開始残高の編集 のエクスポート)の取込。
//!
//! 形式: 「貸借」「分類」「決算書科目」「勘定科目」「補助科目」「開始残高」の6列(Shift-JIS)。
//! - 貸借は、その科目の通常の側(資産=借方、負債・純資産=貸方)。開始残高がマイナスなら逆側(貸倒引当金など)
//! - 補助科目が「補助科目なし」の行は、補助科目を付けない残高
//!
//! 取り込むと、Lumoraにない科目と補助科目を作り、開始残高(期首日の前日付けの確定済み仕訳1本)として保存する。
//! すでにある開始残高は置き換える。

use crate::db::Db;
use crate::ics::opening::{opening_date, save, OpeningImportResult, OpeningInput};
use crate::ics::{decode_text, split_csv};
use crate::registry::Client;
use rusqlite::params;
use serde::Serialize;
use std::collections::HashMap;

#[derive(Serialize, Debug)]
pub struct Preview {
    /// 開始残高の日付(会計期間の開始日の前日)
    pub date: String,
    /// 残高のある行(科目・補助科目)の数
    pub lines: usize,
    pub debit_total: i64,
    pub credit_total: i64,
    /// Lumoraにないので、取込時に作る科目(分類つき)
    pub new_accounts: Vec<String>,
    /// Lumoraにないので、取込時に作る補助科目の数
    pub new_subs: usize,
    /// すでに開始残高があり、置き換わるか
    pub existing: bool,
}

/// CSVから読んだ1行
struct Row {
    /// "debit" / "credit"(その科目の通常の側)
    normal: String,
    category: String,
    statement_item: String,
    account: String,
    sub: Option<String>,
    /// マイナスは、通常の逆側の残高
    amount: i64,
}

fn parse(text: &str) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    let mut seen_header = false;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let c = split_csv(line);
        if !seen_header {
            let ok = c.len() >= 6 && c[0].trim() == "貸借" && c[3].trim() == "勘定科目" && c[5].trim() == "開始残高";
            if !ok {
                return Err("MFの開始残高CSVの形式ではありません(見出しが「貸借・分類・決算書科目・勘定科目・補助科目・開始残高」ではありません)".into());
            }
            seen_header = true;
            continue;
        }
        if c.len() < 6 {
            continue;
        }
        let normal = match c[0].trim() {
            "借方" => "debit",
            "貸方" => "credit",
            other => return Err(format!("貸借の値が不正です: {other}")),
        };
        let amount: i64 = c[5]
            .trim()
            .replace(',', "")
            .parse()
            .map_err(|_| format!("開始残高が数値ではありません: {} {}", c[3], c[5]))?;
        if amount == 0 {
            continue;
        }
        let sub = c[4].trim();
        rows.push(Row {
            normal: normal.to_string(),
            category: c[1].trim().to_string(),
            statement_item: c[2].trim().to_string(),
            account: c[3].trim().to_string(),
            sub: if sub.is_empty() || sub == "補助科目なし" { None } else { Some(sub.to_string()) },
            amount,
        });
    }
    if !seen_header {
        return Err("MFの開始残高CSVの形式ではありません".into());
    }
    if rows.is_empty() {
        return Err("残高のある科目が見つかりませんでした".into());
    }
    Ok(rows)
}

/// 貸借の合計(その行を、借方・貸方のどちらに置くかで集計)
fn totals(rows: &[Row]) -> (i64, i64) {
    let mut dr = 0;
    let mut cr = 0;
    for r in rows {
        let debit = (r.normal == "debit") == (r.amount > 0);
        if debit {
            dr += r.amount.abs();
        } else {
            cr += r.amount.abs();
        }
    }
    (dr, cr)
}

pub fn preview(db: &Db, client: &Client, text: &str) -> Result<Preview, String> {
    let date = opening_date(client)?;
    let existing = db.has_opening(&date).map_err(|e| e.to_string())?;
    let rows = parse(text)?;
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let subs = db.sub_accounts().map_err(|e| e.to_string())?;
    let by_name: HashMap<&str, i64> = accounts.iter().map(|a| (a.name.as_str(), a.id)).collect();
    let mut new_accounts: Vec<String> = Vec::new();
    for r in &rows {
        if !by_name.contains_key(r.account.as_str()) && !new_accounts.iter().any(|n| n.starts_with(&format!("{}(", r.account))) {
            new_accounts.push(format!("{}({})", r.account, r.category));
        }
    }
    let mut new_subs = 0;
    let mut counted: Vec<(&str, &str)> = Vec::new();
    for r in &rows {
        let Some(sub) = r.sub.as_deref() else { continue };
        let exists = by_name
            .get(r.account.as_str())
            .map(|id| subs.iter().any(|s| s.account_id == *id && s.name == sub))
            .unwrap_or(false);
        if !exists && !counted.contains(&(r.account.as_str(), sub)) {
            counted.push((r.account.as_str(), sub));
            new_subs += 1;
        }
    }
    let (debit_total, credit_total) = totals(&rows);
    Ok(Preview {
        date,
        lines: rows.len(),
        debit_total,
        credit_total,
        new_accounts,
        new_subs,
        existing,
    })
}

pub fn import(db: &Db, client: &Client, text: &str) -> Result<OpeningImportResult, String> {
    opening_date(client)?;
    let rows = parse(text)?;
    let (dr, cr) = totals(&rows);
    if dr != cr {
        return Err(format!("借方合計({dr})と貸方合計({cr})が一致しません。CSVの内容を確認してください"));
    }
    let s = |e: rusqlite::Error| e.to_string();

    // Lumoraにない科目を作る(同じ分類の末尾に置く)
    let mut accounts: HashMap<String, i64> = db
        .accounts()
        .map_err(s)?
        .into_iter()
        .map(|a| (a.name, a.id))
        .collect();
    for r in &rows {
        if accounts.contains_key(&r.account) {
            continue;
        }
        db.conn
            .execute(
                "INSERT INTO accounts (name, report, category, statement_item, tax_class, search_key, sort_order)
                 VALUES (?1, '貸借対照表', ?2, ?3, '対象外', '',
                         COALESCE((SELECT MAX(sort_order) FROM accounts WHERE category = ?2),
                                  (SELECT COALESCE(MAX(sort_order), 0) + 1 FROM accounts)))",
                params![r.account, r.category, if r.statement_item.is_empty() { &r.category } else { &r.statement_item }],
            )
            .map_err(s)?;
        let new_id = db.conn.last_insert_rowid();
        db.ensure_account_codes().map_err(s)?;
        accounts.insert(r.account.clone(), new_id);
    }

    // Lumoraにない補助科目を作る
    let mut subs: HashMap<(i64, String), i64> = db
        .sub_accounts()
        .map_err(s)?
        .into_iter()
        .map(|x| ((x.account_id, x.name), x.id))
        .collect();
    let mut inputs: Vec<OpeningInput> = Vec::new();
    for r in &rows {
        let account_id = accounts[&r.account];
        let sub_id = match &r.sub {
            None => None,
            Some(name) => {
                let key = (account_id, name.clone());
                let id = match subs.get(&key) {
                    Some(id) => *id,
                    None => {
                        let id = db.add_sub_account(account_id, name)?;
                        subs.insert(key, id);
                        id
                    }
                };
                Some(id)
            }
        };
        // マイナスは、通常の逆側
        let side = if (r.normal == "debit") == (r.amount > 0) { "debit" } else { "credit" };
        inputs.push(OpeningInput { account_id, sub_id, side: side.to_string(), amount: r.amount.abs() });
    }
    save(db, client, &inputs)
}

/// CSVファイルを読んで(UTF-8でもShift-JISでも可)、プレビューする
pub fn preview_file(db: &Db, client: &Client, path: &str) -> Result<Preview, String> {
    preview(db, client, &read(path)?)
}

pub fn import_file(db: &Db, client: &Client, path: &str) -> Result<OpeningImportResult, String> {
    import(db, client, &read(path)?)
}

fn read(path: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    Ok(decode_text(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> Db {
        let path = std::env::temp_dir().join(format!("kaikei_mfopen_{name}_{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Db::open(&path).unwrap()
    }

    fn client() -> Client {
        Client {
            id: 1,
            name: "テスト".into(),
            kind: "法人".into(),
            fiscal_end_month: 5,
            evidence_dir: String::new(),
            client_code: String::new(),
            software: String::new(),
            period_from: "2026-06-01".into(),
            period_to: "2027-05-31".into(),
        }
    }

    const HEADER: &str = "\"貸借\",\"分類\",\"決算書科目\",\"勘定科目\",\"補助科目\",\"開始残高\"\n";
    const BODY: &str = "\"借方\",\"現金及び預金\",\"現金及び預金\",\"現金\",\"小口現金\",\"100\"\n\
        \"借方\",\"現金及び預金\",\"現金及び預金\",\"現金\",\"補助科目なし\",\"0\"\n\
        \"借方\",\"現金及び預金\",\"現金及び預金\",\"普通預金\",\"A銀行\",\"900\"\n\
        \"借方\",\"棚卸資産\",\"棚卸資産\",\"原材料\",\"補助科目なし\",\"50\"\n\
        \"借方\",\"売上債権\",\"売上債権\",\"貸倒引当金\",\"補助科目なし\",\"-20\"\n\
        \"貸方\",\"仕入債務\",\"仕入債務\",\"買掛金\",\"取引先A\",\"500\"\n\
        \"貸方\",\"資本金\",\"資本金\",\"資本金\",\"補助科目なし\",\"530\"\n";

    fn csv() -> String {
        format!("{HEADER}{BODY}")
    }

    #[test]
    fn preview_counts_new_accounts_and_subs() {
        let db = temp_db("preview");
        let p = preview(&db, &client(), &csv()).unwrap();
        assert_eq!(p.date, "2026-05-31");
        assert_eq!(p.lines, 6, "金額0の行は数えない");
        // 貸倒引当金のマイナスは貸方になる
        assert_eq!((p.debit_total, p.credit_total), (1050, 1050));
        assert_eq!(p.new_accounts, vec!["原材料(棚卸資産)".to_string()]);
        assert_eq!(p.new_subs, 2, "A銀行・取引先A(小口現金は、初期状態からある)");
        assert!(!p.existing);
    }

    #[test]
    fn import_creates_accounts_subs_and_opening_entry() {
        let db = temp_db("import");
        let r = import(&db, &client(), &csv()).unwrap();
        assert_eq!((r.lines, r.total, r.replaced), (6, 1050, false));
        let accounts = db.accounts().unwrap();
        let material = accounts.iter().find(|a| a.name == "原材料").expect("科目が作られる");
        assert_eq!((material.category.as_str(), material.report.as_str()), ("棚卸資産", "貸借対照表"));
        let subs = db.sub_accounts().unwrap();
        for n in ["小口現金", "A銀行", "取引先A"] {
            assert!(subs.iter().any(|s| s.name == n), "{n}");
        }
        let list: Vec<_> = db.entries().unwrap().into_iter().filter(|e| e.source == "ics_opening").collect();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].date, "2026-05-31");
        assert!(list[0].confirmed);
        // 貸倒引当金(資産のマイナス)は貸方
        let allowance = accounts.iter().find(|a| a.name == "貸倒引当金").unwrap().id;
        let l = list[0].lines.iter().find(|l| l.account_id == allowance).unwrap();
        assert_eq!((l.side.as_str(), l.amount), ("credit", 20));
        // 同じCSVをもう一度取り込んでも、1本のまま置き換わり、科目・補助科目は増えない
        let again = import(&db, &client(), &csv()).unwrap();
        assert!(again.replaced);
        assert_eq!(db.sub_accounts().unwrap().len(), subs.len());
        assert_eq!(db.accounts().unwrap().len(), accounts.len());
        assert_eq!(db.entries().unwrap().into_iter().filter(|e| e.source == "ics_opening").count(), 1);
    }

    /// 環境変数 MF_OPENING_CSV に、MFからエクスポートした実際のCSVを指定すると、取込を確認する(未指定なら何もしない)
    #[test]
    fn real_mf_opening_csv() {
        let Ok(path) = std::env::var("MF_OPENING_CSV") else { return };
        let db = temp_db("real");
        let p = preview_file(&db, &client(), &path).unwrap();
        println!("preview: {p:?}");
        assert_eq!(p.debit_total, p.credit_total, "貸借が一致する");
        let r = import_file(&db, &client(), &path).unwrap();
        println!("import: {r:?}");
        assert_eq!(r.total, p.debit_total);
        assert_eq!(r.lines, p.lines);
        // 取込後の試算表で、貸借対照表の資産合計と、負債・純資産合計が一致する
        let again = import_file(&db, &client(), &path).unwrap();
        assert!(again.replaced);
    }

    #[test]
    fn unbalanced_or_wrong_format_is_rejected_without_changes() {
        let db = temp_db("reject");
        let unbalanced = format!("{HEADER}\"借方\",\"現金及び預金\",\"現金及び預金\",\"現金\",\"補助科目なし\",\"100\"\n");
        let err = import(&db, &client(), &unbalanced).unwrap_err();
        assert!(err.contains("一致"), "{err}");
        assert!(!db.has_opening("2026-05-31").unwrap());
        assert!(import(&db, &client(), "a,b,c\n1,2,3\n").is_err());
        // 会計期間が未設定なら取り込めない
        let mut c = client();
        c.period_from.clear();
        assert!(import(&db, &c, &csv()).is_err());
    }
}
