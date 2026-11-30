import type { TbRow, TrialBalanceData } from "./api";

export type Report = "貸借対照表" | "損益計算書";

export type Row = {
  kind: "account" | "sub" | "total" | "profit" | "heading";
  label: string;
  /** 区分の入れ子の深さ(字下げ用)。0が最上位 */
  depth: number;
  pre: number; // 前期残高
  dr: number; // 借方金額
  cr: number; // 貸方金額
  bal: number; // 期間残高
  ratio: number | null; // 構成比(%)
  ratioEligible: boolean;
  /** 前期比較: 前期の構成比(%) */
  prevRatio?: number | null;
  /** 前期比較: 前期の期間残高(比較しないときは undefined) */
  prev?: number;
  /** 科目行: 科目のID。補助科目があるとき hasSubs が true */
  accountId?: number;
  hasSubs?: boolean;
  /** 補助科目の行: 親の科目のID(開閉の対象) */
  parent?: number;
  /** 補助科目の行: 補助科目のID(補助科目なしは -1)。元帳へのリンクに使う */
  subId?: number;
};

type Cols = { pre: number; dr: number; cr: number; bal: number; preNet: number; balNet: number; cmp: number; cmpNet: number };
const zero = (): Cols => ({ pre: 0, dr: 0, cr: 0, bal: 0, preNet: 0, balNet: 0, cmp: 0, cmpNet: 0 });
const addCols = (a: Cols, b: Cols): Cols => ({
  pre: a.pre + b.pre,
  dr: a.dr + b.dr,
  cr: a.cr + b.cr,
  bal: a.bal + b.bal,
  preNet: a.preNet + b.preNet,
  balNet: a.balNet + b.balNet,
  cmp: a.cmp + b.cmp,
  cmpNet: a.cmpNet + b.cmpNet,
});
const isZero = (c: Cols) => !(c.pre || c.dr || c.cr || c.bal || c.cmp);

// ---- 勘定科目の貸借区分 ----
const BS_DEBIT = new Set([
  "現金及び預金", "売上債権", "有価証券", "棚卸資産", "その他流動資産",
  "有形固定資産", "無形固定資産", "投資その他の資産", "繰延資産", "諸口",
]);
const PL_CREDIT = new Set(["売上高", "営業外収益", "特別利益"]);

type Nature = "dr" | "cr";
export const natureOf = (report: Report, category: string): Nature =>
  report === "貸借対照表" ? (BS_DEBIT.has(category) ? "dr" : "cr") : PL_CREDIT.has(category) ? "cr" : "dr";

function colsFrom(r: Pick<TbRow, "pre_dr" | "pre_cr" | "dr" | "cr">, nature: Nature): Cols {
  const pre = nature === "dr" ? r.pre_dr - r.pre_cr : r.pre_cr - r.pre_dr;
  const bal = pre + (nature === "dr" ? r.dr - r.cr : r.cr - r.dr);
  const sign = nature === "cr" ? 1 : -1; // 「貸方を正」とした損益(利益)計算用
  return { pre, dr: r.dr, cr: r.cr, bal, preNet: sign * pre, balNet: sign * bal, cmp: 0, cmpNet: 0 };
}

type Agg = {
  id: number;
  name: string;
  category: string;
  sort: number;
  total: Cols;
  subs: { id: number | null; name: string | null; cols: Cols }[];
};

// ---- 表示レイアウト(分類ごとの並びと小計) ----
type CatNode = { t: "cat"; cat: string; total?: string; always?: boolean; retained?: boolean };
type GroupNode = { t: "group"; total: string; always?: boolean; children: Node[] };
type ProfitNode = { t: "profit"; label: string };
type Node = CatNode | GroupNode | ProfitNode;

const cat = (c: string, total?: string, o: Partial<CatNode> = {}): CatNode => ({ t: "cat", cat: c, total, ...o });
const group = (total: string, children: Node[], always = false): GroupNode => ({ t: "group", total, children, always });
const profit = (label: string): ProfitNode => ({ t: "profit", label });

