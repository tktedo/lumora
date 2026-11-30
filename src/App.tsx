import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, type Client } from "./api";
import Dashboard from "./Dashboard";
import ClientView, { type HeaderInfo } from "./ClientView";
import { periodLabel } from "./util";
import Settings from "./Settings";
import { useNavState } from "./nav";

type View = { kind: "home" } | { kind: "client"; id: number } | { kind: "settings" };

export default function App() {
  const [clients, setClients] = useState<Client[]>([]);
  const [view, setView] = useNavState<View>("view", { kind: "home" });
  // バックグラウンドで証憑が処理されるたびに増やし、各画面が再読み込みする
  // 上のバーに常に出す、顧問先と会計期間
  const [info, setInfo] = useState<HeaderInfo | null>(null);
  // 自動処理(巡回して証憑をAIで仕訳にする)の入り・切り
  const [auto, setAuto] = useState(true);
  const loadAuto = useCallback(() => {
    api.processorStatus().then((s) => setAuto(s.auto_process)).catch(() => undefined);
  }, []);
  useEffect(() => {
    loadAuto();
    window.addEventListener("auto-process-changed", loadAuto);
    return () => window.removeEventListener("auto-process-changed", loadAuto);
  }, [loadAuto]);
  const toggleAuto = async () => {
    await api.setAutoProcess(!auto);
    window.dispatchEvent(new Event("auto-process-changed"));
  };
  const [refreshKey, setRefreshKey] = useState(0);

  const loadClients = useCallback(async () => {
    setClients(await api.listClients());
  }, []);

  useEffect(() => {
    loadClients().catch(console.error);
  }, [loadClients]);

  useEffect(() => {
    const unlisten = listen("evidence-updated", () => setRefreshKey((k) => k + 1));
    return () => {
      unlisten.then((f) => f());
    };
  }, []);

  const current = view.kind === "client" ? clients.find((c) => c.id === view.id) : undefined;

  return (
    <>
      <header>
        <span className="title" onClick={() => setView({ kind: "home" })}>Lumora</span>
        <select
          value={view.kind === "client" ? view.id : ""}
          onChange={(e) =>
            setView(e.target.value ? { kind: "client", id: Number(e.target.value) } : { kind: "home" })
          }
        >
          <option value="">顧問先を選択…</option>
          {clients.map((c) => (
            <option key={c.id} value={c.id}>{c.name}</option>
          ))}
        </select>
        {view.kind === "client" && info && (
          <div className="hdr-info">
            {/* 顧問先の選択のすぐ右で、会計期間を切り替える */}
            {info.periods.length > 1 ? (
              <select className="hdr-period-select" value={info.from} onChange={(e) => info.pick(e.target.value)} title="表示する会計期間">
                {info.periods.map((p) => (
                  <option key={p.from} value={p.from}>{p.label}</option>
                ))}
              </select>
            ) : (
              <>
                <b className="hdr-name">{info.fyLabel}</b>
                <span className="hdr-period">{periodLabel(info.from, info.to)}</span>
              </>
            )}
            <span className="hdr-wareki">({info.warekiLabel})</span>
            {!info.current && <span className="hdr-badge">過去の期</span>}
            <span className="hdr-tax">{info.tax}</span>
          </div>
        )}
        <span style={{ flex: 1 }} />
        <button
          className={"header-btn auto-btn" + (auto ? "" : " off")}
          onClick={toggleAuto}
          title={auto ? "10秒ごとに、処理待ちの証憑をAIで仕訳にしています。押すと止めます(費用がかからなくなります)" : "AIによる自動の仕訳作成を止めています。押すと再開します"}
        >
          {auto ? "自動処理: 入" : "自動処理: 停止中"}
        </button>
        <button className="header-btn" onClick={() => setView({ kind: "home" })}>ダッシュボード</button>
        <button className="header-btn" onClick={() => setView({ kind: "settings" })}>設定</button>
      </header>
      <main>
        {view.kind === "home" && (
          <Dashboard
            clients={clients}
            refreshKey={refreshKey}
            onOpen={(id) => setView({ kind: "client", id })}
            onClientsChanged={loadClients}
            onOpenSettings={() => setView({ kind: "settings" })}
          />
        )}
        {view.kind === "client" && current && (
          <ClientView
            key={current.id}
            client={current}
            refreshKey={refreshKey}
            onClientUpdated={loadClients}
            onDeleted={async () => { await loadClients(); setView({ kind: "home" }); }}
            onOpenSettings={() => setView({ kind: "settings" })}
            onHeaderInfo={setInfo}
          />
        )}
        {view.kind === "settings" && <Settings />}
      </main>
    </>
  );
}
