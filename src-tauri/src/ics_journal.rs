//! ICSの仕訳CSV(進行期のデータなど)をLumoraへ取り込む。
//! 取り込んだ仕訳は source = "ics" の確定済み仕訳になり、ICSへの出力対象からは外れる。

use super::*;
use crate::db::REVENUE_CATEGORIES;

const SHOKUCHI: i64 = SHOKUCHI_CODE;

struct JSide {
    code: i64,
    name: String,
    branch: Option<i64>,
    branch_name: String,
}

struct JRow {
    line_no: usize,
    date: String,
    slip: String,
    closing: bool,
    dr: JSide,
    cr: JSide,
    amount: i64,
    desc: String,
    /// 税区分コード(11, 305 など)
    tax_code: String,
    /// 消費税率の表記(内10 / 内８軽 / 非課 / 不課 / 内10 免70 など)
    tax_text: String,
    /// 売仕区分(売/仕)
    kind_hint: String,
    /// 消費税科目(借/貸)
    side_hint: String,
    /// 免税事業者等からの課税仕入れ
    exempt: bool,
}

pub struct Parsed {
    rows: Vec<JRow>,
    pub errors: Vec<String>,
}

/// ICSの和暦(R8.3.1 / H31.4.30)・西暦の日付をYYYY-MM-DDにする
fn parse_date(s: &str) -> Option<String> {
    let s = s.trim();
    let (era, rest) = match s.chars().next()? {
        'R' | 'r' => (2018, &s[1..]),
        'H' | 'h' => (1988, &s[1..]),
        'S' | 's' => (1925, &s[1..]),
        c if c.is_ascii_digit() => (0, s),
        _ => return None,
    };
    let parts: Vec<i64> = rest
        .split(|c| c == '.' || c == '/' || c == '-')
        .map(|p| p.trim().parse().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.len() != 3 || !(1..=12).contains(&parts[1]) || !(1..=31).contains(&parts[2]) {
        return None;
    }
    let year = if era == 0 { parts[0] } else { parts[0] + era };
    Some(format!("{year:04}-{:02}-{:02}", parts[1], parts[2]))
}

/// ICSの仕訳CSV(仕訳日記帳・db仕訳日記帳・インポート用フォーマットのどれでも)を読む
pub fn parse_journal(text: &str) -> Result<Parsed, String> {
    let mut idx: Option<HashMap<String, usize>> = None;
    let mut out = Parsed { rows: Vec::new(), errors: Vec::new() };
    for (n, line) in text.lines().enumerate() {
        let c = split_csv(line);
        let Some(ix) = idx.as_ref() else {
            if c.first().map(|s| s.trim()) == Some("日付") && c.iter().any(|h| h.trim() == "借方ｺｰﾄﾞ") {
                idx = Some(c.iter().enumerate().map(|(i, h)| (h.trim().to_string(), i)).collect());
            }
            continue;
        };
        if c.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        let get = |name: &str| -> String {
            ix.get(name).and_then(|&i| c.get(i)).map(|s| s.trim().to_string()).unwrap_or_default()
        };
        let side = |code: &str, name: &str, br: &str, brn: &str| -> Option<JSide> {
            Some(JSide {
                code: get(code).parse().ok()?,
                name: get(name),
                branch: get(br).parse().ok(),
                branch_name: get(brn),
            })
        };
        let line_no = n + 1;
        let Some(date) = parse_date(&get("日付")) else {
            out.errors.push(format!("{line_no}行目: 日付を読み取れません({})", get("日付")));
            continue;
        };
        let (Some(dr), Some(cr)) = (
            side("借方ｺｰﾄﾞ", "借方名称", "借方枝番", "借方枝番摘要"),
            side("貸方ｺｰﾄﾞ", "貸方名称", "貸方枝番", "貸方枝番摘要"),
        ) else {
            out.errors.push(format!("{line_no}行目: 科目コードを読み取れません"));
            continue;
        };
        let Ok(amount) = get("金額").replace(',', "").parse::<i64>() else {
            out.errors.push(format!("{line_no}行目: 金額を読み取れません({})", get("金額")));
            continue;
        };
        let slip = get("伝票番号");
        let tax_text = get("消費税率");
        let exempt_col = get("免税事業者等");
        out.rows.push(JRow {
            line_no,
            date,
            slip: if slip == "*" { String::new() } else { slip },
            closing: get("決修") == "1",
            dr,
            cr,
            amount,
            desc: get("摘要"),
            tax_code: get("税区分"),
            exempt: tax_text.contains('免') || !(exempt_col.is_empty() || exempt_col == "0"),
            tax_text,
            kind_hint: get("売仕区分"),
            side_hint: get("消費税科目"),
        });
    }
    if idx.is_none() {
        return Err("ICSの仕訳CSVとして読み取れません(「日付」「借方ｺｰﾄﾞ」の見出しがありません)".into());
    }
    Ok(out)
}

fn pl(a: Option<&Account>) -> Option<&Account> {
    a.filter(|a| a.report == "損益計算書")
}

/// 1行の税区分 → (Lumoraの税区分, 税率)
fn row_tax(r: &JRow, dr: Option<&Account>, cr: Option<&Account>) -> (String, i64) {
    let t = &r.tax_text;
    let has_digit = t.chars().any(|c| c.is_ascii_digit() || ('０'..='９').contains(&c));
    // class: 0=対象外 1=課税 2=非課税
    let (class, rate) = if t.contains("非課") {
        (2, 0)
    } else if t.contains("不課") {
        (0, 0)
    } else if has_digit {
        (1, if t.contains('8') || t.contains('８') { 8 } else { 10 })
    } else {
        match r.tax_code.as_str() {
            "" | "4" | "40" => (0, 0),
            "2" => (2, 0),
            "301" | "305" | "306" | "307" | "309" | "211" | "215" | "216" | "217" | "219" => (1, 8),
            _ => (1, 10),
        }
    };
    if class == 0 {
        return ("out_of_scope".into(), 0);
    }
    let revenue = |a: &Account| REVENUE_CATEGORIES.contains(&a.category.as_str());
    // 売上側か仕入側か(売仕区分。なければ損益科目から推定)
    let (purchase, inferred_side) = match (pl(dr), pl(cr)) {
        (Some(d), _) => (!revenue(d), "debit"),
        (None, Some(c)) => (!revenue(c), "credit"),
        _ => (true, "debit"),
    };
    let purchase = match r.kind_hint.as_str() {
        "仕" => true,
        "売" => false,
        _ => purchase,
    };
    let side = match r.side_hint.as_str() {
        "借" => "debit",
        "貸" => "credit",
        _ => inferred_side,
    };
    if class == 2 {
        return (if purchase { "nontax_purchase" } else { "nontax_sale" }.into(), 0);
    }
    let code = match (purchase, side) {
        (true, "debit") => "taxable_purchase",
        (true, _) => "purchase_return",
        (false, "credit") => "taxable_sale",
        (false, _) => "sale_return",
    };
    (code.into(), rate)
}

#[derive(Serialize)]
pub struct MissingAccount {
    pub code: i64,
    pub name: String,
    pub uses: usize,
    /// 同じ区分で作る既存科目の候補(名称からの推定)
    pub template_id: Option<i64>,
    /// どこに出てきた科目かの手がかり(開始残高: 区分・残高・直前の行)。なければ空
    pub hint: String,
}

#[derive(Serialize)]
pub struct JournalPreview {
    pub rows: usize,
    pub entries: usize,
    pub date_from: String,
    pub date_to: String,
    pub missing: Vec<MissingAccount>,
    /// すでに取り込み済みのICS仕訳の件数
    pub existing_ics: i64,
    pub parse_errors: Vec<String>,
}

#[derive(Serialize, Default)]
pub struct JournalImportResult {
    pub imported: usize,
    pub replaced: usize,
    pub errors: Vec<String>,
}

pub struct NewIcsAccount {
    pub code: i64,
    pub name: String,
    pub template_id: i64,
}

/// 新しい科目の区分の手本にする既存科目を推定する。
/// 名称のキーワード → 同じ十の位で近いコードの科目(ICSは近いコードに同じ区分の科目を並べる)の順
pub(super) fn template_for(name: &str, code: i64, accounts: &[Account], resolved: &[(i64, i64)]) -> Option<i64> {
    let n = normalize(name);
    let find = |want: &str| accounts.iter().find(|a| a.name == want).map(|a| a.id);
    let by_keyword = if n.contains("売上") {
        find("売上高")
    } else if n.contains("銀行") || n.contains("預金") {
        find("普通預金")
    } else if n.contains("創業") || n.contains("創立") {
        find("創立費")
    } else if n.contains("開業") {
        find("開業費")
    } else if n.contains("借入") {
        find("長期借入金")
    } else {
        None
    };
    by_keyword.or_else(|| {
        resolved
            .iter()
            .filter(|(c, _)| c / 10 == code / 10 && *c < code)
            .max_by_key(|(c, _)| *c)
            .map(|(_, id)| *id)
    })
}

/// ICSの科目コード → このアプリの科目。対応づけがなければ名称が同じ科目を探す(見つかれば対応づける)
pub(super) fn resolve_code(db: &Db, accounts: &[Account], code: i64, name: &str) -> Result<Option<i64>, String> {
    if let Some(id) = db.account_for_ics_code(code).map_err(|e| e.to_string())? {
        return Ok(Some(id));
    }
    let key = legacy_alias(&normalize(name)).to_string();
    if let Some(a) = accounts.iter().find(|a| normalize(&a.name) == key) {
        db.set_ics_map(a.id, Some(code))?;
        db.conn
            .execute(
                "INSERT OR IGNORE INTO ics_accounts (code, name) VALUES (?1, ?2)",
                params![code, name],
            )
            .map_err(|e| e.to_string())?;
        return Ok(Some(a.id));
    }
    Ok(None)
}

impl Db {
    /// 日付の範囲(from〜to)にある、ICSから取り込んだ仕訳の件数
    pub fn count_ics_entries(&self, from: &str, to: &str) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM entries WHERE source = 'ics' AND date >= ?1 AND date <= ?2",
            params![from, to],
            |r| r.get(0),
        )
    }

    /// 日付の範囲(from〜to)の、ICSから取り込んだ仕訳を消す(範囲の外の期の仕訳は残す)
    fn delete_ics_entries(&self, from: &str, to: &str) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM entry_lines WHERE entry_id IN (SELECT id FROM entries WHERE source = 'ics' AND date >= ?1 AND date <= ?2)",
            params![from, to],
        )?;
        self.conn.execute("DELETE FROM entries WHERE source = 'ics' AND date >= ?1 AND date <= ?2", params![from, to])
    }

    /// ICSにだけある科目を、顧問先の勘定科目として追加する(区分・決算書科目は手本の科目と同じ)
    pub fn add_ics_accounts(&self, items: &[NewIcsAccount]) -> Result<usize, String> {
        let s = |e: rusqlite::Error| e.to_string();
        let mut added = 0;
        for it in items {
            let name = normalize(&it.name);
            let existing: Option<i64> = self
                .conn
                .query_row("SELECT id FROM accounts WHERE name = ?1", params![name], |r| r.get(0))
                .optional()
                .map_err(s)?;
            let account_id = match existing {
                Some(id) => id,
                None => {
                    self.conn
                        .execute(
                            "INSERT INTO accounts (name, report, category, statement_item, tax_class, search_key, sort_order)
                             SELECT ?2, report, category, statement_item, tax_class, search_key, sort_order
                               FROM accounts WHERE id = ?1",
                            params![it.template_id, name],
                        )
                        .map_err(s)?;
                    added += 1;
                    let id = self.conn.last_insert_rowid();
                    self.ensure_account_codes().map_err(s)?; // 手本の科目と同じコードにならないようにする
                    id
                }
            };
            self.set_ics_map(account_id, Some(it.code))?;
            self.claim_ics_code(account_id, it.code).map_err(s)?;
            self.conn
                .execute(
                    "INSERT INTO ics_accounts (code, name) VALUES (?1, ?2)
                     ON CONFLICT(code) DO UPDATE SET name = excluded.name",
                    params![it.code, it.name],
                )
                .map_err(s)?;
        }
        self.ensure_account_codes().map_err(s)?;
        Ok(added)
    }

    /// 枝番(番号と名称)に対応する補助科目。なければ作る
    pub(super) fn sub_for_branch(&self, account_id: i64, branch: i64, name: &str) -> Result<i64, String> {
        let s = |e: rusqlite::Error| e.to_string();
        let by_branch: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM sub_accounts WHERE account_id = ?1 AND ics_branch = ?2",
                params![account_id, branch],
                |r| r.get(0),
            )
            .optional()
            .map_err(s)?;
        if let Some(id) = by_branch {
            return Ok(id);
        }
        let name = if name.is_empty() { format!("枝番{branch}") } else { name.to_string() };
        if let Some(id) = self.sub_by_name(account_id, &name).map_err(s)? {
            self.conn
                .execute(
                    "UPDATE sub_accounts SET ics_branch = ?2 WHERE id = ?1 AND ics_branch IS NULL",
                    params![id, branch],
                )
                .map_err(s)?;
            return Ok(id);
        }
        self.conn
            .execute(
                "INSERT INTO sub_accounts (account_id, name, ics_branch) VALUES (?1, ?2, ?3)",
                params![account_id, name, branch],
            )
            .map_err(s)?;
        Ok(self.conn.last_insert_rowid())
    }
}

