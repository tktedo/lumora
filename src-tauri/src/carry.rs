//! 年度繰越: 会計期間の終わりの貸借対照表の残高を、次の期の開始残高にして、終わった期を締める(ロック)。
//! - 法人: 期間の損益を、繰越利益剰余金に組み入れる。
//! - 個人事業主: 期間の所得と、事業主借・事業主貸を、元入金に組み入れる(事業主借・事業主貸は0に戻る)。
//! 締めた期の仕訳は、追加・修正・削除・確定解除ができない(`Db::check_unlocked`)。

use crate::db::{Db, TaxView};
use crate::ics::opening::{save, OpeningInput};
use crate::registry::Client;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize, Clone, Debug)]
pub struct CarryPreview {
    pub new_from: String,
    pub new_to: String,
    /// 繰り越す期間の損益(利益がプラス)
    pub profit: i64,
    /// 開始残高に入る行数
    pub lines: usize,
    /// 組み入れ先の科目名(繰越利益剰余金 / 元入金)
    pub equity_account: String,
    /// 次の期の開始残高が、すでにある(置き換わる)
    pub opening_exists: bool,
    /// 未確定の仕訳の件数(0でないと繰り越せない)
    pub unconfirmed: i64,
    pub warnings: Vec<String>,
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 => if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 },
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn parse(date: &str) -> Option<(i64, i64, i64)> {
    Some((date.get(0..4)?.parse().ok()?, date.get(5..7)?.parse().ok()?, date.get(8..10)?.parse().ok()?))
}

pub fn next_day(date: &str) -> Option<String> {
    let (y, m, d) = parse(date)?;
    if d < days_in_month(y, m) {
        return Some(format!("{y:04}-{m:02}-{:02}", d + 1));
    }
    Some(if m == 12 { format!("{:04}-01-01", y + 1) } else { format!("{y:04}-{:02}-01", m + 1) })
}

fn prev_day(date: &str) -> Option<String> {
    let (y, m, d) = parse(date)?;
    if d > 1 {
        return Some(format!("{y:04}-{m:02}-{:02}", d - 1));
    }
    let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
    Some(format!("{py:04}-{pm:02}-{:02}", days_in_month(py, pm)))
}

/// 次の期(終わった期の翌日から、1年間)
pub fn next_period(client: &Client) -> Result<(String, String), String> {
    if client.period_from.is_empty() || client.period_to.is_empty() {
        return Err("会計期間が未設定です。「事業所設定」で設定してください".into());
    }
    let from = next_day(&client.period_to).ok_or("会計期間の終了日が不正です")?;
    let (y, m, d) = parse(&from).ok_or("会計期間の終了日が不正です")?;
    let same_next_year = format!("{:04}-{m:02}-{:02}", y + 1, d.min(days_in_month(y + 1, m)));
    let to = prev_day(&same_next_year).ok_or("会計期間の終了日が不正です")?;
    Ok((from, to))
}

struct Built {
    inputs: Vec<OpeningInput>,
    profit: i64,
    equity: String,
    warnings: Vec<String>,
}

fn build(db: &Db, client: &Client) -> Result<Built, String> {
    let tb = db
        .trial_balance(&client.period_from, &client.period_from, &client.period_to, client.fiscal_end_month, TaxView::Settings)
        .map_err(|e| e.to_string())?;
    let profit = tb.prior_profit + tb.ytd_pre_profit + tb.period_profit;
    let sole = client.kind == "個人";
    let equity = if sole { "元入金" } else { "繰越利益剰余金" };
    let equity_id = db.account_by_name(equity).map_err(|e| e.to_string())?.ok_or(format!("科目「{equity}」がありません"))?.id;
    let (draw_dr, draw_cr) = (
        db.account_by_name("事業主貸").map_err(|e| e.to_string())?.map(|a| a.id),
        db.account_by_name("事業主借").map_err(|e| e.to_string())?.map(|a| a.id),
    );

    // 貸借対照表の科目ごとの期末残高(借方がプラス)
    let mut net: BTreeMap<(i64, Option<i64>), i64> = BTreeMap::new();
    for r in tb.rows.iter().filter(|r| r.report == "貸借対照表") {
        *net.entry((r.account_id, r.sub_id)).or_insert(0) += (r.pre_dr - r.pre_cr) + (r.dr - r.cr);
    }
    let mut warnings = Vec::new();
    // 損益(貸方がプラス)を、組み入れ先に加える
    *net.entry((equity_id, None)).or_insert(0) -= profit;
    if sole {
        // 事業主借(貸方残高)・事業主貸(借方残高)を、元入金に組み入れて、0に戻す
        for id in [draw_dr, draw_cr].into_iter().flatten() {
            let keys: Vec<_> = net.keys().filter(|k| k.0 == id).cloned().collect();
            for k in keys {
                let v = net.remove(&k).unwrap_or(0);
                *net.entry((equity_id, None)).or_insert(0) += v;
            }
        }
    }
    let unknown = db.account_by_name("未確定勘定").map_err(|e| e.to_string())?.map(|a| a.id);
    if let Some(u) = unknown {
        if net.iter().any(|(k, v)| k.0 == u && *v != 0) {
            warnings.push("「未確定勘定」に残高があります。正しい科目に直してから繰り越してください".into());
        }
    }
    let inputs: Vec<OpeningInput> = net
        .into_iter()
        .filter(|(_, v)| *v != 0)
        .map(|((account_id, sub_id), v)| OpeningInput {
            account_id,
            sub_id,
            side: if v > 0 { "debit".into() } else { "credit".into() },
            amount: v.abs(),
        })
        .collect();
    Ok(Built { inputs, profit, equity: equity.into(), warnings })
}

