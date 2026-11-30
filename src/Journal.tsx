import { useEffect, useMemo, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { api, type Account, type Client, type Entry, type EntryLine, type Side, type TaxCode } from "./api";
import BulkDelete from "./BulkDelete";
import { fiscalRange, isTaxable, prevDay, rateText, sideLabel, TAX_CODES, taxLabel, yen } from "./util";

type Props = {
  client: Client;
  accounts: Account[];
  entries: Entry[];
  onChanged: () => Promise<void>;
  onEdit: (e: Entry) => void;
};

type StatusFilter = "" | "draft" | "done" | "review";

const ASSET_CATS = new Set([
  "現金及び預金", "売上債権", "有価証券", "棚卸資産", "その他流動資産",
  "有形固定資産", "無形固定資産", "投資その他の資産", "繰延資産", "諸口",
]);
const REVENUE_CATS = new Set(["売上高", "営業外収益", "特別利益"]);
const PAGE_SIZES = [50, 100, 200];

/** 科目名の色分け(MFと同じ考え方: 資産=緑、負債・純資産=紫、収益=青、費用=橙) */
function accClass(a: Account | undefined): string {
  if (!a) return "";
  if (a.report === "貸借対照表") return ASSET_CATS.has(a.category) ? "acc-asset" : "acc-liab";
  return REVENUE_CATS.has(a.category) ? "acc-rev" : "acc-exp";
}

/** 仕訳の一覧。期間・科目・税区分・金額・キーワード・状態で絞り込み、チェックした仕訳をまとめて削除・確定・確定解除できる */
export default function Journal({ client, accounts, entries, onChanged, onEdit }: Props) {
  const clientId = client.id;
  // 既定は当期の1年間(会計期間が設定されていればその期間)
  const initial = client.period_from && client.period_to ? { from: client.period_from, to: client.period_to } : fiscalRange(client.fiscal_end_month);
  const [from, setFrom] = useState(initial.from);
  const [to, setTo] = useState(initial.to);
  const [accountId, setAccountId] = useState("");
  const [debitId, setDebitId] = useState("");
  const [creditId, setCreditId] = useState("");
  const [taxCode, setTaxCode] = useState<"" | TaxCode>("");
  const [amountMin, setAmountMin] = useState("");
  const [amountMax, setAmountMax] = useState("");
  const [keyword, setKeyword] = useState("");
  const [status, setStatus] = useState<StatusFilter>("");
  const [pageSize, setPageSize] = useState(50);
  // 並び順: 取引日順(古い順・新しい順)・入力順(仕訳Noの順)
  const [sort, setSort] = useState<"date-asc" | "date-desc" | "no-asc" | "no-desc">("date-asc");
  const [page, setPage] = useState(1);
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [bulkOpen, setBulkOpen] = useState(false);

  const accById = useMemo(() => new Map(accounts.map((a) => [a.id, a])), [accounts]);

  const shown = useMemo(() => {
    const kw = keyword.trim();
    const min = amountMin === "" ? null : Number(amountMin);
    const max = amountMax === "" ? null : Number(amountMax);
    return entries
      .filter((e) =>
        e.source === "ics_opening"
          // 開始残高の仕訳は、表示している期間の期首のもの(開始日の前日付け)だけを出す。次の期の開始残高は、この期の仕訳ではない
          ? !from || e.date === prevDay(from)
          : (!from || e.date >= from) && (!to || e.date <= to),
      )
      .filter((e) => !accountId || e.lines.some((l) => String(l.account_id) === accountId))
      .filter((e) => !debitId || e.lines.some((l) => l.side === "debit" && String(l.account_id) === debitId))
      .filter((e) => !creditId || e.lines.some((l) => l.side === "credit" && String(l.account_id) === creditId))
      .filter((e) => !taxCode || e.lines.some((l) => l.tax_code === taxCode))
      .filter((e) => (min === null || e.amount >= min) && (max === null || e.amount <= max))
      .filter((e) => {
        if (!kw) return true;
        const text = e.description + e.lines.map((l) => sideLabel(l.account, l.sub)).join(" ");
        return text.includes(kw);
      })
      .filter((e) => (status === "draft" ? !e.confirmed : status === "done" ? e.confirmed : status === "review" ? e.needs_review : true))
      .sort((a, b) => {
        switch (sort) {
          case "date-desc":
            return b.date.localeCompare(a.date) || b.id - a.id;
          case "no-asc":
            return a.id - b.id;
          case "no-desc":
            return b.id - a.id;
          default:
            return a.date.localeCompare(b.date) || a.id - b.id;
        }
      });
  }, [entries, from, to, accountId, debitId, creditId, taxCode, amountMin, amountMax, keyword, status, sort]);

  // 条件を変えたら1ページ目に戻す
  useEffect(() => setPage(1), [from, to, accountId, debitId, creditId, taxCode, amountMin, amountMax, keyword, status, pageSize, sort]);
  const pageCount = Math.max(1, Math.ceil(shown.length / pageSize));
  const cur = Math.min(page, pageCount);
  const pageRows = shown.slice((cur - 1) * pageSize, cur * pageSize);

  const picked = shown.filter((e) => selected.has(e.id));
  const allUnconfirmed = picked.length > 0 && picked.every((e) => !e.confirmed);
  const allConfirmed = picked.length > 0 && picked.every((e) => e.confirmed);
  const mixed = picked.length > 0 && !allUnconfirmed && !allConfirmed;

  const toggle = (id: number, on: boolean) =>
    setSelected((s) => {
      const n = new Set(s);
      if (on) n.add(id);
      else n.delete(id);
      return n;
    });
  const toggleAll = (on: boolean) =>
    setSelected((s) => {
      const n = new Set(s);
      pageRows.forEach((e) => (on ? n.add(e.id) : n.delete(e.id)));
      return n;
    });

  const run = async (fn: () => Promise<void>) => {
    setBusy(true);
    setError("");
    try {
      await fn();
      await onChanged();
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const removeOne = async (e: Entry) => {
    const ok = await ask(`「${e.date} ${e.description} ${yen(e.amount)}円」を削除します。よろしいですか?`, {
      title: "仕訳の削除",
      kind: "warning",
    });
    if (!ok) return;
    await run(() => api.deleteEntry(clientId, e.id));
  };

  const removePicked = async () => {
    const ok = await ask(`選択した ${picked.length} 件の仕訳を削除します。よろしいですか?`, { title: "仕訳の削除", kind: "warning" });
    if (!ok) return;
    await run(async () => {
      for (const e of picked) await api.deleteEntry(clientId, e.id);
      setSelected(new Set());
    });
  };
  const confirmPicked = () =>
    run(async () => {
      await api.confirmEntries(clientId, picked.map((e) => e.id));
      setSelected(new Set());
    });
  const unconfirmPicked = () =>
    run(async () => {
      for (const e of picked) await api.unconfirmEntry(clientId, e.id);
      setSelected(new Set());
    });

  // 複合仕訳(3行以上)のときは、行ごとの金額も表示する
  const sideLines = (e: Entry, side: Side): EntryLine[] => e.lines.filter((l) => l.side === side);
  const clear = () => {
    setFrom(initial.from);
    setTo(initial.to);
    setAccountId("");
    setDebitId("");
    setCreditId("");
    setTaxCode("");
    setAmountMin("");
    setAmountMax("");
    setKeyword("");
    setStatus("");
  };
  const accSelect = (value: string, set: (v: string) => void) => (
    <select value={value} onChange={(e) => set(e.target.value)}>
      <option value="">全て</option>
      {accounts.map((a) => (
        <option key={a.id} value={a.id}>{a.name}</option>
      ))}
    </select>
  );

  return (
    <div>
      {bulkOpen ? (
        <BulkDelete client={client} onDone={onChanged} onClose={() => setBulkOpen(false)} />
      ) : (
        <div className="mf-links" style={{ textAlign: "right" }}>
          <a onClick={() => setBulkOpen(true)}>この会計期間の仕訳を一括削除…</a>
        </div>
      )}
      <div className="jr-filters">
        <div>
          <label>期間</label>
          <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
          <span> 〜 </span>
          <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
        </div>
        <div>
          <label>並び順</label>
          <select value={sort} onChange={(e) => setSort(e.target.value as typeof sort)}>
            <option value="date-asc">取引日(古い順)</option>
            <option value="date-desc">取引日(新しい順)</option>
            <option value="no-desc">入力順(新しい順)</option>
            <option value="no-asc">入力順(古い順)</option>
          </select>
        </div>
        <div>
          <label>借方勘定科目</label>
          {accSelect(debitId, setDebitId)}
        </div>
        <div>
          <label>貸方勘定科目</label>
          {accSelect(creditId, setCreditId)}
        </div>
        <div>
          <label>勘定科目(借貸どちらか)</label>
          {accSelect(accountId, setAccountId)}
        </div>
        <div>
          <label>税区分</label>
          <select value={taxCode} onChange={(e) => setTaxCode(e.target.value as "" | TaxCode)}>
            <option value="">全て</option>
            {TAX_CODES.map((t) => (
              <option key={t.code} value={t.code}>{t.label}</option>
            ))}
          </select>
        </div>
        <div>
          <label>金額</label>
          <input type="number" min="0" style={{ width: 100 }} value={amountMin} onChange={(e) => setAmountMin(e.target.value)} placeholder="以上" />
          <span> 〜 </span>
          <input type="number" min="0" style={{ width: 100 }} value={amountMax} onChange={(e) => setAmountMax(e.target.value)} placeholder="以下" />
        </div>
        <div>
          <label>摘要・補助科目</label>
          <input value={keyword} onChange={(e) => setKeyword(e.target.value)} placeholder="キーワード" />
        </div>
        <div>
          <label>状態</label>
          <select value={status} onChange={(e) => setStatus(e.target.value as StatusFilter)}>
            <option value="">全て</option>
            <option value="draft">未確定</option>
            <option value="done">確定済み</option>
            <option value="review">要確認</option>
          </select>
        </div>
        <button onClick={clear}>クリア</button>
      </div>

      <div className="jr-pager">
        <button disabled={cur <= 1} onClick={() => setPage(cur - 1)}>＜</button>
        {pageNumbers(cur, pageCount).map((p, i) =>
          p === 0 ? (
            <span key={i} className="sub">…</span>
          ) : (
            <button key={i} className={p === cur ? "on" : ""} onClick={() => setPage(p)}>{p}</button>
          ),
        )}
        <button disabled={cur >= pageCount} onClick={() => setPage(cur + 1)}>＞</button>
        <select value={pageSize} onChange={(e) => setPageSize(Number(e.target.value))}>
          {PAGE_SIZES.map((n) => (
            <option key={n} value={n}>{n}件/ページ</option>
          ))}
        </select>
        <span className="sub">検索結果 {shown.length} 件</span>
      </div>

      {error && <div className="error">{error}</div>}

      {picked.length > 0 && (
        <div className="jr-bulk">
          <b>{picked.length}件を選択中</b>
          <button disabled={busy || !allUnconfirmed} onClick={confirmPicked}>確定</button>
          <button disabled={busy || !allConfirmed} onClick={unconfirmPicked}>確定解除</button>
          <button className="danger" disabled={busy || !allUnconfirmed} onClick={removePicked}>一括削除</button>
          <span className="sub">
            {mixed
              ? "確定済みと未確定が混ざっています"
              : allConfirmed
                ? "確定済みの仕訳は、確定解除すると修正・削除できます"
                : ""}
          </span>
        </div>
      )}

      <table>
        <thead>
          <tr>
            <th style={{ width: 28 }}>
              <input
                type="checkbox"
                checked={pageRows.length > 0 && pageRows.every((e) => selected.has(e.id))}
                onChange={(e) => toggleAll(e.target.checked)}
              />
            </th>
            <th className="num sortable" onClick={() => setSort(sort === "no-desc" ? "no-asc" : "no-desc")} title="入力順に並べ替え(押すたびに、新しい順・古い順)">仕訳No{sort === "no-desc" ? " ▼" : sort === "no-asc" ? " ▲" : ""}</th>
            <th className="sortable" onClick={() => setSort(sort === "date-asc" ? "date-desc" : "date-asc")} title="取引日で並べ替え">取引日{sort === "date-asc" ? " ▲" : sort === "date-desc" ? " ▼" : ""}</th><th>摘要</th><th>借方勘定科目 / 補助科目</th><th>貸方勘定科目 / 補助科目</th><th className="num">金額</th><th>税区分 / インボイス</th><th>入力元・状態</th><th />
          </tr>
        </thead>
        <tbody>
          {pageRows.map((e) => (
            <tr
              key={e.id}
              className={(e.needs_review ? "review" : e.confirmed ? "confirmed" : "") + (selected.has(e.id) ? " picked" : "")}
              onDoubleClick={() => { if (!e.confirmed) onEdit(e); }}
            >
              <td>
                <input type="checkbox" checked={selected.has(e.id)} onChange={(ev) => toggle(e.id, ev.target.checked)} />
              </td>
              <td className="num">{e.source === "ics_opening" ? "" : e.id}</td>
              <td>{e.date}</td>
              <td>{e.description}</td>
              {(["debit", "credit"] as Side[]).map((side) => (
                <td key={side}>
                  {sideLines(e, side).map((l) => (
                    <div key={l.id}>
                      <span className={accClass(accById.get(l.account_id))}>{l.account}</span>
                      {l.sub && <span className="sub"> / {l.sub}</span>}
                      {e.lines.length > 2 && <span className="sub"> {yen(l.amount)}</span>}
                    </div>
                  ))}
                </td>
              ))}
              <td className="num">{yen(e.amount)}</td>
              <td className="sub">
                {e.lines
                  .filter((l) => l.tax_code !== "out_of_scope")
                  .map((l) => (
                    <div key={l.id}>
                      {isTaxable(l.tax_code) ? `${taxLabel(l.tax_code)} ${rateText(l.tax_rate, e.date)}(税 ${yen(l.tax_amount)})` : taxLabel(l.tax_code)}
                      {l.invoice_status === "unregistered" && <span className="badge warn">インボイス未登録</span>}
                    </div>
                  ))}
              </td>
              <td>
                <span className={"badge " + (e.source === "evidence" ? "auto" : "manual")}>
                  {e.source === "evidence" ? "自動" : e.source === "ics" ? "ICS取込" : e.source === "ics_opening" ? "開始仕訳" : e.source === "mf" ? "MF取込" : "手入力"}
                </span>
                {e.needs_review && <span className="badge warn">要確認</span>}
                {e.closing && <span className="badge auto">決算整理</span>}
                {e.confirmed ? <span className="badge st-done">確定</span> : <span className="badge">未確定</span>}
              </td>
              <td>
                {e.confirmed ? (
                  <button disabled={busy} onClick={() => run(() => api.unconfirmEntry(clientId, e.id))}>確定解除</button>
                ) : (
                  <>
                    <button onClick={() => onEdit(e)}>編集</button>
                    <button onClick={() => removeOne(e)}>削除</button>
                  </>
                )}
              </td>
            </tr>
          ))}
          {pageRows.length === 0 && <tr><td colSpan={10} className="empty">条件に合う仕訳がありません</td></tr>}
        </tbody>
      </table>
      <div className="jr-sum">
        <span>{shown.length}件</span>
        <span>金額合計 <b>{yen(shown.reduce((s, e) => s + e.amount, 0))}</b></span>
        <span>確定 {shown.filter((e) => e.confirmed).length} ／ 未確定 {shown.filter((e) => !e.confirmed).length}</span>
      </div>
    </div>
  );
}

/** ページ番号の並び(0は省略記号)。例: 1 2 3 … 34 */
function pageNumbers(cur: number, count: number): number[] {
  if (count <= 8) return Array.from({ length: count }, (_, i) => i + 1);
  const set = new Set([1, 2, count, count - 1, cur - 1, cur, cur + 1].filter((p) => p >= 1 && p <= count));
  const list = [...set].sort((a, b) => a - b);
  const out: number[] = [];
  list.forEach((p, i) => {
    if (i > 0 && p - list[i - 1] > 1) out.push(0);
    out.push(p);
  });
  return out;
}