/// 取込前の確認: 件数・期間・Lumoraに対応する科目がないICSの科目
/// 「この日付まで」の指定があれば、それより後の行を除く(空なら、すべて)
fn limit_until(mut parsed: Parsed, until: Option<&str>) -> Result<Parsed, String> {
    if let Some(u) = until.map(|u| u.trim()).filter(|u| !u.is_empty()) {
        parsed.rows.retain(|r| r.date.as_str() <= u);
        if parsed.rows.is_empty() {
            return Err(format!("{u} までの仕訳がありません"));
        }
    }
    Ok(parsed)
}

/// 照合の正解として使うために、ICSの仕訳CSVを、仕訳ごとの明細(貸借・科目名・補助科目名・金額)にする。
/// 科目名は、Lumoraの科目名(ICSの科目コードの対応づけから)。諸口の行は含めない
pub fn answer_entries(db: &Db, text: &str) -> Result<Vec<(String, Vec<(String, String, String, i64)>)>, String> {
    let parsed = parse_journal(text)?;
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let mut names: HashMap<i64, String> = HashMap::new();
    let mut out = Vec::new();
    for g in group_rows(&parsed.rows) {
        let first = &parsed.rows[g[0]];
        let mut lines = Vec::new();
        for &i in &g {
            let r = &parsed.rows[i];
            for (side, s) in [("debit", &r.dr), ("credit", &r.cr)] {
                if s.code == SHOKUCHI {
                    continue;
                }
                let name = match names.get(&s.code) {
                    Some(n) => n.clone(),
                    None => {
                        let n = match resolve_code(db, &accounts, s.code, &s.name)? {
                            Some(id) => accounts.iter().find(|a| a.id == id).map(|a| a.name.clone()).unwrap_or_default(),
                            None => normalize(&s.name),
                        };
                        names.insert(s.code, n.clone());
                        n
                    }
                };
                lines.push((side.to_string(), name, s.branch_name.clone(), r.amount));
            }
        }
        out.push((first.date.clone(), lines));
    }
    Ok(out)
}

