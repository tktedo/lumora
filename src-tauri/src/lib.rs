mod account_admin;
mod backup;
mod carry;
mod db;
mod engine;
mod evaluate;
mod ics;
mod intake;
mod local_llm;
mod mf;
mod mf_journal;
mod mf_opening;
mod processor;
mod registry;
mod statements;

use db::{Account, Db, Entry, Evidence, EvidenceCounts, MonthRow, NewEntry, PeriodTotals, SubAccount, TaxSetting, TaxView, TrialBalance};
use registry::{Client, NewClient, Registry};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

pub struct AppState {
    pub data_dir: PathBuf,
    pub registry: Mutex<Registry>,
    pub cycle_lock: tokio::sync::Mutex<()>,
    pub last_error: Mutex<Option<String>>,
    /// 直近の振り分け(LumoraStorage)の結果
    pub last_intake: Mutex<Option<intake::IntakeSummary>>,
}

impl AppState {
    /// 顧問先ごとのDBファイル: <アプリデータ>/clients/<顧問先ID>/kaikei.sqlite3
    pub fn client_db_path(&self, id: i64) -> PathBuf {
        self.data_dir.join("clients").join(id.to_string()).join("kaikei.sqlite3")
    }

    /// LumoraStorage(資料の置き場)。未設定なら None
    pub fn storage_dir(&self) -> Option<PathBuf> {
        self.registry
            .lock()
            .unwrap()
            .get_setting("storage_dir")
            .filter(|d| !d.trim().is_empty())
            .map(PathBuf::from)
    }

    /// 使用するモデル(設定画面で変更可。未設定なら既定値)
    pub fn model(&self) -> String {
        self.registry
            .lock()
            .unwrap()
            .get_setting("model")
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| processor::DEFAULT_MODEL.to_string())
    }

    /// 使用するAI: "claude"(Claude API)または "local"(このPCのOllama)。未設定なら Claude
    pub fn provider(&self) -> String {
        match self.registry.lock().unwrap().get_setting("provider").as_deref() {
            Some("local") => "local".to_string(),
            _ => "claude".to_string(),
        }
    }

    /// ローカル(Ollama)で使うモデル。未設定なら既定値
    pub fn local_model(&self) -> String {
        self.registry
            .lock()
            .unwrap()
            .get_setting("local_model")
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| local_llm::DEFAULT_LOCAL_MODEL.to_string())
    }

    /// 顧問先の決算月(事業年度の判定に使う)
    fn fiscal_end_month(&self, id: i64) -> Result<i64, String> {
        Ok(self.registry.lock().unwrap().get(id)?.fiscal_end_month)
    }

    /// 自動処理(巡回して証憑を仕訳にする)をするか。設定で止められる。未設定なら、する
    pub fn auto_process(&self) -> bool {
        self.registry.lock().unwrap().get_setting("auto_process").as_deref() != Some("off")
    }

    /// 仕訳を消す・置き換える操作の前に、顧問先のデータのコピーを残す。失敗したら、操作を止める
    pub fn backup_db(&self, id: i64, reason: &str) -> Result<(), String> {
        let path = self.client_db_path(id);
        if !path.exists() {
            return Ok(());
        }
        let dir = backup::dir_of(&path);
        std::fs::create_dir_all(&dir).map_err(|e| format!("バックアップのフォルダを作れません: {e}"))?;
        let to = backup::new_path(&dir, reason);
        self.open_db(id)?.backup_to(&to).map_err(|e| format!("バックアップに失敗したため、操作を中止しました: {e}"))?;
        backup::prune(&dir);
        Ok(())
    }

    fn open_db(&self, id: i64) -> Result<Db, String> {
        self.registry.lock().unwrap().get(id)?; // 存在しない顧問先IDを弾く
        let path = self.client_db_path(id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        Db::open(&path).map_err(|e| e.to_string())
    }
}

fn ensure_dir(dir: &str) -> Result<(), String> {
    let dir = dir.trim();
    if dir.is_empty() {
        return Ok(()); // 空欄の検証は registry 側で行う
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("証憑フォルダを作成できません: {e}"))
}

// ---------- 顧問先 ----------

