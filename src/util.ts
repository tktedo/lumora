import type { Account, Client, Entry, Side, TaxCode, TaxSetting } from "./api";

const pad = (n: number) => String(n).padStart(2, "0");

export const yen = (n: number) => n.toLocaleString("ja-JP");
/** 金額の表示。マイナスは ▲ を付ける(例: ▲1,234) */
export const tri = (n: number) => (n < 0 ? `▲${(-n).toLocaleString("ja-JP")}` : n.toLocaleString("ja-JP"));
/** 割合(%)の表示。マイナスは ▲ を付ける */
export const triPct = (n: number) => (n < 0 ? `▲${(-n).toFixed(1)}%` : `${n.toFixed(1)}%`);

/** ローカル日付をYYYY-MM-DDにする(toISOStringはUTCになり日本ではずれるため使わない) */
export const ymd = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;

const lastDay = (y: number, m: number) => new Date(y, m, 0).getDate();

export function monthRange(today = new Date()) {
  const y = today.getFullYear();
  const m = today.getMonth() + 1;
  return { from: `${y}-${pad(m)}-01`, to: `${y}-${pad(m)}-${pad(lastDay(y, m))}` };
}

/** 決算月から、今日が属する事業年度の開始日・終了日を求める */
export function fiscalRange(endMonth: number, today = new Date()) {
  const y = today.getFullYear();
  const m = today.getMonth() + 1;
  const endYear = m <= endMonth ? y : y + 1;
  const startYear = endMonth === 12 ? endYear : endYear - 1;
  const startMonth = endMonth === 12 ? 1 : endMonth + 1;
  return {
    from: `${startYear}-${pad(startMonth)}-01`,
    to: `${endYear}-${pad(endMonth)}-${pad(lastDay(endYear, endMonth))}`,
  };
}

/** 顧問先の「当期」。会計期間が設定されていればその期間、なければ今日が属する事業年度 */
export function clientPeriod(c: Pick<Client, "fiscal_end_month" | "period_from" | "period_to">, today = new Date()) {
  if (c.period_from && c.period_to) return { from: c.period_from, to: c.period_to };
  return fiscalRange(c.fiscal_end_month, today);
}

/** 顧問先の当期の事業年度(消費税の設定の年度) */
export function clientFiscalYear(c: Pick<Client, "fiscal_end_month" | "period_from" | "period_to">, today = new Date()): number {
  return fiscalYearOf(clientPeriod(c, today).to, c.fiscal_end_month);
}

export type PeriodOption = { from: string; to: string; fy: number; current: boolean };

/** 顧問先の会計期間の一覧(新しい順)。いまの会計期間から、仕訳のある最も古い事業年度まで。
 *  年度繰越した顧問先では、締めた過去の期が並ぶ。開始残高の仕訳(期首の前日付け)は、期を増やさない */
export function periodOptions(c: Client, entries: Entry[]): PeriodOption[] {
  const cur = clientPeriod(c);
  const em = c.fiscal_end_month;
  const curFy = fiscalYearOf(cur.to, em);
  const dates = entries.filter((e) => e.source !== "ics_opening").map((e) => e.date).filter((d) => d < cur.from);
  const oldest = dates.length ? dates.reduce((a, b) => (a < b ? a : b)) : cur.from;
  const out: PeriodOption[] = [{ ...cur, fy: curFy, current: true }];
  for (let fy = curFy - 1; fy >= 1990; fy--) {
    const b = fiscalYearBounds(fy, em);
    if (b.to < oldest) break;
    out.push({ ...b, fy, current: false });
  }
  return out;
}

/** 画面の「当月」。今日が会計期間の中なら今月、外なら会計期間の最終月 */
export function clientMonth(c: Pick<Client, "fiscal_end_month" | "period_from" | "period_to">, today = new Date()) {
  const p = clientPeriod(c, today);
  const t = ymd(today);
  return monthRange(t >= p.from && t <= p.to ? today : new Date(Number(p.to.slice(0, 4)), Number(p.to.slice(5, 7)) - 1, 1));
}

/** from〜to に含まれる月(YYYY-MM)の一覧 */
export function monthsInRange(from: string, to: string): string[] {
  const out: string[] = [];
  let y = Number(from.slice(0, 4));
  let m = Number(from.slice(5, 7));
  const endY = Number(to.slice(0, 4));
  const endM = Number(to.slice(5, 7));
  while (y < endY || (y === endY && m <= endM)) {
    out.push(`${y}-${pad(m)}`);
    m += 1;
    if (m > 12) {
      m = 1;
      y += 1;
    }
  }
  return out;
}

