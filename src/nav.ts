import { useCallback, useEffect, useRef, useState } from "react";

/**
 * 画面の移動を、ブラウザの「戻る・進む」の履歴に載せる。
 * マウスの戻る/進むボタンや、Alt+←/→ で、ひとつ前の画面(顧問先・タブ・元帳など)に戻れる。
 * 画面ごとの状態(顧問先、サイドバーのタブ、試算表から開いた元帳)を、キーを付けて登録する。
 */
const listeners = new Map<string, (v: unknown) => void>();
const defaults = new Map<string, unknown>();
let snap: Record<string, unknown> = {};
let ready = false;

function init() {
  if (ready) return;
  ready = true;
  window.addEventListener("popstate", (e) => {
    const saved = (e.state?.snap ?? {}) as Record<string, unknown>;
    snap = { ...saved };
    for (const [key, set] of listeners) {
      set(key in saved ? saved[key] : defaults.get(key));
    }
  });
}

/** useState の代わり。値が変わるたびに履歴を1つ積み、戻る/進むで元の値に戻る */
export function useNavState<T>(key: string, initial: T): [T, (v: T) => void] {
  init();
  // 戻る/進むで、まだ表示していなかった画面に来たときは、履歴に残っている状態から始める
  const [value, setValue] = useState<T>(() => (key in snap ? (snap[key] as T) : initial));
  const cur = useRef(value);
  cur.current = value;
  useEffect(() => {
    defaults.set(key, initial);
    listeners.set(key, setValue as (v: unknown) => void);
    // いま表示している状態を、現在の履歴に記録する(積まない)
    snap = { ...snap, [key]: cur.current };
    try {
      window.history.replaceState({ snap }, "");
    } catch {
      /* 履歴を使えなくても、画面は動く */
    }
    return () => {
      listeners.delete(key);
      const { [key]: _drop, ...rest } = snap;
      snap = rest;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  const set = useCallback(
    (v: T) => {
      if (JSON.stringify(v) === JSON.stringify(cur.current)) return;
      setValue(v);
      cur.current = v;
      snap = { ...snap, [key]: v };
      try {
        window.history.pushState({ snap }, "");
      } catch {
        /* 履歴を使えなくても、画面は動く */
      }
    },
    [key],
  );
  return [value, set];
}