fn unconfirmed_in_period(db: &Db, client: &Client) -> Result<i64, String> {
    Ok(db
        .entries()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|e| !e.confirmed && e.date.as_str() >= client.period_from.as_str() && e.date.as_str() <= client.period_to.as_str())
        .count() as i64)
}

pub fn preview(db: &Db, client: &Client) -> Result<CarryPreview, String> {
    let (new_from, new_to) = next_period(client)?;
    let b = build(db, client)?;
    Ok(CarryPreview {
        opening_exists: db.has_opening(&client.period_to).map_err(|e| e.to_string())?,
        unconfirmed: unconfirmed_in_period(db, client)?,
        new_from,
        new_to,
        profit: b.profit,
        lines: b.inputs.len(),
        equity_account: b.equity,
        warnings: b.warnings,
    })
}

/// 繰り越す: 次の期の開始残高を作り、この期を締める。会計期間を次の期に進めるのは、呼び出し側
pub fn run(db: &Db, client: &Client) -> Result<CarryPreview, String> {
    let p = preview(db, client)?;
    if p.unconfirmed > 0 {
        return Err(format!("未確定の仕訳が{}件あります。すべて確定してから繰り越してください", p.unconfirmed));
    }
    if !p.warnings.is_empty() {
        return Err(p.warnings.join(" / "));
    }
    if p.lines == 0 {
        return Err("繰り越す残高がありません".into());
    }
    let b = build(db, client)?;
    let mut next = client.clone();
    next.period_from = p.new_from.clone();
    next.period_to = p.new_to.clone();
    save(db, &next, &b.inputs)?; // 締める前に入れる(締めた日付ちょうど付けの開始残高は、締めた後も入れられる)
    let prev_lock = db.locked_through().map_err(|e| e.to_string())?.unwrap_or_default();
    db.set_locked_through(Some(&client.period_to)).map_err(|e| e.to_string())?;
    // 取り消しのために、繰越の前の状態(会計期間・それまでの締め)を残す。繰り越すたびに積む
    let mut hist = history(db)?;
    hist.push(format!("{}|{}|{}|{}", client.period_from, client.period_to, prev_lock, client.period_to));
    db.set_meta(HISTORY_KEY, &hist.join("\n")).map_err(|e| e.to_string())?;
    Ok(p)
}

const HISTORY_KEY: &str = "carry_history";

fn history(db: &Db) -> Result<Vec<String>, String> {
    Ok(db
        .get_meta(HISTORY_KEY)
        .map_err(|e| e.to_string())?
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(String::from)
        .collect())
}