export type Deadline = { date: string; days: number; label: string; client?: string };

/**
 * 申告・納付期限の目安。
 * 土日祝による翌営業日への繰り延べ、延長特例、納期の特例などは考慮していない。
 */
export function upcomingDeadlines(clients: Client[], today = new Date(), withinDays = 75): Deadline[] {
  const base = new Date(today.getFullYear(), today.getMonth(), today.getDate());
  const out: Deadline[] = [];
  const push = (due: Date, label: string, client?: string) => {
    const days = Math.round((due.getTime() - base.getTime()) / 86400000);
    if (days >= 0 && days <= withinDays) out.push({ date: ymd(due), days, label, client });
  };

  // 毎月10日: 源泉所得税の納付
  const thisMonth10 = new Date(base.getFullYear(), base.getMonth(), 10);
  push(
    base.getDate() <= 10 ? thisMonth10 : new Date(base.getFullYear(), base.getMonth() + 1, 10),
    "源泉所得税の納付(納期の特例を受けていない場合)"
  );

  for (const c of clients) {
    if (c.kind === "法人") {
      // 決算日の翌日から2か月以内(法人税・消費税など)
      for (const endY of [base.getFullYear() - 1, base.getFullYear(), base.getFullYear() + 1]) {
        const dueMonth = c.fiscal_end_month + 2; // 1始まり、12超は翌年へ繰り上げ
        const dueY = endY + (dueMonth > 12 ? 1 : 0);
        const dueM = ((dueMonth - 1) % 12) + 1;
        push(
          new Date(dueY, dueM - 1, lastDay(dueY, dueM)),
          `法人税等の申告・納付期限(決算月 ${c.fiscal_end_month}月)`,
          c.name
        );
      }
    } else {
      for (const y of [base.getFullYear(), base.getFullYear() + 1]) {
        push(new Date(y, 2, 15), "所得税の確定申告・納付期限", c.name);
        push(new Date(y, 2, 31), "個人事業主の消費税の申告・納付期限", c.name);
      }
    }
  }
  return out.sort((a, b) => a.days - b.days);
}

/** "YYYY-MM-DD" をローカル日付に変換 */
export function parseYmd(s: string): Date {
  const [y, m, d] = s.split("-").map(Number);
  return new Date(y, (m || 1) - 1, d || 1);
}

/** 仕訳の借方・貸方の表示用(補助科目があれば「科目/補助科目」) */
export const sideLabel = (account: string, sub: string | null) => (sub ? `${account}/${sub}` : account);

/** 試算表の期間表示。月初〜月末ならYYYY/MM、そうでなければYYYY/MM/DD */
export function periodLabel(from: string, to: string): string {
  const slash = (s: string) => s.replace(/-/g, "/");
  const f = from.endsWith("-01") ? slash(from.slice(0, 7)) : slash(from);
  const t = new Date(Number(to.slice(0, 4)), Number(to.slice(5, 7)), 0).getDate() === Number(to.slice(8, 10))
    ? slash(to.slice(0, 7))
    : slash(to);
  return `${f}〜${t}`;
}

// ---------- 消費税 ----------

export const TAX_CODES: { code: TaxCode; label: string; taxable: boolean }[] = [
  { code: "taxable_sale", label: "課税売上", taxable: true },
  { code: "taxable_purchase", label: "課税仕入", taxable: true },
  { code: "sale_return", label: "売上返還等", taxable: true },
  { code: "purchase_return", label: "仕入返還等", taxable: true },
  { code: "nontax_sale", label: "非課税売上", taxable: false },
  { code: "nontax_purchase", label: "非課税仕入", taxable: false },
  { code: "out_of_scope", label: "不課税・対象外", taxable: false },
];
export const taxLabel = (code: TaxCode) => TAX_CODES.find((t) => t.code === code)?.label ?? code;
export const isTaxable = (code: TaxCode) => TAX_CODES.find((t) => t.code === code)?.taxable ?? false;
export const isPurchaseKind = (code: TaxCode) => code === "taxable_purchase" || code === "purchase_return";

/** 税込金額に含まれる消費税額(円未満切り捨て。バックエンドと同じ計算) */
export const taxIncluded = (amount: number, rate: number) =>
  rate > 0 ? Math.floor((amount * rate) / (100 + rate)) : 0;

