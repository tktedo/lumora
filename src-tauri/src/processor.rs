//! 証憑(領収書・請求書など)の自動仕訳。
//! 顧問先ごとの保存先フォルダを定期的に巡回し、新しいPDF/画像をClaudeで読み取って仕訳を確定する。

use crate::db::{is_taxable_code, suggest_tax, Account, Db, NewEntry, SubAccount, TAX_CODES};
use crate::registry::Client;
use crate::AppState;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Emitter, Manager};

/// 既定のモデル。アプリの「設定」画面から変更できる(廃止されたモデルIDでも画面から直せるように)
pub const DEFAULT_MODEL: &str = "claude-haiku-5-5";

/// これ未満の確信度の自動仕訳は「要確認」として仕訳帳・ダッシュボードに表示する(仕訳自体は確定済み)
const REVIEW_THRESHOLD: f64 = 0.8;
const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
const KEYRING_SERVICE: &str = "kaikei-soft";
const KEYRING_USER: &str = "anthropic-api-key";
const SUPPORTED_EXT: &[&str] = &["pdf", "png", "jpg", "jpeg", "gif", "webp"];

// ---------- APIキー(Windows資格情報マネージャーに保存) ----------

pub fn get_api_key() -> Option<String> {
    if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
        if let Ok(p) = entry.get_password() {
            if !p.trim().is_empty() {
                return Some(p);
            }
        }
    }
    std::env::var("ANTHROPIC_API_KEY").ok().filter(|s| !s.trim().is_empty())
}

pub fn save_api_key(key: &str) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|e| e.to_string())?;
    entry.set_password(key.trim()).map_err(|e| e.to_string())
}

// ---------- フォルダ巡回 ----------

fn scan_dir(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name.starts_with("~$") {
            continue;
        }
        if path.is_dir() {
            scan_dir(&path, out, depth + 1);
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if SUPPORTED_EXT.contains(&ext.to_lowercase().as_str()) {
                out.push(path);
            }
        }
    }
}

/// コピー途中のファイルを拾わないよう、最終更新から数秒経ったものだけ対象にする
fn is_stable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let Ok(modified) = meta.modified() else { return true };
    SystemTime::now()
        .duration_since(modified)
        .map(|d| d > Duration::from_secs(3))
        .unwrap_or(true)
}

// ---------- Claudeによる証憑の読み取り ----------

pub enum AnalyzeError {
    /// 一時的な失敗(混雑・通信エラー)。証憑は未処理のまま次回に再試行
    Transient(String),
    /// APIキー不正など。証憑は未処理のまま、設定の修正を待つ
    Auth(String),
    /// この証憑固有の失敗。エラーとして記録(再試行ボタンで再実行可)
    Fatal(String),
}

pub struct Analysis {
    pub is_document: bool,
    pub date: String,
    pub description: String,
    pub debit_account: String,
    pub debit_sub: String,
    pub credit_account: String,
    pub credit_sub: String,
    pub amount: i64,
    pub confidence: f64,
    pub reason: String,
    /// 消費税の税区分コード(db::TAX_CODES)。空・不正なら科目の既定値から推定する
    pub tax_code: String,
    pub tax_rate: i64,
    /// "registered" / "unregistered" / それ以外(不明)
    pub invoice_status: String,
}

/// プロンプトに載せる勘定科目一覧(分類ごと。補助科目があれば併記)
fn account_catalog(accounts: &[Account], subs: &[SubAccount]) -> String {
    let mut out = String::new();
    let mut current = ("", "");
    for a in accounts {
        if (a.report.as_str(), a.category.as_str()) != current {
            current = (a.report.as_str(), a.category.as_str());
            out.push_str(&format!("\n◆{}/{}: ", a.report, a.category));
        } else {
            out.push_str("、");
        }
        out.push_str(&a.name);
        let names: Vec<&str> = subs
            .iter()
            .filter(|s| s.account_id == a.id)
            .take(60)
            .map(|s| s.name.as_str())
            .collect();
        if !names.is_empty() {
            out.push_str(&format!("(補助科目: {})", names.join("、")));
        }
    }
    out
}

