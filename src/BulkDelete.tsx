import { useEffect, useState } from "react";
import { api, type Client } from "./api";

const LABEL: Record<string, string> = { manual: "手入力", evidence: "証憑から(自動)", ics: "ICSから取込", mf: "MFから取込" };

/** 会計期間の仕訳の一括削除。取込元を選び、「削除」と入力して実行する。開始残高は消えない */
export default function BulkDelete({ client, onDone, onClose }: { client: Client; onDone: () => Promise<void>; onClose: () => void }) {
  const from = client.period_from;
  const to = client.period_to;
  const [counts, setCounts] = useState<[string, number, number][]>([]);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [withConfirmed, setWithConfirmed] = useState(false);
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [result, setResult] = useState<number | null>(null);

  const load = () =>
    api.countPeriodEntries(client.id, from, to).then(setCounts).catch((e) => setError(String(e)));
  useEffect(() => {
    load();
  }, [client.id, from, to]);

  const target = counts
    .filter(([s]) => picked.has(s))
    .reduce((a, [, n, c]) => a + (withConfirmed ? n : n - c), 0);
  const skippedConfirmed = counts.filter(([s]) => picked.has(s)).reduce((a, [, , c]) => a + c, 0);
  const ready = target > 0 && typed === "削除" && !busy;

  const run = async () => {
    setBusy(true);
    setError("");
    try {
      const n = await api.deletePeriodEntries(client.id, from, to, [...picked], withConfirmed);
      setResult(n);
      setPicked(new Set());
      setTyped("");
      await load();
      await onDone();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="mf-card" style={{ borderColor: "#d64545", marginBottom: 10 }}>
      <div className="row" style={{ alignItems: "center" }}>
        <b style={{ color: "#b02a2a" }}>仕訳の一括削除</b>
        <span>{from} 〜 {to}</span>
        <span style={{ flex: 1 }} />
        <button onClick={onClose}>閉じる</button>
      </div>
      <p className="sub">この期間の仕訳を、取込元を選んでまとめて削除します。元に戻せません。開始残高(期首の残高)と、証憑の処理状況は変わりません(証憑は再処理されません。やり直すときは、証憑フォルダの「やり直し」で1件ずつ)。</p>
      {counts.length === 0 && <p className="sub">この期間に削除できる仕訳はありません。</p>}
      {counts.map(([s, n, c]) => (
        <label key={s} className="mf-check" style={{ display: "block" }}>
          <input
            type="checkbox"
            checked={picked.has(s)}
            onChange={(e) =>
              setPicked((p) => {
                const q = new Set(p);
                if (e.target.checked) q.add(s);
                else q.delete(s);
                return q;
              })
            }
          />
          {LABEL[s] ?? s}:{n.toLocaleString("ja-JP")}件{c > 0 && `(うち確定済み ${c.toLocaleString("ja-JP")}件)`}
        </label>
      ))}
      <div style={{ marginTop: 6 }}>
        <label className="mf-check" style={{ display: "block" }}>
          <input type="checkbox" checked={withConfirmed} onChange={(e) => setWithConfirmed(e.target.checked)} />
          確定済みの仕訳も削除する(しないときは、確定済みを残します)
        </label>
      </div>
      <div className="row" style={{ alignItems: "center", marginTop: 8, flexWrap: "wrap" }}>
        <span>
          削除する仕訳: <b>{target.toLocaleString("ja-JP")}件</b>
          {!withConfirmed && skippedConfirmed > 0 && `(確定済み ${skippedConfirmed.toLocaleString("ja-JP")}件は残ります)`}
        </span>
        <span>確認のため「削除」と入力</span>
        <input value={typed} onChange={(e) => setTyped(e.target.value)} style={{ width: 80 }} />
        <button className="danger" disabled={!ready} onClick={run}>一括削除する</button>
      </div>
      {result !== null && <p className="sub">{result.toLocaleString("ja-JP")}件の仕訳を削除しました。</p>}
      {error && <div className="error">{error}</div>}
    </div>
  );
}
