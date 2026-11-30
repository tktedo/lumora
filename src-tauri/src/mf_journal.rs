//! マネーフォワード クラウド会計の仕訳(仕訳帳のエクスポートCSV・27列)を、Lumoraに取り込む。
//!
//! - 同じ「取引No」の行を、1つの仕訳(複合仕訳)にまとめる
//! - 「MF仕訳タイプ」が開始仕訳の行は、取り込まない(開始残高は、別に取り込む)
//! - 税区分(正式名称・略称どちらでも)・インボイス(80%控除など)・MFの税額を引き継ぐ。
//!   ただし、インボイスが「80%控除」などの経過措置の行は、MFの税額が「控除後の税額」なので使わず、
//!   金額から全体の消費税を計算し直す(控除の割合は、Lumoraが日付から決めて、あとで掛ける)
//! - 科目名がMFと違うだけ(「備品消耗品費」と「備品・消耗品費」など)の科目は、Lumoraの科目名をMFに合わせる。
//!   Lumoraにない科目は、同じ分類の科目を手本に作る。補助科目は、なければ作る
//! - 取り込んだ仕訳は確定済み(source = "mf")で、MFへの出力の対象にしない(MFにすでにあるため)。
//!   取り込み直すと、前回の取込分をすべて置き換える

use crate::db::{transitional_pct, Db, NewEntry, NewLine};
use crate::ics::{decode_text, split_csv};
use rusqlite::params;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};

pub const SOURCE: &str = "mf";

#[derive(Serialize, Debug, Default)]
pub struct Preview {
    /// 取り込む仕訳の数(取引Noの数)
    pub entries: usize,
    /// 取り込む行の数
    pub rows: usize,
    /// 開始仕訳なので取り込まない行の数
    pub skipped_opening_rows: usize,
    pub date_from: String,
    pub date_to: String,
    /// Lumoraにないので作る科目(例: 「食材仕入高(当期仕入高)」)
    pub new_accounts: Vec<String>,
    /// Lumoraの科目名をMFに合わせる(例: 「備品・消耗品費 → 備品消耗品費」)
    pub renamed_accounts: Vec<String>,
    /// 作る補助科目の数
    pub new_subs: usize,
    /// 変換できなかった税区分名(「対象外」として取り込む)
    pub unknown_tax: Vec<String>,
    /// すでに取り込み済みで、置き換わるMF仕訳の数
    pub existing: usize,
    /// 確認してほしい点(例: 日付から決まる控除割合と、MFのインボイス欄が違う行)
    pub warnings: Vec<String>,
}

#[derive(Serialize, Debug, Default)]
pub struct ImportResult {
    pub entries: usize,
    pub rows: usize,
    pub replaced: usize,
    pub created_accounts: usize,
    pub renamed_accounts: usize,
    pub created_subs: usize,
    /// 取り込めなかった仕訳の数と、その理由(先頭の数件)
    pub skipped: usize,
    pub skipped_reasons: Vec<String>,
    pub unknown_tax: Vec<String>,
    pub warnings: Vec<String>,
}

pub(crate) struct RawLine {
    pub(crate) side: &'static str,
    pub(crate) account: String,
    pub(crate) sub: Option<String>,
    pub(crate) amount: i64,
    pub(crate) tax_name: String,
    pub(crate) invoice: String,
    pub(crate) tax_amount: i64,
}

pub(crate) struct RawEntry {
    /// CSVの行数(取引Noが同じ行の数)
    pub(crate) rows: usize,
    pub(crate) date: String,
    pub(crate) descs: Vec<String>,
    pub(crate) closing: bool,
    pub(crate) lines: Vec<RawLine>,
}

pub(crate) struct Parsed {
    pub(crate) entries: Vec<RawEntry>,
    pub(crate) rows: usize,
    pub(crate) skipped_opening_rows: usize,
}

/// 列名から位置を引く
struct Cols(HashMap<String, usize>);
impl Cols {
    fn get<'a>(&self, row: &'a [String], name: &str) -> &'a str {
        self.0.get(name).and_then(|i| row.get(*i)).map(|s| s.trim()).unwrap_or("")
    }
}

fn parse_num(s: &str) -> i64 {
    s.trim().replace(',', "").parse().unwrap_or(0)
}

