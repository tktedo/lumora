//! 決算書(貸借対照表・損益計算書・販売費及び一般管理費の内訳)の組み立て。
//! 集計は残高試算表と同じ(Db::trial_balance)。表示用の行(科目・金額・小計)に整える。

use crate::db::{Db, TaxView, TbRow, REVENUE_CATEGORIES};
use serde::Serialize;
use std::collections::HashMap;

/// 決算書の1行
#[derive(Serialize, Clone, Debug)]
pub struct FsLine {
    pub label: String,
    /// 見出し行は None
    pub amount: Option<i64>,
    /// "heading" / "item" / "subtotal" / "total"
    pub kind: String,
    pub level: u8,
}

#[derive(Serialize)]
pub struct Statements {
    /// 貸借対照表(勘定式)の左側(資産)と右側(負債・純資産)
    pub bs_left: Vec<FsLine>,
    pub bs_right: Vec<FsLine>,
    /// 損益計算書(報告式)
    pub pl: Vec<FsLine>,
    /// 販売費及び一般管理費の内訳
    pub sga: Vec<FsLine>,
    pub total_assets: i64,
    pub total_liab_equity: i64,
    pub net_profit: i64,
    /// 集計に使った金額の基準: "inclusive" / "exclusive"
    pub basis: String,
    /// 決算書を出す前に確認したい点
    pub warnings: Vec<String>,
}

const BS_DEBIT: &[&str] = &[
    "現金及び預金", "売上債権", "有価証券", "棚卸資産", "その他流動資産",
    "有形固定資産", "無形固定資産", "投資その他の資産", "繰延資産", "諸口",
];

struct Acct {
    name: String,
    report: String,
    category: String,
    sort: i64,
    /// 期末残高(資産・費用は借方が正、負債・純資産・収益は貸方が正)
    bal: i64,
}

fn debit_nature(report: &str, category: &str) -> bool {
    if report == "貸借対照表" {
        BS_DEBIT.contains(&category)
    } else {
        !REVENUE_CATEGORIES.contains(&category)
    }
}

fn aggregate(rows: &[TbRow]) -> Vec<Acct> {
    let mut map: HashMap<i64, Acct> = HashMap::new();
    for r in rows {
        let debit = debit_nature(&r.report, &r.category);
        let net = (r.pre_dr - r.pre_cr) + (r.dr - r.cr);
        let a = map.entry(r.account_id).or_insert_with(|| Acct {
            name: r.name.clone(),
            report: r.report.clone(),
            category: r.category.clone(),
            sort: r.sort_order,
            bal: 0,
        });
        a.bal += if debit { net } else { -net };
    }
    let mut v: Vec<Acct> = map.into_values().collect();
    v.sort_by_key(|a| a.sort);
    v
}

fn line(label: &str, amount: Option<i64>, kind: &str, level: u8) -> FsLine {
    FsLine { label: label.to_string(), amount, kind: kind.to_string(), level }
}

struct Builder<'a> {
    accts: &'a [Acct],
}

impl<'a> Builder<'a> {
    fn items(&self, report: &str, cats: &[&str]) -> Vec<&'a Acct> {
        let mut out = Vec::new();
        for c in cats {
            out.extend(self.accts.iter().filter(|a| a.report == report && a.category == *c && a.bal != 0));
        }
        out
    }

    /// 見出し・科目・小計をまとめて追加し、合計を返す(科目がなければ何も追加しない)
    fn group(
        &self,
        out: &mut Vec<FsLine>,
        report: &str,
        title: &str,
        cats: &[&str],
        total_label: &str,
        level: u8,
        always: bool,
    ) -> i64 {
        let items = self.items(report, cats);
        if items.is_empty() && !always {
            return 0;
        }
        if !title.is_empty() {
            out.push(line(title, None, "heading", level));
        }
        let mut sum = 0;
        for a in &items {
            out.push(line(&a.name, Some(a.bal), "item", level + 1));
            sum += a.bal;
        }
        if !total_label.is_empty() {
            out.push(line(total_label, Some(sum), "subtotal", level));
        }
        sum
    }
}