pub fn preview(db: &Db, text: &str, until: Option<&str>) -> Result<JournalPreview, String> {
    let parsed = limit_until(parse_journal(text)?, until)?;
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let mut used: Vec<(i64, String, usize)> = Vec::new();
    for r in &parsed.rows {
        for s in [&r.dr, &r.cr] {
            if s.code == SHOKUCHI {
                continue;
            }
            match used.iter_mut().find(|u| u.0 == s.code) {
                Some(u) => {
                    u.2 += 1;
                    if u.1.is_empty() {
                        u.1 = s.name.clone();
                    }
                }
                None => used.push((s.code, s.name.clone(), 1)),
            }
        }
    }
    let mut missing = Vec::new();
    let mut resolved: Vec<(i64, i64)> = Vec::new();
    let mut unresolved: Vec<(i64, String, usize)> = Vec::new();
    for (code, name, uses) in used {
        let key = legacy_alias(&normalize(&name)).to_string();
        let id = match db.account_for_ics_code(code).map_err(|e| e.to_string())? {
            Some(id) => Some(id),
            None => accounts.iter().find(|a| normalize(&a.name) == key).map(|a| a.id),
        };
        match id {
            Some(id) => resolved.push((code, id)),
            None => unresolved.push((code, name, uses)),
        }
    }
    let fallback = accounts.iter().find(|a| a.name == "雑費").map(|a| a.id);
    for (code, name, uses) in unresolved {
        let template_id = template_for(&name, code, &accounts, &resolved).or(fallback);
        missing.push(MissingAccount { code, template_id, name: normalize(&name), uses, hint: String::new() });
    }
    missing.sort_by(|a, b| b.uses.cmp(&a.uses));
    let groups = group_rows(&parsed.rows);
    Ok(JournalPreview {
        rows: parsed.rows.len(),
        entries: groups.len(),
        date_from: parsed.rows.iter().map(|r| r.date.clone()).min().unwrap_or_default(),
        date_to: parsed.rows.iter().map(|r| r.date.clone()).max().unwrap_or_default(),
        missing,
        existing_ics: {
            let (a, b) = row_range(&parsed.rows);
            db.count_ics_entries(&a, &b).map_err(|e| e.to_string())?
        },
        parse_errors: parsed.errors,
    })
}

