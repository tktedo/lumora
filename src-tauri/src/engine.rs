//! 証憑から仕訳を作る処理(v2)。
//!
//! 1つの証憑(PDF・画像・CSV/テキスト)から、**複数の複合仕訳**を作る。
//! Claudeには、勘定科目の一覧のほか、次のものを渡して、その顧問先の「いつものやり方」に合わせさせる。
//!   - 過去の仕訳から作った「取引先ごとの標準仕訳」(history_digest)
//!   - 顧問先ごとの処理ルール(画面で書く文章)
//! Claudeの出力は、検証して(科目名・補助科目・貸借・日付・会計期間・税区分)から、確認待ちの仕訳として登録する。

use crate::db::{Account, Db, Entry, NewEntry, NewLine, SubAccount, TAX_CODES};
use crate::ics::decode_text;
use crate::processor::AnalyzeError;
use crate::registry::Client;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

/// これ未満の確信度の仕訳は「要確認」にする
pub const REVIEW_THRESHOLD: f64 = 0.8;
/// 1回の応答で出せる最大トークン数(複合仕訳を何本も出すので、大きめにする)
const MAX_TOKENS: u32 = 12_000;
/// CSV・テキストの証憑を、Claudeに渡す最大文字数
const MAX_TEXT_CHARS: usize = 150_000;
/// 取引先ごとの標準仕訳に載せる取引先の数の上限
const DIGEST_MAX_KEYS: usize = 100;

// ---------- Claudeに渡す材料 ----------

pub struct Context {
    /// 勘定科目・補助科目の一覧
    pub catalog: String,
    /// 過去の仕訳から作った、取引先ごとの標準仕訳
    pub digest: String,
    /// 顧問先ごとの処理ルール(画面で書いた文章)
    pub rules: String,
}

pub fn build_context(db: &Db, accounts: &[Account], subs: &[SubAccount]) -> Context {
    let entries = db.entries().unwrap_or_default();
    Context {
        catalog: crate::processor::account_catalog(accounts, subs),
        digest: {
            let by_vendor = counterparty_digest(&entries, DIGEST_MAX_KEYS);
            let by_desc = history_digest(&entries, DIGEST_MAX_KEYS);
            match (by_vendor.is_empty(), by_desc.is_empty()) {
                (true, true) => String::new(),
                (_, true) => format!("【取引先(補助科目)ごとの、計上のときの相手科目】\n{by_vendor}"),
                _ => format!("【取引先(補助科目)ごとの、計上のときの相手科目】\n{by_vendor}\n【摘要の先頭の語ごとの、仕訳の形】\n{by_desc}"),
            }
        },
        rules: db.client_rules().unwrap_or_default(),
    }
}

/// 摘要の先頭の語(取引先名)を、標準仕訳のまとまり(キー)にする
fn vendor_key(description: &str) -> String {
    let d = description.trim();
    let head: String = d
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, '　' | '/' | '／' | '(' | '（' | '、' | ','))
        .take(14)
        .collect();
    if head.is_empty() { "(摘要なし)".to_string() } else { head }
}

fn tax_label(code: &str, rate: i64) -> String {
    match (code, rate) {
        ("taxable_purchase", 8) => "課仕軽8".into(),
        ("taxable_purchase", _) => "課仕10".into(),
        ("taxable_sale", 8) => "課売軽8".into(),
        ("taxable_sale", _) => "課売10".into(),
        ("nontax_purchase", _) => "非仕".into(),
        ("nontax_sale", _) => "非売".into(),
        ("purchase_return", _) => "仕返".into(),
        ("sale_return", _) => "売返".into(),
        _ => "対象外".into(),
    }
}

/// 過去の仕訳から、取引先(摘要の先頭の語)ごとの標準仕訳を作る。
/// 例: `楽天トラベル(12件) 例「楽天トラベル 宿泊売上」 借方: 売掛金/楽天グループ㈱[対象外]×12、支払手数料/楽天クレジット[課仕10]×12 貸方: 売上高/宿泊[課売10]×12`
pub fn history_digest(entries: &[Entry], max_keys: usize) -> String {
    #[derive(Default)]
    struct Group {
        count: usize,
        example: String,
        debit: HashMap<String, usize>,
        credit: HashMap<String, usize>,
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for e in entries {
        // 開始残高は、取引先の癖を表さないので、除く(ICS・MFから取り込んだ過去の仕訳は、使う)
        if e.source == "ics_opening" {
            continue;
        }
        let g = groups.entry(vendor_key(&e.description)).or_default();
        g.count += 1;
        g.example = e.description.clone();
        for l in &e.lines {
            let mut name = l.account.clone();
            if let Some(s) = &l.sub {
                name.push('/');
                name.push_str(s);
            }
            name.push_str(&format!("[{}]", tax_label(&l.tax_code, l.tax_rate)));
            let map = if l.side == "debit" { &mut g.debit } else { &mut g.credit };
            *map.entry(name).or_insert(0) += 1;
        }
    }
    let mut keys: Vec<(&String, &Group)> = groups.iter().collect();
    keys.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(b.0)));
    let top = |m: &HashMap<String, usize>| {
        let mut v: Vec<(&String, &usize)> = m.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        v.into_iter().take(5).map(|(n, c)| format!("{n}×{c}")).collect::<Vec<_>>().join("、")
    };
    let mut out = String::new();
    for (key, g) in keys.into_iter().take(max_keys) {
        let example: String = g.example.chars().take(40).collect();
        out.push_str(&format!("・{key}({}件) 例「{example}」 借方: {} / 貸方: {}\n", g.count, top(&g.debit), top(&g.credit)));
    }
    out
}

