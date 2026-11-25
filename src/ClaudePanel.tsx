import { useState } from "react";
import { api } from "./api";

export default function ClaudePanel({ clientId, onOpenSettings }: { clientId: number; onOpenSettings: () => void }) {
  const [question, setQuestion] = useState("直近の仕訳に誤りや気になる点がないか確認してください。");
  const [answer, setAnswer] = useState("");
  const [error, setError] = useState("");
  const [loading, setLoading] = useState(false);

  const ask = async () => {
    setLoading(true);
    setError("");
    setAnswer("");
    try {
      setAnswer(await api.askClaude(clientId, question));
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  };

  return (
    <div style={{ maxWidth: 720 }}>
      <label>この顧問先の仕訳(新しい順100件)をもとにClaudeに質問できます</label>
      <textarea rows={4} value={question} onChange={(e) => setQuestion(e.target.value)} />
      <button className="primary" onClick={ask} disabled={loading || !question.trim()}>
        {loading ? "問い合わせ中…" : "Claudeに聞く"}
      </button>
      {error && (
        <div className="error">
          {error} <button onClick={onOpenSettings}>設定を開く</button>
        </div>
      )}
      {answer && <pre className="answer">{answer}</pre>}
    </div>
  );
}
