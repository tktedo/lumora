import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, type Client } from "./api";
import Dashboard from "./Dashboard";
import ClientView from "./ClientView";
import Settings from "./Settings";

type View = { kind: "home" } | { kind: "client"; id: number } | { kind: "settings" };

export default function App() {
  const [clients, setClients] = useState<Client[]>([]);
  const [view, setView] = useState<View>({ kind: "home" });
  // バックグラウンドで証憑が処理されるたびに増やし、各画面が再読み込みする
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
        <span style={{ flex: 1 }} />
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
          />
        )}
        {view.kind === "settings" && <Settings />}
      </main>
    </>
  );
}
