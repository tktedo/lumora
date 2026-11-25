import { useState } from "react";
import { ask, open, save } from "@tauri-apps/plugin-dialog";
import { api, type Client, type Entry, type ExportResult, type MfJournalResult } from "./api";
import { fiscalRange } from "./util";

type Props = {
  client: Client;
  entries: Entry[];
  /** 取り込んだあとに、科目・補助科目・仕訳を読み直す */
  onChanged: () => Promise<void>;
};

/** マネーフォワード クラウド会計へ取り込むCSVを出力する */
export default function MfTab({ client, entries, onChanged }: Props) {
  const fy = client.period_from && client.period_to
    ? { from: client.period_from, to: client.period_to }
    : fiscalRange(client.fiscal_end_month);
  const [from, setFrom] = useState(fy.from);
  const [to, setTo] = useState(fy.to);
  const [result, setResult] = useState<ExportResult | null>(null);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState(false);

  // ICSから取り込んだ仕訳・開始残高、MFから取り込んだ仕訳は、MFには出力しない(すでにMFにある)
  const range = entries.filter((e) => e.date >= from && e.date <= to && !e.source.startsWith("ics") && e.source !== "mf");
  const imported = entries.filter((e) => e.source === "mf").length;
  const [importResult, setImportResult] = useState<MfJournalResult | null>(null);
  // 取り込む日付の上限(空欄=すべて)。テスト用の顧問先で、途中の月までを取り込むときに使う
  const [until, setUntil] = useState("");
  const confirmed = range.filter((e) => e.confirmed).length;
  const unconfirmed = range.length - confirmed;

  const doExport = async () => {
    const path = await save({
      defaultPath: `${client.name}_MF仕訳_${from}_${to}.csv`,
      filters: [{ name: "CSV", extensions: ["csv"] }],
    });
    if (!path) return;
    setBusy(true);
    setResult(null);
    setMsg(null);
    try {
      const r = await api.exportMf(client.id, path, from, to);
      setResult(r);
      setMsg({ ok: true, text: `${r.entries}件の仕訳(${r.rows}行)を出力しました: ${path}` });
    } catch (e) {
      setMsg({ ok: false, text: String(e) });
    } finally {
      setBusy(false);
    }
  };

  /** MFの「仕訳帳」のエクスポートCSVを読み込んで、確定済みの仕訳として取り込む */
  const importJournal = async () => {
    setMsg(null);
    setImportResult(null);
    const path = await open({ multiple: false, filters: [{ name: "CSV", extensions: ["csv"] }] });
    if (!path || Array.isArray(path)) return;
    setBusy(true);
    try {
      const p = await api.mfJournalPreview(client.id, path, until);
      const lines = [
        `${p.entries}件の仕訳(${p.rows}行)を、確定済みで取り込みます。`,
        `期間: ${p.date_from} 〜 ${p.date_to}`,
        p.skipped_opening_rows > 0 ? `開始仕訳(${p.skipped_opening_rows}行)は、取り込みません(開始残高で取り込みます)。` : "",
        `新しく作る科目: ${p.new_accounts.length ? p.new_accounts.join("、") : "なし"}`,
        p.renamed_accounts.length ? `科目名をMFに合わせる: ${p.renamed_accounts.join("、")}` : "",
        `新しく作る補助科目: ${p.new_subs}件`,
        p.unknown_tax.length ? `変換できない税区分(対象外として取り込む): ${p.unknown_tax.join("、")}` : "",
        p.warnings.length ? `\n確認してください:\n${p.warnings.map((w) => "・" + w).join("\n")}` : "",
        p.existing > 0 ? `\n前回のMF取込分(${p.existing}件)は、置き換わります。` : "",
      ].filter(Boolean);
      const ok = await ask(lines.join("\n"), { title: "MFの仕訳を取り込む", kind: "warning" });
      if (!ok) return;
      const r = await api.importMfJournal(client.id, path, until);
      setImportResult(r);
      setMsg({ ok: true, text: `${r.entries}件の仕訳を取り込みました(${r.rows}行)。` });
      await onChanged();
    } catch (e) {
      setMsg({ ok: false, text: String(e) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div style={{ maxWidth: 800 }}>
      <h3 style={{ marginTop: 0 }}>マネーフォワード クラウド会計へ出力</h3>
      <p className="sub">
        確認画面で確定した仕訳を、MFの「仕訳帳インポート」で取り込めるCSVにします。確定していない仕訳は出力されません。
      </p>
      {msg && <div className={msg.ok ? "ok" : "error"} style={{ whiteSpace: "pre-wrap", marginBottom: 10 }}>{msg.text}</div>}

      <div className="row" style={{ alignItems: "center" }}>
        <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
        <span>〜</span>
        <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
        <button onClick={() => { setFrom(fy.from); setTo(fy.to); }}>今期にセット</button>
      </div>
      <p>
        期間内の仕訳: 確定済み <b>{confirmed}</b> 件(出力対象)/ 未確定{" "}
        <b className={unconfirmed ? "bad" : ""}>{unconfirmed}</b> 件(出力されません)
      </p>
      <button className="primary" style={{ marginLeft: 0, marginTop: 0 }} onClick={doExport} disabled={busy || confirmed === 0}>
        MF用CSVを出力…
      </button>

      <h3 style={{ marginTop: 28 }}>MFの仕訳を取り込む</h3>
      <p className="sub">
        MFにすでに入力してある仕訳を、Lumoraに取り込みます(MFの「仕訳帳」→「エクスポート」のCSV)。確定済みで取り込み、MFへの出力の対象にはしません。
        先に、「開始残高」タブで、MFの開始残高を取り込んでおいてください。
      </p>
      <div className="row" style={{ alignItems: "center" }}>
        <button onClick={importJournal} disabled={busy}>MFの仕訳CSVから取り込む…</button>
        <span>この日付まで</span>
        <input type="date" value={until} onChange={(e) => setUntil(e.target.value)} />
        <span className="sub">(空欄ならすべて。テスト用の顧問先で、途中の月までを取り込むときに指定します)</span>
      </div>
      {imported > 0 && <span className="sub" style={{ marginLeft: 10 }}>取込済みのMF仕訳: {imported}件(取り込み直すと置き換わります)</span>}
      {importResult && (
        <ul className="sub">
          <li>作った科目 {importResult.created_accounts}件・科目名の変更 {importResult.renamed_accounts}件・作った補助科目 {importResult.created_subs}件</li>
          {importResult.skipped > 0 && <li className="bad">取り込めなかった仕訳 {importResult.skipped}件</li>}
          {importResult.skipped_reasons.map((r, i) => <li key={i}>{r}</li>)}
          {importResult.unknown_tax.length > 0 && <li>変換できなかった税区分: {importResult.unknown_tax.join("、")}</li>}
          {importResult.warnings.length > 0 && <li>確認してください(MFのデータの見直し):</li>}
          {importResult.warnings.map((w, i) => <li key={"w" + i} style={{ marginLeft: 16 }}>{w}</li>)}
        </ul>
      )}

      <h3 style={{ marginTop: 28 }}>出力の仕様</h3>
      <ul className="sub">
        <li>文字コードはShift-JIS、日付は「2026/10/31」の形式です。</li>
        <li>1つの仕訳は、同じ「取引No」の複数行で出力します(複合仕訳も同じ取引Noにまとまります)。</li>
        <li>インボイス未登録の課税仕入れは、経過措置の割合(80%控除・70%控除など)をインボイス欄に出力します。</li>
        <li>勘定科目・補助科目の名前は、Lumoraの名称のまま出力します。MF側の名称と違う場合は、取込時に確認してください。</li>
        <li>売上返還・仕入返還の税区分名は、MFの表記を確認できていません。使った場合は、下に警告が出ます。</li>
      </ul>
      {result && result.warnings.length > 0 && (
        <>
          <div className="sub">確認してください:</div>
          <ul className="sub">
            {result.warnings.map((w, i) => <li key={i}>{w}</li>)}
          </ul>
        </>
      )}
    </div>
  );
}
