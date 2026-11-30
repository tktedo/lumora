//! ICSの試算表(貸借対照表)から開始残高(前期繰越)を取り込む。
//! 開始残高は、会計期間の開始日の前日付けの1本の仕訳(source = "ics_opening")になる。
//! 取り込んだ仕訳は確定済みで、ICSへは出力しない(ICSにすでにあるため)。

use super::journal::{resolve_code, template_for, MissingAccount};
use super::*;

pub const SOURCE: &str = "ics_opening";

#[derive(Serialize)]
pub struct OpeningLine {
    pub account: String,
    pub sub: Option<String>,
    /// "debit" / "credit"
    pub side: String,
    pub amount: i64,
}

#[derive(Serialize)]
pub struct OpeningPreview {
    /// 開始残高の日付(会計期間の開始日の前日)
    pub date: String,
    pub lines: Vec<OpeningLine>,
    pub debit_total: i64,
    pub credit_total: i64,
    pub missing: Vec<MissingAccount>,
    /// すでに取り込み済みの開始残高があるか
    pub existing: bool,
}

#[derive(Serialize, Debug)]
pub struct OpeningImportResult {
    pub lines: usize,
    pub total: i64,
    pub replaced: bool,
}

/// 試算表から読んだ1行(科目または枝番)
struct TbLine {
    /// 資産=0 / 負債=1 / 純資産=2
    section: u8,
    code: Option<i64>,
    name: String,
    balance: i64,
}

fn parse_num(s: &str) -> Option<i64> {
    s.trim().replace(',', "").parse().ok()
}

fn parse_tb(text: &str, use_previous: bool) -> Result<Vec<TbLine>, String> {
    let mut blocks: Vec<usize> = Vec::new();
    let mut sections: Vec<u8> = Vec::new();
    // 左右2列の表を、1行ずつ交互に読むので、列ごとに分けて持つ(枝番は「同じ列の直前の科目」の下にあるため、列が混ざると親を見失う)
    let mut per_block: Vec<Vec<TbLine>> = Vec::new();
    // ページの見出し(「資産の部」「負債本支店主勘定の部」など)の、列の位置と区分。表の見出し行で、各列に当てる
    let mut titles: Vec<(usize, u8)> = Vec::new();
    for line in text.lines() {
        let c = split_csv(line);
        // 数字のない行にある「…の部」が、ページの見出し(データの行の余白にある「資産の部」などは使わない)
        if !c.iter().any(|f| parse_num(f).is_some()) {
            let found: Vec<(usize, u8)> = c
                .iter()
                .enumerate()
                .filter_map(|(i, f)| {
                    let n = normalize(f);
                    if !n.ends_with("の部") {
                        return None;
                    }
                    let sec = if n.contains("純資産") { 2 } else if n.contains("負債") { 1 } else if n.contains("資産") { 0 } else { return None };
                    Some((i, sec))
                })
                .collect();
            if !found.is_empty() {
                titles = found;
            }
        }
        // 貸借対照表の見出し行(勘定科目 … 前月残高 … 当月残高)。ページごとに繰り返される
        let starts: Vec<usize> = (0..c.len())
            .filter(|&i| normalize(&c[i]) == "勘定科目" && c.get(i + 2).map(|h| normalize(h)) == Some("前月残高".into()))
            .collect();
        if !starts.is_empty() && (blocks.is_empty() || starts == blocks) {
            // 列ごとの区分は、直前のページ見出しから。なければ、左=資産・右=負債
            sections = starts
                .iter()
                .enumerate()
                .map(|(k, &st)| {
                    titles
                        .iter()
                        .find(|(i, _)| *i >= st && *i < st + 9)
                        .map(|(_, sec)| *sec)
                        .unwrap_or(if k == 0 { 0 } else { 1 })
                })
                .collect();
            if blocks.is_empty() {
                per_block = starts.iter().map(|_| Vec::new()).collect();
                blocks = starts;
            }
            continue;
        }
        if blocks.is_empty() {
            continue;
        }
        if c.iter().any(|f| normalize(f) == "損益計算書") {
            break; // 貸借対照表の部分はここまで
        }
        for (k, &s) in blocks.iter().enumerate() {
            let name = c.get(s).map(|f| f.trim().to_string()).unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let key = normalize(&name);
            let code: Option<i64> = c.get(s + 1).and_then(|f| f.trim().parse().ok());
            let bal = c.get(if use_previous { s + 2 } else { s + 5 }).and_then(|f| parse_num(f));
            match (code, bal) {
                (Some(code), Some(bal)) => per_block[k].push(TbLine { section: sections[k], code: Some(code), name, balance: bal }),
                (None, Some(bal)) if key == "繰越利益剰余金" => {
                    per_block[k].push(TbLine { section: 2, code: None, name, balance: bal })
                }
                _ => {}
            }
            // 合計行で区分が変わる
            if key == "資産合計" {
                sections[k] = 1;
            } else if key == "負債合計" {
                sections[k] = 2;
            }
        }
    }
    if blocks.is_empty() {
        return Err("ICSの試算表(貸借対照表)として読み取れません(「勘定科目」「前月残高」の見出しがありません)".into());
    }
    Ok(per_block.into_iter().flatten().collect())
}