fn system_prompt(client_name: &str, catalog: &str) -> String {
    format!(
        "あなたは日本の税理士事務所の記帳担当です。顧問先「{client_name}」の証憑(領収書・レシート・請求書・明細など)を1件読み取り、\
単一の仕訳(借方1科目・貸方1科目)を record_journal ツールで必ず出力してください。\n\n\
【ルール】\n\
- 勘定科目は下記一覧の名称(完全一致)からのみ選ぶ。補助科目は一覧にあるものだけを使い、該当がなければ空文字にする。\n\
- 金額は税込の合計額(円・整数)。\n\
- 消費税: tax_code は taxable_sale(課税売上)/taxable_purchase(課税仕入)/sale_return(売上返還等)/purchase_return(仕入返還等)/nontax_sale(非課税売上)/nontax_purchase(非課税仕入)/out_of_scope(不課税・対象外)から選ぶ。\
税率 tax_rate は標準10、軽減8(飲食料品の持ち帰り・テイクアウト、定期購読の新聞など)、課税でなければ0。\
給与・保険料・租税公課・預金利息・土地・住宅家賃・切手/印紙・海外取引などは非課税または対象外。\n\
- インボイス: 領収書・請求書に登録番号(T+13桁の数字)があれば invoice_status=registered、課税仕入れで登録番号がなければ unregistered、判断できなければ unknown。課税仕入れ以外は unknown。\n\
- 日付は取引日(領収書は領収日、請求書は発行日)をYYYY-MM-DD形式で。和暦は西暦に直す。\n\
- 顧問先が支払う側(領収書・レシート・仕入先や経費の請求書): 借方=内容に合う費用科目(例: 備品・消耗品費、通信費、旅費交通費、支払手数料、水道光熱費、地代家賃、広告宣伝費、接待交際費、会議費、新聞図書費、車両燃料費、保険料、租税公課、仕入高、雑費)。貸方は、現金払い・支払方法不明の領収書やレシートなら現金、請求書払い・クレジットカード払いなど後払いなら未払金(仕入なら買掛金)。\n\
- 顧問先が発行する請求書(請求元が顧問先): 借方=売掛金、貸方=売上高。\n\
- 会計処理の対象でない書類、または日付・金額が読み取れない場合は is_accounting_document=false にする。\n\
- confidence は0〜1。科目の判断に迷う、判読が怪しい、支払方法を推測したなどの場合は0.7以下にする。\n\
- reason に判断理由を日本語で簡潔に書く。\n\n\
【勘定科目一覧】{catalog}"
    )
}

fn tool_schema() -> Value {
    json!({
        "name": "record_journal",
        "description": "証憑から読み取った仕訳を記録する",
        "input_schema": {
            "type": "object",
            "properties": {
                "is_accounting_document": { "type": "boolean", "description": "会計処理の対象として読み取れたか" },
                "date": { "type": "string", "description": "取引日 YYYY-MM-DD" },
                "description": { "type": "string", "description": "摘要(取引先名と内容を短く)" },
                "debit_account": { "type": "string", "description": "借方の勘定科目名(一覧と完全一致)" },
                "debit_sub": { "type": "string", "description": "借方の補助科目名(一覧にあれば。なければ空文字)" },
                "credit_account": { "type": "string", "description": "貸方の勘定科目名(一覧と完全一致)" },
                "credit_sub": { "type": "string", "description": "貸方の補助科目名(一覧にあれば。なければ空文字)" },
                "amount": { "type": "integer", "description": "税込金額(円)" },
                "confidence": { "type": "number", "description": "確信度 0〜1" },
                "reason": { "type": "string", "description": "判断理由" },
                "tax_code": {
                    "type": "string",
                    "enum": ["taxable_sale", "taxable_purchase", "sale_return", "purchase_return", "nontax_sale", "nontax_purchase", "out_of_scope"],
                    "description": "消費税の税区分"
                },
                "tax_rate": { "type": "integer", "enum": [0, 8, 10], "description": "消費税率(%)。課税でなければ0" },
                "invoice_status": {
                    "type": "string",
                    "enum": ["registered", "unregistered", "unknown"],
                    "description": "課税仕入れ先の適格請求書発行事業者の登録状況"
                }
            },
            "required": ["is_accounting_document", "date", "description", "debit_account", "credit_account", "amount", "confidence", "reason"]
        }
    })
}

