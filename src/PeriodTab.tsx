import type { Client, Entry } from "./api";
import { fyLabel, type PeriodOption } from "./util";

/** 会計期間の一覧。期をクリックすると、帳簿・試算表・決算書などの表示がその期に切り替わる */
export default function PeriodTab({
  client,
  periods,
  viewFrom,
  entries,
  locked,
  onPick,
  onGo,
}: {
  client: Client;
  periods: PeriodOption[];
  viewFrom: string;
  entries: Entry[];
  /** 締めた日付(この日付までの期は締め済み) */
  locked: string | null;
  onPick: (from: string) => void;
  /** 期を選んだあとに開く画面 */
  onGo: (tab: "journal" | "tb" | "fs") => void;
}) {
  const count = (p: PeriodOption) => entries.filter((e) => e.source !== "ics_opening" && e.date >= p.from && e.date <= p.to).length;
  return (
    <div>
      <h3 style={{ marginTop: 0 }}>会計期間</h3>
      <p className="sub">期を選ぶと、仕訳帳・総勘定元帳・試算表・決算書などの表示が、その期に切り替わります。過去の期は表示専用で、入力・確認などは、いまの会計期間で行います。</p>
      <table className="tb" style={{ maxWidth: 820 }}>
        <thead>
          <tr>
            <th>期</th>
            <th>会計期間</th>
            <th className="num">仕訳数</th>
            <th>状態</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {periods.map((p) => {
            const on = p.from === viewFrom;
            const closed = !!locked && locked >= p.to;
            return (
              <tr key={p.from} style={on ? { background: "#eaf1ff" } : undefined}>
                <td style={{ whiteSpace: "nowrap" }}>
                  <a className="tb-link" onClick={() => onPick(p.from)}>{fyLabel(p.fy, client)}</a>
                </td>
                <td style={{ whiteSpace: "nowrap" }}>{p.from} 〜 {p.to}</td>
                <td className="num">{count(p).toLocaleString("ja-JP")}</td>
                <td>
                  {p.current ? "今期" : "過去の期"}
                  {closed && " ・締め済み"}
                  {on && " ・表示中"}
                </td>
                <td style={{ whiteSpace: "nowrap" }}>
                  {on ? (
                    <>
                      <button onClick={() => onGo("journal")}>仕訳帳</button>{" "}
                      <button onClick={() => onGo("tb")}>試算表</button>{" "}
                      <button onClick={() => onGo("fs")}>決算書</button>
                    </>
                  ) : (
                    <button onClick={() => onPick(p.from)}>この期を表示</button>
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