struct Built {
    lines: Vec<(Account, Option<(i64, String)>, String, i64)>, // (科目, 枝番(番号,名称), 貸借, 金額)
    missing: Vec<MissingAccount>,
}

/// 試算表の行を、科目ごとにまとめて仕訳の明細にする
fn build(db: &Db, text: &str, use_previous: bool) -> Result<Built, String> {
    let tb = parse_tb(text, use_previous)?;
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let known: BTreeSet<i64> = db.ics_info().map_err(|e| e.to_string())?.accounts.iter().map(|a| a.code).collect();

    // 科目の行と枝番の行に分ける(コードが100未満、または999は枝番とみなす)
    struct Acc<'a> {
        row: &'a TbLine,
        branches: Vec<&'a TbLine>,
    }
    let mut accs: Vec<Acc> = Vec::new();
    for r in &tb {
        let is_branch = match r.code {
            None => false,
            Some(c) => {
                let by_name = {
                    let k = legacy_alias(&normalize(&r.name)).to_string();
                    accounts.iter().any(|a| normalize(&a.name) == k)
                };
                !accs.is_empty()
                    && accs.last().map(|a| a.row.section == r.section).unwrap_or(false)
                    && (c < 100 || (c == SHOKUCHI_CODE && !known.contains(&c)))
                    && !(known.contains(&c) && by_name)
            }
        };
        if is_branch {
            accs.last_mut().unwrap().branches.push(r);
        } else {
            accs.push(Acc { row: r, branches: Vec::new() });
        }
    }

    let mut built = Built { lines: Vec::new(), missing: Vec::new() };
    let mut resolved: Vec<(i64, i64)> = Vec::new();
    let mut unresolved: Vec<(i64, String, u8, String)> = Vec::new();
    for a in &accs {
        let r = a.row;
        let acc = match r.code {
            Some(code) => match resolve_code(db, &accounts, code, &r.name)? {
                Some(id) => accounts.iter().find(|x| x.id == id).cloned(),
                None => {
                    if !unresolved.iter().any(|m| m.0 == code) {
                        // どの行の近くに出てきたかを、画面で示す(枝番の行が科目として扱われたときに、見分けられるように)
                        let section = ["資産の部", "負債の部", "純資産の部"].get(r.section as usize).copied().unwrap_or("");
                        let prev = tb
                            .iter()
                            .position(|x| std::ptr::eq(x, r))
                            .and_then(|i| i.checked_sub(1))
                            .map(|i| format!("、直前の行: {}", tb[i].name.trim()))
                            .unwrap_or_default();
                        let hint = format!("{section}・残高 {}円{prev}", r.balance);
                        unresolved.push((code, r.name.clone(), r.section, hint));
                    }
                    None
                }
            },
            None => accounts.iter().find(|x| normalize(&x.name) == normalize(&r.name)).cloned(),
        };
        let Some(acc) = acc else { continue };
        if let Some(code) = r.code {
            resolved.push((code, acc.id));
        }
        // 区分: 資産は借方が正、負債・純資産は貸方が正。マイナスは逆側
        let side_of = |bal: i64| -> (String, i64) {
            let debit_normal = r.section == 0;
            let side = if (bal >= 0) == debit_normal { "debit" } else { "credit" };
            (side.to_string(), bal.abs())
        };
        let mut rest = r.balance;
        for b in &a.branches {
            rest -= b.balance;
            if b.balance != 0 {
                let (side, amt) = side_of(b.balance);
                built.lines.push((acc.clone(), Some((b.code.unwrap_or(0), b.name.trim().to_string())), side, amt));
            }
        }
        if rest != 0 {
            let (side, amt) = side_of(rest);
            built.lines.push((acc.clone(), None, side, amt));
        }
    }
    for (code, name, section, hint) in unresolved {
        let template_id = template_for(&name, code, &accounts, &resolved).or_else(|| guess_template_bs(&name, section, &accounts));
        built.missing.push(MissingAccount { code, name: normalize(&name), uses: 1, template_id, hint });
    }
    Ok(built)
}

