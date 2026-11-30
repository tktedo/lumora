import { Fragment, useEffect, useMemo, useState } from "react";
import { save } from "@tauri-apps/plugin-dialog";
import { api, type Account, type Client, type Entry, type LedgerData, type SubAccount, type TaxView } from "./api";
import { natureOf } from "./tbLayout";
import { fiscalRange, parseYmd, periodLabel, rateText, TAX_CODES, tri, yen } from "./util";

const PAGE_SIZES = [50, 100, 200];

/** 税区分の表示(例: 課税仕入 10%)。税区分がない行は空 */
const taxText = (code: string, rate: number, date?: string) => {
  if (!code) return "";
  if (code === "out_of_scope") return "対象外";
  const label = TAX_CODES.find((t) => t.code === code)?.label ?? code;
  return rate > 0 ? `${label} ${rateText(rate, date)}` : label;
};

/** 元帳を開く対象(試算表のリンクなどから渡す) */
export type LedgerTarget = {
  accountId?: number;
  /** 未指定=すべての補助科目 / -1=補助科目なし */
  subId?: number;
  from?: string;
  to?: string;
  taxView?: TaxView;
};

const csvCell = (s: string) => (/[",\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s);

/** 総勘定元帳。科目を選び、期間内の明細と残高の推移を見る。試算表と同じ集計なので、合計が一致する */
export default function Ledger({
  client,
  accounts,
  subs,
  entries,
  version,
  target,
  onBack,
  onEdit,
}: {
  client: Client;
  accounts: Account[];
  subs: SubAccount[];
  entries: Entry[];
  version: number;
  target?: LedgerTarget;
  /** 試算表から開いたときの「戻る」 */
  onBack?: () => void;
  onEdit?: (e: Entry) => void;
}) {
  const fy = fiscalRange(client.fiscal_end_month);
  const initial = client.period_from && client.period_to ? { from: client.period_from, to: client.period_to } : fy;
  const [accountId, setAccountId] = useState<number | null>(target?.accountId ?? null);
  const [subId, setSubId] = useState<number | null>(target?.subId ?? null);
  const [from, setFrom] = useState(target?.from ?? initial.from);
  const [to, setTo] = useState(target?.to ?? initial.to);
  const [taxView, setTaxView] = useState<TaxView>(target?.taxView ?? "settings");
  const [data, setData] = useState<LedgerData[] | null>(null);
  const [error, setError] = useState("");
  // 絞り込み(残高は期間全体で計算したまま、表示する行だけを絞る)
  const [keyword, setKeyword] = useState("");
  const [rangeMode, setRangeMode] = useState(false);
  const [amountMin, setAmountMin] = useState("");
  const [amountMax, setAmountMax] = useState("");
  const [taxFilter, setTaxFilter] = useState("");
  const [counterFilter, setCounterFilter] = useState("");
  const [closingFilter, setClosingFilter] = useState<"include" | "exclude" | "only">("include");
  const [pageSize, setPageSize] = useState(200);
  const [page, setPage] = useState(1);

  const account = accounts.find((a) => a.id === accountId);
  const accSubs = useMemo(() => subs.filter((s) => s.account_id === accountId), [subs, accountId]);

  // 科目を選ばないときは、動きのあるすべての科目の元帳を出す
  useEffect(() => {
    if (!from || !to) {
      setData(null);
      return;
    }
    const fyStart = fiscalRange(client.fiscal_end_month, parseYmd(from)).from;
    let alive = true;
    const req =
      accountId === null
        ? api.generalLedgerAll(client.id, fyStart, from, to, taxView)
        : api.generalLedger(client.id, accountId, subId, fyStart, from, to, taxView).then((d) => [d]);
    req
      .then((d) => {
        if (!alive) return;
        setData(d);
        setError("");
      })
      .catch((e) => alive && setError(String(e)));
    return () => {
      alive = false;
    };
  }, [client.id, client.fiscal_end_month, accountId, subId, from, to, taxView, version]);

  const entryById = useMemo(() => new Map(entries.map((e) => [e.id, e])), [entries]);

  // 科目ごとの残高(科目の性質に合わせて、借方科目は借方−貸方、貸方科目は貸方−借方)
  const views = useMemo(
    () =>
      (data ?? []).map((d) => {
        const sign = natureOf(d.report, d.category) === "dr" ? 1 : -1;
        const pre = sign * (d.pre_dr - d.pre_cr);
        let bal = pre;
        const lines = d.rows.map((r) => {
          bal += sign * (r.dr - r.cr);
          return { ...r, bal };
        });
        return { data: d, pre, lines, end: bal };
      }),
    [data],
  );
  type LView = (typeof views)[number];
  type LLine = LView["lines"][number];

  const filterActive = keyword.trim() !== "" || amountMin !== "" || taxFilter !== "" || counterFilter !== "" || closingFilter !== "include";
  // 絞り込んだ明細(科目ごと)
  const filteredViews = useMemo(() => {
    const kw = keyword.trim();
    const min = amountMin === "" ? null : Number(amountMin);
    const max = rangeMode ? (amountMax === "" ? null : Number(amountMax)) : min;
    return views.map((v) => ({
      v,
      lines: v.lines.filter((r) => {
        if (kw && !r.description.includes(kw)) return false;
        const amt = r.dr || r.cr;
        if (min !== null && amt < min) return false;
        if (max !== null && amt > max) return false;
        if (taxFilter && r.tax_code !== taxFilter) return false;
        if (counterFilter && r.counter !== counterFilter) return false;
        const closing = entryById.get(r.entry_id)?.closing ?? false;
        if (closingFilter === "exclude" && closing) return false;
        if (closingFilter === "only" && !closing) return false;
        return true;
      }),
    }));
  }, [views, keyword, amountMin, amountMax, rangeMode, taxFilter, counterFilter, closingFilter, entryById]);

  // 表に並べる行(科目をまたいで1列にして、ページで区切る)。動きのない科目は、絞り込んでいないときだけ、前期繰越と合計の行を出す
  const flat = useMemo(() => {
    const out: { v: LView; row: LLine | null; first: boolean; last: boolean; lines: LLine[] }[] = [];
    for (const { v, lines } of filteredViews) {
      if (lines.length === 0) {
        if (!filterActive) out.push({ v, row: null, first: true, last: true, lines });
        continue;
      }
      lines.forEach((row, i) => out.push({ v, row, first: i === 0, last: i === lines.length - 1, lines }));
    }
    return out;
  }, [filteredViews, filterActive]);
  const all = accountId === null;
  const pages = Math.max(1, Math.ceil(flat.length / pageSize));
  const curPage = Math.min(page, pages);
  const shown = flat.slice((curPage - 1) * pageSize, curPage * pageSize);
  const rowCount = filteredViews.reduce((a, x) => a + x.lines.length, 0);
  const counters = useMemo(() => [...new Set((data ?? []).flatMap((d) => d.rows.map((r) => r.counter)).filter(Boolean))], [data]);
  const clearFilters = () => {
    setKeyword(""); setRangeMode(false); setAmountMin(""); setAmountMax("");
    setTaxFilter(""); setCounterFilter(""); setClosingFilter("include"); setPage(1);
  };
  const sum = (lines: LLine[], k: "dr" | "cr") => lines.reduce((a, r) => a + r[k], 0);

  const exportCsv = async () => {
    if (!data) return;
    const label = all ? "全科目" : data[0]?.name ?? "";
    const path = await save({
      defaultPath: `${client.name}_元帳_${label}_${from}_${to}.csv`,
      filters: [{ name: "CSV", extensions: ["csv"] }],
    });
    if (!path) return;
    const lines = [["勘定科目", "取引No", "日付", "補助科目", "税区分", "相手科目", "相手補助科目", "相手税区分", "摘要", "借方金額", "貸方金額", "残高"].join(",")];
    for (const { v, lines: ls } of filteredViews) {
      if (ls.length === 0 && filterActive) continue;
      const n = csvCell(v.data.name);
      lines.push([n, "", "", "", "", "", "", "", "前期繰越", "", "", v.pre].join(","));
      for (const r of ls) {
        lines.push([
          n, r.entry_id, r.date, csvCell(r.sub_name ?? ""), csvCell(taxText(r.tax_code, r.tax_rate, r.date)), csvCell(r.counter), csvCell(r.counter_sub ?? ""),
          csvCell(taxText(r.counter_tax_code, r.counter_tax_rate, r.date)), csvCell(r.description), r.dr || "", r.cr || "", r.bal,
        ].join(","));
      }
      lines.push([n, "", "", "", "", "", "", "", filterActive ? "合計(絞り込み)" : "合計", sum(ls, "dr"), sum(ls, "cr"), v.end].join(","));
    }
    try {
      await api.saveTextFile(path, lines.join("\r\n") + "\r\n");
    } catch (e) {
      setError(String(e));
    }
  };

  const pickAccount = (id: string) => {
    setAccountId(id === "" ? null : Number(id));
    setSubId(null);
    setCounterFilter("");
    setPage(1);
  };

  return (
    <div>
      <div className="no-print">
        {onBack && (
          <div className="mf-links" style={{ marginBottom: 6 }}>
            <a onClick={onBack}>← 試算表に戻る</a>
          </div>
        )}
        <div className="mf-card">
          <div className="row" style={{ alignItems: "center", flexWrap: "wrap" }}>
            <b>勘定科目</b>
            <select value={accountId ?? ""} onChange={(e) => pickAccount(e.target.value)}>
              <option value="">すべての科目</option>
              {(["貸借対照表", "損益計算書"] as const).map((rep) => (
                <optgroup key={rep} label={rep}>
                  {accounts.filter((a) => a.report === rep).map((a) => (
                    <option key={a.id} value={a.id}>{a.name}</option>
                  ))}
                </optgroup>
              ))}
            </select>
            {!all && accSubs.length > 0 && (
              <>
                <b>補助科目</b>
                <select value={subId === null ? "" : subId} onChange={(e) => setSubId(e.target.value === "" ? null : Number(e.target.value))}>
                  <option value="">すべて</option>
                  <option value={-1}>補助科目なし</option>
                  {accSubs.map((s) => (
                    <option key={s.id} value={s.id}>{s.name}</option>
                  ))}
                </select>
              </>
            )}
          </div>
          <div className="row" style={{ alignItems: "center", flexWrap: "wrap", marginTop: 8 }}>
            <span>期間</span>
            <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
            <span>〜</span>
            <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
            <button onClick={() => { setFrom(initial.from); setTo(initial.to); }}>当期全体</button>
            <b style={{ marginLeft: 10 }}>消費税</b>
            {([["settings", "設定どおり"], ["exclusive", "税抜"], ["inclusive", "税込"]] as [TaxView, string][]).map(([v, l]) => (
              <label key={v} className="mf-check">
                <input type="radio" name="lg-tax" checked={taxView === v} onChange={() => setTaxView(v)} />
                {l}
              </label>
            ))}
          </div>
          <div className="row" style={{ alignItems: "center", flexWrap: "wrap", marginTop: 8 }}>
            <span>摘要</span>
            <input value={keyword} onChange={(e) => { setKeyword(e.target.value); setPage(1); }} placeholder="キーワード" />
            <span>金額</span>
            <input type="number" value={amountMin} onChange={(e) => { setAmountMin(e.target.value); setPage(1); }} style={{ width: 110 }} />
            {rangeMode && (
              <>
                <span>〜</span>
                <input type="number" value={amountMax} onChange={(e) => { setAmountMax(e.target.value); setPage(1); }} style={{ width: 110 }} />
              </>
            )}
            <label className="mf-check">
              <input type="checkbox" checked={rangeMode} onChange={(e) => { setRangeMode(e.target.checked); setPage(1); }} />
              範囲指定
            </label>
            <span>税区分</span>
            <select value={taxFilter} onChange={(e) => { setTaxFilter(e.target.value); setPage(1); }}>
              <option value="">全て</option>
              {TAX_CODES.map((t) => (
                <option key={t.code} value={t.code}>{t.label}</option>
              ))}
            </select>
            <span>相手科目</span>
            <select value={counterFilter} onChange={(e) => { setCounterFilter(e.target.value); setPage(1); }}>
              <option value="">全て</option>
              {counters.map((c) => (
                <option key={c} value={c}>{c}</option>
              ))}
            </select>
            <span>決算整理</span>
            <select value={closingFilter} onChange={(e) => { setClosingFilter(e.target.value as typeof closingFilter); setPage(1); }}>
              <option value="include">含む</option>
              <option value="exclude">除く</option>
              <option value="only">のみ</option>
            </select>
            <button onClick={clearFilters}>クリア</button>
            <span style={{ flex: 1 }} />
            <button onClick={exportCsv} disabled={!data}>CSV出力</button>
            <button onClick={() => window.print()} disabled={!data}>印刷 / PDF保存</button>
          </div>
        </div>
        {error && <div className="error">{error}</div>}
      </div>

      <div className="tb-sheet" style={{ maxWidth: 1300 }}>
        <div className="tb-company">{client.name}</div>
        <div className="tb-title">総勘定元帳</div>
        <div className="tb-subtitle">
          {all ? "すべての科目" : data?.[0]?.name ?? account?.name ?? ""}
          {!all && accSubs.length > 0 && subId !== null && ` / ${subId === -1 ? "補助科目なし" : accSubs.find((s) => s.id === subId)?.name ?? ""}`}
        </div>
        <div className="tb-meta">
          <span>{periodLabel(from, to)}</span>
          <span>(単位:円)</span>
        </div>
        {data && pages > 1 && (
          <div className="no-print row" style={{ alignItems: "center", margin: "6px 0" }}>
            <button disabled={curPage <= 1} onClick={() => setPage(curPage - 1)}>‹ 前</button>
            <span>{curPage} / {pages} ページ({rowCount}件)</span>
            <button disabled={curPage >= pages} onClick={() => setPage(curPage + 1)}>次 ›</button>
            <select value={pageSize} onChange={(e) => { setPageSize(Number(e.target.value)); setPage(1); }}>
              {PAGE_SIZES.map((n) => (
                <option key={n} value={n}>{n}件/ページ</option>
              ))}
            </select>
          </div>
        )}
        <table className="tb lg">
          <thead>
            <tr>
              <th>取引No<br />日付</th>
              <th>補助科目</th>
              <th>税区分</th>
              <th>相手科目<br />相手補助科目</th>
              <th>相手税区分</th>
              <th>摘要</th>
              <th className="num">借方金額</th>
              <th className="num">貸方金額</th>
              <th className="num">残高</th>
              <th className="no-print">証憑</th>
              <th className="no-print">編集</th>
            </tr>
          </thead>
          <tbody>
            {shown.map((it, i) => {
              const prev = shown[i - 1];
              const newAccount = !prev || prev.v !== it.v;
              const { v, row } = it;
              const entry = row ? entryById.get(row.entry_id) : undefined;
              return (
                <Fragment key={i}>
                  {all && newAccount && (
                    <tr className="tb-heading">
                      <td colSpan={11}>{v.data.name}</td>
                    </tr>
                  )}
                  {it.first && (
                    <tr className="tb-sub">
                      <td colSpan={5} />
                      <td>前期繰越</td>
                      <td className="num" />
                      <td className="num" />
                      <td className="num">{tri(v.pre)}</td>
                      <td className="no-print" colSpan={2} />
                    </tr>
                  )}
                  {row && (
                    <tr>
                      <td style={{ whiteSpace: "nowrap" }}>
                        <div>{row.entry_id}</div>
                        <div>{row.date}{entry?.closing ? "(決)" : ""}</div>
                      </td>
                      <td>{row.sub_name ?? ""}</td>
                      <td>{taxText(row.tax_code, row.tax_rate, row.date)}</td>
                      <td>
                        <div>{row.counter}</div>
                        {row.counter_sub && <div className="sub">{row.counter_sub}</div>}
                      </td>
                      <td>{taxText(row.counter_tax_code, row.counter_tax_rate, row.date)}</td>
                      <td>{row.description}</td>
                      <td className="num">{row.dr ? yen(row.dr) : ""}</td>
                      <td className="num">{row.cr ? yen(row.cr) : ""}</td>
                      <td className="num">{tri(row.bal)}</td>
                      <td className="no-print" style={{ textAlign: "center" }}>{entry?.evidence_id ? "📎" : ""}</td>
                      <td className="no-print">
                        {onEdit && entry && <button onClick={() => onEdit(entry)} title="この仕訳を開く">通常</button>}
                      </td>
                    </tr>
                  )}
                  {it.last && (
                    <tr className="tb-total">
                      <td colSpan={5} />
                      <td>{filterActive ? "合計(絞り込み)" : "合計"}</td>
                      <td className="num">{yen(sum(it.lines, "dr"))}</td>
                      <td className="num">{yen(sum(it.lines, "cr"))}</td>
                      <td className="num">{tri(v.end)}</td>
                      <td className="no-print" colSpan={2} />
                    </tr>
                  )}
                </Fragment>
              );
            })}
            {data && flat.length === 0 && (
              <tr><td colSpan={11} className="empty">この期間の動きはありません</td></tr>
            )}
          </tbody>
        </table>
        <p className="sub no-print">試算表と同じ集計です(借方・貸方の合計と期末残高は、試算表の数字に一致します)。「通常」ボタンで、その仕訳を開きます。絞り込んでも、残高は期間全体の累計のままです。</p>
      </div>
    </div>
  );
}
