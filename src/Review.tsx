import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import {
  api,
  type Account,
  type Client,
  type Entry,
  type EvidenceFile,
  type InvoiceStatus,
  type Side,
  type SubAccount,
  type TaxCode,
} from "./api";
import { codeForSide, isPurchaseKind, isTaxable, taxCodesForSide, taxIncluded, yen } from "./util";

type Props = {
  client: Client;
  accounts: Account[];
  subs: SubAccount[];
  entries: Entry[];
  onReload: () => Promise<void>;
};

type LineDraft = {
  key: number;
  side: Side;
  account: string;
  sub: string;
  amount: string;
  taxCode: TaxCode;
  taxRate: number;
  taxAmount: string;
  invoice: "" | InvoiceStatus;
};

let nextKey = 1;
const blankLine = (side: Side): LineDraft => ({
  key: nextKey++,
  side,
  account: "",
  sub: "",
  amount: "",
  taxCode: "out_of_scope",
  taxRate: 0,
  taxAmount: "",
  invoice: "",
});

const fromEntry = (e: Entry): LineDraft[] =>
  e.lines.map((l) => ({
    key: nextKey++,
    side: l.side,
    account: String(l.account_id),
    sub: l.sub_id ? String(l.sub_id) : "",
    amount: String(l.amount),
    taxCode: l.tax_code,
    taxRate: l.tax_rate,
    taxAmount: isTaxable(l.tax_code) ? String(l.tax_amount) : "",
    invoice: l.invoice_status ?? "",
  }));

/** 借方1行・貸方1行のとき、両方に課税区分が付かないようにする(消費税は片側だけに付ける) */
function dedupeTax(lines: LineDraft[]): LineDraft[] {
  if (lines.length === 2 && lines.every((l) => isTaxable(l.taxCode))) {
    return lines.map((l) =>
      l.side === "credit" ? { ...l, taxCode: "out_of_scope", taxRate: 0, taxAmount: "", invoice: "" } : l,
    );
  }
  return lines;
}

/** base64 → Blob URL(PDFや画像を画面に表示するため) */
function toBlobUrl(f: EvidenceFile): string {
  const bin = atob(f.data);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return URL.createObjectURL(new Blob([bytes], { type: f.mime }));
}

/** 確信度の表示。80%未満は要確認、60%未満は強い警告 */
function confClass(e: Entry): string {
  if (e.confidence === null) return "";
  if (e.confidence < 0.6) return "low";
  if (e.confidence < 0.8) return "mid";
  return "high";
}