#[tauri::command]
async fn list_clients(state: State<'_, AppState>) -> Result<Vec<Client>, String> {
    state.registry.lock().unwrap().list().map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_client(state: State<'_, AppState>, client: NewClient) -> Result<Client, String> {
    ensure_dir(&client.evidence_dir)?;
    let id = state.registry.lock().unwrap().add(&client)?;
    state.open_db(id)?; // DBを初期化
    state.registry.lock().unwrap().get(id)
}

#[tauri::command]
async fn update_client(state: State<'_, AppState>, id: i64, client: NewClient) -> Result<(), String> {
    ensure_dir(&client.evidence_dir)?;
    state.registry.lock().unwrap().update(id, &client)
}

// ---------- 仕訳・集計(顧問先ごと) ----------

#[tauri::command]
async fn list_accounts(state: State<'_, AppState>, client_id: i64) -> Result<Vec<Account>, String> {
    state.open_db(client_id)?.accounts().map_err(|e| e.to_string())
}

/// 勘定科目を追加する
#[tauri::command]
async fn add_account(
    state: State<'_, AppState>,
    client_id: i64,
    report: String,
    category: String,
    statement_item: String,
    name: String,
    tax_class: String,
) -> Result<i64, String> {
    state.open_db(client_id)?.add_account(&report, &category, &statement_item, &name, &tax_class)
}

/// 勘定科目の名前・税区分・検索キー・使用の有無を更新する
#[tauri::command]
async fn update_account(
    state: State<'_, AppState>,
    client_id: i64,
    id: i64,
    name: String,
    tax_class: String,
    search_key: String,
    enabled: bool,
    default_invoice: String,
) -> Result<(), String> {
    state.open_db(client_id)?.update_account(id, &name, &tax_class, &search_key, enabled, &default_invoice)
}

#[tauri::command]
async fn delete_account(state: State<'_, AppState>, client_id: i64, id: i64) -> Result<(), String> {
    state.open_db(client_id)?.delete_account(id)
}

#[tauri::command]
async fn update_sub_account(
    state: State<'_, AppState>,
    client_id: i64,
    id: i64,
    name: String,
    search_key: String,
    default_invoice: String,
) -> Result<(), String> {
    state.open_db(client_id)?.update_sub_account(id, &name, &search_key, &default_invoice)
}

#[tauri::command]
async fn delete_sub_account(state: State<'_, AppState>, client_id: i64, id: i64) -> Result<(), String> {
    state.open_db(client_id)?.delete_sub_account(id)
}

#[tauri::command]
async fn list_entries(state: State<'_, AppState>, client_id: i64) -> Result<Vec<Entry>, String> {
    state.open_db(client_id)?.entries().map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_entry(
    state: State<'_, AppState>,
    client_id: i64,
    entry: NewEntry,
    closing: Option<bool>,
) -> Result<i64, String> {
    if entry.date.trim().is_empty() {
        return Err("日付を入力してください".into());
    }
    let client = state.registry.lock().unwrap().get(client_id)?;
    client.check_date(entry.date.trim())?;
    let db = state.open_db(client_id)?;
    let id = db.add_entry(&entry, "manual", None, false, None, None)?;
    if closing.unwrap_or(false) {
        db.set_closing(id, true).map_err(|e| e.to_string())?;
    }
    Ok(id)
}

/// 仕訳の修正(複合仕訳への変更も含む)。修正した仕訳は「要確認」が外れる
#[tauri::command]
async fn update_entry(
    state: State<'_, AppState>,
    client_id: i64,
    id: i64,
    entry: NewEntry,
    closing: Option<bool>,
) -> Result<(), String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    client.check_date(entry.date.trim())?;
    let db = state.open_db(client_id)?;
    db.update_entry(id, &entry)?;
    if let Some(c) = closing {
        db.set_closing(id, c).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
async fn list_sub_accounts(state: State<'_, AppState>, client_id: i64) -> Result<Vec<SubAccount>, String> {
    state.open_db(client_id)?.sub_accounts().map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_sub_account(
    state: State<'_, AppState>,
    client_id: i64,
    account_id: i64,
    name: String,
) -> Result<i64, String> {
    state.open_db(client_id)?.add_sub_account(account_id, &name)
}

#[tauri::command]
async fn delete_entry(state: State<'_, AppState>, client_id: i64, id: i64) -> Result<(), String> {
    let db = state.open_db(client_id)?;
    if db.is_confirmed(id).map_err(|e| e.to_string())? {
        return Err("確定済みの仕訳は削除できません。先に「確定解除」してください".into());
    }
    db.check_entry_unlocked(id)?;
    db.delete_entry(id).map_err(|e| e.to_string())
}

/// 期間内の仕訳の件数(取込元ごと)。一括削除の確認用
#[tauri::command]
async fn count_period_entries(state: State<'_, AppState>, client_id: i64, from: String, to: String) -> Result<Vec<(String, i64, i64)>, String> {
    state.open_db(client_id)?.count_period_entries(&from, &to).map_err(|e| e.to_string())
}

/// 期間内の仕訳を一括削除する(開始残高は消さない。締めた期が含まれるときは何も消さない)
#[tauri::command]
async fn delete_period_entries(
    state: State<'_, AppState>,
    client_id: i64,
    from: String,
    to: String,
    sources: Vec<String>,
    include_confirmed: bool,
) -> Result<usize, String> {
    state.backup_db(client_id, "bulk-delete")?;
    state.open_db(client_id)?.delete_period_entries(&from, &to, &sources, include_confirmed)
}

/// 仕訳を確定する(確定済みはICSへの出力対象になり、修正・削除できなくなる)
#[tauri::command]
async fn confirm_entries(state: State<'_, AppState>, client_id: i64, ids: Vec<i64>) -> Result<usize, String> {
    state.open_db(client_id)?.confirm_entries(&ids).map_err(|e| e.to_string())
}

#[tauri::command]
async fn unconfirm_entry(state: State<'_, AppState>, client_id: i64, id: i64) -> Result<(), String> {
    let db = state.open_db(client_id)?;
    db.check_entry_unlocked(id)?;
    db.unconfirm_entry(id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn mark_reviewed(state: State<'_, AppState>, client_id: i64, id: i64) -> Result<(), String> {
    state.open_db(client_id)?.mark_reviewed(id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn trial_balance(
    state: State<'_, AppState>,
    client_id: i64,
    fy_start: String,
    from: String,
    to: String,
    tax_view: String,
) -> Result<TrialBalance, String> {
    let fem = state.fiscal_end_month(client_id)?;
    state
        .open_db(client_id)?
        .trial_balance(&fy_start, &from, &to, fem, TaxView::parse(&tax_view))
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn general_ledger(
    state: State<'_, AppState>,
    client_id: i64,
    account_id: i64,
    sub_id: Option<i64>,
    fy_start: String,
    from: String,
    to: String,
    tax_view: String,
) -> Result<db::Ledger, String> {
    let fem = state.fiscal_end_month(client_id)?;
    state
        .open_db(client_id)?
        .ledger(account_id, sub_id, &fy_start, &from, &to, fem, TaxView::parse(&tax_view))
        .map_err(|e| e.to_string())
}

/// すべての科目の元帳(動きのある科目だけ)
#[tauri::command]
async fn general_ledger_all(
    state: State<'_, AppState>,
    client_id: i64,
    fy_start: String,
    from: String,
    to: String,
    tax_view: String,
) -> Result<Vec<db::Ledger>, String> {
    let fem = state.fiscal_end_month(client_id)?;
    state
        .open_db(client_id)?
        .ledgers_all(&fy_start, &from, &to, fem, TaxView::parse(&tax_view))
        .map_err(|e| e.to_string())
}

// ---------- 消費税の設定 ----------

#[tauri::command]
async fn get_tax_settings(state: State<'_, AppState>, client_id: i64) -> Result<Vec<TaxSetting>, String> {
    state.open_db(client_id)?.tax_settings().map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_tax_setting(state: State<'_, AppState>, client_id: i64, setting: TaxSetting) -> Result<(), String> {
    state.open_db(client_id)?.save_tax_setting(setting)
}

#[tauri::command]
async fn delete_tax_setting(state: State<'_, AppState>, client_id: i64, fiscal_year: i64) -> Result<(), String> {
    state
        .open_db(client_id)?
        .delete_tax_setting(fiscal_year)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn period_totals(
    state: State<'_, AppState>,
    client_id: i64,
    from: String,
    to: String,
) -> Result<PeriodTotals, String> {
    let fem = state.fiscal_end_month(client_id)?;
    state.open_db(client_id)?.period_totals(&from, &to, fem).map_err(|e| e.to_string())
}

#[tauri::command]
async fn monthly_summary(
    state: State<'_, AppState>,
    client_id: i64,
    from: String,
    to: String,
) -> Result<Vec<MonthRow>, String> {
    let fem = state.fiscal_end_month(client_id)?;
    state.open_db(client_id)?.monthly(&from, &to, fem).map_err(|e| e.to_string())
}

// ---------- 証憑 ----------

#[tauri::command]
async fn list_evidences(state: State<'_, AppState>, client_id: i64) -> Result<Vec<Evidence>, String> {
    state.open_db(client_id)?.evidences().map_err(|e| e.to_string())
}

/// 証憑を、もう一度処理する(この証憑から作った未確定の仕訳を消して、処理待ちに戻す)。消した仕訳の数を返す
#[tauri::command]
async fn reprocess_evidence(state: State<'_, AppState>, client_id: i64, id: i64) -> Result<usize, String> {
    state.open_db(client_id)?.reprocess_evidence(id).map_err(|e| e.to_string())
}

#[tauri::command]
async fn retry_evidence(state: State<'_, AppState>, client_id: i64, id: i64) -> Result<(), String> {
    state.open_db(client_id)?.retry_evidence(id).map_err(|e| e.to_string())
}

#[derive(Serialize)]
struct EvidenceFile {
    file_name: String,
    mime: String,
    data: String,
}

/// 確認画面で表示するために証憑ファイルを読み出す(base64)
#[tauri::command]
async fn read_evidence(state: State<'_, AppState>, client_id: i64, evidence_id: i64) -> Result<EvidenceFile, String> {
    use base64::Engine;
    let path = state
        .open_db(client_id)?
        .evidence_path(evidence_id)
        .map_err(|e| e.to_string())?
        .ok_or("証憑が見つかりません")?;
    let bytes = std::fs::read(&path).map_err(|e| format!("証憑ファイルを読み込めません({path}): {e}"))?;
    let ext = std::path::Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let mime = match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    };
    Ok(EvidenceFile {
        file_name: std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        mime: mime.to_string(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

// ---------- ICS連携 ----------

#[tauri::command]
async fn ics_info(state: State<'_, AppState>, client_id: i64) -> Result<ics::IcsInfo, String> {
    state.open_db(client_id)?.ics_info().map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_ics_meta(
    state: State<'_, AppState>,
    client_id: i64,
    company_code: String,
    company_name: String,
) -> Result<(), String> {
    state.open_db(client_id)?.save_ics_meta(&company_code, &company_name)
}

#[tauri::command]
async fn set_ics_map(
    state: State<'_, AppState>,
    client_id: i64,
    account_id: i64,
    ics_code: Option<i64>,
) -> Result<(), String> {
    state.open_db(client_id)?.set_ics_map(account_id, ics_code)
}

#[tauri::command]
async fn set_sub_ics_branch(
    state: State<'_, AppState>,
    client_id: i64,
    sub_id: i64,
    branch: Option<i64>,
) -> Result<(), String> {
    state.open_db(client_id)?.set_sub_ics_branch(sub_id, branch)
}

/// ICSの「科目名称一覧」CSVを取り込む
#[tauri::command]
async fn import_ics_accounts(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
) -> Result<ics::AccountImportResult, String> {
    let text = std::fs::read(&path).map(|b| ics::decode_text(&b)).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    let list = ics::parse_ics_accounts(&text);
    if list.is_empty() {
        return Err("科目を読み取れませんでした。ICSの「科目名称一覧」CSVを選んでください".into());
    }
    state.open_db(client_id)?.import_ics_accounts(&list)
}

/// ICSの仕訳CSVから枝番(補助科目)を取り込む
#[tauri::command]
async fn import_ics_branches(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
) -> Result<ics::BranchImportResult, String> {
    let text = std::fs::read(&path).map(|b| ics::decode_text(&b)).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    let list = ics::parse_ics_branches(&text);
    if list.is_empty() {
        return Err("枝番を読み取れませんでした。ICSの仕訳CSV(借方枝番・貸方枝番の列があるもの)を選んでください".into());
    }
    state.open_db(client_id)?.import_ics_branches(&list)
}

/// Claudeなどで作った仕訳(JSON)を取り込む
#[tauri::command]
async fn import_entries_file(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
) -> Result<ics::ImportResult, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    let text = std::fs::read(&path).map(|b| ics::decode_text(&b)).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    ics::import_entries(&state.open_db(client_id)?, &client, &text)
}

/// ICSの仕訳CSV(進行期のデータ)の内容確認
#[tauri::command]
async fn ics_journal_preview(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    until: Option<String>,
) -> Result<ics::journal::JournalPreview, String> {
    let text = std::fs::read(&path).map(|b| ics::decode_text(&b)).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    ics::journal::preview(&state.open_db(client_id)?, &text, until.as_deref())
}

#[derive(serde::Deserialize)]
struct NewIcsAccountArg {
    code: i64,
    name: String,
    template_id: i64,
}

/// ICSにだけある科目を、この顧問先の勘定科目として追加する
#[tauri::command]
async fn add_ics_accounts(
    state: State<'_, AppState>,
    client_id: i64,
    items: Vec<NewIcsAccountArg>,
) -> Result<usize, String> {
    let items: Vec<ics::journal::NewIcsAccount> = items
        .into_iter()
        .map(|i| ics::journal::NewIcsAccount { code: i.code, name: i.name, template_id: i.template_id })
        .collect();
    state.open_db(client_id)?.add_ics_accounts(&items)
}

/// ICSの仕訳CSVを取り込む(確定済みの仕訳になり、ICSへは出力されない)
#[tauri::command]
async fn import_ics_journal(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    replace: bool,
    until: Option<String>,
) -> Result<ics::journal::JournalImportResult, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    let text = std::fs::read(&path).map(|b| ics::decode_text(&b)).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    if replace {
        state.backup_db(client_id, "ics-journal")?;
    }
    ics::journal::import_journal(&state.open_db(client_id)?, &client, &text, replace, until.as_deref())
}

/// 前期のICSの仕訳CSVを、前期比較用に取り込む(仕訳には入れない。損益科目を月ごとに集計して保存する)
#[tauri::command]
async fn import_ics_prior(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
) -> Result<ics::journal::PriorImportResult, String> {
    let text = std::fs::read(&path).map(|b| ics::decode_text(&b)).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    ics::journal::import_prior(&state.open_db(client_id)?, &text)
}

#[tauri::command]
async fn prior_year_status(state: State<'_, AppState>, client_id: i64) -> Result<ics::journal::PriorStatus, String> {
    state.open_db(client_id)?.prior_status().map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_prior_year(state: State<'_, AppState>, client_id: i64) -> Result<usize, String> {
    state.open_db(client_id)?.clear_prior().map_err(|e| e.to_string())
}

/// 今期の期間に対応する前期(1年前)の損益
#[tauri::command]
async fn prior_year_trial_balance(
    state: State<'_, AppState>,
    client_id: i64,
    fy_start: String,
    from: String,
    to: String,
    tax_view: String,
) -> Result<TrialBalance, String> {
    use ics::journal::year_ago;
    let fem = state.fiscal_end_month(client_id)?;
    let db = state.open_db(client_id)?;
    let (pfy, pf, pt) = (year_ago(&fy_start), year_ago(&from), year_ago(&to));
    // 前期の仕訳が入っていれば、それで集計する(今期と同じ税の表示・補助科目つき)。なければ、前期比較用に取り込んだ月別の集計を使う
    // どちらも、事業年度の初めから期間の末日までの累計(今期の「期間残高」と同じ範囲)
    if db.has_entries_between(&pf, &pt).map_err(|e| e.to_string())? {
        db.trial_balance(&pfy, &pf, &pt, fem, TaxView::parse(&tax_view)).map_err(|e| e.to_string())
    } else {
        db.prior_trial_balance(&fy_start, &to).map_err(|e| e.to_string())
    }
}

/// 前期の月別の収益・費用(月は今期の年に直して返す)
#[tauri::command]
async fn prior_year_monthly(
    state: State<'_, AppState>,
    client_id: i64,
    from: String,
    to: String,
) -> Result<Vec<MonthRow>, String> {
    use ics::journal::{shift_month, year_ago};
    let fem = state.fiscal_end_month(client_id)?;
    let db = state.open_db(client_id)?;
    let (pf, pt) = (year_ago(&from), year_ago(&to));
    if db.has_entries_between(&pf, &pt).map_err(|e| e.to_string())? {
        let rows = db.monthly(&pf, &pt, fem).map_err(|e| e.to_string())?;
        return Ok(rows.into_iter().map(|m| MonthRow { month: shift_month(&m.month, 1), ..m }).collect());
    }
    db.prior_monthly(&from, &to).map_err(|e| e.to_string())
}

/// 開始残高(ICSの試算表の貸借対照表)の内容確認
#[tauri::command]
async fn ics_opening_preview(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    use_previous: bool,
) -> Result<ics::opening::OpeningPreview, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    let text = std::fs::read(&path).map(|b| ics::decode_text(&b)).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    ics::opening::preview(&state.open_db(client_id)?, &client, &text, use_previous)
}

/// 開始残高を取り込む(会計期間の開始日の前日付けの1本の仕訳。確定済み・ICSへは出力しない)
/// MFの仕訳(仕訳帳のエクスポートCSV)を取り込む前に、内容(件数・作る科目など)を確認する
#[tauri::command]
async fn mf_journal_preview(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    until: Option<String>,
) -> Result<mf_journal::Preview, String> {
    mf_journal::preview_file(&state.open_db(client_id)?, &path, until.as_deref())
}

/// MFの仕訳(仕訳帳のエクスポートCSV)を取り込む(確定済み。前回の取込分は置き換える)
#[tauri::command]
async fn import_mf_journal(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    until: Option<String>,
) -> Result<mf_journal::ImportResult, String> {
    state.backup_db(client_id, "mf-journal")?;
    mf_journal::import_file(&state.open_db(client_id)?, &path, until.as_deref())
}

/// 証憑から作った仕訳を、MFの仕訳(正解)と照合する(一致率と、違いの一覧)
#[tauri::command]
async fn evaluate_evidence_run(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    from: String,
    to: String,
) -> Result<evaluate::EvalReport, String> {
    evaluate::evaluate_file(&state.open_db(client_id)?, &path, &from, &to)
}

/// この顧問先に固有の処理ルール(証憑から仕訳を作るときに、Claudeへ渡す文章)
#[tauri::command]
async fn get_client_rules(state: State<'_, AppState>, client_id: i64) -> Result<String, String> {
    state.open_db(client_id)?.client_rules().map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_client_rules(state: State<'_, AppState>, client_id: i64, rules: String) -> Result<(), String> {
    state.open_db(client_id)?.save_client_rules(rules.trim()).map_err(|e| e.to_string())
}

/// MFの開始残高CSVを取り込む前に、内容(作る科目・補助科目の数、貸借の合計)を確認する
#[tauri::command]
async fn mf_opening_preview(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
) -> Result<mf_opening::Preview, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    mf_opening::preview_file(&state.open_db(client_id)?, &client, &path)
}

/// MFの開始残高CSVを取り込む(Lumoraにない科目・補助科目を作り、開始残高を置き換える)
#[tauri::command]
async fn import_mf_opening(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
) -> Result<ics::opening::OpeningImportResult, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    state.backup_db(client_id, "opening")?;
    mf_opening::import_file(&state.open_db(client_id)?, &client, &path)
}

/// 画面で入力した開始残高(前期繰越)を保存する(すでにある開始残高は置き換える)
#[tauri::command]
async fn save_opening(
    state: State<'_, AppState>,
    client_id: i64,
    lines: Vec<ics::opening::OpeningInput>,
) -> Result<ics::opening::OpeningImportResult, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    state.backup_db(client_id, "opening")?;
    ics::opening::save(&state.open_db(client_id)?, &client, &lines)
}

#[tauri::command]
async fn import_ics_opening(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    use_previous: bool,
    replace: bool,
) -> Result<ics::opening::OpeningImportResult, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    let text = std::fs::read(&path).map(|b| ics::decode_text(&b)).map_err(|e| format!("ファイルを読み込めません: {e}"))?;
    if replace {
        state.backup_db(client_id, "opening")?;
    }
    ics::opening::import(&state.open_db(client_id)?, &client, &text, use_previous, replace)
}

/// 決算書(貸借対照表・損益計算書・販売費及び一般管理費の内訳)
#[tauri::command]
async fn financial_statements(
    state: State<'_, AppState>,
    client_id: i64,
    from: String,
    to: String,
    tax_view: String,
) -> Result<statements::Statements, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    statements::build_for(
        &state.open_db(client_id)?, &from, &to, client.fiscal_end_month,
        db::TaxView::parse(&tax_view), client.kind == "個人",
    )
}

/// 確定済みの仕訳をマネーフォワード クラウド会計の仕訳インポートCSV(Shift-JIS)として書き出す
#[tauri::command]
async fn export_mf(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    from: String,
    to: String,
) -> Result<ics::ExportResult, String> {
    let (bytes, result) = mf::build_export(&state.open_db(client_id)?, &from, &to)?;
    std::fs::write(&path, bytes).map_err(|e| format!("ファイルを書き込めません: {e}"))?;
    Ok(result)
}

/// 画面の表(試算表など)をCSVとして保存する(Excelで開けるよう、UTF-8のBOM付きで書き出す)
#[tauri::command]
async fn save_text_file(path: String, content: String) -> Result<(), String> {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(content.as_bytes());
    std::fs::write(&path, bytes).map_err(|e| format!("ファイルを書き込めません: {e}"))
}

/// 確定済みの仕訳をICSの仕訳インポートCSV(db仕訳形式・Shift-JIS)として書き出す
#[tauri::command]
async fn export_ics(
    state: State<'_, AppState>,
    client_id: i64,
    path: String,
    from: String,
    to: String,
) -> Result<ics::ExportResult, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    let (bytes, result) = ics::build_export(&state.open_db(client_id)?, &client, &from, &to)?;
    std::fs::write(&path, bytes).map_err(|e| format!("ファイルを書き込めません: {e}"))?;
    Ok(result)
}

#[derive(Serialize)]
struct StorageStatus {
    dir: String,
    /// 振り分け不能に残っているページ数
    unsorted: usize,
    last: Option<intake::IntakeSummary>,
}

#[tauri::command]
async fn storage_status(state: State<'_, AppState>) -> Result<StorageStatus, String> {
    let dir = state.storage_dir();
    Ok(StorageStatus {
        unsorted: dir.as_deref().map(intake::unsorted_count).unwrap_or(0),
        dir: dir.map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
        last: state.last_intake.lock().unwrap().clone(),
    })
}

#[tauri::command]
async fn save_storage_dir(state: State<'_, AppState>, dir: String) -> Result<(), String> {
    let dir = dir.trim();
    if !dir.is_empty() && !std::path::Path::new(dir).is_dir() {
        return Err("フォルダが見つかりません".into());
    }
    state.registry.lock().unwrap().set_setting("storage_dir", dir)
}

/// LumoraStorage の資料を、今すぐ顧問先ごとに振り分ける(証憑の仕訳化はしない)
#[tauri::command]
async fn intake_now(app: AppHandle) -> Result<intake::IntakeSummary, String> {
    let state = app.state::<AppState>();
    let _guard = state.cycle_lock.lock().await;
    let dir = state.storage_dir().ok_or("LumoraStorageのフォルダが未設定です")?;
    let clients = state.registry.lock().unwrap().list().map_err(|e| e.to_string())?;
    let sum = tokio::task::spawn_blocking(move || intake::run(&dir, &clients)).await.map_err(|e| e.to_string())?;
    *state.last_intake.lock().unwrap() = Some(sum.clone());
    let _ = app.emit("evidence-updated", ());
    Ok(sum)
}

// ---------- 年度繰越・期の締め ----------

#[tauri::command]
async fn carry_preview(state: State<'_, AppState>, client_id: i64) -> Result<carry::CarryPreview, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    carry::preview(&state.open_db(client_id)?, &client)
}

/// 年度繰越: 次の期の開始残高を作り、この期を締めて、会計期間を次の期に進める
#[tauri::command]
async fn carry_forward(state: State<'_, AppState>, client_id: i64) -> Result<carry::CarryPreview, String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    state.backup_db(client_id, "carry")?;
    let p = carry::run(&state.open_db(client_id)?, &client)?;
    state.registry.lock().unwrap().update(
        client_id,
        &registry::NewClient {
            name: client.name,
            kind: client.kind,
            fiscal_end_month: client.fiscal_end_month,
            evidence_dir: client.evidence_dir,
            client_code: client.client_code,
            software: client.software,
            period_from: p.new_from.clone(),
            period_to: p.new_to.clone(),
        },
    )?;
    Ok(p)
}

/// 直近の年度繰越を取り消す(次の期の開始残高を消し、締めを戻し、会計期間を戻す)
#[tauri::command]
async fn undo_carry(state: State<'_, AppState>, client_id: i64) -> Result<(String, String), String> {
    let client = state.registry.lock().unwrap().get(client_id)?;
    state.backup_db(client_id, "undo-carry")?;
    let (from, to) = carry::undo(&state.open_db(client_id)?)?;
    state.registry.lock().unwrap().update(
        client_id,
        &registry::NewClient {
            name: client.name,
            kind: client.kind,
            fiscal_end_month: client.fiscal_end_month,
            evidence_dir: client.evidence_dir,
            client_code: client.client_code,
            software: client.software,
            period_from: from.clone(),
            period_to: to.clone(),
        },
    )?;
    Ok((from, to))
}

/// 締めた日付(この日付までの仕訳は変更できない)。締めていなければ None
#[tauri::command]
async fn period_lock(state: State<'_, AppState>, client_id: i64) -> Result<Option<String>, String> {
    state.open_db(client_id)?.locked_through().map_err(|e| e.to_string())
}

#[tauri::command]
async fn unlock_period(state: State<'_, AppState>, client_id: i64) -> Result<(), String> {
    state.open_db(client_id)?.set_locked_through(None).map_err(|e| e.to_string())
}

/// 顧問先を一覧から外す。データ(仕訳のDB)と証憑のファイルは消さずに残す
#[tauri::command]
async fn delete_client(state: State<'_, AppState>, id: i64) -> Result<String, String> {
    let c = state.registry.lock().unwrap().get(id)?;
    state.registry.lock().unwrap().delete(id)?;
    Ok(format!(
        "「{}」を一覧から外しました。仕訳のデータは {} に、証憑は {} に、そのまま残っています",
        c.name,
        state.client_db_path(id).parent().map(|p| p.display().to_string()).unwrap_or_default(),
        c.evidence_dir
    ))
}

/// 次の巡回を待たずに今すぐフォルダを確認して処理する
#[tauri::command]
async fn scan_now(app: AppHandle) -> Result<(), String> {
    processor::run_cycle(&app, true).await
}

// ---------- ダッシュボード ----------

#[derive(Serialize)]
struct ClientOverview {
    client: Client,
    evidence: EvidenceCounts,
    needs_review: i64,
    /// 未確定の仕訳(確認待ち)の件数
    unconfirmed: i64,
    month: PeriodTotals,
    error: Option<String>,
}

#[tauri::command]
async fn dashboard_overview(
    state: State<'_, AppState>,
    month_from: String,
    month_to: String,
) -> Result<Vec<ClientOverview>, String> {
    let clients = state.registry.lock().unwrap().list().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for client in clients {
        let built = (|| -> Result<(EvidenceCounts, i64, i64, PeriodTotals), String> {
            let db = state.open_db(client.id)?;
            Ok((
                db.evidence_counts().map_err(|e| e.to_string())?,
                db.needs_review_count().map_err(|e| e.to_string())?,
                db.unconfirmed_count().map_err(|e| e.to_string())?,
                db.period_totals(&month_from, &month_to, client.fiscal_end_month).map_err(|e| e.to_string())?,
            ))
        })();
        match built {
            Ok((evidence, needs_review, unconfirmed, month)) => {
                out.push(ClientOverview { client, evidence, needs_review, unconfirmed, month, error: None })
            }
            Err(e) => out.push(ClientOverview {
                client,
                evidence: EvidenceCounts::default(),
                needs_review: 0,
                unconfirmed: 0,
                month: PeriodTotals::default(),
                error: Some(e),
            }),
        }
    }
    Ok(out)
}

#[derive(Serialize)]
struct ProcessorStatus {
    has_api_key: bool,
    model: String,
    /// "claude" または "local"
    provider: String,
    local_model: String,
    last_error: Option<String>,
    /// 自動処理(巡回して証憑を仕訳にする)をするか
    auto_process: bool,
}

#[tauri::command]
async fn processor_status(state: State<'_, AppState>) -> Result<ProcessorStatus, String> {
    Ok(ProcessorStatus {
        has_api_key: processor::get_api_key().is_some(),
        model: state.model(),
        provider: state.provider(),
        local_model: state.local_model(),
        last_error: state.last_error.lock().unwrap().clone(),
        auto_process: state.auto_process(),
    })
}

#[tauri::command]
async fn save_model(state: State<'_, AppState>, model: String) -> Result<(), String> {
    if model.trim().is_empty() {
        return Err("モデル名を入力してください".into());
    }
    state.registry.lock().unwrap().set_setting("model", model.trim())
}

/// 使用するAIを切り替える(Claude API ⇔ ローカルのOllama)
#[tauri::command]
async fn save_provider(state: State<'_, AppState>, provider: String, local_model: String) -> Result<(), String> {
    let provider = match provider.as_str() {
        "claude" | "local" => provider,
        _ => return Err("使用するAIの指定が不正です".into()),
    };
    if provider == "local" && local_model.trim().is_empty() {
        return Err("ローカルのモデル名を入力してください".into());
    }
    {
        let reg = state.registry.lock().unwrap();
        reg.set_setting("provider", &provider)?;
        if !local_model.trim().is_empty() {
            reg.set_setting("local_model", local_model.trim())?;
        }
    }
    // 切り替えたら、前のAIでの停止理由は消す(次の巡回で改めて判定する)
    *state.last_error.lock().unwrap() = None;
    Ok(())
}

/// 自動処理(10秒ごとに証憑を仕訳にする)の入り・切り。切っても、証憑の登録と振り分けは続く(AIの処理だけ止まる)
#[tauri::command]
async fn set_auto_process(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    state.registry.lock().unwrap().set_setting("auto_process", if enabled { "on" } else { "off" })
}

// ---------- バックアップ ----------

#[tauri::command]
async fn list_backups(state: State<'_, AppState>, client_id: i64) -> Result<Vec<backup::BackupInfo>, String> {
    Ok(backup::list(&backup::dir_of(&state.client_db_path(client_id))))
}

#[tauri::command]
async fn backup_now(state: State<'_, AppState>, client_id: i64) -> Result<(), String> {
    state.backup_db(client_id, "manual")
}

/// バックアップから戻す。戻す前の状態も、バックアップとして残す
#[tauri::command]
async fn restore_backup(state: State<'_, AppState>, client_id: i64, file: String) -> Result<(), String> {
    if !backup::valid_name(&file) {
        return Err("バックアップのファイル名が正しくありません".into());
    }
    let db_path = state.client_db_path(client_id);
    let src = backup::dir_of(&db_path).join(&file);
    if !src.is_file() {
        return Err("バックアップが見つかりません".into());
    }
    // 自動処理と重ならないようにする
    let _guard = state.cycle_lock.lock().await;
    state.backup_db(client_id, "restore")?;
    for ext in ["-wal", "-shm"] {
        let mut side = db_path.clone().into_os_string();
        side.push(ext);
        let _ = std::fs::remove_file(PathBuf::from(side));
    }
    std::fs::copy(&src, &db_path).map_err(|e| format!("復元に失敗しました: {e}"))?;
    Ok(())
}

#[tauri::command]
async fn save_api_key(key: String) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("APIキーを入力してください".into());
    }
    processor::save_api_key(&key)
}

// ---------- Claudeに相談 ----------

#[tauri::command]
async fn ask_claude(
    state: State<'_, AppState>,
    client_id: i64,
    question: String,
) -> Result<String, String> {
    let use_local = state.provider() == "local";
    let api_key = if use_local {
        String::new()
    } else {
        processor::get_api_key().ok_or_else(|| "APIキーが未設定です。「設定」から登録してください".to_string())?
    };
    let client = state.registry.lock().unwrap().get(client_id)?;
    let model = state.model();
    let context = {
        let db = state.open_db(client_id)?;
        let side = |e: &db::Entry, side: &str| {
            e.lines
                .iter()
                .filter(|l| l.side == side)
                .map(|l| {
                    let name = match &l.sub {
                        Some(s) => format!("{}/{s}", l.account),
                        None => l.account.clone(),
                    };
                    if e.lines.len() > 2 { format!("{name}({}円)", l.amount) } else { name }
                })
                .collect::<Vec<_>>()
                .join("、")
        };
        db.entries()
            .map_err(|e| e.to_string())?
            .iter()
            .take(100)
            .map(|e| {
                format!(
                    "{} {} 借方:{} 貸方:{} {}円{}",
                    e.date,
                    e.description,
                    side(e, "debit"),
                    side(e, "credit"),
                    e.amount,
                    if e.needs_review { " [要確認]" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let system = format!(
        "あなたは日本の会計・税務に詳しいアシスタントです。顧問先「{}」の仕訳データに基づいて、簡潔に日本語で回答してください。",
        client.name
    );
    let user = format!("【仕訳データ(新しい順・最大100件)】\n{}\n\n【質問】\n{}", context, question);
    if use_local {
        return local_llm::chat(&state.local_model(), &system, &user).await;
    }
    let body = json!({
        "model": model,
        "max_tokens": 1024,
        "system": system,
        "messages": [{ "role": "user", "content": user }]
    });
    let res = reqwest::Client::new()
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status();
    let v: Value = res.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("APIエラー({}): {}", status, v["error"]["message"].as_str().unwrap_or("")));
    }
    Ok(v["content"][0]["text"].as_str().unwrap_or("").to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(data_dir.join("clients"))?;
            let registry = Registry::open(&data_dir.join("registry.sqlite3"))?;
            app.manage(AppState {
                data_dir,
                registry: Mutex::new(registry),
                cycle_lock: tokio::sync::Mutex::new(()),
                last_error: Mutex::new(None),
                last_intake: Mutex::new(None),
            });

            // バックグラウンドで証憑フォルダを巡回して自動仕訳する
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    if let Err(e) = processor::run_cycle(&handle, false).await {
                        eprintln!("証憑処理エラー: {e}");
                    }
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_clients,
            add_client,
            update_client,
            list_accounts,
            list_sub_accounts,
            add_sub_account,
            add_account,
            update_account,
            delete_account,
            update_sub_account,
            delete_sub_account,
            list_entries,
            add_entry,
            update_entry,
            delete_entry,
            count_period_entries,
            delete_period_entries,
            mark_reviewed,
            confirm_entries,
            unconfirm_entry,
            read_evidence,
            ics_info,
            save_ics_meta,
            set_ics_map,
            set_sub_ics_branch,
            import_ics_accounts,
            import_ics_branches,
            import_entries_file,
            export_ics,
            export_mf,
            save_text_file,
            financial_statements,
            ics_journal_preview,
            add_ics_accounts,
            import_ics_journal,
            import_ics_prior,
            prior_year_status,
            clear_prior_year,
            prior_year_trial_balance,
            prior_year_monthly,
            ics_opening_preview,
            import_ics_opening,
            save_opening,
            evaluate_evidence_run,
            get_client_rules,
            save_client_rules,
            mf_journal_preview,
            import_mf_journal,
            mf_opening_preview,
            import_mf_opening,
            trial_balance,
            general_ledger,
            general_ledger_all,
            get_tax_settings,
            save_tax_setting,
            delete_tax_setting,
            period_totals,
            monthly_summary,
            list_evidences,
            retry_evidence,
            reprocess_evidence,
            scan_now,
            dashboard_overview,
            processor_status,
            save_api_key,
            set_auto_process,
            list_backups,
            backup_now,
            restore_backup,
            save_model,
            save_provider,
            delete_client,
            carry_preview,
            carry_forward,
            undo_carry,
            period_lock,
            unlock_period,
            storage_status,
            save_storage_dir,
            intake_now,
            ask_claude
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
