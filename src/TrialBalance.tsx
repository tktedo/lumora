import { useEffect, useMemo, useState } from "react";
import { api, type Client, type TaxView, type TrialBalanceData } from "./api";
import { buildTrialBalance, type Report } from "./tbLayout";
import { fiscalRange, monthRange, parseYmd, periodLabel } from "./util";

const num = (n: number) => n.toLocaleString("ja-JP");

export default function TrialBalance({ client, version }: { client: Client; version: number }) {
  const fy = fiscalRange(client.fiscal_end_month);
  // 既定は当期の1年間(会計期間が設定されていればその期間)
  const initial = client.period_from && client.period_to ? { from: client.period_from, to: client.period_to } : fy;
  const [from, setFrom] = useState(initial.from);
  const [to, setTo] = useState(initial.to);
  const [report, setReport] = useState<Report>("貸借対照表");
  const [data, setData] = useState<TrialBalanceData | null>(null);
  const [taxView, setTaxView] = useState<TaxView>("settings");
  const [error, setError] = useState("");

  useEffect(() => {
    if (!from || !to) return;
    // 損益科目の前期残高・繰越利益剰余金のため、集計開始日が属する事業年度の期首も渡す
    const fyStart = fiscalRange(client.fiscal_end_month, parseYmd(from)).from;
    api
      .trialBalance(client.id, fyStart, from, to, taxView)
      .then((d) => {
        setData(d);
        setError("");
      })
      .catch((e) => setError(String(e)));
  }, [client.id, client.fiscal_end_month, from, to, version, taxView]);

  const rows = useMemo(() => (data ? buildTrialBalance(report, data) : []), [data, report]);

  return (
    <div>
      <div className="no-print">
        <div className="row" style={{ alignItems: "center", marginBottom: 8 }}>
          <button className={report === "貸借対照表" ? "toggle on" : "toggle"} onClick={() => setReport("貸借対照表")}>貸借対照表</button>
          <button className={report === "損益計算書" ? "toggle on" : "toggle"} onClick={() => setReport("損益計算書")}>損益計算書</button>
          <span style={{ flex: 1 }} />
          <button onClick={() => window.print()}>印刷 / PDF保存</button>
        </div>
        <div className="row" style={{ alignItems: "center", marginBottom: 12 }}>
          <span>期間</span>
          <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
          <span>〜</span>
          <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
          <button onClick={() => { setFrom(initial.from); setTo(initial.to); }}>当期全体</button>
          <button onClick={() => { setFrom(fy.from); setTo(monthRange().to); }}>期首〜当月末</button>
          <button onClick={() => { const m = monthRange(); setFrom(m.from); setTo(m.to); }}>当月</button>
          <span style={{ marginLeft: 12 }}>消費税</span>
          <select value={taxView} onChange={(e) => setTaxView(e.target.value as TaxView)}>
            <option value="settings">設定どおり</option>
            <option value="inclusive">税込で表示</option>
            <option value="exclusive">税抜で表示</option>
          </select>
        </div>
        {error && <div className="error">{error}</div>}
      </div>

      <div className="tb-sheet">
        <div className="tb-company">{client.name}</div>
        <div className="tb-title">残高試算表</div>
        <div className="tb-subtitle">{report}</div>
        <div className="tb-meta">
          <span>{periodLabel(from, to)}</span>
          <span>({data?.basis === "exclusive" ? "税抜" : "税込"}) (単位:円)</span>
        </div>
        <table className="tb">
          <thead>
            <tr>
              <th />
              <th className="num">前期残高</th>
              <th className="num">借方金額</th>
              <th className="num">貸方金額</th>
              <th className="num">期間残高</th>
              <th className="num">構成比</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r, i) => (
              <tr key={i} className={"tb-" + r.kind}>
                <td className="tb-label" style={{ paddingLeft: 6 + r.depth * 16 + (r.kind === "account" ? 8 : r.kind === "sub" ? 26 : 0) }}>{r.label}</td>
                {r.kind === "heading" ? (
                  <td colSpan={5} />
                ) : (
                  <>
                    <td className="num">{num(r.pre)}</td>
                    <td className="num">{num(r.dr)}</td>
                    <td className="num">{num(r.cr)}</td>
                    <td className="num">{num(r.bal)}</td>
                    <td className="num">{r.ratio === null ? "" : `${r.ratio.toFixed(1)}%`}</td>
                  </>
                )}
              </tr>
            ))}
            {rows.length === 0 && (
              <tr><td colSpan={6} className="empty">この期間の仕訳はありません</td></tr>
            )}
          </tbody>
        </table>
        <p className="sub no-print">
          {data?.basis === "exclusive"
            ? "税抜表示: 課税取引の消費税を仮払消費税・仮受消費税に分けています(インボイス未登録の仕入れで控除できない分は、費用などに含めています)。"
            : "税込表示: 消費税を科目に含めた金額です。"}
          {" "}前期残高は、集計開始日より前の仕訳(開始仕訳を含む)から計算します。
        </p>
      </div>
    </div>
  );
}