/** 確定前の仕訳を、証憑を見ながら直して確定する画面(左:一覧 / 右上:証憑 / 右下:借方|貸方) */
export default function Review({ client, accounts, subs, entries, onReload }: Props) {
  const clientId = client.id;
  const [onlyReview, setOnlyReview] = useState(false);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [preview, setPreview] = useState<{ url: string; mime: string; name: string } | null>(null);
  const [previewError, setPreviewError] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  // 編集中の下書き
  const [date, setDate] = useState("");
  const [description, setDescription] = useState("");
  const [lines, setLines] = useState<LineDraft[]>([]);
  const [dirty, setDirty] = useState(false);
  // 証憑の拡大率(%)。null=全体表示(画像全体が枠に収まる大きさ)
  const [zoom, setZoom] = useState<number | null>(null);
  const viewRef = useRef<HTMLDivElement>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  const [addingSubFor, setAddingSubFor] = useState<number | null>(null);
  const [newSub, setNewSub] = useState("");

  // 要確認を先頭に、あとは日付の古い順
  const queue = useMemo(
    () =>
      entries
        .filter((e) => !e.confirmed && (!onlyReview || e.needs_review))
        .sort((a, b) => Number(b.needs_review) - Number(a.needs_review) || a.date.localeCompare(b.date) || a.id - b.id),
    [entries, onlyReview],
  );
  const unconfirmedTotal = entries.filter((e) => !e.confirmed).length;
  const reviewTotal = entries.filter((e) => !e.confirmed && e.needs_review).length;
  const selected = queue.find((e) => e.id === selectedId) ?? queue[0] ?? null;

  const groups = useMemo(() => {
    const g: { label: string; items: Account[] }[] = [];
    for (const a of accounts) {
      const label = `${a.report === "貸借対照表" ? "BS" : "PL"} / ${a.category}`;
      const last = g[g.length - 1];
      if (last && last.label === label) last.items.push(a);
      else g.push({ label, items: [a] });
    }
    return g;
  }, [accounts]);

  // 選んだ仕訳が変わったら、下書きを読み込み直す
  useEffect(() => {
    if (!selected) return;
    setDate(selected.date);
    setDescription(selected.description);
    setLines(fromEntry(selected));
    setDirty(false);
    setAddingSubFor(null);
    setZoom(null);
    setError("");
  }, [selected?.id]); // eslint-disable-line react-hooks/exhaustive-deps

  // 選んだ仕訳の証憑を読み込む
  useEffect(() => {
    let url: string | null = null;
    let cancelled = false;
    setPreview(null);
    setPreviewError("");
    if (selected?.evidence_id != null) {
      api
        .readEvidence(clientId, selected.evidence_id)
        .then((f) => {
          if (cancelled) return;
          url = toBlobUrl(f);
          setPreview({ url, mime: f.mime, name: f.file_name });
        })
        .catch((e) => !cancelled && setPreviewError(String(e)));
    }
    return () => {
      cancelled = true;
      if (url) URL.revokeObjectURL(url);
    };
  }, [clientId, selected?.id, selected?.evidence_id]);

  const nextIdAfter = useCallback(
    (id: number): number | null => {
      const i = queue.findIndex((e) => e.id === id);
      return queue[i + 1]?.id ?? queue[i - 1]?.id ?? null;
    },
    [queue],
  );

  // ---------- 下書きの編集 ----------
  const touch = () => setDirty(true);
  const update = (key: number, patch: Partial<LineDraft>) => {
    setLines((ls) => dedupeTax(ls.map((l) => (l.key === key ? { ...l, ...patch } : l))));
    touch();
  };
  const changeAccount = (line: LineDraft, accountId: string) => {
    const acc = accounts.find((a) => String(a.id) === accountId);
    const code = acc ? codeForSide(acc.default_tax_code, line.side) : "out_of_scope";
    update(line.key, {
      account: accountId,
      sub: "",
      taxCode: code,
      taxRate: isTaxable(code) ? acc?.default_tax_rate || 10 : 0,
      taxAmount: "",
      // 課税仕入れは、科目に設定した仕入先のインボイスの既定値(免税事業者からの仕入れなど)を入れる
      invoice: isPurchaseKind(code) ? ((acc?.default_invoice ?? "") as "" | InvoiceStatus) : "",
    });
  };
  // 補助科目(仕入先など)を選んだとき、その補助科目にインボイスの既定値があれば入れる
  const changeSub = (line: LineDraft, subId: string) => {
    const s = subs.find((x) => String(x.id) === subId);
    update(line.key, {
      sub: subId,
      ...(s?.default_invoice && isPurchaseKind(line.taxCode) ? { invoice: s.default_invoice as InvoiceStatus } : {}),
    });
  };
  const changeAmount = (line: LineDraft, value: string) => {
    setLines((ls) =>
      // 借方1行・貸方1行のときは、金額を両方に同じ値で入れる
      ls.length === 2
        ? ls.map((l) => ({ ...l, amount: value, taxAmount: "" }))
        : ls.map((l) => (l.key === line.key ? { ...l, amount: value, taxAmount: "" } : l)),
    );
    touch();
  };
  const addLine = (side: Side) => {
    setLines((ls) => [...ls, blankLine(side)]);
    touch();
  };
  const removeLine = (line: LineDraft) => {
    if (lines.filter((l) => l.side === line.side).length <= 1) return;
    setLines((ls) => ls.filter((l) => l.key !== line.key));
    touch();
  };
  const addSub = async (line: LineDraft) => {
    setError("");
    try {
      const id = await api.addSubAccount(clientId, Number(line.account), newSub);
      await onReload();
      update(line.key, { sub: String(id) });
      setNewSub("");
      setAddingSubFor(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const sum = (side: Side) => lines.filter((l) => l.side === side).reduce((a, l) => a + (Number(l.amount) || 0), 0);
  const dr = sum("debit");
  const cr = sum("credit");
  const diff = dr - cr;
  const lineProblem =
    lines.some((l) => !l.account) ? "すべての行で科目を選択してください" :
    lines.some((l) => !(Number(l.amount) > 0)) ? "すべての行に1円以上の金額を入力してください" :
    diff !== 0 ? `借方合計(${yen(dr)})と貸方合計(${yen(cr)})が一致していません` : "";
  const canConfirm = !busy && !!selected && !lineProblem && !!date;

  // ---------- 操作 ----------
  const confirmOne = async () => {
    if (!selected || !canConfirm) return;
    setBusy(true);
    setError("");
    try {
      const next = nextIdAfter(selected.id);
      if (dirty) {
        await api.updateEntry(
          clientId,
          selected.id,
          {
            date,
            description,
            lines: lines.map((l) => ({
              side: l.side,
              account_id: Number(l.account),
              sub_id: l.sub ? Number(l.sub) : null,
              amount: Number(l.amount),
              tax_code: l.taxCode,
              tax_rate: isTaxable(l.taxCode) ? l.taxRate || 10 : 0,
              tax_amount: isTaxable(l.taxCode) && l.taxAmount !== "" ? Number(l.taxAmount) : null,
              invoice_status: isPurchaseKind(l.taxCode) && l.invoice ? l.invoice : null,
            })),
          },
          selected.closing,
        );
      }
      await api.confirmEntries(clientId, [selected.id]);
      setSelectedId(next);
      await onReload();
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const skip = () => {
    if (!selected) return;
    const i = queue.findIndex((e) => e.id === selected.id);
    const next = queue[i + 1] ?? queue[0];
    if (next) setSelectedId(next.id);
  };

  const remove = async () => {
    if (!selected) return;
    const ok = await ask(`「${selected.date} ${selected.description} ${yen(selected.amount)}円」を削除します。よろしいですか?`, {
      title: "仕訳の削除",
      kind: "warning",
    });
    if (!ok) return;
    try {
      const next = nextIdAfter(selected.id);
      await api.deleteEntry(clientId, selected.id);
      setSelectedId(next);
      await onReload();
    } catch (err) {
      setError(String(err));
    }
  };

  // 要確認でない未確定の仕訳をまとめて確定
  const confirmable = queue.filter((e) => !e.needs_review);
  const confirmAll = async () => {
    const ok = await ask(
      `要確認でない未確定の仕訳 ${confirmable.length} 件を、まとめて確定します。\n確定した仕訳は修正・削除できなくなります(「確定解除」で戻せます)。`,
      { title: "一括確定", kind: "warning" },
    );
    if (!ok) return;
    setBusy(true);
    setError("");
    try {
      await api.confirmEntries(clientId, confirmable.map((e) => e.id));
      await onReload();
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  /** 全体表示のときの、枠の幅に対する画像の表示幅(%)。PDFは100とみなす */
  const fitPercent = (): number => {
    const img = imgRef.current;
    const box = viewRef.current;
    if (!img || !box || !img.naturalWidth) return 100;
    const cw = box.clientWidth - 16;
    const ch = box.clientHeight - 16;
    const scale = Math.min(cw / img.naturalWidth, ch / img.naturalHeight);
    return Math.max(10, Math.round(((img.naturalWidth * scale) / cw) * 100));
  };
  const zoomBy = (d: number) =>
    setZoom((z) => Math.min(400, Math.max(20, Math.round((z ?? fitPercent()) + d))));
  // Ctrl+ホイールで拡大・縮小(通常のホイールは、そのままスクロール)
  const hasSelected = !!selected;
  useEffect(() => {
    const el = viewRef.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey) return;
      e.preventDefault();
      zoomBy(e.deltaY < 0 ? 15 : -15);
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [hasSelected]);
  // 拡大した画像をドラッグで動かす
  const dragRef = useRef<{ x: number; y: number; left: number; top: number } | null>(null);
  const onDragStart = (e: React.MouseEvent) => {
    const el = viewRef.current;
    if (!el) return;
    dragRef.current = { x: e.clientX, y: e.clientY, left: el.scrollLeft, top: el.scrollTop };
    e.preventDefault();
  };
  const onDragMove = (e: React.MouseEvent) => {
    const d = dragRef.current;
    const el = viewRef.current;
    if (!d || !el) return;
    el.scrollLeft = d.left - (e.clientX - d.x);
    el.scrollTop = d.top - (e.clientY - d.y);
  };
  const onDragEnd = () => { dragRef.current = null; };

  // キーボード: Ctrl+Enter=確定して次へ / ↑↓=仕訳の移動(入力中を除く)
  const keyRef = useRef<(e: KeyboardEvent) => void>(() => {});
  keyRef.current = (e: KeyboardEvent) => {
    if (e.ctrlKey && e.key === "Enter") {
      e.preventDefault();
      confirmOne();
      return;
    }
    const tag = (document.activeElement as HTMLElement | null)?.tagName;
    if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;
    if (!selected) return;
    const i = queue.findIndex((x) => x.id === selected.id);
    if (e.key === "ArrowDown" && queue[i + 1]) {
      e.preventDefault();
      setSelectedId(queue[i + 1].id);
    }
    if (e.key === "ArrowUp" && queue[i - 1]) {
      e.preventDefault();
      setSelectedId(queue[i - 1].id);
    }
  };
  useEffect(() => {
    const h = (e: KeyboardEvent) => keyRef.current(e);
    window.addEventListener("keydown", h);
    return () => window.removeEventListener("keydown", h);
  }, []);

  // ---------- 表示 ----------
  const renderLine = (l: LineDraft) => {
    const accountSubs = subs.filter((s) => String(s.account_id) === l.account);
    const sameSide = lines.filter((x) => x.side === l.side).length;
    return (
      <div key={l.key} className="rv-line">
        <div className="rv-ln">
          <select value={l.account} onChange={(e) => changeAccount(l, e.target.value)} title="科目">
            <option value="">科目を選択…</option>
            {groups.map((g) => (
              <optgroup key={g.label} label={g.label}>
                {g.items.map((a) => (
                  <option key={a.id} value={a.id}>{a.name}</option>
                ))}
              </optgroup>
            ))}
          </select>
          <div className="rv-subcell">
            <select value={l.sub} disabled={!l.account} onChange={(e) => changeSub(l, e.target.value)} title="補助科目">
              <option value="">補助なし</option>
              {accountSubs.map((s) => (
                <option key={s.id} value={s.id}>{s.name}</option>
              ))}
            </select>
            <button
              className="rv-mini"
              disabled={!l.account}
              title="補助科目を追加"
              onClick={() => { setAddingSubFor(addingSubFor === l.key ? null : l.key); setNewSub(""); }}
            >＋</button>
          </div>
          <select
            value={l.taxCode}
            title="税区分"
            onChange={(e) => {
              const code = e.target.value as TaxCode;
              update(l.key, {
                taxCode: code,
                taxRate: isTaxable(code) ? l.taxRate || 10 : 0,
                taxAmount: "",
                invoice: isPurchaseKind(code) ? l.invoice : "",
              });
            }}
          >
            {taxCodesForSide(l.side).map((t) => (
              <option key={t.code} value={t.code}>{t.label}</option>
            ))}
          </select>
          <input
            className="rv-amount"
            type="number"
            min="1"
            value={l.amount}
            placeholder="税込金額"
            onChange={(e) => changeAmount(l, e.target.value)}
          />
          {sameSide > 1 ? (
            <button className="rv-mini" title="この行を削除" onClick={() => removeLine(l)}>×</button>
          ) : (
            <span />
          )}
        </div>
        {addingSubFor === l.key && (
          <div className="rv-sub-add">
            <input value={newSub} onChange={(e) => setNewSub(e.target.value)} placeholder="補助科目名(例: 楽天グループ㈱)" autoFocus />
            <button onClick={() => addSub(l)} disabled={!newSub.trim()}>追加</button>
          </div>
        )}
        {isTaxable(l.taxCode) && (
          <div className="rv-tax">
            <span className="sub">消費税</span>
            <select value={l.taxRate || 10} onChange={(e) => update(l.key, { taxRate: Number(e.target.value), taxAmount: "" })}>
              <option value={10}>10%</option>
              <option value={8}>8%(軽減)</option>
            </select>
            <span className="sub">税額</span>
            <input
              type="number"
              min="0"
              value={l.taxAmount}
              placeholder={String(taxIncluded(Number(l.amount) || 0, l.taxRate || 10))}
              onChange={(e) => update(l.key, { taxAmount: e.target.value })}
            />
            {isPurchaseKind(l.taxCode) && (
              <select value={l.invoice} onChange={(e) => update(l.key, { invoice: e.target.value as "" | InvoiceStatus })}>
                <option value="">インボイス: 不明</option>
                <option value="registered">登録事業者</option>
                <option value="unregistered">未登録</option>
              </select>
            )}
          </div>
        )}
      </div>
    );
  };

  const renderSide = (side: Side) => (
    <div className={"rv-col " + (side === "debit" ? "d" : "c")}>
      <div className="rv-col-head">
        <b>{side === "debit" ? "借方" : "貸方"}</b>
        <span className="rv-sum">{yen(side === "debit" ? dr : cr)}</span>
      </div>
      {lines.filter((l) => l.side === side).map(renderLine)}
      <button className="rv-add" onClick={() => addLine(side)}>＋ 行を追加</button>
    </div>
  );

  return (
    <div className="rv">
      <div className="rv-top">
        <span>
          未確定 <b>{unconfirmedTotal}</b> 件(うち要確認 <b className={reviewTotal > 0 ? "bad" : ""}>{reviewTotal}</b> 件)
        </span>
        <label className="rv-only">
          <input type="checkbox" checked={onlyReview} onChange={(e) => setOnlyReview(e.target.checked)} />
          要確認のみ
        </label>
        <button onClick={confirmAll} disabled={busy || confirmable.length === 0} style={{ marginLeft: "auto" }}>
          要確認でないものを一括確定({confirmable.length}件)
        </button>
      </div>
      {error && <div className="error">{error}</div>}

      {queue.length === 0 || !selected ? (
        <p className="empty">確認待ちの仕訳はありません。</p>
      ) : (
        <div className="rv-body">
          <aside className="rv-list">
            {queue.map((e) => (
              <div
                key={e.id}
                className={"rv-item" + (e.id === selected.id ? " selected" : "") + (e.needs_review ? " flagged" : "")}
                onClick={() => setSelectedId(e.id)}
              >
                <div className="rv-item-title">{e.description || "(摘要なし)"}</div>
                <div className="rv-item-amt">{yen(e.amount)}</div>
                <div className="rv-item-meta">
                  {e.date}
                  <span className="sub"> ・{e.source === "evidence" ? "自動" : "手入力"}</span>
                  {e.needs_review && <span className="badge warn">要確認</span>}
                  {e.confidence !== null && (
                    <span className={"rv-conf " + confClass(e)}>{Math.round(e.confidence * 100)}%</span>
                  )}
                </div>
              </div>
            ))}
          </aside>

          <div className="rv-right">
            <div className="rv-evidence">
              <div className="rv-zoombar">
                <button onClick={() => zoomBy(-25)} disabled={!preview || (zoom !== null && zoom <= 20)} title="縮小">－</button>
                <span className="rv-zoomval">{zoom === null ? "全体" : `${zoom}%`}</span>
                <button onClick={() => zoomBy(25)} disabled={!preview || (zoom !== null && zoom >= 400)} title="拡大">＋</button>
                <button onClick={() => setZoom(null)} disabled={!preview || zoom === null}>全体表示</button>
                {preview && <span className="rv-evname">{preview.name}</span>}
                <span className="sub rv-keys">Ctrl+ホイールで拡大縮小{preview?.mime.startsWith("image/") ? "・ドラッグで移動" : ""}</span>
              </div>
              <div
                className={"rv-evview" + (preview?.mime.startsWith("image/") && zoom !== null ? " pan" : "")}
                ref={viewRef}
                onMouseDown={preview?.mime.startsWith("image/") ? onDragStart : undefined}
                onMouseMove={onDragMove}
                onMouseUp={onDragEnd}
                onMouseLeave={onDragEnd}
              >
                {selected.evidence_id == null && <div className="empty">この仕訳には証憑がひも付いていません</div>}
                {previewError && <div className="error">{previewError}</div>}
                {preview && preview.mime === "application/pdf" && (
                  <iframe key={String(zoom)} src={`${preview.url}#zoom=${zoom ?? "page-fit"}`} title={preview.name} />
                )}
                {preview && preview.mime.startsWith("image/") && (
                  <img
                    ref={imgRef}
                    src={preview.url}
                    alt={preview.name}
                    draggable={false}
                    className={zoom === null ? "fit" : ""}
                    style={zoom === null ? undefined : { width: `${zoom}%` }}
                  />
                )}
              </div>
            </div>

            <div className="rv-journal">
              <div className="rv-scroll">
                <div className="rv-meta">
                  <div>
                    <label>日付</label>
                    <input
                      type="date"
                      value={date}
                      min={client.period_from || undefined}
                      max={client.period_to || undefined}
                      onChange={(e) => { setDate(e.target.value); touch(); }}
                    />
                  </div>
                  <div style={{ flex: 1 }}>
                    <label>摘要</label>
                    <input value={description} onChange={(e) => { setDescription(e.target.value); touch(); }} />
                  </div>
                  <div className="rv-state">
                    {selected.confidence !== null && (
                      <span className={"rv-conf big " + confClass(selected)}>確信度 {Math.round(selected.confidence * 100)}%</span>
                    )}
                    {dirty && <span className="badge warn">修正あり</span>}
                  </div>
                </div>

                {(selected.needs_review || selected.note) && (
                  <div className={"rv-note" + (selected.needs_review ? " warn" : "")}>
                    {selected.needs_review && <b>要確認　</b>}
                    {selected.note || "確認してください"}
                  </div>
                )}

                <div className="rv-grid">
                  {renderSide("debit")}
                  {renderSide("credit")}
                </div>
              </div>

              <div className="rv-foot">
                <span className={lineProblem ? "error" : "ok"} style={{ margin: 0 }}>
                  借方 {yen(dr)} ／ 貸方 {yen(cr)}
                  {lineProblem ? (diff !== 0 ? `✗ 差額 ${yen(Math.abs(diff))}円` : `✗ ${lineProblem}`) : "✓ 貸借一致"}
                </span>
                <span className="sub rv-keys">Ctrl+Enter で確定して次へ ／ ↑↓ で移動</span>
                <button onClick={remove} disabled={busy}>削除</button>
                <button onClick={skip} disabled={busy || queue.length < 2}>あとで</button>
                <button className="primary rv-ok" onClick={confirmOne} disabled={!canConfirm}>
                  {dirty ? "修正して確定、次へ" : "確定して次へ"}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
