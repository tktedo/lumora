import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type ProcessorStatus, type Provider, type StorageStatus } from "./api";

export default function Settings() {
  const [key, setKey] = useState("");
  const [status, setStatus] = useState<ProcessorStatus | null>(null);
  const [model, setModel] = useState("");
  const [provider, setProvider] = useState<Provider>("claude");
  const [localModel, setLocalModel] = useState("");
  const [storage, setStorage] = useState<StorageStatus | null>(null);
  const [storageDir, setStorageDir] = useState("");
  const [intakeBusy, setIntakeBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  const load = () =>
    api
      .processorStatus()
      .then((s) => {
        setStatus(s);
        setModel((m) => m || s.model);
        setLocalModel((m) => m || s.local_model);
        return s;
      })
      .catch((e) => setError(String(e)));
  const loadStorage = () =>
    api
      .storageStatus()
      .then((s) => {
        setStorage(s);
        setStorageDir((d) => d || s.dir);
      })
      .catch((e) => setError(String(e)));
  useEffect(() => {
    load().then((s) => s && setProvider(s.provider));
    loadStorage();
  }, []);

  const saveProvider = async () => {
    setError("");
    setMessage("");
    try {
      await api.saveProvider(provider, localModel);
      setMessage(
        provider === "local"
          ? "ローカルのAI(Ollama)に切り替えました。次の巡回(10秒以内)から使います。"
          : "Claude APIに切り替えました。処理待ちのPDFも、次の巡回から処理します。"
      );
      load();
    } catch (e) {
      setError(String(e));
    }
  };

  const save = async () => {
    setError("");
    setMessage("");
    try {
      await api.saveApiKey(key);
      setKey("");
      setMessage("APIキーを保存しました。次の巡回(10秒以内)から自動仕訳を再開します。");
      load();
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <div style={{ maxWidth: 640 }}>
      <h2>設定</h2>
      <h3 style={{ marginTop: 0 }}>自動処理</h3>
      <label className="mf-check" style={{ display: "flex" }}>
        <input
          type="checkbox"
          checked={status?.auto_process ?? true}
          onChange={async (e) => {
            await api.setAutoProcess(e.target.checked);
            window.dispatchEvent(new Event("auto-process-changed"));
            load();
          }}
        />
        10秒ごとに、処理待ちの証憑をAIで仕訳にする(オフにすると、Claude APIの費用がかからなくなります)
      </label>
      <p className="sub">オフでも、証憑ファイルの登録と LumoraStorage の振り分けは続きます。処理待ちのまま残り、画面の「今すぐスキャン」を押したときだけ処理します。</p>
      <hr />
      <h3>LumoraStorage(資料の置き場)</h3>
      <p className="sub">
        顧問先がバラバラの資料を、このフォルダのトップにPDFで置きます。各ファイルの先頭に、顧問先の表紙(QRコード付き)を付けてください。
        Lumoraが定期的に巡回し、表紙の顧問先IDで振り分けて、表紙を外した1ページずつのPDFを、顧問先の証憑フォルダの「未処理」に置きます。
        元のファイルは「振り分け済み」へ、判定できなかったページは「振り分け不能」へ移します(消しません)。
      </p>
      <div className="row">
        <input style={{ flex: 1 }} value={storageDir} onChange={(e) => setStorageDir(e.target.value)} placeholder="C:\LumoraStorage" />
        <button
          onClick={async () => {
            const d = await open({ directory: true, multiple: false });
            if (typeof d === "string") setStorageDir(d);
          }}
        >
          参照…
        </button>
        <button
          className="primary"
          style={{ marginTop: 0 }}
          onClick={async () => {
            setError("");
            setMessage("");
            try {
              await api.saveStorageDir(storageDir);
              setMessage("LumoraStorageを保存しました。次の巡回から振り分けます。");
              loadStorage();
            } catch (e) {
              setError(String(e));
            }
          }}
        >
          保存
        </button>
        <button
          disabled={!storage?.dir || intakeBusy}
          onClick={async () => {
            setError("");
            setMessage("");
            setIntakeBusy(true);
            try {
              const r = await api.intakeNow();
              setMessage(`${r.files}件のファイルを振り分けました(顧問先へ ${r.pages}ページ、振り分け不能 ${r.unsorted_pages}ページ)`);
              loadStorage();
            } catch (e) {
              setError(String(e));
            } finally {
              setIntakeBusy(false);
            }
          }}
        >
          今すぐ振り分け
        </button>
      </div>
      {storage && storage.unsorted > 0 && (
        <div className="banner warn">「振り分け不能」に {storage.unsorted} ファイルが残っています。顧問先IDの登録を確認してください(登録後、中身は手で顧問先のフォルダへ移してください)。</div>
      )}
      {storage?.last && (
        <div className="sub">
          直近: {storage.last.per_client.map(([n, c]) => `${n} ${c}ページ`).join("、") || "振り分けなし"}
          {storage.last.notes.length > 0 && (
            <ul style={{ margin: "4px 0 0 18px", padding: 0 }}>{storage.last.notes.map((n, i) => <li key={i}>{n}</li>)}</ul>
          )}
        </div>
      )}
      <hr />
      <label>
        使用するAI {status && <span className="sub">(現在: {status.provider === "local" ? `ローカル(${status.local_model})` : "Claude API"})</span>}
      </label>
      <div className="row" style={{ gap: 16 }}>
        <label style={{ fontWeight: "normal" }}>
          <input type="radio" name="provider" checked={provider === "claude"} onChange={() => setProvider("claude")} /> Claude API(クラウド・高精度)
        </label>
        <label style={{ fontWeight: "normal" }}>
          <input type="radio" name="provider" checked={provider === "local"} onChange={() => setProvider("local")} /> ローカル(Ollama・PCの外に出さない)
        </label>
      </div>
      {provider === "local" && (
        <>
          <label>ローカルのモデル名(Ollama)</label>
          <input style={{ width: "100%", boxSizing: "border-box" }} value={localModel} onChange={(e) => setLocalModel(e.target.value)} placeholder="gemma4:e4b" />
        </>
      )}
      <div><button className="primary" onClick={saveProvider}>切り替えを保存</button></div>
      <p className="sub">
        ローカルでは、Ollamaを起動しておく必要があります。PDFは読めないため、処理待ちのまま残り、Claude APIに戻すと処理されます(画像・CSVは処理します)。
        CPUだけのPCでは、1件に数分かかることがあり、精度もClaudeより下がります。結果は必ず確認画面で確認してください。
      </p>
      <hr />
      <label>Anthropic APIキー {status && <span className="sub">({status.has_api_key ? "登録済み" : "未登録"})</span>}</label>
      <input
        type="password"
        style={{ width: "100%", boxSizing: "border-box" }}
        value={key}
        onChange={(e) => setKey(e.target.value)}
        placeholder="sk-ant-..."
      />
      <div><button className="primary" onClick={save} disabled={!key.trim()}>保存</button></div>
      {message && <div className="ok">{message}</div>}
      {error && <div className="error">{error}</div>}
      <label>使用するClaudeモデル(APIのモデルID)</label>
      <div className="row">
        <input style={{ flex: 1 }} value={model} onChange={(e) => setModel(e.target.value)} />
        <button
          onClick={async () => {
            setError("");
            setMessage("");
            try {
              await api.saveModel(model);
              setMessage("モデルを保存しました。エラーになった証憑は「証憑フォルダ」の「再試行」で再実行できます。");
              load();
            } catch (e) {
              setError(String(e));
            }
          }}
        >
          保存
        </button>
      </div>
      <p className="sub">モデルIDは Anthropic の公式ドキュメント(Models overview)で確認できます。廃止されたIDを指定すると404エラーになります。</p>
      <p className="sub">
        APIキーはWindowsの資格情報マネージャーに保存されます。環境変数 ANTHROPIC_API_KEY が設定されている場合はそれも使えます。
      </p>
      <div className="banner warn" style={{ marginTop: 16 }}>
        Claude APIを使う設定では、証憑ファイル(PDF・画像)の内容がAnthropic APIに送信されます(ローカルの設定では、送信されません)。
        顧問先との契約や守秘義務上の取り扱いをご確認のうえご利用ください。
      </div>
    </div>
  );
}
