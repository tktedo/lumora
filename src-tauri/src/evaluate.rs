//! 正解との照合。
//!
//! 証憑から作った仕訳(source = "evidence")を、MFの仕訳(正解)と、明細の1行ごとに比べて、
//! 一致率と、違い(足りない行・余計な行・科目ごとの差)を出す。
//! 「補助科目まで一致」と「科目まで一致(補助科目は問わない)」の2つの物差しで測る。

use crate::db::Db;
use crate::mf_journal::{map_tax, parse};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Serialize, Debug, Default)]
pub struct AccountDiff {
    pub account: String,
    pub answer_debit: i64,
    pub answer_credit: i64,
    pub produced_debit: i64,
    pub produced_credit: i64,
}

#[derive(Serialize, Debug, Default)]
pub struct EvalReport {
    pub from: String,
    pub to: String,
    pub answer_entries: usize,
    pub produced_entries: usize,
    pub answer_lines: usize,
    pub produced_lines: usize,
    /// 日付・貸借・科目・補助科目・金額が一致した明細の数
    pub matched_strict: usize,
    /// 日付・貸借・科目・金額が一致した明細の数(補助科目は問わない)
    pub matched_loose: usize,
    /// 一致した明細のうち、税区分が違うもの
    pub tax_mismatches: usize,
    /// 仕訳1本の明細が、正解の1本と、すべて一致したもの
    pub exact_entries: usize,
    /// 正解にあって、作られていない明細(先頭の数十件)
    pub missing: Vec<String>,
    /// 作られたが、正解にない明細(先頭の数十件)
    pub extra: Vec<String>,
    /// 科目ごとの、借方・貸方の合計の差(差の大きい順)
    pub account_diffs: Vec<AccountDiff>,
    /// 【範囲を絞った照合】作った仕訳と、明細が重なる正解の仕訳の数(3ファイルだけ処理したときなど、正解の一部だけが対象のとき、こちらを見る)
    pub touched_entries: usize,
    /// 上の正解の仕訳に含まれる明細の数
    pub touched_lines: usize,
    /// そのうち、作った明細と一致した数(日付・貸借・科目・金額)
    pub touched_matched: usize,
    /// 重なる正解の仕訳のうち、作られていない明細(情報が足りない・まとめ方が違う、など)
    pub touched_missing: Vec<String>,
    /// 作った仕訳のうち、正解に対応するものがないもの(まだ入力されていない可能性。内容を、目で確認する)
    pub new_entries: Vec<String>,
}

struct Line {
    date: String,
    side: String,
    account: String,
    sub: String,
    amount: i64,
    tax_code: String,
}

impl Line {
    fn strict(&self) -> String {
        format!("{}|{}|{}|{}|{}", self.date, self.side, squash(&self.account), squash(&self.sub), self.amount)
    }
    fn loose(&self) -> String {
        format!("{}|{}|{}|{}", self.date, self.side, squash(&self.account), self.amount)
    }
    fn show(&self) -> String {
        let side = if self.side == "debit" { "借方" } else { "貸方" };
        let sub = if self.sub.is_empty() { String::new() } else { format!("/{}", self.sub) };
        format!("{} {} {}{} {}円", self.date, side, self.account, sub, self.amount)
    }
}

/// 空白(全角含む)を除いた名前
fn squash(name: &str) -> String {
    name.chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}').collect()
}

/// 正解の仕訳(MFでもICSでも同じ形にそろえる)
struct AnswerEntry {
    date: String,
    lines: Vec<Line>,
}

/// 正解のCSVを読む。MFの仕訳帳のCSVでも、ICSの仕訳CSV(仕訳日記帳・db仕訳形式)でも、見出しから判別する
fn read_answer(db: &Db, text: &str) -> Result<Vec<AnswerEntry>, String> {
    let is_ics = text.lines().take(12).any(|l| l.contains("借方ｺｰﾄﾞ"));
    if is_ics {
        return Ok(crate::ics::journal::answer_entries(db, text)?
            .into_iter()
            .map(|(date, lines)| AnswerEntry {
                lines: lines
                    .into_iter()
                    .map(|(side, account, sub, amount)| Line { date: date.clone(), side, account, sub, amount, tax_code: String::new() })
                    .collect(),
                date,
            })
            .collect());
    }
    // 開始仕訳は、読み取りの時点で除かれる
    Ok(parse(text)?
        .entries
        .into_iter()
        .map(|e| AnswerEntry {
            lines: e
                .lines
                .iter()
                .map(|l| Line {
                    date: e.date.clone(),
                    side: l.side.to_string(),
                    account: l.account.clone(),
                    sub: l.sub.clone().unwrap_or_default(),
                    amount: l.amount,
                    tax_code: map_tax(&l.tax_name, l.side).0.to_string(),
                })
                .collect(),
            date: e.date,
        })
        .collect())
}

