import { invoke } from "@tauri-apps/api/core";

export type ClientKind = "法人" | "個人";
export type Software = "" | "mf" | "ics" | "none";

export type Client = {
  id: number;
  name: string;
  kind: ClientKind;
  fiscal_end_month: number;
  evidence_dir: string;
  /** 顧問先ID(資料の表紙のQRコードの番号)。空なら振り分けの対象外 */
  client_code: string;
  /** 使っている会計ソフト。空は未設定 */
  software: Software;
  /** 仕訳を入力できる期間(会計期間)。空なら制限なし */
  period_from: string;
  period_to: string;
};
export type NewClient = Omit<Client, "id">;

export type IntakeSummary = {
  files: number;
  pages: number;
  per_client: [string, number][];
  unsorted_pages: number;
  notes: string[];
};
export type CarryPreview = {
  new_from: string;
  new_to: string;
  profit: number;
  lines: number;
  equity_account: string;
  opening_exists: boolean;
  unconfirmed: number;
  warnings: string[];
};
export type StorageStatus = { dir: string; unsorted: number; last: IntakeSummary | null };

/** 消費税の税区分 */
export type TaxCode =
  | "taxable_sale"
  | "taxable_purchase"
  | "sale_return"
  | "purchase_return"
  | "nontax_sale"
  | "nontax_purchase"
  | "out_of_scope";
export type InvoiceStatus = "registered" | "unregistered";

/** 顧問先の消費税の取扱い(事業年度ごと。設定のない年度は直前の設定を引き継ぐ) */
export type TaxSetting = {
  /** 事業年度の終了日の属する年 */
  fiscal_year: number;
  status: "exempt" | "taxable";
  method: "inclusive" | "exclusive";
  calc: "none" | "standard" | "simplified" | "special20" | "special30";
  simplified_category: number;
  invoice_registered: boolean;
  registration_number: string;
  small_amount_rule: boolean;
};
export type TaxView = "settings" | "inclusive" | "exclusive";

export type Account = {
  id: number;
  name: string;
  report: "貸借対照表" | "損益計算書";
  category: string;
  statement_item: string;
  tax_class: string;
  /** 検索キー(入力のときの呼び出しコード) */
  search_key: string;
  /** 使用する(オフだと、入力の選択肢とAIの候補から外れる) */
  enabled: boolean;
  /** 課税仕入れのときの、仕入先のインボイスの既定値: ""(指定なし) / registered / unregistered(未登録=免税事業者など) */
  default_invoice: "" | InvoiceStatus;
  /** 税区分の既定値(freeeの税区分から換算) */
  default_tax_code: TaxCode;
  default_tax_rate: number;
};
export type SubAccount = { id: number; account_id: number; name: string; search_key: string; default_invoice: "" | InvoiceStatus; /** ICSの枝番 */ ics_branch: number | null };

export type Side = "debit" | "credit";

/** 仕訳の1行(借方または貸方の1科目)。消費税は行ごとに持つ */
export type EntryLine = {
  id: number;
  side: Side;
  account_id: number;
  account: string;
  sub_id: number | null;
  sub: string | null;
  /** 税込金額 */
  amount: number;
  tax_code: TaxCode;
  tax_rate: number;
  tax_amount: number;
  invoice_status: InvoiceStatus | null;
};

/** 仕訳(複合仕訳に対応: 借方・貸方それぞれ1行以上、借方合計=貸方合計) */
export type Entry = {
  id: number;
  date: string;
  description: string;
  /** 借方合計 */
  amount: number;
  /** manual=手入力 / evidence=証憑から / ics=ICSから取込(ICSへは出力しない) / mf=MFから取込(MFへは出力しない) */
  source: "manual" | "evidence" | "ics" | "ics_opening" | "mf";
  evidence_id: number | null;
  needs_review: boolean;
  confidence: number | null;
  note: string | null;
  /** 確定済み(修正・削除不可。ICSへの出力対象) */
  confirmed: boolean;
  /** 決算整理仕訳(ICSへは決修として出力) */
  closing: boolean;
  lines: EntryLine[];
};
export type NewLine = {
  side: Side;
  account_id: number;
  sub_id: number | null;
  amount: number;
  tax_code: TaxCode;
  tax_rate: number;
  /** 省略すると税込金額と税率から計算 */
  tax_amount?: number | null;
  invoice_status?: InvoiceStatus | null;
};
export type NewEntry = {
  date: string;
  description: string;
  lines: NewLine[];
};

