import { useEffect, useMemo, useState } from "react";
import { api, type Client, type TaxSetting } from "./api";
import { SIMPLIFIED_CATEGORIES, effectiveTaxSetting, fiscalYearOf, fyLabel, taxWarnings, ymd } from "./util";

type Props = {
  client: Client;
  settings: TaxSetting[];
  onChanged: () => Promise<void>;
};

const METHOD_LABEL: Record<TaxSetting["method"], string> = { inclusive: "税込経理", exclusive: "税抜経理" };
const CALC_LABEL: Record<TaxSetting["calc"], string> = {
  none: "—",
  standard: "原則課税",
  simplified: "簡易課税",
  special20: "2割特例",
  special30: "3割特例(個人・令和9〜10年分)",
};

export function summarize(t: TaxSetting): string {
  if (t.status === "exempt") return "免税事業者(税込経理)";
  const cat = t.calc === "simplified" ? `(第${t.simplified_category}種)` : "";
  return `課税事業者・${METHOD_LABEL[t.method]}・${CALC_LABEL[t.calc]}${cat}`;
}

export default function TaxSettings({ client, settings, onChanged }: Props) {
  const currentFy = fiscalYearOf(ymd(new Date()), client.fiscal_end_month);
  const [fy, setFy] = useState(currentFy);
  const eff = useMemo(() => effectiveTaxSetting(settings, fy), [settings, fy]);
  const [draft, setDraft] = useState<TaxSetting>(eff.setting);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState("");

  // 年度や保存内容が変わったらフォームを読み込み直す
  useEffect(() => {
    setDraft(eff.setting);
  }, [eff]);

  const years = useMemo(() => {
    const set = new Set<number>([currentFy - 3, currentFy - 2, currentFy - 1, currentFy, currentFy + 1]);
    settings.forEach((s) => set.add(s.fiscal_year));
    return [...set].sort((a, b) => b - a);
  }, [settings, currentFy]);

  const patch = (p: Partial<TaxSetting>) => {
    setSaved("");
    setDraft((d) => ({ ...d, ...p }));
  };

  const save = async () => {
    setError("");
    setSaved("");
    const s: TaxSetting = { ...draft, fiscal_year: fy };
    if (s.status === "exempt") {
      s.invoice_registered = false;
      s.registration_number = "";
      s.small_amount_rule = false;
    } else if (!s.invoice_registered) {
      s.registration_number = "";
    }
    try {
      await api.saveTaxSetting(client.id, s);
      await onChanged();
      setSaved(`${fyLabel(fy, client)}の設定を保存しました`);
    } catch (e) {
      setError(String(e));
    }
  };

  const remove = async () => {
    setError("");
    try {
      await api.deleteTaxSetting(client.id, fy);
      await onChanged();
      setSaved(`${fyLabel(fy, client)}の個別設定を削除しました(前年度の設定を引き継ぎます)`);
    } catch (e) {
      setError(String(e));
    }
  };

  const taxable = draft.status === "taxable";
  const hasExact = settings.some((s) => s.fiscal_year === fy);
  const warnings = taxWarnings({ ...draft, fiscal_year: fy }, client);
  const cat = SIMPLIFIED_CATEGORIES.find((c) => c.value === draft.simplified_category);

  return (
    <div style={{ maxWidth: 760 }}>
      <p className="sub">
        消費税の取扱いは事業年度ごとに設定します。設定のない年度は、直前の年度の設定を引き継ぎます。
        設定は仕訳入力の税区分欄の表示と、試算表の税込/税抜表示に反映されます(納付税額の試算は未対応です)。
      </p>

      <label>設定する年度</label>
      <select value={fy} onChange={(e) => { setFy(Number(e.target.value)); setSaved(""); setError(""); }}>
        {years.map((y) => (
          <option key={y} value={y}>
            {fyLabel(y, client)}{y === currentFy ? "(今期)" : ""}{settings.some((s) => s.fiscal_year === y) ? " ●設定あり" : ""}
          </option>
        ))}
      </select>
      {eff.none && <div className="sub">この顧問先はまだ消費税の設定がありません(免税事業者・税込経理として扱っています)。</div>}
      {eff.inherited && <div className="sub">この年度の個別設定はありません。前年度までの設定を引き継いで表示しています。保存すると、この年度の設定になります。</div>}

      <label>事業者区分</label>
      <select
        value={draft.status}
        onChange={(e) => {
          const status = e.target.value as TaxSetting["status"];
          patch(
            status === "exempt"
              ? { status, method: "inclusive", calc: "none", simplified_category: 0 }
              : { status, method: draft.method, calc: draft.calc === "none" ? "standard" : draft.calc }
          );
        }}
      >
        <option value="exempt">免税事業者(税込経理)</option>
        <option value="taxable">課税事業者</option>
      </select>

      {taxable && (
        <>
          <label>経理方式</label>
          <select value={draft.method} onChange={(e) => patch({ method: e.target.value as TaxSetting["method"] })}>
            <option value="inclusive">税込経理(消費税を費用・収益に含めて処理)</option>
            <option value="exclusive">税抜経理(仮払消費税・仮受消費税を使う)</option>
          </select>

          <label>課税方式</label>
          <select
            value={draft.calc}
            onChange={(e) => {
              const calc = e.target.value as TaxSetting["calc"];
              patch({ calc, simplified_category: calc === "simplified" ? draft.simplified_category || 5 : 0 });
            }}
          >
            <option value="standard">原則課税</option>
            <option value="simplified">簡易課税</option>
            <option value="special20">2割特例</option>
            <option value="special30">3割特例(個人・令和9〜10年分)</option>
          </select>

          {draft.calc === "simplified" && (
            <>
              <label>簡易課税の事業区分</label>
              <select value={draft.simplified_category} onChange={(e) => patch({ simplified_category: Number(e.target.value) })}>
                {SIMPLIFIED_CATEGORIES.map((c) => (
                  <option key={c.value} value={c.value}>{c.label} みなし仕入率{c.rate}%</option>
                ))}
              </select>
              {cat && <div className="sub">みなし仕入率 {cat.rate}%(複数の事業を営む場合は、事業ごとの区分が必要です。ここでは主たる事業区分を選んでください)</div>}
            </>
          )}

          <label style={{ display: "flex", gap: 6, alignItems: "center" }}>
            <input type="checkbox" checked={draft.invoice_registered} onChange={(e) => patch({ invoice_registered: e.target.checked })} />
            適格請求書発行事業者(インボイス)に登録している
          </label>
          {draft.invoice_registered && (
            <>
              <label>登録番号</label>
              <input value={draft.registration_number} placeholder="T1234567890123" maxLength={14}
                onChange={(e) => patch({ registration_number: e.target.value })} />
            </>
          )}

          {draft.calc === "standard" && (
            <label style={{ display: "flex", gap: 6, alignItems: "center" }}>
              <input type="checkbox" checked={draft.small_amount_rule} onChange={(e) => patch({ small_amount_rule: e.target.checked })} />
              少額特例を適用する(1万円未満の課税仕入れは、インボイス未登録の相手先でも全額控除として扱う)
            </label>
          )}
        </>
      )}

      {warnings.length > 0 && (
        <div className="banner warn" style={{ marginTop: 16 }}>
          <b>確認事項</b>
          <ul style={{ margin: "6px 0 0", paddingLeft: 20 }}>
            {warnings.map((w, i) => <li key={i}>{w}</li>)}
          </ul>
        </div>
      )}

      <div>
        <button className="primary" onClick={save}>{fyLabel(fy, client)}の設定を保存</button>
        {hasExact && <button onClick={remove} style={{ marginLeft: 12 }}>この年度の個別設定を削除</button>}
      </div>
      {error && <div className="error">{error}</div>}
      {saved && <div className="ok">{saved}</div>}

      <h3>設定の履歴</h3>
      <table>
        <thead><tr><th>年度</th><th>内容</th><th>インボイス</th></tr></thead>
        <tbody>
          {[...settings].sort((a, b) => b.fiscal_year - a.fiscal_year).map((s) => (
            <tr key={s.fiscal_year} className="clickable" onClick={() => setFy(s.fiscal_year)}>
              <td>{fyLabel(s.fiscal_year, client)}</td>
              <td>{summarize(s)}</td>
              <td>{s.invoice_registered ? `登録済 ${s.registration_number}` : "未登録"}</td>
            </tr>
          ))}
          {settings.length === 0 && <tr><td colSpan={3} className="empty">設定はまだありません</td></tr>}
        </tbody>
      </table>
      <p className="sub">
        ※ 適用要件の説明は目安です。制度は改正されるため、実際の適用可否・経過措置の割合・期限は国税庁の最新情報で確認してください。
      </p>
    </div>
  );
}
