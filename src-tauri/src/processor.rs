//! 証憑(領収書・請求書・精算書・取引データなど)の自動仕訳。
//! 顧問先ごとの保存先フォルダを定期的に巡回し、新しいPDF・画像・CSVをClaudeで読み取って、
//! 確認待ちの仕訳(複合仕訳を含む)を作る。仕訳を作る処理の本体は engine.rs。
//! 設定で「ローカル(Ollama)」を選んだときは、Claudeの代わりに local_llm.rs を使う。

use crate::db::{Account, Db, SubAccount};
use crate::engine;
use crate::AppState;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Emitter, Manager};

/// 既定のモデル。アプリの「設定」画面から変更できる(廃止されたモデルIDでも画面から直せるように)。
/// 精算書・明細のような複雑な書類では、軽量なモデルだと、仕訳の精度が足りないので、既定は中位のモデルにする
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

const MAX_FILE_BYTES: usize = 20 * 1024 * 1024;
const KEYRING_SERVICE: &str = "kaikei-soft";
const KEYRING_USER: &str = "anthropic-api-key";
const SUPPORTED_EXT: &[&str] = &["pdf", "png", "jpg", "jpeg", "gif", "webp", "csv", "txt", "tsv"];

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

/// プロンプトに載せる勘定科目一覧(分類ごと。補助科目があれば併記)
pub fn account_catalog(accounts: &[Account], subs: &[SubAccount]) -> String {
    let mut out = String::new();
    let mut current = ("", "");
    // 設定で「使用しない」にした科目は、AIの候補に出さない
    for a in accounts.iter().filter(|a| a.enabled) {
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
            .take(80)
            .map(|s| s.name.as_str())
            .collect();
        if !names.is_empty() {
            out.push_str(&format!("(補助科目: {})", names.join("、")));
        }
    }
    out
}

// ---------- 1サイクル: 新規ファイルの登録 → 未処理の証憑を順に仕訳化 ----------

/// force=true は、画面の「今すぐスキャン」(自動処理を止めていても、AIの処理まで行う)
pub async fn run_cycle(app: &AppHandle, force: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    // バックグラウンド処理と「今すぐスキャン」が重ならないようにする
    let _guard = state.cycle_lock.lock().await;

    let clients = state
        .registry
        .lock()
        .unwrap()
        .list()
        .map_err(|e| e.to_string())?;
    // 0) LumoraStorage の資料を、表紙で顧問先ごとに振り分ける(各顧問先の「未処理」フォルダへ)
    let mut changed = false;
    if let Some(dir) = state.storage_dir() {
        let list = clients.clone();
        if let Ok(sum) = tokio::task::spawn_blocking(move || crate::intake::run(&dir, &list)).await {
            if sum.files > 0 {
                changed = true;
            }
            *state.last_intake.lock().unwrap() = Some(sum);
        }
    }
    let auto = state.auto_process();
    let api_key = get_api_key();
    let model = state.model();
    // 使用するAI(設定で切り替え): Claude API か、このPCのOllama
    let use_local = state.provider() == "local";
    let local_model = state.local_model();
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

        // 2) 未処理の証憑を仕訳化(Claudeを使う設定で、APIキー未設定なら登録のみ。自動処理を止めているときも、登録のみ)
        if !auto && !force {
            continue;
        }
        if !use_local && api_key.is_none() {
            continue;
        }
        let pending = db.pending_evidences().unwrap_or_default();
        if pending.is_empty() {
            continue;
        }
        let (Ok(accounts), Ok(subs)) = (db.accounts(), db.sub_accounts()) else { continue };
        // 勘定科目・過去の仕訳の標準・顧問先のルール(同じ顧問先の証憑には、同じものを渡す)
        let ctx = engine::build_context(&db, &accounts, &subs);

        for (id, path, name) in pending {
            let ext = Path::new(&path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    let _ = db.set_evidence_status(id, "error", None, Some(&format!("ファイルを読み込めません: {e}")), None);
                    changed = true;
                    continue;
                }
            };
            if bytes.is_empty() {
                let _ = db.set_evidence_status(id, "error", None, Some("ファイルが空です(0バイト)"), None);
                changed = true;
                continue;
            }
            if bytes.len() > MAX_FILE_BYTES {
                let _ = db.set_evidence_status(id, "error", None, Some("ファイルが大きすぎます(20MBまで)"), None);
                changed = true;
                continue;
            }
            let hash = format!("{:x}", Sha256::digest(&bytes));
            if db.has_done_hash(&hash, id).unwrap_or(false) {
                let _ = db.set_evidence_status(id, "duplicate", Some(&hash), Some("同じ内容の証憑が処理済みのためスキップしました"), None);
                changed = true;
                continue;
            }

            let (result, usage) = if use_local {
                (crate::local_llm::analyze(&local_model, &c.name, &ctx, &ext, &name, &bytes).await, None)
            } else {
                let key = api_key.as_deref().unwrap_or_default();
                engine::analyze(key, &model, &c.name, &ctx, &ext, &name, &bytes).await
            };
            // 費用の記録(仕訳にできなかった呼び出しも含む)
            if let Some(u) = usage {
                let _ = db.record_usage(id, &model, &u);
            }
            match result {
                // 見積書・注文書など、仕訳にしない書類は、エラーではなく「対象外」にする(理由を残す)
                Ok(proposal) if !proposal.is_document => {
                    let _ = db.set_evidence_status(id, "skipped", Some(&hash), Some(&proposal.summary), None);
                }
                Ok(proposal) => match engine::apply_proposal(&db, id, proposal, &c) {
                    Ok(applied) => {
                        // 一部の仕訳だけ登録できなかったときは、その理由も残す
                        let note = if applied.failures.is_empty() {
                            None
                        } else {
                            Some(format!("{}件の仕訳を登録できませんでした: {}", applied.failures.len(), applied.failures.join(" / ")))
                        };
                        let _ = db.set_evidence_status(id, "done", Some(&hash), note.as_deref(), applied.entry_ids.first().copied());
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

    fn temp_db(name: &str) -> Db {
        let p = std::env::temp_dir().join(format!("kaikei-proc-{}-{}.sqlite3", name, std::process::id()));
        let _ = std::fs::remove_file(&p);
        Db::open(&p).unwrap()
    }

    #[test]
    fn catalog_lists_categories_and_subs() {
        let db = temp_db("catalog");
        let text = account_catalog(&db.accounts().unwrap(), &db.sub_accounts().unwrap());
        assert!(text.contains("◆損益計算書/販売費及び一般管理費"));
        assert!(text.contains("現金(補助科目: 小口現金)"));
    }

    #[test]
    fn csv_and_text_files_are_picked_up() {
        assert!(SUPPORTED_EXT.contains(&"csv") && SUPPORTED_EXT.contains(&"pdf"));
        let dir = std::env::temp_dir().join(format!("kaikei-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["a.pdf", "b.CSV", "c.xlsx", "~$d.pdf", ".e.pdf"] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let mut found = Vec::new();
        scan_dir(&dir, &mut found, 0);
        let mut names: Vec<String> = found.iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect();
        names.sort();
        assert_eq!(names, vec!["a.pdf".to_string(), "b.CSV".to_string()], "xlsx・一時ファイル・隠しファイルは対象外");
    }
}