/// 直近の繰越を取り消す: 繰り越した開始残高を消し、締めを元に戻し、会計期間を繰越前に戻す。
/// 戻した会計期間(開始日, 終了日)を返す。会計期間を戻すのは、呼び出し側
pub fn undo(db: &Db) -> Result<(String, String), String> {
    let mut hist = history(db)?;
    let last = hist.pop().ok_or("取り消せる繰越がありません(この画面から繰り越したときだけ、取り消せます)")?;
    let f: Vec<&str> = last.split('|').collect();
    if f.len() != 4 {
        return Err("繰越の記録が壊れています".into());
    }
    let (prev_from, prev_to, prev_lock, lock_date) = (f[0], f[1], f[2], f[3]);
    let current = db.locked_through().map_err(|e| e.to_string())?;
    if current.as_deref() != Some(lock_date) {
        return Err("締めの状態が、繰り越したときから変わっているため、取り消せません。「締めを解除」を使ってください".into());
    }
    // 次の期に仕訳があると、開始残高を消せない(貸借が合わなくなる)
    let later = db
        .entries()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|e| e.date.as_str() > lock_date)
        .count();
    if later > 0 {
        return Err(format!(
            "次の期に仕訳が{later}件あるため、取り消せません。先にそれらを削除するか、「締めを解除」だけを使ってください"
        ));
    }
    db.delete_opening(lock_date)?;
    db.set_locked_through(if prev_lock.is_empty() { None } else { Some(prev_lock) }).map_err(|e| e.to_string())?;
    db.set_meta(HISTORY_KEY, &hist.join("\n")).map_err(|e| e.to_string())?;
    Ok((prev_from.to_string(), prev_to.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewEntry;

    fn temp_db(name: &str) -> Db {
        let p = std::env::temp_dir().join(format!("kaikei-carry-{}-{}.sqlite3", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        Db::open(&p).unwrap()
    }

    fn client(kind: &str, from: &str, to: &str) -> Client {
        Client {
            id: 1,
            name: "㈱サンプル商会".into(),
            kind: kind.into(),
            fiscal_end_month: parse(to).unwrap().1,
            evidence_dir: String::new(),
            client_code: String::new(),
            software: String::new(),
            period_from: from.into(),
            period_to: to.into(),
        }
    }

    fn add(db: &Db, date: &str, d: &str, c: &str, amount: i64) -> i64 {
        let id = |n: &str| db.account_by_name(n).unwrap().unwrap_or_else(|| panic!("科目なし: {n}")).id;
        let e = NewEntry::simple(date, "t", (id(d), None), (id(c), None), amount, "out_of_scope", 0, None, None);
        let eid = db.add_entry(&e, "manual", None, false, None, None).unwrap();
        db.confirm_entries(&[eid]).unwrap();
        eid
    }

    fn opening_amount(db: &Db, date: &str, name: &str) -> Option<(String, i64)> {
        let e = db.entries().unwrap().into_iter().find(|e| e.source == "ics_opening" && e.date == date)?;
        e.lines.iter().find(|l| l.account == name).map(|l| (l.side.clone(), l.amount))
    }

    #[test]
    fn period_math() {
        let c = client("法人", "2025-03-01", "2026-02-28");
        assert_eq!(next_period(&c).unwrap(), ("2026-03-01".into(), "2027-02-28".into()));
        let c = client("個人", "2027-01-01", "2027-12-31");
        assert_eq!(next_period(&c).unwrap(), ("2028-01-01".into(), "2028-12-31".into()));
        let c = client("法人", "2027-03-01", "2028-02-29");
        assert_eq!(next_period(&c).unwrap(), ("2028-03-01".into(), "2029-02-28".into()));
    }

    #[test]
    fn corporation_carries_profit_to_retained_earnings_and_locks() {
        let db = temp_db("corp");
        let c = client("法人", "2025-01-01", "2025-12-31");
        add(&db, "2024-12-31", "現金", "資本金", 1_000);
        add(&db, "2025-03-01", "現金", "売上高", 500);
        add(&db, "2025-04-01", "備品・消耗品費", "現金", 200);

        let p = preview(&db, &c).unwrap();
        assert_eq!((p.profit, p.equity_account.as_str(), p.unconfirmed), (300, "繰越利益剰余金", 0));
        let r = run(&db, &c).unwrap();
        assert_eq!((r.new_from.as_str(), r.new_to.as_str()), ("2026-01-01", "2026-12-31"));
        // 開始残高(2025-12-31付け): 現金 1,300(借方)、資本金 1,000・繰越利益剰余金 300(貸方)
        assert_eq!(opening_amount(&db, "2025-12-31", "現金"), Some(("debit".into(), 1_300)));
        assert_eq!(opening_amount(&db, "2025-12-31", "資本金"), Some(("credit".into(), 1_000)));
        assert_eq!(opening_amount(&db, "2025-12-31", "繰越利益剰余金"), Some(("credit".into(), 300)));
        // 締め: 2025年の仕訳は追加・修正・削除・確定解除できない。次の期は入れられる
        assert_eq!(db.locked_through().unwrap().as_deref(), Some("2025-12-31"));
        let id = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
        let late = NewEntry::simple("2025-06-01", "t", (id("現金"), None), (id("売上高"), None), 1, "out_of_scope", 0, None, None);
        assert!(db.add_entry(&late, "manual", None, false, None, None).unwrap_err().contains("締めた"));
        let first = db.entries().unwrap().into_iter().find(|e| e.date == "2025-03-01").unwrap();
        assert!(db.check_entry_unlocked(first.id).is_err());
        assert!(db.update_entry(first.id, &late).is_err());
        let next = NewEntry::simple("2026-01-05", "t", (id("現金"), None), (id("売上高"), None), 1, "out_of_scope", 0, None, None);
        db.add_entry(&next, "manual", None, false, None, None).unwrap();
        // 2026年の試算表: 前期残高は繰り越した残高
        let tb = db.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Settings).unwrap();
        let cash = tb.rows.iter().find(|r| r.name == "現金").unwrap();
        assert_eq!((cash.pre_dr, cash.dr), (1_300, 1));
        // 締めを解除すれば、また変更できる
        db.set_locked_through(None).unwrap();
        assert!(db.check_entry_unlocked(first.id).is_ok());
    }

    #[test]
    fn sole_proprietor_folds_owner_accounts_into_capital() {
        let db = temp_db("sole");
        let c = client("個人", "2025-01-01", "2025-12-31");
        add(&db, "2024-12-31", "現金", "元入金", 1_000);
        add(&db, "2025-03-01", "現金", "売上高", 500);
        add(&db, "2025-04-01", "事業主貸", "現金", 100); // 生活費の引出し
        add(&db, "2025-05-01", "現金", "事業主借", 40); // 事業への入金
        let r = run(&db, &c).unwrap();
        assert_eq!((r.profit, r.equity_account.as_str()), (500, "元入金"));
        // 現金 1,000 + 500 − 100 + 40 = 1,440。元入金 = 1,000 + 所得500 + 事業主借40 − 事業主貸100 = 1,440
        assert_eq!(opening_amount(&db, "2025-12-31", "現金"), Some(("debit".into(), 1_440)));
        assert_eq!(opening_amount(&db, "2025-12-31", "元入金"), Some(("credit".into(), 1_440)));
        assert_eq!(opening_amount(&db, "2025-12-31", "事業主貸"), None);
        assert_eq!(opening_amount(&db, "2025-12-31", "事業主借"), None);
    }

    #[test]
    fn undo_restores_opening_lock_and_period() {
        let db = temp_db("undo");
        let c25 = client("法人", "2025-01-01", "2025-12-31");
        add(&db, "2024-12-31", "現金", "資本金", 1_000);
        add(&db, "2025-03-01", "現金", "売上高", 500);
        run(&db, &c25).unwrap();
        assert!(opening_amount(&db, "2025-12-31", "現金").is_some());

        // 取り消し: 開始残高が消え、締めが外れ、会計期間が戻る
        let (f, t) = undo(&db).unwrap();
        assert_eq!((f.as_str(), t.as_str()), ("2025-01-01", "2025-12-31"));
        assert!(opening_amount(&db, "2025-12-31", "現金").is_none());
        assert_eq!(db.locked_through().unwrap(), None);
        assert!(undo(&db).is_err(), "取り消せる繰越はもうない");
        // 2025年の開始残高(2024-12-31付け)は残っている・仕訳も変更できる
        let e = db.entries().unwrap().into_iter().find(|e| e.date == "2025-03-01").unwrap();
        assert!(db.check_entry_unlocked(e.id).is_ok());
    }

    #[test]
    fn undo_is_blocked_when_next_period_has_entries_and_chains_restore_previous_lock() {
        let db = temp_db("undo_chain");
        let c25 = client("法人", "2025-01-01", "2025-12-31");
        let c26 = client("法人", "2026-01-01", "2026-12-31");
        add(&db, "2024-12-31", "現金", "資本金", 1_000);
        add(&db, "2025-03-01", "現金", "売上高", 500);
        run(&db, &c25).unwrap();
        add(&db, "2026-02-01", "現金", "売上高", 200);
        // 次の期に仕訳があるので、2025年の繰越は取り消せない
        assert!(undo(&db).unwrap_err().contains("次の期に仕訳"));
        run(&db, &c26).unwrap();
        assert_eq!(db.locked_through().unwrap().as_deref(), Some("2026-12-31"));
        // 2026→2027の繰越を取り消すと、締めは2025-12-31に戻る
        let (f, _) = undo(&db).unwrap();
        assert_eq!(f, "2026-01-01");
        assert_eq!(db.locked_through().unwrap().as_deref(), Some("2025-12-31"));
        // 手で締めを解除した後は、取り消せない
        db.set_locked_through(None).unwrap();
        assert!(undo(&db).unwrap_err().contains("締めの状態"));
    }

    #[test]
    fn unconfirmed_entries_block_carry_forward() {
        let db = temp_db("unconfirmed");
        let c = client("法人", "2025-01-01", "2025-12-31");
        let id = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
        let e = NewEntry::simple("2025-03-01", "t", (id("現金"), None), (id("売上高"), None), 500, "out_of_scope", 0, None, None);
        db.add_entry(&e, "manual", None, false, None, None).unwrap(); // 未確定のまま
        assert!(run(&db, &c).unwrap_err().contains("未確定"));
        assert_eq!(db.locked_through().unwrap(), None);
    }
}