const BS_LAYOUT: Node[] = [
  group("【資産の部合計】", [
    group("【流動資産合計】", [
      cat("現金及び預金", "【現金及び預金合計】"),
      cat("売上債権", "【売上債権合計】"),
      cat("有価証券"),
      cat("棚卸資産", "【棚卸資産合計】"),
      cat("その他流動資産", "【その他流動資産合計】"),
    ]),
    group("【固定資産合計】", [
      cat("有形固定資産", "【有形固定資産合計】"),
      cat("無形固定資産", "【無形固定資産合計】"),
      cat("投資その他の資産", "【投資その他の資産合計】"),
    ]),
    cat("繰延資産", "【繰延資産合計】"),
    cat("諸口"),
  ], true),
  group("【負債の部合計】", [
    group("【流動負債合計】", [cat("仕入債務", "【仕入債務合計】"), cat("その他流動負債", "【その他流動負債合計】")]),
    group("【固定負債合計】", [cat("固定負債")]),
  ], true),
  group("【純資産の部合計】", [
    group("【株主資本合計】", [
      cat("資本金", "【資本金合計】", { always: true }),
      group("【資本剰余金合計】", [cat("資本準備金"), cat("その他資本剰余金")], true),
      group("【利益剰余金合計】", [cat("利益準備金"), cat("積立金等"), cat("繰越利益剰余金", undefined, { retained: true })], true),
      cat("新株式申込証拠金"),
      cat("自己株式"),
      cat("自己株式申込証拠金"),
    ], true),
    cat("評価・換算差額等", "【評価・換算差額等合計】"),
    cat("新株予約権"),
  ], true),
];

const PL_LAYOUT: Node[] = [
  cat("売上高", "【売上高合計】", { always: true }),
  group("【売上原価】", [cat("期首棚卸高"), cat("当期仕入高"), cat("他勘定振替高"), cat("期末棚卸高")], true),
  profit("【売上総利益】"),
  group("【販売費及び一般管理費合計】", [cat("販売費及び一般管理費")], true),
  profit("【営業利益】"),
  group("【営業外収益合計】", [cat("営業外収益")], true),
  group("【営業外費用合計】", [cat("営業外費用")], true),
  profit("【経常利益】"),
  group("【特別利益合計】", [cat("特別利益")], true),
  group("【特別損失合計】", [cat("特別損失")], true),
  profit("【税引前当期純利益】"),
  cat("法人税等"),
  cat("法人税等調整額"),
  profit("【当期純利益】"),
];

type Ctx = {
  byCat: Map<string, Agg[]>;
  used: Set<number>;
  data: TrialBalanceData;
  running: { preNet: number; balNet: number; flow: number; cmpNet: number };
  prior: TrialBalanceData | null;
};
type Rendered = { rows: Row[]; cols: Cols; shown: boolean };

const mkRow = (
  kind: Row["kind"],
  label: string,
  c: Pick<Cols, "pre" | "dr" | "cr" | "bal"> & { cmp?: number },
  eligible: boolean,
): Row => ({
  kind, label, depth: 0, pre: c.pre, dr: c.dr, cr: c.cr, bal: c.bal, ratio: null, ratioEligible: eligible, prev: c.cmp,
});

/** 「【流動資産合計】」→「流動資産」のように、合計行の名前から区分の見出しを作る */
const headingOf = (total: string) => total.replace(/^【|】$/g, "").replace(/合計$/, "");

