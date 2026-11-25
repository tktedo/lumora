import { useCallback, useEffect, useState } from "react";
import { api, type Client, type ClientOverview, type ProcessorStatus } from "./api";
import ClientForm from "./ClientForm";
import { monthRange, upcomingDeadlines, yen } from "./util";

type Props = {
  clients: Client[];
  refreshKey: number;
  onOpen: (id: number) => void;
  onClientsChanged: () => Promise<void>;
  onOpenSettings: () => void;
};

export default function Dashboard({ clients, refreshKey, onOpen, onClientsChanged, onOpenSettings }: Props) {
  const [rows, setRows] = useState<ClientOverview[]>([]);
  const [status, setStatus] = useState<ProcessorStatus | null>(null);
  const [adding, setAdding] = useState(false);
  const [error, setError] = useState("");
  const month = monthRange();

  const load = useCallback(async () => {
    try {
      setRows(await api.dashboardOverview(month.from, month.to));
      setStatus(await api.processorStatus());
    } catch (e) {
      setError(String(e));
    }
  }, [month.from, month.to]);

  // 顧問先の増減・バックグラウンド処理のたびに再読み込み
  useEffect(() => {
    load();
  }, [load, clients, refreshKey]);

  const sum = (f: (r: ClientOverview) => number) => rows.reduce((a, r) => a + f(r), 0);
  const deadlines = upcomingDeadlines(clients);

  return (
    <div>
      {status && !status.has_api_key && (
        <div className="banner warn">
          APIキーが未設定のため、証憑の自動仕訳は停止しています(証憑の検出のみ行います)。
          <button onClick={onOpenSettings}>設定を開く</button>
        </div>
      )}
      {status?.last_error && (
        <div className="banner error-banner">自動仕訳が一時停止しています(10秒ごとに再試行します): {status.last_error}</div>
      )}
      {error && <div className="error">{error}</div>}

      <div className="cards">
        <div className="card"><div className="card-label">顧問先</div><div className="card-value">{rows.length}</div></div>
        <div className="card"><div className="card-label">未処理の証憑</div><div className="card-value">{sum((r) => r.evidence.pending)}</div></div>
        <div className={"card" + (sum((r) => r.needs_review) ? " alert" : "")}>
          <div className="card-label">確認が必要な仕訳</div><div className="card-value">{sum((r) => r.needs_review)}</div>
        </div>
        <div className="card"><div className="card-label">未確定の仕訳(確認待ち)</div><div className="card-value">{sum((r) => r.unconfirmed)}</div></div>
        <div className={"card" + (sum((r) => r.evidence.error) ? " alert" : "")}>
          <div className="card-label">エラーの証憑</div><div className="card-value">{sum((r) => r.evidence.error)}</div>
        </div>
      </div>

      <h2>顧問先の状況(今月 {month.from.slice(0, 7)})</h2>
      <table>
        <thead>
          <tr>
            <th>顧問先</th><th className="num">未処理</th><th className="num">エラー</th><th className="num">要確認</th><th className="num">未確定</th>
            <th className="num">収益</th><th className="num">費用</th><th className="num">利益</th><th />
          </tr>
        </thead>
        <tbody>
          {rows.map((r) => (
            <tr key={r.client.id} className="clickable" onClick={() => onOpen(r.client.id)}>
              <td>{r.client.name}<span className="sub"> {r.client.kind}・{r.client.fiscal_end_month}月決算</span>
                {r.error && <div className="error">{r.error}</div>}</td>
              <td className="num">{r.evidence.pending || "-"}</td>
              <td className={"num" + (r.evidence.error ? " bad" : "")}>{r.evidence.error || "-"}</td>
              <td className={"num" + (r.needs_review ? " bad" : "")}>{r.needs_review || "-"}</td>
              <td className="num">{r.unconfirmed || "-"}</td>
              <td className="num">{yen(r.month.revenue)}</td>
              <td className="num">{yen(r.month.expense)}</td>
              <td className="num">{yen(r.month.revenue - r.month.expense)}</td>
              <td><button onClick={(e) => { e.stopPropagation(); onOpen(r.client.id); }}>開く</button></td>
            </tr>
          ))}
          {rows.length === 0 && (
            <tr><td colSpan={9} className="empty">顧問先がまだ登録されていません。下のボタンから追加してください。</td></tr>
          )}
        </tbody>
      </table>

      <div style={{ margin: "16px 0" }}>
        {adding ? (
          <ClientForm
            submitLabel="顧問先を追加"
            onCancel={() => setAdding(false)}
            onSubmit={async (c) => {
              const created = await api.addClient(c);
              await onClientsChanged();
              setAdding(false);
              onOpen(created.id);
            }}
          />
        ) : (
          <button className="primary" onClick={() => setAdding(true)}>＋ 顧問先を追加</button>
        )}
      </div>

      <h2>申告・納付期限(今後75日・目安)</h2>
      <table>
        <thead><tr><th>期限</th><th>残り</th><th>顧問先</th><th>内容</th></tr></thead>
        <tbody>
          {deadlines.map((d, i) => (
            <tr key={i}>
              <td>{d.date}</td>
              <td className={d.days <= 14 ? "bad" : ""}>{d.days === 0 ? "本日" : `${d.days}日`}</td>
              <td>{d.client ?? "全体"}</td>
              <td>{d.label}</td>
            </tr>
          ))}
          {deadlines.length === 0 && <tr><td colSpan={4} className="empty">期限が近いものはありません</td></tr>}
        </tbody>
      </table>
      <p className="sub">※ 休日による繰り延べ・申告期限の延長特例・納期の特例などは考慮していません。実際の期限は必ずご確認ください。</p>
    </div>
  );
}
