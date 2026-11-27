import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import type { ClientKind, NewClient, Software } from "./api";
import { fiscalRange } from "./util";

type Props = {
  initial?: NewClient;
  submitLabel: string;
  onSubmit: (c: NewClient) => Promise<void>;
  onCancel?: () => void;
};

export async function pickFolder(): Promise<string | null> {
  const dir = await open({ directory: true, multiple: false });
  return typeof dir === "string" ? dir : null;
}

export default function ClientForm({ initial, submitLabel, onSubmit, onCancel }: Props) {
  const [name, setName] = useState(initial?.name ?? "");
  const [kind, setKind] = useState<ClientKind>(initial?.kind ?? "法人");
  const [month, setMonth] = useState(initial?.fiscal_end_month ?? 3);
  const [dir, setDir] = useState(initial?.evidence_dir ?? "");
  const [code, setCode] = useState(initial?.client_code ?? "");
  const [software, setSoftware] = useState<Software>(initial?.software ?? "");
  const defaultPeriod = fiscalRange(initial?.fiscal_end_month ?? 3);
  const [periodFrom, setPeriodFrom] = useState(initial?.period_from ?? defaultPeriod.from);
  const [periodTo, setPeriodTo] = useState(initial?.period_to ?? defaultPeriod.to);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const browse = async () => {
    const picked = await pickFolder();
    if (picked) setDir(picked);
  };

  const submit = async () => {
    setError("");
    setBusy(true);
    try {
      await onSubmit({
        name,
        kind,
        fiscal_end_month: kind === "個人" ? 12 : month,
        evidence_dir: dir,
        client_code: code.trim(),
        software,
        period_from: periodFrom,
        period_to: periodTo,
      });
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="form-box">
      <label>顧問先名</label>
      <input style={{ width: "100%", boxSizing: "border-box" }} value={name} onChange={(e) => setName(e.target.value)} />
      <div className="row">
        <div>
          <label>区分</label>
          <select value={kind} onChange={(e) => setKind(e.target.value as ClientKind)}>
            <option value="法人">法人</option>
            <option value="個人">個人事業主</option>
          </select>
        </div>
        <div>
          <label>決算月</label>
          <select value={kind === "個人" ? 12 : month} disabled={kind === "個人"} onChange={(e) => setMonth(Number(e.target.value))}>
            {Array.from({ length: 12 }, (_, i) => i + 1).map((m) => (
              <option key={m} value={m}>{m}月</option>
            ))}
          </select>
        </div>
      </div>
      <label>顧問先ID(資料の表紙のQRコードの番号。LumoraStorageの振り分けに使います)</label>
      <input style={{ width: 160 }} inputMode="numeric" value={code} onChange={(e) => setCode(e.target.value)} placeholder="10034" />
      <label>使っている会計ソフト</label>
      <select value={software} onChange={(e) => setSoftware(e.target.value as Software)}>
        <option value="">未設定</option>
        <option value="mf">マネーフォワード クラウド会計</option>
        <option value="ics">ICS</option>
        <option value="none">Lumoraのみ</option>
      </select>
      <label>会計期間(この期間の日付の仕訳だけ入力できます)</label>
      <div className="row" style={{ alignItems: "center" }}>
        <input type="date" value={periodFrom} onChange={(e) => setPeriodFrom(e.target.value)} />
        <span>〜</span>
        <input type="date" value={periodTo} onChange={(e) => setPeriodTo(e.target.value)} />
        <button onClick={() => {
          const r = fiscalRange(kind === "個人" ? 12 : month);
          setPeriodFrom(r.from);
          setPeriodTo(r.to);
        }}>今期にセット</button>
      </div>
      <label>証憑の保存先フォルダ(このフォルダを監視して自動で仕訳します)</label>
      <div className="row">
        <input style={{ flex: 1 }} value={dir} onChange={(e) => setDir(e.target.value)} placeholder="C:\顧問先\〇〇商事\証憑" />
        <button onClick={browse}>参照…</button>
      </div>
      <div className="row" style={{ marginTop: 14 }}>
        <button className="primary" style={{ marginTop: 0 }} onClick={submit} disabled={busy}>{submitLabel}</button>
        {onCancel && <button onClick={onCancel}>キャンセル</button>}
      </div>
      {error && <div className="error">{error}</div>}
    </div>
  );
}
