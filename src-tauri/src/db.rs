use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 勘定科目マスタ(freee法人用の科目一覧をもとにした初期データ)
pub(crate) const MASTER_ACCOUNTS: &str = include_str!("master_accounts.tsv");
/// どの顧問先でも共通に使える補助科目(顧問先固有の取引先名などは含めない)
const MASTER_SUB_ACCOUNTS: &str = include_str!("master_sub_accounts.tsv");

/// 損益計算書のうち「収益」に当たる分類(それ以外の損益科目は費用として扱う)
pub const REVENUE_CATEGORIES: &[&str] = &["売上高", "営業外収益", "特別利益"];

/// 消費税の税区分(正規化したコード)
pub const TAX_CODES: &[&str] = &[
    "taxable_sale",
    "taxable_purchase",
    "sale_return",
    "purchase_return",
    "nontax_sale",
    "nontax_purchase",
    "out_of_scope",
];

/// 課税取引(税額が発生する区分)か
pub fn is_taxable_code(code: &str) -> bool {
    matches!(code, "taxable_sale" | "taxable_purchase" | "sale_return" | "purchase_return")
}

/// 仕入側(仮払消費税に関わる)区分か
fn is_purchase_kind(code: &str) -> bool {
    matches!(code, "taxable_purchase" | "purchase_return")
}

/// 税込金額に含まれる消費税額(円未満切り捨て)
pub fn tax_included(amount: i64, rate: i64) -> i64 {
    if rate <= 0 {
        0
    } else {
        amount * rate / (100 + rate)
    }
}

/// freeeの税区分表記(例: "課仕 10%")を、正規化した税区分コードと税率に変換する
pub fn default_tax(tax_class: &str) -> (&'static str, i64) {
    let rate = if tax_class.contains("10%") {
        10
    } else if tax_class.contains("8%") {
        8
    } else {
        10
    };
    if tax_class.starts_with("課仕-返還") {
        ("purchase_return", rate)
    } else if tax_class.starts_with("課売-返還") || tax_class.starts_with("課売-貸倒") {
        ("sale_return", rate)
    } else if tax_class.starts_with("課仕") {
        ("taxable_purchase", rate)
    } else if tax_class.starts_with("課売") {
        ("taxable_sale", rate)
    } else if tax_class.starts_with("非仕") {
        ("nontax_purchase", 0)
    } else if tax_class.starts_with("非売") {
        ("nontax_sale", 0)
    } else {
        ("out_of_scope", 0)
    }
}

/// 借方・貸方の科目の既定税区分から、仕訳の税区分を推定する(借方優先。どちらも対象外なら対象外)
pub fn suggest_tax(debit: &Account, credit: &Account) -> (String, i64) {
    for a in [debit, credit] {
        if a.default_tax_code != "out_of_scope" {
            return (a.default_tax_code.clone(), a.default_tax_rate);
        }
    }
    ("out_of_scope".to_string(), 0)
}

/// インボイス未登録事業者等からの課税仕入れについて、仕入税額控除できる割合(%)。
/// 令和8年度税制改正後の経過措置(2026/10/1〜70%、以降2年ごとに50%・30%、2031/10/1〜0%)。
/// 出典は弥生会計の解説ページ。確定したら国税庁の公表内容で確認すること。
pub fn transitional_pct(date: &str) -> i64 {
    if date < "2023-10-01" {
        100
    } else if date <= "2026-09-30" {
        80
    } else if date <= "2028-09-30" {
        70
    } else if date <= "2030-09-30" {
        50
    } else if date <= "2031-09-30" {
        30
    } else {
        0
    }
}

/// 日付が属する事業年度(終了日の属する年)。個人事業主は決算月12なので暦年
pub fn fiscal_year_of(date: &str, fiscal_end_month: i64) -> i64 {
    let year: i64 = date.get(0..4).and_then(|y| y.parse().ok()).unwrap_or(0);
    let month: i64 = date.get(5..7).and_then(|m| m.parse().ok()).unwrap_or(1);
    year + if month > fiscal_end_month { 1 } else { 0 }
}

/// 顧問先の消費税の取扱い(事業年度ごと。設定のない年度は直前の設定を引き継ぐ)
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TaxSetting {
    /// 事業年度の終了日の属する年
    pub fiscal_year: i64,
    /// "exempt"(免税事業者) / "taxable"(課税事業者)
    pub status: String,
    /// "inclusive"(税込経理) / "exclusive"(税抜経理)
    pub method: String,
    /// "none"(免税) / "standard"(原則課税) / "simplified"(簡易課税) / "special20"(2割特例) / "special30"(3割特例)
    pub calc: String,
    /// 簡易課税の事業区分(第1種〜第6種)。簡易課税以外は0
    pub simplified_category: i64,
    pub invoice_registered: bool,
    pub registration_number: String,
    /// 少額特例(1万円未満の課税仕入れは請求書なしで全額控除)を適用するか
    pub small_amount_rule: bool,
}

impl TaxSetting {
    /// 組み合わせを検証し、免税事業者などの固定値を正規化する
    pub fn normalize(&mut self) -> Result<(), String> {
        self.registration_number = self.registration_number.trim().to_string();
        let reg = &self.registration_number;
        if !reg.is_empty()
            && !(reg.len() == 14 && reg.starts_with('T') && reg[1..].chars().all(|c| c.is_ascii_digit()))
        {
            return Err("登録番号は「T」+数字13桁で入力してください".into());
        }
        match self.status.as_str() {
            "exempt" => {
                self.method = "inclusive".into();
                self.calc = "none".into();
                self.simplified_category = 0;
            }
            "taxable" => {
                if !matches!(self.method.as_str(), "inclusive" | "exclusive") {
                    return Err("経理方式が不正です".into());
                }
                if !matches!(self.calc.as_str(), "standard" | "simplified" | "special20" | "special30") {
                    return Err("課税方式が不正です".into());
                }
                if self.calc == "simplified" {
                    if !(1..=6).contains(&self.simplified_category) {
                        return Err("簡易課税の事業区分(第1種〜第6種)を選択してください".into());
                    }
                } else {
                    self.simplified_category = 0;
                }
            }
            _ => return Err("事業者区分が不正です".into()),
        }
        if !(1900..=2200).contains(&self.fiscal_year) {
            return Err("年度が不正です".into());
        }
        Ok(())
    }
}

/// 試算表などの集計で消費税をどう扱うか
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TaxView {
    /// 顧問先の設定(年度ごと)どおり
    Settings,
    /// 税込で集計
    Inclusive,
    /// 税抜で集計(課税取引の消費税を仮払・仮受消費税に分ける)
    Exclusive,
}

impl TaxView {
    pub fn parse(s: &str) -> Self {
        match s {
            "inclusive" => TaxView::Inclusive,
            "exclusive" => TaxView::Exclusive,
            _ => TaxView::Settings,
        }
    }
}

#[derive(Serialize, Clone)]
pub struct Account {
    pub id: i64,
    pub name: String,
    /// "貸借対照表" / "損益計算書"
    pub report: String,
    pub category: String,
    pub statement_item: String,
    pub tax_class: String,
    /// 検索キー(入力のときの呼び出しコード)
    pub search_key: String,
    /// 使用する(オフにすると、入力の選択肢とAIの候補から外れる。過去の仕訳はそのまま)
    pub enabled: bool,
    /// 課税仕入れのときの、仕入先のインボイスの既定値: ""(指定なし) / "registered"(登録済み) / "unregistered"(未登録=免税事業者など)
    pub default_invoice: String,
    /// 税区分の既定値(freeeの税区分から換算)
    pub default_tax_code: String,
    pub default_tax_rate: i64,
}

#[derive(Serialize, Clone)]
pub struct SubAccount {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub search_key: String,
    /// この補助科目(仕入先など)の、インボイスの既定値(科目の既定値より優先)
    pub default_invoice: String,
    /// ICSの枝番(ICSへ出力するときに使う)
    pub ics_branch: Option<i64>,
}

/// 仕訳の1行(借方または貸方の1科目)。消費税は行ごとに持つ
#[derive(Serialize, Clone)]
pub struct EntryLine {
    pub id: i64,
    /// "debit"(借方) / "credit"(貸方)
    pub side: String,
    pub account_id: i64,
    pub account: String,
    pub sub_id: Option<i64>,
    pub sub: Option<String>,
    /// 税込金額
    pub amount: i64,
    pub tax_code: String,
    pub tax_rate: i64,
    /// 税込金額に含まれる消費税額
    pub tax_amount: i64,
    /// 課税仕入れの相手先: "registered"(適格請求書発行事業者) / "unregistered"(未登録)
    pub invoice_status: Option<String>,
}

/// 仕訳(複合仕訳に対応: 借方・貸方それぞれ1行以上。借方合計=貸方合計)
#[derive(Serialize)]
pub struct Entry {
    pub id: i64,
    pub date: String,
    pub description: String,
    /// 借方合計(=貸方合計)
    pub amount: i64,
    /// "manual"(手入力) または "evidence"(証憑から自動)
    pub source: String,
    pub evidence_id: Option<i64>,
    /// 自動仕訳のうち、Claudeの確信度が低く人の確認が必要なもの
    pub needs_review: bool,
    pub confidence: Option<f64>,
    pub note: Option<String>,
    /// 人が確認して確定した仕訳(確定すると修正・削除できない。ICSへは確定済みだけを出力する)
    pub confirmed: bool,
    /// 決算整理仕訳(ICSへは決修として出力する)
    pub closing: bool,
    pub lines: Vec<EntryLine>,
}

#[derive(Deserialize, Clone)]
pub struct NewLine {
    pub side: String,
    pub account_id: i64,
    pub sub_id: Option<i64>,
    pub amount: i64,
    #[serde(default = "default_tax_code_value")]
    pub tax_code: String,
    #[serde(default)]
    pub tax_rate: i64,
    /// 省略時は税込金額と税率から計算
    #[serde(default)]
    pub tax_amount: Option<i64>,
    #[serde(default)]
    pub invoice_status: Option<String>,
}

#[derive(Deserialize)]
pub struct NewEntry {
    pub date: String,
    pub description: String,
    pub lines: Vec<NewLine>,
}

/// 税区分に対応する側(その区分の消費税が現れる側): 課税仕入・売上返還・非課税仕入=借方、それ以外=貸方
pub fn tax_side(code: &str) -> &'static str {
    match code {
        "taxable_purchase" | "sale_return" | "nontax_purchase" => "debit",
        _ => "credit",
    }
}

impl NewEntry {
    /// 借方1行・貸方1行の仕訳。消費税は、税区分に対応する側の行にだけ付ける
    #[allow(clippy::too_many_arguments)]
    pub fn simple(
        date: &str,
        description: &str,
        debit: (i64, Option<i64>),
        credit: (i64, Option<i64>),
        amount: i64,
        tax_code: &str,
        tax_rate: i64,
        tax_amount: Option<i64>,
        invoice_status: Option<&str>,
    ) -> Self {
        let line = |side: &str, (account_id, sub_id): (i64, Option<i64>)| {
            let carries = tax_code != "out_of_scope" && tax_side(tax_code) == side;
            NewLine {
                side: side.to_string(),
                account_id,
                sub_id,
                amount,
                tax_code: if carries { tax_code.to_string() } else { "out_of_scope".to_string() },
                tax_rate: if carries { tax_rate } else { 0 },
                tax_amount: if carries { tax_amount } else { None },
                invoice_status: if carries { invoice_status.map(|s| s.to_string()) } else { None },
            }
        };
        NewEntry {
            date: date.to_string(),
            description: description.to_string(),
            lines: vec![line("debit", debit), line("credit", credit)],
        }
    }
}

#[cfg(test)]
impl Entry {
    pub fn side_names(&self, side: &str) -> Vec<String> {
        self.lines.iter().filter(|l| l.side == side).map(|l| l.account.clone()).collect()
    }
    pub fn first(&self, side: &str) -> &EntryLine {
        self.lines.iter().find(|l| l.side == side).unwrap()
    }
    /// 税区分が付いた最初の行
    pub fn taxed(&self) -> Option<&EntryLine> {
        self.lines.iter().find(|l| l.tax_code != "out_of_scope")
    }
}

fn default_tax_code_value() -> String {
    "out_of_scope".to_string()
}

#[derive(Serialize)]
pub struct Evidence {
    pub id: i64,
    pub path: String,
    pub file_name: String,
    /// pending / processing / done / error / duplicate
    pub status: String,
    pub error: Option<String>,
    pub entry_id: Option<i64>,
    pub created_at: String,
    pub processed_at: Option<String>,
}

#[derive(Serialize, Default)]
pub struct EvidenceCounts {
    pub pending: i64,
    pub error: i64,
    pub done: i64,
    pub duplicate: i64,
}

/// 残高試算表の1行(勘定科目×補助科目)。補助科目なしの取引は sub_id = None
#[derive(Serialize)]
pub struct TbRow {
    pub account_id: i64,
    pub name: String,
    pub report: String,
    pub category: String,
    pub sort_order: i64,
    pub sub_id: Option<i64>,
    pub sub_name: Option<String>,
    /// 期首時点(前期残高)の借方・貸方累計
    pub pre_dr: i64,
    pub pre_cr: i64,
    /// 期間中の借方・貸方金額
    pub dr: i64,
    pub cr: i64,
}

type Cp = (String, Option<String>, String, i64);

/// 元帳の下準備(開始残高の日付と、仕訳ごとの相手科目)
struct LedgerPrep {
    open_date: String,
    counters: std::collections::HashMap<(i64, bool), Vec<Cp>>,
}

/// 総勘定元帳の1行
#[derive(Serialize)]
pub struct LedgerRow {
    pub entry_id: i64,
    pub date: String,
    pub description: String,
    /// 相手科目(複数なら「諸口」)
    pub counter: String,
    pub counter_sub: Option<String>,
    pub tax_code: String,
    pub tax_rate: i64,
    pub counter_tax_code: String,
    pub counter_tax_rate: i64,
    pub sub_id: Option<i64>,
    pub sub_name: Option<String>,
    pub dr: i64,
    pub cr: i64,
}