pub async fn analyze(
    api_key: &str,
    model: &str,
    client_name: &str,
    catalog: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<Analysis, AnalyzeError> {
    let b64 = STANDARD.encode(bytes);
    let doc_block = if ext == "pdf" {
        json!({ "type": "document", "source": { "type": "base64", "media_type": "application/pdf", "data": b64 } })
    } else {
        let media = match ext {
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => "image/jpeg",
        };
        json!({ "type": "image", "source": { "type": "base64", "media_type": media, "data": b64 } })
    };
    let body = json!({
        "model": model,
        "max_tokens": 1024,
        "system": system_prompt(client_name, catalog),
        "tools": [tool_schema()],
        "messages": [{
            "role": "user",
            "content": [doc_block, { "type": "text", "text": "この証憑を仕訳にしてください。" }]
        }]
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| AnalyzeError::Transient(e.to_string()))?;
    let res = client
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&body)
        .send()
        .await
        .map_err(|e| AnalyzeError::Transient(format!("通信エラー: {e}")))?;

    let status = res.status();
    let v: Value = res
        .json()
        .await
        .map_err(|e| AnalyzeError::Transient(format!("応答を読み取れません: {e}")))?;
    if !status.is_success() {
        let msg = v["error"]["message"].as_str().unwrap_or("不明なエラー").to_string();
        let text = format!("APIエラー({}): {}", status.as_u16(), msg);
        return Err(match status.as_u16() {
            401 | 403 => AnalyzeError::Auth(text),
            429 | 500 | 502 | 503 | 529 => AnalyzeError::Transient(text),
            _ => AnalyzeError::Fatal(text),
        });
    }

    let input = v["content"]
        .as_array()
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|b| b["type"] == "tool_use" && b["name"] == "record_journal")
        })
        .map(|b| &b["input"])
        .ok_or_else(|| AnalyzeError::Fatal("仕訳を読み取れませんでした".into()))?;

    let text = |key: &str| input[key].as_str().unwrap_or("").trim().to_string();
    let amount = input["amount"]
        .as_i64()
        .or_else(|| input["amount"].as_f64().map(|f| f.round() as i64))
        .unwrap_or(0);
    Ok(Analysis {
        is_document: input["is_accounting_document"].as_bool().unwrap_or(false),
        date: text("date"),
        description: text("description"),
        debit_account: text("debit_account"),
        debit_sub: text("debit_sub"),
        credit_account: text("credit_account"),
        credit_sub: text("credit_sub"),
        amount,
        confidence: input["confidence"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0),
        reason: text("reason"),
        tax_code: text("tax_code"),
        tax_rate: input["tax_rate"].as_i64().unwrap_or(0),
        invoice_status: text("invoice_status"),
    })
}

fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let digits_ok = b
        .iter()
        .enumerate()
        .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !digits_ok {
        return false;
    }
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// 科目名・補助科目名を検証して仕訳として確定する。成功時は仕訳ID
fn apply_analysis(db: &Db, evidence_id: i64, a: Analysis, client: &Client) -> Result<i64, String> {
    let fiscal_end_month = client.fiscal_end_month;
    if !a.is_document {
        return Err(format!("会計処理の対象として読み取れませんでした({})", a.reason));
    }
    if !valid_date(&a.date) {
        return Err(format!("日付を読み取れませんでした({})", a.date));
    }
    if a.amount <= 0 {
        return Err("金額を読み取れませんでした".into());
    }
    client.check_date(&a.date)?;
    let s = |e: rusqlite::Error| e.to_string();
    let mut note = a.reason.clone();
    let mut resolve = |account: &str, sub: &str| -> Result<(i64, Option<i64>), String> {
        let acc = db
            .account_by_name(account)
            .map_err(s)?
            .ok_or_else(|| format!("未登録の勘定科目が返されました({account})"))?;
        let sub_id = if sub.is_empty() {
            None
        } else {
            match db.sub_by_name(acc.id, sub).map_err(s)? {
                Some(id) => Some(id),
                None => {
                    note.push_str(&format!(" ※補助科目「{sub}」は未登録のため空にしました"));
                    None
                }
            }
        };
        Ok((acc.id, sub_id))
    };
    let (debit_account_id, debit_sub_id) = resolve(&a.debit_account, &a.debit_sub)?;
    let (credit_account_id, credit_sub_id) = resolve(&a.credit_account, &a.credit_sub)?;

    // 消費税: Claudeの判定が不正なら科目の既定の税区分で補う
    let debit_acc = db.account_by_name(&a.debit_account).map_err(s)?.ok_or("借方科目なし")?;
    let credit_acc = db.account_by_name(&a.credit_account).map_err(s)?.ok_or("貸方科目なし")?;
    let (suggested_code, suggested_rate) = suggest_tax(&debit_acc, &credit_acc);
    let (tax_code, tax_rate) = if TAX_CODES.contains(&a.tax_code.as_str()) {
        if is_taxable_code(&a.tax_code) {
            let rate = if matches!(a.tax_rate, 8 | 10) {
                a.tax_rate
            } else if is_taxable_code(&suggested_code) {
                suggested_rate
            } else {
                10
            };
            (a.tax_code.clone(), rate)
        } else {
            (a.tax_code.clone(), 0)
        }
    } else {
        (suggested_code, suggested_rate)
    };
    let is_purchase = matches!(tax_code.as_str(), "taxable_purchase" | "purchase_return");
    let invoice_status = match a.invoice_status.as_str() {
        v @ ("registered" | "unregistered") if is_purchase => Some(v.to_string()),
        _ => None,
    };
    let mut needs_review = a.confidence < REVIEW_THRESHOLD;
    if is_purchase && invoice_status.is_none() {
        let setting = db.tax_setting_at(fiscal_end_month, &a.date).map_err(s)?;
        if setting.status == "taxable" && setting.calc == "standard" {
            needs_review = true;
            note.push_str(" ※仕入先のインボイス登録の有無を読み取れませんでした(要確認)");
        }
    }
    let description = if a.description.is_empty() { "(摘要なし)".to_string() } else { a.description.clone() };
    let entry = NewEntry::simple(
        &a.date,
        &description,
        (debit_account_id, debit_sub_id),
        (credit_account_id, credit_sub_id),
        a.amount,
        &tax_code,
        tax_rate,
        None,
        invoice_status.as_deref(),
    );
    db.add_entry(
        &entry,
        "evidence",
        Some(evidence_id),
        needs_review,
        Some(a.confidence),
        Some(&note),
    )
}

// ---------- 1サイクル: 新規ファイルの登録 → 未処理の証憑を順に仕訳化 ----------

