import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type Account, type Client, type MissingAccount, type OpeningPreview } from "./api";

export async function pickFile(name: string, extensions: string[]): Promise<string | null> {
  const f = await open({ multiple: false, filters: [{ name, extensions }] });
  return typeof f === "string" ? f : null;
}

/** ICSにあってLumoraにない科目を、同じ区分の手本を選んで追加する */
export function MissingAccounts({
  missing,
  accounts,
  onAdd,
}: {
  missing: MissingAccount[];
  accounts: Account[];
  onAdd: (items: { code: number; name: string; template_id: number }[]) => Promise<void>;
}) {
  const [templates, setTemplates] = useState<Record<number, number>>({});
  useEffect(() => {
    setTemplates(Object.fromEntries(missing.filter((m) => m.template_id != null).map((m) => [m.code, m.template_id as number])));
  }, [missing]);
  return (
    <>
      <div className="banner warn" style={{ marginTop: 8 }}>
        Lumoraに同じ名前の科目がないICSの行が {missing.length} 件あります。この顧問先の勘定科目として追加します(売掛金などの枝番・取引先の行も、ここに出ることがあります)。
        「同じ区分で作る科目」は、決算書の表示区分と税区分の手本にする科目です。
      </div>
      <table>
        <thead><tr><th>ICSの科目</th><th>同じ区分で作る科目</th></tr></thead>
        <tbody>
          {missing.map((m) => (
            <tr key={m.code}>
              <td>
                {m.code} {m.name}
                {m.hint && <div className="sub">{m.hint}</div>}
              </td>
              <td>
                <select
                  value={templates[m.code] ?? ""}
                  className={templates[m.code] ? "" : "unmapped"}
                  onChange={(e) => setTemplates({ ...templates, [m.code]: Number(e.target.value) })}
                >
                  <option value="">(選択)</option>
                  {accounts.map((a) => (
                    <option key={a.id} value={a.id}>{a.category} / {a.name}</option>
                  ))}
                </select>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
      <button
        disabled={missing.some((m) => !templates[m.code])}
        onClick={() => onAdd(missing.map((m) => ({ code: m.code, name: m.name, template_id: templates[m.code] })))}
      >
        科目を追加する
      </button>
    </>
  );
}

/** ICSの試算表(CSV)から開始残高を取り込む(ICSタブと開始残高タブで共通) */
export function IcsOpeningImport({ client, accounts, onChanged }: { client: Client; accounts: Account[]; onChanged: () => Promise<void> }) {
  const [oPath, setOPath] = useState("");
  const [oUsePrev, setOUsePrev] = useState(false);
  const [oPreview, setOPreview] = useState<OpeningPreview | null>(null);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);

  const run = async (label: string, f: () => Promise<string | void>) => {
    setMsg(null);
    try {
      const text = await f();
      if (text) setMsg({ ok: true, text });
      await onChanged();
    } catch (e) {
      setMsg({ ok: false, text: `${label}に失敗しました: ${String(e)}` });
    }
  };

  return (
    <>
      <p className="sub">
        ICSの試算表(貸借対照表)から、会計期間の開始日の前日付けの開始仕訳を1本作ります。取り込んだ開始残高は確定済みで、ICSへは出力されません。
        枝番(売掛金の取引先など)の内訳も補助科目として取り込みます。先に「事業所設定」で会計期間(期首日)を設定してください。
      </p>
      <label style={{ display: "block", margin: "6px 0" }}>
        <input type="radio" checked={!oUsePrev} onChange={() => { setOUsePrev(false); setOPreview(null); }} />
        {" "}前期末の試算表(「当月残高」を使う)
      </label>
      <label style={{ display: "block", margin: "6px 0" }}>
        <input type="radio" checked={oUsePrev} onChange={() => { setOUsePrev(true); setOPreview(null); }} />
        {" "}進行期の試算表(「前月残高」=期首の残高を使う)
      </label>
      <button
        style={{ marginLeft: 0 }}
        onClick={() =>
          run("内容の確認", async () => {
            const path = await pickFile("ICSの試算表(CSV)", ["csv", "CSV"]);
            if (!path) return;
            setOPath(path);
            setOPreview(await api.icsOpeningPreview(client.id, path, oUsePrev));
          })
        }
      >
        ICSの試算表CSVを選ぶ…
      </button>
      {oPreview && (
        <div className="form-box" style={{ marginTop: 10, maxWidth: 760 }}>
          <div>
            開始残高の日付 <b>{oPreview.date}</b> / {oPreview.lines.length} 行 / 借方 {oPreview.debit_total.toLocaleString("ja-JP")} 円・貸方{" "}
            {oPreview.credit_total.toLocaleString("ja-JP")} 円
            {oPreview.debit_total !== oPreview.credit_total && oPreview.missing.length === 0 && (
              <span className="bad"> (貸借が一致しません。試算表の範囲や上の選択を確認してください)</span>
            )}
          </div>
          {oPreview.missing.length > 0 ? (
            <MissingAccounts
              missing={oPreview.missing}
              accounts={accounts}
              onAdd={(items) =>
                run("科目の追加", async () => {
                  const n = await api.addIcsAccounts(client.id, items);
                  setOPreview(await api.icsOpeningPreview(client.id, oPath, oUsePrev));
                  return `科目を追加しました(新規 ${n} 件)`;
                })
              }
            />
          ) : (
            <>
              <table>
                <thead><tr><th>科目</th><th>補助科目</th><th>貸借</th><th className="num">金額</th></tr></thead>
                <tbody>
                  {oPreview.lines.map((l, i) => (
                    <tr key={i}>
                      <td>{l.account}</td><td>{l.sub}</td>
                      <td>{l.side === "debit" ? "借方" : "貸方"}</td>
                      <td className="num">{l.amount.toLocaleString("ja-JP")}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
              {oPreview.existing && (
                <div className="banner warn" style={{ marginTop: 8 }}>
                  すでに開始残高を取り込んでいます。取り込むと、それを削除して置き換えます。
                </div>
              )}
              <button
                className="primary"
                style={{ marginLeft: 0 }}
                disabled={oPreview.debit_total !== oPreview.credit_total}
                onClick={() =>
                  run("開始残高の取込", async () => {
                    const r = await api.importIcsOpening(client.id, oPath, oUsePrev, oPreview.existing);
                    setOPreview(null);
                    return `開始残高を取り込みました(${r.lines} 行、借方合計 ${r.total.toLocaleString("ja-JP")} 円${r.replaced ? "、置き換え" : ""})`;
                  })
                }
              >
                {oPreview.existing ? "置き換えて取り込む" : "取り込む"}
              </button>
            </>
          )}
        </div>
      )}
      {msg && <div className={msg.ok ? "ok" : "error"} style={{ whiteSpace: "pre-wrap" }}>{msg.text}</div>}
    </>
  );
}