/// 総勘定元帳。前期残高は借方・貸方の合計で持つ(貸借どちらを正とするかは画面側で決める)
#[derive(Serialize)]
pub struct Ledger {
    pub account_id: i64,
    pub name: String,
    pub report: String,
    pub category: String,
    pub pre_dr: i64,
    pub pre_cr: i64,
    pub rows: Vec<LedgerRow>,
}

#[derive(Serialize)]
pub struct TrialBalance {
    pub rows: Vec<TbRow>,
    /// 前事業年度までの損益累計(貸方−借方)。繰越利益剰余金に含める
    pub prior_profit: i64,
    /// 当事業年度の期首から集計開始日の前日までの損益
    pub ytd_pre_profit: i64,
    /// 集計期間中の損益
    pub period_profit: i64,
    /// 集計に使った金額の基準: "inclusive"(税込) / "exclusive"(税抜)
    pub basis: String,
}

#[derive(Serialize)]
pub struct MonthRow {
    pub month: String,
    pub revenue: i64,
    pub expense: i64,
}

#[derive(Serialize, Default)]
pub struct PeriodTotals {
    pub revenue: i64,
    pub expense: i64,
}

/// 顧問先ごとに1ファイルのSQLite
pub struct Db {
    pub(crate) conn: Connection,
}

/// 集計用の仕訳明細。build_lines() が作る一時テーブルを参照する
/// 前期残高に入れる明細の条件(試算表と元帳で共通。?1=期首 ?2=集計開始日 ?4=開始残高の日付)
const LEDGER_PRE: &str = "((a.report = '貸借対照表' AND l.date < ?2
                      AND (?4 = '' OR (l.op = 1 AND l.date = ?4) OR (l.op = 0 AND l.date > ?4)))
                    OR (a.report = '損益計算書' AND l.date >= ?1 AND l.date < ?2))";

const LINES_CTE: &str = "WITH lines AS (SELECT aid, sid, date, dr, cr, op FROM temp.lines)";

fn revenue_list() -> String {
    REVENUE_CATEGORIES
        .iter()
        .map(|c| format!("'{c}'"))
        .collect::<Vec<_>>()
        .join(",")
}