/// 貸借対照表の科目で、Lumoraにない科目の区分の手本を推定する
fn guess_template_bs(name: &str, section: u8, accounts: &[Account]) -> Option<i64> {
    let find = |want: &str| accounts.iter().find(|a| a.name == want).map(|a| a.id);
    let n = normalize(name);
    if n.contains("借入金") {
        return find("長期借入金");
    }
    match section {
        0 => if n.contains("預金") || n.contains("銀行") { find("普通預金") } else { find("立替金") },
        1 => find("未払金"),
        _ => find("資本金"),
    }
}

fn prev_day(date: &str) -> Option<String> {
    let y: i64 = date.get(0..4)?.parse().ok()?;
    let m: i64 = date.get(5..7)?.parse().ok()?;
    let d: i64 = date.get(8..10)?.parse().ok()?;
    if d > 1 {
        return Some(format!("{y:04}-{m:02}-{:02}", d - 1));
    }
    let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
    let leap = (py % 4 == 0 && py % 100 != 0) || py % 400 == 0;
    let last = match pm {
        2 => if leap { 29 } else { 28 },
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    Some(format!("{py:04}-{pm:02}-{last:02}"))
}

pub(crate) fn opening_date(client: &Client) -> Result<String, String> {
    if client.period_from.is_empty() {
        return Err("会計期間が未設定です。「概要」タブで会計期間(期首日)を設定してください".into());
    }
    prev_day(&client.period_from).ok_or_else(|| "会計期間の開始日が不正です".to_string())
}

impl Db {
    /// その日付(期首日の前日)の開始残高がすでにあるか。開始残高は、会計期間ごとに1本
    pub fn has_opening(&self, date: &str) -> rusqlite::Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM entries WHERE source = ?1 AND date = ?2",
            params![SOURCE, date],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// その日付の開始残高だけを消す(ほかの期の開始残高は残す)
    pub(crate) fn delete_opening(&self, date: &str) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM entry_lines WHERE entry_id IN (SELECT id FROM entries WHERE source = ?1 AND date = ?2)",
                params![SOURCE, date],
            )
            .map_err(|e| e.to_string())?;
        self.conn
            .execute("DELETE FROM entries WHERE source = ?1 AND date = ?2", params![SOURCE, date])
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub fn preview(db: &Db, client: &Client, text: &str, use_previous: bool) -> Result<OpeningPreview, String> {
    let date = opening_date(client)?;
    let existing = db.has_opening(&date).map_err(|e| e.to_string())?;
    let built = build(db, text, use_previous)?;
    let sum = |side: &str| built.lines.iter().filter(|l| l.2 == side).map(|l| l.3).sum::<i64>();
    Ok(OpeningPreview {
        date,
        lines: built
            .lines
            .iter()
            .map(|(a, sub, side, amt)| OpeningLine {
                account: a.name.clone(),
                sub: sub.as_ref().map(|s| s.1.clone()),
                side: side.clone(),
                amount: *amt,
            })
            .collect(),
        debit_total: sum("debit"),
        credit_total: sum("credit"),
        missing: built.missing,
        existing,
    })
}

pub fn import(db: &Db, client: &Client, text: &str, use_previous: bool, replace: bool) -> Result<OpeningImportResult, String> {
    let date = opening_date(client)?;
    let built = build(db, text, use_previous)?;
    if !built.missing.is_empty() {
        return Err(format!(
            "Lumoraの科目に対応づけされていないICSの科目があります。先に科目を追加してください: {}",
            built.missing.iter().map(|m| format!("{} {}", m.code, m.name)).collect::<Vec<_>>().join("、")
        ));
    }
    if built.lines.is_empty() {
        return Err("残高のある科目が見つかりませんでした".into());
    }
    let existing = db.has_opening(&date).map_err(|e| e.to_string())?;
    if existing && !replace {
        return Err("すでに開始残高を取り込んでいます。「置き換える」を選んでください".into());
    }
    let mut lines = Vec::new();
    for (acc, sub, side, amount) in &built.lines {
        let sub_id = match sub {
            Some((b, name)) => Some(db.sub_for_branch(acc.id, *b, name)?),
            None => None,
        };
        lines.push(NewLine {
            side: side.clone(),
            account_id: acc.id,
            sub_id,
            amount: *amount,
            tax_code: "out_of_scope".into(),
            tax_rate: 0,
            tax_amount: None,
            invoice_status: None,
        });
    }
    let entry = NewEntry { date, description: "開始残高(ICSの試算表から取込)".into(), lines };
    // 先に検証だけ通してから、古い開始残高を消す(失敗したときに元の開始残高を残す)
    let total: i64 = built.lines.iter().filter(|l| l.2 == "debit").map(|l| l.3).sum();
    let credit: i64 = built.lines.iter().filter(|l| l.2 == "credit").map(|l| l.3).sum();
    if total != credit {
        return Err(format!("借方合計({total})と貸方合計({credit})が一致しません。試算表の範囲や「使う残高」の選択を確認してください"));
    }
    if replace {
        db.delete_opening(&entry.date)?;
    }
    let id = db.add_entry(&entry, SOURCE, None, false, None, Some("ICSの試算表から取り込んだ開始残高"))?;
    db.confirm_entries(&[id]).map_err(|e| e.to_string())?;
    Ok(OpeningImportResult { lines: built.lines.len(), total, replaced: existing })
}

/// 画面(開始残高の入力)から渡される1行
#[derive(Deserialize)]
pub struct OpeningInput {
    pub account_id: i64,
    pub sub_id: Option<i64>,
    /// "debit" / "credit"
    pub side: String,
    pub amount: i64,
}

/// 画面で入力した開始残高を保存する。すでにある開始残高は置き換える(1会計期間に1本)。
/// 金額0の行は無視する。借方合計と貸方合計が一致しなければ保存しない(元の開始残高は残る)。
pub fn save(db: &Db, client: &Client, inputs: &[OpeningInput]) -> Result<OpeningImportResult, String> {
    let date = opening_date(client)?;
    let lines: Vec<NewLine> = inputs
        .iter()
        .filter(|l| l.amount != 0)
        .map(|l| {
            if l.side != "debit" && l.side != "credit" {
                return Err("貸借の区分が不正です".to_string());
            }
            if l.amount < 0 {
                return Err("金額は1円以上で指定してください".to_string());
            }
            Ok(NewLine {
                side: l.side.clone(),
                account_id: l.account_id,
                sub_id: l.sub_id,
                amount: l.amount,
                tax_code: "out_of_scope".into(),
                tax_rate: 0,
                tax_amount: None,
                invoice_status: None,
            })
        })
        .collect::<Result<_, _>>()?;
    if lines.is_empty() {
        return Err("残高のある科目がありません".into());
    }
    let total: i64 = lines.iter().filter(|l| l.side == "debit").map(|l| l.amount).sum();
    let credit: i64 = lines.iter().filter(|l| l.side == "credit").map(|l| l.amount).sum();
    if total != credit {
        return Err(format!("借方合計({total})と貸方合計({credit})が一致していません"));
    }
    let existing = db.has_opening(&date).map_err(|e| e.to_string())?;
    let count = lines.len();
    let entry = NewEntry { date, description: "開始残高".into(), lines };
    // 先に検証だけ通す(失敗したときに、元の開始残高を消さないため)
    db.validate_entry(&entry)?;
    if existing {
        db.delete_opening(&entry.date)?;
    }
    let id = db.add_entry(&entry, SOURCE, None, false, None, Some("画面から入力した開始残高"))?;
    db.confirm_entries(&[id]).map_err(|e| e.to_string())?;
    Ok(OpeningImportResult { lines: count, total, replaced: existing })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 左(資産)と右(負債)の2列の試算表でも、右列の枝番は、右列の直前の科目の下に並ぶ
    #[test]
    fn two_column_trial_balance_keeps_branches_under_their_own_column() {
        let csv = "\
勘定科目,コード,前月残高,借方,貸方,当月残高,勘定科目,コード,前月残高,借方,貸方,当月残高
現金,101,1000,0,0,1000,買掛金,201,5000,0,0,5000
普通預金,102,2000,0,0,2000,㈱サンプル商会,1,3000,0,0,3000
,,,,,,㈱例示商店,2,2000,0,0,2000
資産合計,,3000,0,0,3000,負債合計,,5000,0,0,5000
";
        let tb = parse_tb(csv, false).unwrap();
        let names: Vec<&str> = tb.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["現金", "普通預金", "買掛金", "㈱サンプル商会", "㈱例示商店"]);
        assert_eq!(tb[2].section, 1);
        assert_eq!(tb[3].section, 1);
    }

    /// 1ページ目が左右とも資産、2ページ目が左右とも負債・純資産の構成(個人の試算表)。区分はページの見出しで決まる
    #[test]
    fn sections_follow_page_titles() {
        let csv = "\
,,,,,,資　産　の　部,,,,,,,,,資　産　の　部,,
,,,勘定科目,,前月残高,借方発生,貸方発生,当月残高,,,,勘定科目,,前月残高,借方発生,貸方発生,当月残高
,,,現　　金,101,1000,0,0,1000,,,,建　　物,161,500,0,0,500
,,,売　掛　金,123,2000,0,0,2000,,,,資　産　合　計,,3500,0,0,3500
,,,㈱サンプル商会,1,2000,0,0,2000,,,,,,,,,
,,,,,,,,,,,,,,,,,,
,,,,,,負債本支店主勘定の部,,,,,,,,,負債本支店主勘定の部,,
,,,勘定科目,,前月残高,借方発生,貸方発生,当月残高,,,,勘定科目,,前月残高,借方発生,貸方発生,当月残高
,,,買　掛　金,213,1500,0,0,1500,,,,負　債　合　計,,1500,0,0,1500
,,,㈱例示商店,1,1500,0,0,1500,,,,元　入　金,311,2000,0,0,2000
";
        let tb = parse_tb(csv, true).unwrap();
        let sec = |name: &str| tb.iter().find(|l| l.name.contains(name)).map(|l| l.section);
        assert_eq!(sec("現"), Some(0));
        assert_eq!(sec("建"), Some(0), "右列も、1ページ目は資産");
        assert_eq!(sec("買"), Some(1), "左列も、2ページ目は負債");
        assert_eq!(sec("例示"), Some(1));
        assert_eq!(sec("元"), Some(2), "負債合計のあとは純資産");
        let assets: i64 = tb.iter().filter(|l| l.section == 0 && l.code.unwrap_or(0) >= 100).map(|l| l.balance).sum();
        assert_eq!(assets, 3500);
    }

    /// 環境変数 ICS_TB_CSV に、期首が「前月残高」になる試算表(進行期の1月〜期末など)のパスを渡すと、
    /// 科目の行(枝番を除く)の残高が 資産=負債+純資産 になることを確認する(未指定なら何もしない)
    #[test]
    fn real_trial_balance_sections_balance() {
        let Ok(path) = std::env::var("ICS_TB_CSV") else { return };
        let text = crate::ics::decode_text(&std::fs::read(&path).unwrap());
        let tb = parse_tb(&text, true).unwrap();
        let sum = |sec: u8| -> i64 { tb.iter().filter(|l| l.section == sec && l.code.unwrap_or(0) >= 100).map(|l| l.balance).sum() };
        println!("資産 {} / 負債 {} / 純資産 {}", sum(0), sum(1), sum(2));
        assert_eq!(sum(0), sum(1) + sum(2));
    }
}
