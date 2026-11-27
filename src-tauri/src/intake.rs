//! LumoraStorage(顧問先がバラバラの資料の置き場)の巡回と、顧問先ごとの振り分け。
//! 各PDFの先頭に、顧問先の見出しページ(表紙。「QRコード＝顧問先ID（番号）」と書いてある)が貼ってある。
//! 表紙で顧問先を判定し、表紙を外して1ページずつ別のPDFにして、顧問先の「未処理」フォルダに置く。
//! 元のファイルは「振り分け済み」へ移す。判定できなかったページは「振り分け不能」に置く(消さない)。

use crate::registry::Client;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const DONE_DIR: &str = "振り分け済み";
pub const UNSORTED_DIR: &str = "振り分け不能";
/// 顧問先の証憑フォルダの中で、振り分けた資料を置く場所
pub const INBOX_DIR: &str = "未処理";

/// ページの文字から、表紙の顧問先ID(数字)を取り出す。表紙でなければ None
pub fn detect_cover(text: &str) -> Option<String> {
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    // PDFの文字には、「⽤」のような互換文字が混ざるので、「仕分け用シート」の一致は見ない
    if !t.contains("仕分け") || !t.contains("QRコード") {
        return None;
    }
    for open in ["顧問先ID（", "顧問先ID("] {
        if let Some(i) = t.find(open) {
            let digits: String = t[i + open.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }
    None
}

fn same_code(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim().trim_start_matches('0'), b.trim().trim_start_matches('0'));
    !a.is_empty() && a == b
}

#[derive(Serialize, Default, Clone)]
pub struct IntakeSummary {
    /// 振り分けたファイルの数
    pub files: usize,
    /// 顧問先の未処理フォルダに置いたページ数
    pub pages: usize,
    /// 顧問先ごとのページ数(顧問先名, ページ数)
    pub per_client: Vec<(String, usize)>,
    /// 「振り分け不能」に置いたページ数
    pub unsorted_pages: usize,
    /// 説明(判定できなかった理由・読めなかったファイルなど)
    pub notes: Vec<String>,
}

fn is_stable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let Ok(modified) = meta.modified() else { return true };
    SystemTime::now().duration_since(modified).map(|d| d > Duration::from_secs(3)).unwrap_or(true)
}