/// 同じキーの明細を数えて突き合わせる。戻り値は (一致した数, 一致したときの税区分の組, 余った明細のインデックス)
fn match_lines<'a>(
    answer: &'a [Line],
    produced: &'a [Line],
    key: impl Fn(&Line) -> String,
) -> (usize, usize, Vec<usize>, Vec<usize>) {
    let mut pool: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, l) in answer.iter().enumerate() {
        pool.entry(key(l)).or_default().push(i);
    }
    let mut matched = 0;
    let mut tax_diff = 0;
    let mut extra = Vec::new();
    let mut used = vec![false; answer.len()];
    for (j, l) in produced.iter().enumerate() {
        match pool.get_mut(&key(l)).and_then(|v| v.pop()) {
            Some(i) => {
                matched += 1;
                used[i] = true;
                if !answer[i].tax_code.is_empty() && answer[i].tax_code != l.tax_code {
                    tax_diff += 1;
                }
            }
            None => extra.push(j),
        }
    }
    let missing: Vec<usize> = (0..answer.len()).filter(|i| !used[*i]).collect();
    (matched, tax_diff, missing, extra)
}

/// 同じキーの明細を、1対1で突き合わせる。戻り値は (正解の明細の番号, 作った明細の番号) の組
fn pair_lines(answer: &[Line], produced: &[Line], key: impl Fn(&Line) -> String) -> Vec<(usize, usize)> {
    let mut pool: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, l) in answer.iter().enumerate() {
        pool.entry(key(l)).or_default().push(i);
    }
    let mut pairs = Vec::new();
    for (j, l) in produced.iter().enumerate() {
        if let Some(i) = pool.get_mut(&key(l)).and_then(|v| v.pop()) {
            pairs.push((i, j));
        }
    }
    pairs
}

