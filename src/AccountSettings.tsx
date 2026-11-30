import { useMemo, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { api, type Account, type Client, type InvoiceStatus, type SubAccount } from "./api";

type Report = "貸借対照表" | "損益計算書";

/** プログラムが名前で探している科目(名前の変更・削除はできない) */
const PROTECTED = new Set(["仮払消費税", "仮受消費税", "未確定勘定", "繰越利益剰余金", "元入金", "事業主貸", "事業主借", "諸口"]);

/** 税区分の種類。税率が付くもの(課税売上・課税仕入など)と、付かないもの */
const KINDS_PLAIN = ["対象外", "対象外仕", "対象外売", "非売", "非仕", "非売-有証", "非仕-有証"];
const KINDS_RATED = ["課売", "課仕", "課売-返還", "課仕-返還", "課売-貸倒"];
const RATES: [string, string][] = [["10%", "10%"], ["8%(軽)", "軽減8%"], ["8%", "8%(旧)"]];
/** "課仕 8%(軽)" → ["課仕", "8%(軽)"] */
const splitTax = (t: string): [string, string] => {
  const i = t.indexOf(" ");
  return i < 0 ? [t, ""] : [t.slice(0, i), t.slice(i + 1)];
};

/** 勘定科目の設定。決算書科目・分類ごとに、科目と補助科目を追加・変更・削除する */
export default function AccountSettings({
  client,
  accounts,
  subs,
  onChanged,
}: {
  client: Client;
  accounts: Account[];
  subs: SubAccount[];
  onChanged: () => Promise<void>;
}) {
  const [report, setReport] = useState<Report>("貸借対照表");
  const [error, setError] = useState("");
  // 追加の入力欄を開いている場所(分類 "c:<分類>" / 科目 "a:<ID>")
  const [adding, setAdding] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [draftTax, setDraftTax] = useState("対象外");

  const taxOptions = KINDS_PLAIN.concat(KINDS_RATED.flatMap((k) => RATES.map(([r]) => `${k} ${r}`)));

  // 分類ごとにまとめる(並びは科目の並び順)
  const groups = useMemo(() => {
    const out: { category: string; items: { statement: string; accounts: Account[] }[] }[] = [];
    for (const a of accounts.filter((x) => x.report === report)) {
      let g = out.find((x) => x.category === a.category);
      if (!g) {
        g = { category: a.category, items: [] };
        out.push(g);
      }
      let it = g.items.find((x) => x.statement === a.statement_item);
      if (!it) {
        it = { statement: a.statement_item, accounts: [] };
        g.items.push(it);
      }
      it.accounts.push(a);
    }
    return out;
  }, [accounts, report]);

  const run = async (fn: () => Promise<unknown>) => {
    try {
      await fn();
      setError("");
      await onChanged();
      return true;
    } catch (e) {
      setError(String(e));
      return false;
    }
  };

  const saveAccount = (a: Account, patch: Partial<Pick<Account, "name" | "tax_class" | "search_key" | "enabled" | "default_invoice">>) => {
    const n = { ...a, ...patch };
    return run(() => api.updateAccount(client.id, a.id, n.name, n.tax_class, n.search_key, n.enabled, n.default_invoice));
  };
  const removeAccount = async (a: Account) => {
    const ok = await ask(`勘定科目「${a.name}」と、その補助科目を削除します。よろしいですか?`, { title: "勘定科目の削除", kind: "warning" });
    if (ok) await run(() => api.deleteAccount(client.id, a.id));
  };
  const removeSub = async (s: SubAccount) => {
    const ok = await ask(`補助科目「${s.name}」を削除します。よろしいですか?`, { title: "補助科目の削除", kind: "warning" });
    if (ok) await run(() => api.deleteSubAccount(client.id, s.id));
  };
  const startAdd = (key: string) => {
    setAdding(key);
    setDraft("");
    setDraftTax("対象外");
  };
  const commitAdd = async (key: string, g: { category: string; statement: string } | null, accountId?: number) => {
    if (!draft.trim()) return;
    const ok = await run(() =>
      key.startsWith("c:") && g
        ? api.addAccount(client.id, report, g.category, g.statement, draft, draftTax)
        : api.addSubAccount(client.id, accountId as number, draft),
    );
    if (ok) setAdding(null);
  };

  return (
    <div>
      <h3 style={{ marginTop: 0 }}>勘定科目</h3>
      <p className="sub">
        科目の名前・税区分・科目コードの変更は、入力欄から出ると保存されます。「使用」のチェックを外すと、入力の選択肢とAIの候補から外れます(過去の仕訳はそのままです)。
        仕訳で使っている科目・補助科目は削除できません。
      </p>
      <div className="mf-tabs">
        {(["貸借対照表", "損益計算書"] as Report[]).map((r) => (
          <button key={r} className={report === r ? "on" : ""} onClick={() => setReport(r)}>{r}</button>
        ))}
      </div>
      {error && <div className="error">{error}</div>}

      {groups.map((g) => (
        <div key={g.category} style={{ marginTop: 14 }}>
          <div style={{ fontWeight: 600, marginBottom: 4 }}>{g.category}</div>
          <table className="tb as">
            <thead>
              <tr>
                <th style={{ width: 150 }}>決算書科目</th>
                <th style={{ width: 50 }}>使用</th>
                <th>勘定科目名</th>
                <th style={{ width: 230 }}>税区分・税率</th>
                <th style={{ width: 90 }}>科目コード</th>
                <th style={{ width: 150 }}>仕入先のインボイス</th>
                <th>補助科目名(コード・インボイス)</th>
              </tr>
            </thead>
            <tbody>
              {g.items.map((it) =>
                it.accounts.map((a, ai) => (
                  <tr key={a.id} style={{ verticalAlign: "top" }}>
                    {ai === 0 && <td rowSpan={it.accounts.length + 1}>{it.statement}</td>}
                    <td style={{ textAlign: "center" }}>
                      <input type="checkbox" checked={a.enabled} onChange={(e) => saveAccount(a, { enabled: e.target.checked })} />
                    </td>
                    <td>
                      <div className="row" style={{ alignItems: "center", flexWrap: "nowrap" }}>
                        <TextCell
                          value={a.name}
                          disabled={PROTECTED.has(a.name)}
                          title={PROTECTED.has(a.name) ? "消費税の集計や年度繰越で使うため、名前を変えられません" : ""}
                          onCommit={(v) => saveAccount(a, { name: v })}
                        />
                        {!PROTECTED.has(a.name) && (
                          <a className="tb-link" title="この勘定科目を削除" onClick={() => removeAccount(a)}>削除</a>
                        )}
                      </div>
                    </td>
                    <td>
                      <TaxCell value={a.tax_class} onChange={(t) => saveAccount(a, { tax_class: t })} />
                    </td>
                    <td>
                      <TextCell value={a.search_key} width={70} onCommit={(v) => saveAccount(a, { search_key: v })} />
                    </td>
                    <td>
                      <InvoiceSelect value={a.default_invoice} onChange={(v) => saveAccount(a, { default_invoice: v })} />
                    </td>
                    <td>
                      {subs.filter((s) => s.account_id === a.id).map((s) => (
                        <SubRow key={s.id} s={s} onSave={(name, key, inv) => run(() => api.updateSubAccount(client.id, s.id, name, key, inv))} onRemove={() => removeSub(s)} />
                      ))}
                      {adding === "a:" + a.id ? (
                        <AddBox
                          placeholder="補助科目名"
                          value={draft}
                          onChange={setDraft}
                          onOk={() => commitAdd("a:" + a.id, null, a.id)}
                          onCancel={() => setAdding(null)}
                        />
                      ) : (
                        <a className="tb-link" onClick={() => startAdd("a:" + a.id)}>＋補助科目を追加</a>
                      )}
                    </td>
                  </tr>
                )).concat(
                  <tr key={"add-" + it.statement}>
                    <td colSpan={6}>
                      {adding === "c:" + g.category + "/" + it.statement ? (
                        <AddBox
                          placeholder="勘定科目名"
                          value={draft}
                          onChange={setDraft}
                          onOk={() => commitAdd("c:" + g.category + "/" + it.statement, { category: g.category, statement: it.statement })}
                          onCancel={() => setAdding(null)}
                          tax={{ value: draftTax, options: taxOptions, onChange: setDraftTax }}
                        />
                      ) : (
                        <a className="tb-link" onClick={() => startAdd("c:" + g.category + "/" + it.statement)}>＋勘定科目を追加</a>
                      )}
                    </td>
                  </tr>,
                ),
              )}
            </tbody>
          </table>
        </div>
      ))}
    </div>
  );
}

/** 税区分(種類 + 税率)。課税の種類を選ぶと、税率(10%・軽減8%)を選べる */
function TaxCell({ value, onChange }: { value: string; onChange: (t: string) => void }) {
  const [kind, rate] = splitTax(value);
  const rated = KINDS_RATED.includes(kind);
  const known = rated || KINDS_PLAIN.includes(kind);
  return (
    <div className="row" style={{ alignItems: "center", flexWrap: "nowrap", gap: 4 }}>
      <select value={kind} onChange={(e) => onChange(KINDS_RATED.includes(e.target.value) ? `${e.target.value} ${RATES.some(([r]) => r === rate) ? rate : "10%"}` : e.target.value)}>
        {!known && <option value={kind}>{value}</option>}
        {[...KINDS_PLAIN, ...KINDS_RATED].map((k) => (
          <option key={k} value={k}>{k}</option>
        ))}
      </select>
      {rated && (
        <select value={rate} title="税率(軽減8%は、飲食料品など)" onChange={(e) => onChange(`${kind} ${e.target.value}`)}>
          {RATES.map(([r, l]) => (
            <option key={r} value={r}>{l}</option>
          ))}
        </select>
      )}
    </div>
  );
}

/** 入力欄。入力が終わって欄から出たとき(値が変わっていれば)保存する */
function TextCell({ value, onCommit, disabled, title, width }: { value: string; onCommit: (v: string) => Promise<boolean>; disabled?: boolean; title?: string; width?: number }) {
  const [v, setV] = useState(value);
  const [prev, setPrev] = useState(value);
  if (value !== prev) {
    setPrev(value);
    setV(value);
  }
  return (
    <input
      value={v}
      disabled={disabled}
      title={title}
      style={{ width: width ?? 190 }}
      onChange={(e) => setV(e.target.value)}
      onBlur={async () => {
        if (v === value) return;
        const ok = await onCommit(v);
        if (!ok) setV(value);
      }}
      onKeyDown={(e) => e.key === "Enter" && (e.target as HTMLInputElement).blur()}
    />
  );
}

/** 課税仕入れのときの、仕入先のインボイスの既定値 */
function InvoiceSelect({ value, onChange }: { value: "" | InvoiceStatus; onChange: (v: "" | InvoiceStatus) => void }) {
  return (
    <select value={value} onChange={(e) => onChange(e.target.value as "" | InvoiceStatus)} title="課税仕入れで、この科目(仕入先)を選んだときの、インボイスの初期値">
      <option value="">指定なし</option>
      <option value="registered">登録済み</option>
      <option value="unregistered">未登録(免税事業者等)</option>
    </select>
  );
}

function SubRow({ s, onSave, onRemove }: { s: SubAccount; onSave: (name: string, key: string, invoice: string) => Promise<boolean>; onRemove: () => void }) {
  return (
    <div className="row" style={{ alignItems: "center", flexWrap: "nowrap", marginBottom: 3 }}>
      <TextCell value={s.name} width={200} onCommit={(v) => onSave(v, s.search_key, s.default_invoice)} />
      <TextCell value={s.search_key} width={60} onCommit={(v) => onSave(s.name, v, s.default_invoice)} />
      <InvoiceSelect value={s.default_invoice} onChange={(v) => onSave(s.name, s.search_key, v)} />
      <a className="tb-link" title="この補助科目を削除" onClick={onRemove}>削除</a>
    </div>
  );
}

function AddBox({
  placeholder,
  value,
  onChange,
  onOk,
  onCancel,
  tax,
}: {
  placeholder: string;
  value: string;
  onChange: (v: string) => void;
  onOk: () => void;
  onCancel: () => void;
  tax?: { value: string; options: string[]; onChange: (v: string) => void };
}) {
  return (
    <div className="row" style={{ alignItems: "center", flexWrap: "wrap" }}>
      <input autoFocus placeholder={placeholder} value={value} onChange={(e) => onChange(e.target.value)} onKeyDown={(e) => e.key === "Enter" && onOk()} />
      {tax && (
        <select value={tax.value} onChange={(e) => tax.onChange(e.target.value)}>
          {tax.options.map((t) => (
            <option key={t} value={t}>{t}</option>
          ))}
        </select>
      )}
      <button onClick={onOk}>追加</button>
      <button onClick={onCancel}>やめる</button>
    </div>
  );
}