/// 伝票番号が同じ行(同じ日付)は1つの仕訳(複合仕訳)にまとめる。伝票番号がない行は1行ずつ
fn group_rows(rows: &[JRow]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_slip: HashMap<(String, String), usize> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        if r.slip.is_empty() {
            groups.push(vec![i]);
        } else {
            let g = *by_slip.entry((r.date.clone(), r.slip.clone())).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[g].push(i);
        }
    }
    groups
}

/// 取り込む行の日付の範囲(最小〜最大)。行がなければ、何にも当たらない範囲
fn row_range(rows: &[JRow]) -> (String, String) {
    match (rows.iter().map(|r| &r.date).min(), rows.iter().map(|r| &r.date).max()) {
        (Some(a), Some(b)) => (a.clone(), b.clone()),
        _ => ("9999-12-31".into(), "0000-01-01".into()),
    }
}

/// ICSの仕訳CSVを取り込む。取り込んだ仕訳は確定済み(source = "ics")になる
pub fn import_journal(db: &Db, client: &Client, text: &str, replace: bool, until: Option<&str>) -> Result<JournalImportResult, String> {
    let parsed = limit_until(parse_journal(text)?, until)?;
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    // 置き換えるのは、このファイルの日付の範囲にあるICS仕訳だけ(別の期に取り込んだ仕訳は残す)
    let (range_from, range_to) = row_range(&parsed.rows);
    if replace {
        db.check_source_unlocked_in("ics", &range_from, &range_to)?;
    }
    let existing = db.count_ics_entries(&range_from, &range_to).map_err(|e| e.to_string())?;
    if existing > 0 && !replace {
        return Err(format!("すでにICSから取り込んだ仕訳が{existing}件あります。「置き換える」を選んでください"));
    }

    // 科目コードをこのアプリの科目に対応づける(同名の科目は自動で対応づけ)
    let mut by_code: HashMap<i64, Account> = HashMap::new();
    let mut missing: BTreeSet<String> = BTreeSet::new();
    for r in &parsed.rows {
        for s in [&r.dr, &r.cr] {
            if s.code == SHOKUCHI || by_code.contains_key(&s.code) {
                continue;
            }
            match resolve_code(db, &accounts, s.code, &s.name)? {
                Some(id) => {
                    if let Some(a) = accounts.iter().find(|a| a.id == id) {
                        by_code.insert(s.code, a.clone());
                    }
                }
                None => {
                    missing.insert(format!("{} {}", s.code, normalize(&s.name)));
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "Lumoraの科目に対応づけされていないICSの科目があります。先に科目を追加してください: {}",
            missing.into_iter().collect::<Vec<_>>().join("、")
        ));
    }

    let mut res = JournalImportResult::default();
    res.errors.extend(parsed.errors.iter().cloned());
    if replace {
        res.replaced = db.delete_ics_entries(&range_from, &range_to).map_err(|e| e.to_string())?;
    }

    // 大量の仕訳を1件ずつ書き込むので、取込の間だけ書き込みの同期を緩める(終わったら戻す)
    let _ = db.conn.execute_batch("PRAGMA synchronous = OFF");
    let result = import_groups(db, client, &parsed, &by_code, res);
    let _ = db.conn.execute_batch("PRAGMA synchronous = FULL");
    result
}

fn import_groups(
    db: &Db,
    client: &Client,
    parsed: &Parsed,
    by_code: &HashMap<i64, Account>,
    mut res: JournalImportResult,
) -> Result<JournalImportResult, String> {
    for g in group_rows(&parsed.rows) {
        let first = &parsed.rows[g[0]];
        let label = format!("{}行目({} {})", first.line_no, first.date, first.desc);
        let built = (|| -> Result<NewEntry, String> {
            client.check_date(&first.date)?;
            let mut lines: Vec<NewLine> = Vec::new();
            for &i in &g {
                let r = &parsed.rows[i];
                let dr = by_code.get(&r.dr.code);
                let cr = by_code.get(&r.cr.code);
                let (code, rate) = row_tax(r, dr, cr);
                let unregistered = r.exempt && code == "taxable_purchase";
                for (side, s, acc) in [("debit", &r.dr, dr), ("credit", &r.cr, cr)] {
                    let Some(acc) = acc else { continue }; // 諸口は取り込まない
                    let sub_id = match s.branch {
                        Some(b) => Some(db.sub_for_branch(acc.id, b, &s.branch_name)?),
                        None => None,
                    };
                    let carries = code != "out_of_scope" && crate::db::tax_side(&code) == side;
                    lines.push(NewLine {
                        side: side.to_string(),
                        account_id: acc.id,
                        sub_id,
                        amount: r.amount,
                        tax_code: if carries { code.clone() } else { "out_of_scope".into() },
                        tax_rate: if carries { rate } else { 0 },
                        tax_amount: None,
                        invoice_status: if carries && unregistered { Some("unregistered".into()) } else { None },
                    });
                }
            }
            let desc = g
                .iter()
                .map(|&i| parsed.rows[i].desc.as_str())
                .find(|d| !d.is_empty())
                .unwrap_or("(摘要なし)");
            Ok(NewEntry { date: first.date.clone(), description: desc.to_string(), lines })
        })();
        let result = built.and_then(|e| {
            let note = if g.iter().any(|&i| parsed.rows[i].closing) { "ICSから取込(決算整理仕訳)" } else { "ICSから取込" };
            db.add_entry(&e, "ics", None, false, None, Some(note))
        });
        match result {
            Ok(id) => {
                if g.iter().any(|&i| parsed.rows[i].closing) {
                    db.set_closing(id, true).map_err(|e| e.to_string())?;
                }
                db.confirm_entries(&[id]).map_err(|e| e.to_string())?;
                res.imported += 1;
            }
            Err(msg) => res.errors.push(format!("{label}: {msg}")),
        }
    }
    Ok(res)
}

// ---------- 前期の仕訳(前期比較用) ----------
// 仕訳としては取り込まず、損益科目の金額を月ごとに集計して別の表(prior_pl)に保存する。
// 仕訳・開始残高・出力には影響しない。金額は、ICSのCSVの金額(税込)のまま。

#[derive(Serialize, Default)]
pub struct PriorImportResult {
    pub rows: usize,
    pub date_from: String,
    pub date_to: String,
    /// 集計した損益科目の数
    pub accounts: usize,
    /// Lumoraの科目に対応づけできなかったICSの科目(これらは集計に含まれない)
    pub unmapped: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Serialize, Default)]
