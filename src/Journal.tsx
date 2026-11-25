import { useMemo, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { api, type Account, type Client, type Entry, type EntryLine, type Side } from "./api";
import { fiscalRange, isTaxable, sideLabel, taxLabel, yen } from "./util";

type Props = {
  client: Client;
  accounts: Account[];
  entries: Entry[];
  onChanged: () => Promise<void>;
  onEdit: (e: Entry) => void;
};

type StatusFilter = "" | "draft" | "done" | "review";

/** 仕訳の一覧。期間・科目・キーワード・状態で絞り込み、チェックした仕訳をまとめて削除・確定・確定解除できる */
export default function Journal({ client, accounts, entries, onChanged, onEdit }: Props) {
  const clientId = client.id;
  // 既定は当期の1年間(会計期間が設定されていればその期間)
  const initial = client.period_from && client.period_to ? { from: client.period_from, to: client.period_to } : fiscalRange(client.fiscal_end_month);
  const [from, setFrom] = useState(initial.from);
  const [to, setTo] = useState(initial.to);
  const [accountId, setAccountId] = useState("");
  const [keyword, setKeyword] = useState("");
  const [status, setStatus] = useState<StatusFilter>("");
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const shown = useMemo(() => {
    const kw = keyword.trim();
    return entries
      .filter((e) => (!from || e.date >= from) && (!to || e.date <= to))
      .filter((e) => !accountId || e.lines.some((l) => String(l.account_id) === accountId))
      .filter((e) => {
        if (!kw) return true;
        const text = e.description + e.lines.map((l) => sideLabel(l.account, l.sub)).join(" ");
        return text.includes(kw);
      })
      .filter((e) => (status === "draft" ? !e.confirmed : status === "done" ? e.confirmed : status === "review" ? e.needs_review : true))
      .sort((a, b) => a.date.localeCompare(b.date) || a.id - b.id);
  }, [entries, from, to, accountId, keyword, status]);

  const shownIds = new Set(shown.map((e) => e.id));
  const picked = shown.filter((e) => selected.has(e.id));
  const allUnconfirmed = picked.length > 0 && picked.every((e) => !e.confirmed);
  const allConfirmed = picked.length > 0 && picked.every((e) => e.confirmed);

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
      shown.forEach((e) => (on ? n.add(e.id) : n.delete(e.id)));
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
    setKeyword("");
    setStatus("");
  };
  const mixed = picked.length > 0 && !allUnconfirmed && !allConfirmed;

  return (
    <div>
      <div className="jr-filters">
        <div>
          <label>期間</label>
          <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
          <span> 〜 </span>
          <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
        </div>
        <div>
          <label>勘定科目</label>
          <select value={accountId} onChange={(e) => setAccountId(e.target.value)}>
            <option value="">すべて</option>
            {accounts.map((a) => (
              <option key={a.id} value={a.id}>{a.name}</option>
            ))}
          </select>
        </div>
        <div>
          <label>キーワード</label>
          <input value={keyword} onChange={(e) => setKeyword(e.target.value)} placeholder="摘要・科目・補助科目" />
        </div>
        <div>
          <label>状態</label>
          <select value={status} onChange={(e) => setStatus(e.target.value as StatusFilter)}>
            <option value="">すべて</option>
            <option value="draft">未確定</option>
            <option value="done">確定済み</option>
            <option value="review">要確認</option>
          </select>
        </div>
        <button onClick={clear}>条件をクリア</button>
      </div>

      {error && <div className="error">{error}</div>}

      {picked.length > 0 && (
        <div className="jr-bulk">
          <b>{picked.length}件を選択中</b>
          <button disabled={busy || !allUnconfirmed} onClick={confirmPicked}>確定</button>
          <button disabled={busy || !allConfirmed} onClick={unconfirmPicked}>確定解除</button>
          <button className="danger" disabled={busy || !allUnconfirmed} onClick={removePicked}>削除</button>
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
                checked={shown.length > 0 && shown.every((e) => selected.has(e.id))}
                onChange={(e) => toggleAll(e.target.checked)}
              />
            </th>
            <th>日付</th><th>摘要</th><th>借方</th><th>貸方</th><th className="num">金額</th><th>税区分</th><th>入力元・状態</th><th />
          </tr>
        </thead>
        <tbody>
          {shown.map((e) => (
            <tr
              key={e.id}
              className={(e.needs_review ? "review" : e.confirmed ? "confirmed" : "") + (selected.has(e.id) ? " picked" : "")}
              onDoubleClick={() => { if (!e.confirmed) onEdit(e); }}
            >
              <td>
                <input type="checkbox" checked={selected.has(e.id) && shownIds.has(e.id)} onChange={(ev) => toggle(e.id, ev.target.checked)} />
              </td>
              <td>{e.date}</td>
              <td>{e.description}</td>
              {(["debit", "credit"] as Side[]).map((side) => (
                <td key={side}>
                  {sideLines(e, side).map((l) => (
                    <div key={l.id}>
                      {sideLabel(l.account, l.sub)}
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
                      {isTaxable(l.tax_code) ? `${taxLabel(l.tax_code)} ${l.tax_rate}%(税 ${yen(l.tax_amount)})` : taxLabel(l.tax_code)}
                      {l.invoice_status === "unregistered" && <span className="badge warn">インボイス未登録</span>}
                    </div>
                  ))}
              </td>
              <td>
                <span className={"badge " + (e.source === "evidence" ? "auto" : "manual")}>
                  {e.source === "evidence" ? "自動" : e.source === "ics" ? "ICS取込" : e.source === "ics_opening" ? "開始残高" : "手入力"}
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
          {shown.length === 0 && <tr><td colSpan={9} className="empty">条件に合う仕訳がありません</td></tr>}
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
