import { useEffect, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { api, type BackupInfo, type Client } from "./api";

const kb = (n: number) => (n >= 1024 * 1024 ? `${(n / 1024 / 1024).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`);

/** バックアップ。仕訳の一括削除・取込の置き換え・年度繰越などの前に、自動でコピーを残す。ここから、元に戻せる */
export default function BackupPanel({ client, onRestored }: { client: Client; onRestored: () => Promise<void> }) {
  const [list, setList] = useState<BackupInfo[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");

  const load = () => api.listBackups(client.id).then(setList).catch((e) => setError(String(e)));
  useEffect(() => {
    load();
  }, [client.id]);

  const now = async () => {
    setBusy(true);
    setError("");
    try {
      await api.backupNow(client.id);
      setMessage("バックアップを作りました");
      await load();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  const restore = async (b: BackupInfo) => {
    const ok = await ask(
      `「${client.name}」のデータを、${b.created} のバックアップ(${b.reason})の状態に戻します。\n戻す前の状態も、バックアップとして残します。よろしいですか?`,
      { title: "バックアップから戻す", kind: "warning" },
    );
    if (!ok) return;
    setBusy(true);
    setError("");
    try {
      await api.restoreBackup(client.id, b.file);
      setMessage(`${b.created} の状態に戻しました`);
      await load();
      await onRestored();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div style={{ marginTop: 28 }}>
      <h3>バックアップ</h3>
      <p className="sub">
        仕訳の一括削除、ICS・MFの取込の置き換え、開始残高の変更、年度繰越の前に、自動でコピーを残します(新しい30件まで)。
        ここから、その時点の状態に戻せます。
      </p>
      <div className="row" style={{ alignItems: "center", marginBottom: 8 }}>
        <button onClick={now} disabled={busy}>今すぐバックアップ</button>
        {message && <span className="ok" style={{ margin: 0 }}>{message}</span>}
      </div>
      {error && <div className="error">{error}</div>}
      <table className="tb" style={{ maxWidth: 720 }}>
        <thead>
          <tr><th>日時</th><th>理由</th><th className="num">サイズ</th><th /></tr>
        </thead>
        <tbody>
          {list.map((b) => (
            <tr key={b.file}>
              <td style={{ whiteSpace: "nowrap" }}>{b.created}</td>
              <td>{b.reason}</td>
              <td className="num">{kb(b.size)}</td>
              <td><button disabled={busy} onClick={() => restore(b)}>この状態に戻す</button></td>
            </tr>
          ))}
          {list.length === 0 && <tr><td colSpan={4} className="empty">バックアップはまだありません</td></tr>}
        </tbody>
      </table>
    </div>
  );
}