export type Evidence = {
  id: number;
  path: string;
  file_name: string;
  status: "pending" | "processing" | "done" | "error" | "duplicate" | "skipped";
  error: string | null;
  entry_id: number | null;
  created_at: string;
  processed_at: string | null;
};

export type EvidenceCounts = { pending: number; error: number; done: number; duplicate: number };
export type PeriodTotals = { revenue: number; expense: number };
export type MonthRow = { month: string; revenue: number; expense: number };
/** 残高試算表の元データ(勘定科目×補助科目)。sub_id が null は補助科目なしの取引 */
export type TbRow = {
  account_id: number;
  name: string;
  report: "貸借対照表" | "損益計算書";
  category: string;
  sort_order: number;
  sub_id: number | null;
  sub_name: string | null;
  pre_dr: number;
  pre_cr: number;
  dr: number;
  cr: number;
};
export type LedgerRow = {
  entry_id: number;
  date: string;
  description: string;
  counter: string;
  counter_sub: string | null;
  tax_code: string;
  tax_rate: number;
  counter_tax_code: string;
  counter_tax_rate: number;
  sub_id: number | null;
  sub_name: string | null;
  dr: number;
  cr: number;
};
export type LedgerData = {
  account_id: number;
  name: string;
  report: "貸借対照表" | "損益計算書";
  category: string;
  pre_dr: number;
  pre_cr: number;
  rows: LedgerRow[];
};
export type TrialBalanceData = {
  rows: TbRow[];
  prior_profit: number;
  ytd_pre_profit: number;
  period_profit: number;
  /** 集計に使った金額の基準 */
  basis: "inclusive" | "exclusive";
};
export type ClientOverview = {
  client: Client;
  evidence: EvidenceCounts;
  needs_review: number;
  /** 未確定の仕訳(確認待ち)の件数 */
  unconfirmed: number;
  month: PeriodTotals;
  error: string | null;
};

export type EvidenceFile = { file_name: string; mime: string; data: string };
export type IcsAccount = { code: number; name: string };
export type IcsInfo = {
  company_code: string;
  company_name: string;
  accounts: IcsAccount[];
  map: { account_id: number; ics_code: number }[];
};
export type AccountImportResult = { accounts: number; auto_mapped: number };
export type BranchImportResult = { linked: number; created: number; skipped: string[] };
export type ImportResult = { imported: number; skipped: number; errors: string[] };
export type MissingAccount = { code: number; name: string; uses: number; template_id: number | null; hint?: string };
export type JournalPreview = {
  rows: number;
  entries: number;
  date_from: string;
  date_to: string;
  missing: MissingAccount[];
  existing_ics: number;
  parse_errors: string[];
};
export type JournalImportResult = { imported: number; replaced: number; errors: string[] };
export type OpeningPreview = {
  date: string;
  lines: { account: string; sub: string | null; side: Side; amount: number }[];
  debit_total: number;
  credit_total: number;
  missing: MissingAccount[];
  existing: boolean;
};
/** 証憑から作った仕訳と、MFの仕訳(正解)との照合 */
export type EvalAccountDiff = {
  account: string;
  answer_debit: number;
  answer_credit: number;
  produced_debit: number;
  produced_credit: number;
};
export type EvalReport = {
  from: string;
  to: string;
  answer_entries: number;
  produced_entries: number;
  answer_lines: number;
  produced_lines: number;
  matched_strict: number;
  matched_loose: number;
  tax_mismatches: number;
  exact_entries: number;
  missing: string[];
  extra: string[];
  account_diffs: EvalAccountDiff[];
  touched_entries: number;
  touched_lines: number;
  touched_matched: number;
  touched_missing: string[];
  new_entries: string[];
};
/** MFの仕訳(仕訳帳のエクスポート)を取り込む前の確認 */
export type MfJournalPreview = {
  entries: number;
  rows: number;
  skipped_opening_rows: number;
  date_from: string;
  date_to: string;
  new_accounts: string[];
  renamed_accounts: string[];
  new_subs: number;
  unknown_tax: string[];
  existing: number;
  warnings: string[];
};
export type MfJournalResult = {
  entries: number;
  rows: number;
  replaced: number;
  created_accounts: number;
  renamed_accounts: number;
  created_subs: number;
  skipped: number;
  skipped_reasons: string[];
  unknown_tax: string[];
  warnings: string[];
};
/** MFの開始残高CSVを取り込む前の確認(作る科目・補助科目の数、貸借の合計) */
export type MfOpeningPreview = {
  date: string;
  lines: number;
  debit_total: number;
  credit_total: number;
  new_accounts: string[];
  new_subs: number;
  existing: boolean;
};
export type OpeningImportResult = { lines: number; total: number; replaced: boolean };
export type PriorImportResult = {
  rows: number;
  date_from: string;
  date_to: string;
  accounts: number;
  unmapped: string[];
  errors: string[];
};
export type PriorStatus = { rows: number; month_from: string; month_to: string };
export type FsLine = {
  label: string;
  amount: number | null;
  kind: "heading" | "item" | "subtotal" | "total";
  level: number;
  /** 個人事業主の貸借対照表の期首の金額 */
  opening?: number | null;
};
export type Statements = {
  bs_left: FsLine[];
  bs_right: FsLine[];
  pl: FsLine[];
  sga: FsLine[];
  total_assets: number;
  total_liab_equity: number;
  net_profit: number;
  basis: "inclusive" | "exclusive";
  warnings: string[];
};
export type ExportResult = { entries: number; rows: number; warnings: string[] };
/** provider: 使用するAI("claude" = Claude API / "local" = このPCのOllama) */
export type Provider = "claude" | "local";
export type ProcessorStatus = {
  has_api_key: boolean;
  model: string;
  provider: Provider;
  local_model: string;
  last_error: string | null;
  /** 自動処理(巡回して証憑を仕訳にする)をするか */
  auto_process: boolean;
};
export type BackupInfo = { file: string; reason: string; created: string; size: number };