function renderCat(node: CatNode, ctx: Ctx): Rendered {
  const list = ctx.byCat.get(node.cat) ?? [];
  const rows: Row[] = [];
  let sum = zero();

  if (node.retained) {
    // 繰越利益剰余金: 科目自体の残高 + 前事業年度までの損益 + 当期の損益(貸借を一致させる)
    list.forEach((a) => ctx.used.add(a.id));
    const own = list[0]?.total ?? zero();
    const { prior_profit, ytd_pre_profit, period_profit: pp } = ctx.data;
    const pre = own.pre + prior_profit + ytd_pre_profit;
    const cols: Cols = {
      pre,
      dr: own.dr + (pp < 0 ? -pp : 0),
      cr: own.cr + (pp > 0 ? pp : 0),
      bal: pre + own.cr - own.dr + pp,
      preNet: 0,
      balNet: 0,
      cmp: own.cmp,
      cmpNet: 0,
    };
    if (ctx.prior) {
      const q = ctx.prior;
      cols.cmp += q.prior_profit + q.ytd_pre_profit + q.period_profit;
    }
    if (!isZero(cols)) {
      rows.push(mkRow("account", "繰越利益剰余金", cols, true));
      sum = addCols(sum, cols);
      const sub = { pre: ytd_pre_profit, dr: pp < 0 ? -pp : 0, cr: pp > 0 ? pp : 0, bal: ytd_pre_profit + pp };
      if (sub.pre || sub.dr || sub.cr || sub.bal) rows.push(mkRow("sub", "(うち当期純利益)", sub, false));
    }
    return { rows, cols: sum, shown: rows.length > 0 };
  }

  let any = false;
  for (const a of list) {
    ctx.used.add(a.id);
    if (isZero(a.total)) continue;
    any = true;
    const hasSub = a.subs.some((s) => s.id !== null);
    const accRow = mkRow("account", a.name, a.total, true);
    accRow.accountId = a.id;
    accRow.hasSubs = hasSub;
    rows.push(accRow);
    sum = addCols(sum, a.total);
    if (hasSub) {
      const subs = [...a.subs].sort((x, y) => (x.id ?? Infinity) - (y.id ?? Infinity));
      for (const s of subs) {
        if (isZero(s.cols)) continue;
        const subRow = mkRow("sub", s.name ?? "補助科目なし", s.cols, false);
        subRow.parent = a.id;
        subRow.subId = s.id ?? -1;
        rows.push(subRow);
      }
    }
  }
  if ((any || node.always) && node.total) rows.push(mkRow("total", node.total, sum, true));
  return { rows, cols: sum, shown: any || !!node.always };
}

function renderNode(node: Node, ctx: Ctx): Rendered {
  if (node.t === "cat") return renderCat(node, ctx);
  if (node.t === "group") {
    const rows: Row[] = [];
    let sum = zero();
    let any = false;
    for (const child of node.children) {
      const r = renderNode(child, ctx);
      if (!r.shown) continue;
      // 区分の中の行は、ひとつ深く字下げする
      r.rows.forEach((x) => { x.depth += 1; });
      rows.push(...r.rows);
      sum = addCols(sum, r.cols);
      any = true;
    }
    if (any || node.always) {
      // 区分の見出し(流動資産・固定資産など)を先頭に、合計行を末尾に置く
      rows.unshift(mkRow("heading", headingOf(node.total), zero(), false));
      rows.push(mkRow("total", node.total, sum, true));
    }
    return { rows, cols: sum, shown: any || !!node.always };
  }
  // 利益行: ここまでの各項目の累計(貸方−借方)。プラスは貸方、マイナスは借方に表示
  const { preNet, balNet, flow, cmpNet } = ctx.running;
  const row = mkRow(
    "profit",
    node.label,
    { pre: preNet, dr: flow < 0 ? -flow : 0, cr: flow > 0 ? flow : 0, bal: balNet, cmp: cmpNet },
    true
  );
  return { rows: [row], cols: zero(), shown: true };
}