/// 取引先(買掛金・未払金・売掛金・未収入金の補助科目)ごとの、計上のときの相手科目の標準。
/// 摘要の先頭の語では取引先を見分けられない仕訳(「リネン代」だけの摘要など)でも、
/// 「買掛金/㈱サンプル商会 → 外注費[課仕10]」のように、取引先と相手科目の組が分かる。
/// 計上のとき = 負債(買掛金・未払金)は貸方、資産(売掛金・未収入金)は借方。支払・入金の仕訳(預金との組)は含めない
pub fn counterparty_digest(entries: &[Entry], max_keys: usize) -> String {
    #[derive(Default)]
    struct Group {
        count: usize,
        others: HashMap<String, usize>,
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for e in entries {
        if e.source == "ics_opening" {
            continue;
        }
        for l in &e.lines {
            let natural = match l.account.as_str() {
                "買掛金" | "未払金" => "credit",
                "売掛金" | "未収入金" => "debit",
                _ => continue,
            };
            let Some(sub) = &l.sub else { continue };
            if l.side != natural {
                continue;
            }
            // 計上の仕訳だけを見る(預金・現金との組は、支払・入金)
            let opposite: Vec<&crate::db::EntryLine> = e.lines.iter().filter(|x| x.side != l.side).collect();
            if opposite.is_empty() || opposite.iter().any(|x| matches!(x.account.as_str(), "普通預金" | "当座預金" | "現金" | "その他の預金")) {
                continue;
            }
            let g = groups.entry(format!("{}/{}", l.account, sub)).or_default();
            g.count += 1;
            for x in opposite {
                let mut name = x.account.clone();
                if let Some(s) = &x.sub {
                    name.push('/');
                    name.push_str(s);
                }
                name.push_str(&format!("[{}]", tax_label(&x.tax_code, x.tax_rate)));
                *g.others.entry(name).or_insert(0) += 1;
            }
        }
    }
    let mut keys: Vec<(&String, &Group)> = groups.iter().collect();
    keys.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(b.0)));
    let mut out = String::new();
    for (key, g) in keys.into_iter().take(max_keys) {
        let mut v: Vec<(&String, &usize)> = g.others.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let others = v.into_iter().take(5).map(|(n, c)| format!("{n}×{c}")).collect::<Vec<_>>().join("、");
        out.push_str(&format!("・{key}(計上{}件): 相手 {others}\n", g.count));
    }
    out
}

// ---------- プロンプトとツール ----------

pub fn system_prompt(client_name: &str, ctx: &Context) -> String {
    let rules = if ctx.rules.trim().is_empty() { "(この顧問先に固有のルールは、まだ登録されていません)".to_string() } else { ctx.rules.trim().to_string() };
    let digest = if ctx.digest.trim().is_empty() { "(過去の仕訳は、まだありません)".to_string() } else { ctx.digest.trim().to_string() };
    format!(
        "あなたは日本の税理士事務所の記帳担当です。顧問先「{client_name}」の証憑(領収書・レシート・請求書・精算書・取引明細・通帳・カード明細など)を1件読み取り、\
仕訳を record_journals ツールで必ず出力してください。\n\n\
【出力の基本】\n\
- 仕訳は何本でも出せる。1つの取引(1枚の領収書、1通の請求書、1つの精算書、通帳の1行など)につき1本。複数の取引・複数の月が入った書類は、取引ごとに分ける。\n\
- 1本の仕訳は、日付・摘要・明細行(lines)でできている。借方・貸方にそれぞれ1行以上。**借方の合計と貸方の合計は必ず一致**させる。\n\
- 1つの精算書(売上・手数料・ポイント・相殺など)は、1本の複合仕訳にまとめる(例: 売掛金/売上高/支払手数料/未払金などを、1本の中の複数行にする)。\n\
- **同じ科目・同じ補助科目を、借方と貸方の両方に出さない。** 売掛金は、入金予定額(売上から手数料などを引いた純額)を、借方の1行にする(総額を借方に置いて、手数料分を貸方で戻す形にしない)。\n\
- 請求書・精算書・明細に項目が複数あるときは、書類の項目の単位で、行を分ける(手数料の種類、税率、補助科目の違いなど)。\n\
- 各行の金額は税込(円・整数)。消費税は行ごとに、tax_code と tax_rate で示す。\n\n\
【科目・補助科目】\n\
- 勘定科目は、下記の一覧の名称(完全一致)だけを使う。補助科目は、一覧にあるものだけを使い、該当がなければ空文字にする。\n\
- 「過去の仕訳の標準」にある取引先は、その科目・補助科目・税区分・摘要の形に合わせる。**税区分も、過去に合わせる**。書類の記載(「※」などの記号を含む)から、過去と違う判断をしたくなったときは、過去の税区分を優先し、reason に書く(顧問先の方針は、過去の仕訳に表れている)。\n\
- 取引先ごとの標準は、「取引先(補助科目)ごとの、計上のときの相手科目」(例: 買掛金/㈱サンプル商会 → 外注費)を、まず見る。該当があれば、その科目を使う。\n\
- 新しい取引先は、補助科目なしで仕訳を作り、reason に「新規の取引先」と書く。\n\n\
【消費税】\n\
- tax_code: taxable_sale(課税売上)・taxable_purchase(課税仕入)・sale_return(売上返還等)・purchase_return(仕入返還等)・nontax_sale(非課税売上)・nontax_purchase(非課税仕入)・out_of_scope(不課税・対象外)。\
課税仕入・売上返還等は借方の行に、課税売上・仕入返還等は貸方の行に付ける。預金・売掛金・未払金など、貸借対照表の科目の行は out_of_scope。\n\
- tax_rate: 標準10、軽減8(飲食料品の持ち帰り、定期購読の新聞など)、課税でなければ0。税率ごとに行を分ける。\n\
- 給与・保険料・租税公課・預金利息・土地・住宅家賃・切手・印紙・海外取引などは、非課税または対象外。\n\
- invoice_status: 課税仕入れの行のみ。登録番号(T+13桁)があれば registered、なければ unregistered、判断できなければ unknown。1万円未満の取引は、確認しなくてよい。\n\
- 税抜経理の税区分(軽減8%・10%・非課税・不課税)は間違えやすい。迷ったら、confidence を下げて、reason に書く。\n\n\
【事務所の共通ルール】\n\
- 売上は、日付・売上科目・支払方法ごとにまとめる。現金は現金、カード・決済端末・OTA(予約サイト)の売上は売掛金。\n\
- 決済端末・OTAの入金は、「預金/売掛金」と「支払手数料/売掛金」を別の行にする。未入金の分は売掛金に残す。\n\
- 請求書(未払金・買掛金)は、締切日の月の日付で計上する(9月分の請求書が10月に届いても9月)。税率ごとに分ける。締切日の記載がなくても、書類が「○月分」とあれば、請求日が翌月でも、その月の末日にする(例: 10月分の請求書で、請求日が11/3なら、10/31)。\n\
- 通帳は、振込手数料を振込ごとに別の行にする。\n\
- 事業と関係ない入金は事業主借、私的な支出は事業主貸。仮受金・仮払金を残したままにしない。\n\
- 日付は取引日(領収書は領収日、請求書は締切日の月の末日、精算書は精算の対象月の末日)を YYYY-MM-DD で。和暦は西暦に直す。\n\
- 会計処理の対象でない書類(見積書・注文書・発注書・納品書・請求予定・案内状など、取引が確定していないもの)、または日付・金額が読み取れない書類は、is_accounting_document=false にして、summary に理由を書く。\n\
- 口座引落・クレジットカード払いの請求書や利用明細は、「この顧問先のルール」に、その銀行・カードがMFなどで自動取得されるとあれば、仕訳にしない(is_accounting_document=false、summary に「連携済み」と書く)。\n\
- 判断に迷う場合は、仮の科目で仕訳を作り、confidence を0.7以下にして、reason に理由を書く(質問はしない)。\n\n\
【この顧問先のルール】\n{rules}\n\n\
【過去の仕訳の標準(取引先ごと)】\n{digest}\n\n\
【勘定科目一覧】{}",
        ctx.catalog
    )
}