export const api = {
  setAutoProcess: (enabled: boolean) => invoke<void>("set_auto_process", { enabled }),
  listBackups: (clientId: number) => invoke<BackupInfo[]>("list_backups", { clientId }),
  backupNow: (clientId: number) => invoke<void>("backup_now", { clientId }),
  restoreBackup: (clientId: number, file: string) => invoke<void>("restore_backup", { clientId, file }),
  listClients: () => invoke<Client[]>("list_clients"),
  addClient: (client: NewClient) => invoke<Client>("add_client", { client }),
  updateClient: (id: number, client: NewClient) => invoke<void>("update_client", { id, client }),

  listAccounts: (clientId: number) => invoke<Account[]>("list_accounts", { clientId }),
  listEntries: (clientId: number) => invoke<Entry[]>("list_entries", { clientId }),
  listSubAccounts: (clientId: number) => invoke<SubAccount[]>("list_sub_accounts", { clientId }),
  addAccount: (clientId: number, report: string, category: string, statementItem: string, name: string, taxClass: string) =>
    invoke<number>("add_account", { clientId, report, category, statementItem, name, taxClass }),
  updateAccount: (clientId: number, id: number, name: string, taxClass: string, searchKey: string, enabled: boolean, defaultInvoice: string) =>
    invoke<void>("update_account", { clientId, id, name, taxClass, searchKey, enabled, defaultInvoice }),
  deleteAccount: (clientId: number, id: number) => invoke<void>("delete_account", { clientId, id }),
  updateSubAccount: (clientId: number, id: number, name: string, searchKey: string, defaultInvoice: string) =>
    invoke<void>("update_sub_account", { clientId, id, name, searchKey, defaultInvoice }),
  deleteSubAccount: (clientId: number, id: number) => invoke<void>("delete_sub_account", { clientId, id }),
  addSubAccount: (clientId: number, accountId: number, name: string) =>
    invoke<number>("add_sub_account", { clientId, accountId, name }),
  /** 登録した仕訳の番号(仕訳No)を返す */
  addEntry: (clientId: number, entry: NewEntry, closing?: boolean) =>
    invoke<number>("add_entry", { clientId, entry, closing }),
  updateEntry: (clientId: number, id: number, entry: NewEntry, closing?: boolean) =>
    invoke<void>("update_entry", { clientId, id, entry, closing }),
  countPeriodEntries: (clientId: number, from: string, to: string) =>
    invoke<[string, number, number][]>("count_period_entries", { clientId, from, to }),
  deletePeriodEntries: (clientId: number, from: string, to: string, sources: string[], includeConfirmed: boolean) =>
    invoke<number>("delete_period_entries", { clientId, from, to, sources, includeConfirmed }),
  deleteEntry: (clientId: number, id: number) => invoke<void>("delete_entry", { clientId, id }),
  markReviewed: (clientId: number, id: number) => invoke<void>("mark_reviewed", { clientId, id }),
  confirmEntries: (clientId: number, ids: number[]) => invoke<number>("confirm_entries", { clientId, ids }),
  unconfirmEntry: (clientId: number, id: number) => invoke<void>("unconfirm_entry", { clientId, id }),
  readEvidence: (clientId: number, evidenceId: number) =>
    invoke<EvidenceFile>("read_evidence", { clientId, evidenceId }),

  icsInfo: (clientId: number) => invoke<IcsInfo>("ics_info", { clientId }),
  saveIcsMeta: (clientId: number, companyCode: string, companyName: string) =>
    invoke<void>("save_ics_meta", { clientId, companyCode, companyName }),
  setIcsMap: (clientId: number, accountId: number, icsCode: number | null) =>
    invoke<void>("set_ics_map", { clientId, accountId, icsCode }),
  setSubIcsBranch: (clientId: number, subId: number, branch: number | null) =>
    invoke<void>("set_sub_ics_branch", { clientId, subId, branch }),
  importIcsAccounts: (clientId: number, path: string) =>
    invoke<AccountImportResult>("import_ics_accounts", { clientId, path }),
  importIcsBranches: (clientId: number, path: string) =>
    invoke<BranchImportResult>("import_ics_branches", { clientId, path }),
  importEntriesFile: (clientId: number, path: string) =>
    invoke<ImportResult>("import_entries_file", { clientId, path }),
  icsJournalPreview: (clientId: number, path: string, until?: string) =>
    invoke<JournalPreview>("ics_journal_preview", { clientId, path, until: until || null }),
  addIcsAccounts: (clientId: number, items: { code: number; name: string; template_id: number }[]) =>
    invoke<number>("add_ics_accounts", { clientId, items }),
  importIcsJournal: (clientId: number, path: string, replace: boolean, until?: string) =>
    invoke<JournalImportResult>("import_ics_journal", { clientId, path, replace, until: until || null }),
  importIcsPrior: (clientId: number, path: string) => invoke<PriorImportResult>("import_ics_prior", { clientId, path }),
  priorYearStatus: (clientId: number) => invoke<PriorStatus>("prior_year_status", { clientId }),
  clearPriorYear: (clientId: number) => invoke<number>("clear_prior_year", { clientId }),
  priorYearTrialBalance: (clientId: number, fyStart: string, from: string, to: string, taxView: TaxView) =>
    invoke<TrialBalanceData>("prior_year_trial_balance", { clientId, fyStart, from, to, taxView }),
  priorYearMonthly: (clientId: number, from: string, to: string) =>
    invoke<MonthRow[]>("prior_year_monthly", { clientId, from, to }),
  icsOpeningPreview: (clientId: number, path: string, usePrevious: boolean) =>
    invoke<OpeningPreview>("ics_opening_preview", { clientId, path, usePrevious }),
  importIcsOpening: (clientId: number, path: string, usePrevious: boolean, replace: boolean) =>
    invoke<OpeningImportResult>("import_ics_opening", { clientId, path, usePrevious, replace }),
  mfJournalPreview: (clientId: number, path: string, until?: string) =>
    invoke<MfJournalPreview>("mf_journal_preview", { clientId, path, until: until || null }),
  importMfJournal: (clientId: number, path: string, until?: string) =>
    invoke<MfJournalResult>("import_mf_journal", { clientId, path, until: until || null }),
  getClientRules: (clientId: number) => invoke<string>("get_client_rules", { clientId }),
  saveClientRules: (clientId: number, rules: string) => invoke<void>("save_client_rules", { clientId, rules }),
  evaluateEvidenceRun: (clientId: number, path: string, from: string, to: string) =>
    invoke<EvalReport>("evaluate_evidence_run", { clientId, path, from, to }),
  mfOpeningPreview: (clientId: number, path: string) =>
    invoke<MfOpeningPreview>("mf_opening_preview", { clientId, path }),
  importMfOpening: (clientId: number, path: string) =>
    invoke<OpeningImportResult>("import_mf_opening", { clientId, path }),
  saveOpening: (
    clientId: number,
    lines: { account_id: number; sub_id: number | null; side: Side; amount: number }[],
  ) => invoke<OpeningImportResult>("save_opening", { clientId, lines }),
  financialStatements: (clientId: number, from: string, to: string, taxView: TaxView) =>
    invoke<Statements>("financial_statements", { clientId, from, to, taxView }),
  exportIcs: (clientId: number, path: string, from: string, to: string) =>
    invoke<ExportResult>("export_ics", { clientId, path, from, to }),
  exportMf: (clientId: number, path: string, from: string, to: string) =>
    invoke<ExportResult>("export_mf", { clientId, path, from, to }),
  saveTextFile: (path: string, content: string) => invoke<void>("save_text_file", { path, content }),

  /** 総勘定元帳。subId は 未指定=すべて / -1=補助科目なし */
  generalLedger: (clientId: number, accountId: number, subId: number | null, fyStart: string, from: string, to: string, taxView: TaxView) =>
    invoke<LedgerData>("general_ledger", { clientId, accountId, subId, fyStart, from, to, taxView }),
  /** すべての科目の元帳(動きのある科目だけ) */
  generalLedgerAll: (clientId: number, fyStart: string, from: string, to: string, taxView: TaxView) =>
    invoke<LedgerData[]>("general_ledger_all", { clientId, fyStart, from, to, taxView }),
  trialBalance: (clientId: number, fyStart: string, from: string, to: string, taxView: TaxView) =>
    invoke<TrialBalanceData>("trial_balance", { clientId, fyStart, from, to, taxView }),
  getTaxSettings: (clientId: number) => invoke<TaxSetting[]>("get_tax_settings", { clientId }),
  saveTaxSetting: (clientId: number, setting: TaxSetting) =>
    invoke<void>("save_tax_setting", { clientId, setting }),
  deleteTaxSetting: (clientId: number, fiscalYear: number) =>
    invoke<void>("delete_tax_setting", { clientId, fiscalYear }),
  periodTotals: (clientId: number, from: string, to: string) =>
    invoke<PeriodTotals>("period_totals", { clientId, from, to }),
  monthlySummary: (clientId: number, from: string, to: string) =>
    invoke<MonthRow[]>("monthly_summary", { clientId, from, to }),

  listEvidences: (clientId: number) => invoke<Evidence[]>("list_evidences", { clientId }),
  retryEvidence: (clientId: number, id: number) => invoke<void>("retry_evidence", { clientId, id }),
  /** この証憑から作った未確定の仕訳を消して、処理待ちに戻す(消した仕訳の数を返す) */
  reprocessEvidence: (clientId: number, id: number) => invoke<number>("reprocess_evidence", { clientId, id }),
  carryPreview: (clientId: number) => invoke<CarryPreview>("carry_preview", { clientId }),
  carryForward: (clientId: number) => invoke<CarryPreview>("carry_forward", { clientId }),
  undoCarry: (clientId: number) => invoke<[string, string]>("undo_carry", { clientId }),
  periodLock: (clientId: number) => invoke<string | null>("period_lock", { clientId }),
  unlockPeriod: (clientId: number) => invoke<void>("unlock_period", { clientId }),
  deleteClient: (id: number) => invoke<string>("delete_client", { id }),
  scanNow: () => invoke<void>("scan_now"),
  storageStatus: () => invoke<StorageStatus>("storage_status"),
  saveStorageDir: (dir: string) => invoke<void>("save_storage_dir", { dir }),
  intakeNow: () => invoke<IntakeSummary>("intake_now"),

  dashboardOverview: (monthFrom: string, monthTo: string) =>
    invoke<ClientOverview[]>("dashboard_overview", { monthFrom, monthTo }),
  processorStatus: () => invoke<ProcessorStatus>("processor_status"),
  saveApiKey: (key: string) => invoke<void>("save_api_key", { key }),
  saveModel: (model: string) => invoke<void>("save_model", { model }),
  saveProvider: (provider: Provider, localModel: string) =>
    invoke<void>("save_provider", { provider, localModel }),
  askClaude: (clientId: number, question: string) =>
    invoke<string>("ask_claude", { clientId, question }),
};
