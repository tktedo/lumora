import { useEffect, useState } from "react";
import { api, type Client, type Evidence } from "./api";
import { pickFolder } from "./ClientForm";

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
};

export default function EvidenceTab({ client, evidences, onReload, onClientUpdated, onOpenSettings }: Props) {
  const [hasKey, setHasKey] = useState(true);
  const [scanning, setScanning] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    api.processorStatus().then((s) => setHasKey(s.has_api_key)).catch(() => {});
  }, [evidences]);

  const changeFolder = async () => {
    const dir = await pickFolder();
    if (!dir) return;
    try {
      await api.updateClient(client.id, {
        name: client.name,
        kind: client.kind,
        fiscal_end_month: client.fiscal_end_month,
        evidence_dir: dir,
        period_from: client.period_from,
        period_to: client.period_to,
      });
      await onClientUpdated();
    } catch (e) {
      setError(String(e));
    }
  };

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
        証憑の保存先: <code>{client.evidence_dir}</code> <button onClick={changeFolder}>変更…</button>
      </p>
      <p className="sub">
        このフォルダ(サブフォルダ含む)にPDF・画像(png/jpg/gif/webp)を置くと、アプリを開いている間は約10秒ごとに検出して自動で仕訳します。
        アプリを閉じている間に追加されたファイルは、次に起動したときにまとめて処理されます。
      </p>
      <div className="row" style={{ marginBottom: 10 }}>
        <button className="primary" style={{ marginTop: 0 }} onClick={scan} disabled={scanning}>
          {scanning ? "確認中…" : "今すぐ確認"}
        </button>
        <button onClick={onReload}>表示を更新</button>
      </div>
      {error && <div className="error">{error}</div>}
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
              </td>
            </tr>
          ))}
          {evidences.length === 0 && <tr><td colSpan={5} className="empty">まだ証憑がありません</td></tr>}
        </tbody>
      </table>
    </div>
  );
}