pub struct PriorStatus {
    pub rows: i64,
    pub month_from: String,
    pub month_to: String,
}

/// "2026-03" の年を years だけずらす
pub fn shift_month(m: &str, years: i32) -> String {
    match (m.get(0..4).and_then(|y| y.parse::<i32>().ok()), m.get(4..)) {
        (Some(y), Some(rest)) => format!("{:04}{}", y + years, rest),
        _ => m.to_string(),
    }
}

/// 日付(YYYY-MM-DD)の1年前。2/29は2/28にする
pub fn year_ago(d: &str) -> String {
    let (y, rest) = (d.get(0..4).and_then(|y| y.parse::<i32>().ok()), d.get(4..));
    match (y, rest) {
        (Some(y), Some(rest)) => {
            let rest = if rest == "-02-29" { "-02-28" } else { rest };
            format!("{:04}{}", y - 1, rest)
        }
        _ => d.to_string(),
    }
}

pub fn import_prior(db: &Db, text: &str) -> Result<PriorImportResult, String> {
    let parsed = parse_journal(text)?;
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let mut by_code: HashMap<i64, Option<Account>> = HashMap::new();
    let mut unmapped: BTreeSet<String> = BTreeSet::new();
    let mut sums: HashMap<(String, i64), i64> = HashMap::new();
    for r in &parsed.rows {
        let month = r.date.get(0..7).unwrap_or_default().to_string();
        for (s, sign) in [(&r.dr, 1i64), (&r.cr, -1i64)] {
            if s.code == SHOKUCHI {
                continue;
            }
            if !by_code.contains_key(&s.code) {
                let acc = resolve_code(db, &accounts, s.code, &s.name)?
                    .and_then(|id| accounts.iter().find(|a| a.id == id).cloned());
                if acc.is_none() {
                    unmapped.insert(format!("{} {}", s.code, normalize(&s.name)));
                }
                by_code.insert(s.code, acc);
            }
            if let Some(Some(a)) = by_code.get(&s.code) {
                if a.report == "損益計算書" {
                    *sums.entry((month.clone(), a.id)).or_insert(0) += sign * r.amount;
                }
            }
        }
    }
    let mut res = PriorImportResult {
        rows: parsed.rows.len(),
        date_from: parsed.rows.iter().map(|r| r.date.clone()).min().unwrap_or_default(),
        date_to: parsed.rows.iter().map(|r| r.date.clone()).max().unwrap_or_default(),
        accounts: sums.keys().map(|k| k.1).collect::<BTreeSet<_>>().len(),
        unmapped: unmapped.into_iter().collect(),
        errors: parsed.errors.clone(),
    };
    if sums.is_empty() {
        res.errors.push("損益科目の仕訳がありませんでした(取り込んでいません)".into());
        return Ok(res);
    }
    db.conn.execute_batch("BEGIN").map_err(|e| e.to_string())?;
    let r = (|| -> rusqlite::Result<()> {
        db.conn.execute("DELETE FROM prior_pl", [])?;
        for ((month, id), net) in &sums {
            db.conn.execute("INSERT INTO prior_pl (month, account_id, net) VALUES (?1, ?2, ?3)", params![month, id, net])?;
        }
        Ok(())
    })();
    db.conn.execute_batch(if r.is_ok() { "COMMIT" } else { "ROLLBACK" }).map_err(|e| e.to_string())?;
    r.map_err(|e| e.to_string())?;
    Ok(res)
}

