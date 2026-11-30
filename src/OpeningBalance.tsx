import { useEffect, useMemo, useState } from "react";
import { ask, open } from "@tauri-apps/plugin-dialog";
import { api, type Account, type Client, type Entry, type SubAccount } from "./api";
import { prevDay, yen } from "./util";
import { IcsOpeningImport } from "./IcsOpeningImport";

type Props = {
  client: Client;
  accounts: Account[];
  subs: SubAccount[];
  entries: Entry[];
  onChanged: () => Promise<void>;
};

const ASSET_CATS = new Set([
  "現金及び預金", "売上債権", "有価証券", "棚卸資産", "その他流動資産",
  "有形固定資産", "無形固定資産", "投資その他の資産", "繰延資産",
]);

const keyOf = (accountId: number, subId: number | null) => `${accountId}:${subId ?? 0}`;

/**
 * 開始残高(前期繰越)の入力画面。
 * 資産は借方、負債・純資産は貸方がプラスで、逆側の残高(貸倒引当金など)はマイナスで入力する。
 * 保存すると、期首日の前日付けの1本の確定済み仕訳になる(すでにあれば置き換える)。
 */
export default function OpeningBalance({ client, accounts, subs, entries, onChanged }: Props) {
  // 開始残高は会計期間ごとに1本(期首日の前日付け)。いまの会計期間のものを探す
  const existing = (client.period_from ? entries.find((e) => e.source === "ics_opening" && e.date === prevDay(client.period_from)) : undefined) ?? null;
  const [values, setValues] = useState<Record<string, string>>({});
  const [error, setError] = useState("");
  const [msg, setMsg] = useState("");
  const [busy, setBusy] = useState(false);

  const bs = useMemo(() => accounts.filter((a) => a.report === "貸借対照表" && a.category !== "諸口"), [accounts]);
  const isAsset = (a: Account) => ASSET_CATS.has(a.category);
  const assets = bs.filter(isAsset);
  const others = bs.filter((a) => !isAsset(a));
  const accById = useMemo(() => new Map(accounts.map((a) => [a.id, a])), [accounts]);

  // 保存済みの開始残高を読み込む(符号は、資産=借方がプラス、負債・純資産=貸方がプラス)
  useEffect(() => {
    const v: Record<string, string> = {};
    for (const l of existing?.lines ?? []) {
      const acc = accById.get(l.account_id);
      if (!acc) continue;
      const normal = isAsset(acc) ? "debit" : "credit";
      const k = keyOf(l.account_id, l.sub_id);
      const cur = Number(v[k] ?? 0);
      v[k] = String(cur + (l.side === normal ? l.amount : -l.amount));
    }
    setValues(v);
    setError("");
  }, [existing?.id, accById]); // eslint-disable-line react-hooks/exhaustive-deps

  const num = (k: string) => Number(values[k] ?? 0) || 0;
  const accTotal = (a: Account) => {
    const keys = [keyOf(a.id, null), ...subs.filter((s) => s.account_id === a.id).map((s) => keyOf(a.id, s.id))];
    return keys.reduce((t, k) => t + num(k), 0);
  };
  const sumOf = (list: Account[]) => list.reduce((t, a) => t + accTotal(a), 0);
  const assetTotal = sumOf(assets);
  const otherTotal = sumOf(others);
  const diff = assetTotal - otherTotal;
  const noPeriod = !client.period_from;

  const setVal = (k: string, v: string) => {
    setValues((s) => ({ ...s, [k]: v }));
    setMsg("");
  };

  const save = async () => {
    setError("");
    setMsg("");
    const lines: { account_id: number; sub_id: number | null; side: "debit" | "credit"; amount: number }[] = [];
    for (const a of bs) {
      const normal: "debit" | "credit" = isAsset(a) ? "debit" : "credit";
      const reverse: "debit" | "credit" = normal === "debit" ? "credit" : "debit";
      const keys: [string, number | null][] = [
        [keyOf(a.id, null), null],
        ...subs.filter((s) => s.account_id === a.id).map((s): [string, number | null] => [keyOf(a.id, s.id), s.id]),
      ];
      for (const [k, subId] of keys) {
        const n = num(k);
        if (n !== 0) lines.push({ account_id: a.id, sub_id: subId, side: n > 0 ? normal : reverse, amount: Math.abs(n) });
      }
    }
    setBusy(true);
    try {
      const r = await api.saveOpening(client.id, lines);
      setMsg(`開始残高を保存しました(${r.lines}行・合計 ${yen(r.total)}円${r.replaced ? "・置き換え" : ""})`);
      await onChanged();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  /** MFの「開始残高」CSVを読み込み、科目・補助科目を作って、開始残高として保存する */
  const importMf = async () => {
    setError("");
    setMsg("");
    const path = await open({ multiple: false, filters: [{ name: "CSV", extensions: ["csv"] }] });
    if (!path || Array.isArray(path)) return;
    setBusy(true);
    try {
      const p = await api.mfOpeningPreview(client.id, path);
      const unbalanced = p.debit_total !== p.credit_total;
      const text =
        `${p.lines}行を取り込みます(借方 ${yen(p.debit_total)}円 / 貸方 ${yen(p.credit_total)}円)。\n` +
        `開始残高の日付: ${p.date}\n` +
        `新しく作る科目: ${p.new_accounts.length ? p.new_accounts.join("、") : "なし"}\n` +
        `新しく作る補助科目: ${p.new_subs}件\n` +
        (p.existing ? "\nすでにある開始残高は、置き換わります。" : "") +
        (unbalanced ? "\n\n貸借が一致していないため、取り込めません。" : "");
      if (unbalanced) {
        setError(text);
        return;
      }
      const ok = await ask(text, { title: "MFの開始残高を取り込む", kind: "warning" });
      if (!ok) return;
      const r = await api.importMfOpening(client.id, path);
      setMsg(`MFの開始残高を取り込みました(${r.lines}行・合計 ${yen(r.total)}円${r.replaced ? "・置き換え" : ""})`);
      await onChanged();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const renderAccount = (a: Account) => {
    const mySubs = subs.filter((s) => s.account_id === a.id);
    const rowInput = (k: string) => (
      <input
        className="ob-input"
        type="number"
        value={values[k] ?? ""}
        onChange={(e) => setVal(k, e.target.value)}
      />
    );
    if (mySubs.length === 0) {
      return (
        <div key={a.id} className="ob-row ob-main">
          <span>{a.name}</span>
          {rowInput(keyOf(a.id, null))}
        </div>
      );
    }
    return (
      <div key={a.id}>
        <div className="ob-row ob-main">
          <span>{a.name}</span>
          <span className="ob-total">{yen(accTotal(a))}</span>
        </div>
        {mySubs.map((s) => (
          <div key={s.id} className="ob-row ob-sub">
            <span>{s.name}</span>
            {rowInput(keyOf(a.id, s.id))}
          </div>
        ))}
        <div className="ob-row ob-sub">
          <span>補助科目なし</span>
          {rowInput(keyOf(a.id, null))}
        </div>
      </div>
    );
  };

  return (
    <div style={{ maxWidth: 1000 }}>
      <h3 style={{ marginTop: 0 }}>開始残高</h3>
      {noPeriod ? (
        <div className="banner warn">会計期間が未設定です。「事業所設定」で、会計期間(期首日)を設定してください。</div>
      ) : (
        <p className="sub">
          期首日({client.period_from})の前日付け({prevDay(client.period_from)})の仕訳として保存します。
          資産は借方、負債・純資産は貸方がプラスです。逆側の残高(貸倒引当金など)は、マイナスで入力してください。
          {existing ? " すでに開始残高があります。保存すると置き換わります。" : ""}
        </p>
      )}
      <details style={{ marginBottom: 8 }} open={client.software === "mf"}>
        <summary>MFの開始残高CSVから取り込む</summary>
        <div className="row" style={{ alignItems: "center", margin: "8px 0" }}>
          <button onClick={importMf} disabled={busy || noPeriod}>CSVを選んで取り込む…</button>
          <span className="sub">
            MFの「各種設定 → 開始残高 → CSVでの開始残高の編集」でエクスポートしたCSV。Lumoraにない科目・補助科目も作ります。
          </span>
        </div>
      </details>
      <details style={{ marginBottom: 8 }} open={client.software === "ics"}>
        <summary>ICSの試算表CSVから取り込む</summary>
        {noPeriod ? (
          <div className="sub">会計期間を設定すると取り込めます。</div>
        ) : (
          <IcsOpeningImport client={client} accounts={accounts} onChanged={onChanged} />
        )}
      </details>
      {error && <div className="error" style={{ whiteSpace: "pre-wrap" }}>{error}</div>}
      {msg && <div className="ok">{msg}</div>}

      <div className="ob-grid">
        <div>
          <div className="ob-head">資産の部</div>
          {assets.map(renderAccount)}
        </div>
        <div>
          <div className="ob-head">負債・純資産の部</div>
          {others.map(renderAccount)}
        </div>
      </div>

      <div className="ob-foot">
        <span>資産合計 <b>{yen(assetTotal)}</b></span>
        <span>負債・純資産合計 <b>{yen(otherTotal)}</b></span>
        <span className={diff === 0 ? "ok" : "error"} style={{ margin: 0 }}>
          {diff === 0 ? "✓ 貸借一致" : `✗ 差額 ${yen(Math.abs(diff))}円(${diff > 0 ? "負債・純資産が不足" : "資産が不足"})`}
        </span>
        <button className="primary" style={{ margin: "0 0 0 auto" }} disabled={busy || noPeriod || diff !== 0 || assetTotal === 0} onClick={save}>
          開始残高を保存
        </button>
      </div>
    </div>
  );
}