pub fn tool_schema() -> Value {
    json!({
        "name": "record_journals",
        "description": "証憑から読み取った仕訳(複数可・複合仕訳)を記録する",
        "input_schema": {
            "type": "object",
            "properties": {
                "is_accounting_document": { "type": "boolean", "description": "会計処理の対象として読み取れたか" },
                "summary": { "type": "string", "description": "書類の種類・対象期間・取引先を短く" },
                "entries": {
                    "type": "array",
                    "description": "仕訳の一覧(取引ごとに1本)",
                    "items": {
                        "type": "object",
                        "properties": {
                            "date": { "type": "string", "description": "取引日 YYYY-MM-DD" },
                            "description": { "type": "string", "description": "摘要(取引先名と内容を短く)" },
                            "confidence": { "type": "number", "description": "この仕訳の確信度 0〜1" },
                            "reason": { "type": "string", "description": "判断理由" },
                            "lines": {
                                "type": "array",
                                "description": "明細行。借方・貸方にそれぞれ1行以上、借方合計=貸方合計",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "side": { "type": "string", "enum": ["debit", "credit"] },
                                        "account": { "type": "string", "description": "勘定科目名(一覧と完全一致)" },
                                        "sub": { "type": "string", "description": "補助科目名(一覧にあれば。なければ空文字)" },
                                        "amount": { "type": "integer", "description": "税込金額(円)。1円以上" },
                                        "tax_code": {
                                            "type": "string",
                                            "enum": ["taxable_sale", "taxable_purchase", "sale_return", "purchase_return", "nontax_sale", "nontax_purchase", "out_of_scope"]
                                        },
                                        "tax_rate": { "type": "integer", "enum": [0, 8, 10] },
                                        "invoice_status": { "type": "string", "enum": ["registered", "unregistered", "unknown"] }
                                    },
                                    "required": ["side", "account", "amount", "tax_code"]
                                }
                            }
                        },
                        "required": ["date", "description", "confidence", "reason", "lines"]
                    }
                }
            },
            "required": ["is_accounting_document", "entries"]
        }
    })
}

// ---------- 証憑の中身をClaudeに渡す形にする ----------

pub fn is_text_ext(ext: &str) -> bool {
    matches!(ext, "csv" | "txt" | "tsv")
}

fn evidence_blocks(ext: &str, name: &str, bytes: &[u8]) -> Vec<Value> {
    let file_line = json!({ "type": "text", "text": format!("ファイル名: {name}") });
    let body = if ext == "pdf" {
        json!({ "type": "document", "source": { "type": "base64", "media_type": "application/pdf", "data": STANDARD.encode(bytes) } })
    } else if is_text_ext(ext) {
        let mut text = decode_text(bytes);
        let mut note = String::new();
        if text.chars().count() > MAX_TEXT_CHARS {
            text = text.chars().take(MAX_TEXT_CHARS).collect();
            note = format!("\n(長いため、先頭の{MAX_TEXT_CHARS}文字だけを渡しています)");
        }
        json!({ "type": "text", "text": format!("【{name} の内容】\n{text}{note}") })
    } else {
        let media = match ext {
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => "image/jpeg",
        };
        json!({ "type": "image", "source": { "type": "base64", "media_type": media, "data": STANDARD.encode(bytes) } })
    };
    vec![file_line, body, json!({ "type": "text", "text": "この証憑を仕訳にしてください。" })]
}

/// Claude APIへのリクエストの本体。システムの指示は、証憑ごとに変わらないので、キャッシュする(同じ顧問先の証憑を続けて処理するとき、費用と時間を減らす)
pub fn build_request(model: &str, client_name: &str, ctx: &Context, ext: &str, name: &str, bytes: &[u8]) -> Value {
    json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
        "system": [{ "type": "text", "text": system_prompt(client_name, ctx), "cache_control": { "type": "ephemeral" } }],
        "tools": [tool_schema()],
        "messages": [{ "role": "user", "content": evidence_blocks(ext, name, bytes) }]
    })
}