/** 借方・貸方の科目の既定税区分から税区分を推定(借方優先) */
export function suggestTax(debit: Account | undefined, credit: Account | undefined): { code: TaxCode; rate: number } {
  for (const a of [debit, credit]) {
    if (a && a.default_tax_code !== "out_of_scope") return { code: a.default_tax_code, rate: a.default_tax_rate };
  }
  return { code: "out_of_scope", rate: 0 };
}

/** 日付が属する事業年度(終了日の属する年) */
export function fiscalYearOf(date: string, endMonth: number): number {
  const y = Number(date.slice(0, 4));
  const m = Number(date.slice(5, 7));
  return y + (m > endMonth ? 1 : 0);
}

/** 事業年度の開始日・終了日 */
export function fiscalYearBounds(fy: number, endMonth: number) {
  const startYear = endMonth === 12 ? fy : fy - 1;
  const startMonth = endMonth === 12 ? 1 : endMonth + 1;
  return {
    from: `${startYear}-${pad(startMonth)}-01`,
    to: `${fy}-${pad(endMonth)}-${pad(lastDay(fy, endMonth))}`,
  };
}

/** 年度の表示名(個人=「2026年分」、法人=「2027年3月期」) */
/** 西暦の年を和暦に(例: 2026 → 令和8、2019 → 令和元) */
export function eraYear(y: number): string {
  if (y >= 2019) return y === 2019 ? "令和元" : `令和${y - 2018}`;
  if (y >= 1989) return y === 1989 ? "平成元" : `平成${y - 1988}`;
  return `昭和${y - 1925}`;
}
/** 事業年度の和暦表示(例: 令和8年12月期 / 令和8年分) */
export const fyLabelWareki = (fy: number, c: Client) =>
  c.kind === "個人" && c.fiscal_end_month === 12 ? `${eraYear(fy)}年分` : `${eraYear(fy)}年${c.fiscal_end_month}月期`;

/** 税率の表示。8%は、2019年10月以降は軽減税率なので「軽減8%」と明記する(それ以前の8%は、そのまま) */
export const rateText = (rate: number, date?: string) => (rate === 8 && (!date || date >= "2019-10-01") ? "軽減8%" : `${rate}%`);

/** 消費税の区分の表示(例: 原則課税・税抜経理 / 簡易課税(第5種)・税込経理 / 免税・税込経理) */
export function taxStatusLabel(t: TaxSetting): string {
  const method = t.method === "exclusive" ? "税抜経理" : "税込経理";
  if (t.status === "exempt") return `免税・${method}`;
  const calc =
    t.calc === "simplified" ? `簡易課税(第${t.simplified_category}種)` : t.calc === "special20" ? "2割特例" : t.calc === "special30" ? "3割特例" : "原則課税";
  return `${calc}・${method}`;
}

export const fyLabel = (fy: number, c: Client) =>
  c.kind === "個人" && c.fiscal_end_month === 12 ? `${fy}年分` : `${fy}年${c.fiscal_end_month}月期`;

/** 年度の設定。なければ直前の年度から引き継ぎ、それもなければ免税事業者・税込経理 */
export function effectiveTaxSetting(settings: TaxSetting[], fy: number): { setting: TaxSetting; inherited: boolean; none: boolean } {
  const exact = settings.find((t) => t.fiscal_year === fy);
  if (exact) return { setting: exact, inherited: false, none: false };
  const prior = settings.filter((t) => t.fiscal_year < fy).sort((a, b) => b.fiscal_year - a.fiscal_year)[0];
  if (prior) return { setting: { ...prior, fiscal_year: fy }, inherited: true, none: false };
  return {
    setting: {
      fiscal_year: fy, status: "exempt", method: "inclusive", calc: "none", simplified_category: 0,
      invoice_registered: false, registration_number: "", small_amount_rule: false,
    },
    inherited: false,
    none: true,
  };
}

export const SIMPLIFIED_CATEGORIES: { value: number; label: string; rate: number }[] = [
  { value: 1, label: "第1種(卸売業)", rate: 90 },
  { value: 2, label: "第2種(小売業・農林水産業(飲食料品))", rate: 80 },
  { value: 3, label: "第3種(製造業・建設業など)", rate: 70 },
  { value: 4, label: "第4種(飲食店業・その他)", rate: 60 },
  { value: 5, label: "第5種(サービス業・金融保険業など)", rate: 50 },
  { value: 6, label: "第6種(不動産業)", rate: 40 },
];

