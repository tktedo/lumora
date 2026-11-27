import { useEffect, useState } from "react";
import { ask, open } from "@tauri-apps/plugin-dialog";
import { api, type Client, type EvalReport, type Evidence } from "./api";
import { yen } from "./util";

type Props = {
  client: Client;
  evidences: Evidence[];
  onReload: () => Promise<void>;
  onClientUpdated: () => Promise<void>;
  onOpenSettings: () => void;
};

const STATUS_LABEL: Record<Evidence["status"], string> = {
  pending: "処理待ち",
  processing: "処理中",
  done: "仕訳済み",
  error: "エラー",
  duplicate: "重複",
  skipped: "対象外",
};

export default function EvidenceTab({ client, evidences, onReload, onOpenSettings }: Props) {
  const [hasKey, setHasKey] = useState(true);
  const [scanning, setScanning] = useState(false);
  const [error, setError] = useState("");
  // 正解(MFの仕訳)との照合
  const [evalFrom, setEvalFrom] = useState(client.period_from);
  const [evalTo, setEvalTo] = useState(client.period_to);
  const [report, setReport] = useState<EvalReport | null>(null);
  const [evalBusy, setEvalBusy] = useState(false);

  const runEvaluate = async () => {
    setError("");
    const path = await open({ multiple: false, filters: [{ name: "CSV", extensions: ["csv"] }] });
    if (!path || Array.isArray(path)) return;
    setEvalBusy(true);
    try {
      setReport(await api.evaluateEvidenceRun(client.id, path, evalFrom, evalTo));
    } catch (e) {
      setError(String(e));
    } finally {
      setEvalBusy(false);
    }
  };
  const reprocess = async (e: Evidence) => {
    const ok = await ask(
      `「${e.file_name}」から作った、未確定の仕訳を消して、もう一度処理します。\n確定済みの仕訳は、消えません。よろしいですか?`,
      { title: "証憑をやり直す", kind: "warning" },
    );
    if (!ok) return;
    setError("");
    try {
      await api.reprocessEvidence(client.id, e.id);
      await onReload();
    } catch (err) {
      setError(String(err));
    }
  };
  const pct = (a: number, b: number) => (b === 0 ? "-" : `${((a / b) * 100).toFixed(1)}%`);

  useEffect(() => {
    api.processorStatus().then((s) => setHasKey(s.provider === "local" || s.has_api_key)).catch(() => {});
  }, [evidences]);

  const scan = async () => {
    setScanning(true);
    setError("");
    try {
      await api.scanNow();
      await onReload();
    } catch (e) {
      setError(String(e));
    } finally {
      setScanning(false);
    }
  };

  return (
    <div>
      {!hasKey && (
        <div className="banner warn">
          APIキーが未設定のため自動仕訳は停止しています。<button onClick={onOpenSettings}>設定を開く</button>
        </div>
      )}
      <p>
        証憑の保存先: <code>{client.evidence_dir}</code>(変更は「事業所設定」で)
      </p>
      <p className="sub">
        このフォルダ(サブフォルダ含む)にPDF・画像(png/jpg/gif/webp)・CSV・テキストを置くと、アプリを開いている間は約10秒ごとに検出して自動で仕訳します。
        アプリを閉じている間に追加されたファイルは、次に起動したときにまとめて処理されます。
      </p>
      <div className="row" style={{ marginBottom: 10 }}>
        <button className="primary" style={{ marginTop: 0 }} onClick={scan} disabled={scanning}>
          {scanning ? "確認中…" : "今すぐ確認"}
        </button>
        <button onClick={onReload}>表示を更新</button>
      </div>
      {error && <div className="error">{error}</div>}

      <details style={{ margin: "14px 0" }}>
        <summary><b>正解との照合</b>(証憑から作った仕訳を、MFの仕訳と比べる)</summary>
        <p className="sub" style={{ marginTop: 6 }}>
          MFの「仕訳帳」をエクスポートしたCSV(正解)を選ぶと、この顧問先で、証憑から作った仕訳と、明細の1行ごとに比べて、一致率と、違いを表示します。
          テスト用の顧問先で、MFの仕訳を「この日付まで」だけ取り込み、残りの月を証憑から作って、照合する、という使い方を想定しています。
        </p>
        <div className="row" style={{ alignItems: "center", flexWrap: "wrap" }}>
          <span>照合する期間</span>
          <input type="date" value={evalFrom} onChange={(e) => setEvalFrom(e.target.value)} />
          <span>〜</span>
          <input type="date" value={evalTo} onChange={(e) => setEvalTo(e.target.value)} />
          <button onClick={runEvaluate} disabled={evalBusy}>{evalBusy ? "照合中…" : "正解のCSVを選んで照合…"}</button>
        </div>
        {report && (
          <div style={{ marginTop: 10 }}>
            <table style={{ maxWidth: 640 }}>
              <tbody>
                <tr><td>仕訳の数</td><td className="num">正解 {report.answer_entries} 本 / 作成 {report.produced_entries} 本</td></tr>
                <tr><td>明細の数</td><td className="num">正解 {report.answer_lines} 行 / 作成 {report.produced_lines} 行</td></tr>
                <tr>
                  <td><b>範囲を絞った照合</b><br /><span className="sub">作った仕訳と重なる、正解の仕訳だけを対象</span></td>
                  <td className="num">
                    重なる正解の仕訳 <b>{report.touched_entries}</b> 本・明細 {report.touched_lines} 行のうち、<b>{report.touched_matched}</b> 行が一致
                    (<b>{pct(report.touched_matched, report.touched_lines)}</b>)
                  </td>
                </tr>
                <tr><td>正解に対応がない、作った仕訳</td><td className="num"><b>{report.new_entries.length}</b> 本(まだ入力されていない可能性。内容を、目で確認)</td></tr>
                <tr><td>明細の一致(科目・金額)</td><td className="num"><b>{report.matched_loose}</b> 行(正解の {pct(report.matched_loose, report.answer_lines)})</td></tr>
                <tr><td>明細の一致(補助科目まで)</td><td className="num"><b>{report.matched_strict}</b> 行(正解の {pct(report.matched_strict, report.answer_lines)})</td></tr>
                <tr><td>仕訳1本が、正解と完全一致</td><td className="num"><b>{report.exact_entries}</b> 本(正解の {pct(report.exact_entries, report.answer_entries)})</td></tr>
                <tr><td>一致した行のうち、税区分が違う</td><td className="num">{report.tax_mismatches} 行</td></tr>
              </tbody>
            </table>
            {report.account_diffs.length > 0 && (
              <>
                <h4 style={{ margin: "12px 0 4px" }}>科目ごとの合計の差(差の大きい順)</h4>
                <table style={{ maxWidth: 760 }}>
                  <thead><tr><th>科目</th><th className="num">正解 借方</th><th className="num">作成 借方</th><th className="num">正解 貸方</th><th className="num">作成 貸方</th></tr></thead>
                  <tbody>
                    {report.account_diffs.map((d) => (
                      <tr key={d.account}>
                        <td>{d.account}</td>
                        <td className="num">{yen(d.answer_debit)}</td>
                        <td className={"num" + (d.answer_debit !== d.produced_debit ? " bad" : "")}>{yen(d.produced_debit)}</td>
                        <td className="num">{yen(d.answer_credit)}</td>
                        <td className={"num" + (d.answer_credit !== d.produced_credit ? " bad" : "")}>{yen(d.produced_credit)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </>
            )}
            {report.touched_missing.length > 0 && (
              <>
                <h4 style={{ margin: "12px 0 4px" }}>重なる正解の仕訳のうち、作られていない明細(情報が足りない・まとめ方が違う、など)</h4>
                <ul className="sub" style={{ margin: 0 }}>{report.touched_missing.map((m, i) => <li key={i}>{m}</li>)}</ul>
              </>
            )}
            {report.new_entries.length > 0 && (
              <>
                <h4 style={{ margin: "12px 0 4px" }}>正解に対応がない、作った仕訳(まだ入力されていない可能性)</h4>
                <ul className="sub" style={{ margin: 0 }}>{report.new_entries.map((m, i) => <li key={i}>{m}</li>)}</ul>
              </>
            )}
            {report.missing.length > 0 && (
              <>
                <h4 style={{ margin: "12px 0 4px" }}>正解にあって、作られていない明細(先頭の{report.missing.length}行)</h4>
                <ul className="sub" style={{ margin: 0 }}>{report.missing.map((m, i) => <li key={i}>{m}</li>)}</ul>
              </>
            )}
            {report.extra.length > 0 && (
              <>
                <h4 style={{ margin: "12px 0 4px" }}>作られたが、正解にない明細(先頭の{report.extra.length}行)</h4>
                <ul className="sub" style={{ margin: 0 }}>{report.extra.map((m, i) => <li key={i}>{m}</li>)}</ul>
              </>
            )}
          </div>
        )}
      </details>

      <table>
        <thead><tr><th>ファイル</th><th>状態</th><th>備考</th><th>取り込み日時</th><th /></tr></thead>
        <tbody>
          {evidences.map((e) => (
            <tr key={e.id}>
              <td title={e.path}>{e.file_name}</td>
              <td><span className={"badge st-" + e.status}>{STATUS_LABEL[e.status]}</span></td>
              <td className="sub">{e.error}</td>
              <td className="sub">{e.created_at}</td>
              <td>
                {e.status === "error" && (
                  <button onClick={async () => { await api.retryEvidence(client.id, e.id); await onReload(); }}>再試行</button>
                )}
                {(e.status === "done" || e.status === "error" || e.status === "skipped") && (
                  <button onClick={() => reprocess(e)} title="この証憑から作った未確定の仕訳を消して、もう一度処理します">やり直し</button>
                )}
              </td>
            </tr>
          ))}
          {evidences.length === 0 && <tr><td colSpan={5} className="empty">まだ証憑がありません</td></tr>}
        </tbody>
      </table>
    </div>
  );
}
