import { useCallback, useEffect, useMemo, useState } from "react";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  api,
  type Account,
  type Client,
  type Entry,
  type ExportResult,
  type IcsInfo,
  type JournalPreview,
  type MissingAccount,
  type OpeningPreview,
  type PriorImportResult,
  type PriorStatus,
  type SubAccount,
} from "./api";
import { fiscalRange } from "./util";

type Props = {
  client: Client;
  accounts: Account[];
  subs: SubAccount[];
  entries: Entry[];
  onChanged: () => Promise<void>;
};

const SAMPLE_JSON = `[
  {
    "date": "2026-04-10",
    "description": "文具代",
    "debit":  { "account": "消耗品費" },
    "credit": { "account": "現金" },
    "amount": 1100,
    "tax_code": "taxable_purchase",
    "tax_rate": 10,
    "invoice_status": "registered",
    "confidence": 0.92,
    "evidence_file": "2026-04-10_文具.pdf"
  }
]`;

async function pickFile(name: string, extensions: string[]): Promise<string | null> {
  const f = await open({ multiple: false, filters: [{ name, extensions }] });
  return typeof f === "string" ? f : null;
}

/** ICSにあってLumoraにない科目を、同じ区分の手本を選んで追加する */
function MissingAccounts({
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
        Lumoraに同じ名前の科目がないICSの科目が {missing.length} 件あります。この顧問先の勘定科目として追加します。
        「同じ区分で作る科目」は、決算書の表示区分と税区分の手本にする科目です。
      </div>
      <table>
        <thead><tr><th>ICSの科目</th><th>同じ区分で作る科目</th></tr></thead>
        <tbody>
          {missing.map((m) => (
            <tr key={m.code}>
              <td>{m.code} {m.name}</td>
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

export default function IcsTab({ client, accounts, subs, entries, onChanged }: Props) {
  const [info, setInfo] = useState<IcsInfo | null>(null);
  const [code, setCode] = useState("");
  const [name, setName] = useState("");
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [onlyUsed, setOnlyUsed] = useState(true);
  const [onlyUnmapped, setOnlyUnmapped] = useState(false);
  const fy = fiscalRange(client.fiscal_end_month);
  const [from, setFrom] = useState(client.period_from || fy.from);
  const [to, setTo] = useState(client.period_to || fy.to);
  const [exportResult, setExportResult] = useState<ExportResult | null>(null);
  const [importDetail, setImportDetail] = useState<string[]>([]);
  // ICSの進行期データの取込
  const [jPath, setJPath] = useState("");
  // 取り込む日付の上限(空欄=すべて)。テスト用の顧問先で、途中の月までを取り込むときに使う
  const [jUntil, setJUntil] = useState("");
  const [jPreview, setJPreview] = useState<JournalPreview | null>(null);
  // 開始残高の取込
  const [prior, setPrior] = useState<PriorStatus | null>(null);
  const [priorRes, setPriorRes] = useState<PriorImportResult | null>(null);
  const [oPath, setOPath] = useState("");
  const [oUsePrev, setOUsePrev] = useState(false);
  const [oPreview, setOPreview] = useState<OpeningPreview | null>(null);

  const load = useCallback(async () => {
    try {
      const i = await api.icsInfo(client.id);
      setInfo(i);
      setCode(i.company_code);
      setName(i.company_name);
      setPrior(await api.priorYearStatus(client.id));
    } catch (e) {
      setMsg({ ok: false, text: String(e) });
    }
  }, [client.id]);
  useEffect(() => {
    load();
  }, [load]);

  const run = async (label: string, f: () => Promise<string | void>) => {
    setMsg(null);
    setImportDetail([]);
    try {
      const text = await f();
      if (text) setMsg({ ok: true, text: text });
      await load();
      await onChanged();
    } catch (e) {
      setMsg({ ok: false, text: `${label}に失敗しました: ${String(e)}` });
    }
  };

  const usedAccountIds = useMemo(() => new Set(entries.flatMap((e) => e.lines.map((l) => l.account_id))), [entries]);
  const usedSubIds = useMemo(
    () => new Set(entries.flatMap((e) => e.lines.map((l) => l.sub_id).filter((v): v is number => v !== null))),
    [entries],
  );
  const mapOf = useMemo(() => new Map((info?.map ?? []).map((m) => [m.account_id, m.ics_code])), [info]);
  const icsName = useMemo(() => new Map((info?.accounts ?? []).map((a) => [a.code, a.name.replace(/[\s　]+/g, "")])), [info]);

  const shownAccounts = accounts.filter(
    (a) => (!onlyUsed || usedAccountIds.has(a.id)) && (!onlyUnmapped || !mapOf.has(a.id)),
  );
  const accName = new Map(accounts.map((a) => [a.id, a.name]));
  const shownSubs = subs.filter((s) => !onlyUsed || usedSubIds.has(s.id));

  // ICSから取り込んだ仕訳は、ICSにすでにあるので出力しない
  const range = entries.filter((e) => e.date >= from && e.date <= to && !e.source.startsWith("ics"));
  const confirmedInRange = range.filter((e) => e.confirmed).length;
  const unconfirmedInRange = range.length - confirmedInRange;
  const unmappedUsed = [...usedAccountIds].filter((id) => !mapOf.has(id)).map((id) => accName.get(id) ?? String(id));

  const doExport = async () => {
    const path = await save({
      defaultPath: `${client.name}_ICS仕訳_${from}_${to}.csv`,
      filters: [{ name: "CSV", extensions: ["csv"] }],
    });
    if (!path) return;
    setExportResult(null);
    await run("ICSへの出力", async () => {
      const r = await api.exportIcs(client.id, path, from, to);
      setExportResult(r);
      return `${r.entries}件の仕訳(${r.rows}行)を出力しました: ${path}`;
    });
  };

  return (
    <div>
      {msg && <div className={msg.ok ? "ok" : "error"} style={{ whiteSpace: "pre-wrap", marginBottom: 10 }}>{msg.text}</div>}
      {importDetail.length > 0 && (
        <ul className="sub">
          {importDetail.map((d, i) => <li key={i}>{d}</li>)}
        </ul>
      )}

      <h3 style={{ marginTop: 0 }}>1. ICSの会社情報</h3>
      <div className="row" style={{ alignItems: "flex-end" }}>
        <div>
          <label style={{ marginTop: 0 }}>会社コード(ICSの8桁)</label>
          <input value={code} onChange={(e) => setCode(e.target.value)} placeholder="例: 00000203" />
        </div>
        <div>
          <label style={{ marginTop: 0 }}>会社名(ICSの登録名)</label>
          <input value={name} onChange={(e) => setName(e.target.value)} style={{ width: 280 }} />
        </div>
        <button onClick={() => run("保存", async () => { await api.saveIcsMeta(client.id, code, name); return "保存しました"; })}>
          保存
        </button>
      </div>

      <h3>2. 勘定科目の対応づけ(ICSの科目コード)</h3>
      <p className="sub">
        ICSの「科目名称一覧」CSVを取り込むと、名称が同じ科目は自動で対応づけます(消耗品費 → 備品・消耗品費 など)。ほかは下の表で選んでください。
        {info && info.accounts.length > 0 ? `(取込済み: ICSの科目 ${info.accounts.length} 件)` : ""}
      </p>
      <button
        onClick={() =>
          run("科目一覧の取込", async () => {
            const path = await pickFile("科目名称一覧(CSV)", ["csv", "CSV"]);
            if (!path) return;
            const r = await api.importIcsAccounts(client.id, path);
            return `ICSの科目 ${r.accounts} 件を取り込みました(新たに自動で対応づけたもの: ${r.auto_mapped} 件)`;
          })
        }
        style={{ marginLeft: 0 }}
      >
        ICSの科目名称一覧CSVを取り込む…
      </button>
      <label style={{ display: "inline-flex", gap: 6, alignItems: "center", margin: "0 0 0 16px" }}>
        <input type="checkbox" checked={onlyUsed} onChange={(e) => setOnlyUsed(e.target.checked)} />
        仕訳で使っている科目・補助科目のみ
      </label>
      <label style={{ display: "inline-flex", gap: 6, alignItems: "center", margin: "0 0 0 16px" }}>
        <input type="checkbox" checked={onlyUnmapped} onChange={(e) => setOnlyUnmapped(e.target.checked)} />
        未対応のみ
      </label>
      {unmappedUsed.length > 0 && (
        <div className="banner warn" style={{ marginTop: 10 }}>
          仕訳で使っているのにICSの科目と対応づけされていない科目: {unmappedUsed.join("、")}
        </div>
      )}
      <table style={{ marginTop: 8 }}>
        <thead><tr><th>このソフトの科目</th><th>分類</th><th>ICSの科目</th></tr></thead>
        <tbody>
          {shownAccounts.map((a) => (
            <tr key={a.id}>
              <td>{a.name}</td>
              <td className="sub">{a.category}</td>
              <td>
                <select
                  value={mapOf.get(a.id) ?? ""}
                  className={mapOf.has(a.id) ? "" : "unmapped"}
                  onChange={(e) =>
                    run("対応づけ", async () => {
                      await api.setIcsMap(client.id, a.id, e.target.value === "" ? null : Number(e.target.value));
                    })
                  }
                >
                  <option value="">(未対応)</option>
                  {(info?.accounts ?? []).map((ia) => (
                    <option key={ia.code} value={ia.code}>{ia.code} {icsName.get(ia.code)}</option>
                  ))}
                </select>
              </td>
            </tr>
          ))}
          {shownAccounts.length === 0 && <tr><td colSpan={3} className="empty">表示する科目がありません</td></tr>}
        </tbody>
      </table>

      <h3>3. 補助科目の枝番</h3>
      <p className="sub">
        ICSの仕訳CSV(借方枝番・貸方枝番の列があるもの)を取り込むと、枝番の番号と名称を補助科目に取り込みます。
        枝番が未設定の補助科目を使った仕訳は、ICSへ出力できません。
      </p>
      <button
        onClick={() =>
          run("枝番の取込", async () => {
            const path = await pickFile("ICSの仕訳CSV", ["csv", "CSV"]);
            if (!path) return;
            const r = await api.importIcsBranches(client.id, path);
            setImportDetail(r.skipped);
            return `枝番を取り込みました(既存の補助科目に設定: ${r.linked} 件、新規の補助科目: ${r.created} 件、取り込めなかったもの: ${r.skipped.length} 件)`;
          })
        }
        style={{ marginLeft: 0 }}
      >
        ICSの仕訳CSVから枝番を取り込む…
      </button>
      <table style={{ marginTop: 8 }}>
        <thead><tr><th>科目</th><th>補助科目</th><th>ICSの枝番</th></tr></thead>
        <tbody>
          {shownSubs.map((s) => (
            <tr key={s.id}>
              <td>{accName.get(s.account_id)}</td>
              <td>{s.name}</td>
              <td>
                <input
                  type="number"
                  min={1}
                  max={9999}
                  style={{ width: 90 }}
                  className={s.ics_branch == null ? "unmapped" : ""}
                  defaultValue={s.ics_branch ?? ""}
                  key={`${s.id}-${s.ics_branch ?? ""}`}
                  onBlur={(e) => {
                    const v = e.target.value === "" ? null : Number(e.target.value);
                    if (v !== s.ics_branch) run("枝番の設定", async () => { await api.setSubIcsBranch(client.id, s.id, v); });
                  }}
                />
              </td>
            </tr>
          ))}
          {shownSubs.length === 0 && <tr><td colSpan={3} className="empty">表示する補助科目がありません</td></tr>}
        </tbody>
      </table>

      <h3>4. 仕訳の取込(Claudeなどで作ったJSON)</h3>
      <p className="sub">
        証憑から起こした仕訳のJSONを取り込みます。取り込んだ仕訳は「未確定」になり、「確認」タブで証憑を見ながら確定します。
        確信度(confidence)が0.8未満のものは「要確認」になります。証憑(evidence_file)は、ファイル名を書くと証憑フォルダから探してひも付けます。
        科目名は、このソフトの科目名のほか、ICSの科目名でも指定できます。
      </p>
      <button
        onClick={() =>
          run("仕訳の取込", async () => {
            const path = await pickFile("仕訳JSON", ["json", "JSON"]);
            if (!path) return;
            const r = await api.importEntriesFile(client.id, path);
            setImportDetail(r.errors);
            return `${r.imported} 件を取り込みました(取込済みの証憑のためスキップ: ${r.skipped} 件、エラー: ${r.errors.length} 件)`;
          })
        }
        style={{ marginLeft: 0 }}
      >
        仕訳JSONを取り込む…
      </button>
      <details style={{ marginTop: 8 }}>
        <summary className="sub">JSONの形式(例)</summary>
        <pre className="answer">{SAMPLE_JSON}</pre>
        <p className="sub">
          複合仕訳は debit / credit / amount の代わりに lines(side, account, sub, amount, tax_code, tax_rate)の配列で指定します。
          tax_code は taxable_sale(課税売上)・taxable_purchase(課税仕入)・sale_return・purchase_return・nontax_sale・nontax_purchase・out_of_scope です。
        </p>
      </details>

      <h3>5. 開始残高(前期繰越)を取り込む</h3>
      <p className="sub">
        ICSの試算表(貸借対照表)から、会計期間の開始日の前日付けの開始仕訳を1本作ります。取り込んだ開始残高は確定済みで、ICSへは出力されません。
        枝番(売掛金の取引先など)の内訳も補助科目として取り込みます。先に「概要」タブで会計期間(期首日)を設定してください。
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

      <h3>6. ICSの進行期データを取り込む</h3>
      <p className="sub">
        ICSで出力した仕訳CSV(仕訳日記帳・db仕訳形式)を取り込みます。取り込んだ仕訳は確定済みになり、ICSへは出力されません(ICSにすでにあるため)。
        枝番は、仕訳に出てくる番号と名称から補助科目を自動で作ります。複合仕訳は伝票番号でまとめます。
        開始残高(前期繰越)は取り込まないので、必要なら「仕訳入力」から入れてください。
      </p>
      <div className="row" style={{ alignItems: "center", marginBottom: 6 }}>
        <span>この日付まで</span>
        <input type="date" value={jUntil} onChange={(e) => setJUntil(e.target.value)} />
        <span className="sub">(空欄ならすべて。テスト用の顧問先で、途中の月までを取り込むときに、先に指定します)</span>
      </div>
      <button
        style={{ marginLeft: 0 }}
        onClick={() =>
          run("内容の確認", async () => {
            const path = await pickFile("ICSの仕訳CSV", ["csv", "CSV"]);
            if (!path) return;
            const pv = await api.icsJournalPreview(client.id, path, jUntil);
            setJPath(path);
            setJPreview(pv);
            setImportDetail(pv.parse_errors);
          })
        }
      >
        ICSの仕訳CSVを選ぶ…
      </button>
      {jPreview && (
        <div className="form-box" style={{ marginTop: 10, maxWidth: 760 }}>
          <div>
            <b>{jPreview.entries}</b> 件の仕訳({jPreview.rows}行)/ 期間 {jPreview.date_from} 〜 {jPreview.date_to}
          </div>
          {jPreview.missing.length > 0 ? (
            <MissingAccounts
              missing={jPreview.missing}
              accounts={accounts}
              onAdd={(items) =>
                run("科目の追加", async () => {
                  const n = await api.addIcsAccounts(client.id, items);
                  setJPreview(await api.icsJournalPreview(client.id, jPath, jUntil));
                  return `科目を追加しました(新規 ${n} 件。残りは既存の科目に対応づけました)`;
                })
              }
            />
          ) : (
            <>
              {jPreview.existing_ics > 0 && (
                <div className="banner warn" style={{ marginTop: 8 }}>
                  すでにICSから取り込んだ仕訳が {jPreview.existing_ics} 件あります。取り込むと、それを削除して置き換えます。
                </div>
              )}
              <button
                className="primary"
                style={{ marginLeft: 0 }}
                onClick={() =>
                  run("ICS仕訳の取込", async () => {
                    const r = await api.importIcsJournal(client.id, jPath, jPreview.existing_ics > 0, jUntil);
                    setImportDetail(r.errors);
                    setJPreview(null);
                    return `${r.imported} 件を取り込みました(置き換えた件数: ${r.replaced} 件、エラー: ${r.errors.length} 件)`;
                  })
                }
              >
                {jPreview.existing_ics > 0 ? "置き換えて取り込む" : "取り込む"}
              </button>
            </>
          )}
        </div>
      )}

      <h3>6-2. 前期の仕訳を取り込む(前期比較用)</h3>
      <p className="sub">
        前期のICSの仕訳CSVから、損益科目の金額を月ごとに集計して保存します。仕訳・開始残高・ICSへの出力には影響しません。
        試算表(損益計算書)と概要の月次推移で、前年同月と比べられます。金額はCSVのまま(税込)です。
        貸借対照表の前期の数字は、開始残高の「前期残高」を使います。科目が対応づけされていないと、その科目は集計されません(上の6で先に対応づけしてください)。
      </p>
      <div className="row" style={{ alignItems: "center", marginBottom: 6 }}>
        <button
          style={{ marginLeft: 0 }}
          onClick={() =>
            run("前期の取込", async () => {
              const path = await pickFile("ICSの仕訳CSV(前期)", ["csv", "CSV"]);
              if (!path) return;
              const r = await api.importIcsPrior(client.id, path);
              setPriorRes(r);
              setImportDetail(r.errors);
              if (r.errors.length > 0 && r.accounts === 0) return;
              return `前期の ${r.rows} 行(${r.date_from} 〜 ${r.date_to})を集計しました(損益科目 ${r.accounts} 件)`;
            })
          }
        >
          前期のICSの仕訳CSVを選ぶ…
        </button>
        {prior && prior.rows > 0 && (
          <>
            <span>取込済み: {prior.month_from} 〜 {prior.month_to}</span>
            <button
              onClick={() =>
                run("前期の削除", async () => {
                  await api.clearPriorYear(client.id);
                  setPriorRes(null);
                  return "前期の比較用データを削除しました";
                })
              }
            >
              削除
            </button>
          </>
        )}
      </div>
      {priorRes && priorRes.unmapped.length > 0 && (
        <div className="banner warn">
          対応づけできなかった科目があり、集計に含まれていません: {priorRes.unmapped.join("、")}
        </div>
      )}

      <h3>7. ICSへ出力(db仕訳形式CSV)</h3>
      <div className="row" style={{ alignItems: "center" }}>
        <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
        <span>〜</span>
        <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
        <button onClick={() => { setFrom(fy.from); setTo(fy.to); }}>今期にセット</button>
      </div>
      <p>
        期間内の仕訳: 確定済み <b>{confirmedInRange}</b> 件(出力対象)/ 未確定 <b className={unconfirmedInRange ? "bad" : ""}>{unconfirmedInRange}</b> 件(出力されません)
      </p>
      <button className="primary" style={{ marginLeft: 0, marginTop: 0 }} onClick={doExport} disabled={confirmedInRange === 0}>
        ICS用CSVを出力…
      </button>
      <ul className="sub">
        <li>文字コードはShift-JIS、日付は和暦です。確定済みの仕訳だけを出力します。</li>
        <li>複合仕訳は、相手科目を諸口(999)にして1行ずつ出力します(伝票番号でまとめます)。</li>
        <li>インボイス未登録の仕入れ(原則課税)は「免税事業者等」の列に経過措置の区分(80%=101、70%=103、50%=102)を出力します。</li>
        <li>税抜経理の顧問先も、金額は税込・税区分は内税で出力します。ICS側で税抜経理の取込結果を必ず確認してください。</li>
      </ul>
      {exportResult && exportResult.warnings.length > 0 && (
        <ul className="sub">
          {exportResult.warnings.map((w, i) => <li key={i}>{w}</li>)}
        </ul>
      )}
    </div>
  );
}