/// 重複しないファイル名にする(同名があれば _2, _3…)
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.to_string(), String::new()),
    };
    (2..)
        .map(|i| dir.join(format!("{stem}_{i}{ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

/// ファイル名に使えない文字を除く
fn safe_stem(s: &str) -> String {
    s.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect()
}

/// PDFを、表紙の位置で区切る。(顧問先ID or None, ページ番号の並び)の列を返す。表紙のページ自体は含めない
fn split_by_cover(page_texts: &[String]) -> Vec<(Option<String>, Vec<u32>)> {
    let mut segs: Vec<(Option<String>, Vec<u32>)> = Vec::new();
    for (i, t) in page_texts.iter().enumerate() {
        let n = i as u32 + 1;
        if let Some(code) = detect_cover(t) {
            segs.push((Some(code), Vec::new()));
        } else {
            match segs.last_mut() {
                Some(s) => s.1.push(n),
                None => segs.push((None, vec![n])),
            }
        }
    }
    segs.retain(|s| !s.1.is_empty());
    segs
}

/// 1ページだけのPDFを作る
pub(crate) fn single_page(doc: &lopdf::Document, total: u32, n: u32) -> Result<Vec<u8>, String> {
    let mut d = doc.clone();
    let others: Vec<u32> = (1..=total).filter(|&p| p != n).collect();
    d.delete_pages(&others);
    d.prune_objects();
    let mut out = Vec::new();
    d.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("フォルダを作れません({}): {e}", dir.display()))?;
    // 同じ名前のファイルがすでにあれば(前回の途中までの結果)、上書きして続きから
    let p = dir.join(name);
    std::fs::write(&p, bytes).map_err(|e| format!("書き込めません({}): {e}", p.display()))?;
    Ok(p)
}

/// 1つのPDFを振り分ける。全ページの書き出しに成功したら、元のファイルを「振り分け済み」へ移す
fn process_file(storage: &Path, file: &Path, clients: &[Client], sum: &mut IntakeSummary) -> Result<(), String> {
    let bytes = std::fs::read(file).map_err(|e| format!("読み込めません: {e}"))?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let h6 = &hash[..6];
    let page_texts = pdf_extract::extract_text_from_mem_by_pages(&bytes).map_err(|e| format!("PDFを読めません: {e}"))?;
    let doc = lopdf::Document::load_mem(&bytes).map_err(|e| format!("PDFを読めません: {e}"))?;
    let total = doc.get_pages().len() as u32;
    if total as usize != page_texts.len() {
        return Err("ページ数を数えられません".into());
    }
    let stem = safe_stem(&file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
    let fname = file.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();

    let mut plan: Vec<(PathBuf, Vec<u8>, Option<String>)> = Vec::new(); // (出力先, 中身, 顧問先名)
    for (code, pages) in split_by_cover(&page_texts) {
        let (dest_dir, who): (PathBuf, Option<String>) = match &code {
            None => {
                sum.notes.push(format!("{fname}: 表紙より前の{}ページは、顧問先がわからないため「{UNSORTED_DIR}」に置きました", pages.len()));
                (storage.join(UNSORTED_DIR), None)
            }
            Some(c) => match clients.iter().find(|cl| same_code(&cl.client_code, c)) {
                None => {
                    sum.notes.push(format!("{fname}: 顧問先ID {c} は登録されていません({}ページを「{UNSORTED_DIR}」に置きました)", pages.len()));
                    (storage.join(UNSORTED_DIR).join(format!("ID{c}")), None)
                }
                Some(cl) if cl.evidence_dir.trim().is_empty() => {
                    sum.notes.push(format!("{}: 証憑の保存先が未設定です({}ページを「{UNSORTED_DIR}」に置きました)", cl.name, pages.len()));
                    (storage.join(UNSORTED_DIR).join(format!("ID{c}")), None)
                }
                Some(cl) => (Path::new(&cl.evidence_dir).join(INBOX_DIR), Some(cl.name.clone())),
            },
        };
        for n in pages {
            let out = single_page(&doc, total, n)?;
            plan.push((dest_dir.join(format!("{stem}_{h6}_p{n:03}.pdf")), out, who.clone()));
        }
    }
    if plan.is_empty() {
        // 表紙だけで中身がない
        sum.notes.push(format!("{fname}: 表紙の次に資料がありません"));
    }
    for (path, out, _) in &plan {
        write_new(path.parent().unwrap(), path.file_name().unwrap().to_str().unwrap(), out)?;
    }
    for (_, _, who) in &plan {
        match who {
            Some(name) => {
                sum.pages += 1;
                match sum.per_client.iter_mut().find(|c| &c.0 == name) {
                    Some(c) => c.1 += 1,
                    None => sum.per_client.push((name.clone(), 1)),
                }
            }
            None => sum.unsorted_pages += 1,
        }
    }
    // すべて書けたので、元のファイルを移す
    let done = storage.join(DONE_DIR);
    std::fs::create_dir_all(&done).map_err(|e| e.to_string())?;
    let dest = unique_path(&done, &fname);
    std::fs::rename(file, &dest).or_else(|_| std::fs::copy(file, &dest).and_then(|_| std::fs::remove_file(file))).map_err(|e| format!("元のファイルを移せません: {e}"))?;
    sum.files += 1;
    Ok(())
}

/// LumoraStorage の直下にあるPDFを振り分ける(サブフォルダは見ない)
pub fn run(storage: &Path, clients: &[Client]) -> IntakeSummary {
    let mut sum = IntakeSummary::default();
    let Ok(rd) = std::fs::read_dir(storage) else {
        sum.notes.push(format!("フォルダを開けません: {}", storage.display()));
        return sum;
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("pdf")).unwrap_or(false)
                && !p.file_name().map(|n| n.to_string_lossy().starts_with(['.', '~'])).unwrap_or(true)
        })
        .collect();
    files.sort();
    for f in files {
        if !is_stable(&f) {
            continue;
        }
        if let Err(e) = process_file(storage, &f, clients, &mut sum) {
            let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            sum.notes.push(format!("{name}: {e}(そのまま残しています)"));
        }
    }
    sum
}

/// 「振り分け不能」に残っているページ数
pub fn unsorted_count(storage: &Path) -> usize {
    fn count(dir: &Path) -> usize {
        let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
        rd.flatten().map(|e| if e.path().is_dir() { count(&e.path()) } else { 1 }).sum()
    }
    count(&storage.join(UNSORTED_DIR))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(id: i64, code: &str, dir: &str) -> Client {
        Client {
            id,
            name: format!("顧問先{id}"),
            kind: "法人".into(),
            fiscal_end_month: 3,
            evidence_dir: dir.into(),
            client_code: code.into(),
            software: String::new(),
            period_from: String::new(),
            period_to: String::new(),
        }
    }

    #[test]
    fn cover_detection() {
        let t = "\n仕分け⽤シート（この紙の次の資料から、下記顧問先として仕分け）\n\n顧問先ID\n10034\n\n顧問先名\n㈱サンプル\n\nQRコード＝顧問先ID（10034）";
        assert_eq!(detect_cover(t).as_deref(), Some("10034"));
        assert_eq!(detect_cover("お買上票 ¥4,800"), None);
        assert!(same_code("0203", "203") && !same_code("", "") && !same_code("203", "2031"));
    }

    #[test]
    fn splitting_by_cover() {
        let cover = |c: &str| format!("仕分け用シート 顧問先ID\n{c}\nQRコード＝顧問先ID（{c}）");
        let pages = vec!["前の資料".to_string(), cover("1"), "a".into(), "b".into(), cover("2"), cover("3"), "c".into()];
        let segs = split_by_cover(&pages);
        assert_eq!(
            segs,
            vec![(None, vec![1]), (Some("1".into()), vec![3, 4]), (Some("3".into()), vec![7])]
        );
    }

    /// 実データの見本(docs/にあるときだけ)。振り分け先は一時フォルダ
    #[test]
    fn real_sample_end_to_end() {
        let sample = Path::new("../docs/証憑見本_LumoraStorageにはこの状態で来る.pdf");
        if !sample.exists() {
            return;
        }
        let base = std::env::temp_dir().join(format!("lumora-intake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let storage = base.join("storage");
        let cdir = base.join("client");
        std::fs::create_dir_all(&storage).unwrap();
        std::fs::copy(sample, storage.join("scan001.pdf")).unwrap();
        // 3秒以上前の更新にする
        let old = SystemTime::now() - Duration::from_secs(60);
        let f = std::fs::File::options().write(true).open(storage.join("scan001.pdf")).unwrap();
        f.set_modified(old).unwrap();
        drop(f);

        let sum = run(&storage, &[client(1, "10034", cdir.to_str().unwrap())]);
        println!("{:?}", sum.notes);
        assert_eq!((sum.files, sum.pages, sum.unsorted_pages), (1, 77, 0));
        let n = std::fs::read_dir(cdir.join(INBOX_DIR)).unwrap().count();
        assert_eq!(n, 77);
        assert!(storage.join(DONE_DIR).join("scan001.pdf").exists());
        assert!(!storage.join("scan001.pdf").exists());
        // 出力が読めるPDFで、1ページ
        let first = std::fs::read_dir(cdir.join(INBOX_DIR)).unwrap().next().unwrap().unwrap().path();
        assert_eq!(lopdf::Document::load(&first).unwrap().get_pages().len(), 1);
        println!("1ページあたり {} バイト", std::fs::metadata(&first).unwrap().len());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unknown_client_goes_to_unsorted_and_keeps_pages() {
        let sample = Path::new("../docs/証憑見本_LumoraStorageにはこの状態で来る.pdf");
        if !sample.exists() {
            return;
        }
        let base = std::env::temp_dir().join(format!("lumora-intake2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let storage = base.join("storage");
        std::fs::create_dir_all(&storage).unwrap();
        std::fs::copy(sample, storage.join("scan002.pdf")).unwrap();
        let f = std::fs::File::options().write(true).open(storage.join("scan002.pdf")).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
        drop(f);
        let sum = run(&storage, &[client(1, "99999", base.join("x").to_str().unwrap())]);
        assert_eq!((sum.pages, sum.unsorted_pages), (0, 77));
        assert_eq!(unsorted_count(&storage), 77);
        let _ = std::fs::remove_dir_all(&base);
    }
}