// ---------- Claudeの出力 ----------

#[derive(Debug, Clone, Default)]
pub struct ProposedLine {
    pub side: String,
    pub account: String,
    pub sub: String,
    pub amount: i64,
    pub tax_code: String,
    pub tax_rate: i64,
    pub invoice_status: String,
}

#[derive(Debug, Clone, Default)]
pub struct ProposedEntry {
    pub date: String,
    pub description: String,
    pub lines: Vec<ProposedLine>,
    pub confidence: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct Proposal {
    pub is_document: bool,
    pub summary: String,
    pub entries: Vec<ProposedEntry>,
}

fn as_i64(v: &Value) -> i64 {
    v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)).unwrap_or(0)
}

pub fn parse_response(v: &Value) -> Result<Proposal, AnalyzeError> {
    if v["stop_reason"] == "max_tokens" {
        return Err(AnalyzeError::Fatal("出力が長すぎて途中で切れました(明細が非常に多い書類です。分割するか、再試行してください)".into()));
    }
    let input = v["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|b| b["type"] == "tool_use" && b["name"] == "record_journals"))
        .map(|b| &b["input"])
        .ok_or_else(|| AnalyzeError::Fatal("仕訳を読み取れませんでした".into()))?;
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").trim().to_string();
    let mut p = Proposal {
        is_document: input["is_accounting_document"].as_bool().unwrap_or(false),
        summary: text(input, "summary"),
        entries: Vec::new(),
    };
    for e in input["entries"].as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let lines = e["lines"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or(&[])
            .iter()
            .map(|l| ProposedLine {
                side: text(l, "side"),
                account: text(l, "account"),
                sub: text(l, "sub"),
                amount: as_i64(&l["amount"]),
                tax_code: text(l, "tax_code"),
                tax_rate: as_i64(&l["tax_rate"]),
                invoice_status: text(l, "invoice_status"),
            })
            .collect();
        p.entries.push(ProposedEntry {
            date: text(e, "date"),
            description: text(e, "description"),
            lines,
            confidence: e["confidence"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0),
            reason: text(e, "reason"),
        });
    }
    Ok(p)
}

/// 1回のAPI呼び出しのトークン使用量(キャッシュの効き具合も見える)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// キャッシュに当たらなかった入力
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// キャッシュに書き込んだ入力(通常の1.25倍の料金)
    pub cache_creation_tokens: i64,
    /// キャッシュから読んだ入力(通常の0.1倍の料金)
    pub cache_read_tokens: i64,
}

pub fn parse_usage(v: &Value) -> Option<Usage> {
    let u = v.get("usage").filter(|u| u.is_object())?;
    let n = |k: &str| u[k].as_i64().unwrap_or(0);
    Some(Usage {
        input_tokens: n("input_tokens"),
        output_tokens: n("output_tokens"),
        cache_creation_tokens: n("cache_creation_input_tokens"),
        cache_read_tokens: n("cache_read_input_tokens"),
    })
}

/// 結果と使用量を別々に返す(出力が途中で切れて仕訳にできなくても、費用はかかっているので記録できるように)
pub async fn analyze(
    api_key: &str,
    model: &str,
    client_name: &str,
    ctx: &Context,
    ext: &str,
    name: &str,
    bytes: &[u8],
) -> (Result<Proposal, AnalyzeError>, Option<Usage>) {
    let body = build_request(model, client_name, ctx, ext, name, bytes);
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(300)).build() {
        Ok(c) => c,
        Err(e) => return (Err(AnalyzeError::Transient(e.to_string())), None),
    };
    let res = match client
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return (Err(AnalyzeError::Transient(format!("通信エラー: {e}"))), None),
    };
    let status = res.status();
    let v: Value = match res.json().await {
        Ok(v) => v,
        Err(e) => return (Err(AnalyzeError::Transient(format!("応答を読み取れません: {e}"))), None),
    };
    if !status.is_success() {
        let msg = v["error"]["message"].as_str().unwrap_or("不明なエラー").to_string();
        let text = format!("APIエラー({}): {}", status.as_u16(), msg);
        return (
            Err(match status.as_u16() {
                401 | 403 => AnalyzeError::Auth(text),
                429 | 500 | 502 | 503 | 529 => AnalyzeError::Transient(text),
                _ => AnalyzeError::Fatal(text),
            }),
            None,
        );
    }
    (parse_response(&v), parse_usage(&v))
}

// ---------- 検証して、確認待ちの仕訳として登録する ----------

#[derive(Debug)]
pub struct Applied {
    /// 登録した仕訳のID(出力の順)
    pub entry_ids: Vec<i64>,
    /// 登録できなかった仕訳と、その理由
    pub failures: Vec<String>,
}

fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    if !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) {
        return false;
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// 空白・中点を除いた名前(「備品消耗品費」と「備品・消耗品費」を同じものとみなす)
fn squash(name: &str) -> String {
    name.chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}' && *c != '・' && *c != '･').collect()
}

/// 税区分と借方・貸方が合わない組を、返還の区分に読み替える(貸方の「課税仕入」=仕入返還など)
fn fit_tax_to_side(code: &str, side: &str) -> &'static str {
    match (code, side) {
        ("taxable_sale", "debit") => "sale_return",
        ("sale_return", "credit") => "taxable_sale",
        ("taxable_purchase", "credit") => "purchase_return",
        ("purchase_return", "debit") => "taxable_purchase",
        ("taxable_sale", _) => "taxable_sale",
        ("taxable_purchase", _) => "taxable_purchase",
        ("sale_return", _) => "sale_return",
        ("purchase_return", _) => "purchase_return",
        ("nontax_sale", _) => "nontax_sale",
        ("nontax_purchase", _) => "nontax_purchase",
        _ => "out_of_scope",
    }
}

