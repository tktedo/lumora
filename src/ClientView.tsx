import { useCallback, useEffect, useState } from "react";
import { api, type Account, type Client, type Entry, type Evidence, type SubAccount, type TaxSetting } from "./api";
import Overview from "./Overview";
import EntryForm from "./EntryForm";
import Journal from "./Journal";
import TrialBalance from "./TrialBalance";
import Ledger from "./Ledger";
import { useNavState } from "./nav";
import PeriodTab from "./PeriodTab";
import AccountSettings from "./AccountSettings";
import BackupPanel from "./BackupPanel";
import EvidenceTab from "./EvidenceTab";
import ClaudePanel from "./ClaudePanel";
import TaxSettings from "./TaxSettings";
import Review from "./Review";
import IcsTab from "./IcsTab";
import ClientSettings from "./ClientSettings";
import MfTab from "./MfTab";
import OpeningBalance from "./OpeningBalance";
import ClosingTab from "./ClosingTab";
import FinancialStatements from "./FinancialStatements";
import type { Preset } from "./EntryForm";
import { effectiveTaxSetting, fyLabel, fyLabelWareki, periodOptions, taxStatusLabel } from "./util";

type Tab = "settings" | "overview" | "periods" | "accounts" | "review" | "input" | "journal" | "tb" | "ledger" | "closing" | "fs" | "tax" | "evidence" | "ics" | "mf" | "opening" | "claude";

/** 左のサイドバー(グループごとに並べる) */
const SIDEBAR: { group: string | null; items: { id: Tab; label: string }[] }[] = [
  {
    group: null,
    items: [
      { id: "overview", label: "概要" },
      { id: "periods", label: "会計期間" },
      { id: "review", label: "確認(証憑)" },
      { id: "settings", label: "事業所設定" },
      { id: "accounts", label: "勘定科目" },
    ],
  },
  {
    group: "帳簿",
    items: [
      { id: "journal", label: "仕訳帳" },
      { id: "input", label: "振替伝票" },
      { id: "ledger", label: "総勘定元帳" },
      { id: "tb", label: "試算表" },
      { id: "fs", label: "決算書" },
    ],
  },
  {
    group: "決算・税",
    items: [
      { id: "closing", label: "決算整理" },
      { id: "tax", label: "消費税" },
      { id: "opening", label: "開始残高" },
    ],
  },
  {
    group: "連携",
    items: [
      { id: "mf", label: "MF連携" },
      { id: "ics", label: "ICS連携" },
      { id: "evidence", label: "証憑フォルダ" },
      { id: "claude", label: "AIに相談" },
    ],
  },
];

type Props = {
  client: Client;
  refreshKey: number;
  onClientUpdated: () => Promise<void>;
  onDeleted: () => Promise<void>;
  onOpenSettings: () => void;
  /** 上のバーに出す、表示中の顧問先と会計期間 */
  onHeaderInfo?: (info: HeaderInfo | null) => void;
};

/** 上のバーに常に出す情報 */
export type HeaderInfo = {
  name: string;
  kind: string;
  fyLabel: string;
  warekiLabel: string;
  tax: string;
  /** 選べる会計期間(新しい順)と、選んだときの切り替え */
  periods: { from: string; label: string }[];
  pick: (from: string) => void;
  from: string;
  to: string;
  current: boolean;
};