pub fn evaluate(db: &Db, answer_text: &str, from: &str, to: &str) -> Result<EvalReport, String> {
    let in_range = |d: &str| (from.is_empty() || d >= from) && (to.is_empty() || d <= to);

    // 正解(MFまたはICSの仕訳)
    let mut answer: Vec<Line> = Vec::new();
    let mut answer_owner: Vec<usize> = Vec::new();
    let mut answer_groups: Vec<Vec<String>> = Vec::new();
    for e in read_answer(db, answer_text)?.into_iter().filter(|e| in_range(&e.date)) {
        let owner = answer_groups.len();
        let mut g = Vec::new();
        for line in e.lines {
            g.push(line.strict());
            answer.push(line);
            answer_owner.push(owner);
        }
        g.sort();
        answer_groups.push(g);
    }

    // 証憑から作った仕訳
    let entries: Vec<_> = db
        .entries()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|e| e.source == "evidence" && in_range(&e.date))
        .collect();
    let mut produced: Vec<Line> = Vec::new();
    let mut produced_owner: Vec<usize> = Vec::new();
    let mut produced_groups: Vec<Vec<String>> = Vec::new();
    for e in &entries {
        let owner = produced_groups.len();
        let mut g = Vec::new();
        for l in &e.lines {
            let line = Line {
                date: e.date.clone(),
                side: l.side.clone(),
                account: l.account.clone(),
                sub: l.sub.clone().unwrap_or_default(),
                amount: l.amount,
                tax_code: l.tax_code.clone(),
            };
            g.push(line.strict());
            produced.push(line);
            produced_owner.push(owner);
        }
        g.sort();
        produced_groups.push(g);
    }

    let mut r = EvalReport {
        from: from.to_string(),
        to: to.to_string(),
        answer_entries: answer_groups.len(),
        produced_entries: produced_groups.len(),
        answer_lines: answer.len(),
        produced_lines: produced.len(),
        ..Default::default()
    };
    let (strict, tax, missing, extra) = match_lines(&answer, &produced, |l| l.strict());
    r.matched_strict = strict;
    r.tax_mismatches = tax;
    r.matched_loose = match_lines(&answer, &produced, |l| l.loose()).0;
    r.missing = missing.iter().take(40).map(|i| answer[*i].show()).collect();
    r.extra = extra.iter().take(40).map(|j| produced[*j].show()).collect();

    // 範囲を絞った照合: 作った明細と重なる(日付・貸借・科目・金額が一致する)明細を持つ正解の仕訳だけを対象にする
    let pairs = pair_lines(&answer, &produced, |l| l.loose());
    let mut touched: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut matched_answer = vec![false; answer.len()];
    let mut matched_produced_entries: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    for (i, j) in &pairs {
        touched.insert(answer_owner[*i]);
        matched_answer[*i] = true;
        matched_produced_entries.insert(produced_owner[*j]);
    }
    r.touched_entries = touched.len();
    for (i, l) in answer.iter().enumerate() {
        if touched.contains(&answer_owner[i]) {
            r.touched_lines += 1;
            if matched_answer[i] {
                r.touched_matched += 1;
            } else if r.touched_missing.len() < 40 {
                r.touched_missing.push(l.show());
            }
        }
    }
    for (o, e) in entries.iter().enumerate() {
        if !matched_produced_entries.contains(&o) && r.new_entries.len() < 60 {
            r.new_entries.push(format!("{} {} {}円", e.date, e.description, e.amount));
        }
    }

    // 仕訳1本が、正解の1本と、すべて一致したもの
    let mut pool: HashMap<Vec<String>, usize> = HashMap::new();
    for g in answer_groups {
        *pool.entry(g).or_insert(0) += 1;
    }
    for g in produced_groups {
        if let Some(n) = pool.get_mut(&g) {
            if *n > 0 {
                *n -= 1;
                r.exact_entries += 1;
            }
        }
    }

    // 科目ごとの合計の差
    let mut by: BTreeMap<String, AccountDiff> = BTreeMap::new();
    let mut add = |lines: &[Line], is_answer: bool| {
        for l in lines {
            let d = by.entry(l.account.clone()).or_insert_with(|| AccountDiff { account: l.account.clone(), ..Default::default() });
            match (is_answer, l.side == "debit") {
                (true, true) => d.answer_debit += l.amount,
                (true, false) => d.answer_credit += l.amount,
                (false, true) => d.produced_debit += l.amount,
                (false, false) => d.produced_credit += l.amount,
            }
        }
    };
    add(&answer, true);
    add(&produced, false);
    let mut diffs: Vec<AccountDiff> = by
        .into_values()
        .filter(|d| d.answer_debit != d.produced_debit || d.answer_credit != d.produced_credit)
        .collect();
    diffs.sort_by_key(|d| std::cmp::Reverse((d.answer_debit - d.produced_debit).abs().max((d.answer_credit - d.produced_credit).abs())));
    diffs.truncate(30);
    r.account_diffs = diffs;
    Ok(r)
}

