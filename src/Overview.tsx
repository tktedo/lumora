import { useEffect, useState } from "react";
import { api, type Client, type Entry, type Evidence, type MonthRow, type PeriodTotals } from "./api";
import { fiscalRange, monthRange, monthsInRange, sideText, yen } from "./util";

type Props = {
  client: Client;
  entries: Entry[];
  evidences: Evidence[];
  version: number;
  onReload: () => Promise<void>;
  onGoEvidence: () => void;
  onClientUpdated: () => Promise<void>;
  onEdit: (e: Entry) => void;
};

const ZERO: PeriodTotals = { revenue: 0, expense: 0 };

export default function Overview({ client, entries, evidences, version, onReload, onGoEvidence, onClientUpdated, onEdit }: Props) {
  const [pFrom, setPFrom] = useState(client.period_from);
  const [pTo, setPTo] = useState(client.period_to);
  const [pMsg, setPMsg] = useState("");
  useEffect(() => {
    setPFrom(client.period_from);
    setPTo(client.period_to);
  }, [client.period_from, client.period_to]);
  const savePeriod = async () => {
    setPMsg("");
    try {
      await api.updateClient(client.id, {
        name: client.name,
        kind: client.kind,
        fiscal_end_month: client.fiscal_end_month,
        evidence_dir: client.evidence_dir,
        period_from: pFrom,
        period_to: pTo,
      });
      await onClientUpdated();
      setPMsg("会計期間を保存しました");
    } catch (e) {
      setPMsg(String(e));
    }
  };
  const month = monthRange();
  const fy = fiscalRange(client.fiscal_end_month);
  const [monthTotals, setMonthTotals] = useState<PeriodTotals>(ZERO);
  const [fyTotals, setFyTotals] = useState<PeriodTotals>(ZERO);
  const [monthly, setMonthly] = useState<MonthRow[]>([]);
  const [error, setError] = useState("");

  useEffect(() => {
    Promise.all([
      api.periodTotals(client.id, month.from, month.to),
      api.periodTotals(client.id, fy.from, fy.to),
      api.monthlySummary(client.id, fy.from, fy.to),
    ])
      .then(([m, f, s]) => {
        setMonthTotals(m);
        setFyTotals(f);
        setMonthly(s);
        setError("");
      })
      .catch((e) => setError(String(e)));
  }, [client.id, version, month.from, month.to, fy.from, fy.to]);

  const pending = evidences.filter((e) => e.status === "pending" || e.status === "processing").length;
  const errors = evidences.filter((e) => e.status === "error").length;
  const review = entries.filter((e) => e.needs_review);

  const months = monthsInRange(fy.from, fy.to);
  const byMonth = new Map(monthly.map((m) => [m.month, m]));
  const maxVal = Math.max(1, ...monthly.map((m) => Math.max(m.revenue, m.expense)));

  const Totals = ({ title, t }: { title: string; t: PeriodTotals }) => (
    <div className="card wide">
      <div className="card-label">{title}</div>
      <div className="triple">
        <div><span className="sub">収益</span><div className="card-value sm">{yen(t.revenue)}</div></div>
        <div><span className="sub">費用</span><div className="card-value sm">{yen(t.expense)}</div></div>
        <div><span className="sub">利益</span><div className="card-value sm">{yen(t.revenue - t.expense)}</div></div>
      </div>
    </div>
  );

  return (
    <div>
      {error && <div className="error">{error}</div>}
      <div className="cards">
        <Totals title={`当月(${month.from.slice(0, 7)})`} t={monthTotals} />
        <Totals title={`当期累計(${fy.from} 〜 ${fy.to})`} t={fyTotals} />
      </div>

      <div className="cards">
        <div className="card"><div className="card-label">処理待ちの証憑</div><div className="card-value">{pending}</div></div>
        <div className={"card" + (errors ? " alert" : "")}>
          <div className="card-label">エラーの証憑</div><div className="card-value">{errors}</div>
          {errors > 0 && <button onClick={onGoEvidence}>証憑タブで確認</button>}
        </div>
        <div className={"card" + (review.length ? " alert" : "")}>
          <div className="card-label">確認が必要な仕訳</div><div className="card-value">{review.length}</div>
        </div>
      </div>

      <h3>月次推移(当期)</h3>
      <div className="chart">
        {months.map((m) => {
          const row = byMonth.get(m);
          return (
            <div key={m} className="chart-col">
              <div className="bars">
                <div className="bar rev" style={{ height: `${((row?.revenue ?? 0) / maxVal) * 100}%` }} title={`収益 ${yen(row?.revenue ?? 0)}`} />
                <div className="bar exp" style={{ height: `${((row?.expense ?? 0) / maxVal) * 100}%` }} title={`費用 ${yen(row?.expense ?? 0)}`} />
              </div>
              <div className="chart-label">{Number(m.slice(5))}月</div>
            </div>
          );
        })}
      </div>
      <div className="sub"><span className="dot rev" /> 収益 <span className="dot exp" /> 費用</div>

      <h3>会計期間(仕訳を入力できる期間)</h3>
      <div className="row" style={{ alignItems: "center" }}>
        <input type="date" value={pFrom} onChange={(e) => setPFrom(e.target.value)} />
        <span>〜</span>
        <input type="date" value={pTo} onChange={(e) => setPTo(e.target.value)} />
        <button onClick={() => { setPFrom(fy.from); setPTo(fy.to); }}>今期にセット</button>
        <button className="primary" style={{ margin: 0, padding: "4px 14px" }} onClick={savePeriod}>保存</button>
      </div>
      <div className="sub">この期間の外の日付は、手入力でも証憑からの自動仕訳でも登録できません(自動仕訳は「エラー」になります)。開始残高を入れる場合は、開始日を期首より前にしてください。</div>
      {pMsg && <div className={pMsg.includes("保存しました") ? "ok" : "error"}>{pMsg}</div>}

      <h3>確認が必要な仕訳</h3>
      <p className="sub">証憑から自動で確定した仕訳のうち、Claudeの確信度が低いものです。内容を確認して「確認済み」にしてください。</p>
      <table>
        <thead><tr><th>日付</th><th>摘要</th><th>借方</th><th>貸方</th><th className="num">金額</th><th>理由</th><th /></tr></thead>
        <tbody>
          {review.map((e) => (
            <tr key={e.id}>
              <td>{e.date}</td><td>{e.description}</td><td>{sideText(e, "debit")}</td><td>{sideText(e, "credit")}</td>
              <td className="num">{yen(e.amount)}</td>
              <td className="sub">{e.note}{e.confidence !== null && `(確信度 ${Math.round(e.confidence * 100)}%)`}</td>
              <td>
                <button onClick={() => onEdit(e)}>修正</button>
                <button onClick={async () => { await api.markReviewed(client.id, e.id); await onReload(); }}>確認済み</button>
              </td>
            </tr>
          ))}
          {review.length === 0 && <tr><td colSpan={7} className="empty">確認が必要な仕訳はありません</td></tr>}
        </tbody>
      </table>
    </div>
  );
}
