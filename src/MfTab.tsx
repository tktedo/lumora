import { useState } from "react";
import { save } from "@tauri-apps/plugin-dialog";
import { api, type Client, type Entry, type ExportResult } from "./api";
import { fiscalRange } from "./util";

type Props = {
  client: Client;
  entries: Entry[];
};

/** マネーフォワード クラウド会計へ取り込むCSVを出力する */
export default function MfTab({ client, entries }: Props) {
  const fy = client.period_from && client.period_to
    ? { from: client.period_from, to: client.period_to }
    : fiscalRange(client.fiscal_end_month);
  const [from, setFrom] = useState(fy.from);
  const [to, setTo] = useState(fy.to);
  const [result, setResult] = useState<ExportResult | null>(null);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState(false);

  // ICSから取り込んだ仕訳・開始残高はMFには出力しない
  const range = entries.filter((e) => e.date >= from && e.date <= to && !e.source.startsWith("ics"));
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
