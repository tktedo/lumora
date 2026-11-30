//! 顧問先のデータベースの自動バックアップ。仕訳を消す・置き換える操作の直前に、コピーを残す。
//! 保存先: <顧問先のフォルダ>/backups/<日時>_<理由>.sqlite3(新しいものから30件を残す)

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const KEEP: usize = 30;

#[derive(Serialize)]
pub struct BackupInfo {
    pub file: String,
    /// 理由(画面に出す言葉)
    pub reason: String,
    /// 作った日時(日本時間 "2026-11-30 17:30:45")
    pub created: String,
    pub size: u64,
}

/// 理由の記号 → 画面に出す言葉
fn reason_label(code: &str) -> &'static str {
    match code {
        "manual" => "手動",
        "bulk-delete" => "仕訳の一括削除の前",
        "ics-journal" => "ICS仕訳の取込の前",
        "mf-journal" => "MF仕訳の取込の前",
        "opening" => "開始残高の変更の前",
        "carry" => "年度繰越の前",
        "undo-carry" => "年度繰越の取り消しの前",
        "restore" => "復元の前",
        _ => "その他",
    }
}

/// 日本時間(+9時間)の日時を、(年, 月, 日, 時, 分, 秒) で返す
fn jst_now() -> (i64, u32, u32, u32, u32, u32) {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0) + 9 * 3600;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // 1970-01-01からの日数 → 年月日(Howard Hinnantのアルゴリズム)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32)
}

pub fn dir_of(db_path: &Path) -> PathBuf {
    db_path.parent().map(|p| p.join("backups")).unwrap_or_else(|| PathBuf::from("backups"))
}

/// バックアップの名前(日時_理由.sqlite3)を作る。同じ秒に2回作ったときのため、重なれば番号を足す
pub fn new_path(dir: &Path, reason: &str) -> PathBuf {
    let (y, mo, d, h, mi, s) = jst_now();
    let base = format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}_{reason}");
    let mut p = dir.join(format!("{base}.sqlite3"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{base}-{n}.sqlite3"));
        n += 1;
    }
    p
}

/// 古いバックアップを消す(新しいものから KEEP 件を残す)
pub fn prune(dir: &Path) {
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .map(|r| r.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.ends_with(".sqlite3")).collect())
        .unwrap_or_default();
    files.sort();
    if files.len() > KEEP {
        for old in &files[..files.len() - KEEP] {
            let _ = std::fs::remove_file(dir.join(old));
        }
    }
}

pub fn list(dir: &Path) -> Vec<BackupInfo> {
    let mut out: Vec<BackupInfo> = std::fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let stem = name.strip_suffix(".sqlite3")?;
                    let (stamp, reason) = stem.split_once('_')?;
                    let reason = reason.split('-').take_while(|p| p.parse::<u32>().is_err()).collect::<Vec<_>>().join("-");
                    if stamp.len() != 15 {
                        return None;
                    }
                    let created = format!(
                        "{}-{}-{} {}:{}:{}",
                        &stamp[0..4], &stamp[4..6], &stamp[6..8], &stamp[9..11], &stamp[11..13], &stamp[13..15]
                    );
                    Some(BackupInfo { file: name, reason: reason_label(&reason).to_string(), created, size: e.metadata().map(|m| m.len()).unwrap_or(0) })
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort_by(|a, b| b.file.cmp(&a.file));
    out
}

/// バックアップのファイル名として正しいか(フォルダの外を指していないか)
pub fn valid_name(name: &str) -> bool {
    name.ends_with(".sqlite3") && !name.contains('/') && !name.contains('\\') && !name.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sorted_listed_and_validated() {
        let dir = std::env::temp_dir().join(format!("lumora_backup_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = new_path(&dir, "bulk-delete");
        std::fs::write(&a, b"x").unwrap();
        let b = new_path(&dir, "bulk-delete"); // 同じ秒でも重ならない
        assert_ne!(a, b);
        std::fs::write(&b, b"yy").unwrap();
        let l = list(&dir);
        assert_eq!(l.len(), 2);
        assert!(l.iter().all(|x| x.reason == "仕訳の一括削除の前"));
        assert!(l[0].file > l[1].file);
        assert!(valid_name("20260101-000000_manual.sqlite3"));
        assert!(!valid_name("../x.sqlite3") && !valid_name("a/b.sqlite3") && !valid_name("x.txt"));
        let (y, ..) = jst_now();
        assert!(y >= 2026);
    }

    #[test]
    fn backup_copy_is_a_working_database() {
        let dir = std::env::temp_dir().join(format!("lumora_backup_db_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Db::open(&dir.join("kaikei.sqlite3")).unwrap();
        let accounts = db.accounts().unwrap().len();
        let to = dir.join("copy.sqlite3");
        db.backup_to(&to).unwrap();
        assert!(db.backup_to(&to).is_err()); // 既にあるファイルは上書きしない
        let copy = crate::db::Db::open(&to).unwrap();
        assert_eq!(copy.accounts().unwrap().len(), accounts);
    }
}