fn is_taxable(code: &str) -> bool {
    matches!(code, "taxable_sale" | "taxable_purchase" | "sale_return" | "purchase_return")
}

pub fn apply_proposal(db: &Db, evidence_id: i64, p: Proposal, client: &Client) -> Result<Applied, String> {
    if !p.is_document {
        return Err(format!("会計処理の対象として読み取れませんでした({})", p.summary));
    }
    if p.entries.is_empty() {
        return Err("仕訳が1件も出力されませんでした".into());
    }
    let accounts = db.accounts().map_err(|e| e.to_string())?;
    let subs = db.sub_accounts().map_err(|e| e.to_string())?;
    let existing = db.entries().map_err(|e| e.to_string())?;
    let mut applied = Applied { entry_ids: Vec::new(), failures: Vec::new() };
    for e in &p.entries {
        match apply_entry(db, evidence_id, e, client, &accounts, &subs, &existing, &p.summary) {
            Ok(id) => applied.entry_ids.push(id),
            Err(msg) => applied.failures.push(format!("{} {}: {}", e.date, e.description, msg)),
        }
    }
    if applied.entry_ids.is_empty() {
        return Err(applied.failures.join(" / "));
    }
    Ok(applied)
}

#[allow(clippy::too_many_arguments)]
fn apply_entry(
    db: &Db,
    evidence_id: i64,
    e: &ProposedEntry,
    client: &Client,
    accounts: &[Account],
    subs: &[SubAccount],
    existing: &[Entry],
    summary: &str,
) -> Result<i64, String> {
    if !valid_date(&e.date) {
        return Err(format!("日付を読み取れませんでした({})", e.date));
    }
    client.check_date(&e.date)?;
    if e.lines.is_empty() {
        return Err("明細行がありません".into());
    }
    let setting = db.tax_setting_at(client.fiscal_end_month, &e.date).map_err(|er| er.to_string())?;
    let mut notes: Vec<String> = Vec::new();
    if !e.reason.is_empty() {
        notes.push(e.reason.clone());
    }
    let mut needs_review = e.confidence < REVIEW_THRESHOLD;
    let mut lines: Vec<NewLine> = Vec::new();
    for l in &e.lines {
        if l.side != "debit" && l.side != "credit" {
            return Err(format!("貸借の区分が不正です({})", l.side));
        }
        if l.amount <= 0 {
            return Err(format!("金額が不正です({} {})", l.account, l.amount));
        }
        let acc = accounts
            .iter()
            .find(|a| a.name == l.account)
            .or_else(|| {
                let sq = squash(&l.account);
                let similar: Vec<&Account> = accounts.iter().filter(|a| squash(&a.name) == sq).collect();
                if similar.len() == 1 { Some(similar[0]) } else { None }
            })
            .ok_or_else(|| format!("未登録の勘定科目が返されました({})", l.account))?;
        let sub_id = if l.sub.is_empty() {
            None
        } else {
            let found = subs
                .iter()
                .find(|s| s.account_id == acc.id && s.name == l.sub)
                .or_else(|| subs.iter().find(|s| s.account_id == acc.id && squash(&s.name) == squash(&l.sub)));
            match found {
                Some(s) => Some(s.id),
                None => {
                    notes.push(format!("※補助科目「{}」は、{}に未登録のため、空にしました", l.sub, acc.name));
                    needs_review = true;
                    None
                }
            }
        };
        // 消費税: Claudeの判定が不正・空なら、科目の既定値で補う(貸借対照表の科目は対象外)
        let mut code = if TAX_CODES.contains(&l.tax_code.as_str()) { fit_tax_to_side(&l.tax_code, &l.side) } else { "out_of_scope" };
        if !TAX_CODES.contains(&l.tax_code.as_str()) && acc.report == "損益計算書" {
            code = fit_tax_to_side(&acc.default_tax_code, &l.side);
        }
        let rate = if is_taxable(code) {
            if matches!(l.tax_rate, 8 | 10) {
                l.tax_rate
            } else if matches!(acc.default_tax_rate, 8 | 10) {
                acc.default_tax_rate
            } else {
                10
            }
        } else {
            0
        };
        let purchase = matches!(code, "taxable_purchase" | "purchase_return");
        let mut invoice_status = match l.invoice_status.as_str() {
            v @ ("registered" | "unregistered") if purchase => Some(v.to_string()),
            _ => None,
        };
        // 書類から判断できないときは、設定の既定値(補助科目=仕入先の設定が先、なければ科目の設定)で補う
        if purchase && invoice_status.is_none() {
            let sub_default = sub_id.and_then(|id| subs.iter().find(|s| s.id == id)).map(|s| s.default_invoice.as_str()).unwrap_or("");
            let pick = if !sub_default.is_empty() { sub_default } else { acc.default_invoice.as_str() };
            if matches!(pick, "registered" | "unregistered") {
                invoice_status = Some(pick.to_string());
            }
        }
        if purchase && invoice_status.is_none() && setting.status == "taxable" && setting.calc == "standard" {
            needs_review = true;
            notes.push(format!("※{}の仕入先のインボイス登録の有無を読み取れませんでした(要確認)", acc.name));
        }
        lines.push(NewLine {
            side: l.side.clone(),
            account_id: acc.id,
            sub_id,
            amount: l.amount,
            tax_code: code.to_string(),
            tax_rate: rate,
            tax_amount: None,
            invoice_status,
        });
    }
    let total: i64 = lines.iter().filter(|l| l.side == "debit").map(|l| l.amount).sum();
    // 同じ日付・金額・科目の仕訳がすでにあれば、重複の可能性として、要確認にする
    let mut account_ids: Vec<i64> = lines.iter().map(|l| l.account_id).collect();
    account_ids.sort();
    let duplicate = existing.iter().any(|x| {
        let mut ids: Vec<i64> = x.lines.iter().map(|l| l.account_id).collect();
        ids.sort();
        x.date == e.date && x.amount == total && ids == account_ids
    });
    if duplicate {
        needs_review = true;
        notes.push("※同じ日付・金額・科目の仕訳がすでにあります(重複の可能性)".into());
    }
    if !summary.is_empty() {
        notes.push(format!("書類: {summary}"));
    }
    let description = if e.description.is_empty() { "(摘要なし)".to_string() } else { e.description.clone() };
    let entry = NewEntry { date: e.date.clone(), description, lines };
    db.add_entry(&entry, "evidence", Some(evidence_id), needs_review, Some(e.confidence), Some(&notes.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> Db {
        let p = std::env::temp_dir().join(format!("kaikei-engine-{}-{}.sqlite3", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        Db::open(&p).unwrap()
    }

    fn client() -> Client {
        Client {
            id: 1,
            name: "テスト".into(),
            kind: "法人".into(),
            fiscal_end_month: 12,
            evidence_dir: String::new(),
            client_code: String::new(),
            software: String::new(),
            period_from: String::new(),
            period_to: String::new(),
        }
    }

    fn line(side: &str, account: &str, sub: &str, amount: i64, code: &str, rate: i64) -> ProposedLine {
        ProposedLine {
            side: side.into(),
            account: account.into(),
            sub: sub.into(),
            amount,
            tax_code: code.into(),
            tax_rate: rate,
            invoice_status: "unknown".into(),
        }
    }

    fn simple(debit: &str, credit: &str, credit_sub: &str, confidence: f64) -> Proposal {
        Proposal {
            is_document: true,
            summary: "領収書".into(),
            entries: vec![ProposedEntry {
                date: "2026-11-05".into(),
                description: "テスト".into(),
                lines: vec![
                    line("debit", debit, "", 1_000, "taxable_purchase", 10),
                    line("credit", credit, credit_sub, 1_000, "out_of_scope", 0),
                ],
                confidence,
                reason: "理由".into(),
            }],
        }
    }

    #[test]
    fn reads_and_records_token_usage_including_cache() {
        let v = json!({ "usage": {
            "input_tokens": 120, "output_tokens": 340,
            "cache_creation_input_tokens": 5_000, "cache_read_input_tokens": 0 } });
        let u = parse_usage(&v).unwrap();
        assert_eq!((u.input_tokens, u.output_tokens, u.cache_creation_tokens, u.cache_read_tokens), (120, 340, 5_000, 0));
        assert!(parse_usage(&json!({})).is_none(), "usageがなければ記録しない");

        let db = temp_db("usage");
        db.record_usage(1, "model-a", &u).unwrap();
        db.record_usage(2, "model-a", &Usage { input_tokens: 100, output_tokens: 300, cache_creation_tokens: 0, cache_read_tokens: 5_000 }).unwrap();
        let t = db.usage_totals().unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].1, 2);
        assert_eq!((t[0].2.input_tokens, t[0].2.cache_read_tokens, t[0].2.cache_creation_tokens), (220, 5_000, 5_000));
    }

    #[test]
    fn parses_multiple_compound_entries_from_tool_output() {
        let v = json!({
            "stop_reason": "tool_use",
            "content": [
                { "type": "text", "text": "..." },
                { "type": "tool_use", "name": "record_journals", "input": {
                    "is_accounting_document": true,
                    "summary": "楽天トラベル 精算書 2026年10月分",
                    "entries": [
                        { "date": "2026-10-31", "description": "楽天トラベル 売上", "confidence": 0.9, "reason": "r",
                          "lines": [
                            { "side": "debit", "account": "売掛金", "sub": "楽天グループ㈱", "amount": 1100, "tax_code": "out_of_scope", "tax_rate": 0 },
                            { "side": "debit", "account": "支払手数料", "sub": "", "amount": 110, "tax_code": "taxable_purchase", "tax_rate": 10, "invoice_status": "registered" },
                            { "side": "credit", "account": "売上高", "sub": "宿泊", "amount": 1210.0, "tax_code": "taxable_sale", "tax_rate": 10 }
                          ] },
                        { "date": "2026-10-31", "description": "二本目", "confidence": 1.5, "reason": "", "lines": [] }
                    ] } }
            ]
        });
        let p = parse_response(&v).ok().unwrap();
        assert!(p.is_document);
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[0].lines.len(), 3);
        assert_eq!(p.entries[0].lines[2].amount, 1210, "小数で返っても整数にする");
        assert_eq!(p.entries[1].confidence, 1.0, "確信度は0〜1に収める");
        // 出力が途中で切れたときは、エラー
        let cut = json!({ "stop_reason": "max_tokens", "content": [] });
        assert!(matches!(parse_response(&cut), Err(AnalyzeError::Fatal(_))));
        // ツールが呼ばれていなければ、エラー
        assert!(parse_response(&json!({ "stop_reason": "end_turn", "content": [] })).is_err());
    }

    #[test]
    fn builds_request_with_context_cache_and_text_evidence() {
        let ctx = Context { catalog: "◆カタログ".into(), digest: "・楽天トラベル(3件)".into(), rules: "OTAの売上は月末日付".into() };
        let csv = "日付,金額\n2026/10/01,1000\n".as_bytes();
        let body = build_request("claude-sonnet-5-5", "テスト商事", &ctx, "csv", "楽天.csv", csv);
        assert_eq!(body["model"], "claude-sonnet-5-5");
        // ツールの強制指定(tool_choice)に対応しないモデルがあるので、指定しない(指示で、ツールを使わせる)
        assert!(body.get("tool_choice").is_none());
        assert_eq!(body["tools"][0]["name"], "record_journals");
        let sys = &body["system"][0];
        assert_eq!(sys["cache_control"]["type"], "ephemeral", "システムの指示をキャッシュする");
        let text = sys["text"].as_str().unwrap();
        assert!(text.contains("テスト商事") && text.contains("◆カタログ") && text.contains("・楽天トラベル(3件)") && text.contains("OTAの売上は月末日付"));
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        assert!(blocks[0]["text"].as_str().unwrap().contains("楽天.csv"));
        assert!(blocks[1]["text"].as_str().unwrap().contains("2026/10/01,1000"), "CSVは本文をテキストで渡す");
        // PDFは document、画像は image
        let pdf = build_request("m", "c", &ctx, "pdf", "a.pdf", b"%PDF");
        assert_eq!(pdf["messages"][0]["content"][1]["type"], "document");
        let png = build_request("m", "c", &ctx, "png", "a.png", b"x");
        assert_eq!(png["messages"][0]["content"][1]["type"], "image");
        // ルール・過去の仕訳が空のときの表示
        let empty = Context { catalog: String::new(), digest: String::new(), rules: String::new() };
        assert!(system_prompt("c", &empty).contains("まだ登録されていません"));
    }

    #[test]
    fn apply_creates_compound_entries_and_reviews() {
        let db = temp_db("apply");
        let c = client();
        // 複合仕訳(借方2行・貸方1行)
        let p = Proposal {
            is_document: true,
            summary: "精算書".into(),
            entries: vec![ProposedEntry {
                date: "2026-10-31".into(),
                description: "精算".into(),
                lines: vec![
                    line("debit", "売掛金", "", 900, "out_of_scope", 0),
                    line("debit", "支払手数料", "", 110, "taxable_purchase", 10),
                    line("credit", "売上高", "", 1_010, "taxable_sale", 10),
                ],
                confidence: 0.95,
                reason: "".into(),
            }],
        };
        let a = apply_proposal(&db, 1, p, &c).unwrap();
        assert_eq!(a.entry_ids.len(), 1);
        let e = db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap();
        assert_eq!(e.lines.len(), 3);
        assert_eq!(e.source, "evidence");
        assert!(!e.confirmed, "確認待ち");
        assert!(!e.needs_review);

        // 補助科目が未登録なら空にして、要確認
        let a = apply_proposal(&db, 1, simple("通信費", "現金", "存在しない", 0.95), &c).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap();
        assert!(e.needs_review && e.note.unwrap().contains("未登録"));

        // 確信度が低ければ要確認
        let a = apply_proposal(&db, 1, simple("通信費", "現金", "", 0.6), &c).unwrap();
        assert!(db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap().needs_review);

        // 未登録の科目の仕訳は、登録しない(ほかの仕訳は登録する)
        let mut p = simple("通信費", "現金", "", 0.95);
        p.entries.push(simple("謎科目", "現金", "", 0.95).entries.remove(0));
        let a = apply_proposal(&db, 1, p, &c).unwrap();
        assert_eq!((a.entry_ids.len(), a.failures.len()), (1, 1));
        assert!(a.failures[0].contains("謎科目"));
        // すべて失敗ならエラー
        assert!(apply_proposal(&db, 1, simple("謎科目", "現金", "", 0.9), &c).is_err());
        // 会計処理の対象でない書類は、エラー
        let mut p = simple("通信費", "現金", "", 0.9);
        p.is_document = false;
        assert!(apply_proposal(&db, 1, p, &c).is_err());
    }

    #[test]
    fn apply_fixes_tax_side_and_flags_invoice_and_duplicates() {
        let db = temp_db("tax");
        let c = client();
        // 貸方の「課税仕入」は、仕入返還に読み替える
        let mut p = simple("普通預金", "通信費", "", 0.95);
        p.entries[0].lines[0].tax_code = "out_of_scope".into();
        p.entries[0].lines[0].tax_rate = 0;
        p.entries[0].lines[1].tax_code = "taxable_purchase".into();
        p.entries[0].lines[1].tax_rate = 10;
        let a = apply_proposal(&db, 1, p, &c).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap();
        let t = e.taxed().unwrap();
        assert_eq!((t.side.as_str(), t.tax_code.as_str()), ("credit", "purchase_return"));

        // 原則課税: 仕入先の登録状況が不明なら要確認
        db.save_tax_setting(crate::db::TaxSetting {
            fiscal_year: 2026,
            status: "taxable".into(),
            method: "exclusive".into(),
            calc: "standard".into(),
            simplified_category: 0,
            invoice_registered: true,
            registration_number: String::new(),
            small_amount_rule: false,
        })
        .unwrap();
        let a = apply_proposal(&db, 1, simple("通信費", "現金", "", 0.95), &c).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap();
        assert!(e.needs_review && e.note.clone().unwrap().contains("インボイス"));
        // 登録済みと読み取れれば、確認不要。同じ日付・金額・科目の仕訳がすでにあるので、重複の可能性
        let mut p = simple("通信費", "現金", "", 0.95);
        p.entries[0].lines[0].invoice_status = "registered".into();
        let a = apply_proposal(&db, 1, p, &c).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap();
        assert!(e.needs_review && e.note.unwrap().contains("重複"));
        // 不正な税区分は、科目の既定値で補う(給与は対象外のまま)
        let mut p = simple("給料賃金", "現金", "", 0.95);
        p.entries[0].date = "2026-11-06".into();
        p.entries[0].lines[0].tax_code = "???".into();
        let a = apply_proposal(&db, 1, p, &c).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap();
        assert!(e.taxed().is_none());
    }

    #[test]
    fn default_invoice_fills_unknown_invoice_status() {
        let db = temp_db("inv_default");
        let c = client();
        db.save_tax_setting(crate::db::TaxSetting {
            fiscal_year: 2026,
            status: "taxable".into(),
            method: "exclusive".into(),
            calc: "standard".into(),
            simplified_category: 0,
            invoice_registered: true,
            registration_number: String::new(),
            small_amount_rule: false,
        })
        .unwrap();
        let acc = db.account_by_name("通信費").unwrap().unwrap();
        db.update_account(acc.id, &acc.name, &acc.tax_class, &acc.search_key, true, "unregistered").unwrap();
        // 書類から判断できなくても、科目の既定値(免税事業者からの仕入れ)で補い、要確認にしない
        let a = apply_proposal(&db, 1, simple("通信費", "現金", "", 0.95), &c).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap();
        assert_eq!(e.taxed().unwrap().invoice_status.as_deref(), Some("unregistered"));
        assert!(!e.note.clone().unwrap_or_default().contains("インボイス"));
        // 書類から「登録済み」と読み取れたときは、書類を優先する
        let mut p = simple("通信費", "現金", "", 0.95);
        p.entries[0].date = "2026-11-07".into();
        p.entries[0].lines[0].invoice_status = "registered".into();
        let a = apply_proposal(&db, 1, p, &c).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == a.entry_ids[0]).unwrap();
        assert_eq!(e.taxed().unwrap().invoice_status.as_deref(), Some("registered"));
    }

    #[test]
    fn entries_outside_client_period_are_rejected() {
        let db = temp_db("period");
        let mut c = client();
        c.period_from = "2026-01-01".into();
        c.period_to = "2026-12-31".into();
        assert!(apply_proposal(&db, 1, simple("通信費", "現金", "", 0.95), &c).is_ok());
        let mut p = simple("通信費", "現金", "", 0.95);
        p.entries[0].date = "2027-01-01".into();
        let err = apply_proposal(&db, 1, p, &c).unwrap_err();
        assert!(err.contains("会計期間"), "{err}");
        let mut p = simple("通信費", "現金", "", 0.95);
        p.entries[0].date = "令和8年11月5日".into();
        assert!(apply_proposal(&db, 1, p, &c).is_err());
    }

    #[test]
    fn counterparty_digest_maps_vendor_sub_account_to_expense_account() {
        let db = temp_db("cp");
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
        let sample = db.add_sub_account(acc("買掛金"), "㈱サンプル商会").unwrap();
        // 摘要は、取引先名で始まらない(「リネン代」だけ)。計上の仕訳:広告宣伝費 / 買掛金(㈱サンプル商会)
        for d in ["2026-07-31", "2026-08-31"] {
            let e = NewEntry::simple(d, "リネン代", (acc("広告宣伝費"), None), (acc("買掛金"), Some(sample)), 12_345, "taxable_purchase", 10, None, None);
            db.add_entry(&e, "mf", None, false, None, None).unwrap();
        }
        // 支払の仕訳(買掛金 / 預金)は、計上ではないので、含めない
        let pay = NewEntry::simple("2026-09-24", "㈱サンプル商会", (acc("買掛金"), Some(sample)), (acc("普通預金"), None), 12_345, "out_of_scope", 0, None, None);
        db.add_entry(&pay, "mf", None, false, None, None).unwrap();
        let entries = db.entries().unwrap();
        let text = counterparty_digest(&entries, 10);
        assert!(text.contains("・買掛金/㈱サンプル商会(計上2件)"), "{text}");
        assert!(text.contains("広告宣伝費[課仕10]×2"), "{text}");
        assert!(!text.contains("普通預金"), "支払の仕訳は含めない: {text}");
        // Claudeに渡す材料に入る
        let ctx = build_context(&db, &db.accounts().unwrap(), &db.sub_accounts().unwrap());
        assert!(ctx.digest.contains("買掛金/㈱サンプル商会") && ctx.digest.contains("相手"), "{}", ctx.digest);
        let prompt = system_prompt("c", &ctx);
        assert!(prompt.contains("同じ科目・同じ補助科目を、借方と貸方の両方に出さない") && prompt.contains("税区分も、過去に合わせる"));
    }

    #[test]
    fn history_digest_groups_by_vendor_and_skips_opening() {
        let db = temp_db("digest");
        let acc = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
        let sub = db.add_sub_account(acc("売掛金"), "楽天グループ㈱").unwrap();
        for d in ["2026-08-31", "2026-09-30"] {
            let e = NewEntry::simple(d, "楽天トラベル　宿泊売上", (acc("売掛金"), Some(sub)), (acc("売上高"), None), 1_100, "taxable_sale", 10, None, None);
            db.add_entry(&e, "mf", None, false, None, None).unwrap();
        }
        let e = NewEntry::simple("2026-09-30", "電気料金", (acc("水道光熱費"), None), (acc("未払金"), None), 500, "taxable_purchase", 8, None, None);
        db.add_entry(&e, "manual", None, false, None, None).unwrap();
        // ICSから取り込んだ過去の仕訳も、標準に入る
        let ics = NewEntry::simple("2026-09-15", "ガス料金", (acc("水道光熱費"), None), (acc("未払金"), None), 800, "taxable_purchase", 10, None, None);
        db.add_entry(&ics, "ics", None, false, None, None).unwrap();
        let o = NewEntry::simple("2026-05-31", "開始残高", (acc("現金"), None), (acc("資本金"), None), 10, "out_of_scope", 0, None, None);
        db.add_entry(&o, "ics_opening", None, false, None, None).unwrap();
        let text = history_digest(&db.entries().unwrap(), 10);
        assert!(text.contains("・楽天トラベル(2件)"), "{text}");
        assert!(text.contains("売掛金/楽天グループ㈱[対象外]×2"), "{text}");
        assert!(text.contains("売上高[課売10]×2"), "{text}");
        assert!(text.contains("・電気料金(1件)") && text.contains("水道光熱費[課仕軽8]×1"), "{text}");
        assert!(!text.contains("開始残高"), "開始残高は除く");
        assert!(text.contains("・ガス料金(1件)"), "ICS取込の仕訳も含める: {text}");
        // 件数の多い取引先が先
        assert!(text.find("楽天トラベル").unwrap() < text.find("電気料金").unwrap());
        // 取引先の上限
        assert_eq!(history_digest(&db.entries().unwrap(), 1).lines().count(), 1);
    }
}