pub async fn run_cycle(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    // バックグラウンド処理と「今すぐスキャン」が重ならないようにする
    let _guard = state.cycle_lock.lock().await;

    let clients = state
        .registry
        .lock()
        .unwrap()
        .list()
        .map_err(|e| e.to_string())?;
    let api_key = get_api_key();
    let model = state.model();
    let mut changed = false;
    let mut halted: Option<String> = None;

    'outer: for c in clients {
        let Ok(db) = Db::open(&state.client_db_path(c.id)) else { continue };

        // 1) 保存先フォルダの新規ファイルを登録
        let dir = PathBuf::from(&c.evidence_dir);
        if dir.is_dir() {
            let mut files = Vec::new();
            scan_dir(&dir, &mut files, 0);
            for f in files {
                if !is_stable(&f) {
                    continue;
                }
                let path = f.to_string_lossy().to_string();
                if db.has_evidence_path(&path).unwrap_or(true) {
                    continue;
                }
                let name = f
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                if db.insert_evidence(&path, &name).is_ok() {
                    changed = true;
                }
            }
        }

        // 2) 未処理の証憑を仕訳化(APIキー未設定なら登録のみ)
        let Some(key) = api_key.as_deref() else { continue };
        let pending = db.pending_evidences().unwrap_or_default();
        if pending.is_empty() {
            continue;
        }
        let (Ok(accounts), Ok(subs)) = (db.accounts(), db.sub_accounts()) else { continue };
        let catalog = account_catalog(&accounts, &subs);

        for (id, path, _name) in pending {
            let ext = Path::new(&path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    let _ = db.set_evidence_status(
                        id,
                        "error",
                        None,
                        Some(&format!("ファイルを読み込めません: {e}")),
                        None,
                    );
                    changed = true;
                    continue;
                }
            };
            if bytes.len() > MAX_FILE_BYTES {
                let _ = db.set_evidence_status(
                    id,
                    "error",
                    None,
                    Some("ファイルが大きすぎます(20MBまで)"),
                    None,
                );
                changed = true;
                continue;
            }
            let hash = format!("{:x}", Sha256::digest(&bytes));
            if db.has_done_hash(&hash, id).unwrap_or(false) {
                let _ = db.set_evidence_status(
                    id,
                    "duplicate",
                    Some(&hash),
                    Some("同じ内容の証憑が処理済みのためスキップしました"),
                    None,
                );
                changed = true;
                continue;
            }

            match analyze(key, &model, &c.name, &catalog, &ext, &bytes).await {
                Ok(a) => match apply_analysis(&db, id, a, &c) {
                    Ok(entry_id) => {
                        let _ = db.set_evidence_status(id, "done", Some(&hash), None, Some(entry_id));
                    }
                    Err(msg) => {
                        let _ = db.set_evidence_status(id, "error", Some(&hash), Some(&msg), None);
                    }
                },
                Err(AnalyzeError::Fatal(msg)) => {
                    let _ = db.set_evidence_status(id, "error", Some(&hash), Some(&msg), None);
                }
                Err(AnalyzeError::Transient(msg)) | Err(AnalyzeError::Auth(msg)) => {
                    halted = Some(msg);
                    break 'outer;
                }
            }
            changed = true;
        }
    }

    *state.last_error.lock().unwrap() = halted;
    if changed {
        let _ = app.emit("evidence-updated", ());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_validation() {
        assert!(valid_date("2026-11-05"));
        assert!(!valid_date("2026/11/05"));
        assert!(!valid_date("2026-13-05"));
        assert!(!valid_date("令和8年11月5日"));
        assert!(!valid_date("2026-11-5"));
    }

    fn test_client() -> Client {
        Client {
            id: 1,
            name: "テスト".into(),
            kind: "法人".into(),
            fiscal_end_month: 12,
            evidence_dir: String::new(),
            period_from: String::new(),
            period_to: String::new(),
        }
    }

    fn temp_db(name: &str) -> Db {
        let p = std::env::temp_dir().join(format!("kaikei-proc-{}-{}.sqlite3", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        Db::open(&p).unwrap()
    }

    fn analysis(debit: &str, credit: &str, sub: &str) -> Analysis {
        Analysis {
            is_document: true,
            date: "2026-11-05".into(),
            description: "テスト".into(),
            debit_account: debit.into(),
            debit_sub: String::new(),
            credit_account: credit.into(),
            credit_sub: sub.into(),
            amount: 1_000,
            confidence: 0.6,
            reason: "理由".into(),
            tax_code: "taxable_purchase".into(),
            tax_rate: 10,
            invoice_status: "unknown".into(),
        }
    }

    #[test]
    fn apply_resolves_names_and_flags_review() {
        let db = temp_db("apply");
        let id = apply_analysis(&db, 1, analysis("備品・消耗品費", "現金", "小口現金"), &test_client()).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == id).unwrap();
        assert_eq!(e.first("credit").sub.as_deref(), Some("小口現金"));
        assert!(e.needs_review); // 確信度0.6 < 0.8

        // 未登録の補助科目は空にして続行(注記あり)
        let id = apply_analysis(&db, 1, analysis("通信費", "現金", "存在しない"), &test_client()).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == id).unwrap();
        assert!(e.first("credit").sub.is_none());
        assert!(e.note.unwrap().contains("未登録"));

        // 未登録の科目はエラー
        assert!(apply_analysis(&db, 1, analysis("謎科目", "現金", ""), &test_client()).is_err());
    }

    #[test]
    fn apply_fills_tax_and_flags_unknown_invoice() {
        let db = temp_db("applytax");
        // 設定なし(免税): 税区分は保存するが、インボイス不明でも要確認にはしない(確信度は十分高い)
        let mut a = analysis("通信費", "現金", "");
        a.confidence = 0.95;
        let id = apply_analysis(&db, 1, a, &test_client()).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == id).unwrap();
        let t = e.taxed().unwrap();
        assert_eq!((t.side.as_str(), t.tax_code.as_str(), t.tax_rate, t.tax_amount), ("debit", "taxable_purchase", 10, 90));
        assert!(!e.needs_review);

        // 原則課税の課税事業者: 仕入先の登録状況が不明なら要確認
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
        let mut a = analysis("通信費", "現金", "");
        a.confidence = 0.95;
        let id = apply_analysis(&db, 1, a, &test_client()).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == id).unwrap();
        assert!(e.needs_review);
        assert!(e.note.unwrap().contains("インボイス"));
        // 登録済みと読み取れれば確認不要
        let mut a = analysis("通信費", "現金", "");
        a.confidence = 0.95;
        a.invoice_status = "registered".into();
        let id = apply_analysis(&db, 1, a, &test_client()).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == id).unwrap();
        assert!(!e.needs_review);
        assert_eq!(e.taxed().unwrap().invoice_status.as_deref(), Some("registered"));

        // 不正な税区分・税率は科目の既定値で補う
        let mut a = analysis("通信費", "現金", "");
        a.confidence = 0.95;
        a.tax_code = "???".into();
        a.tax_rate = 5;
        let id = apply_analysis(&db, 1, a, &test_client()).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == id).unwrap();
        assert_eq!(e.taxed().unwrap().tax_code, "taxable_purchase");
        let mut a = analysis("給料賃金", "現金", "");
        a.confidence = 0.95;
        a.tax_code = "out_of_scope".into();
        a.tax_rate = 10;
        let id = apply_analysis(&db, 1, a, &test_client()).unwrap();
        let e = db.entries().unwrap().into_iter().find(|e| e.id == id).unwrap();
        assert!(e.taxed().is_none());
    }

    #[test]
    fn entries_outside_client_period_are_rejected() {
        let db = temp_db("period");
        let mut c = test_client();
        c.period_from = "2026-01-01".into();
        c.period_to = "2026-12-31".into();
        assert!(apply_analysis(&db, 1, analysis("通信費", "現金", ""), &c).is_ok()); // 2026-11-05
        let mut a = analysis("通信費", "現金", "");
        a.date = "2027-01-01".into();
        let err = apply_analysis(&db, 1, a, &c).unwrap_err();
        assert!(err.contains("会計期間"));
        assert!(c.check_date("2025-12-31").is_err());
        assert!(c.check_date("2026-01-01").is_ok() && c.check_date("2026-12-31").is_ok());
    }

    #[test]
    fn catalog_lists_categories_and_subs() {
        let db = temp_db("catalog");
        let text = account_catalog(&db.accounts().unwrap(), &db.sub_accounts().unwrap());
        assert!(text.contains("◆損益計算書/販売費及び一般管理費"));
        assert!(text.contains("現金(補助科目: 小口現金)"));
    }
}
