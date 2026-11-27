import { useEffect, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { api, type CarryPreview, type Client, type ClientKind, type Software } from "./api";
import { pickFolder } from "./ClientForm";
import { fiscalRange } from "./util";

type Props = {
  client: Client;
  locked: string | null;
  onReload: () => Promise<void>;
  onClientUpdated: () => Promise<void>;
  onDeleted: () => Promise<void>;
  onGoTax: () => void;
};

/** 使用ソフトごとの、処理ルールの雛形(例の文言。顧問先に合わせて書き換える) */
const RULE_TEMPLATE: Record<Exclude<Software, "">, string> = {
  mf: "- 銀行・クレジットカード・Airレジなど、MFが自動取得する資料は、仕訳にしない(対象外にする)\n- Lumoraで仕訳にするのは、MFに連携のない資料(請求書・精算書・領収書・給与など)",
  ics: "- ICSには自動取得がないので、通帳・クレジットカードの明細も、仕訳にする\n- 通帳の入出金は、相手科目が不明なら、仮払金・仮受金ではなく、要確認にする",
  none: "",
};

const SOFTWARE_LABEL: Record<Software, string> = {
  "": "未設定",
  mf: "マネーフォワード クラウド会計",
  ics: "ICS",
  none: "Lumoraのみ",
};

/** 事業所(顧問先)の設定。基本情報・会計期間・証憑の保存先・処理ルール・削除 */
export default function ClientSettings({ client, locked, onReload, onClientUpdated, onDeleted, onGoTax }: Props) {
  const [name, setName] = useState(client.name);
  const [kind, setKind] = useState<ClientKind>(client.kind);
  const [month, setMonth] = useState(client.fiscal_end_month);
  const [code, setCode] = useState(client.client_code);
  const [software, setSoftware] = useState<Software>(client.software);
  const [pFrom, setPFrom] = useState(client.period_from);
  const [pTo, setPTo] = useState(client.period_to);
  const [dir, setDir] = useState(client.evidence_dir);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);

  const [rules, setRules] = useState("");
  const [rulesSaved, setRulesSaved] = useState("");
  const [rulesMsg, setRulesMsg] = useState("");

  useEffect(() => {
    api.getClientRules(client.id).then((r) => { setRules(r); setRulesSaved(r.trim()); }).catch(() => {});
  }, [client.id]);

  const fem = kind === "個人" ? 12 : month;
  const dirty =
    name !== client.name || kind !== client.kind || fem !== client.fiscal_end_month || code.trim() !== client.client_code ||
    software !== client.software || pFrom !== client.period_from || pTo !== client.period_to || dir !== client.evidence_dir;

  const save = async () => {
    setMsg(null);
    try {
      await api.updateClient(client.id, {
        name,
        kind,
        fiscal_end_month: fem,
        evidence_dir: dir,
        client_code: code.trim(),
        software,
        period_from: pFrom,
        period_to: pTo,
      });
      await onClientUpdated();
      setMsg({ ok: true, text: "保存しました" });
    } catch (e) {
      setMsg({ ok: false, text: String(e) });
    }
  };

  const saveRules = async () => {
    setRulesMsg("");
    try {
      await api.saveClientRules(client.id, rules);
      setRulesSaved(rules.trim());
      setRulesMsg("保存しました。次に処理する証憑から、反映されます。");
    } catch (e) {
      setRulesMsg(String(e));
    }
  };

  const remove = async () => {
    const ok = await ask(
      `「${client.name}」を顧問先の一覧から外します。\n仕訳のデータと証憑のファイルは、削除せずに残します。よろしいですか?`,
      { title: "顧問先を一覧から外す", kind: "warning" },
    );
    if (!ok) return;
    try {
      const text = await api.deleteClient(client.id);
      await onDeleted();
      window.alert(text);
    } catch (e) {
      setMsg({ ok: false, text: String(e) });
    }
  };

  // 年度繰越
  const [carry, setCarry] = useState<CarryPreview | null>(null);
  const [carryMsg, setCarryMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [carryBusy, setCarryBusy] = useState(false);
  const yen = (n: number) => `${n < 0 ? "△" : ""}${Math.abs(n).toLocaleString("ja-JP")}円`;
  const showCarry = async () => {
    setCarryMsg(null);
    try {
      setCarry(await api.carryPreview(client.id));
    } catch (e) {
      setCarry(null);
      setCarryMsg({ ok: false, text: String(e) });
    }
  };
  const doCarry = async () => {
    if (!carry) return;
    const ok = await ask(
      `${client.period_from} 〜 ${client.period_to} を締めて、${carry.new_from} 〜 ${carry.new_to} に繰り越します。\n締めた期の仕訳は、追加・修正・削除ができなくなります(解除はできます)。よろしいですか?`,
      { title: "年度繰越", kind: "warning" },
    );
    if (!ok) return;
    setCarryBusy(true);
    try {
      const r = await api.carryForward(client.id);
      await onClientUpdated();
      await onReload();
      setCarry(null);
      setCarryMsg({ ok: true, text: `繰り越しました。会計期間は ${r.new_from} 〜 ${r.new_to} になりました。` });
    } catch (e) {
      setCarryMsg({ ok: false, text: String(e) });
    } finally {
      setCarryBusy(false);
    }
  };
  const undoCarry = async () => {
    const ok = await ask(
      `直近の年度繰越を取り消します。\n・繰り越した開始残高を削除します\n・${locked} までの締めを、繰越の前の状態に戻します\n・会計期間を、繰越の前の期に戻します\n次の期に仕訳があるときは、取り消せません。よろしいですか?`,
      { title: "繰越の取り消し", kind: "warning" },
    );
    if (!ok) return;
    try {
      const [from, to] = await api.undoCarry(client.id);
      await onClientUpdated();
      await onReload();
      setCarry(null);
      setCarryMsg({ ok: true, text: `繰越を取り消しました。会計期間は ${from} 〜 ${to} に戻りました。直したあと、もう一度繰り越してください。` });
    } catch (e) {
      setCarryMsg({ ok: false, text: String(e) });
    }
  };
  const unlock = async () => {
    const ok = await ask(
      `${locked} までの締めを解除します。解除すると、その期の仕訳を変更できます(変更した場合は、もう一度、年度繰越をやり直してください)。よろしいですか?`,
      { title: "締めの解除", kind: "warning" },
    );
    if (!ok) return;
    try {
      await api.unlockPeriod(client.id);
      await onReload();
      setCarryMsg({ ok: true, text: "締めを解除しました。会計期間は、必要なら上で戻してください。" });
    } catch (e) {
      setCarryMsg({ ok: false, text: String(e) });
    }
  };

  const section = { marginBottom: 24 } as const;

  return (
    <div style={{ maxWidth: 720 }}>
      <h3 style={{ marginTop: 0 }}>事業所設定</h3>

      <div style={section}>
        <h4>基本情報</h4>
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
            <select value={fem} disabled={kind === "個人"} onChange={(e) => setMonth(Number(e.target.value))}>
              {Array.from({ length: 12 }, (_, i) => i + 1).map((m) => (
                <option key={m} value={m}>{m}月</option>
              ))}
            </select>
          </div>
          <div>
            <label>顧問先ID(資料の表紙の番号)</label>
            <input style={{ width: 140 }} inputMode="numeric" value={code} onChange={(e) => setCode(e.target.value)} placeholder="10034" />
          </div>
        </div>
        <p className="sub">顧問先IDは、LumoraStorageに置いた資料を、この顧問先へ振り分けるときの番号です(表紙のQRコード・「顧問先ID」の数字)。</p>
        <label>使っている会計ソフト</label>
        <select value={software} onChange={(e) => setSoftware(e.target.value as Software)}>
          {(Object.keys(SOFTWARE_LABEL) as Software[]).map((s) => (
            <option key={s} value={s}>{SOFTWARE_LABEL[s]}</option>
          ))}
        </select>
        <p className="sub">マネーフォワードの顧問先ではICS連携を、ICSの顧問先ではMF連携を、サイドバーから隠します。</p>
      </div>

      <div style={section}>
        <h4>会計期間(この期間の日付の仕訳だけ入力できます)</h4>
        <div className="row" style={{ alignItems: "center" }}>
          <input type="date" value={pFrom} onChange={(e) => setPFrom(e.target.value)} />
          <span>〜</span>
          <input type="date" value={pTo} onChange={(e) => setPTo(e.target.value)} />
          <button onClick={() => { const r = fiscalRange(fem); setPFrom(r.from); setPTo(r.to); }}>今期にセット</button>
        </div>
        <p className="sub">
          期間の外の日付は、手入力でも証憑からの自動仕訳でも登録できません(自動仕訳は「エラー」になります)。開始残高を入れる場合は、開始日を期首より前にしてください。
        </p>
      </div>

      <div style={section}>
        <h4>証憑の保存先フォルダ</h4>
        <div className="row">
          <input style={{ flex: 1 }} value={dir} onChange={(e) => setDir(e.target.value)} />
          <button onClick={async () => { const d = await pickFolder(); if (d) setDir(d); }}>参照…</button>
        </div>
        <p className="sub">このフォルダ(サブフォルダ含む)を監視して、自動で仕訳します。LumoraStorageから振り分けた資料は、この中の「未処理」に入ります。</p>
      </div>

      <div className="row" style={{ alignItems: "center", marginBottom: 24 }}>
        <button className="primary" style={{ marginTop: 0 }} onClick={save} disabled={!dirty}>保存</button>
        {dirty && <span className="sub">未保存の変更があります</span>}
        {msg && <span className={msg.ok ? "ok" : "error"}>{msg.text}</span>}
      </div>

      <div style={section}>
        <h4>年度繰越・期の締め</h4>
        <p className="sub">
          期の仕訳がすべて確定したら、期末の貸借対照表の残高を、次の期の開始残高にして繰り越します。
          {client.kind === "個人"
            ? "個人事業主は、その期の所得と、事業主借・事業主貸を、元入金に組み入れます(事業主借・事業主貸は0に戻ります)。"
            : "その期の損益は、繰越利益剰余金に組み入れます。"}
          繰り越すと、終わった期は締まり、仕訳の追加・修正・削除・確定解除ができなくなります。
          直したいときは「繰越を取り消す」(開始残高・締め・会計期間を元に戻す)を使い、直したあと、もう一度繰り越します。
          「締めだけ解除」は、開始残高と会計期間をそのままにして、締めだけを外します。
        </p>
        {locked && (
          <div className="banner">
            🔒 {locked} までの期は締め済みです。
            <button onClick={undoCarry}>繰越を取り消す…</button>
            <button onClick={unlock}>締めだけ解除…</button>
          </div>
        )}
        <div className="row" style={{ alignItems: "center" }}>
          <button style={{ marginLeft: 0 }} onClick={showCarry} disabled={!client.period_from || !client.period_to}>
            {client.period_from} 〜 {client.period_to} を繰り越す…
          </button>
        </div>
        {carry && (
          <div className="form-box" style={{ marginTop: 8 }}>
            <div>次の期: <b>{carry.new_from} 〜 {carry.new_to}</b></div>
            <div>この期の{carry.profit >= 0 ? "利益" : "損失"}: <b>{yen(Math.abs(carry.profit))}</b> → {carry.equity_account}に組み入れ</div>
            <div>開始残高の行数: {carry.lines} 行{carry.opening_exists && "(次の期の開始残高がすでにあるので、置き換えます)"}</div>
            {carry.unconfirmed > 0 && (
              <div className="banner warn">未確定の仕訳が {carry.unconfirmed} 件あります。すべて確定してから繰り越してください。</div>
            )}
            {carry.warnings.map((w, i) => <div key={i} className="banner warn">{w}</div>)}
            <button
              className="primary"
              style={{ marginLeft: 0 }}
              onClick={doCarry}
              disabled={carryBusy || carry.unconfirmed > 0 || carry.warnings.length > 0 || carry.lines === 0}
            >
              繰り越して、この期を締める
            </button>
          </div>
        )}
        {carryMsg && <div className={carryMsg.ok ? "ok" : "error"}>{carryMsg.text}</div>}
      </div>

      <div style={section}>
        <h4>処理ルール(証憑から仕訳を作るときに、AIへ渡す指示)</h4>
        <p className="sub">
          この顧問先に固有の決まりごとを、箇条書きで書きます。過去の仕訳の「いつものやり方」は自動で参照するので、過去の仕訳に現れない決まりを書いてください。
        </p>
        {software && RULE_TEMPLATE[software] && (
          <button
            style={{ marginLeft: 0 }}
            onClick={() => {
              const t = RULE_TEMPLATE[software];
              if (!rules.includes(t)) setRules((r) => (r.trim() ? r.trim() + "\n" : "") + t);
              setRulesMsg("");
            }}
          >
            {SOFTWARE_LABEL[software]}の雛形を入れる
          </button>
        )}
        <textarea
          value={rules}
          onChange={(e) => { setRules(e.target.value); setRulesMsg(""); }}
          rows={9}
          style={{ width: "100%", boxSizing: "border-box", marginTop: 6 }}
          placeholder="- 売上は、精算書の対象月の月末日付で計上する&#10;- ..."
        />
        <div className="row" style={{ alignItems: "center" }}>
          <button onClick={saveRules} disabled={rules.trim() === rulesSaved}>ルールを保存</button>
          {rulesMsg && <span className="sub">{rulesMsg}</span>}
        </div>
      </div>

      <div style={section}>
        <h4>消費税</h4>
        <p className="sub">課税事業者・課税方式・インボイスなどは、年度ごとに設定します。</p>
        <button style={{ marginLeft: 0 }} onClick={onGoTax}>消費税の設定を開く</button>
      </div>

      <div style={section}>
        <h4>顧問先を一覧から外す</h4>
        <p className="sub">一覧から外すだけで、仕訳のデータと証憑のファイルは削除しません。</p>
        <button style={{ marginLeft: 0, color: "#b42318" }} onClick={remove}>この顧問先を一覧から外す…</button>
      </div>
    </div>
  );
}
