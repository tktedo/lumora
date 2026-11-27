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
    /// 個人事業主の貸借対照表: 期首の金額(法人では常に None)
    pub opening: Option<i64>,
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
    /// 期首残高(同じ符号の向き)
    pre: i64,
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
            pre: 0,
        });
        a.bal += if debit { net } else { -net };
        let pre = r.pre_dr - r.pre_cr;
        a.pre += if debit { pre } else { -pre };
    }
    let mut v: Vec<Acct> = map.into_values().collect();
    v.sort_by_key(|a| a.sort);
    v
}

fn line(label: &str, amount: Option<i64>, kind: &str, level: u8) -> FsLine {
    FsLine { label: label.to_string(), amount, kind: kind.to_string(), level, opening: None }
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

#[allow(dead_code)]
pub fn build(db: &Db, from: &str, to: &str, fiscal_end_month: i64, view: TaxView) -> Result<Statements, String> {
    build_for(db, from, to, fiscal_end_month, view, false)
}

/// `sole`=true で個人事業主(青色申告決算書の形)
pub fn build_for(db: &Db, from: &str, to: &str, fiscal_end_month: i64, view: TaxView, sole: bool) -> Result<Statements, String> {
    let tb = db.trial_balance(from, from, to, fiscal_end_month, view).map_err(|e| e.to_string())?;
    let accts = aggregate(&tb.rows);
    let b = Builder { accts: &accts };
    let bs = "貸借対照表";
    let pl_r = "損益計算書";
    let mut warnings = Vec::new();
    if sole {
        return build_sole(db, &tb, &accts, from, to, view);
    }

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

/// 個人事業主の決算書(青色申告決算書・一般用の損益計算書と貸借対照表の形)
fn build_sole(
    db: &Db,
    tb: &crate::db::TrialBalance,
    accts: &[Acct],
    from: &str,
    to: &str,
    view: TaxView,
) -> Result<Statements, String> {
    let bs = "貸借対照表";
    let pl_r = "損益計算書";
    let mut warnings = Vec::new();
    let pl_items = |cats: &[&str]| -> Vec<&Acct> {
        accts.iter().filter(|a| a.report == pl_r && cats.contains(&a.category.as_str()) && a.bal != 0).collect()
    };

    // ---- 損益計算書 ----
    let mut pl = Vec::new();
    let sales_items = pl_items(&["売上高"]);
    let sales: i64 = sales_items.iter().map(|a| a.bal).sum();
    pl.push(line("売上(収入)金額", None, "heading", 0));
    for a in &sales_items {
        pl.push(line(&a.name, Some(a.bal), "item", 1));
    }
    pl.push(line("売上(収入)金額 計", Some(sales), "subtotal", 0));

    let find = |cat: &str| -> i64 { accts.iter().filter(|a| a.report == pl_r && a.category == cat).map(|a| a.bal).sum() };
    let (open_stock, purchase, close_stock, transfer) =
        (find("期首棚卸高"), find("当期仕入高"), find("期末棚卸高"), find("他勘定振替高"));
    let cogs = open_stock + purchase + transfer - close_stock;
    let has_cogs = open_stock != 0 || purchase != 0 || close_stock != 0 || transfer != 0;
    if has_cogs {
        pl.push(line("売上原価", None, "heading", 0));
        pl.push(line("期首商品(製品)棚卸高", Some(open_stock), "item", 1));
        pl.push(line("仕入金額(製品製造原価)", Some(purchase), "item", 1));
        if transfer != 0 {
            pl.push(line("他勘定振替高(家事消費など)", Some(transfer), "item", 1));
        }
        pl.push(line("期末商品(製品)棚卸高", Some(close_stock), "item", 1));
        pl.push(line("差引原価", Some(cogs), "subtotal", 0));
    }
    let gross = sales - cogs;
    pl.push(line("差引金額(粗利)", Some(gross), "total", 0));

    // 経費: 販売費及び一般管理費(専従者給与を除く)と営業外費用(支払利息など)
    let mut expense_items: Vec<&Acct> = pl_items(&["販売費及び一般管理費", "営業外費用"]);
    expense_items.retain(|a| a.name != "専従者給与");
    let expenses: i64 = expense_items.iter().map(|a| a.bal).sum();
    pl.push(line("経費", None, "heading", 0));
    for a in &expense_items {
        pl.push(line(&a.name, Some(a.bal), "item", 1));
    }
    pl.push(line("経費 計", Some(expenses), "subtotal", 0));
    let after_expenses = gross - expenses;
    pl.push(line("差引金額", Some(after_expenses), "total", 0));

    // 営業外収益(雑収入・受取利息など)は、事業所得の収入に含める
    let other_items = pl_items(&["営業外収益"]);
    let other_income: i64 = other_items.iter().map(|a| a.bal).sum();
    if !other_items.is_empty() {
        pl.push(line("その他の収入", None, "heading", 0));
        for a in &other_items {
            pl.push(line(&a.name, Some(a.bal), "item", 1));
        }
        pl.push(line("その他の収入 計", Some(other_income), "subtotal", 0));
    }
    let family: i64 = accts.iter().filter(|a| a.report == pl_r && a.name == "専従者給与").map(|a| a.bal).sum();
    if family != 0 {
        pl.push(line("専従者給与", Some(family), "item", 0));
    }
    let profit = after_expenses + other_income - family;
    pl.push(line("青色申告特別控除前の所得金額", Some(profit), "total", 0));

    let special_income: i64 = pl_items(&["特別利益"]).iter().map(|a| a.bal).sum();
    let special_loss: i64 = pl_items(&["特別損失"]).iter().map(|a| a.bal).sum();
    let tax: i64 = pl_items(&["法人税等", "法人税等調整額"]).iter().map(|a| a.bal).sum();
    let net_profit = tb.period_profit;
    if special_income != 0 || special_loss != 0 {
        warnings.push("特別利益・特別損失の科目に金額があります。固定資産の売却損益などは事業所得に含まれません(譲渡所得として別に申告します)。含めない場合は、仕訳を直してください".into());
    }
    if tax != 0 {
        warnings.push("「法人税等」に金額があります。個人事業主の所得税・住民税は、事業主貸で処理します".into());
    }
    if profit + special_income - special_loss - tax != net_profit {
        warnings.push(format!(
            "損益計算書の所得金額({profit})と貸借対照表側の損益({net_profit})が一致しません。「分類外」の損益科目がないか確認してください"
        ));
    }
    warnings.push("青色申告特別控除額(65万円・55万円・10万円)は、所得金額から差し引く前の金額までを表示しています".into());

    // ---- 貸借対照表(期首・期末) ----
    let owner_draw = "事業主貸";
    let is_equity = |a: &Acct| a.name == "元入金" || a.name == "事業主借";
    let assets: Vec<&Acct> = accts
        .iter()
        .filter(|a| {
            a.report == bs && BS_DEBIT.contains(&a.category.as_str()) && a.name != owner_draw && (a.bal != 0 || a.pre != 0)
        })
        .collect();
    let mut left = vec![line("資産の部", None, "heading", 0)];
    let (mut a_close, mut a_open) = (0, 0);
    let push_item = |v: &mut Vec<FsLine>, name: &str, close: i64, open: i64| {
        let mut l = line(name, Some(close), "item", 1);
        l.opening = Some(open);
        v.push(l);
    };
    for a in &assets {
        push_item(&mut left, &a.name, a.bal, a.pre);
        a_close += a.bal;
        a_open += a.pre;
    }
    let draw = accts.iter().find(|a| a.name == owner_draw);
    let (draw_close, draw_open) = draw.map(|a| (a.bal, a.pre)).unwrap_or((0, 0));
    if draw_close != 0 || draw_open != 0 {
        push_item(&mut left, owner_draw, draw_close, draw_open);
        a_close += draw_close;
        a_open += draw_open;
    }
    let unknown: i64 = accts.iter().filter(|a| a.report == bs && a.category == "諸口").map(|a| a.bal).sum();
    if unknown != 0 {
        warnings.push("貸借対照表に「未確定勘定」の残高があります。正しい科目に直してください".to_string());
        a_close += unknown;
    }
    let mut total_l = line("資産合計", Some(a_close), "total", 0);
    total_l.opening = Some(a_open);
    left.push(total_l);

    let liabs: Vec<&Acct> = accts
        .iter()
        .filter(|a| {
            a.report == bs
                && ["仕入債務", "その他流動負債", "固定負債"].contains(&a.category.as_str())
                && (a.bal != 0 || a.pre != 0)
        })
        .collect();
    let mut right = vec![line("負債の部", None, "heading", 0)];
    let (mut l_close, mut l_open) = (0, 0);
    for a in &liabs {
        push_item(&mut right, &a.name, a.bal, a.pre);
        l_close += a.bal;
        l_open += a.pre;
    }
    let mut sub = line("負債合計", Some(l_close), "subtotal", 0);
    sub.opening = Some(l_open);
    right.push(sub);

    right.push(line("資本の部", None, "heading", 0));
    // 元入金 = 元入金の科目 + 前期までの損益(期首の元入金に組み入れる)
    let own = |name: &str| accts.iter().find(|a| a.name == name).map(|a| (a.bal, a.pre)).unwrap_or((0, 0));
    let (cap_c, cap_o) = own("元入金");
    let (draw_c, draw_o) = own("事業主借");
    let cap_open = cap_o + tb.prior_profit;
    let cap_close = cap_c + tb.prior_profit + tb.ytd_pre_profit;
    let mut eq_close = 0;
    let mut eq_open = 0;
    if cap_close != 0 || cap_open != 0 {
        push_item(&mut right, "元入金", cap_close, cap_open);
        eq_close += cap_close;
        eq_open += cap_open;
    }
    if draw_c != 0 || draw_o != 0 {
        push_item(&mut right, "事業主借", draw_c, draw_o);
        eq_close += draw_c;
        eq_open += draw_o;
    }
    // 資本の部の他の科目(資本金など、個人では通常使わない)
    for a in accts.iter().filter(|a| {
        a.report == bs && !is_equity(a) && !BS_DEBIT.contains(&a.category.as_str())
            && !["仕入債務", "その他流動負債", "固定負債"].contains(&a.category.as_str())
            && (a.bal != 0 || a.pre != 0)
    }) {
        push_item(&mut right, &a.name, a.bal, a.pre);
        eq_close += a.bal;
        eq_open += a.pre;
    }
    let mut p = line("青色申告特別控除前の所得金額", Some(net_profit), "item", 1);
    p.opening = Some(0);
    right.push(p);
    eq_close += net_profit;
    let total_close = l_close + eq_close;
    let mut total_r = line("負債・資本合計", Some(total_close), "total", 0);
    total_r.opening = Some(l_open + eq_open);
    right.push(total_r);
    if a_close != total_close {
        warnings.push(format!("貸借対照表の資産合計({a_close})と負債・資本合計({total_close})が一致しません"));
    }
    if a_open != l_open + eq_open {
        warnings.push(format!(
            "期首の資産合計({a_open})と負債・資本合計({})が一致しません。開始残高を確認してください",
            l_open + eq_open
        ));
    }

    // 経費の内訳(販売費及び一般管理費のうち専従者給与を除く)は、損益計算書に載せているので内訳表は同じ内容
    let mut sga = vec![line("経費の内訳", None, "heading", 0)];
    for a in &expense_items {
        sga.push(line(&a.name, Some(a.bal), "item", 1));
    }
    sga.push(line("合計", Some(expenses), "total", 0));

    let basis = if view == TaxView::Exclusive || tb.basis == "exclusive" { "exclusive" } else { "inclusive" };
    if tb.basis == "exclusive" {
        for name in ["仮払消費税", "仮受消費税"] {
            let bal: i64 = accts.iter().filter(|a| a.name == name).map(|a| a.bal).sum();
            if bal != 0 {
                warnings.push(format!("{name}が{bal}円残っています。税抜経理では、決算整理で消費税の精算を入力してください"));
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
        total_assets: a_close,
        total_liab_equity: total_close,
        net_profit,
        basis: basis.to_string(),
        warnings,
    })
}

#[cfg(test)]
mod sole_tests {
    use super::*;
    use crate::db::NewEntry;

    fn add(db: &Db, date: &str, d: &str, c: &str, amount: i64) {
        let id = |n: &str| db.account_by_name(n).unwrap().unwrap_or_else(|| panic!("科目なし: {n}")).id;
        let e = NewEntry::simple(date, "t", (id(d), None), (id(c), None), amount, "out_of_scope", 0, None, None);
        db.add_entry(&e, "manual", None, false, None, None).unwrap();
    }

    fn amount(lines: &[FsLine], label: &str) -> Option<i64> {
        lines.iter().find(|l| l.label == label).and_then(|l| l.amount)
    }

    #[test]
    fn sole_proprietor_statements() {
        let path = std::env::temp_dir().join(format!("kaikei-test-sole-{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::open(&path).unwrap();
        // 期首(2026-01-01)前: 元入金、前年の所得
        add(&db, "2025-12-31", "普通預金", "元入金", 500_000);
        add(&db, "2025-06-01", "普通預金", "売上高", 100_000);
        // 当期
        add(&db, "2026-03-01", "普通預金", "売上高", 1_000_000);
        add(&db, "2026-03-05", "備品・消耗品費", "普通預金", 200_000);
        add(&db, "2026-03-10", "専従者給与", "普通預金", 300_000);
        add(&db, "2026-04-01", "事業主貸", "普通預金", 50_000);
        add(&db, "2026-04-02", "普通預金", "事業主借", 20_000);

        let s = build_for(&db, "2026-01-01", "2026-12-31", 12, TaxView::Settings, true).unwrap();
        assert_eq!(amount(&s.pl, "売上(収入)金額 計"), Some(1_000_000));
        assert_eq!(amount(&s.pl, "経費 計"), Some(200_000));
        assert_eq!(amount(&s.pl, "専従者給与"), Some(300_000));
        assert_eq!(amount(&s.pl, "青色申告特別控除前の所得金額"), Some(500_000));
        assert_eq!(s.total_assets, s.total_liab_equity);
        let open = |lines: &[FsLine], label: &str| lines.iter().find(|l| l.label == label).and_then(|l| l.opening);
        assert_eq!(open(&s.bs_right, "元入金"), Some(600_000)); // 元入金 + 前年の所得
        assert_eq!(amount(&s.bs_right, "元入金"), Some(600_000));
        assert_eq!(amount(&s.bs_right, "事業主借"), Some(20_000));
        assert_eq!(amount(&s.bs_left, "事業主貸"), Some(50_000));
        assert!(s.warnings.iter().all(|w| !w.contains("一致しません")), "{:?}", s.warnings);
    }
}