/** prior を渡すと、前期(同じ期間の1年前)の期間残高を `prev` に入れる */
export function buildTrialBalance(report: Report, data: TrialBalanceData, prior: TrialBalanceData | null = null): Row[] {
  const aggs = new Map<number, Agg>();
  const all: { r: TbRow; isPrior: boolean }[] = [
    ...data.rows.map((r) => ({ r, isPrior: false })),
    ...(prior ? prior.rows.map((r) => ({ r, isPrior: true })) : []),
  ];
  // 前期のデータに補助科目の内訳がないとき(月別の集計を使うとき)は、科目の合計にだけ足す
  const priorHasSubs = !!prior && prior.rows.some((r) => r.sub_id !== null);
  for (const { r, isPrior } of all) {
    if (r.report !== report) continue;
    let cols = colsFrom(r, natureOf(report, r.category));
    if (isPrior) cols = { ...zero(), cmp: cols.bal, cmpNet: cols.balNet };
    let a = aggs.get(r.account_id);
    if (!a) {
      a = { id: r.account_id, name: r.name, category: r.category, sort: r.sort_order, total: zero(), subs: [] };
      aggs.set(r.account_id, a);
    }
    a.total = addCols(a.total, cols);
    if (isPrior && !priorHasSubs) continue;
    // 同じ補助科目は、今期と前期を1行にまとめる(枝番ごとに今期・前年同期を並べる)
    const same = a.subs.find((s) => s.id === r.sub_id);
    if (same) {
      same.cols = addCols(same.cols, cols);
      if (!same.name) same.name = r.sub_name;
    } else {
      a.subs.push({ id: r.sub_id, name: r.sub_name, cols });
    }
  }
  const byCat = new Map<string, Agg[]>();
  [...aggs.values()]
    .sort((x, y) => x.sort - y.sort)
    .forEach((a) => byCat.set(a.category, [...(byCat.get(a.category) ?? []), a]));

  // 繰越利益剰余金は科目の動きがなくても損益の繰越分を表示する必要がある
  const ctx: Ctx = { byCat, used: new Set(), data, running: { preNet: 0, balNet: 0, flow: 0, cmpNet: 0 }, prior };
  const out: Row[] = [];
  const tops = report === "貸借対照表" ? BS_LAYOUT : PL_LAYOUT;
  const results: Rendered[] = [];

  for (const node of tops) {
    const r = renderNode(node, ctx);
    results.push(r);
    out.push(...r.rows);
    if (node.t !== "profit") {
      ctx.running.preNet += r.cols.preNet;
      ctx.running.balNet += r.cols.balNet;
      ctx.running.cmpNet += r.cols.cmpNet;
      ctx.running.flow += r.cols.cr - r.cols.dr;
    }
  }

  if (report === "貸借対照表") {
    // 負債の部合計 + 純資産の部合計
    out.push(mkRow("total", "【負債・純資産の部合計】", addCols(results[1].cols, results[2].cols), true));
  }

  // 分類が未定義の科目が残っていれば、最後にまとめて表示する(集計漏れ防止)
  const leftovers = [...aggs.values()].filter((a) => !ctx.used.has(a.id) && !isZero(a.total));
  if (leftovers.length > 0) {
    out.push(mkRow("total", "【分類外の科目】", zero(), false));
    for (const a of leftovers) out.push(mkRow("account", a.name, a.total, false));
  }

  // 構成比: 貸借対照表は資産の部合計、損益計算書は売上高合計に対する割合
  const denomLabel = report === "貸借対照表" ? "【資産の部合計】" : "【売上高合計】";
  const denom = out.find((r) => r.label === denomLabel)?.bal ?? 0;
  if (denom !== 0) {
    for (const r of out) if (r.ratioEligible) r.ratio = (r.bal / denom) * 100;
  }
  // 前期の構成比(前期の売上高合計に対する割合)
  const prevDenom = out.find((r) => r.label === denomLabel)?.prev ?? 0;
  if (prior && prevDenom !== 0) {
    for (const r of out) if (r.ratioEligible) r.prevRatio = ((r.prev ?? 0) / prevDenom) * 100;
  }
  return out;
}