/// 旧スキーマ(勘定科目コード方式)の科目名を、新しい科目マスタの名称に対応づける
pub fn legacy_alias(name: &str) -> &str {
    match name {
        "消耗品費" => "備品・消耗品費",
        "車両費" => "車両燃料費",
        "外注費" => "業務委託料",
        "車輌燃料費" => "車両燃料費",
        other => other,
    }
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for n in names {
        if n? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 年度の設定を取り出す(なければ直前の年度の設定を引き継ぎ、それもなければ免税事業者・税込経理)
pub fn effective_setting(settings: &[TaxSetting], fiscal_year: i64) -> TaxSetting {
    settings
        .iter()
        .filter(|t| t.fiscal_year <= fiscal_year)
        .max_by_key(|t| t.fiscal_year)
        .cloned()
        .map(|mut t| {
            t.fiscal_year = fiscal_year;
            t
        })
        .unwrap_or(TaxSetting {
            fiscal_year,
            status: "exempt".into(),
            method: "inclusive".into(),
            calc: "none".into(),
            simplified_category: 0,
            invoice_registered: false,
            registration_number: String::new(),
            small_amount_rule: false,
        })
}

/// 課税仕入れの消費税のうち、仕入税額控除の対象とできる額。
/// 原則課税の課税事業者がインボイス未登録の相手先から仕入れた場合は経過措置の割合を掛ける
/// (少額特例を適用する1万円未満の取引は全額)。それ以外は全額とする。
fn split_deductible(setting: &TaxSetting, date: &str, amount: i64, tax: i64, rate: i64, invoice: Option<&str>) -> i64 {
    if setting.status == "taxable" && setting.calc == "standard" && invoice == Some("unregistered") {
        if setting.small_amount_rule && amount < 10_000 {
            return tax;
        }
        let pct = transitional_pct(date);
        // 税額が自動計算(税込金額から計算)のときは、切り捨ての前の正確な消費税額に割合を掛けてから切り捨てる
        // (MFと同じ。先に切り捨てた税額に掛けると、1円ずれることがある)。手で指定した税額には、そのまま掛ける
        if rate > 0 && tax == tax_included(amount, rate) {
            return amount * rate * pct / ((100 + rate) * 100);
        }
        return tax * pct / 100;
    }
    tax
}

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        // 手入力・バックグラウンド処理が同時にアクセスしても待てるようにする
        conn.busy_timeout(std::time::Duration::from_secs(5))?;

        let legacy = has_column(&conn, "accounts", "code")?;
        if legacy {
            conn.execute_batch(
                "DROP INDEX IF EXISTS idx_entries_date;
                 ALTER TABLE accounts RENAME TO accounts_old;
                 ALTER TABLE entries RENAME TO entries_old;",
            )?;
        }

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS accounts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                report TEXT NOT NULL,
                category TEXT NOT NULL,
                statement_item TEXT NOT NULL,
                tax_class TEXT NOT NULL,
                search_key TEXT,
                sort_order INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sub_accounts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                account_id INTEGER NOT NULL REFERENCES accounts(id),
                name TEXT NOT NULL,
                UNIQUE(account_id, name)
            );
            CREATE TABLE IF NOT EXISTS evidences (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT NOT NULL UNIQUE,
                file_name TEXT NOT NULL,
                sha256 TEXT,
                status TEXT NOT NULL DEFAULT 'pending',
                error TEXT,
                entry_id INTEGER,
                created_at TEXT NOT NULL DEFAULT (datetime('now','localtime')),
                processed_at TEXT
            );
            CREATE TABLE IF NOT EXISTS entries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                date TEXT NOT NULL,
                description TEXT NOT NULL,
                debit_account_id INTEGER NOT NULL REFERENCES accounts(id),
                debit_sub_id INTEGER REFERENCES sub_accounts(id),
                credit_account_id INTEGER NOT NULL REFERENCES accounts(id),
                credit_sub_id INTEGER REFERENCES sub_accounts(id),
                amount INTEGER NOT NULL CHECK (amount > 0),
                source TEXT NOT NULL DEFAULT 'manual',
                evidence_id INTEGER,
                needs_review INTEGER NOT NULL DEFAULT 0,
                confidence REAL,
                note TEXT,
                tax_code TEXT NOT NULL DEFAULT 'out_of_scope',
                tax_rate INTEGER NOT NULL DEFAULT 0,
                tax_amount INTEGER NOT NULL DEFAULT 0,
                invoice_status TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_entries_date ON entries(date);
            CREATE TABLE IF NOT EXISTS entry_lines (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                entry_id INTEGER NOT NULL,
                side TEXT NOT NULL CHECK (side IN ('debit','credit')),
                account_id INTEGER NOT NULL REFERENCES accounts(id),
                sub_id INTEGER REFERENCES sub_accounts(id),
                amount INTEGER NOT NULL CHECK (amount > 0),
                tax_code TEXT NOT NULL DEFAULT 'out_of_scope',
                tax_rate INTEGER NOT NULL DEFAULT 0,
                tax_amount INTEGER NOT NULL DEFAULT 0,
                invoice_status TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_entry_lines_entry ON entry_lines(entry_id);
            CREATE TABLE IF NOT EXISTS ics_accounts (
                code INTEGER PRIMARY KEY,
                name TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ics_account_map (
                account_id INTEGER PRIMARY KEY REFERENCES accounts(id),
                ics_code INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS prior_pl (
                month TEXT NOT NULL,
                account_id INTEGER NOT NULL REFERENCES accounts(id),
                net INTEGER NOT NULL,
                PRIMARY KEY (month, account_id)
            );
            CREATE TABLE IF NOT EXISTS period_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ics_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS api_usage (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                evidence_id INTEGER,
                model TEXT NOT NULL,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_creation_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL DEFAULT (datetime('now','localtime'))
            );
            CREATE TABLE IF NOT EXISTS tax_settings (
                fiscal_year INTEGER PRIMARY KEY,
                status TEXT NOT NULL,
                method TEXT NOT NULL,
                calc TEXT NOT NULL,
                simplified_category INTEGER NOT NULL DEFAULT 0,
                invoice_registered INTEGER NOT NULL DEFAULT 0,
                registration_number TEXT NOT NULL DEFAULT '',
                small_amount_rule INTEGER NOT NULL DEFAULT 0
            );",
        )?;
        // 消費税対応前に作られたDB: 列を追加(既存の仕訳は「対象外・税額0」=従来どおりの扱い)
        for (col, ddl) in [
            ("tax_code", "ALTER TABLE entries ADD COLUMN tax_code TEXT NOT NULL DEFAULT 'out_of_scope'"),
            ("tax_rate", "ALTER TABLE entries ADD COLUMN tax_rate INTEGER NOT NULL DEFAULT 0"),
            ("tax_amount", "ALTER TABLE entries ADD COLUMN tax_amount INTEGER NOT NULL DEFAULT 0"),
            ("invoice_status", "ALTER TABLE entries ADD COLUMN invoice_status TEXT"),
            ("confirmed", "ALTER TABLE entries ADD COLUMN confirmed INTEGER NOT NULL DEFAULT 0"),
            ("closing", "ALTER TABLE entries ADD COLUMN closing INTEGER NOT NULL DEFAULT 0"),
        ] {
            if !has_column(&conn, "entries", col)? {
                conn.execute_batch(ddl)?;
            }
        }

        if !has_column(&conn, "accounts", "enabled")? {
            conn.execute_batch("ALTER TABLE accounts ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1")?;
        }
        if !has_column(&conn, "accounts", "default_invoice")? {
            conn.execute_batch("ALTER TABLE accounts ADD COLUMN default_invoice TEXT NOT NULL DEFAULT ''")?;
        }
        if !has_column(&conn, "sub_accounts", "default_invoice")? {
            conn.execute_batch("ALTER TABLE sub_accounts ADD COLUMN default_invoice TEXT NOT NULL DEFAULT ''")?;
        }
        if !has_column(&conn, "sub_accounts", "search_key")? {
            conn.execute_batch("ALTER TABLE sub_accounts ADD COLUMN search_key TEXT")?;
        }
        if !has_column(&conn, "sub_accounts", "ics_branch")? {
            conn.execute_batch("ALTER TABLE sub_accounts ADD COLUMN ics_branch INTEGER")?;
        }
        let mut db = Self { conn };
        db.seed_master()?;
        db.apply_standard_codes()?;
        db.ensure_account_codes()?;
        if legacy {
            db.migrate_legacy_entries()?;
        }
        db.migrate_entries_to_lines()?;
        Ok(db)
    }

    /// 複合仕訳に対応する前の仕訳(entries の借方・貸方の列)を、明細行(entry_lines)に移す。
    /// 明細行のない仕訳だけが対象なので、何度実行しても同じ結果になる。
    fn migrate_entries_to_lines(&self) -> rusqlite::Result<()> {
        let missing: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM entries WHERE id NOT IN (SELECT entry_id FROM entry_lines)",
            [],
            |r| r.get(0),
        )?;
        if missing == 0 {
            return Ok(());
        }
        self.conn.execute_batch("BEGIN")?;
        let r = self.conn.execute_batch(
            "INSERT INTO entry_lines (entry_id, side, account_id, sub_id, amount, tax_code, tax_rate, tax_amount, invoice_status)
               SELECT id, 'debit', debit_account_id, debit_sub_id, amount,
                      CASE WHEN tax_code IN ('taxable_purchase','sale_return','nontax_purchase') THEN tax_code ELSE 'out_of_scope' END,
                      CASE WHEN tax_code IN ('taxable_purchase','sale_return','nontax_purchase') THEN tax_rate ELSE 0 END,
                      CASE WHEN tax_code IN ('taxable_purchase','sale_return','nontax_purchase') THEN tax_amount ELSE 0 END,
                      CASE WHEN tax_code IN ('taxable_purchase','sale_return','nontax_purchase') THEN invoice_status END
               FROM entries WHERE id NOT IN (SELECT entry_id FROM entry_lines);
             INSERT INTO entry_lines (entry_id, side, account_id, sub_id, amount, tax_code, tax_rate, tax_amount, invoice_status)
               SELECT id, 'credit', credit_account_id, credit_sub_id, amount,
                      CASE WHEN tax_code IN ('taxable_sale','purchase_return','nontax_sale') THEN tax_code ELSE 'out_of_scope' END,
                      CASE WHEN tax_code IN ('taxable_sale','purchase_return','nontax_sale') THEN tax_rate ELSE 0 END,
                      CASE WHEN tax_code IN ('taxable_sale','purchase_return','nontax_sale') THEN tax_amount ELSE 0 END,
                      CASE WHEN tax_code IN ('taxable_sale','purchase_return','nontax_sale') THEN invoice_status END
               FROM entries e WHERE id NOT IN (SELECT entry_id FROM entry_lines WHERE side = 'credit');",
        );
        self.conn.execute_batch(if r.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        r
    }

    fn seed_master(&self) -> rusqlite::Result<()> {
        // 勘定科目の設定画面で、科目を削除したり名前を変えたりできる。そのあとにマスタを入れ直さないよう、入れるのは1回だけ
        if self.get_meta("master_seeded")?.is_some() {
            return Ok(());
        }
        let done = |db: &Self| db.set_meta("master_seeded", "1");
        // 毎回の接続で138件のINSERTを流さない(マスタが揃っていれば何もしない)
        let have: i64 = self.conn.query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))?;
        let want = MASTER_ACCOUNTS.lines().skip(1).filter(|l| l.split('\t').count() >= 6).count() as i64;
        let subs: i64 = self.conn.query_row("SELECT COUNT(*) FROM sub_accounts", [], |r| r.get(0))?;
        if have >= want && subs > 0 {
            return done(self);
        }
        self.conn.execute_batch("BEGIN")?;
        let r = self.seed_master_inner();
        self.conn.execute_batch(if r.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        r?;
        done(self)
    }

    fn seed_master_inner(&self) -> rusqlite::Result<()> {
        for (i, line) in MASTER_ACCOUNTS.lines().skip(1).enumerate() {
            let c: Vec<&str> = line.split('\t').collect();
            if c.len() < 6 {
                continue;
            }
            self.conn.execute(
                "INSERT OR IGNORE INTO accounts
                   (name, report, category, statement_item, tax_class, search_key, sort_order)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![c[3], c[0], c[1], c[2], c[4], c[5], i as i64],
            )?;
        }
        for line in MASTER_SUB_ACCOUNTS.lines().skip(1) {
            let c: Vec<&str> = line.split('\t').collect();
            if c.len() < 2 {
                continue;
            }
            self.conn.execute(
                "INSERT OR IGNORE INTO sub_accounts (account_id, name)
                 SELECT id, ?2 FROM accounts WHERE name = ?1",
                params![c[0], c[1]],
            )?;
        }
        Ok(())
    }

    /// 旧版(勘定科目コード方式)の仕訳を、新しい科目マスタに移し替える
    fn migrate_legacy_entries(&mut self) -> rusqlite::Result<()> {
        type Old = (i64, String, String, String, String, i64, String, Option<i64>, i64, Option<f64>, Option<String>);
        let olds: Vec<Old> = {
            let mut stmt = self.conn.prepare(
                "SELECT e.id, e.date, e.description, d.name, c.name, e.amount,
                        e.source, e.evidence_id, e.needs_review, e.confidence, e.note
                 FROM entries_old e
                 JOIN accounts_old d ON d.code = e.debit_code
                 JOIN accounts_old c ON c.code = e.credit_code
                 ORDER BY e.id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?,
                    r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?,
                ))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let tx = self.conn.transaction()?;
        let unknown_id: i64 = tx.query_row(
            "SELECT id FROM accounts WHERE name = '未確定勘定'",
            [],
            |r| r.get(0),
        )?;
        for (id, date, desc, dname, cname, amount, source, evidence_id, review, conf, note) in olds {
            let find = |name: &str| -> Option<i64> {
                tx.query_row(
                    "SELECT id FROM accounts WHERE name = ?1",
                    params![legacy_alias(name)],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten()
            };
            let (did, cid) = (find(&dname), find(&cname));
            let unresolved = did.is_none() || cid.is_none();
            let note = if unresolved {
                Some(format!(
                    "旧データの移行時に科目を対応づけられませんでした(借方:{dname} 貸方:{cname})。{}",
                    note.unwrap_or_default()
                ))
            } else {
                note
            };
            tx.execute(
                "INSERT INTO entries
                   (id, date, description, debit_account_id, credit_account_id, amount,
                    source, evidence_id, needs_review, confidence, note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    id, date, desc,
                    did.unwrap_or(unknown_id), cid.unwrap_or(unknown_id),
                    amount, source, evidence_id,
                    if unresolved { 1 } else { review },
                    conf, note
                ],
            )?;
        }
        tx.execute_batch("DROP TABLE entries_old; DROP TABLE accounts_old;")?;
        tx.commit()
    }

    // ---------- 勘定科目・補助科目 ----------

    pub fn accounts(&self) -> rusqlite::Result<Vec<Account>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, report, category, statement_item, tax_class, COALESCE(search_key, ''), enabled, default_invoice
             FROM accounts ORDER BY sort_order, id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Account {
                id: r.get(0)?,
                name: r.get(1)?,
                report: r.get(2)?,
                category: r.get(3)?,
                statement_item: r.get(4)?,
                tax_class: r.get(5)?,
                search_key: r.get(6)?,
                enabled: r.get::<_, i64>(7)? != 0,
                default_invoice: r.get(8)?,
                default_tax_code: String::new(),
                default_tax_rate: 0,
            })
        })?;
        let mut list = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        for a in &mut list {
            let (code, rate) = default_tax(&a.tax_class);
            a.default_tax_code = code.to_string();
            a.default_tax_rate = rate;
        }
        Ok(list)
    }

    pub fn account_by_name(&self, name: &str) -> rusqlite::Result<Option<Account>> {
        let name = name.trim();
        Ok(self.accounts()?.into_iter().find(|a| a.name == name))
    }

    pub fn sub_accounts(&self) -> rusqlite::Result<Vec<SubAccount>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, account_id, name, ics_branch, COALESCE(search_key, ''), default_invoice FROM sub_accounts ORDER BY account_id, id")?;
        let rows = stmt.query_map([], |r| {
            Ok(SubAccount { id: r.get(0)?, account_id: r.get(1)?, name: r.get(2)?, search_key: r.get(4)?, default_invoice: r.get(5)?, ics_branch: r.get(3)? })
        })?;
        rows.collect()
    }

    pub fn sub_by_name(&self, account_id: i64, name: &str) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM sub_accounts WHERE account_id = ?1 AND name = ?2",
                params![account_id, name.trim()],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn add_sub_account(&self, account_id: i64, name: &str) -> Result<i64, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("補助科目名を入力してください".into());
        }
        if self.sub_by_name(account_id, name).map_err(|e| e.to_string())?.is_some() {
            return Err("同じ名前の補助科目がすでにあります".into());
        }
        self.conn
            .execute(
                "INSERT INTO sub_accounts (account_id, name)
                 SELECT id, ?2 FROM accounts WHERE id = ?1",
                params![account_id, name],
            )
            .map_err(|e| e.to_string())?;
        Ok(self.conn.last_insert_rowid())
    }

    fn sub_belongs(&self, sub_id: i64, account_id: i64) -> rusqlite::Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sub_accounts WHERE id = ?1 AND account_id = ?2",
            params![sub_id, account_id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    fn account_exists(&self, id: i64) -> rusqlite::Result<bool> {
        let n: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM accounts WHERE id = ?1", params![id], |r| r.get(0))?;
        Ok(n > 0)
    }

    // ---------- 仕訳 ----------

    pub fn entries(&self) -> rusqlite::Result<Vec<Entry>> {
        let mut by_entry: std::collections::HashMap<i64, Vec<EntryLine>> = std::collections::HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT l.id, l.entry_id, l.side, l.account_id, a.name, l.sub_id, s.name,
                        l.amount, l.tax_code, l.tax_rate, l.tax_amount, l.invoice_status
                 FROM entry_lines l
                 JOIN accounts a ON a.id = l.account_id
                 LEFT JOIN sub_accounts s ON s.id = l.sub_id
                 ORDER BY l.entry_id, CASE l.side WHEN 'debit' THEN 0 ELSE 1 END, l.id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(1)?,
                    EntryLine {
                        id: r.get(0)?,
                        side: r.get(2)?,
                        account_id: r.get(3)?,
                        account: r.get(4)?,
                        sub_id: r.get(5)?,
                        sub: r.get(6)?,
                        amount: r.get(7)?,
                        tax_code: r.get(8)?,
                        tax_rate: r.get(9)?,
                        tax_amount: r.get(10)?,
                        invoice_status: r.get(11)?,
                    },
                ))
            })?;
            for row in rows {
                let (entry_id, line) = row?;
                by_entry.entry(entry_id).or_default().push(line);
            }
        }
        let mut stmt = self.conn.prepare(
            "SELECT id, date, description, amount, source, evidence_id, needs_review, confidence, note, confirmed, closing
             FROM entries ORDER BY date DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Entry {
                id: r.get(0)?,
                date: r.get(1)?,
                description: r.get(2)?,
                amount: r.get(3)?,
                source: r.get(4)?,
                evidence_id: r.get(5)?,
                needs_review: r.get::<_, i64>(6)? != 0,
                confidence: r.get(7)?,
                note: r.get(8)?,
                confirmed: r.get::<_, i64>(9)? != 0,
                closing: r.get::<_, i64>(10)? != 0,
                lines: Vec::new(),
            })
        })?;
        let mut out = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        for e in &mut out {
            e.lines = by_entry.remove(&e.id).unwrap_or_default();
        }
        Ok(out)
    }

    /// 仕訳の内容を検証し、正規化した明細行(税率・税額を確定したもの)を返す
    pub(crate) fn validate_entry(&self, e: &NewEntry) -> Result<Vec<NewLine>, String> {
        let s = |e: rusqlite::Error| e.to_string();
        if e.date.trim().is_empty() {
            return Err("日付を入力してください".into());
        }
        let debits = e.lines.iter().filter(|l| l.side == "debit").count();
        let credits = e.lines.iter().filter(|l| l.side == "credit").count();
        if debits == 0 || credits == 0 || debits + credits != e.lines.len() {
            return Err("借方・貸方にそれぞれ1行以上の明細が必要です".into());
        }
        let mut out = Vec::new();
        let (mut dr, mut cr) = (0i64, 0i64);
        for l in &e.lines {
            if !self.account_exists(l.account_id).map_err(s)? {
                return Err("存在しない勘定科目が指定されました".into());
            }
            if let Some(sub) = l.sub_id {
                if !self.sub_belongs(sub, l.account_id).map_err(s)? {
                    return Err("補助科目が勘定科目に属していません".into());
                }
            }
            if l.amount <= 0 {
                return Err("金額は1円以上で入力してください".into());
            }
            if !TAX_CODES.contains(&l.tax_code.as_str()) {
                return Err("税区分が不正です".into());
            }
            let mut line = l.clone();
            if is_taxable_code(&l.tax_code) {
                if tax_side(&l.tax_code) != l.side {
                    return Err("税区分と借方・貸方が合っていません(課税仕入・売上返還は借方、課税売上・仕入返還は貸方)".into());
                }
                if !matches!(l.tax_rate, 8 | 10) {
                    return Err("課税取引の税率は8%または10%で指定してください".into());
                }
                let t = l.tax_amount.unwrap_or_else(|| tax_included(l.amount, l.tax_rate));
                if t < 0 || t > l.amount {
                    return Err("消費税額は0円以上、金額以下で入力してください".into());
                }
                line.tax_amount = Some(t);
            } else {
                line.tax_rate = 0;
                line.tax_amount = Some(0);
            }
            line.invoice_status = match l.invoice_status.as_deref() {
                None | Some("") => None,
                Some(v @ ("registered" | "unregistered")) => Some(v.to_string()),
                Some(_) => return Err("インボイスの登録状況が不正です".into()),
            };
            if l.side == "debit" {
                dr += l.amount;
            } else {
                cr += l.amount;
            }
            out.push(line);
        }
        if dr != cr {
            return Err(format!("借方合計({dr})と貸方合計({cr})が一致しません"));
        }
        if debits == 1 && credits == 1 && out[0].account_id == out[1].account_id && out[0].sub_id == out[1].sub_id {
            return Err("借方と貸方に同じ科目は指定できません".into());
        }
        Ok(out)
    }

    fn write_lines(&self, entry_id: i64, lines: &[NewLine]) -> rusqlite::Result<()> {
        for l in lines {
            self.conn.execute(
                "INSERT INTO entry_lines
                   (entry_id, side, account_id, sub_id, amount, tax_code, tax_rate, tax_amount, invoice_status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    entry_id, l.side, l.account_id, l.sub_id, l.amount,
                    l.tax_code, l.tax_rate, l.tax_amount.unwrap_or(0), l.invoice_status
                ],
            )?;
        }
        Ok(())
    }

    /// entries 表の旧列(最初の借方・貸方)にも要約を入れておく(旧スキーマのNOT NULL列のため)
    fn summary_params(lines: &[NewLine]) -> (i64, Option<i64>, i64, Option<i64>, i64) {
        let d = lines.iter().find(|l| l.side == "debit").unwrap();
        let c = lines.iter().find(|l| l.side == "credit").unwrap();
        let total: i64 = lines.iter().filter(|l| l.side == "debit").map(|l| l.amount).sum();
        (d.account_id, d.sub_id, c.account_id, c.sub_id, total)
    }

    // ---------- 期の締め(ロック) ----------

    /// この日付までの仕訳は、追加・修正・削除・確定解除できない(年度繰越で設定)。なければ None
    pub fn locked_through(&self) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM period_meta WHERE key = 'locked_through'", [], |r| r.get(0))
            .optional()
    }

    pub fn set_locked_through(&self, date: Option<&str>) -> rusqlite::Result<()> {
        match date {
            Some(d) => self.conn.execute(
                "INSERT INTO period_meta (key, value) VALUES ('locked_through', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![d],
            )?,
            None => self.conn.execute("DELETE FROM period_meta WHERE key = 'locked_through'", [])?,
        };
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.conn.query_row("SELECT value FROM period_meta WHERE key = ?1", params![key], |r| r.get(0)).optional()
    }

    pub fn set_meta(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO period_meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// 締めた期の日付なら、エラーにする。次の期の開始残高(締めた日付ちょうど付けのもの)は、締めた後も入れられる
    pub fn check_unlocked(&self, date: &str, source: &str) -> Result<(), String> {
        let Some(lock) = self.locked_through().map_err(|e| e.to_string())? else { return Ok(()) };
        let date = date.trim();
        if date <= lock.as_str() && !(source == "ics_opening" && date >= lock.as_str()) {
            return Err(format!(
                "{date} は、{lock}まで締めた期の日付のため、仕訳を変更できません。変更するときは、「事業所設定」で締めを解除してください"
            ));
        }
        Ok(())
    }

    /// 既存の仕訳が、締めた期のものでないか確認する(修正・削除・確定解除の前に呼ぶ)
    pub fn check_entry_unlocked(&self, id: i64) -> Result<(), String> {
        let row: Option<(String, String)> = self
            .conn
            .query_row("SELECT date, source FROM entries WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(|e| e.to_string())?;
        match row {
            Some((date, source)) => self.check_unlocked(&date, &source),
            None => Ok(()),
        }
    }

    /// 取込元(ics / mf)の仕訳を丸ごと置き換える前に、締めた期の仕訳が含まれないか確認する
    pub fn check_source_unlocked(&self, source: &str) -> Result<(), String> {
        self.check_source_unlocked_in(source, "0000-01-01", "9999-12-31")
    }

    /// 同じ確認を、日付の範囲(from〜to)の仕訳だけに限る
    pub fn check_source_unlocked_in(&self, source: &str, from: &str, to: &str) -> Result<(), String> {
        let Some(lock) = self.locked_through().map_err(|e| e.to_string())? else { return Ok(()) };
        let n: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM entries WHERE source = ?1 AND date <= ?2 AND date >= ?3 AND date <= ?4",
                params![source, lock, from, to],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if n > 0 {
            return Err(format!("{lock}まで締めた期の仕訳({n}件)が含まれるため、置き換えられません。先に「事業所設定」で締めを解除してください"));
        }
        Ok(())
    }

    pub fn add_entry(
        &self,
        e: &NewEntry,
        source: &str,
        evidence_id: Option<i64>,
        needs_review: bool,
        confidence: Option<f64>,
        note: Option<&str>,
    ) -> Result<i64, String> {
        let s = |e: rusqlite::Error| e.to_string();
        self.check_unlocked(&e.date, source)?;
        let lines = self.validate_entry(e)?;
        let (da, ds, ca, cs, total) = Self::summary_params(&lines);
        self.conn.execute_batch("BEGIN").map_err(s)?;
        let result = (|| -> rusqlite::Result<i64> {
            self.conn.execute(
                "INSERT INTO entries
                   (date, description, debit_account_id, debit_sub_id, credit_account_id, credit_sub_id,
                    amount, source, evidence_id, needs_review, confidence, note)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    e.date.trim(), e.description, da, ds, ca, cs, total,
                    source, evidence_id, needs_review as i64, confidence, note
                ],
            )?;
            let id = self.conn.last_insert_rowid();
            self.write_lines(id, &lines)?;
            Ok(id)
        })();
        match result {
            Ok(id) => {
                self.conn.execute_batch("COMMIT").map_err(s)?;
                Ok(id)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err.to_string())
            }
        }
    }

    /// 仕訳を修正する(日付・摘要・明細行をすべて置き換える)。
    /// 修正した仕訳は人が確認したものとして「要確認」を外す。入力元・証憑との関連は変えない。
    pub fn update_entry(&self, id: i64, e: &NewEntry) -> Result<(), String> {
        let s = |e: rusqlite::Error| e.to_string();
        let exists: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM entries WHERE id = ?1", params![id], |r| r.get(0))
            .map_err(s)?;
        if exists == 0 {
            return Err("修正する仕訳が見つかりません".into());
        }
        self.check_entry_unlocked(id)?;
        self.check_unlocked(&e.date, "manual")?;
        if self.is_confirmed(id).map_err(s)? {
            return Err("確定済みの仕訳は修正できません。先に「確定解除」してください".into());
        }
        let lines = self.validate_entry(e)?;
        let (da, ds, ca, cs, total) = Self::summary_params(&lines);
        self.conn.execute_batch("BEGIN").map_err(s)?;
        let result = (|| -> rusqlite::Result<()> {
            self.conn.execute(
                "UPDATE entries SET date = ?1, description = ?2, debit_account_id = ?3, debit_sub_id = ?4,
                        credit_account_id = ?5, credit_sub_id = ?6, amount = ?7, needs_review = 0
                 WHERE id = ?8",
                params![e.date.trim(), e.description, da, ds, ca, cs, total, id],
            )?;
            self.conn.execute("DELETE FROM entry_lines WHERE entry_id = ?1", params![id])?;
            self.write_lines(id, &lines)
        })();
        match result {
            Ok(()) => self.conn.execute_batch("COMMIT").map_err(s),
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err.to_string())
            }
        }
    }

    pub fn delete_entry(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.execute("DELETE FROM entry_lines WHERE entry_id = ?1", params![id])?;
        self.conn.execute("DELETE FROM entries WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// データベースの一貫したコピーを作る(使用中でも安全。コピー先のファイルがあれば失敗する)
    pub fn backup_to(&self, path: &std::path::Path) -> Result<(), String> {
        self.conn.execute("VACUUM INTO ?1", params![path.to_string_lossy()]).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 期間内の仕訳を取込元ごとに数える(一括削除の確認用)。開始残高(ics_opening)は数えない。
    /// 戻り値: (取込元, 件数, うち確定済み)
    pub fn count_period_entries(&self, from: &str, to: &str) -> rusqlite::Result<Vec<(String, i64, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT source, COUNT(*), COALESCE(SUM(confirmed), 0) FROM entries
             WHERE date >= ?1 AND date <= ?2 AND source <> 'ics_opening' GROUP BY source ORDER BY source",
        )?;
        let rows = stmt.query_map(params![from, to], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    /// 期間内の仕訳を、取込元を指定してまとめて削除する(証憑の状態は変えない。「処理待ち」に戻すと自動で再処理されて費用がかかるため)。1つの処理(トランザクション)で行い、途中で失敗したら何も消さない。
    /// - 開始残高(ics_opening)は消さない
    /// - 締めた期に含まれる仕訳があれば、何も消さずにエラー
    /// - 確定済みは、include_confirmed のときだけ消す
    /// 戻り値: 削除した件数
    pub fn delete_period_entries(
        &self,
        from: &str,
        to: &str,
        sources: &[String],
        include_confirmed: bool,
    ) -> Result<usize, String> {
        const ALLOWED: [&str; 4] = ["manual", "evidence", "ics", "mf"];
        if sources.is_empty() || sources.iter().any(|s| !ALLOWED.contains(&s.as_str())) {
            return Err("削除する取込元の指定が正しくありません".into());
        }
        let list = sources.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
        let cond = format!(
            "date >= ?1 AND date <= ?2 AND source IN ({list}){}",
            if include_confirmed { "" } else { " AND confirmed = 0" }
        );
        let e = |x: rusqlite::Error| x.to_string();
        if let Some(lock) = self.locked_through().map_err(e)? {
            let n: i64 = self
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM entries WHERE {cond} AND date <= ?3"), params![from, to, lock], |r| r.get(0))
                .map_err(e)?;
            if n > 0 {
                return Err(format!("{lock}まで締めた期の仕訳({n}件)が含まれるため、削除できません。先に「事業所設定」で締めを解除してください"));
            }
        }
        let tx = self.conn.unchecked_transaction().map_err(e)?;
        tx.execute(&format!("DELETE FROM entry_lines WHERE entry_id IN (SELECT id FROM entries WHERE {cond})"), params![from, to])
            .map_err(e)?;
        let n = tx.execute(&format!("DELETE FROM entries WHERE {cond}"), params![from, to]).map_err(e)?;
        tx.commit().map_err(e)?;
        Ok(n)
    }

    pub fn mark_reviewed(&self, id: i64) -> rusqlite::Result<()> {
        self.conn
            .execute("UPDATE entries SET needs_review = 0 WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 決算整理仕訳かどうかを設定する
    pub fn set_closing(&self, id: i64, closing: bool) -> rusqlite::Result<()> {
        self.conn
            .execute("UPDATE entries SET closing = ?2 WHERE id = ?1", params![id, closing as i64])?;
        Ok(())
    }

    pub fn is_confirmed(&self, id: i64) -> rusqlite::Result<bool> {
        let n: Option<i64> = self
            .conn
            .query_row("SELECT confirmed FROM entries WHERE id = ?1", params![id], |r| r.get(0))
            .optional()?;
        Ok(n.unwrap_or(0) != 0)
    }

    /// 仕訳を確定する(「要確認」も外れる)。確定済みの仕訳は修正・削除できない
    pub fn confirm_entries(&self, ids: &[i64]) -> rusqlite::Result<usize> {
        let mut n = 0;
        for id in ids {
            n += self.conn.execute(
                "UPDATE entries SET confirmed = 1, needs_review = 0 WHERE id = ?1 AND confirmed = 0",
                params![id],
            )?;
        }
        Ok(n)
    }

    pub fn unconfirm_entry(&self, id: i64) -> rusqlite::Result<()> {
        self.conn
            .execute("UPDATE entries SET confirmed = 0 WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 未確定の仕訳の件数
    pub fn unconfirmed_count(&self) -> rusqlite::Result<i64> {
        self.conn
            .query_row("SELECT COUNT(*) FROM entries WHERE confirmed = 0", [], |r| r.get(0))
    }

    pub fn needs_review_count(&self) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM entries WHERE needs_review = 1",
            [],
            |r| r.get(0),
        )
    }

    // ---------- 消費税の設定 ----------

    pub fn tax_settings(&self) -> rusqlite::Result<Vec<TaxSetting>> {
        let mut stmt = self.conn.prepare(
            "SELECT fiscal_year, status, method, calc, simplified_category,
                    invoice_registered, registration_number, small_amount_rule
             FROM tax_settings ORDER BY fiscal_year",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(TaxSetting {
                fiscal_year: r.get(0)?,
                status: r.get(1)?,
                method: r.get(2)?,
                calc: r.get(3)?,
                simplified_category: r.get(4)?,
                invoice_registered: r.get::<_, i64>(5)? != 0,
                registration_number: r.get(6)?,
                small_amount_rule: r.get::<_, i64>(7)? != 0,
            })
        })?;
        rows.collect()
    }

    pub fn save_tax_setting(&self, mut t: TaxSetting) -> Result<(), String> {
        t.normalize()?;
        self.conn
            .execute(
                "INSERT INTO tax_settings
                   (fiscal_year, status, method, calc, simplified_category,
                    invoice_registered, registration_number, small_amount_rule)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(fiscal_year) DO UPDATE SET
                   status = excluded.status, method = excluded.method, calc = excluded.calc,
                   simplified_category = excluded.simplified_category,
                   invoice_registered = excluded.invoice_registered,
                   registration_number = excluded.registration_number,
                   small_amount_rule = excluded.small_amount_rule",
                params![
                    t.fiscal_year,
                    t.status,
                    t.method,
                    t.calc,
                    t.simplified_category,
                    t.invoice_registered as i64,
                    t.registration_number,
                    t.small_amount_rule as i64
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn delete_tax_setting(&self, fiscal_year: i64) -> rusqlite::Result<()> {
        self.conn
            .execute("DELETE FROM tax_settings WHERE fiscal_year = ?1", params![fiscal_year])?;
        Ok(())
    }

    /// ある日付に適用される設定(その年度の設定、なければ直前の年度の設定を引き継ぐ。
    /// どれもなければ免税事業者・税込経理として扱う)
    pub fn tax_setting_at(&self, fiscal_end_month: i64, date: &str) -> rusqlite::Result<TaxSetting> {
        Ok(effective_setting(&self.tax_settings()?, fiscal_year_of(date, fiscal_end_month)))
    }

    // ---------- 集計 ----------

    /// 集計用の明細(temp.lines)を作り直す。
    /// 税込集計では仕訳をそのまま借方・貸方の2行にする。
    /// 税抜集計では課税取引の消費税額を、仮払消費税(仕入側)・仮受消費税(売上側)に分ける。
    /// インボイス未登録の相手先からの仕入れで控除できない分は、科目側に残す。
    fn build_lines(&self, fiscal_end_month: i64, view: TaxView) -> rusqlite::Result<()> {
        let settings = self.tax_settings()?;
        let id_of = |name: &str| -> rusqlite::Result<i64> {
            self.conn.query_row("SELECT id FROM accounts WHERE name = ?1", params![name], |r| r.get(0))
        };
        let (kari_barai, kari_uke) = (id_of("仮払消費税")?, id_of("仮受消費税")?);

        self.conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS lines (
                aid INTEGER NOT NULL, sid INTEGER, date TEXT NOT NULL,
                dr INTEGER NOT NULL, cr INTEGER NOT NULL, op INTEGER NOT NULL DEFAULT 0, eid INTEGER NOT NULL DEFAULT 0, lid INTEGER NOT NULL DEFAULT 0);
             DELETE FROM temp.lines;",
        )?;

        let any_split = match view {
            TaxView::Inclusive => false,
            TaxView::Exclusive => true,
            TaxView::Settings => settings.iter().any(|t| t.status == "taxable" && t.method == "exclusive"),
        };
        if !any_split {
            // 税抜に分ける必要がなければ、SQLだけで明細行をそのまま写す(件数が多くても速い)
            self.conn.execute_batch(
                "INSERT INTO temp.lines (aid, sid, date, dr, cr, op, eid, lid)
                   SELECT l.account_id, l.sub_id, e.date,
                          CASE WHEN l.side = 'debit' THEN l.amount ELSE 0 END,
                          CASE WHEN l.side = 'credit' THEN l.amount ELSE 0 END,
                          CASE WHEN e.source = 'ics_opening' THEN 1 ELSE 0 END,
                          e.id, l.id
                   FROM entry_lines l JOIN entries e ON e.id = l.entry_id;",
            )?;
            return Ok(());
        }
        type Row = (String, String, i64, Option<i64>, i64, String, i64, i64, Option<String>, i64, i64, i64);
        let rows: Vec<Row> = {
            let mut stmt = self.conn.prepare(
                "SELECT e.date, l.side, l.account_id, l.sub_id, l.amount, l.tax_code, l.tax_amount, l.tax_rate, l.invoice_status,
                        CASE WHEN e.source = 'ics_opening' THEN 1 ELSE 0 END, e.id, l.id
                 FROM entry_lines l JOIN entries e ON e.id = l.entry_id",
            )?;
            let it = stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?))
            })?;
            it.collect::<rusqlite::Result<_>>()?
        };

        let tx = self.conn.unchecked_transaction()?;
        {
            let mut ins = tx.prepare("INSERT INTO temp.lines (aid, sid, date, dr, cr, op, eid, lid) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
            for (date, side, aid, sid, amount, code, tax, rate, invoice, op, eid, lid) in rows {
                let debit = side == "debit";
                let put = |ins: &mut rusqlite::Statement, a: i64, sub: Option<i64>, v: i64| {
                    if debit {
                        ins.execute(params![a, sub, date, v, 0, op, eid, lid])
                    } else {
                        ins.execute(params![a, sub, date, 0, v, op, eid, lid])
                    }
                };
                let setting = effective_setting(&settings, fiscal_year_of(&date, fiscal_end_month));
                let split = is_taxable_code(&code)
                    && tax > 0
                    && match view {
                        TaxView::Inclusive => false,
                        TaxView::Exclusive => true,
                        TaxView::Settings => setting.status == "taxable" && setting.method == "exclusive",
                    };
                if !split {
                    put(&mut ins, aid, sid, amount)?;
                    continue;
                }
                // 控除できる消費税額(売上側・返還等は全額)
                let deductible = if is_purchase_kind(&code) {
                    split_deductible(&setting, &date, amount, tax, rate, invoice.as_deref())
                } else {
                    tax
                };
                let tax_account = if is_purchase_kind(&code) { kari_barai } else { kari_uke };
                // 控除できない消費税は科目側に残す
                put(&mut ins, aid, sid, amount - deductible)?;
                if deductible > 0 {
                    put(&mut ins, tax_account, None, deductible)?;
                }
            }
        }
        tx.commit()
    }

    /// 残高試算表の元データ。
    /// - 前期残高: 貸借対照表科目は集計開始日より前の累計、損益科目は期首〜集計開始日の前日
    /// - 借方・貸方金額: 集計期間(from〜to)の合計
    pub fn trial_balance(
        &self,
        fy_start: &str,
        from: &str,
        to: &str,
        fiscal_end_month: i64,
        view: TaxView,
    ) -> rusqlite::Result<TrialBalance> {
        self.build_lines(fiscal_end_month, view)?;
        // 開始残高(期首日の前日付け)が集計開始日より前にあるときは、その残高が期首の確定値になる。
        // それ以前の日付の仕訳(前の期の開始残高や、取り込んだ前期の仕訳)は、貸借対照表の前期残高に足さない(二重になるため)
        let open_date: String = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(date), '') FROM entries WHERE source = 'ics_opening' AND date < ?1",
                params![from],
                |r| r.get(0),
            )?;
        let pre = LEDGER_PRE;
        // 開始残高の仕訳は「期首日の前日」付けだが、その日の動きではない(次の期の期首残高)ので、期間の借方・貸方には入れない
        let per = "(l.date >= ?2 AND l.date <= ?3 AND l.op = 0)";
        let sql = format!(
            "{LINES_CTE}
             SELECT a.id, a.name, a.report, a.category, a.sort_order, l.sid, s.name,
                    COALESCE(SUM(CASE WHEN {pre} THEN l.dr END), 0),
                    COALESCE(SUM(CASE WHEN {pre} THEN l.cr END), 0),
                    COALESCE(SUM(CASE WHEN {per} THEN l.dr END), 0),
                    COALESCE(SUM(CASE WHEN {per} THEN l.cr END), 0)
             FROM lines l
             JOIN accounts a ON a.id = l.aid
             LEFT JOIN sub_accounts s ON s.id = l.sid
             GROUP BY a.id, l.sid
             ORDER BY a.sort_order, a.id, l.sid"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![fy_start, from, to, open_date], |r| {
            Ok(TbRow {
                account_id: r.get(0)?,
                name: r.get(1)?,
                report: r.get(2)?,
                category: r.get(3)?,
                sort_order: r.get(4)?,
                sub_id: r.get(5)?,
                sub_name: r.get(6)?,
                pre_dr: r.get(7)?,
                pre_cr: r.get(8)?,
                dr: r.get(9)?,
                cr: r.get(10)?,
            })
        })?;
        let rows: Vec<TbRow> = rows
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|r| r.pre_dr != 0 || r.pre_cr != 0 || r.dr != 0 || r.cr != 0)
            .collect();

        let (prior_profit, ytd_pre_profit, period_profit) = self.conn.query_row(
            &format!(
                "{LINES_CTE}
                 SELECT COALESCE(SUM(CASE WHEN l.date < ?1 AND (?4 = '' OR l.date > ?4) THEN l.cr - l.dr END), 0),
                        COALESCE(SUM(CASE WHEN l.date >= ?1 AND l.date < ?2 THEN l.cr - l.dr END), 0),
                        COALESCE(SUM(CASE WHEN l.date >= ?2 AND l.date <= ?3 THEN l.cr - l.dr END), 0)
                 FROM lines l JOIN accounts a ON a.id = l.aid
                 WHERE a.report = '損益計算書'"
            ),
            params![fy_start, from, to, open_date],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        )?;
        let basis = match view {
            TaxView::Inclusive => "inclusive",
            TaxView::Exclusive => "exclusive",
            // 設定どおり: 期間の末日に適用される設定で表示ラベルを決める
            TaxView::Settings => {
                if self.tax_setting_at(fiscal_end_month, to)?.method == "exclusive" {
                    "exclusive"
                } else {
                    "inclusive"
                }
            }
        };
        Ok(TrialBalance { rows, prior_profit, ytd_pre_profit, period_profit, basis: basis.to_string() })
    }

    /// 総勘定元帳。残高試算表と同じ集計(税区分の表示も同じ)で、1つの科目の明細を出す。
    /// - 前期残高: 試算表の「前期残高」と同じ
    /// - 明細: 集計期間(from〜to)の動き。借方合計・貸方合計は試算表の「借方金額」「貸方金額」に一致する
    /// - sub_id: None=すべての補助科目、-1=補助科目なし、それ以外=その補助科目
    pub fn ledger(
        &self,
        account_id: i64,
        sub_id: Option<i64>,
        fy_start: &str,
        from: &str,
        to: &str,
        fiscal_end_month: i64,
        view: TaxView,
    ) -> rusqlite::Result<Ledger> {
        let prep = self.ledger_prep(from, to, fiscal_end_month, view)?;
        self.ledger_one(account_id, sub_id, fy_start, from, to, &prep)
    }

    /// 動きのある科目すべての元帳(科目の並び順)。前期残高か期間の動きがある科目だけを返す
    pub fn ledgers_all(
        &self,
        fy_start: &str,
        from: &str,
        to: &str,
        fiscal_end_month: i64,
        view: TaxView,
    ) -> rusqlite::Result<Vec<Ledger>> {
        let prep = self.ledger_prep(from, to, fiscal_end_month, view)?;
        let ids: Vec<i64> = {
            let mut stmt = self.conn.prepare(
                "SELECT a.id FROM accounts a WHERE a.id IN (SELECT aid FROM temp.lines) ORDER BY a.sort_order, a.id",
            )?;
            let it = stmt.query_map([], |r| r.get(0))?;
            it.collect::<rusqlite::Result<_>>()?
        };
        let mut out = Vec::new();
        for id in ids {
            let l = self.ledger_one(id, None, fy_start, from, to, &prep)?;
            if l.rows.is_empty() && l.pre_dr == 0 && l.pre_cr == 0 {
                continue;
            }
            out.push(l);
        }
        Ok(out)
    }

    fn ledger_prep(&self, from: &str, to: &str, fiscal_end_month: i64, view: TaxView) -> rusqlite::Result<LedgerPrep> {
        self.build_lines(fiscal_end_month, view)?;
        let open_date: String = self.conn.query_row(
            "SELECT COALESCE(MAX(date), '') FROM entries WHERE source = 'ics_opening' AND date < ?1",
            params![from],
            |r| r.get(0),
        )?;
        // 相手科目: 同じ仕訳の、反対側の科目(2つ以上なら「諸口」)
                let mut counters: std::collections::HashMap<(i64, bool), Vec<Cp>> = std::collections::HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT l.entry_id, l.side = 'debit', a.name, s.name, l.tax_code, l.tax_rate
                 FROM entry_lines l JOIN entries e ON e.id = l.entry_id JOIN accounts a ON a.id = l.account_id
                 LEFT JOIN sub_accounts s ON s.id = l.sub_id
                 WHERE e.date >= ?1 AND e.date <= ?2 ORDER BY l.id",
            )?;
            let it = stmt.query_map(params![from, to], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, (r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?)))
            })?;
            for x in it {
                let (eid, debit, cp) = x?;
                let v = counters.entry((eid, debit)).or_default();
                if !v.iter().any(|c| c.0 == cp.0) {
                    v.push(cp);
                }
            }
        }

        Ok(LedgerPrep { open_date, counters })
    }

    fn ledger_one(
        &self,
        account_id: i64,
        sub_id: Option<i64>,
        fy_start: &str,
        from: &str,
        to: &str,
        prep: &LedgerPrep,
    ) -> rusqlite::Result<Ledger> {
        let (open_date, counters) = (&prep.open_date, &prep.counters);
        let (name, report, category): (String, String, String) = self.conn.query_row(
            "SELECT name, report, category FROM accounts WHERE id = ?1",
            params![account_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let sub_cond = "(?6 IS NULL OR (?6 = -1 AND l.sid IS NULL) OR l.sid = ?6)";
        let (pre_dr, pre_cr): (i64, i64) = self.conn.query_row(
            &format!(
                "{LINES_CTE}
                 SELECT COALESCE(SUM(CASE WHEN {LEDGER_PRE} THEN l.dr END), 0),
                        COALESCE(SUM(CASE WHEN {LEDGER_PRE} THEN l.cr END), 0)
                 FROM lines l JOIN accounts a ON a.id = l.aid
                 WHERE l.aid = ?5 AND {sub_cond} AND ?3 = ?3"
            ),
            params![fy_start, from, to, open_date, account_id, sub_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let mut stmt = self.conn.prepare(
            "SELECT l.eid, l.date, l.dr, l.cr, l.sid, s.name, e.description, el.tax_code, el.tax_rate
             FROM temp.lines l
             JOIN entries e ON e.id = l.eid
             LEFT JOIN entry_lines el ON el.id = l.lid
             LEFT JOIN sub_accounts s ON s.id = l.sid
             WHERE l.aid = ?5 AND (?6 IS NULL OR (?6 = -1 AND l.sid IS NULL) OR l.sid = ?6)
               AND l.op = 0 AND l.date >= ?2 AND l.date <= ?3
               AND (l.dr <> 0 OR l.cr <> 0) AND ?1 = ?1 AND ?4 = ?4
             ORDER BY l.date, l.eid, l.rowid",
        )?;
        let rows = stmt.query_map(params![fy_start, from, to, open_date, account_id, sub_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for x in rows {
            let (entry_id, date, dr, cr, sid, sub_name, description, tax_code, tax_rate) = x?;
            // この行が借方なら、相手は貸方側
            let (counter, counter_sub, counter_tax_code, counter_tax_rate) = match counters.get(&(entry_id, dr == 0)) {
                Some(v) if v.len() == 1 => (v[0].0.clone(), v[0].1.clone(), v[0].2.clone(), v[0].3),
                Some(v) if v.len() > 1 => ("諸口".to_string(), None, String::new(), 0),
                _ => (String::new(), None, String::new(), 0),
            };
            out.push(LedgerRow {
                entry_id,
                date,
                description,
                counter,
                counter_sub,
                tax_code: tax_code.unwrap_or_default(),
                tax_rate: tax_rate.unwrap_or(0),
                counter_tax_code,
                counter_tax_rate,
                sub_id: sid,
                sub_name,
                dr,
                cr,
            });
        }
        Ok(Ledger { account_id, name, report, category, pre_dr, pre_cr, rows: out })
    }

    /// 期間内の収益・費用(損益科目のみ)
    pub fn period_totals(&self, from: &str, to: &str, fiscal_end_month: i64) -> rusqlite::Result<PeriodTotals> {
        self.build_lines(fiscal_end_month, TaxView::Settings)?;
        let rev = revenue_list();
        let (revenue, expense) = self.conn.query_row(
            &format!(
                "{LINES_CTE}
                 SELECT COALESCE(SUM(CASE WHEN a.category IN ({rev}) THEN l.cr - l.dr END), 0),
                        COALESCE(SUM(CASE WHEN a.category NOT IN ({rev}) THEN l.dr - l.cr END), 0)
                 FROM lines l JOIN accounts a ON a.id = l.aid
                 WHERE a.report = '損益計算書' AND l.date >= ?1 AND l.date <= ?2"
            ),
            params![from, to],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        Ok(PeriodTotals { revenue, expense })
    }

    /// 月ごとの収益・費用
    pub fn monthly(&self, from: &str, to: &str, fiscal_end_month: i64) -> rusqlite::Result<Vec<MonthRow>> {
        self.build_lines(fiscal_end_month, TaxView::Settings)?;
        let rev = revenue_list();
        let mut stmt = self.conn.prepare(&format!(
            "{LINES_CTE}
             SELECT substr(l.date, 1, 7) AS month,
                    COALESCE(SUM(CASE WHEN a.category IN ({rev}) THEN l.cr - l.dr END), 0),
                    COALESCE(SUM(CASE WHEN a.category NOT IN ({rev}) THEN l.dr - l.cr END), 0)
             FROM lines l JOIN accounts a ON a.id = l.aid
             WHERE a.report = '損益計算書' AND l.date >= ?1 AND l.date <= ?2
             GROUP BY month ORDER BY month"
        ))?;
        let rows = stmt.query_map(params![from, to], |r| {
            Ok(MonthRow { month: r.get(0)?, revenue: r.get(1)?, expense: r.get(2)? })
        })?;
        rows.collect()
    }

    // ---------- 証憑 ----------

    pub fn evidences(&self) -> rusqlite::Result<Vec<Evidence>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, file_name, status, error, entry_id, created_at, processed_at
             FROM evidences ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Evidence {
                id: r.get(0)?,
                path: r.get(1)?,
                file_name: r.get(2)?,
                status: r.get(3)?,
                error: r.get(4)?,
                entry_id: r.get(5)?,
                created_at: r.get(6)?,
                processed_at: r.get(7)?,
            })
        })?;
        rows.collect()
    }

    pub fn evidence_counts(&self) -> rusqlite::Result<EvidenceCounts> {
        let mut c = EvidenceCounts::default();
        let mut stmt = self
            .conn
            .prepare("SELECT status, COUNT(*) FROM evidences GROUP BY status")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (status, n) = row?;
            match status.as_str() {
                "pending" | "processing" => c.pending += n,
                "error" => c.error += n,
                "done" => c.done += n,
                "duplicate" => c.duplicate += n,
                _ => {}
            }
        }
        Ok(c)
    }

    pub fn has_evidence_path(&self, path: &str) -> rusqlite::Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM evidences WHERE path = ?1",
            params![path],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub fn insert_evidence(&self, path: &str, file_name: &str) -> rusqlite::Result<i64> {
        self.conn.execute(
            "INSERT OR IGNORE INTO evidences (path, file_name) VALUES (?1, ?2)",
            params![path, file_name],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// 処理待ちの証憑 (id, path, file_name)
    pub fn pending_evidences(&self) -> rusqlite::Result<Vec<(i64, String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, file_name FROM evidences WHERE status = 'pending' ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    /// 同一内容(ハッシュ一致)で処理済みの別ファイルがあるか
    pub fn has_done_hash(&self, hash: &str, except_id: i64) -> rusqlite::Result<bool> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM evidences WHERE sha256 = ?1 AND status = 'done' AND id != ?2",
            params![hash, except_id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// この顧問先に固有の処理ルール(証憑から仕訳を作るときに、Claudeへ渡す文章)
    pub fn client_rules(&self) -> rusqlite::Result<String> {
        self.conn
            .execute_batch("CREATE TABLE IF NOT EXISTS client_rules (id INTEGER PRIMARY KEY CHECK (id = 1), body TEXT NOT NULL DEFAULT '')")?;
        Ok(self
            .conn
            .query_row("SELECT body FROM client_rules WHERE id = 1", [], |r| r.get::<_, String>(0))
            .unwrap_or_default())
    }

    pub fn save_client_rules(&self, body: &str) -> rusqlite::Result<()> {
        self.conn
            .execute_batch("CREATE TABLE IF NOT EXISTS client_rules (id INTEGER PRIMARY KEY CHECK (id = 1), body TEXT NOT NULL DEFAULT '')")?;
        self.conn.execute(
            "INSERT INTO client_rules (id, body) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET body = excluded.body",
            params![body],
        )?;
        Ok(())
    }

    /// Claude APIの1回の呼び出しのトークン使用量を記録する
    pub fn record_usage(&self, evidence_id: i64, model: &str, u: &crate::engine::Usage) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO api_usage (evidence_id, model, input_tokens, output_tokens, cache_creation_tokens, cache_read_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![evidence_id, model, u.input_tokens, u.output_tokens, u.cache_creation_tokens, u.cache_read_tokens],
        )?;
        Ok(())
    }

    /// モデルごとの使用量の合計(呼び出し回数, 入力, 出力, キャッシュ書込, キャッシュ読取)
    pub fn usage_totals(&self) -> rusqlite::Result<Vec<(String, i64, crate::engine::Usage)>> {
        let mut st = self.conn.prepare(
            "SELECT model, COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cache_creation_tokens), SUM(cache_read_tokens)
             FROM api_usage GROUP BY model ORDER BY model",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                crate::engine::Usage {
                    input_tokens: r.get(2)?,
                    output_tokens: r.get(3)?,
                    cache_creation_tokens: r.get(4)?,
                    cache_read_tokens: r.get(5)?,
                },
            ))
        })?;
        rows.collect()
    }

    pub fn set_evidence_status(
        &self,
        id: i64,
        status: &str,
        sha256: Option<&str>,
        error: Option<&str>,
        entry_id: Option<i64>,
    ) -> rusqlite::Result<()> {
        let finished = matches!(status, "done" | "error" | "duplicate" | "skipped");
        self.conn.execute(
            "UPDATE evidences
                SET status = ?2,
                    sha256 = COALESCE(?3, sha256),
                    error = ?4,
                    entry_id = COALESCE(?5, entry_id),
                    processed_at = CASE WHEN ?6 THEN datetime('now','localtime') ELSE processed_at END
              WHERE id = ?1",
            params![id, status, sha256, error, entry_id, finished],
        )?;
        Ok(())
    }

    /// 証憑を、もう一度処理する(精度を試すとき・ルールを直したあとに使う)。
    /// この証憑から作った「未確定」の仕訳を消して、処理待ちに戻す。確定済みの仕訳は、残す。消した仕訳の数を返す
    pub fn reprocess_evidence(&self, id: i64) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM entry_lines WHERE entry_id IN (SELECT id FROM entries WHERE evidence_id = ?1 AND confirmed = 0)",
            params![id],
        )?;
        let n = self.conn.execute("DELETE FROM entries WHERE evidence_id = ?1 AND confirmed = 0", params![id])?;
        self.conn.execute(
            "UPDATE evidences SET status = 'pending', error = NULL, entry_id = NULL, processed_at = NULL WHERE id = ?1",
            params![id],
        )?;
        Ok(n)
    }

    pub fn retry_evidence(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE evidences SET status = 'pending', error = NULL
              WHERE id = ?1 AND status = 'error'",
            params![id],
        )?;
        Ok(())
    }

    pub fn evidence_path(&self, id: i64) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row("SELECT path FROM evidences WHERE id = ?1", params![id], |r| r.get(0))
            .optional()
    }

    /// ファイル名(またはパスの末尾)が一致する証憑 (id, 仕訳ID)
    pub fn find_evidence(&self, name: &str) -> rusqlite::Result<Option<(i64, Option<i64>)>> {
        let name = name.trim();
        self.conn
            .query_row(
                "SELECT id, entry_id FROM evidences
                  WHERE file_name = ?1 OR path = ?1 OR path LIKE '%' || ?2 || ?1
                  ORDER BY id LIMIT 1",
                params![name, std::path::MAIN_SEPARATOR.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
    }

    pub fn evidence_id_by_path(&self, path: &str) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row("SELECT id FROM evidences WHERE path = ?1", params![path], |r| r.get(0))
            .optional()
    }

    #[allow(dead_code)]
    pub fn evidence_status(&self, id: i64) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row("SELECT status FROM evidences WHERE id = ?1", params![id], |r| r.get(0))
            .optional()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 経過措置の控除額は、MFと同じく、切り捨ての前の正確な消費税額に割合を掛けてから切り捨てる
    #[test]
    fn transitional_deduction_matches_mf_rounding() {
        let setting = TaxSetting {
            fiscal_year: 2027,
            status: "taxable".into(),
            method: "exclusive".into(),
            calc: "standard".into(),
            simplified_category: 0,
            invoice_registered: true,
            registration_number: String::new(),
            small_amount_rule: false,
        };
        let d = |date: &str, amount: i64, tax: i64, invoice: Option<&str>| split_deductible(&setting, date, amount, tax, 10, invoice);
        // 家賃26万円(80%控除): 全体の消費税23,636円。MFの控除額は18,909円(先に切り捨てて×80%だと18,908円)
        assert_eq!(d("2026-08-01", 260_000, 23_636, Some("unregistered")), 18_909);
        // 70%控除(2026/10/1以降)
        assert_eq!(d("2026-10-31", 260_000, 23_636, Some("unregistered")), 16_545);
        assert_eq!(d("2026-10-31", 63_008, 5_728, Some("unregistered")), 4_009);
        // 端数が出ない金額は、これまでと同じ
        assert_eq!(d("2026-06-30", 53_415, 4_855, Some("unregistered")), 3_884);
        // 適格(登録済み・不明)は全額
        assert_eq!(d("2026-08-01", 260_000, 23_636, Some("registered")), 23_636);
        assert_eq!(d("2026-08-01", 260_000, 23_636, None), 23_636);
        // 手で税額を指定した行(自動計算の税額と違う)は、指定した税額に割合を掛ける
        assert_eq!(d("2026-08-01", 260_000, 20_000, Some("unregistered")), 16_000);
    }

    #[test]
    fn reprocess_evidence_deletes_only_unconfirmed_entries() {
        let db = Db::open(&temp_path("reprocess")).unwrap();
        let ev = db.insert_evidence("C:\\x\\a.pdf", "a.pdf").unwrap();
        let other = db.insert_evidence("C:\\x\\b.pdf", "b.pdf").unwrap();
        let add = |evidence: i64, amount: i64| {
            let e = NewEntry::simple("2026-10-01", "t", (acc(&db, "通信費"), None), (acc(&db, "現金"), None), amount, "out_of_scope", 0, None, None);
            db.add_entry(&e, "evidence", Some(evidence), false, None, None).unwrap()
        };
        let a1 = add(ev, 100);
        let a2 = add(ev, 200);
        let b1 = add(other, 300);
        db.confirm_entries(&[a2]).unwrap(); // 確定済みは残す
        db.set_evidence_status(ev, "done", Some("h"), None, Some(a1)).unwrap();
        let n = db.reprocess_evidence(ev).unwrap();
        assert_eq!(n, 1, "未確定の1本だけ消える");
        let ids: Vec<i64> = db.entries().unwrap().iter().map(|e| e.id).collect();
        assert!(!ids.contains(&a1) && ids.contains(&a2) && ids.contains(&b1));
        let status: String = db.conn.query_row("SELECT status FROM evidences WHERE id = ?1", params![ev], |r| r.get(0)).unwrap();
        assert_eq!(status, "pending");
        assert!(db.pending_evidences().unwrap().iter().any(|(id, _, _)| *id == ev));
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("kaikei-test-{}-{}.sqlite3", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    fn acc(db: &Db, name: &str) -> i64 {
        db.account_by_name(name).unwrap().unwrap_or_else(|| panic!("科目なし: {name}")).id
    }

    fn e(db: &Db, date: &str, d: &str, c: &str, amount: i64) -> NewEntry {
        NewEntry::simple(date, "t", (acc(db, d), None), (acc(db, c), None), amount, "out_of_scope", 0, None, None)
    }

    fn add(db: &Db, date: &str, d: &str, c: &str, amount: i64) {
        db.add_entry(&e(db, date, d, c, amount), "manual", None, false, None, None).unwrap();
    }

    #[test]
    fn master_is_seeded_without_client_specific_names() {
        let db = Db::open(&temp_path("master")).unwrap();
        let accounts = db.accounts().unwrap();
        assert!(accounts.len() > 130);
        assert!(db.account_by_name("備品・消耗品費").unwrap().is_some());
        assert!(db.account_by_name("繰越利益剰余金").unwrap().is_some());
        let subs = db.sub_accounts().unwrap();
        assert_eq!(subs.len(), 11);
        assert!(!subs.iter().any(|s| s.name.contains("田島")));
    }

    #[test]
    fn totals_and_monthly() {
        let db = Db::open(&temp_path("totals")).unwrap();
        add(&db, "2026-11-03", "売掛金", "売上高", 100_000);
        add(&db, "2026-11-10", "備品・消耗品費", "現金", 30_000);
        add(&db, "2026-12-01", "通信費", "現金", 5_000);
        add(&db, "2026-10-31", "備品・消耗品費", "現金", 7_000);

        let t = db.period_totals("2026-11-01", "2026-11-30", 12).unwrap();
        assert_eq!((t.revenue, t.expense), (100_000, 30_000));

        let m = db.monthly("2026-10-01", "2026-12-31", 12).unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!((m[1].month.as_str(), m[1].revenue, m[1].expense), ("2026-11", 100_000, 30_000));

        // 売上の取消(借方:売上高)はマイナス、営業外収益は収益に含む
        add(&db, "2026-11-20", "売上高", "売掛金", 10_000);
        add(&db, "2026-11-21", "普通預金", "受取利息", 1_000);
        let t = db.period_totals("2026-11-01", "2026-11-30", 12).unwrap();
        assert_eq!((t.revenue, t.expense), (91_000, 30_000));
    }

    #[test]
    fn trial_balance_opening_period_and_profit() {
        let db = Db::open(&temp_path("tb")).unwrap();
        // 期首(2026-06-01)前: 開始仕訳と前期の損益
        add(&db, "2026-05-31", "現金", "元入金", 100);
        add(&db, "2026-04-01", "現金", "売上高", 40); // 前事業年度の損益(繰越へ)
        // 当期: 6月に売上、7月(集計期間)に売上・仕入
        add(&db, "2026-06-10", "現金", "売上高", 10);
        add(&db, "2026-07-05", "現金", "売上高", 50);
        add(&db, "2026-07-06", "仕入高", "現金", 20);

        // 集計期間 7月のみ。期首(事業年度開始)は 2026-06-01
        let tb = db.trial_balance("2026-06-01", "2026-07-01", "2026-07-31", 5, TaxView::Settings).unwrap();
        assert_eq!(tb.prior_profit, 40);
        assert_eq!(tb.ytd_pre_profit, 10);
        assert_eq!(tb.period_profit, 30);

        let get = |name: &str| tb.rows.iter().find(|r| r.name == name).unwrap();
        let cash = get("現金");
        assert_eq!((cash.pre_dr, cash.pre_cr, cash.dr, cash.cr), (150, 0, 50, 20));
        let sales = get("売上高");
        // 損益科目の前期残高は当期首〜集計開始日の前日のみ(前事業年度分は含まない)
        assert_eq!((sales.pre_dr, sales.pre_cr, sales.dr, sales.cr), (0, 10, 0, 50));

        // 貸借一致: 現金の期間残高 = 元入金 + 繰越利益(前期までの損益 + 当期首〜前日 + 期間)
        let cash_bal = cash.pre_dr - cash.pre_cr + cash.dr - cash.cr;
        let capital = get("元入金");
        let equity = capital.pre_cr + capital.cr + tb.prior_profit + tb.ytd_pre_profit + tb.period_profit;
        assert_eq!(cash_bal, equity);
    }

    #[test]
    fn bulk_delete_period_entries() {
        let db = Db::open(&temp_path("bulkdel")).unwrap();
        add(&db, "2026-05-31", "現金", "元入金", 100); // 期首前(対象外)
        add(&db, "2026-06-10", "現金", "売上高", 10);
        add(&db, "2026-07-05", "現金", "売上高", 50);
        add(&db, "2027-06-01", "現金", "売上高", 5); // 次の期(対象外)
        let n = |db: &Db| db.count_period_entries("2026-06-01", "2027-05-31").unwrap().iter().map(|x| x.1).sum::<i64>();
        assert_eq!(n(&db), 2);
        assert!(db.delete_period_entries("2026-06-01", "2027-05-31", &[], false).is_err());
        assert!(db.delete_period_entries("2026-06-01", "2027-05-31", &["x'; --".to_string()], false).is_err());
        // 取込元が違えば消えない
        assert_eq!(db.delete_period_entries("2026-06-01", "2027-05-31", &["mf".to_string()], false).unwrap(), 0);
        // 締めた期が含まれるときは、何も消さない
        db.set_locked_through(Some("2026-06-30")).unwrap();
        assert!(db.delete_period_entries("2026-06-01", "2027-05-31", &["manual".to_string()], false).is_err());
        assert_eq!(n(&db), 2);
        db.set_locked_through(None).unwrap();
        assert_eq!(db.delete_period_entries("2026-06-01", "2027-05-31", &["manual".to_string()], false).unwrap(), 2);
        assert_eq!(n(&db), 0);
        // 期の外の仕訳と明細は残る
        let left: i64 = db.conn.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0)).unwrap();
        let lines: i64 = db.conn.query_row("SELECT COUNT(*) FROM entry_lines", [], |r| r.get(0)).unwrap();
        assert_eq!((left, lines), (2, 4));
    }

    #[test]
    fn source_lock_check_is_limited_to_the_date_range() {
        let db = Db::open(&temp_path("srclock")).unwrap();
        let old = e(&db, "2025-06-10", "現金", "売上高", 10);
        db.add_entry(&old, "ics", None, true, None, None).unwrap();
        let cur = e(&db, "2026-06-10", "現金", "売上高", 20);
        db.add_entry(&cur, "ics", None, true, None, None).unwrap();
        db.set_locked_through(Some("2025-12-31")).unwrap();
        // 締めた期の仕訳を含む範囲は置き換えられない。進行期だけの範囲なら置き換えられる
        assert!(db.check_source_unlocked("ics").is_err());
        assert!(db.check_source_unlocked_in("ics", "2025-01-01", "2026-12-31").is_err());
        assert!(db.check_source_unlocked_in("ics", "2026-01-01", "2026-12-31").is_ok());
    }

    #[test]
    fn ledger_matches_trial_balance() {
        let db = Db::open(&temp_path("ledger")).unwrap();
        add(&db, "2026-05-31", "現金", "元入金", 100);
        add(&db, "2026-04-01", "現金", "売上高", 40);
        add(&db, "2026-06-10", "現金", "売上高", 10);
        add(&db, "2026-07-05", "現金", "売上高", 50);
        add(&db, "2026-07-06", "仕入高", "現金", 20);
        let tb = db.trial_balance("2026-06-01", "2026-07-01", "2026-07-31", 5, TaxView::Settings).unwrap();
        for name in ["現金", "売上高", "元入金", "仕入高"] {
            let t = tb.rows.iter().find(|r| r.name == name).unwrap();
            let id = acc(&db, name);
            let l = db.ledger(id, None, "2026-06-01", "2026-07-01", "2026-07-31", 5, TaxView::Settings).unwrap();
            assert_eq!((l.pre_dr, l.pre_cr), (t.pre_dr, t.pre_cr), "{name} 前期残高");
            assert_eq!(l.rows.iter().map(|r| r.dr).sum::<i64>(), t.dr, "{name} 借方");
            assert_eq!(l.rows.iter().map(|r| r.cr).sum::<i64>(), t.cr, "{name} 貸方");
        }
        let all = db.ledgers_all("2026-06-01", "2026-07-01", "2026-07-31", 5, TaxView::Settings).unwrap();
        assert_eq!(all.len(), 4);
        assert!(all.iter().all(|l| l.name != "仮払消費税"));
        let cash = db.ledger(acc(&db, "現金"), None, "2026-06-01", "2026-07-01", "2026-07-31", 5, TaxView::Settings).unwrap();
        assert_eq!(cash.rows.len(), 2);
        assert_eq!((cash.rows[0].date.as_str(), cash.rows[0].counter.as_str()), ("2026-07-05", "売上高"));
        assert_eq!(cash.rows[1].counter, "仕入高");
    }

    #[test]
    fn sub_accounts_validation() {
        let db = Db::open(&temp_path("sub")).unwrap();
        let cash = acc(&db, "現金");
        let sub = db.add_sub_account(cash, "レジ").unwrap();
        assert!(db.add_sub_account(cash, "レジ").is_err());
        let mut ne = e(&db, "2026-07-01", "現金", "売上高", 10);
        ne.lines[0].sub_id = Some(sub);
        db.add_entry(&ne, "manual", None, false, None, None).unwrap();
        // 別科目の補助科目は指定できない
        let mut bad = e(&db, "2026-07-01", "普通預金", "売上高", 10);
        bad.lines[0].sub_id = Some(sub);
        assert!(db.add_entry(&bad, "manual", None, false, None, None).is_err());

        let tb = db.trial_balance("2026-01-01", "2026-07-01", "2026-07-31", 12, TaxView::Settings).unwrap();
        let row = tb.rows.iter().find(|r| r.name == "現金").unwrap();
        assert_eq!(row.sub_name.as_deref(), Some("レジ"));
    }

    #[test]
    fn evidence_lifecycle_and_review() {
        let db = Db::open(&temp_path("evidence")).unwrap();
        let id = db.insert_evidence("C:/x/a.pdf", "a.pdf").unwrap();
        assert!(db.has_evidence_path("C:/x/a.pdf").unwrap());
        assert_eq!(db.pending_evidences().unwrap().len(), 1);

        let entry = db
            .add_entry(&e(&db, "2026-11-03", "備品・消耗品費", "現金", 1_000), "evidence", Some(id), true, Some(0.5), Some("理由"))
            .unwrap();
        db.set_evidence_status(id, "done", Some("abc"), None, Some(entry)).unwrap();
        assert_eq!(db.evidence_counts().unwrap().done, 1);
        assert_eq!(db.needs_review_count().unwrap(), 1);
        db.mark_reviewed(entry).unwrap();
        assert_eq!(db.needs_review_count().unwrap(), 0);

        let id2 = db.insert_evidence("C:/x/b.pdf", "b.pdf").unwrap();
        assert!(db.has_done_hash("abc", id2).unwrap());
        db.set_evidence_status(id2, "error", None, Some("x"), None).unwrap();
        db.retry_evidence(id2).unwrap();
        assert_eq!(db.evidence_status(id2).unwrap().as_deref(), Some("pending"));
    }

    #[test]
    fn migrates_legacy_code_based_database() {
        let path = temp_path("legacy");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE accounts (code TEXT PRIMARY KEY, name TEXT NOT NULL, category TEXT NOT NULL);
                 INSERT INTO accounts VALUES ('100','現金','資産'),('510','消耗品費','費用'),('999','謎の科目','費用');
                 CREATE TABLE entries (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, date TEXT NOT NULL, description TEXT NOT NULL,
                    debit_code TEXT NOT NULL, credit_code TEXT NOT NULL, amount INTEGER NOT NULL,
                    source TEXT NOT NULL DEFAULT 'manual', evidence_id INTEGER,
                    needs_review INTEGER NOT NULL DEFAULT 0, confidence REAL, note TEXT);
                 CREATE INDEX idx_entries_date ON entries(date);
                 INSERT INTO entries (id,date,description,debit_code,credit_code,amount) VALUES
                    (7,'2026-11-01','文具','510','100',500),
                    (8,'2026-11-02','不明','999','100',300);",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let entries = db.entries().unwrap();
        assert_eq!(entries.len(), 2);
        let ids: Vec<i64> = entries.iter().map(|e| e.id).collect();
        assert!(ids.contains(&7) && ids.contains(&8));
        let ok = entries.iter().find(|e| e.id == 7).unwrap();
        assert_eq!((ok.side_names("debit"), ok.side_names("credit")), (vec!["備品・消耗品費".to_string()], vec!["現金".to_string()]));
        assert!(!ok.needs_review);
        let unknown = entries.iter().find(|e| e.id == 8).unwrap();
        assert_eq!(unknown.side_names("debit"), vec!["未確定勘定".to_string()]);
        assert!(unknown.needs_review);
        // 2回目以降の起動でも壊れない
        assert_eq!(Db::open(&path).unwrap().entries().unwrap().len(), 2);
    }

    fn setting(fy: i64, status: &str, method: &str, calc: &str) -> TaxSetting {
        TaxSetting {
            fiscal_year: fy,
            status: status.into(),
            method: method.into(),
            calc: calc.into(),
            simplified_category: if calc == "simplified" { 5 } else { 0 },
            invoice_registered: false,
            registration_number: String::new(),
            small_amount_rule: false,
        }
    }

    fn tax_entry(db: &Db, date: &str, d: &str, c: &str, amount: i64, code: &str, rate: i64, inv: Option<&str>) -> i64 {
        let ne = NewEntry::simple(date, "t", (acc(db, d), None), (acc(db, c), None), amount, code, rate, None, inv);
        db.add_entry(&ne, "manual", None, false, None, None).unwrap()
    }

    fn net(tb: &TrialBalance, name: &str) -> i64 {
        tb.rows
            .iter()
            .filter(|r| r.name == name)
            .map(|r| r.dr - r.cr)
            .sum()
    }

    #[test]
    fn default_tax_is_derived_from_freee_class() {
        assert_eq!(default_tax("課仕 10%"), ("taxable_purchase", 10));
        assert_eq!(default_tax("課仕 8%(軽)"), ("taxable_purchase", 8));
        assert_eq!(default_tax("課売 10%"), ("taxable_sale", 10));
        assert_eq!(default_tax("課仕-返還 10%"), ("purchase_return", 10));
        assert_eq!(default_tax("非売"), ("nontax_sale", 0));
        assert_eq!(default_tax("非仕"), ("nontax_purchase", 0));
        assert_eq!(default_tax("対象外"), ("out_of_scope", 0));
        let db = Db::open(&temp_path("deftax")).unwrap();
        let a = db.account_by_name("通信費").unwrap().unwrap();
        assert_eq!(a.default_tax_code, default_tax(&a.tax_class).0);
    }

    #[test]
    fn tax_settings_carry_forward_and_validation() {
        let db = Db::open(&temp_path("taxset")).unwrap();
        // 設定なし: 免税・税込
        assert_eq!(db.tax_setting_at(3, "2026-07-01").unwrap().status, "exempt");
        db.save_tax_setting(setting(2027, "taxable", "exclusive", "special20")).unwrap();
        // 3月決算: 2026-04〜2027-03 は2027年度。翌年度は引き継ぐ
        assert_eq!(db.tax_setting_at(3, "2026-07-01").unwrap().calc, "special20");
        assert_eq!(db.tax_setting_at(3, "2027-04-01").unwrap().calc, "special20");
        assert_eq!(db.tax_setting_at(3, "2027-04-01").unwrap().fiscal_year, 2028);
        // 前の年度には及ばない
        assert_eq!(db.tax_setting_at(3, "2026-03-31").unwrap().status, "exempt");
        // 免税事業者は固定値に正規化
        let mut ex = setting(2028, "exempt", "exclusive", "standard");
        ex.simplified_category = 3;
        db.save_tax_setting(ex).unwrap();
        let s = db.tax_settings().unwrap();
        let ex = s.iter().find(|t| t.fiscal_year == 2028).unwrap();
        assert_eq!((ex.method.as_str(), ex.calc.as_str(), ex.simplified_category), ("inclusive", "none", 0));
        // 不正値
        assert!(db.save_tax_setting(setting(2029, "taxable", "exclusive", "simplified")).is_ok());
        let mut bad = setting(2029, "taxable", "exclusive", "simplified");
        bad.simplified_category = 0;
        assert!(db.save_tax_setting(bad).is_err());
        let mut bad = setting(2029, "taxable", "exclusive", "standard");
        bad.registration_number = "T123".into();
        assert!(db.save_tax_setting(bad).is_err());
        db.delete_tax_setting(2028).unwrap();
        assert_eq!(db.tax_setting_at(3, "2027-05-01").unwrap().status, "taxable");
    }

    #[test]
    fn entry_tax_validation_and_default_amount() {
        let db = Db::open(&temp_path("taxval")).unwrap();
        let mk = |code: &str, rate: i64, tax: Option<i64>| {
            NewEntry::simple("2026-07-01", "t", (acc(&db, "通信費"), None), (acc(&db, "現金"), None), 11_000, code, rate, tax, None)
        };
        assert!(db.add_entry(&mk("taxable_purchase", 0, None), "manual", None, false, None, None).is_err()); // 税率なし
        let id = db.add_entry(&mk("taxable_purchase", 10, None), "manual", None, false, None, None).unwrap();
        let got = db.entries().unwrap().into_iter().find(|x| x.id == id).unwrap();
        let t = got.taxed().unwrap();
        assert_eq!((t.side.as_str(), t.tax_rate, t.tax_amount), ("debit", 10, 1_000));
        assert!(db.add_entry(&mk("taxable_purchase", 10, Some(20_000)), "manual", None, false, None, None).is_err());
        assert!(db.add_entry(&mk("bogus", 10, None), "manual", None, false, None, None).is_err());
        // 非課税区分は税率・税額0に正規化
        let id = db.add_entry(&mk("nontax_purchase", 10, None), "manual", None, false, None, None).unwrap();
        let got = db.entries().unwrap().into_iter().find(|x| x.id == id).unwrap();
        let t = got.taxed().unwrap();
        assert_eq!((t.tax_rate, t.tax_amount), (0, 0));
        // 税区分と側が合わない明細は拒否(課税仕入を貸方に置く)
        let mut bad = mk("out_of_scope", 0, None);
        bad.lines[1].tax_code = "taxable_purchase".into();
        bad.lines[1].tax_rate = 10;
        assert!(db.add_entry(&bad, "manual", None, false, None, None).is_err());
        // 8%は円未満切り捨て
        assert_eq!(tax_included(1_080, 8), 80);
        assert_eq!(tax_included(999, 10), 90);
    }

    #[test]
    fn exclusive_view_splits_consumption_tax_and_balances() {
        let db = Db::open(&temp_path("excl")).unwrap();
        db.save_tax_setting(setting(2026, "taxable", "exclusive", "standard")).unwrap();
        add(&db, "2026-01-01", "現金", "元入金", 1_000_000);
        tax_entry(&db, "2026-03-01", "現金", "売上高", 110_000, "taxable_sale", 10, None);
        tax_entry(&db, "2026-03-02", "通信費", "現金", 11_000, "taxable_purchase", 10, Some("registered"));
        tax_entry(&db, "2026-03-03", "通信費", "現金", 1_080, "taxable_purchase", 8, None);
        tax_entry(&db, "2026-03-04", "現金", "売上高", 5_000, "nontax_sale", 0, None);

        let ex = db.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Settings).unwrap();
        assert_eq!(ex.basis, "exclusive");
        assert_eq!(net(&ex, "売上高"), -(100_000 + 5_000));
        assert_eq!(net(&ex, "通信費"), 10_000 + 1_000);
        assert_eq!(net(&ex, "仮受消費税"), -10_000);
        assert_eq!(net(&ex, "仮払消費税"), 1_000 + 80);
        // 借方合計 = 貸方合計
        let (dr, cr): (i64, i64) = ex.rows.iter().fold((0, 0), |a, r| (a.0 + r.dr, a.1 + r.cr));
        assert_eq!(dr, cr);

        // 税込表示では分けない(強制)
        let inc = db.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Inclusive).unwrap();
        assert_eq!(inc.basis, "inclusive");
        assert_eq!(net(&inc, "売上高"), -115_000);
        assert_eq!(net(&inc, "通信費"), 12_080);
        assert!(!inc.rows.iter().any(|r| r.name == "仮払消費税"));
        // 利益は税抜の方が消費税分だけ小さい(売上の消費税10,000 − 仕入の消費税1,080)
        assert_eq!(inc.period_profit - ex.period_profit, 10_000 - 1_080);

        // 設定が税込経理の顧問先には、設定どおりの表示では分けない
        let db2 = Db::open(&temp_path("incl")).unwrap();
        db2.save_tax_setting(setting(2026, "taxable", "inclusive", "standard")).unwrap();
        tax_entry(&db2, "2026-03-01", "現金", "売上高", 110_000, "taxable_sale", 10, None);
        let tb = db2.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Settings).unwrap();
        assert_eq!(tb.basis, "inclusive");
        assert_eq!(net(&tb, "売上高"), -110_000);
        // 税抜の強制表示ならどの顧問先でも分けられる
        let tb = db2.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Exclusive).unwrap();
        assert_eq!(net(&tb, "売上高"), -100_000);
    }

    #[test]
    fn sale_return_and_purchase_return_signs() {
        let db = Db::open(&temp_path("ret")).unwrap();
        db.save_tax_setting(setting(2026, "taxable", "exclusive", "standard")).unwrap();
        // 売上返還: 借方 売上高 / 貸方 現金(消費税は仮受消費税の借方)
        tax_entry(&db, "2026-03-01", "売上高", "現金", 11_000, "sale_return", 10, None);
        // 仕入返還: 借方 現金 / 貸方 通信費(消費税は仮払消費税の貸方)
        tax_entry(&db, "2026-03-02", "現金", "通信費", 5_500, "purchase_return", 10, None);
        let tb = db.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Settings).unwrap();
        assert_eq!(net(&tb, "売上高"), 10_000);
        assert_eq!(net(&tb, "仮受消費税"), 1_000);
        assert_eq!(net(&tb, "通信費"), -5_000);
        assert_eq!(net(&tb, "仮払消費税"), -500);
        let (dr, cr): (i64, i64) = tb.rows.iter().fold((0, 0), |a, r| (a.0 + r.dr, a.1 + r.cr));
        assert_eq!(dr, cr);
    }

    #[test]
    fn unregistered_supplier_transitional_measure() {
        let db = Db::open(&temp_path("inv")).unwrap();
        db.save_tax_setting(setting(2026, "taxable", "exclusive", "standard")).unwrap();
        // 2026-09-30まで80%控除 → 控除できない20%は費用に残る
        tax_entry(&db, "2026-09-30", "通信費", "現金", 11_000, "taxable_purchase", 10, Some("unregistered"));
        // 2026-10-01以降は70%控除
        tax_entry(&db, "2026-10-01", "通信費", "現金", 11_000, "taxable_purchase", 10, Some("unregistered"));
        let tb = db.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Settings).unwrap();
        assert_eq!(net(&tb, "仮払消費税"), 800 + 700);
        assert_eq!(net(&tb, "通信費"), (10_000 + 200) + (10_000 + 300));
        let (dr, cr): (i64, i64) = tb.rows.iter().fold((0, 0), |a, r| (a.0 + r.dr, a.1 + r.cr));
        assert_eq!(dr, cr);

        // 少額特例(1万円未満)は全額控除。2割特例など原則課税以外は控除額を調整しない
        let mut s = setting(2026, "taxable", "exclusive", "standard");
        s.small_amount_rule = true;
        db.save_tax_setting(s).unwrap();
        tax_entry(&db, "2026-11-01", "通信費", "現金", 5_500, "taxable_purchase", 10, Some("unregistered"));
        let tb = db.trial_balance("2026-11-01", "2026-11-01", "2026-12-31", 12, TaxView::Settings).unwrap();
        assert_eq!(net(&tb, "仮払消費税"), 500);
        let db2 = Db::open(&temp_path("inv2")).unwrap();
        db2.save_tax_setting(setting(2026, "taxable", "exclusive", "special20")).unwrap();
        tax_entry(&db2, "2026-11-01", "通信費", "現金", 11_000, "taxable_purchase", 10, Some("unregistered"));
        let tb = db2.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Settings).unwrap();
        assert_eq!(net(&tb, "仮払消費税"), 1_000);
    }

    #[test]
    fn migrates_database_without_tax_columns() {
        let path = temp_path("oldcols");
        {
            let db = Db::open(&path).unwrap();
            add(&db, "2026-07-01", "現金", "売上高", 100);
        }
        {
            // 消費税列を持たない旧スキーマを再現(列を落とす)
            let c = Connection::open(&path).unwrap();
            for col in ["tax_code", "tax_rate", "tax_amount", "invoice_status"] {
                c.execute_batch(&format!("ALTER TABLE entries DROP COLUMN {col}")).unwrap();
            }
            c.execute_batch("DROP TABLE tax_settings").unwrap();
        }
        let db = Db::open(&path).unwrap();
        let en = db.entries().unwrap();
        assert_eq!(en.len(), 1);
        assert!(en[0].taxed().is_none());
        assert!(db.tax_settings().unwrap().is_empty());
    }

    fn line(side: &str, account: i64, amount: i64) -> NewLine {
        NewLine {
            side: side.into(),
            account_id: account,
            sub_id: None,
            amount,
            tax_code: "out_of_scope".into(),
            tax_rate: 0,
            tax_amount: None,
            invoice_status: None,
        }
    }

    #[test]
    fn compound_entry_validation_and_trial_balance() {
        let db = Db::open(&temp_path("compound")).unwrap();
        // 給与の支払: 借方 給料賃金 30万 / 貸方 預り金 3万 + 普通預金 27万
        let ok = NewEntry {
            date: "2026-07-25".into(),
            description: "給与".into(),
            lines: vec![
                line("debit", acc(&db, "給料賃金"), 300_000),
                line("credit", acc(&db, "預り金"), 30_000),
                line("credit", acc(&db, "普通預金"), 270_000),
            ],
        };
        let id = db.add_entry(&ok, "manual", None, false, None, None).unwrap();
        let got = db.entries().unwrap().into_iter().find(|x| x.id == id).unwrap();
        assert_eq!((got.amount, got.lines.len()), (300_000, 3));
        let tb = db.trial_balance("2026-01-01", "2026-07-01", "2026-07-31", 12, TaxView::Settings).unwrap();
        assert_eq!(net(&tb, "給料賃金"), 300_000);
        assert_eq!(net(&tb, "預り金"), -30_000);
        assert_eq!(net(&tb, "普通預金"), -270_000);

        // 貸借が合わない・片側だけは登録できない
        let mut bad = NewEntry { date: ok.date.clone(), description: "x".into(), lines: ok.lines.clone() };
        bad.lines[2].amount = 260_000;
        assert!(db.add_entry(&bad, "manual", None, false, None, None).unwrap_err().contains("一致しません"));
        bad.lines.truncate(1);
        assert!(db.add_entry(&bad, "manual", None, false, None, None).is_err());
    }

    #[test]
    fn update_entry_replaces_lines_and_clears_review() {
        let db = Db::open(&temp_path("update")).unwrap();
        let ne = e(&db, "2026-07-01", "通信費", "現金", 1_000);
        let id = db.add_entry(&ne, "evidence", Some(5), true, Some(0.4), Some("理由")).unwrap();
        assert_eq!(db.needs_review_count().unwrap(), 1);

        // 複合仕訳に修正(借方2行・貸方1行)
        let fixed = NewEntry {
            date: "2026-07-02".into(),
            description: "修正後".into(),
            lines: vec![
                line("debit", acc(&db, "通信費"), 700),
                line("debit", acc(&db, "旅費交通費"), 300),
                line("credit", acc(&db, "現金"), 1_000),
            ],
        };
        db.update_entry(id, &fixed).unwrap();
        let got = db.entries().unwrap().into_iter().find(|x| x.id == id).unwrap();
        assert_eq!((got.date.as_str(), got.description.as_str(), got.lines.len()), ("2026-07-02", "修正後", 3));
        assert!(!got.needs_review); // 手で直したので要確認は外れる
        assert_eq!((got.source.as_str(), got.evidence_id), ("evidence", Some(5)));
        assert_eq!(db.needs_review_count().unwrap(), 0);

        // 不正な修正は元の仕訳を壊さない
        let mut bad = NewEntry { date: fixed.date.clone(), description: "x".into(), lines: fixed.lines.clone() };
        bad.lines[2].amount = 999;
        assert!(db.update_entry(id, &bad).is_err());
        assert_eq!(db.entries().unwrap().into_iter().find(|x| x.id == id).unwrap().lines.len(), 3);
        assert!(db.update_entry(9999, &fixed).is_err());

        // 削除すると明細行も消える
        db.delete_entry(id).unwrap();
        assert!(db.entries().unwrap().is_empty());
    }

    #[test]
    fn compound_tax_is_split_per_line() {
        let db = Db::open(&temp_path("compoundtax")).unwrap();
        db.save_tax_setting(setting(2026, "taxable", "exclusive", "standard")).unwrap();
        // 備品11,000(10%)と食品1,080(8%)を現金で購入: 借方2行(それぞれ課税仕入)・貸方1行
        let mut l1 = line("debit", acc(&db, "備品・消耗品費"), 11_000);
        l1.tax_code = "taxable_purchase".into();
        l1.tax_rate = 10;
        let mut l2 = line("debit", acc(&db, "会議費"), 1_080);
        l2.tax_code = "taxable_purchase".into();
        l2.tax_rate = 8;
        let ne = NewEntry {
            date: "2026-03-01".into(),
            description: "買い物".into(),
            lines: vec![l1, l2, line("credit", acc(&db, "現金"), 12_080)],
        };
        db.add_entry(&ne, "manual", None, false, None, None).unwrap();
        let tb = db.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, TaxView::Settings).unwrap();
        assert_eq!(net(&tb, "備品・消耗品費"), 10_000);
        assert_eq!(net(&tb, "会議費"), 1_000);
        assert_eq!(net(&tb, "仮払消費税"), 1_000 + 80);
        assert_eq!(net(&tb, "現金"), -12_080);
        let (dr, cr): (i64, i64) = tb.rows.iter().fold((0, 0), |a, r| (a.0 + r.dr, a.1 + r.cr));
        assert_eq!(dr, cr);
    }

    #[test]
    fn migrates_single_pair_entries_to_lines() {
        let path = temp_path("tolines");
        {
            let db = Db::open(&path).unwrap();
            add(&db, "2026-07-01", "現金", "売上高", 100);
        }
        {
            // 明細行ができる前のDBを再現(明細行を消し、旧列に税情報を入れる)
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "DELETE FROM entry_lines;
                 UPDATE entries SET tax_code='taxable_sale', tax_rate=10, tax_amount=9, invoice_status=NULL;",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let en = db.entries().unwrap();
        assert_eq!(en.len(), 1);
        assert_eq!(en[0].lines.len(), 2);
        assert_eq!(en[0].first("debit").tax_code, "out_of_scope");
        let credit = en[0].first("credit");
        assert_eq!((credit.tax_code.as_str(), credit.tax_rate, credit.tax_amount), ("taxable_sale", 10, 9));
        // 2回目の起動で重複しない
        assert_eq!(Db::open(&path).unwrap().entries().unwrap()[0].lines.len(), 2);
    }
}