/// 「2026/06/01」→「2026-06-01」
fn parse_date(s: &str) -> Result<String, String> {
    let p: Vec<&str> = s.trim().split(['/', '-']).collect();
    if p.len() != 3 {
        return Err(format!("取引日の形式が不正です: {s}"));
    }
    let (y, m, d): (i64, i64, i64) = (
        p[0].parse().map_err(|_| format!("取引日が不正です: {s}"))?,
        p[1].parse().map_err(|_| format!("取引日が不正です: {s}"))?,
        p[2].parse().map_err(|_| format!("取引日が不正です: {s}"))?,
    );
    Ok(format!("{y:04}-{m:02}-{d:02}"))
}

pub(crate) fn parse(text: &str) -> Result<Parsed, String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = lines.next().ok_or("ファイルが空です")?;
    let h = split_csv(header);
    let cols = Cols(h.iter().enumerate().map(|(i, n)| (n.trim().to_string(), i)).collect());
    for need in ["取引No", "取引日", "借方勘定科目", "借方金額(円)", "貸方勘定科目", "貸方金額(円)"] {
        if !cols.0.contains_key(need) {
            return Err(format!("MFの仕訳帳のCSVの形式ではありません(「{need}」の列がありません)"));
        }
    }
    let mut out = Parsed { entries: Vec::new(), rows: 0, skipped_opening_rows: 0 };
    let mut current: Option<(String, RawEntry)> = None;
    let flush = |cur: &mut Option<(String, RawEntry)>, out: &mut Parsed| {
        if let Some((_, e)) = cur.take() {
            if !e.lines.is_empty() {
                out.entries.push(e);
            }
        }
    };
    for line in lines {
        let r = split_csv(line);
        if r.len() < 6 {
            continue;
        }
        let kind = cols.get(&r, "MF仕訳タイプ");
        if kind.contains("開始仕訳") {
            out.skipped_opening_rows += 1;
            continue;
        }
        let no = cols.get(&r, "取引No").to_string();
        let same = matches!(&current, Some((n, _)) if !no.is_empty() && *n == no);
        if !same {
            flush(&mut current, &mut out);
            current = Some((
                no,
                RawEntry {
                    rows: 0,
                    date: parse_date(cols.get(&r, "取引日"))?,
                    descs: Vec::new(),
                    closing: false,
                    lines: Vec::new(),
                },
            ));
        }
        let (_, e) = current.as_mut().unwrap();
        e.rows += 1;
        out.rows += 1;
        let desc = cols.get(&r, "摘要");
        if !desc.is_empty() && !e.descs.iter().any(|d| d == desc) {
            e.descs.push(desc.to_string());
        }
        if !cols.get(&r, "決算整理仕訳").is_empty() {
            e.closing = true;
        }
        for (side, prefix) in [("debit", "借方"), ("credit", "貸方")] {
            let account = cols.get(&r, &format!("{prefix}勘定科目"));
            let amount = parse_num(cols.get(&r, &format!("{prefix}金額(円)")));
            if account.is_empty() || amount <= 0 {
                continue;
            }
            let sub = cols.get(&r, &format!("{prefix}補助科目"));
            e.lines.push(RawLine {
                side,
                account: account.to_string(),
                sub: if sub.is_empty() { None } else { Some(sub.to_string()) },
                amount,
                tax_name: cols.get(&r, &format!("{prefix}税区分")).to_string(),
                invoice: cols.get(&r, &format!("{prefix}インボイス")).to_string(),
                tax_amount: parse_num(cols.get(&r, &format!("{prefix}税額"))),
            });
        }
    }
    flush(&mut current, &mut out);
    if out.entries.is_empty() {
        return Err("取り込める仕訳が見つかりませんでした".into());
    }
    Ok(out)
}