export default function ClientView({ client, refreshKey, onClientUpdated, onDeleted, onOpenSettings, onHeaderInfo }: Props) {
  const [tab, setTab] = useNavState<Tab>("tab", "overview");
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [subs, setSubs] = useState<SubAccount[]>([]);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [evidences, setEvidences] = useState<Evidence[]>([]);
  const [taxSettings, setTaxSettings] = useState<TaxSetting[]>([]);
  // 締めた日付(この日付までの仕訳は変更できない)
  const [locked, setLocked] = useState<string | null>(null);
  // 修正中の仕訳(あれば振替伝票タブで編集する)
  const [editing, setEditing] = useState<Entry | null>(null);
  // 修正が終わったときに戻るタブ(確認タブから修正したら確認タブへ戻る)
  const [returnTab, setReturnTab] = useState<Tab>("journal");
  const startEdit = (e: Entry) => {
    setReturnTab(tab === "review" ? "review" : tab === "closing" ? "closing" : "journal");
    setPreset(null);
    setEditing(e);
    setTab("input");
  };
  // 決算整理のひな形から入力を始めるときの初期値
  const [preset, setPreset] = useState<Preset | null>(null);
  const startPreset = (p: Preset) => {
    setEditing(null);
    setPreset(p);
    setTab("input");
  };
  // 表示する期。既定は、最後に開いていた期(なければ、いまの会計期間)。繰越して会計期間が進んだら、新しい期に戻す
  const storeKey = `lumora.viewPeriod.${client.id}`;
  const [pickedFrom, setPickedFrom] = useState<string | null>(() => {
    try {
      const v = JSON.parse(localStorage.getItem(storeKey) ?? "null");
      return v && v.base === client.period_from ? String(v.from) : null;
    } catch {
      return null;
    }
  });
  const periods = periodOptions(client, entries);
  const view = periods.find((p) => p.from === pickedFrom) ?? periods[0];
  const pickPeriod = (from: string) => {
    setPickedFrom(from);
    try {
      localStorage.setItem(storeKey, JSON.stringify({ base: client.period_from, from }));
    } catch {
      /* 記憶できなくても動く */
    }
  };
  // 表示用の顧問先(会計期間だけを、表示中の期に差し替える)。入力・確認・設定など、いまの期で動く画面には、元の client を渡す
  const viewClient: Client = view.current ? client : { ...client, period_from: view.from, period_to: view.to };
  useEffect(() => {
    onHeaderInfo?.({
      name: client.name,
      kind: client.kind,
      fyLabel: fyLabel(view.fy, client),
      warekiLabel: fyLabelWareki(view.fy, client),
      periods: periods.map((p) => ({ from: p.from, label: `${fyLabel(p.fy, client)}(${p.from} 〜 ${p.to})${p.current ? " 今期" : ""}` })),
      pick: pickPeriod,
      tax: taxStatusLabel(effectiveTaxSetting(taxSettings, view.fy).setting),
      from: view.from, to: view.to,
      current: view.current,
    });
    return () => onHeaderInfo?.(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client.name, client.kind, client.fiscal_end_month, view.fy, view.from, view.to, view.current, taxSettings, entries, client.period_from]);
  const unconfirmed = entries.filter((e) => !e.confirmed).length;
  // 集計系の子画面が再取得するためのバージョン
  const [version, setVersion] = useState(0);
  const [error, setError] = useState("");

  const reload = useCallback(async () => {
    try {
      const [a, sb, e, ev, ts, lk] = await Promise.all([
        api.listAccounts(client.id),
        api.listSubAccounts(client.id),
        api.listEntries(client.id),
        api.listEvidences(client.id),
        api.getTaxSettings(client.id),
        api.periodLock(client.id),
      ]);
      setAccounts(a);
      setSubs(sb);
      setEntries(e);
      setEvidences(ev);
      setTaxSettings(ts);
      setLocked(lk);
      setVersion((v) => v + 1);
      setError("");
    } catch (err) {
      setError(String(err));
    }
  }, [client.id]);

  useEffect(() => {
    reload();
  }, [reload, refreshKey]);

  return (
    <div className="client-shell">
      <aside className="sidebar">
        {SIDEBAR.map((g, gi) => (
          <div key={gi}>
            {g.group && <div className="side-group">{g.group}</div>}
            {g.items.filter((t) => !(t.id === "ics" && client.software === "mf") && !(t.id === "mf" && client.software === "ics")).map((t) => (
              <a key={t.id} className={"side-item" + (tab === t.id ? " on" : "")} onClick={() => setTab(t.id)}>
                {t.label}
                {t.id === "review" && unconfirmed > 0 && <span className="side-badge">{unconfirmed}</span>}
              </a>
            ))}
          </div>
        ))}
      </aside>
      <div className="client-main">
      {!view.current && (
        <div className="banner">過去の期({view.from} 〜 {view.to})を表示中です。振替伝票・確認・事業所設定などの操作は、いまの会計期間({client.period_from} 〜 {client.period_to})で行います。</div>
      )}
      <div className="panel">
        {error && <div className="error">{error}</div>}
        {!client.period_from && (
          <div className="banner warn">会計期間が未設定のため、どの日付の仕訳も入力できてしまいます。「事業所設定」で設定してください。</div>
        )}
        {tab === "settings" && (
          <>
            <ClientSettings client={client} locked={locked} onReload={reload} onClientUpdated={onClientUpdated} onDeleted={onDeleted} onGoTax={() => setTab("tax")} />
            <BackupPanel client={client} onRestored={reload} />
          </>
        )}
        {tab === "accounts" && <AccountSettings client={client} accounts={accounts} subs={subs} onChanged={reload} />}
        {tab === "periods" && (
          <PeriodTab client={client} periods={periods} viewFrom={view.from} entries={entries} locked={locked} onPick={pickPeriod} onGo={setTab} />
        )}
        {tab === "overview" && (
          <Overview
            key={view.from}
            client={viewClient}
            entries={entries}
            evidences={evidences}
            version={version}
            onReload={reload}
            onGoEvidence={() => setTab("evidence")}
            onClientUpdated={onClientUpdated}
            onEdit={startEdit}
          />
        )}
        {tab === "review" && (
          <Review client={client} accounts={accounts} subs={subs} entries={entries} onReload={reload} />
        )}
        {tab === "input" && (
          <EntryForm
            client={client}
            accounts={accounts.filter((a) => a.enabled || (editing?.lines ?? []).some((l) => l.account_id === a.id))}
            subs={subs}
            taxSettings={taxSettings}
            editing={editing}
            preset={preset}
            onSaved={reload}
            recent={entries}
            onEditEntry={startEdit}
            onDoneEditing={() => { setEditing(null); setTab(returnTab); }}
            onDonePreset={() => { setPreset(null); setTab("closing"); }}
          />
        )}
        {tab === "journal" && <Journal key={view.from} client={viewClient} accounts={accounts} entries={entries} onChanged={reload} onEdit={startEdit} />}
        {tab === "ledger" && <Ledger key={view.from} client={viewClient} accounts={accounts} subs={subs} entries={entries} version={version} onEdit={startEdit} />}
        {tab === "tb" && <TrialBalance key={view.from} client={viewClient} version={version} accounts={accounts} subs={subs} entries={entries} onEdit={startEdit} />}
        {tab === "closing" && (
          <ClosingTab
            key={view.from}
            client={viewClient}
            accounts={accounts}
            entries={entries}
            taxSettings={taxSettings}
            onStart={startPreset}
            onEdit={startEdit}
            onChanged={reload}
          />
        )}
        {tab === "fs" && <FinancialStatements key={view.from} client={viewClient} version={version} />}
        {tab === "tax" && <TaxSettings key={view.from} client={viewClient} settings={taxSettings} onChanged={reload} />}
        {tab === "evidence" && (
          <EvidenceTab
            client={client}
            evidences={evidences}
            onReload={reload}
            onClientUpdated={onClientUpdated}
            onOpenSettings={onOpenSettings}
          />
        )}
        {tab === "ics" && (
          <IcsTab client={client} accounts={accounts} subs={subs} entries={entries} onChanged={reload} />
        )}
        {tab === "mf" && <MfTab client={client} entries={entries} onChanged={reload} />}
        {tab === "opening" && <OpeningBalance client={client} accounts={accounts} subs={subs} entries={entries} onChanged={reload} />}
        {tab === "claude" && <ClaudePanel clientId={client.id} onOpenSettings={onOpenSettings} />}
      </div>
      </div>
    </div>
  );
}
