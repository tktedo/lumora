import { useEffect, useState } from "react";
import { api, type Account, type Client, type Entry, type TaxSetting } from "./api";
import type { Preset } from "./EntryForm";
import { effectiveTaxSetting, fiscalRange, fiscalYearOf, sideText, yen } from "./util";

type Props = {
  client: Client;
  accounts: Account[];
  entries: Entry[];
  taxSettings: TaxSetting[];
  onStart: (p: Preset) => void;
  onEdit: (e: Entry) => void;
  onChanged: () => Promise<void>;
};

type Balances = { kariBarai: number; kariUke: number; stockOpening: number };

/** 決算整理仕訳の入力(ひな形から始める)と、入力済みの決算整理仕訳の一覧 */
export default function ClosingTab({ client, accounts, entries, taxSettings, onStart, onEdit, onChanged }: Props) {
  const fy = fiscalRange(client.fiscal_end_month);
  const from = client.period_from || fy.from;
  const to = client.period_to || fy.to;
  const setting = effectiveTaxSetting(taxSettings, fiscalYearOf(to, client.fiscal_end_month)).setting;
  const exclusive = setting.status === "taxable" && setting.method === "exclusive";
  const [bal, setBal] = useState<Balances>({ kariBarai: 0, kariUke: 0, stockOpening: 0 });
  const [error, setError] = useState("");

  const id = (name: string) => accounts.find((a) => a.name === name)?.id ?? null;
  const closing = entries.filter((e) => e.closing);

  // 消費税の精算・棚卸の振替で、いまの残高を初期値に入れる
  useEffect(() => {
    api
      .trialBalance(client.id, from, from, to, exclusive ? "exclusive" : "inclusive")
      .then((d) => {
        const sum = (name: string, debit: boolean) =>
          d.rows
            .filter((r) => r.name === name)
            .reduce((a, r) => a + (debit ? r.pre_dr - r.pre_cr + r.dr - r.cr : r.pre_cr - r.pre_dr + r.cr - r.dr), 0);
        setBal({
          kariBarai: sum("仮払消費税", true),
          kariUke: sum("仮受消費税", false),
          stockOpening: d.rows.filter((r) => r.name === "商品").reduce((a, r) => a + r.pre_dr - r.pre_cr, 0),
        });
        setError("");
      })
      .catch((e) => setError(String(e)));
  }, [client.id, from, to, exclusive, entries]);

  const L = (side: "debit" | "credit", name: string, amount: number | null = null) => ({
    side,
    account_id: id(name),
    amount,
  });

  const templates: { title: string; note: string; make: () => Preset }[] = [
    {
      title: "減価償却費の計上",
      note: "減価償却費 / 固定資産(直接法)。貸方の固定資産と金額を入力します。",
      make: () => ({ date: to, description: "減価償却費の計上", lines: [L("debit", "減価償却費"), { side: "credit", account_id: null, amount: null }] }),
    },
    {
      title: "期末商品棚卸の振替",
      note: "期首商品棚卸高 / 商品 と 商品 / 期末商品棚卸高。期首の商品残高を入れてあります。期末の棚卸高を入力します。",
      make: () => ({
        date: to,
        description: "期末商品棚卸の振替",
        lines: [
          L("debit", "期首商品棚卸高", bal.stockOpening || null),
          L("debit", "商品"),
          L("credit", "商品", bal.stockOpening || null),
          L("credit", "期末商品棚卸高"),
        ],
      }),
    },
    {
      title: "法人税等の計上",
      note: "法人税等 / 未払法人税等。金額を入力します。",
      make: () => ({ date: to, description: "法人税等の計上", lines: [L("debit", "法人税等"), L("credit", "未払法人税等")] }),
    },
    exclusive
      ? {
          title: "消費税の精算(税抜経理)",
          note: `仮受消費税 ${yen(bal.kariUke)}円 と 仮払消費税 ${yen(bal.kariBarai)}円 を相殺し、差額を未払消費税(還付は未収入金)にします。金額は現在の残高で、納付税額(中間納付の控除など)に合わせて直してください。`,
          make: () => {
            const diff = bal.kariUke - bal.kariBarai;
            const lines = [L("debit", "仮受消費税", bal.kariUke || null), L("credit", "仮払消費税", bal.kariBarai || null)];
            if (diff > 0) lines.push(L("credit", "未払消費税", diff));
            else if (diff < 0) lines.push(L("debit", "未収入金", -diff));
            return { date: to, description: "消費税の精算", lines };
          },
        }
      : {
          title: "消費税の計上(税込経理)",
          note: "租税公課 / 未払消費税。納付税額を入力します。",
          make: () => ({ date: to, description: "消費税の計上", lines: [L("debit", "租税公課"), L("credit", "未払消費税")] }),
        },
    {
      title: "未払費用の計上",
      note: "費用 / 未払費用。借方の費用科目と金額を入力します。",
      make: () => ({ date: to, description: "未払費用の計上", lines: [{ side: "debit", account_id: null, amount: null }, L("credit", "未払費用")] }),
    },
    {
      title: "その他(自由に入力)",
      note: "決算整理仕訳として、日付・科目・金額を自由に入力します。",
      make: () => ({ date: to, description: "", lines: [{ side: "debit", account_id: null, amount: null }, { side: "credit", account_id: null, amount: null }] }),
    },
  ];

  return (
    <div>
      <p className="sub">
        決算整理仕訳は、日付を決算日にして入力します。保存した仕訳は「確認」タブで確定してください。ICSへは「決修」(決算整理仕訳)として出力されます。
        決算期: {from} 〜 {to}({exclusive ? "税抜経理" : "税込経理または免税"})
      </p>
      {error && <div className="error">{error}</div>}

      <h3 style={{ marginTop: 6 }}>ひな形から入力</h3>
      <div className="closing-templates">
        {templates.map((t) => (
          <div key={t.title} className="form-box" style={{ maxWidth: 360 }}>
            <b>{t.title}</b>
            <div className="sub" style={{ margin: "4px 0 8px" }}>{t.note}</div>
            <button className="primary" style={{ margin: 0, padding: "4px 14px" }} onClick={() => onStart(t.make())}>入力する</button>
          </div>
        ))}
      </div>

      <h3>入力済みの決算整理仕訳</h3>
      <table>
        <thead><tr><th>日付</th><th>摘要</th><th>借方</th><th>貸方</th><th className="num">金額</th><th>状態</th><th /></tr></thead>
        <tbody>
          {closing.map((e) => (
            <tr key={e.id}>
              <td>{e.date}</td>
              <td>{e.description}</td>
              <td>{sideText(e, "debit")}</td>
              <td>{sideText(e, "credit")}</td>
              <td className="num">{yen(e.amount)}</td>
              <td>{e.confirmed ? <span className="badge st-done">確定</span> : <span className="badge">未確定</span>}</td>
              <td>
                {!e.confirmed && <button onClick={() => onEdit(e)}>修正</button>}
                {!e.confirmed && (
                  <button onClick={async () => { await api.confirmEntries(client.id, [e.id]); await onChanged(); }}>確定</button>
                )}
                {e.confirmed && (
                  <button onClick={async () => { await api.unconfirmEntry(client.id, e.id); await onChanged(); }}>確定解除</button>
                )}
              </td>
            </tr>
          ))}
          {closing.length === 0 && <tr><td colSpan={7} className="empty">決算整理仕訳はまだありません</td></tr>}
        </tbody>
      </table>
    </div>
  );
}