/// MFの税区分名(正式名称・略称)を、Lumoraの税区分に変換する。戻り値は (税区分, 税率, 変換できたか)
pub(crate) fn map_tax(name: &str, side: &str) -> (&'static str, i64, bool) {
    let n = name.trim();
    if n.is_empty() || n == "不明" {
        return ("out_of_scope", 0, true);
    }
    let rate = if n.contains("(軽)8%") || n.contains("軽減") || n.contains("8%") { 8 } else { 10 };
    let ret = n.contains("返還");
    let code = if n.contains("対象外") || n.contains("不課税") {
        "out_of_scope"
    } else if n.contains('非') && n.contains('売') {
        "nontax_sale"
    } else if n.contains('非') && n.contains('仕') {
        "nontax_purchase"
    } else if n.contains('課') && n.contains('売') {
        if ret { "sale_return" } else { "taxable_sale" }
    } else if n.contains('課') && n.contains('仕') {
        if ret { "purchase_return" } else { "taxable_purchase" }
    } else {
        return ("out_of_scope", 0, false);
    };
    // 税区分と、借方・貸方の合わない組(貸方の「課税仕入」=仕入返還など)は、返還の区分に読み替える
    let code = match (code, side) {
        ("taxable_sale", "debit") => "sale_return",
        ("sale_return", "credit") => "taxable_sale",
        ("taxable_purchase", "credit") => "purchase_return",
        ("purchase_return", "debit") => "taxable_purchase",
        (c, _) => c,
    };
    let taxable = matches!(code, "taxable_sale" | "taxable_purchase" | "sale_return" | "purchase_return");
    (code, if taxable { rate } else { 0 }, true)
}

/// 空白・中点を除いた科目名(「備品消耗品費」と「備品・消耗品費」を同じものとみなす)
fn squash(name: &str) -> String {
    name.chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}' && *c != '・' && *c != '･').collect()
}

/// MFにあってLumoraにない科目の、分類を推定する(同じ分類の科目を手本に作る)
fn guess_category(name: &str) -> &'static str {
    if name.contains("売上") || name == "家事消費" {
        "売上高"
    } else if name.contains("仕入") || name == "外注費" {
        "当期仕入高"
    } else {
        "販売費及び一般管理費"
    }
}

/// 科目の解決方法
enum Resolution {
    Exact(i64),
    /// (Lumoraの科目ID, Lumoraでの今の名前)。名前をMFに合わせる
    Rename(i64, String),
    /// 作る(分類)
    Create(&'static str),
}

/// 「この日付まで」の指定があれば、それより後の仕訳を除く(空なら、すべて)
fn limit_until(mut parsed: Parsed, until: Option<&str>) -> Result<Parsed, String> {
    if let Some(u) = until.map(|u| u.trim()).filter(|u| !u.is_empty()) {
        parsed.entries.retain(|e| e.date.as_str() <= u);
        parsed.rows = parsed.entries.iter().map(|e| e.rows).sum();
        if parsed.entries.is_empty() {
            return Err(format!("{u} までの仕訳がありません"));
        }
    }
    Ok(parsed)
}

fn resolve_accounts(db: &Db, parsed: &Parsed) -> Result<Vec<(String, Resolution)>, String> {
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let mut names: BTreeSet<&str> = BTreeSet::new();
    for e in &parsed.entries {
        for l in &e.lines {
            names.insert(l.account.as_str());
        }
    }
    let mut out = Vec::new();
    for name in names {
        if let Some(a) = accounts.iter().find(|a| a.name == name) {
            out.push((name.to_string(), Resolution::Exact(a.id)));
            continue;
        }
        let sq = squash(name);
        let similar: Vec<_> = accounts.iter().filter(|a| squash(&a.name) == sq).collect();
        if similar.len() == 1 {
            out.push((name.to_string(), Resolution::Rename(similar[0].id, similar[0].name.clone())));
        } else {
            out.push((name.to_string(), Resolution::Create(guess_category(name))));
        }
    }
    Ok(out)
}

/// インボイス欄の控除割合。「80%控除」→80、「控除なし」→0、経過措置でなければ None
fn transitional_label(invoice: &str) -> Option<i64> {
    let v = invoice.trim();
    if v == "控除なし" {
        return Some(0);
    }
    if !v.contains("控除") {
        return None;
    }
    v.split('%').next().and_then(|n| n.trim().parse().ok())
}

/// 日付から決まる控除割合と、MFのインボイス欄が違う行(MFは欄の値で計算するので、Lumoraの試算表と数字がずれる)
fn mismatch_warnings(parsed: &Parsed) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut count = 0;
    for e in &parsed.entries {
        for l in &e.lines {
            let Some(label) = transitional_label(&l.invoice) else { continue };
            let legal = transitional_pct(&e.date);
            if label != legal {
                count += 1;
                if out.len() < 10 {
                    out.push(format!(
                        "{} {} {}円: インボイス欄は{label}%控除ですが、日付から決まる控除割合は{legal}%です(Lumoraは日付で計算します)",
                        e.date, l.account, l.amount
                    ));
                }
            }
        }
    }
    if count > out.len() {
        out.push(format!("ほか {}行", count - out.len()));
    }
    out
}