/**
 * 設定内容に応じた注意書き(適用要件の目安)。制度は改正されるため、必ず国税庁の最新情報で確認すること。
 */
export function taxWarnings(t: TaxSetting, client: Client): string[] {
  const out: string[] = [];
  const b = fiscalYearBounds(t.fiscal_year, client.fiscal_end_month);
  if (t.status === "exempt") {
    out.push("免税事業者は消費税の申告・納付が不要です(基準期間・特定期間の課税売上高が1,000万円以下の場合)。インボイス発行事業者に登録すると免税事業者ではいられません。");
    return out;
  }
  if (t.calc === "special20") {
    if (!(b.from <= "2026-09-30" && b.to >= "2023-10-01")) {
      out.push("2割特例は令和5年10月1日〜令和8年9月30日の日を含む課税期間に限られます。この年度は対象外の可能性が高いです。");
    }
    if (!t.invoice_registered) {
      out.push("2割特例は、インボイス発行事業者の登録を受けたことで免税事業者から課税事業者になった方が対象です。登録の有無を確認してください。");
    }
    out.push("2割特例は届出不要で、申告書に適用を記載して選択します。簡易課税の届出を出している場合は適用できません。");
  }
  if (t.calc === "special30") {
    if (client.kind !== "個人") out.push("3割特例は個人事業者のみが対象とされています(要確認)。");
    if (t.fiscal_year < 2027 || t.fiscal_year > 2028) out.push("3割特例の対象は令和9年・10年分とされています(要確認)。この年度は対象外の可能性があります。");
    out.push("3割特例は令和8年度税制改正の内容で、国税庁の最新の公表内容で必ず確認してください。");
  }
  if (t.calc === "simplified") {
    out.push("簡易課税は、基準期間の課税売上高が5,000万円以下で、適用を受けようとする課税期間の開始前に「簡易課税制度選択届出書」を提出している場合に限り適用できます(一度選ぶと原則2年間継続)。");
  }
  if (t.calc === "standard") {
    out.push("原則課税では、インボイス未登録の事業者からの課税仕入れは経過措置の割合までしか仕入税額控除できません(〜2026/9/30は80%、2026/10/1〜は70%、以降段階的に縮小)。仕訳に仕入先の登録状況を入力してください。");
  }
  if (!t.invoice_registered) {
    out.push("インボイス発行事業者に登録していない課税事業者です。売上先には適格請求書を発行できません。");
  }
  return out;
}

/** 税区分の消費税が現れる側(課税仕入・売上返還・非課税仕入=借方、それ以外=貸方) */
export const taxSideOf = (code: TaxCode): Side =>
  code === "taxable_purchase" || code === "sale_return" || code === "nontax_purchase" ? "debit" : "credit";

/** 科目の既定の税区分を、借方・貸方のどちらに置くかに合わせて読み替える(売上高を借方→売上返還 など) */
export function codeForSide(code: TaxCode, side: Side): TaxCode {
  const debit = side === "debit";
  if (code === "taxable_purchase" || code === "purchase_return") return debit ? "taxable_purchase" : "purchase_return";
  if (code === "taxable_sale" || code === "sale_return") return debit ? "sale_return" : "taxable_sale";
  return code;
}

/** その側で選べる税区分(課税は、消費税が現れる側と合うものだけ) */
export const taxCodesForSide = (side: Side) => TAX_CODES.filter((t) => !t.taxable || taxSideOf(t.code) === side);

/** 仕訳の借方・貸方の表示(複数行なら「、」区切り) */
export const sideText = (e: Entry, side: Side) =>
  e.lines.filter((l) => l.side === side).map((l) => sideLabel(l.account, l.sub)).join("、");

/** 日付(YYYY-MM-DD)の1年前(2/29は2/28に寄せる) */
export function yearAgo(d: string): string {
  const [y, m, day] = d.split("-").map(Number);
  const last = new Date(y - 1, m, 0).getDate();
  return `${y - 1}-${pad(m)}-${pad(Math.min(day, last))}`;
}

/** 期首日の前日(開始残高の仕訳の日付) */
export function prevDay(date: string): string {
  const [y, m, d] = date.split("-").map(Number);
  const t = new Date(y, m - 1, d - 1);
  return `${t.getFullYear()}-${pad(t.getMonth() + 1)}-${pad(t.getDate())}`;
}
