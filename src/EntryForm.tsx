import { useEffect, useMemo, useState } from "react";
import {
  api,
  type Account,
  type Client,
  type Entry,
  type InvoiceStatus,
  type Side,
  type SubAccount,
  type TaxCode,
  type TaxSetting,
} from "./api";
import {
  codeForSide,
  effectiveTaxSetting,
  fiscalYearOf,
  isPurchaseKind,
  isTaxable,
  sideLabel,
  taxCodesForSide,
  taxIncluded,
  yen,
  ymd,
} from "./util";

/** 決算整理のひな形などから入力を始めるときの初期値 */
export type Preset = {
  date: string;
  description: string;
  lines: { side: Side; account_id: number | null; amount: number | null }[];
};

type Props = {
  client: Client;
  accounts: Account[];
  subs: SubAccount[];
  taxSettings: TaxSetting[];
  /** 修正する仕訳(なければ新規入力) */
  editing: Entry | null;
  onSaved: () => Promise<void>;
  onDoneEditing: () => void;
  /** ひな形(決算整理など)から入力を始める場合の初期値 */
  preset?: Preset | null;
  /** ひな形からの入力が終わった(保存した・やめた) */
  onDonePreset?: () => void;
  /** 下に「最近の仕訳」を出すための仕訳一覧と、編集を開く操作 */
  recent?: Entry[];
  onEditEntry?: (e: Entry) => void;
};

type LineDraft = {
  key: number;
  side: Side;
  account: string;
  sub: string;
  amount: string;
  taxCode: TaxCode;
  taxRate: number;
  taxAmount: string;
  invoice: "" | InvoiceStatus;
};

let nextKey = 1;
const blankLine = (side: Side): LineDraft => ({
  key: nextKey++,
  side,
  account: "",
  sub: "",
  amount: "",
  taxCode: "out_of_scope",
  taxRate: 0,
  taxAmount: "",
  invoice: "",
});

const fromEntry = (e: Entry): LineDraft[] =>
  e.lines.map((l) => ({
    key: nextKey++,
    side: l.side,
    account: String(l.account_id),
    sub: l.sub_id ? String(l.sub_id) : "",
    amount: String(l.amount),
    taxCode: l.tax_code,
    taxRate: l.tax_rate,
    taxAmount: isTaxable(l.tax_code) ? String(l.tax_amount) : "",
    invoice: l.invoice_status ?? "",
  }));

/** 借方1行・貸方1行のとき、両方に課税区分が付かないようにする(消費税は片側だけに付ける) */
function dedupeTax(lines: LineDraft[]): LineDraft[] {
  if (lines.length === 2 && lines.every((l) => isTaxable(l.taxCode))) {
    return lines.map((l) =>
      l.side === "credit" ? { ...l, taxCode: "out_of_scope", taxRate: 0, taxAmount: "", invoice: "" } : l
    );
  }
  return lines;
}