pub fn build(db: &Db, from: &str, to: &str, fiscal_end_month: i64, view: TaxView) -> Result<Statements, String> {
    let tb = db.trial_balance(from, from, to, fiscal_end_month, view).map_err(|e| e.to_string())?;
    let accts = aggregate(&tb.rows);
    let b = Builder { accts: &accts };
    let bs = "貸借対照表";
    let pl_r = "損益計算書";
    let mut warnings = Vec::new();

    // ---- 貸借対照表: 資産(左) ----
    let mut left = vec![line("資産の部", None, "heading", 0)];
    let current = b.group(
        &mut left, bs, "流動資産",
        &["現金及び預金", "売上債権", "有価証券", "棚卸資産", "その他流動資産"],
        "流動資産合計", 1, false,
    );
    let mut fixed_lines = Vec::new();
    let mut fixed = 0;
    for (title, cat, total) in [
        ("有形固定資産", "有形固定資産", "有形固定資産合計"),
        ("無形固定資産", "無形固定資産", "無形固定資産合計"),
        ("投資その他の資産", "投資その他の資産", "投資その他の資産合計"),
    ] {
        fixed += b.group(&mut fixed_lines, bs, title, &[cat], total, 2, false);
    }
    if !fixed_lines.is_empty() {
        left.push(line("固定資産", None, "heading", 1));
        left.extend(fixed_lines);
        left.push(line("固定資産合計", Some(fixed), "subtotal", 1));
    }
    let deferred = b.group(&mut left, bs, "繰延資産", &["繰延資産"], "繰延資産合計", 1, false);
    let unknown = b.group(&mut left, bs, "", &["諸口"], "", 1, false);
    if unknown != 0 {
        warnings.push("貸借対照表に「未確定勘定」の残高があります。正しい科目に直してください".to_string());
    }
    let total_assets = current + fixed + deferred + unknown;
    left.push(line("資産合計", Some(total_assets), "total", 0));

    // ---- 貸借対照表: 負債・純資産(右) ----
    let mut right = vec![line("負債の部", None, "heading", 0)];
    let cur_liab = b.group(
        &mut right, bs, "流動負債", &["仕入債務", "その他流動負債"], "流動負債合計", 1, false,
    );
    let fix_liab = b.group(&mut right, bs, "固定負債", &["固定負債"], "固定負債合計", 1, false);
    let liab = cur_liab + fix_liab;
    right.push(line("負債合計", Some(liab), "subtotal", 0));

    right.push(line("純資産の部", None, "heading", 0));
    right.push(line("株主資本", None, "heading", 1));
    let capital = b.group(&mut right, bs, "", &["資本金"], "", 1, false);
    let cap_surplus = b.group(
        &mut right, bs, "資本剰余金", &["資本準備金", "その他資本剰余金"], "資本剰余金合計", 2, false,
    );
    // 利益剰余金: 繰越利益剰余金は、科目の残高 + 前期までの損益 + 当期首から集計開始前の損益。当期純利益は別に示す
    let own_retained: i64 = accts
        .iter()
        .filter(|a| a.report == bs && a.category == "繰越利益剰余金")
        .map(|a| a.bal)
        .sum();
    let retained_prior = own_retained + tb.prior_profit + tb.ytd_pre_profit;
    let net_profit = tb.period_profit;
    let mut profit_lines = Vec::new();
    let reserves = b.group(&mut profit_lines, bs, "", &["利益準備金", "積立金等"], "", 2, false);
    if retained_prior != 0 {
        profit_lines.push(line("繰越利益剰余金", Some(retained_prior), "item", 2));
    }
    if net_profit != 0 {
        profit_lines.push(line("当期純利益", Some(net_profit), "item", 2));
    }
    let profit_surplus = reserves + retained_prior + net_profit;
    if !profit_lines.is_empty() {
        right.push(line("利益剰余金", None, "heading", 2));
        right.extend(profit_lines);
        right.push(line("利益剰余金合計", Some(profit_surplus), "subtotal", 2));
    }
    let treasury = b.group(
        &mut right, bs, "", &["新株式申込証拠金", "自己株式", "自己株式申込証拠金"], "", 1, false,
    );
    let shareholders = capital + cap_surplus + profit_surplus + treasury;
    right.push(line("株主資本合計", Some(shareholders), "subtotal", 1));
    let other_equity = b.group(&mut right, bs, "", &["評価・換算差額等", "新株予約権"], "", 1, false);
    let net_assets = shareholders + other_equity;
    right.push(line("純資産合計", Some(net_assets), "subtotal", 0));
    let total_le = liab + net_assets;
    right.push(line("負債・純資産合計", Some(total_le), "total", 0));
    if total_assets != total_le {
        warnings.push(format!(
            "貸借対照表の資産合計({total_assets})と負債・純資産合計({total_le})が一致しません"
        ));
    }

    // ---- 損益計算書(報告式) ----
    let mut pl = Vec::new();
    let sales = b.group(&mut pl, pl_r, "売上高", &["売上高"], "売上高合計", 0, true);
    let mut cogs_lines = Vec::new();
    let cogs = b.group(
        &mut cogs_lines, pl_r, "売上原価",
        &["期首棚卸高", "当期仕入高", "他勘定振替高", "期末棚卸高"], "売上原価合計", 0, false,
    );
    pl.extend(cogs_lines);
    let gross = sales - cogs;
    pl.push(line("売上総利益", Some(gross), "total", 0));
    let sga_items = b.items(pl_r, &["販売費及び一般管理費"]);
    let sga_total: i64 = sga_items.iter().map(|a| a.bal).sum();
    pl.push(line("販売費及び一般管理費", Some(sga_total), "item", 0));
    let operating = gross - sga_total;
    pl.push(line("営業利益", Some(operating), "total", 0));
    let non_op_income = b.group(&mut pl, pl_r, "営業外収益", &["営業外収益"], "営業外収益合計", 0, false);
    let non_op_expense = b.group(&mut pl, pl_r, "営業外費用", &["営業外費用"], "営業外費用合計", 0, false);
    let ordinary = operating + non_op_income - non_op_expense;
    pl.push(line("経常利益", Some(ordinary), "total", 0));
    let special_income = b.group(&mut pl, pl_r, "特別利益", &["特別利益"], "特別利益合計", 0, false);
    let special_loss = b.group(&mut pl, pl_r, "特別損失", &["特別損失"], "特別損失合計", 0, false);
    let before_tax = ordinary + special_income - special_loss;
    pl.push(line("税引前当期純利益", Some(before_tax), "total", 0));
    let mut tax = 0;
    for a in b.items(pl_r, &["法人税等", "法人税等調整額"]) {
        pl.push(line(&a.name, Some(a.bal), "item", 0));
        tax += a.bal;
    }
    let profit = before_tax - tax;
    pl.push(line("当期純利益", Some(profit), "total", 0));
    if profit != net_profit {
        warnings.push(format!(
            "損益計算書の当期純利益({profit})と貸借対照表の当期純利益({net_profit})が一致しません。「分類外」の損益科目がないか確認してください"
        ));
    }

    // ---- 販売費及び一般管理費の内訳 ----
    let mut sga = vec![line("販売費及び一般管理費", None, "heading", 0)];
    for a in &sga_items {
        sga.push(line(&a.name, Some(a.bal), "item", 1));
    }
    sga.push(line("合計", Some(sga_total), "total", 0));

    // ---- 決算書を出す前の確認事項 ----
    let basis = if view == TaxView::Exclusive || tb.basis == "exclusive" { "exclusive" } else { "inclusive" };
    if tb.basis == "exclusive" {
        for name in ["仮払消費税", "仮受消費税"] {
            let bal: i64 = accts.iter().filter(|a| a.name == name).map(|a| a.bal).sum();
            if bal != 0 {
                warnings.push(format!(
                    "{name}が{bal}円残っています。税抜経理では、決算整理で消費税の精算(未払消費税などへの振替)を入力してください"
                ));
            }
        }
    }
    let unconfirmed = db
        .entries()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|e| !e.confirmed && e.date.as_str() >= from && e.date.as_str() <= to)
        .count();
    if unconfirmed > 0 {
        warnings.push(format!("未確定の仕訳が{unconfirmed}件あります(決算書には含まれています)"));
    }

    Ok(Statements {
        bs_left: left,
        bs_right: right,
        pl,
        sga,
        total_assets,
        total_liab_equity: total_le,
        net_profit,
        basis: basis.to_string(),
        warnings,
    })
}
