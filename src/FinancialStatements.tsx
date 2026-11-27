import { useEffect, useMemo, useState } from "react";
import { api, type Client, type FsLine, type Statements, type TaxView } from "./api";
import { clientPeriod } from "./util";

type Doc = "bs" | "pl" | "sga";

const DOC_LABEL: Record<Doc, string> = { bs: "貸借対照表", pl: "損益計算書", sga: "販売費及び一般管理費の内訳" };
const SOLE_LABEL: Record<Doc, string> = { bs: "貸借対照表(青色申告決算書)", pl: "損益計算書(青色申告決算書)", sga: "経費の内訳" };

/** マイナスは△で表す */
const money = (n: number | null) => (n === null ? "" : n < 0 ? `△${(-n).toLocaleString("ja-JP")}` : n.toLocaleString("ja-JP"));

const jpDate = (d: string) => {
  if (!d) return "";
  const [y, m, day] = d.split("-").map(Number);
  const era = y >= 2019 ? `令和${y - 2018}` : `平成${y - 1988}`;
  return `${era}年${m}月${day}日`;
};

function Cells({ line, sole }: { line?: FsLine; sole?: boolean }) {
  if (!line) return sole ? <><td /><td /><td /></> : <><td /><td /></>;
  return (
    <>
      <td className={"fs-label fs-" + line.kind} style={{ paddingLeft: 6 + line.level * 16 }}>{line.label}</td>
      {sole && <td className={"num fs-" + line.kind}>{line.kind === "heading" ? "" : money(line.opening ?? null)}</td>}
      <td className={"num fs-" + line.kind}>{money(line.amount)}</td>
    </>
  );
}

/** 勘定式の貸借対照表: 左右の合計行が同じ高さになるように、短い側に空行を入れる */
function alignBottom(left: FsLine[], right: FsLine[]): [(FsLine | undefined)[], (FsLine | undefined)[]] {
  const n = Math.max(left.length, right.length);
  const pad = (side: FsLine[]): (FsLine | undefined)[] => {
    const filler = Array.from({ length: n - side.length }, () => undefined);
    return [...side.slice(0, -1), ...filler, side[side.length - 1]];
  };
  return [pad(left), pad(right)];
}

export default function FinancialStatements({ client, version }: { client: Client; version: number }) {
  const sole = client.kind === "個人";
  const LABEL = sole ? SOLE_LABEL : DOC_LABEL;
  const fy = clientPeriod(client);
  const [from, setFrom] = useState(fy.from);
  const [to, setTo] = useState(fy.to);
  const [doc, setDoc] = useState<Doc>("bs");
  const [taxView, setTaxView] = useState<TaxView>("settings");
  const [data, setData] = useState<Statements | null>(null);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!from || !to) return;
    api
      .financialStatements(client.id, from, to, taxView)
      .then((d) => {
        setData(d);
        setError("");
      })
      .catch((e) => setError(String(e)));
  }, [client.id, from, to, taxView, version]);

  const bs = useMemo(() => (data ? alignBottom(data.bs_left, data.bs_right) : null), [data]);

  return (
    <div>
      <div className="no-print">
        <div className="row" style={{ alignItems: "center", marginBottom: 8 }}>
          {(Object.keys(LABEL) as Doc[]).map((d) => (
            <button key={d} className={doc === d ? "toggle on" : "toggle"} onClick={() => setDoc(d)}>{LABEL[d]}</button>
          ))}
          <span style={{ flex: 1 }} />
          <button onClick={() => window.print()}>印刷 / PDF保存</button>
        </div>
        <div className="row" style={{ alignItems: "center", marginBottom: 12 }}>
          <span>決算期</span>
          <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
          <span>〜</span>
          <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
          <button onClick={() => { setFrom(fy.from); setTo(fy.to); }}>今期</button>
          {client.period_from && <button onClick={() => { setFrom(client.period_from); setTo(client.period_to); }}>会計期間</button>}
          <span style={{ marginLeft: 12 }}>消費税</span>
          <select value={taxView} onChange={(e) => setTaxView(e.target.value as TaxView)}>
            <option value="settings">設定どおり</option>
            <option value="inclusive">税込で表示</option>
            <option value="exclusive">税抜で表示</option>
          </select>
        </div>
        {error && <div className="error">{error}</div>}
        {data && data.warnings.length > 0 && (
          <div className="banner warn">
            <b>決算書を出す前に確認してください</b>
            <ul style={{ margin: "4px 0 0 18px", padding: 0 }}>
              {data.warnings.map((w, i) => <li key={i}>{w}</li>)}
            </ul>
          </div>
        )}
        {sole && (
          <div className="banner">個人事業主用の表示です(青色申告決算書の損益計算書・貸借対照表の形)。税務署への提出用の様式そのものではありません。月別売上・減価償却費の計算・青色申告特別控除の適用は未対応です。</div>
        )}
      </div>

      {data && (
        <div className="tb-sheet fs-sheet">
          <div className="tb-company">{client.name}</div>
          <div className="tb-title" style={{ width: sole ? 420 : doc === "sga" ? 360 : 200 }}>{LABEL[doc]}</div>
          <div className="tb-subtitle">
            {doc === "bs" ? `${jpDate(to)}現在` : `自 ${jpDate(from)} 至 ${jpDate(to)}`}
          </div>
          <div className="tb-meta">
            <span />
            <span>({data.basis === "exclusive" ? "税抜" : "税込"}) (単位:円)</span>
          </div>

          {doc === "bs" && bs && (
            <table className="fs fs-bs">
              {sole && (
                <thead>
                  <tr>
                    <th /><th className="num">期首</th><th className="num">期末</th><td className="fs-gap" />
                    <th /><th className="num">期首</th><th className="num">期末</th>
                  </tr>
                </thead>
              )}
              <tbody>
                {bs[0].map((l, i) => (
                  <tr key={i}>
                    <Cells line={l} sole={sole} />
                    <td className="fs-gap" />
                    <Cells line={bs[1][i]} sole={sole} />
                  </tr>
                ))}
              </tbody>
            </table>
          )}

          {doc === "pl" && (
            <table className="fs fs-pl">
              <tbody>
                {data.pl.map((l, i) => (
                  <tr key={i}><Cells line={l} /></tr>
                ))}
              </tbody>
            </table>
          )}

          {doc === "sga" && (
            <table className="fs fs-pl">
              <tbody>
                {data.sga.map((l, i) => (
                  <tr key={i}><Cells line={l} /></tr>
                ))}
              </tbody>
            </table>
          )}
        </div>
      )}
    </div>
  );
}
