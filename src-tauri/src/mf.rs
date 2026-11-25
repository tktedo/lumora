//! マネーフォワード クラウド会計への連携
//! 確定済みの仕訳を、MFの仕訳インポート用CSV(Shift-JIS・改行LF)として出力する。
//!
//! 形式は、実際にMFへ取り込み済みのCSV(27列)に合わせている。
//! - 1つの仕訳は同じ「取引No」の複数行。借方1行目と貸方1行目を同じ行に並べ、余った側は金額0の行にする
//! - 税区分は文字(「課税仕入 10%」「課税仕入 (軽)8%」「対象外」など)
//! - インボイス未登録の課税仕入れは、経過措置の割合を「80%控除」のように出力する(2031/10/1以降は「控除なし」)
//! - 税額の列は、MFが取り込まない(税額は自動計算)ので常に0にする。金額は税込
//!
//! MFの仕様(公式ガイド)による制限: 摘要は200字まで、摘要に「"」があると取込失敗、
//! 勘定科目・補助科目は30字まで(超過分は削除)、複合仕訳は300行まで。

use crate::db::{transitional_pct, Account, Db, EntryLine};
use crate::ics::{sjis_safe, ExportResult};
use std::collections::HashMap;

const HEADER: &str = "取引No,取引日,借方勘定科目,借方補助科目,借方部門,借方取引先,借方税区分,借方インボイス,借方金額(円),借方税額,貸方勘定科目,貸方補助科目,貸方部門,貸方取引先,貸方税区分,貸方インボイス,貸方金額(円),貸方税額,摘要,仕訳メモ,タグ,MF仕訳タイプ,決算整理仕訳,作成日時,作成者,最終更新日時,最終更新者";

/// カンマ・引用符を含むときだけ二重引用符で囲む
fn field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// 仕訳の1行から、MFの税区分とインボイス欄を決める
///
/// 確認済みの表記(取込済みCSVで使われているもの): 課税売上 10%、課税仕入 10%、課税仕入 (軽)8%、
/// 対象外、対象外仕入、非課税売上、非課税仕入、80%控除。
/// 売上返還・仕入返還の表記は未確認なので、使われたときは警告を出す。
fn mf_tax(l: &EntryLine, is_pl: bool, date: &str, warnings: &mut Vec<String>) -> (String, String) {
    let rate = if l.tax_rate == 8 { "(軽)8%" } else { "10%" };
    let none = String::new();
    match l.tax_code.as_str() {
        "taxable_sale" => (format!("課税売上 {rate}"), none),
        "taxable_purchase" => {
            let invoice = if l.invoice_status.as_deref() == Some("unregistered") {
                match transitional_pct(date) {
                    100 => none,
                    0 => "控除なし".to_string(),
                    p => format!("{p}%控除"),
                }
            } else {
                none
            };
            (format!("課税仕入 {rate}"), invoice)
        }
        "sale_return" => {
            warnings.push("売上返還等の税区分は「課税売上返還」で出力しました。MFの税区分名を確認してください".into());
            (format!("課税売上返還 {rate}"), none)
        }
        "purchase_return" => {
            warnings.push("仕入返還等の税区分は「課税仕入返還」で出力しました。MFの税区分名を確認してください".into());
            (format!("課税仕入返還 {rate}"), none)
        }
        "nontax_sale" => ("非課税売上".into(), none),
        "nontax_purchase" => ("非課税仕入".into(), none),
        // 不課税・対象外: 損益科目の借方(費用)は「対象外仕入」、それ以外は「対象外」
        _ => (if is_pl && l.side == "debit" { "対象外仕入" } else { "対象外" }.into(), none),
    }
}

/// 借方・貸方それぞれ8列(科目・補助・部門・取引先・税区分・インボイス・金額・税額)
fn part(
    line: Option<&EntryLine>,
    accounts: &HashMap<i64, &Account>,
    date: &str,
    w: &mut Vec<String>,
) -> Vec<String> {
    let Some(l) = line else {
        return vec!["", "", "", "", "", "", "0", "0"].into_iter().map(String::from).collect();
    };
    let is_pl = accounts.get(&l.account_id).map(|a| a.report == "損益計算書").unwrap_or(false);
    let (tax, invoice) = mf_tax(l, is_pl, date, w);
    for (kind, name) in [("勘定科目", Some(l.account.as_str())), ("補助科目", l.sub.as_deref())] {
        if let Some(n) = name {
            if n.chars().count() > 30 {
                w.push(format!("{kind}「{n}」は30字を超えるため、MFで切り詰められます"));
            }
        }
    }
    vec![
        l.account.clone(),
        l.sub.clone().unwrap_or_default(),
        String::new(),
        String::new(),
        tax,
        invoice,
        l.amount.to_string(),
        // 税額は、MFが取り込まない(自動計算)ので常に0
        "0".to_string(),
    ]
}

