import { useEffect, useMemo, useState } from "react";
import { save } from "@tauri-apps/plugin-dialog";
import { api, type Account, type Client, type Entry, type SubAccount, type TaxView, type TrialBalanceData } from "./api";
import { useNavState } from "./nav";
import Ledger, { type LedgerTarget } from "./Ledger";
import { buildTrialBalance, type Report } from "./tbLayout";
import { fiscalRange, monthRange, monthsInRange, parseYmd, periodLabel, tri, triPct, yearAgo, ymd } from "./util";

const num = tri;
/** 増減率(%)。前年が0のときは計算できないので空欄。マイナスは ▲ */
const changeRate = (cur: number, prev: number) => (prev === 0 ? "" : triPct(((cur - prev) / Math.abs(prev)) * 100));
const csvCell = (s: string) => (/[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s);

/** 月末の日付(YYYY-MM から) */
const monthEnd = (ym: string) => {
  const [y, m] = ym.split("-").map(Number);
  return ymd(new Date(y, m, 0));
};

/** 残高試算表。貸借対照表・損益計算書をタブで切り替え、月のチップで期間を選び、補助科目を開閉できる */
export default function TrialBalance({
  client,
  version,
  accounts,
  subs,
  entries,
  onEdit,
}: {
  client: Client;
  version: number;
  accounts: Account[];
  subs: SubAccount[];
  entries: Entry[];
  onEdit: (e: Entry) => void;
}) {
  const fy = fiscalRange(client.fiscal_end_month);
  // 既定は当期の1年間(会計期間が設定されていればその期間)
  const initial = client.period_from && client.period_to ? { from: client.period_from, to: client.period_to } : fy;
  const [from, setFrom] = useState(initial.from);
  const [to, setTo] = useState(initial.to);
  const [report, setReport] = useState<Report>("貸借対照表");
  const [data, setData] = useState<TrialBalanceData | null>(null);
  const [taxView, setTaxView] = useState<TaxView>("settings");
  const [showSubs, setShowSubs] = useState(true);
  // 閉じている科目(補助科目を隠す)
  const [collapsed, setCollapsed] = useState<Set<number>>(new Set());
  // 月のチップ: 1回目のクリックで開始月、2回目で終了月
  const [anchor, setAnchor] = useState<string | null>(null);
  const [error, setError] = useState("");
  // 前期比較(損益計算書のみ。前期の仕訳を取り込んであるとき)
  const [compare, setCompare] = useState(false);
  const [hasImportedPrior, setHasImportedPrior] = useState(false);
  const [prior, setPrior] = useState<TrialBalanceData | null>(null);
  // 元帳を開いているとき(試算表の数字から)
  const [ledger, setLedger] = useNavState<LedgerTarget | null>("tbLedger", null);

  useEffect(() => {
    api.priorYearStatus(client.id).then((s) => setHasImportedPrior(s.rows > 0)).catch(() => setHasImportedPrior(false));
  }, [client.id, version]);
  // 前期の仕訳が入っていれば、損益計算書も貸借対照表も比較できる。損益計算書は、前期比較用に取り込んだ月別の集計でも比較できる
  const hasRealPrior = useMemo(
    () => !!from && !!to && entries.some((e) => e.source !== "ics_opening" && e.date >= yearAgo(from) && e.date <= yearAgo(to)),
    [entries, from, to],
  );
  const hasPrior = report === "損益計算書" ? hasImportedPrior || hasRealPrior : hasRealPrior;
  const comparing = compare && hasPrior;
  useEffect(() => {
    if (!comparing || !from || !to) {
      setPrior(null);
      return;
    }
    const fyStart = fiscalRange(client.fiscal_end_month, parseYmd(from)).from;
    api.priorYearTrialBalance(client.id, fyStart, from, to, taxView).then(setPrior).catch((e) => setError(String(e)));
  }, [comparing, client.id, client.fiscal_end_month, from, to, version, taxView]);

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

  // 前期のデータに補助科目の内訳があるか(ないときは、補助科目の行の前年同期は出さない)
  const priorHasSubs = !!prior && prior.rows.some((r) => r.sub_id !== null);
  const rows = useMemo(() => (data ? buildTrialBalance(report, data, comparing ? prior : null) : []), [data, report, prior, comparing]);
  const subParents = useMemo(
    () => rows.filter((r) => r.hasSubs && r.accountId !== undefined).map((r) => r.accountId as number),
    [rows],
  );
  const visible = rows.filter((r) => {
    if (r.kind !== "sub") return true;
    if (!showSubs) return false;
    return r.parent === undefined || !collapsed.has(r.parent);
  });

  // 月のチップ
  const months = useMemo(() => monthsInRange(initial.from, initial.to), [initial.from, initial.to]);
  const fromM = from.slice(0, 7);
  const toM = to.slice(0, 7);
  const setRange = (a: string, b: string) => {
    setFrom(a + "-01");
    setTo(monthEnd(b));
  };
  const pickMonth = (m: string) => {
    if (anchor === null) {
      setAnchor(m);
      setRange(m, m);
    } else {
      setRange(m >= anchor ? anchor : m, m >= anchor ? m : anchor);
      setAnchor(null);
    }
  };

  const toggleOne = (id: number) =>
    setCollapsed((c) => {
      const n = new Set(c);
      if (n.has(id)) n.delete(id);
      else n.add(id);
      return n;
    });

  const exportCsv = async () => {
    const path = await save({
      defaultPath: `${client.name}_${report}_${from}_${to}.csv`,
      filters: [{ name: "CSV", extensions: ["csv"] }],
    });
    if (!path) return;
    const lines = [(comparing ? ["科目", "期間残高", "構成比", "前年同期", "前年構成比", "増減", "増減率"] : ["科目", "前期残高", "借方金額", "貸方金額", "期間残高", "構成比"]).join(",")];
    for (const r of visible) {
      if (r.kind === "heading") continue;
      const label = r.kind === "sub" ? "　" + r.label : r.label;
      const ratio = r.ratio === null ? "" : `${r.ratio.toFixed(1)}%`;
      lines.push(
        (comparing
          ? [csvCell(label), r.bal, ratio, r.prev ?? 0, r.prevRatio == null ? "" : `${r.prevRatio.toFixed(1)}%`, r.bal - (r.prev ?? 0), changeRate(r.bal, r.prev ?? 0)]
          : [csvCell(label), r.pre, r.dr, r.cr, r.bal, ratio]
        ).join(","),
      );
    }
    try {
      await api.saveTextFile(path, lines.join("\r\n") + "\r\n");
    } catch (e) {
      setError(String(e));
    }
  };

  if (ledger) {
    return (
      <Ledger client={client} accounts={accounts} subs={subs} entries={entries} version={version} target={ledger} onBack={() => setLedger(null)} onEdit={onEdit} />
    );
  }

  /** 科目・補助科目の行の数字を、元帳へのリンクにする(科目に結びつかない行はそのまま) */
  const cell = (r: (typeof visible)[number], v: number) => {
    const aid = r.kind === "account" ? r.accountId : r.kind === "sub" ? r.parent : undefined;
    if (aid === undefined) return num(v);
    return (
      <a
        className="tb-link"
        title="元帳を見る"
        onClick={() => setLedger({ accountId: aid, subId: r.kind === "sub" ? r.subId : undefined, from, to, taxView })}
      >
        {num(v)}
      </a>
    );
  };

  return (
    <div>
      <div className="no-print">
        <div className="mf-tabs">
          {(["貸借対照表", "損益計算書"] as Report[]).map((r) => (
            <button key={r} className={report === r ? "on" : ""} onClick={() => setReport(r)}>{r}</button>
          ))}
        </div>

        <div className="mf-card">
          <div className="row" style={{ alignItems: "center", flexWrap: "wrap" }}>
            <b>選択期間</b>
            <span>{periodLabel(from, to)}</span>
            <div className="mf-chips" title="1回目のクリックで開始月、2回目で終了月を選びます">
              {months.map((m) => (
                <button key={m} className={m >= fromM && m <= toM ? "in" : ""} onClick={() => pickMonth(m)}>
                  {Number(m.slice(5))}
                </button>
              ))}
            </div>
            <button onClick={() => { setFrom(initial.from); setTo(initial.to); setAnchor(null); }}>当期全体</button>
            <button onClick={() => { setFrom(fy.from); setTo(monthRange().to); setAnchor(null); }}>期首〜当月末</button>
          </div>
          <div className="row" style={{ alignItems: "center", flexWrap: "wrap", marginTop: 8 }}>
            <span>日付で指定</span>
            <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
            <span>〜</span>
            <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
            <label className="mf-check">
              <input type="checkbox" checked={showSubs} onChange={(e) => setShowSubs(e.target.checked)} />
              補助科目を表示
            </label>
            <b style={{ marginLeft: 10 }}>消費税</b>
            {([["settings", "設定どおり"], ["exclusive", "税抜"], ["inclusive", "税込"]] as [TaxView, string][]).map(([v, l]) => (
              <label key={v} className="mf-check">
                <input type="radio" name="tb-tax" checked={taxView === v} onChange={() => setTaxView(v)} />
                {l}
              </label>
            ))}
            <label
              className="mf-check"
              title={hasPrior ? "" : report === "損益計算書" ? "前期の仕訳を入れるか、ICSタブの「6-2」で前期の仕訳を取り込むと使えます" : "前期の仕訳を入れると使えます"}
            >
              <input type="checkbox" checked={compare} disabled={!hasPrior} onChange={(e) => setCompare(e.target.checked)} />
              前年同期と比較
            </label>
            <span style={{ flex: 1 }} />
            <button onClick={exportCsv}>CSV出力</button>
            <button onClick={() => window.print()}>印刷 / PDF保存</button>
          </div>
        </div>

        {/* 貸借対照表と損益計算書で、下のタイトルの位置が動かないよう、補助科目がなくても同じ高さを空けておく */}
        <div className="mf-links" style={{ minHeight: 22, visibility: showSubs && subParents.length > 0 ? "visible" : "hidden" }}>
          <a onClick={() => setCollapsed(new Set())}>補助科目をすべて開く</a>
          <span> / </span>
          <a onClick={() => setCollapsed(new Set(subParents))}>補助科目をすべて閉じる</a>
        </div>
        {error && <div className="error">{error}</div>}
      </div>

      <div className="tb-sheet">
        {/* 顧問先名と「残高試算表」は、印刷・PDFのときだけ、帳票の見出しとして出す */}
        <div className="print-only">
          <div className="tb-company">{client.name}</div>
          <div className="tb-title">残高試算表</div>
        </div>
        <div className="tb-subtitle">{report}</div>
        <div className="tb-meta">
          <span>{periodLabel(from, to)}</span>
          <span>({data?.basis === "exclusive" ? "税抜" : "税込"}) (単位:円)</span>
        </div>
        <table className="tb" style={comparing ? { tableLayout: "fixed", width: "100%" } : undefined}>
          {comparing && (
            <colgroup>
              <col />
              {/* 期間残高・前年同期・増減は同じ幅、構成比・前年構成比・増減率は同じ幅 */}
              {[110, 90, 110, 90, 110, 90].map((w, i) => (
                <col key={i} style={{ width: w }} />
              ))}
            </colgroup>
          )}
          <thead>
            <tr>
              <th />
              {!comparing && <th className="num">前期残高</th>}
              {!comparing && <th className="num">借方金額</th>}
              {!comparing && <th className="num">貸方金額</th>}
              <th className="num">期間残高</th>
              <th className="num">構成比</th>
              {comparing && <th className="num">前年同期</th>}
              {comparing && <th className="num">前年構成比</th>}
              {comparing && <th className="num">増減</th>}
              {comparing && <th className="num">増減率</th>}
            </tr>
          </thead>
          <tbody>
            {visible.map((r, i) => (
              <tr key={i} className={"tb-" + r.kind}>
                <td className="tb-label" style={{ paddingLeft: 6 + r.depth * 16 + (r.kind === "account" ? 8 : r.kind === "sub" ? 26 : 0) }}>
                  {r.kind === "account" && showSubs && r.hasSubs && r.accountId !== undefined ? (
                    <span className="tb-chev" onClick={() => toggleOne(r.accountId as number)} title="補助科目を開閉">
                      {collapsed.has(r.accountId) ? "▶" : "▼"}
                    </span>
                  ) : null}
                  {(r.kind === "account" && r.accountId !== undefined) || (r.kind === "sub" && r.parent !== undefined) ? (
                    <a
                      className="tb-link"
                      title="元帳を見る"
                      onClick={() =>
                        setLedger({
                          accountId: r.kind === "account" ? r.accountId : r.parent,
                          subId: r.kind === "sub" ? r.subId : undefined,
                          from,
                          to,
                          taxView,
                        })
                      }
                    >
                      {r.label}
                    </a>
                  ) : (
                    r.label
                  )}
                </td>
                {r.kind === "heading" ? (
                  <td colSpan={comparing ? 6 : 5} />
                ) : (
                  <>
                    {!comparing && <td className="num">{num(r.pre)}</td>}
                    {!comparing && <td className="num">{cell(r, r.dr)}</td>}
                    {!comparing && <td className="num">{cell(r, r.cr)}</td>}
                    <td className="num">{cell(r, r.bal)}</td>
                    <td className="num">{r.ratio === null ? "" : triPct(r.ratio)}</td>
                    {comparing && <td className="num">{r.kind === "sub" && (!priorHasSubs || r.parent === undefined) ? "" : num(r.prev ?? 0)}</td>}
                    {comparing && <td className="num">{r.prevRatio == null ? "" : triPct(r.prevRatio)}</td>}
                    {comparing && <td className="num">{r.kind === "sub" && (!priorHasSubs || r.parent === undefined) ? "" : num(r.bal - (r.prev ?? 0))}</td>}
                    {comparing && <td className="num">{r.kind === "sub" && (!priorHasSubs || r.parent === undefined) ? "" : changeRate(r.bal, r.prev ?? 0)}</td>}
                  </>
                )}
              </tr>
            ))}
            {visible.length === 0 && (
              <tr><td colSpan={comparing ? 7 : 6} className="empty">この期間の仕訳はありません</td></tr>
            )}
          </tbody>
        </table>
        <p className="sub no-print">
          {data?.basis === "exclusive"
            ? "税抜表示: 課税取引の消費税を仮払消費税・仮受消費税に分けています(インボイス未登録の仕入れで控除できない分は、費用などに含めています)。"
            : "税込表示: 消費税を科目に含めた金額です。"}
          {" "}前期残高は、集計開始日より前の仕訳(開始仕訳を含む)から計算します。
          {comparing && report === "貸借対照表" && " 前年同期は、1年前の同じ日付(期間の末日)時点の残高です。前期の仕訳(開始仕訳を含む)から、今期と同じ消費税の表示で計算します。"}
          {comparing && report === "損益計算書" && " 前年同期は、事業年度の初めから期間の末日までの、1年前の同じ範囲の残高です。前期の仕訳が入っていればそれで集計し(今期と同じ消費税の表示)、なければ、前期比較用に取り込んだ月別の集計(税込・補助科目の比較なし)を使います。"}
        </p>
      </div>
    </div>
  );
}