pub fn evaluate_file(db: &Db, path: &str, from: &str, to: &str) -> Result<EvalReport, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    evaluate(db, &crate::ics::decode_text(&bytes), from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewEntry;

    fn temp_db(name: &str) -> Db {
        let p = std::env::temp_dir().join(format!("kaikei-eval-{}-{}.sqlite3", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        Db::open(&p).unwrap()
    }

    const HEADER: &str = "取引No,取引日,借方勘定科目,借方補助科目,借方部門,借方取引先,借方税区分,借方インボイス,借方金額(円),借方税額,貸方勘定科目,貸方補助科目,貸方部門,貸方取引先,貸方税区分,貸方インボイス,貸方金額(円),貸方税額,摘要,仕訳メモ,タグ,MF仕訳タイプ,決算整理仕訳,作成日時,作成者,最終更新日時,最終更新者\n";

    #[test]
    fn measures_matches_missing_extra_and_account_diffs() {
        let db = temp_db("eval");
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
        let sub = db.add_sub_account(acc("売掛金"), "楽天グループ㈱").unwrap();
        // 作られた仕訳: ①正解と完全一致(補助科目つき) ②金額が違う ③補助科目だけ違う ④正解にない仕訳
        let add = |date: &str, d: (&str, Option<i64>), c: &str, amount: i64, tax: &str| {
            let e = NewEntry::simple(date, "t", (acc(d.0), d.1), (acc(c), None), amount, tax, 10, None, None);
            db.add_entry(&e, "evidence", None, false, None, None).unwrap();
        };
        add("2026-10-31", ("売掛金", Some(sub)), "売上高", 1_100, "taxable_sale");
        add("2026-10-15", ("通信費", None), "未払金", 5_000, "taxable_purchase");
        add("2026-10-20", ("売掛金", None), "売上高", 2_000, "taxable_sale");
        add("2026-10-25", ("雑費", None), "現金", 300, "taxable_purchase");
        // 範囲外(9月)は、数えない
        add("2026-09-30", ("雑費", None), "現金", 999, "taxable_purchase");
        let answer = format!(
            "{HEADER}{}\n",
            [
                "1,2026/10/31,売掛金,楽天グループ㈱,,,対象外,,1100,0,売上高,,,,課税売上 10%,,1100,100,A,,,,,,,,",
                "2,2026/10/15,通信費,,,,課税仕入 10%,,4800,436,未払金,,,,対象外,,4800,0,B,,,,,,,,",
                "3,2026/10/20,売掛金,一休,,,対象外,,2000,0,売上高,,,,課税売上 10%,,2000,181,C,,,,,,,,",
                "4,2026/10/05,水道光熱費,,,,課税仕入 10%,,7000,636,未払金,,,,対象外,,7000,0,D,,,,,,,,",
                "5,2026/06/01,現金,,,,対象外,,1,0,資本金,,,,対象外,,1,0,開始,,,開始仕訳,,,,,",
            ]
            .join("\n")
        );
        let r = evaluate(&db, &answer, "2026-10-01", "2026-10-31").unwrap();
        assert_eq!((r.answer_entries, r.produced_entries), (4, 4));
        assert_eq!((r.answer_lines, r.produced_lines), (8, 8));
        // 補助科目まで一致: ①の2行と、③の貸方(売上高。補助科目は、どちらも空)。借方の売掛金は、補助科目が違う
        // 科目まで一致: ①の2行と、③の2行
        assert_eq!(r.matched_strict, 3);
        assert_eq!(r.matched_loose, 4);
        assert_eq!(r.exact_entries, 1);
        assert_eq!(r.tax_mismatches, 0);
        assert!(r.missing.iter().any(|m| m.contains("水道光熱費") && m.contains("7000")), "{:?}", r.missing);
        assert!(r.extra.iter().any(|m| m.contains("雑費") && m.contains("300")), "{:?}", r.extra);
        // 科目ごとの差: 通信費は、正解4,800円・作成5,000円
        let d = r.account_diffs.iter().find(|d| d.account == "通信費").unwrap();
        assert_eq!((d.answer_debit, d.produced_debit), (4_800, 5_000));
        assert!(r.account_diffs.iter().any(|d| d.account == "水道光熱費" && d.produced_debit == 0 && d.answer_debit == 7_000));
        // 範囲を空にすると、すべて(開始仕訳は除く)
        assert_eq!(evaluate(&db, &answer, "", "").unwrap().produced_entries, 5);
    }

    #[test]
    fn scoped_evaluation_ignores_unrelated_answer_entries_and_lists_new_ones() {
        let db = temp_db("scoped");
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
        // 作った仕訳: ①正解の仕訳(複合・3行)の一部だけ ②正解にない(まだ入力されていない) 
        let e1 = NewEntry::simple("2026-10-31", "売上", (acc("売掛金"), None), (acc("売上高"), None), 1_000, "taxable_sale", 10, None, None);
        db.add_entry(&e1, "evidence", None, false, None, None).unwrap();
        let e2 = NewEntry::simple("2026-10-20", "新規の支払い", (acc("通信費"), None), (acc("未払金"), None), 500, "taxable_purchase", 10, None, None);
        db.add_entry(&e2, "evidence", None, false, None, None).unwrap();
        let answer = format!(
            "{HEADER}{}\n",
            [
                // 正解の仕訳A(3行): 売掛金1000・売上高1000 は、作った仕訳と重なる。手数料100は、作られていない
                "1,2026/10/31,売掛金,,,,対象外,,1000,0,売上高,,,,課税売上 10%,,1000,90,A,,,,,,,,",
                "1,2026/10/31,支払手数料,,,,課税仕入 10%,,100,9,,,,,,,0,0,A,,,,,,,,",
                // 正解の仕訳B: 作った仕訳と重ならない(別の資料のもの)
                "2,2026/10/05,水道光熱費,,,,課税仕入 10%,,7000,636,未払金,,,,対象外,,7000,0,B,,,,,,,,",
            ]
            .join("\n")
        );
        let r = evaluate(&db, &answer, "2026-10-01", "2026-10-31").unwrap();
        assert_eq!(r.touched_entries, 1, "重なる正解の仕訳は、Aだけ");
        assert_eq!((r.touched_lines, r.touched_matched), (3, 2), "Aの3行のうち、2行が一致(借方の売掛金1000と、貸方の売上高1000)");
        assert_eq!(r.touched_missing.len(), 1);
        assert!(r.touched_missing[0].contains("支払手数料"), "{:?}", r.touched_missing);
        assert_eq!(r.new_entries.len(), 1);
        assert!(r.new_entries[0].contains("新規の支払い"), "{:?}", r.new_entries);
    }

    #[test]
    fn ics_journal_csv_can_be_the_answer_and_import_can_stop_at_a_date() {
        let db = temp_db("ics");
        db.import_ics_accounts(&[(101, "現　　　　　金".into()), (411, "売　　上　　高".into())]).unwrap();
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
        let ics = "\"日付\",\"決修\",\"伝票番号\",\"借方ｺｰﾄﾞ\",\"借方名称\",\"借方枝番\",\"借方枝番摘要\",\"貸方ｺｰﾄﾞ\",\"貸方名称\",\"貸方枝番\",\"貸方枝番摘要\",\"金額\",\"摘要\",\"税区分\"\n\
            2026/09/30,0,,101,現　　　　　金,,,411,売　　上　　高,,,1100,九月売上,11\n\
            2026/10/31,0,,101,現　　　　　金,,,411,売　　上　　高,,,2200,十月売上,11\n";
        // 作った仕訳(証憑から): 10/31の現金/売上高 2,200円
        let e = NewEntry::simple("2026-10-31", "t", (acc("現金"), None), (acc("売上高"), None), 2_200, "taxable_sale", 10, None, None);
        db.add_entry(&e, "evidence", None, false, None, None).unwrap();
        // ICSの仕訳CSVが、正解になる(科目名は、ICSの科目コードの対応づけから、Lumoraの科目名になる)
        let r = evaluate(&db, ics, "2026-10-01", "2026-10-31").unwrap();
        assert_eq!((r.answer_entries, r.produced_entries), (1, 1));
        assert_eq!((r.matched_strict, r.exact_entries, r.tax_mismatches), (2, 1, 0), "ICSの正解では、税区分は比べない");
        // 取込は、「この日付まで」で止められる
        let client = crate::registry::Client {
            id: 1,
            name: "t".into(),
            kind: "法人".into(),
            fiscal_end_month: 3,
            evidence_dir: String::new(),
            client_code: String::new(),
            software: String::new(),
            period_from: String::new(),
            period_to: String::new(),
        };
        let db2 = temp_db("ics2");
        db2.import_ics_accounts(&[(101, "現　　　　　金".into()), (411, "売　　上　　高".into())]).unwrap();
        let pv = crate::ics::journal::preview(&db2, ics, Some("2026-09-30")).unwrap();
        assert_eq!((pv.entries, pv.date_to.as_str()), (1, "2026-09-30"));
        let res = crate::ics::journal::import_journal(&db2, &client, ics, false, Some("2026-09-30")).unwrap();
        assert_eq!(res.imported, 1);
        assert!(crate::ics::journal::preview(&db2, ics, Some("2026-05-31")).is_err());
    }

    #[test]
    fn counts_tax_code_mismatch_on_matched_lines() {
        let db = temp_db("evaltax");
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
        // 作られた仕訳は、対象外のまま(借方の通信費)。正解は課税仕入
        let e = NewEntry::simple("2026-10-15", "t", (acc("通信費"), None), (acc("未払金"), None), 1_000, "out_of_scope", 0, None, None);
        db.add_entry(&e, "evidence", None, false, None, None).unwrap();
        let answer = format!("{HEADER}1,2026/10/15,通信費,,,,課税仕入 10%,,1000,90,未払金,,,,対象外,,1000,0,x,,,,,,,,\n");
        let r = evaluate(&db, &answer, "", "").unwrap();
        assert_eq!((r.matched_strict, r.tax_mismatches), (2, 1));
    }
}