/// 確定済みの仕訳(from〜to)をMFの仕訳インポートCSVにする。戻り値はShift-JISのバイト列
pub fn build_export(db: &Db, from: &str, to: &str) -> Result<(Vec<u8>, ExportResult), String> {
    let account_list = db.accounts().map_err(|e| e.to_string())?;
    let accounts: HashMap<i64, &Account> = account_list.iter().map(|a| (a.id, a)).collect();

    let mut entries: Vec<_> = db
        .entries()
        .map_err(|e| e.to_string())?
        .into_iter()
        // ICSから取り込んだ仕訳・開始残高、MFから取り込んだ仕訳は、MFには出さない(すでにMFにある)
        .filter(|e| e.confirmed && !e.source.starts_with("ics") && e.source != "mf" && e.date.as_str() >= from && e.date.as_str() <= to)
        .collect();
    entries.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id)));
    if entries.is_empty() {
        return Err("出力できる確定済みの仕訳がありません(期間と確定状態を確認してください)".into());
    }

    let mut result = ExportResult::default();
    let mut warnings: Vec<String> = Vec::new();
    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');

    for (i, e) in entries.iter().enumerate() {
        let no = i + 1;
        let date = e.date.replace('-', "/");
        let debits: Vec<&EntryLine> = e.lines.iter().filter(|l| l.side == "debit").collect();
        let credits: Vec<&EntryLine> = e.lines.iter().filter(|l| l.side == "credit").collect();
        let closing = if e.closing { "1" } else { "" };
        let row_count = debits.len().max(credits.len());
        if row_count > 300 {
            return Err(format!("{} {} は300行を超える複合仕訳のため、MFに取り込めません", e.date, e.description));
        }
        let desc: String = e.description.chars().take(200).collect();
        if e.description.chars().count() > 200 {
            warnings.push(format!("{} の摘要を200字に切り詰めました", e.date));
        }
        for k in 0..row_count {
            let mut cols: Vec<String> = vec![no.to_string(), date.clone()];
            cols.extend(part(debits.get(k).copied(), &accounts, &e.date, &mut warnings));
            cols.extend(part(credits.get(k).copied(), &accounts, &e.date, &mut warnings));
            // 摘要・仕訳メモ・タグ・MF仕訳タイプ・決算整理仕訳・作成日時・作成者・最終更新日時・最終更新者
            cols.push(desc.clone());
            cols.extend(["", "", "", closing, "", "", "", ""].map(String::from));
            if cols.iter().any(|c| c.contains('"')) {
                warnings.push("文字「\"」は取込エラーの原因になるため、「”」に置き換えました".into());
            }
            let row: Vec<String> =
                cols.iter().map(|c| field(&sjis_safe(&c.replace('"', "”"), &mut warnings))).collect();
            out.push_str(&row.join(","));
            out.push('\n');
            result.rows += 1;
        }
        result.entries += 1;
    }

    warnings.sort();
    warnings.dedup();
    result.warnings = warnings;
    let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(&out);
    Ok((bytes.into_owned(), result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewEntry;

    fn temp_db(name: &str) -> Db {
        let path = std::env::temp_dir().join(format!("kaikei_mf_{name}_{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Db::open(&path).unwrap()
    }

    fn line(side: &str, tax_code: &str, rate: i64, invoice: Option<&str>) -> EntryLine {
        EntryLine {
            id: 0,
            side: side.into(),
            account_id: 0,
            account: "x".into(),
            sub_id: None,
            sub: None,
            amount: 1000,
            tax_code: tax_code.into(),
            tax_rate: rate,
            tax_amount: 0,
            invoice_status: invoice.map(String::from),
        }
    }

    #[test]
    fn tax_names_follow_mf_notation() {
        let mut w = Vec::new();
        let t = |l: &EntryLine, pl: bool, w: &mut Vec<String>| mf_tax(l, pl, "2026-10-31", w);
        assert_eq!(t(&line("credit", "taxable_sale", 10, None), true, &mut w).0, "課税売上 10%");
        assert_eq!(t(&line("debit", "taxable_purchase", 10, None), true, &mut w).0, "課税仕入 10%");
        assert_eq!(t(&line("debit", "taxable_purchase", 8, None), true, &mut w).0, "課税仕入 (軽)8%");
        assert_eq!(t(&line("debit", "nontax_purchase", 0, None), true, &mut w).0, "非課税仕入");
        assert_eq!(t(&line("credit", "nontax_sale", 0, None), true, &mut w).0, "非課税売上");
        // 対象外: 費用(損益科目の借方)は対象外仕入、貸借対照表の科目や収益は対象外
        assert_eq!(t(&line("debit", "out_of_scope", 0, None), true, &mut w).0, "対象外仕入");
        assert_eq!(t(&line("debit", "out_of_scope", 0, None), false, &mut w).0, "対象外");
        assert_eq!(t(&line("credit", "out_of_scope", 0, None), true, &mut w).0, "対象外");
        assert!(w.is_empty(), "確認済みの表記では警告を出さない");
    }

    #[test]
    fn unregistered_purchase_uses_transitional_percentage() {
        let mut w = Vec::new();
        let l = line("debit", "taxable_purchase", 10, Some("unregistered"));
        assert_eq!(mf_tax(&l, true, "2026-09-30", &mut w).1, "80%控除");
        assert_eq!(mf_tax(&l, true, "2026-10-01", &mut w).1, "70%控除");
        assert_eq!(mf_tax(&l, true, "2028-10-01", &mut w).1, "50%控除");
        assert_eq!(mf_tax(&l, true, "2030-10-01", &mut w).1, "30%控除");
        assert_eq!(mf_tax(&l, true, "2031-10-01", &mut w).1, "控除なし");
        assert!(w.is_empty());
        let registered = line("debit", "taxable_purchase", 10, Some("registered"));
        assert_eq!(mf_tax(&registered, true, "2026-10-31", &mut w).1, "");
        // 登録状況が不明(None)のときは、控除割合を付けない
        assert_eq!(mf_tax(&line("debit", "taxable_purchase", 10, None), true, "2026-10-31", &mut w).1, "");
    }

    #[test]
    fn return_kinds_warn_because_notation_is_unverified() {
        let mut w = Vec::new();
        mf_tax(&line("debit", "sale_return", 10, None), true, "2026-10-31", &mut w);
        mf_tax(&line("credit", "purchase_return", 10, None), true, "2026-10-31", &mut w);
        assert_eq!(w.len(), 2);
    }

    #[test]
    fn export_has_27_columns_and_only_confirmed_entries() {
        let db = temp_db("export");
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap();
        let sub = db.add_sub_account(acc("未払金").id, "楽天トラベル").unwrap();

        let sale = NewEntry::simple(
            "2026-10-31", "楽天トラベル 売上", (acc("売掛金").id, None), (acc("売上高").id, None), 480_000,
            "taxable_sale", 10, None, None,
        );
        let purchase = NewEntry::simple(
            "2026-10-31", "清掃代, 非適格", (acc("支払手数料").id, None), (acc("未払金").id, Some(sub)), 66_000,
            "taxable_purchase", 10, None, Some("unregistered"),
        );
        let draft = NewEntry::simple(
            "2026-10-31", "未確定", (acc("現金").id, None), (acc("売上高").id, None), 100,
            "taxable_sale", 10, None, None,
        );
        let ids: Vec<i64> = [&sale, &purchase]
            .iter()
            .map(|e| db.add_entry(e, "manual", None, false, None, None).unwrap())
            .collect();
        db.add_entry(&draft, "manual", None, false, None, None).unwrap();
        db.confirm_entries(&ids).unwrap();

        let (bytes, res) = build_export(&db, "2026-10-01", "2026-10-31").unwrap();
        assert_eq!(res.entries, 2, "確定済みの2件だけを出力する");
        assert_eq!(res.rows, 2);
        let (text, _, _) = encoding_rs::SHIFT_JIS.decode(&bytes);
        assert!(!text.contains('\r'), "改行はLF");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], HEADER);
        assert_eq!(HEADER.split(',').count(), 27);
        // 1行目: 売掛金(対象外)/ 売上高(課税売上 10%)
        assert_eq!(
            lines[1],
            "1,2026/10/31,売掛金,,,,対象外,,480000,0,売上高,,,,課税売上 10%,,480000,0,楽天トラベル 売上,,,,,,,,"
        );
        // 2行目: カンマを含む摘要は引用符で囲む。補助科目・70%控除も出力される
        assert_eq!(
            lines[2],
            "2,2026/10/31,支払手数料,,,,課税仕入 10%,70%控除,66000,0,未払金,楽天トラベル,,,対象外,,66000,0,\"清掃代, 非適格\",,,,,,,,"
        );
        for l in &lines[1..] {
            assert_eq!(split_fields(l), 27, "{l}");
        }
        assert!(res.warnings.is_empty(), "{:?}", res.warnings);
    }

    #[test]
    fn compound_entry_pairs_lines_and_pads_with_zero_rows() {
        let db = temp_db("compound");
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap();
        let nl = |side: &str, account: &str, amount: i64, tax: &str| crate::db::NewLine {
            side: side.into(),
            account_id: acc(account).id,
            sub_id: None,
            amount,
            tax_code: tax.into(),
            tax_rate: if tax == "out_of_scope" { 0 } else { 10 },
            tax_amount: None,
            invoice_status: None,
        };
        // 借方2行・貸方1行
        let e = NewEntry {
            date: "2026-10-31".into(),
            description: "複合".into(),
            lines: vec![
                nl("debit", "売掛金", 360_000, "out_of_scope"),
                nl("debit", "支払手数料", 10_500, "taxable_purchase"),
                nl("credit", "売上高", 370_500, "taxable_sale"),
            ],
        };
        let id = db.add_entry(&e, "manual", None, false, None, None).unwrap();
        db.confirm_entries(&[id]).unwrap();
        let (bytes, res) = build_export(&db, "2026-10-01", "2026-10-31").unwrap();
        assert_eq!((res.entries, res.rows), (1, 2));
        let (text, _, _) = encoding_rs::SHIFT_JIS.decode(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        // 同じ取引Noで2行。2行目は貸方が空(金額0)
        assert!(lines[1].starts_with("1,2026/10/31,売掛金,,,,対象外,,360000,0,売上高,,,,課税売上 10%,,370500,0,"), "{}", lines[1]);
        assert!(lines[2].starts_with("1,2026/10/31,支払手数料,,,,課税仕入 10%,,10500,0,,,,,,,0,0,"), "{}", lines[2]);
    }

    #[test]
    fn tax_amount_is_always_zero_and_text_is_sanitized() {
        let db = temp_db("sanitize");
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap();
        // 税額を手で指定した仕訳でも、税額の列は0
        let e = NewEntry::simple(
            "2026-10-31", "引用符\"入り", (acc("支払手数料").id, None), (acc("未払金").id, None), 11_000,
            "taxable_purchase", 10, Some(999), None,
        );
        let long = NewEntry::simple(
            "2026-10-31", &"あ".repeat(250), (acc("現金").id, None), (acc("売上高").id, None), 100,
            "taxable_sale", 10, None, None,
        );
        let ids: Vec<i64> = [&e, &long].iter().map(|x| db.add_entry(x, "manual", None, false, None, None).unwrap()).collect();
        db.confirm_entries(&ids).unwrap();
        let (bytes, res) = build_export(&db, "2026-10-01", "2026-10-31").unwrap();
        let (text, _, _) = encoding_rs::SHIFT_JIS.decode(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[1].contains(",11000,0,"), "{}", lines[1]);
        assert!(!lines[1].contains("999"), "手で指定した税額は出力しない: {}", lines[1]);
        assert!(lines[1].contains("引用符”入り"), "{}", lines[1]);
        let desc2 = lines[2].split(',').nth(18).unwrap();
        assert_eq!(desc2.chars().count(), 200);
        assert!(res.warnings.iter().any(|w| w.contains("200字")));
        assert!(res.warnings.iter().any(|w| w.contains("置き換え")));
    }

    #[test]
    fn empty_range_is_an_error() {
        let db = temp_db("empty");
        assert!(build_export(&db, "2026-10-01", "2026-10-31").is_err());
    }

    /// 引用符を考慮した列数
    fn split_fields(line: &str) -> usize {
        let mut n = 1;
        let mut quoted = false;
        for c in line.chars() {
            match c {
                '"' => quoted = !quoted,
                ',' if !quoted => n += 1,
                _ => {}
            }
        }
        n
    }
}