impl Db {
    pub fn prior_status(&self) -> rusqlite::Result<PriorStatus> {
        self.conn.query_row("SELECT COUNT(*), COALESCE(MIN(month), ''), COALESCE(MAX(month), '') FROM prior_pl", [], |r| {
            Ok(PriorStatus { rows: r.get(0)?, month_from: r.get(1)?, month_to: r.get(2)? })
        })
    }

    /// 期間内に、仕訳(開始残高を除く)があるか。前期の比較に、実際の仕訳を使えるかの判定に使う
    pub fn has_entries_between(&self, from: &str, to: &str) -> rusqlite::Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM entries WHERE source <> 'ics_opening' AND date >= ?1 AND date <= ?2",
            params![from, to],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub fn clear_prior(&self) -> rusqlite::Result<usize> {
        self.conn.execute("DELETE FROM prior_pl", [])
    }

    /// 今期の期間(from〜to)に対応する前期(1年前の同じ月)の損益を、試算表の形で返す
    pub fn prior_trial_balance(&self, from: &str, to: &str) -> rusqlite::Result<crate::db::TrialBalance> {
        let (pf, pt) = (shift_month(from.get(0..7).unwrap_or(from), -1), shift_month(to.get(0..7).unwrap_or(to), -1));
        let mut stmt = self.conn.prepare(
            "SELECT a.id, a.name, a.report, a.category, a.sort_order, SUM(p.net)
             FROM prior_pl p JOIN accounts a ON a.id = p.account_id
             WHERE p.month >= ?1 AND p.month <= ?2 GROUP BY a.id",
        )?;
        let rows = stmt
            .query_map(params![pf, pt], |r| {
                let net: i64 = r.get(5)?;
                Ok(crate::db::TbRow {
                    account_id: r.get(0)?,
                    name: r.get(1)?,
                    report: r.get(2)?,
                    category: r.get(3)?,
                    sort_order: r.get(4)?,
                    sub_id: None,
                    sub_name: None,
                    pre_dr: 0,
                    pre_cr: 0,
                    dr: net.max(0),
                    cr: (-net).max(0),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(crate::db::TrialBalance { rows, prior_profit: 0, ytd_pre_profit: 0, period_profit: 0, basis: "inclusive".into() })
    }

    /// 前期の月別の収益・費用。月は今期の年に直して返す(同じ月どうしを並べやすくする)
    pub fn prior_monthly(&self, from: &str, to: &str) -> rusqlite::Result<Vec<crate::db::MonthRow>> {
        let (pf, pt) = (shift_month(from.get(0..7).unwrap_or(from), -1), shift_month(to.get(0..7).unwrap_or(to), -1));
        let rev = REVENUE_CATEGORIES.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(",");
        let mut stmt = self.conn.prepare(&format!(
            "SELECT p.month,
                    COALESCE(SUM(CASE WHEN a.category IN ({rev}) THEN -p.net END), 0),
                    COALESCE(SUM(CASE WHEN a.category NOT IN ({rev}) THEN p.net END), 0)
             FROM prior_pl p JOIN accounts a ON a.id = p.account_id
             WHERE p.month >= ?1 AND p.month <= ?2 GROUP BY p.month ORDER BY p.month"
        ))?;
        let rows = stmt.query_map(params![pf, pt], |r| {
            let m: String = r.get(0)?;
            Ok(crate::db::MonthRow { month: shift_month(&m, 1), revenue: r.get(1)?, expense: r.get(2)? })
        })?;
        rows.collect()
    }
}

#[cfg(test)]
mod prior_tests {
    use super::*;

    #[test]
    fn year_ago_handles_leap_day() {
        assert_eq!(year_ago("2028-02-29"), "2027-02-28");
        assert_eq!(year_ago("2026-06-01"), "2025-06-01");
    }

    #[test]
    fn shift_month_moves_year() {
        assert_eq!(shift_month("2026-03", -1), "2025-03");
        assert_eq!(shift_month("2025-12", 1), "2026-12");
    }
}