export default function EntryForm({ client, accounts, subs, taxSettings, editing, onSaved, onDoneEditing, preset, onDonePreset, recent, onEditEntry }: Props) {
  const clientId = client.id;
  const [date, setDate] = useState(ymd(new Date()));
  const [description, setDescription] = useState("");
  const [lines, setLines] = useState<LineDraft[]>([blankLine("debit"), blankLine("credit")]);
  const [error, setError] = useState("");
  const [closing, setClosing] = useState(false);
  // 登録したあとも、入力内容(日付・摘要・借方貸方)を残す
  const [keep, setKeep] = useState(false);
  const [addingSubFor, setAddingSubFor] = useState<number | null>(null);
  const [newSub, setNewSub] = useState("");

  // 修正する仕訳が選ばれたら、その内容を読み込む
  useEffect(() => {
    if (editing) {
      setDate(editing.date);
      setDescription(editing.description);
      setLines(fromEntry(editing));
      setClosing(editing.closing);
      setError("");
    } else {
      setLines([blankLine("debit"), blankLine("credit")]);
      setDescription("");
    }
  }, [editing?.id]); // eslint-disable-line react-hooks/exhaustive-deps

  // ひな形(決算整理など)から入力を始めたとき
  useEffect(() => {
    if (!preset) return;
    setDate(preset.date);
    setDescription(preset.description);
    setClosing(true);
    setLines(
      preset.lines.map((l) => ({
        ...blankLine(l.side),
        account: l.account_id != null ? String(l.account_id) : "",
        amount: l.amount != null ? String(l.amount) : "",
      }))
    );
    setError("");
  }, [preset]);

  const setting = useMemo(
    () => effectiveTaxSetting(taxSettings, fiscalYearOf(date || ymd(new Date()), client.fiscal_end_month)).setting,
    [taxSettings, date, client.fiscal_end_month]
  );
  const isTaxableClient = setting.status === "taxable";

  const groups = useMemo(() => {
    const g: { label: string; items: Account[] }[] = [];
    for (const a of accounts) {
      const label = `${a.report === "貸借対照表" ? "BS" : "PL"} / ${a.category}`;
      const last = g[g.length - 1];
      if (last && last.label === label) last.items.push(a);
      else g.push({ label, items: [a] });
    }
    return g;
  }, [accounts]);

  const update = (key: number, patch: Partial<LineDraft>) =>
    setLines((ls) => dedupeTax(ls.map((l) => (l.key === key ? { ...l, ...patch } : l))));

  const changeAccount = (line: LineDraft, accountId: string) => {
    const acc = accounts.find((a) => String(a.id) === accountId);
    const code = acc ? codeForSide(acc.default_tax_code, line.side) : "out_of_scope";
    update(line.key, {
      account: accountId,
      sub: "",
      taxCode: code,
      taxRate: isTaxable(code) ? acc?.default_tax_rate || 10 : 0,
      taxAmount: "",
    });
  };

  const changeAmount = (line: LineDraft, value: string) => {
    setLines((ls) =>
      // 借方1行・貸方1行のときは、金額を両方に同じ値で入れる
      ls.length === 2
        ? ls.map((l) => ({ ...l, amount: value, taxAmount: "" }))
        : ls.map((l) => (l.key === line.key ? { ...l, amount: value, taxAmount: "" } : l))
    );
  };

  /** 借方と貸方を入れ替える(税区分は、科目の既定値を、新しい側に合わせて付け直す) */
  const swapSides = () =>
    setLines((ls) =>
      ls.map((l) => {
        const side: Side = l.side === "debit" ? "credit" : "debit";
        const acc = accounts.find((a) => String(a.id) === l.account);
        const code = acc ? codeForSide(acc.default_tax_code, side) : "out_of_scope";
        return {
          ...l,
          side,
          taxCode: code,
          taxRate: isTaxable(code) ? acc?.default_tax_rate || 10 : 0,
          taxAmount: "",
          invoice: "" as "" | InvoiceStatus,
        };
      }),
    );

  const addLine = (side: Side) => setLines((ls) => [...ls, blankLine(side)]);
  const removeLine = (line: LineDraft) => {
    const sameSide = lines.filter((l) => l.side === line.side).length;
    if (sameSide <= 1) return;
    setLines((ls) => ls.filter((l) => l.key !== line.key));
  };

  const addSub = async (line: LineDraft) => {
    setError("");
    try {
      const id = await api.addSubAccount(clientId, Number(line.account), newSub);
      await onSaved();
      update(line.key, { sub: String(id) });
      setNewSub("");
      setAddingSubFor(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const sum = (side: Side) =>
    lines.filter((l) => l.side === side).reduce((a, l) => a + (Number(l.amount) || 0), 0);
  const dr = sum("debit");
  const cr = sum("credit");
  const diff = dr - cr;

  const save = async () => {
    setError("");
    if (lines.some((l) => !l.account)) {
      setError("すべての行で科目を選択してください");
      return;
    }
    if (lines.some((l) => !(Number(l.amount) > 0))) {
      setError("すべての行に1円以上の金額を入力してください");
      return;
    }
    if (diff !== 0) {
      setError(`借方合計(${yen(dr)})と貸方合計(${yen(cr)})が一致していません`);
      return;
    }
    const entry = {
      date,
      description,
      lines: lines.map((l) => ({
        side: l.side,
        account_id: Number(l.account),
        sub_id: l.sub ? Number(l.sub) : null,
        amount: Number(l.amount),
        tax_code: l.taxCode,
        tax_rate: isTaxable(l.taxCode) ? l.taxRate || 10 : 0,
        tax_amount: isTaxable(l.taxCode) && l.taxAmount !== "" ? Number(l.taxAmount) : null,
        invoice_status: isPurchaseKind(l.taxCode) && l.invoice ? l.invoice : null,
      })),
    };
    try {
      if (editing) {
        await api.updateEntry(clientId, editing.id, entry, closing);
        onDoneEditing();
      } else {
        await api.addEntry(clientId, entry, closing);
        if (!keep) {
          setDescription("");
          setLines([blankLine("debit"), blankLine("credit")]);
        }
        if (preset) onDonePreset?.();
      }
      await onSaved();
    } catch (e) {
      setError(String(e));
    }
  };

  const renderLine = (l: LineDraft) => {
    const accountSubs = subs.filter((s) => String(s.account_id) === l.account);
    const sameSide = lines.filter((x) => x.side === l.side).length;
    return (
      <div key={l.key} className="rv-line">
        <div className="rv-ln">
          <select value={l.account} onChange={(e) => changeAccount(l, e.target.value)} title="科目">
            <option value="">科目を選択…</option>
            {groups.map((g) => (
              <optgroup key={g.label} label={g.label}>
                {g.items.map((a) => (
                  <option key={a.id} value={a.id}>{a.name}</option>
                ))}
              </optgroup>
            ))}
          </select>
          <div className="rv-subcell">
            <select value={l.sub} disabled={!l.account} onChange={(e) => update(l.key, { sub: e.target.value })} title="補助科目">
              <option value="">補助なし</option>
              {accountSubs.map((s) => (
                <option key={s.id} value={s.id}>{s.name}</option>
              ))}
            </select>
            <button
              className="rv-mini"
              disabled={!l.account}
              title="補助科目を追加"
              onClick={() => { setAddingSubFor(addingSubFor === l.key ? null : l.key); setNewSub(""); }}
            >＋</button>
          </div>
          <select
            value={l.taxCode}
            title="税区分"
            onChange={(e) => {
              const code = e.target.value as TaxCode;
              update(l.key, {
                taxCode: code,
                taxRate: isTaxable(code) ? l.taxRate || 10 : 0,
                taxAmount: "",
                invoice: isPurchaseKind(code) ? l.invoice : "",
              });
            }}
          >
            {taxCodesForSide(l.side).map((t) => (
              <option key={t.code} value={t.code}>{t.label}</option>
            ))}
          </select>
          <input
            className="rv-amount"
            type="number"
            min="1"
            value={l.amount}
            placeholder="税込金額"
            onChange={(e) => changeAmount(l, e.target.value)}
          />
          {sameSide > 1 ? (
            <button className="rv-mini" title="この行を削除" onClick={() => removeLine(l)}>×</button>
          ) : (
            <span />
          )}
        </div>
        {addingSubFor === l.key && (
          <div className="rv-sub-add">
            <input value={newSub} onChange={(e) => setNewSub(e.target.value)} placeholder="補助科目名(例: ○○銀行 普通預金)" autoFocus />
            <button onClick={() => addSub(l)} disabled={!newSub.trim()}>追加</button>
          </div>
        )}
        {isTaxable(l.taxCode) && (
          <div className="rv-tax">
            <span className="sub">消費税</span>
            <select value={l.taxRate || 10} onChange={(e) => update(l.key, { taxRate: Number(e.target.value), taxAmount: "" })}>
              <option value={10}>10%</option>
              <option value={8}>8%(軽減)</option>
            </select>
            <span className="sub">税額</span>
            <input
              type="number"
              min="0"
              value={l.taxAmount}
              placeholder={String(taxIncluded(Number(l.amount) || 0, l.taxRate || 10))}
              onChange={(e) => update(l.key, { taxAmount: e.target.value })}
            />
            <span className="sub">(空欄で自動計算)</span>
            {isPurchaseKind(l.taxCode) && (
              <select value={l.invoice} onChange={(e) => update(l.key, { invoice: e.target.value as "" | InvoiceStatus })}>
                <option value="">インボイス: 不明</option>
                <option value="registered">登録事業者</option>
                <option value="unregistered">未登録</option>
              </select>
            )}
          </div>
        )}
      </div>
    );
  };

  return (
    <div style={{ maxWidth: 1100 }}>
      {editing ? (
        <div className="banner warn">
          仕訳を修正しています({editing.date} {editing.description})。保存すると「要確認」は外れます。
          {editing.note && <div className="sub">自動仕訳の理由: {editing.note}</div>}
        </div>
      ) : (
        <p className="sub">借方・貸方は複数行にでき(複合仕訳)、開始残高の仕訳もここから入力できます。登録すると、日付を保ったまま、続けて次の伝票を入力できます。</p>
      )}

      <div className="rv-meta" style={{ marginBottom: 10 }}>
        <div>
          <label>取引日</label>
          <input
            type="date"
            value={date}
            min={client.period_from || undefined}
            max={client.period_to || undefined}
            onChange={(e) => setDate(e.target.value)}
          />
        </div>
        <div style={{ flex: 1 }}>
          <label>摘要</label>
          <input value={description} onChange={(e) => setDescription(e.target.value)} />
        </div>
        <label style={{ display: "inline-flex", gap: 6, alignItems: "center", paddingBottom: 6 }}>
          <input type="checkbox" checked={closing} onChange={(e) => setClosing(e.target.checked)} style={{ width: "auto" }} />
          決算整理仕訳
        </label>
      </div>
      {client.period_from && <div className="sub" style={{ marginBottom: 6 }}>入力できる期間: {client.period_from} 〜 {client.period_to}</div>}

      {!isTaxableClient && (
        <div className="sub" style={{ marginBottom: 6 }}>
          この年度は免税事業者(または未設定)のため、消費税は集計に使われません。課税事業者として扱うには「消費税」タブで設定してください。
        </div>
      )}

      <div style={{ textAlign: "right", marginBottom: 4 }}>
        <button onClick={swapSides} title="借方と貸方を入れ替えます">⇄ 借方と貸方を入れ替え</button>
      </div>
      <div className="rv-grid">
        {(["debit", "credit"] as Side[]).map((side) => (
          <div key={side} className={"rv-col " + (side === "debit" ? "d" : "c")}>
            <div className="rv-col-head">
              <b>{side === "debit" ? "借方" : "貸方"}</b>
              <span className="rv-sum">{yen(side === "debit" ? dr : cr)}</span>
            </div>
            {lines.filter((l) => l.side === side).map(renderLine)}
            <button className="rv-add" onClick={() => addLine(side)}>＋ 行を追加</button>
          </div>
        ))}
      </div>

      <div style={{ marginTop: 10 }} className={diff === 0 ? "ok" : "error"}>
        {diff === 0 ? `✓ 貸借一致(${yen(dr)}円)` : `差額 ${yen(Math.abs(diff))}円(${diff > 0 ? "貸方が不足" : "借方が不足"})`}
      </div>

      <div className="row" style={{ marginTop: 6, alignItems: "center" }}>
        <button className="primary" onClick={save}>{editing ? "修正を保存" : "登録"}</button>
        {!editing && (
          <label className="mf-check" style={{ marginTop: 14 }}>
            <input type="checkbox" checked={keep} onChange={(e) => setKeep(e.target.checked)} />
            登録後も入力内容を残す
          </label>
        )}
        {editing && <button style={{ marginTop: 14 }} onClick={onDoneEditing}>修正をやめる</button>}
        {!editing && preset && <button style={{ marginTop: 14 }} onClick={() => onDonePreset?.()}>やめる</button>}
      </div>
      {error && <div className="error">{error}</div>}

      {!editing && !preset && recent && recent.length > 0 && (
        <div style={{ marginTop: 22 }}>
          <h3 style={{ margin: "0 0 6px" }}>最近の仕訳</h3>
          <table>
            <thead>
              <tr><th>取引日</th><th>摘要</th><th>借方</th><th>貸方</th><th className="num">金額</th><th>状態</th><th /></tr>
            </thead>
            <tbody>
              {[...recent].sort((a, b) => b.id - a.id).slice(0, 10).map((e) => (
                <tr key={e.id} className={e.confirmed ? "confirmed" : ""}>
                  <td>{e.date}</td>
                  <td>{e.description}</td>
                  <td>{e.lines.filter((l) => l.side === "debit").map((l) => sideLabel(l.account, l.sub)).join("、")}</td>
                  <td>{e.lines.filter((l) => l.side === "credit").map((l) => sideLabel(l.account, l.sub)).join("、")}</td>
                  <td className="num">{yen(e.amount)}</td>
                  <td>{e.confirmed ? <span className="badge st-done">確定</span> : <span className="badge">未確定</span>}</td>
                  <td>{!e.confirmed && onEditEntry && <button onClick={() => onEditEntry(e)}>編集</button>}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
