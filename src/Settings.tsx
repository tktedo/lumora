import { useEffect, useState } from "react";
import { api, type ProcessorStatus } from "./api";

export default function Settings() {
  const [key, setKey] = useState("");
  const [status, setStatus] = useState<ProcessorStatus | null>(null);
  const [model, setModel] = useState("");
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");

  const load = () =>
    api
      .processorStatus()
      .then((s) => {
        setStatus(s);
        setModel((m) => m || s.model);
      })
      .catch((e) => setError(String(e)));
  useEffect(() => {
    load();
  }, []);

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
              setMessage("モデルを保存しました。エラーになった証憑は証憑タブの「再試行」で再実行できます。");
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
        証憑の自動仕訳では、証憑ファイル(PDF・画像)の内容がAnthropic APIに送信されます。
        顧問先との契約や守秘義務上の取り扱いをご確認のうえご利用ください。
      </div>
    </div>
  );
}