fn unknown_tax_names(parsed: &Parsed) -> Vec<String> {
    let mut set = BTreeSet::new();
    for e in &parsed.entries {
        for l in &e.lines {
            if !map_tax(&l.tax_name, l.side).2 {
                set.insert(l.tax_name.clone());
            }
        }
    }
    set.into_iter().collect()
}

fn existing_count(db: &Db) -> Result<usize, String> {
    let n: i64 = db
        .conn
        .query_row("SELECT COUNT(*) FROM entries WHERE source = ?1", params![SOURCE], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    Ok(n as usize)
}

pub fn preview(db: &Db, text: &str, until: Option<&str>) -> Result<Preview, String> {
    let parsed = limit_until(parse(text)?, until)?;
    let resolution = resolve_accounts(db, &parsed)?;
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let subs = db.sub_accounts().map_err(|e| e.to_string())?;
    let mut p = Preview {
        entries: parsed.entries.len(),
        rows: parsed.rows,
        skipped_opening_rows: parsed.skipped_opening_rows,
        existing: existing_count(db)?,
        unknown_tax: unknown_tax_names(&parsed),
        warnings: mismatch_warnings(&parsed),
        ..Default::default()
    };
    let dates: Vec<&str> = parsed.entries.iter().map(|e| e.date.as_str()).collect();
    p.date_from = dates.iter().min().copied().unwrap_or("").to_string();
    p.date_to = dates.iter().max().copied().unwrap_or("").to_string();
    let mut account_ids: HashMap<&str, Option<i64>> = HashMap::new();
    for (name, res) in &resolution {
        match res {
            Resolution::Exact(id) => {
                account_ids.insert(name, Some(*id));
            }
            Resolution::Rename(id, old) => {
                account_ids.insert(name, Some(*id));
                p.renamed_accounts.push(format!("{old} → {name}"));
            }
            Resolution::Create(cat) => {
                account_ids.insert(name, None);
                p.new_accounts.push(format!("{name}({cat})"));
            }
        }
    }
    let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
    for e in &parsed.entries {
        for l in &e.lines {
            let Some(sub) = l.sub.as_deref() else { continue };
            let exists = account_ids
                .get(l.account.as_str())
                .copied()
                .flatten()
                .map(|id| subs.iter().any(|s| s.account_id == id && s.name == sub))
                .unwrap_or(false);
            if !exists && seen.insert((l.account.as_str(), sub)) {
                p.new_subs += 1;
            }
        }
    }
    let _ = accounts;
    Ok(p)
}

pub fn import(db: &Db, text: &str, until: Option<&str>) -> Result<ImportResult, String> {
    // 1件ごとのディスクへの書き込みの待ちが、取込を遅くする(1,500件で1分以上)。
    // 取込の間だけ待たないようにして、終わったら元に戻す(取込は、やり直せる)
    let previous: i64 = db.conn.query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap_or(2);
    let _ = db.conn.execute_batch("PRAGMA synchronous = OFF");
    let result = import_inner(db, text, until);
    let _ = db.conn.execute_batch(&format!("PRAGMA synchronous = {previous}"));
    result
}

fn import_inner(db: &Db, text: &str, until: Option<&str>) -> Result<ImportResult, String> {
    let parsed = limit_until(parse(text)?, until)?;
    let s = |e: rusqlite::Error| e.to_string();
    let mut result = ImportResult {
        rows: parsed.rows,
        unknown_tax: unknown_tax_names(&parsed),
        warnings: mismatch_warnings(&parsed),
        ..Default::default()
    };

    // 1. 科目: 名前を合わせる・作る
    let mut account_ids: HashMap<String, i64> = HashMap::new();
    for (name, res) in resolve_accounts(db, &parsed)? {
        let id = match res {
            Resolution::Exact(id) => id,
            Resolution::Rename(id, _) => {
                db.conn.execute("UPDATE accounts SET name = ?2 WHERE id = ?1", params![id, name]).map_err(s)?;
                result.renamed_accounts += 1;
                id
            }
            Resolution::Create(category) => {
                // 同じ分類の科目を手本に(区分・税区分の既定値を引き継ぐ)。分類に科目がなければ、販売費及び一般管理費
                let template: Option<i64> = db
                    .conn
                    .query_row(
                        "SELECT id FROM accounts WHERE category = ?1 ORDER BY sort_order DESC, id DESC LIMIT 1",
                        params![category],
                        |r| r.get(0),
                    )
                    .ok()
                    .or_else(|| {
                        db.conn
                            .query_row(
                                "SELECT id FROM accounts WHERE category = '販売費及び一般管理費' ORDER BY sort_order DESC, id DESC LIMIT 1",
                                [],
                                |r| r.get(0),
                            )
                            .ok()
                    });
                let template = template.ok_or_else(|| format!("科目「{name}」の手本になる科目が見つかりません"))?;
                db.conn
                    .execute(
                        "INSERT INTO accounts (name, report, category, statement_item, tax_class, search_key, sort_order)
                         SELECT ?2, report, category, statement_item, tax_class, '', sort_order FROM accounts WHERE id = ?1",
                        params![template, name],
                    )
                    .map_err(s)?;
                result.created_accounts += 1;
                let id = db.conn.last_insert_rowid();
                db.ensure_account_codes().map_err(s)?;
                id
            }
        };
        account_ids.insert(name, id);
    }

    // 2. 補助科目
    let mut subs: HashMap<(i64, String), i64> = db
        .sub_accounts()
        .map_err(s)?
        .into_iter()
        .map(|x| ((x.account_id, x.name), x.id))
        .collect();

    // 3. 前回のMF取込を消してから、仕訳を入れる(締めた期の仕訳が含まれるときは置き換えない)
    db.check_source_unlocked(SOURCE)?;
    result.replaced = existing_count(db)?;
    if result.replaced > 0 {
        db.conn
            .execute("DELETE FROM entry_lines WHERE entry_id IN (SELECT id FROM entries WHERE source = ?1)", params![SOURCE])
            .map_err(s)?;
        db.conn.execute("DELETE FROM entries WHERE source = ?1", params![SOURCE]).map_err(s)?;
    }

    let mut ids: Vec<i64> = Vec::new();
    for e in &parsed.entries {
        let description = e.descs.first().cloned().unwrap_or_default();
        let note = if e.descs.len() > 1 { Some(format!("MF取込・摘要: {}", e.descs.join(" / "))) } else { None };
        let mut lines: Vec<NewLine> = Vec::new();
        let mut failed: Option<String> = None;
        for l in &e.lines {
            let account_id = account_ids[&l.account];
            let sub_id = match &l.sub {
                None => None,
                Some(name) => {
                    let key = (account_id, name.clone());
                    match subs.get(&key) {
                        Some(id) => Some(*id),
                        None => match db.add_sub_account(account_id, name) {
                            Ok(id) => {
                                subs.insert(key, id);
                                result.created_subs += 1;
                                Some(id)
                            }
                            Err(err) => {
                                failed = Some(err);
                                None
                            }
                        },
                    }
                }
            };
            let (code, rate, _) = map_tax(&l.tax_name, l.side);
            let taxable = matches!(code, "taxable_sale" | "taxable_purchase" | "sale_return" | "purchase_return");
            let purchase = matches!(code, "taxable_purchase" | "purchase_return");
            // 税額は、MFが計算した値を使う(0のときは、Lumoraの自動計算)。
            // ただし、経過措置(80%控除など)の行は、MFの税額が「控除後の税額」なので使わず、全体の消費税を計算し直す
            let transitional = transitional_label(&l.invoice).is_some();
            let tax_amount =
                if taxable && !transitional && l.tax_amount > 0 && l.tax_amount <= l.amount { Some(l.tax_amount) } else { None };
            // インボイス: 「適格」・空欄は登録事業者、「80%控除」などは未登録(経過措置)
            let invoice_status = if purchase {
                Some(if l.invoice.contains("控除") { "unregistered" } else { "registered" }.to_string())
            } else {
                None
            };
            lines.push(NewLine {
                side: l.side.to_string(),
                account_id,
                sub_id,
                amount: l.amount,
                tax_code: code.to_string(),
                tax_rate: rate,
                tax_amount,
                invoice_status,
            });
        }
        if failed.is_none() {
            let entry = NewEntry { date: e.date.clone(), description: description.clone(), lines };
            match db.add_entry(&entry, SOURCE, None, false, None, note.as_deref()) {
                Ok(id) => {
                    if e.closing {
                        db.set_closing(id, true).map_err(s)?;
                    }
                    ids.push(id);
                    continue;
                }
                Err(err) => failed = Some(err),
            }
        }
        result.skipped += 1;
        if result.skipped_reasons.len() < 20 {
            result.skipped_reasons.push(format!("{} {}: {}", e.date, description, failed.unwrap_or_default()));
        }
    }
    db.confirm_entries(&ids).map_err(s)?;
    result.entries = ids.len();
    Ok(result)
}

fn read(path: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    Ok(decode_text(&bytes))
}

pub fn preview_file(db: &Db, path: &str, until: Option<&str>) -> Result<Preview, String> {
    preview(db, &read(path)?, until)
}

pub fn import_file(db: &Db, path: &str, until: Option<&str>) -> Result<ImportResult, String> {
    import(db, &read(path)?, until)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> Db {
        let path = std::env::temp_dir().join(format!("kaikei_mfjournal_{name}_{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Db::open(&path).unwrap()
    }

    const HEADER: &str = "取引No,取引日,借方勘定科目,借方補助科目,借方部門,借方取引先,借方税区分,借方インボイス,借方金額(円),借方税額,貸方勘定科目,貸方補助科目,貸方部門,貸方取引先,貸方税区分,貸方インボイス,貸方金額(円),貸方税額,摘要,仕訳メモ,タグ,MF仕訳タイプ,決算整理仕訳,作成日時,作成者,最終更新日時,最終更新者\n";

    fn csv(rows: &[&str]) -> String {
        format!("{HEADER}{}\n", rows.join("\n"))
    }

    #[test]
    fn tax_names_are_mapped_for_both_notations() {
        assert_eq!(map_tax("課税売上 10%", "credit"), ("taxable_sale", 10, true));
        assert_eq!(map_tax("課売 10%", "credit"), ("taxable_sale", 10, true));
        assert_eq!(map_tax("課税仕入 (軽)8%", "debit"), ("taxable_purchase", 8, true));
        assert_eq!(map_tax("課仕 (軽)8%", "debit"), ("taxable_purchase", 8, true));
        assert_eq!(map_tax("非課税仕入", "debit"), ("nontax_purchase", 0, true));
        assert_eq!(map_tax("非課税売上", "credit"), ("nontax_sale", 0, true));
        assert_eq!(map_tax("対象外", "debit"), ("out_of_scope", 0, true));
        assert_eq!(map_tax("対象外仕入", "debit"), ("out_of_scope", 0, true));
        assert_eq!(map_tax("", "debit"), ("out_of_scope", 0, true));
        // 貸方の「課税仕入」=仕入返還、借方の「課税売上」=売上返還
        assert_eq!(map_tax("課税仕入 10%", "credit").0, "purchase_return");
        assert_eq!(map_tax("課税売上 10%", "debit").0, "sale_return");
        // 変換できない名前は対象外にして、変換できなかったと伝える
        assert_eq!(map_tax("輸出免税", "credit"), ("out_of_scope", 0, false));
    }

    #[test]
    fn imports_compound_entries_opening_skip_and_tax() {
        let db = temp_db("import");
        let text = csv(&[
            // 開始仕訳は取り込まない
            "1,2026/06/01,現金,,,,対象外,,100,0,資本金,,,,対象外,,100,0,,,,開始仕訳,,,,,",
            // 複合仕訳(取引No 2): 借方2行・貸方1行
            "2,2026/10/31,売掛金,楽天グループ㈱,,,対象外,,1200,0,売上高,宿泊,,,課税売上 10%,,2300,100,楽天売上,,,,,,,,",
            "2,2026/10/31,支払手数料,楽天手数料,,,課税仕入 10%,80%控除,1100,7,,,,,,,0,0,手数料,,,,,,,,",
            // 食材(軽減8%)。MFの税額を引き継ぐ
            "3,2026/10/31,食材仕入高,,,,課税仕入 (軽)8%,,1080,80,買掛金,,,,対象外,,1080,0,食材,,,,,,,,",
            // 決算整理
            "4,2027/05/31,減価償却費,,,,対象外,,50,0,減価償却累計額,,,,対象外,,50,0,償却,,,,1,,,,",
        ]);
        let p = preview(&db, &text, None).unwrap();
        assert_eq!((p.entries, p.rows, p.skipped_opening_rows), (3, 4, 1));
        assert_eq!((p.date_from.as_str(), p.date_to.as_str()), ("2026-10-31", "2027-05-31"));
        assert_eq!(p.new_accounts, vec!["食材仕入高(当期仕入高)".to_string()], "標準にない科目だけ");
        assert_eq!(p.new_subs, 3, "楽天グループ㈱・宿泊・楽天手数料(小口現金のような初期の補助科目は除く)");
        assert!(p.unknown_tax.is_empty());

        let r = import(&db, &text, None).unwrap();
        assert_eq!((r.entries, r.skipped, r.created_accounts), (3, 0, 1), "{:?}", r.skipped_reasons);
        let list: Vec<_> = db.entries().unwrap().into_iter().filter(|e| e.source == "mf").collect();
        assert_eq!(list.len(), 3);
        assert!(list.iter().all(|e| e.confirmed), "確定済み");
        let compound = list.iter().find(|e| e.description == "楽天売上").unwrap();
        assert_eq!(compound.lines.len(), 3);
        // 売上の税額は、MFの値(100)を使う
        assert_eq!(compound.lines.iter().find(|l| l.account == "売上高").unwrap().tax_amount, 100);
        let fee = compound.lines.iter().find(|l| l.account == "支払手数料").unwrap();
        // 80%控除の行のMFの税額(7)は、控除後の税額なので使わず、金額1100から全体の消費税(100)を計算し直す
        assert_eq!((fee.tax_code.as_str(), fee.tax_rate, fee.tax_amount), ("taxable_purchase", 10, 100));
        assert_eq!(fee.invoice_status.as_deref(), Some("unregistered"), "80%控除は未登録(経過措置)");
        // 2026/10/31は、日付から決まる控除割合が70%なので、80%控除の欄とは合わない
        assert_eq!(p.warnings.len(), 1, "{:?}", p.warnings);
        assert!(p.warnings[0].contains("80%控除") && p.warnings[0].contains("70%"), "{:?}", p.warnings);
        assert_eq!(r.warnings, p.warnings);
        let sale = compound.lines.iter().find(|l| l.account == "売上高").unwrap();
        assert_eq!((sale.tax_code.as_str(), sale.tax_amount), ("taxable_sale", 100));
        assert_eq!(transitional_label("80%控除"), Some(80));
        assert_eq!(transitional_label("控除なし"), Some(0));
        assert_eq!(transitional_label("適格"), None);
        assert_eq!(transitional_label(""), None);
        let food = list.iter().find(|e| e.description == "食材").unwrap();
        assert_eq!(food.lines[0].tax_rate, 8);
        assert_eq!(food.lines[0].invoice_status.as_deref(), Some("registered"), "空欄は適格");
        let dep = list.iter().find(|e| e.description == "償却").unwrap();
        assert!(dep.closing, "決算整理仕訳");

        // 取り込み直すと置き換わり、増えない
        let again = import(&db, &text, None).unwrap();
        assert_eq!((again.replaced, again.entries, again.created_accounts), (3, 3, 0));
        assert_eq!(db.entries().unwrap().into_iter().filter(|e| e.source == "mf").count(), 3);
    }

    #[test]
    fn renames_similar_account_and_skips_invalid_entries() {
        let db = temp_db("rename");
        let text = csv(&[
            "1,2026/10/01,備品消耗品費,,,,課税仕入 10%,,110,10,現金,,,,対象外,,110,0,文具,,,,,,,,",
            // 同じ科目が借方と貸方にあるので、検証で、取り込めない
            "2,2026/10/02,現金,,,,対象外,,5,0,現金,,,,対象外,,5,0,不正,,,,,,,,",
        ]);
        let p = preview(&db, &text, None).unwrap();
        assert_eq!(p.renamed_accounts, vec!["備品・消耗品費 → 備品消耗品費".to_string()]);
        let r = import(&db, &text, None).unwrap();
        assert_eq!((r.entries, r.skipped, r.renamed_accounts), (1, 1, 1));
        assert!(r.skipped_reasons[0].contains("不正"), "{:?}", r.skipped_reasons);
        assert!(db.accounts().unwrap().iter().any(|a| a.name == "備品消耗品費"));
        assert!(!db.accounts().unwrap().iter().any(|a| a.name == "備品・消耗品費"));
    }

    #[test]
    fn until_date_limits_the_import() {
        let db = temp_db("until");
        let text = csv(&[
            "2,2026/09/30,現金,,,,対象外,,100,0,売上高,,,,課税売上 10%,,100,10,九月,,,,,,,,",
            "3,2026/10/31,現金,,,,対象外,,200,0,売上高,,,,課税売上 10%,,200,20,十月,,,,,,,,",
        ]);
        let p = preview(&db, &text, Some("2026-09-30")).unwrap();
        assert_eq!((p.entries, p.rows, p.date_to.as_str()), (1, 1, "2026-09-30"));
        let r = import(&db, &text, Some("2026-09-30")).unwrap();
        assert_eq!(r.entries, 1);
        assert_eq!(db.entries().unwrap().into_iter().filter(|e| e.source == "mf").count(), 1);
        assert!(preview(&db, &text, Some("2026-05-31")).is_err(), "その日付までの仕訳がなければ、エラー");
        // 空欄なら、すべて取り込む
        assert_eq!(preview(&db, &text, Some("")).unwrap().entries, 2);
    }

    #[test]
    fn wrong_format_is_rejected() {
        let db = temp_db("format");
        assert!(preview(&db, "a,b,c\n1,2,3\n", None).is_err());
        assert!(import(&db, &csv(&[]), None).is_err());
    }

    /// 環境変数 MF_OPENING_CSV(開始残高)と MF_JOURNAL_CSV(仕訳帳)に、MFのエクスポートを指定すると、通しで確認する
    #[test]
    fn real_mf_journal_csv() {
        let (Ok(opening), Ok(journal)) = (std::env::var("MF_OPENING_CSV"), std::env::var("MF_JOURNAL_CSV")) else { return };
        let db = temp_db("real");
        let client = crate::registry::Client {
            id: 1,
            name: "テスト".into(),
            kind: "法人".into(),
            fiscal_end_month: 5,
            evidence_dir: String::new(),
            client_code: String::new(),
            software: String::new(),
            period_from: "2026-06-01".into(),
            period_to: "2027-05-31".into(),
        };
        crate::mf_opening::import_file(&db, &client, &opening).unwrap();
        let p = preview_file(&db, &journal, None).unwrap();
        println!("preview: {p:?}");
        assert!(p.new_accounts.iter().all(|a| !a.starts_with("原材料")), "開始残高で作った科目は、そのまま使う");
        let r = import_file(&db, &journal, None).unwrap();
        println!("import: entries={} rows={} skipped={} created_accounts={} renamed={} created_subs={} unknown_tax={:?}",
            r.entries, r.rows, r.skipped, r.created_accounts, r.renamed_accounts, r.created_subs, r.unknown_tax);
        for reason in &r.skipped_reasons {
            println!("  skipped: {reason}");
        }
        assert_eq!(r.entries + r.skipped, p.entries);
        // 取り込んだ仕訳の、貸借の合計が一致する
        let (mut dr, mut cr) = (0i64, 0i64);
        for e in db.entries().unwrap().iter().filter(|e| e.source == "mf") {
            for l in &e.lines {
                if l.side == "debit" { dr += l.amount } else { cr += l.amount }
            }
        }
        assert_eq!(dr, cr);
        println!("borrow total: {dr}");
    }
}
