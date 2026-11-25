import { useCallback, useEffect, useState } from "react";
import { api, type Account, type Client, type Entry, type Evidence, type SubAccount, type TaxSetting } from "./api";
import Overview from "./Overview";
import EntryForm from "./EntryForm";
import Journal from "./Journal";
import TrialBalance from "./TrialBalance";
import EvidenceTab from "./EvidenceTab";
import ClaudePanel from "./ClaudePanel";
import TaxSettings, { summarize } from "./TaxSettings";
import Review from "./Review";
import IcsTab from "./IcsTab";
import MfTab from "./MfTab";
import OpeningBalance from "./OpeningBalance";
import ClosingTab from "./ClosingTab";
import FinancialStatements from "./FinancialStatements";
import type { Preset } from "./EntryForm";
import { effectiveTaxSetting, fiscalYearOf, ymd } from "./util";

type Tab = "overview" | "review" | "input" | "journal" | "tb" | "closing" | "fs" | "tax" | "evidence" | "ics" | "mf" | "opening" | "claude";

/** 左のサイドバー(グループごとに並べる) */
const SIDEBAR: { group: string | null; items: { id: Tab; label: string }[] }[] = [
  {
    group: null,
    items: [
      { id: "overview", label: "概要" },
      { id: "review", label: "確認(証憑)" },
    ],
  },
  {
    group: "帳簿",
    items: [
      { id: "journal", label: "仕訳帳" },
      { id: "input", label: "振替伝票" },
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
      { id: "claude", label: "Claudeに相談" },
    ],
  },
];

type Props = {
  client: Client;
  refreshKey: number;
  onClientUpdated: () => Promise<void>;
  onOpenSettings: () => void;
};

export default function ClientView({ client, refreshKey, onClientUpdated, onOpenSettings }: Props) {
  const [tab, setTab] = useState<Tab>("overview");
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [subs, setSubs] = useState<SubAccount[]>([]);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [evidences, setEvidences] = useState<Evidence[]>([]);
  const [taxSettings, setTaxSettings] = useState<TaxSetting[]>([]);
  // 修正中の仕訳(あれば仕訳入力タブで編集する)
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
  const unconfirmed = entries.filter((e) => !e.confirmed).length;
  // 集計系の子画面が再取得するためのバージョン
  const [version, setVersion] = useState(0);
  const [error, setError] = useState("");

  const reload = useCallback(async () => {
    try {
      const [a, sb, e, ev, ts] = await Promise.all([
        api.listAccounts(client.id),
        api.listSubAccounts(client.id),
        api.listEntries(client.id),
        api.listEvidences(client.id),
        api.getTaxSettings(client.id),
      ]);
      setAccounts(a);
      setSubs(sb);
      setEntries(e);
      setEvidences(ev);
      setTaxSettings(ts);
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
            {g.items.map((t) => (
              <a key={t.id} className={"side-item" + (tab === t.id ? " on" : "")} onClick={() => setTab(t.id)}>
                {t.label}
                {t.id === "review" && unconfirmed > 0 && <span className="side-badge">{unconfirmed}</span>}
              </a>
            ))}
          </div>
        ))}
      </aside>
      <div className="client-main">
      <h2 style={{ marginTop: 0 }}>
        {client.name}<span className="sub"> {client.kind}・{client.fiscal_end_month}月決算・{summarize(effectiveTaxSetting(taxSettings, fiscalYearOf(ymd(new Date()), client.fiscal_end_month)).setting)}</span>
      </h2>
      <div className="panel">
        {error && <div className="error">{error}</div>}
        {!client.period_from && (
          <div className="banner warn">会計期間が未設定のため、どの日付の仕訳も入力できてしまいます。「概要」タブで設定してください。</div>
        )}
        {tab === "overview" && (
          <Overview
            client={client}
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
            accounts={accounts}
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
        {tab === "journal" && <Journal client={client} accounts={accounts} entries={entries} onChanged={reload} onEdit={startEdit} />}
        {tab === "tb" && <TrialBalance client={client} version={version} />}
        {tab === "closing" && (
          <ClosingTab
            client={client}
            accounts={accounts}
            entries={entries}
            taxSettings={taxSettings}
            onStart={startPreset}
            onEdit={startEdit}
            onChanged={reload}
          />
        )}
        {tab === "fs" && <FinancialStatements client={client} version={version} />}
        {tab === "tax" && <TaxSettings client={client} settings={taxSettings} onChanged={reload} />}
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
