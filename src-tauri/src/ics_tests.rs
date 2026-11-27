use super::*;
use crate::db::TaxSetting;

fn temp_db(name: &str) -> Db {
    let path = std::env::temp_dir().join(format!("kaikei_ics_{name}_{}.sqlite3", std::process::id()));
    let _ = std::fs::remove_file(&path);
    Db::open(&path).unwrap()
}

fn test_client() -> Client {
    Client {
        id: 1,
        name: "テスト".into(),
        kind: "法人".into(),
        fiscal_end_month: 2,
        evidence_dir: String::new(),
            client_code: String::new(),
            software: String::new(),
        period_from: String::new(),
        period_to: String::new(),
    }
}

fn taxable_standard() -> TaxSetting {
    TaxSetting {
        fiscal_year: 2027,
        status: "taxable".into(),
        method: "inclusive".into(),
        calc: "standard".into(),
        simplified_category: 0,
        invoice_registered: true,
        registration_number: String::new(),
        small_amount_rule: false,
    }
}

#[test]
fn export_matches_ics_db_journal_format() {
    let db = temp_db("export");
    db.save_ics_meta("00000203", "株式会社テスト").unwrap();
    db.import_ics_accounts(&[
        (101, "現　　　　　金".into()),
        (217, "未　　払　　金".into()),
        (411, "葬　儀　売　上".into()),
        (460, "消　耗　品　費".into()),
    ])
    .unwrap();
    let acc = |n: &str| db.account_by_name(n).unwrap().unwrap();
    // 名称が一致する科目は自動で対応づく(消耗品費は「備品・消耗品費」に)
    let info = db.ics_info().unwrap();
    assert!(info.map.iter().any(|m| m.account_id == acc("備品・消耗品費").id && m.ics_code == 460));
    assert!(info.map.iter().any(|m| m.account_id == acc("現金").id && m.ics_code == 101));
    db.set_ics_map(acc("売上高").id, Some(411)).unwrap();
    let sub = db.add_sub_account(acc("未払金").id, "その他").unwrap();
    db.set_sub_ics_branch(sub, Some(99)).unwrap();
    db.save_tax_setting(taxable_standard()).unwrap();

    let sale = NewEntry::simple(
        "2026-03-01", "合同火葬", (acc("現金").id, None), (acc("売上高").id, None), 5500,
        "taxable_sale", 10, None, None,
    );
    let purchase = NewEntry::simple(
        "2026-12-31", "テスト仕入", (acc("備品・消耗品費").id, None), (acc("未払金").id, Some(sub)), 1_100_000,
        "taxable_purchase", 10, None, Some("unregistered"),
    );
    let draft = NewEntry::simple(
        "2026-04-01", "未確定", (acc("現金").id, None), (acc("売上高").id, None), 100,
        "taxable_sale", 10, None, None,
    );
    let ids: Vec<i64> = [&sale, &purchase]
        .iter()
        .map(|e| db.add_entry(e, "manual", None, false, None, None).unwrap())
        .collect();
    db.add_entry(&draft, "manual", None, false, None, None).unwrap();
    db.confirm_entries(&ids).unwrap();

    let (bytes, res) = build_export(&db, &test_client(), "2026-03-01", "2027-02-28").unwrap();
    assert_eq!(res.entries, 2, "確定済みの2件だけを出力する");
    let (text, _, _) = encoding_rs::SHIFT_JIS.decode(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "\"法人\"");
    assert_eq!(lines[1], "\"db仕訳日記帳\"");
    assert!(lines[2].starts_with("00000203,\"株式会社テスト"));
    assert_eq!(lines[3], "\"自  8年 3月 1日\",\"至  9年 2月28日\",\"月分\"");
    assert_eq!(lines[4], EXPORT_HEADER);
    assert_eq!(
        lines[5],
        "R8.3.1,0,,\"\",\"\",101,\"現　　　　　金\",,,,\"\",\"\",411,\"葬　儀　売　上\",,,,5500,\"合同火葬\",11,,,,,,,,,,,,,,,"
    );
    // 免税事業者等からの仕入れ: 2026/12/31は70% = 103。貸方に枝番99
    assert_eq!(
        lines[6],
        "R8.12.31,0,,\"\",\"\",460,\"消　耗　品　費\",,,,\"\",\"\",217,\"未　　払　　金\",99,\"その他\",,1100000,\"テスト仕入\",11,,,,,,,,,,,,,,103,"
    );
    assert_eq!(lines[5].split(',').count(), 35, "列数はICSのフォーマットと同じ35列");
    assert_eq!(lines[6].split(',').count(), 35);
}

#[test]
fn export_stops_when_mapping_is_missing() {
    let db = temp_db("missing");
    db.save_ics_meta("1", "x").unwrap();
    let a = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
    let e = NewEntry::simple("2026-03-01", "x", (a("現金"), None), (a("売上高"), None), 100, "out_of_scope", 0, None, None);
    let id = db.add_entry(&e, "manual", None, false, None, None).unwrap();
    db.confirm_entries(&[id]).unwrap();
    let err = build_export(&db, &test_client(), "2026-03-01", "2027-02-28").unwrap_err();
    assert!(err.contains("対応づけされていません"), "{err}");
}

#[test]
fn compound_entry_uses_shokuchi() {
    let db = temp_db("compound");
    db.save_ics_meta("1", "x").unwrap();
    db.import_ics_accounts(&[(101, "現金".into()), (105, "普通預金".into()), (411, "売上高".into())]).unwrap();
    let a = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
    let line = |side: &str, acc: i64, amount: i64| NewLine {
        side: side.into(),
        account_id: acc,
        sub_id: None,
        amount,
        tax_code: "out_of_scope".into(),
        tax_rate: 0,
        tax_amount: None,
        invoice_status: None,
    };
    let e = NewEntry {
        date: "2026-03-05".into(),
        description: "入金".into(),
        lines: vec![line("debit", a("現金"), 600), line("debit", a("普通預金"), 400), line("credit", a("売上高"), 1000)],
    };
    let id = db.add_entry(&e, "manual", None, false, None, None).unwrap();
    db.confirm_entries(&[id]).unwrap();
    let (bytes, res) = build_export(&db, &test_client(), "2026-03-01", "2027-02-28").unwrap();
    assert_eq!(res.rows, 3);
    let (text, _, _) = encoding_rs::SHIFT_JIS.decode(&bytes);
    let rows: Vec<&str> = text.lines().skip(5).collect();
    assert!(rows[0].contains(",101,") && rows[0].contains(",999,"), "{}", rows[0]);
    assert!(rows[2].starts_with("R8.3.5,0,") && rows[2].contains(",999,") && rows[2].contains(",411,"), "{}", rows[2]);
    let slip = id.to_string();
    assert!(rows.iter().all(|r| r.split(',').nth(2) == Some(slip.as_str())), "伝票番号で束ねる");
}

#[test]
fn json_import_creates_unconfirmed_entries() {
    let db = temp_db("import");
    let json = r#"[
      {"date":"2026-04-10","description":"文具","debit":{"account":"消耗品費"},"credit":{"account":"現金"},
       "amount":1100,"tax_code":"taxable_purchase","tax_rate":10,"invoice_status":"registered","confidence":0.6},
      {"date":"2026-04-11","description":"不明科目","debit":{"account":"存在しない科目"},"credit":{"account":"現金"},"amount":100}
    ]"#;
    let res = import_entries(&db, &test_client(), json).unwrap();
    assert_eq!(res.imported, 1);
    assert_eq!(res.errors.len(), 1, "{:?}", res.errors);
    let entries = db.entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert!(!entries[0].confirmed);
    assert!(entries[0].needs_review, "確信度が低いので要確認");
    assert_eq!(entries[0].lines.iter().find(|l| l.side == "debit").unwrap().tax_amount, 100);
}

#[test]
fn confirmed_entries_are_locked() {
    let db = temp_db("lock");
    let a = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
    let e = NewEntry::simple("2026-03-01", "x", (a("現金"), None), (a("売上高"), None), 100, "out_of_scope", 0, None, None);
    let id = db.add_entry(&e, "manual", None, false, None, None).unwrap();
    db.confirm_entries(&[id]).unwrap();
    assert!(db.update_entry(id, &e).is_err());
    db.unconfirm_entry(id).unwrap();
    assert!(db.update_entry(id, &e).is_ok());
}

/// docs フォルダの実際のICSファイルで取込を確認する(ファイルがなければ何もしない)
#[test]
fn real_ics_files_parse() {
    let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("docs");
    let Ok(rd) = std::fs::read_dir(&docs) else { return };
    let files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    let find = |pred: &dyn Fn(&str) -> bool| {
        files.iter().find(|p| p.file_name().map(|n| pred(&n.to_string_lossy())).unwrap_or(false)).cloned()
    };
    let (Some(acc), Some(jr)) = (
        find(&|n| n.starts_with("科目名称一覧")),
        find(&|n| n.starts_with("dbSW") && n.ends_with("2027年2月期.CSV") && !n.contains("フォーマット")),
    ) else {
        return;
    };
    let list = parse_ics_accounts(&decode_text(&std::fs::read(acc).unwrap()));
    println!("ICS科目数: {}", list.len());
    assert!(list.len() > 50);
    assert!(list.iter().any(|(c, n)| *c == 101 && normalize(n) == "現金"));

    let db = temp_db("real");
    let r = db.import_ics_accounts(&list).unwrap();
    println!("自動対応: {} / アプリ科目 {}", r.auto_mapped, db.accounts().unwrap().len());
    let info = db.ics_info().unwrap();
    for code in [101, 123, 217, 411, 460] {
        let app: Vec<String> = info
            .map
            .iter()
            .filter(|m| m.ics_code == code)
            .filter_map(|m| db.accounts().unwrap().into_iter().find(|a| a.id == m.account_id).map(|a| a.name))
            .collect();
        println!("ICS {code} <- {app:?}");
    }

    let branches = parse_ics_branches(&decode_text(&std::fs::read(jr).unwrap()));
    println!("枝番の組: {}", branches.len());
    assert!(branches.iter().any(|(c, b, n)| *c == 123 && *b == 1 && n == "スクエア"));
    let br = db.import_ics_branches(&branches).unwrap();
    println!("枝番 設定:{} 新規:{} 取込不可:{}", br.linked, br.created, br.skipped.len());
    for s in br.skipped.iter().take(8) {
        println!("  {s}");
    }
}

fn docs_file(pred: &dyn Fn(&str) -> bool) -> Option<std::path::PathBuf> {
    let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("docs");
    std::fs::read_dir(docs)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.file_name().map(|n| pred(&n.to_string_lossy())).unwrap_or(false))
}

/// 進行期のICS仕訳CSV(実ファイル)を取り込む
#[test]
fn real_ics_journal_import() {
    let (Some(acc), Some(plain), Some(dbfmt)) = (
        docs_file(&|n| n.starts_with("科目名称一覧")),
        docs_file(&|n| n.starts_with("SW") && n.ends_with("_2027年2月期.CSV") && !n.contains("フォーマット")),
        docs_file(&|n| n.starts_with("dbSW") && n.ends_with("2027年2月期.CSV") && !n.contains("フォーマット")),
    ) else {
        return;
    };
    let read = |p: &std::path::PathBuf| decode_text(&std::fs::read(p).unwrap());
    let client = test_client();

    let db = temp_db("real_journal");
    db.import_ics_accounts(&parse_ics_accounts(&read(&acc))).unwrap();
    let text = read(&plain);
    let pv = journal::preview(&db, &text, None).unwrap();
    println!("行数 {} 仕訳 {} 期間 {}〜{}", pv.rows, pv.entries, pv.date_from, pv.date_to);
    for m in &pv.missing {
        println!("  未対応: {} {} ({}回) 候補={:?}", m.code, m.name, m.uses, m.template_id);
    }
    assert!(pv.parse_errors.is_empty(), "{:?}", pv.parse_errors);

    // 取込前は、未対応の科目があるので止まる
    assert!(journal::import_journal(&db, &client, &text, false, None).is_err());

    let items: Vec<journal::NewIcsAccount> = pv
        .missing
        .iter()
        .map(|m| journal::NewIcsAccount { code: m.code, name: m.name.clone(), template_id: m.template_id.unwrap() })
        .collect();
    db.add_ics_accounts(&items).unwrap();
    let r = journal::import_journal(&db, &client, &text, false, None).unwrap();
    println!("取込 {} 件 エラー {:?}", r.imported, r.errors);
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.imported, pv.entries);

    let entries = db.entries().unwrap();
    assert!(entries.iter().all(|e| e.confirmed && e.source == "ics"));
    let (mut dr, mut cr) = (0i64, 0i64);
    for e in &entries {
        for l in &e.lines {
            if l.side == "debit" { dr += l.amount } else { cr += l.amount }
        }
    }
    assert_eq!(dr, cr);
    println!("借方合計 {dr}");
    // ICSの「チェックリスト」と同じ貸借(取込分のみ)になっていること: 売上の貸方が葬儀売上などに分かれている
    let names: BTreeSet<String> = entries.iter().flat_map(|e| e.lines.iter().map(|l| l.account.clone())).collect();
    assert!(names.contains("葬儀売上") && names.contains("物販売上"));
    let taxed = entries.iter().flat_map(|e| e.lines.iter()).filter(|l| l.tax_code != "out_of_scope").count();
    println!("税区分付きの行 {taxed}");
    assert!(taxed > 500);

    // ICSの進行期途中の明細試算表と同じ金額になる(ゆうちょ銀行: 借方7,680,945・貸方7,362,333 / 現金: 借方7,806,600・貸方7,895,538)
    let sum = |name: &str, side: &str| -> i64 {
        entries
            .iter()
            .flat_map(|e| e.lines.iter())
            .filter(|l| l.account == name && l.side == side)
            .map(|l| l.amount)
            .sum()
    };
    assert_eq!((sum("ゆうちょ銀行", "debit"), sum("ゆうちょ銀行", "credit")), (7_680_945, 7_362_333));
    assert_eq!((sum("現金", "debit"), sum("現金", "credit")), (7_806_600, 7_895_538));

    // 二重取込は止まり、置き換えなら同じ件数になる
    assert!(journal::import_journal(&db, &client, &text, false, None).is_err());
    let again = journal::import_journal(&db, &client, &text, true, None).unwrap();
    assert_eq!(again.replaced, r.imported);
    assert_eq!(db.entries().unwrap().len(), r.imported);

    // ICS由来の仕訳はICSへ出力しない
    db.save_ics_meta("00000203", "x").unwrap();
    assert!(build_export(&db, &client, "2026-03-01", "2027-02-28").is_err());

    // db仕訳形式(免税事業者等の列あり)も読める。免80・免70の仕訳は「未登録」になる
    let db2 = temp_db("real_journal_db");
    db2.import_ics_accounts(&parse_ics_accounts(&read(&acc))).unwrap();
    let text2 = read(&dbfmt);
    let pv2 = journal::preview(&db2, &text2, None).unwrap();
    let items2: Vec<journal::NewIcsAccount> = pv2
        .missing
        .iter()
        .map(|m| journal::NewIcsAccount { code: m.code, name: m.name.clone(), template_id: m.template_id.unwrap() })
        .collect();
    db2.add_ics_accounts(&items2).unwrap();
    let r2 = journal::import_journal(&db2, &client, &text2, false, None).unwrap();
    assert!(r2.errors.is_empty(), "{:?}", r2.errors);
    let unreg = db2
        .entries()
        .unwrap()
        .iter()
        .filter(|e| e.lines.iter().any(|l| l.invoice_status.as_deref() == Some("unregistered")))
        .count();
    println!("db形式: {} 件 / 未登録の仕入れ {unreg} 件", r2.imported);
    assert_eq!(unreg, 2);
}

/// 前期末の試算表から開始残高を取り込み、進行期の仕訳を重ねるとICSの試算表の期末残高になる
#[test]
fn real_ics_opening_balance() {
    let (Some(acc), Some(plain), Some(tb)) = (
        docs_file(&|n| n.starts_with("科目名称一覧")),
        docs_file(&|n| n.starts_with("SW") && n.ends_with("_2027年2月期.CSV") && !n.contains("フォーマット")),
        docs_file(&|n| n.starts_with("試算表・") && n.contains("08年02月")),
    ) else {
        return;
    };
    let read = |p: &std::path::PathBuf| decode_text(&std::fs::read(p).unwrap());
    let mut client = test_client();
    client.period_from = "2026-03-01".into();
    client.period_to = "2027-02-28".into();

    let db = temp_db("real_opening");
    db.import_ics_accounts(&parse_ics_accounts(&read(&acc))).unwrap();
    let tb_text = read(&tb);

    // 進行期の仕訳の科目を先に追加しておく
    let jtext = read(&plain);
    let jp = journal::preview(&db, &jtext, None).unwrap();
    let add = |missing: &[journal::MissingAccount]| {
        let items: Vec<journal::NewIcsAccount> = missing
            .iter()
            .map(|m| journal::NewIcsAccount {
                code: m.code,
                name: m.name.clone(),
                template_id: m.template_id.expect("手本の科目が推定できません"),
            })
            .collect();
        db.add_ics_accounts(&items).unwrap();
    };
    add(&jp.missing);

    let op = opening::preview(&db, &client, &tb_text, false).unwrap();
    println!("開始残高の日付 {} / 行数 {} / 借方 {} 貸方 {}", op.date, op.lines.len(), op.debit_total, op.credit_total);
    for m in &op.missing {
        println!("  未対応: {} {} 候補={:?}", m.code, m.name, m.template_id);
    }
    assert_eq!(op.date, "2026-02-28");
    add(&op.missing);
    let op = opening::preview(&db, &client, &tb_text, false).unwrap();
    assert!(op.missing.is_empty());
    // 資産52,057,598 + 繰越利益剰余金の欠損2,578,642(借方) = 負債49,636,240 + 資本金5,000,000
    assert_eq!((op.debit_total, op.credit_total), (54_636_240, 54_636_240));

    assert!(opening::import(&db, &client, &tb_text, false, false).is_ok());
    assert!(opening::import(&db, &client, &tb_text, false, false).is_err(), "二重取込は止まる");
    assert!(opening::import(&db, &client, &tb_text, false, true).unwrap().replaced);
    let r = journal::import_journal(&db, &client, &jtext, false, None).unwrap();
    assert!(r.errors.is_empty(), "{:?}", r.errors);

    // 開始残高 + 進行期の仕訳 = ICSの進行期試算表の期末残高(税込・貸借対照表)
    let entries = db.entries().unwrap();
    let bal = |name: &str, debit_normal: bool| -> i64 {
        entries
            .iter()
            .flat_map(|e| e.lines.iter())
            .filter(|l| l.account == name)
            .map(|l| if (l.side == "debit") == debit_normal { l.amount } else { -l.amount })
            .sum()
    };
    for (name, debit_normal, want) in [
        ("現金", true, 130_935),
        ("ゆうちょ銀行", true, 800_718),
        ("売掛金", true, 15_000),
        ("土地", true, 36_300_000),
        ("建物", true, 13_112_000),
        // ICSの試算表は一括税抜きで消費税20,496円が仮払消費税に付け替わった後の461,961円(仕訳CSVは税込のまま)
        ("工具器具備品", true, 482_457),
        ("未払金", false, 170_955),
        ("預り金", false, 25_720),
        ("長期借入金", false, 46_290_000),
        ("役員借入金", false, 1_361_090),
        ("資本金", false, 5_000_000),
    ] {
        assert_eq!(bal(name, debit_normal), want, "{name}");
    }
    // 未払金の枝番(給与・社会保険料)が開始残高から引き継がれている
    let subs: Vec<String> = db.sub_accounts().unwrap().into_iter().map(|s| s.name).collect();
    assert!(subs.iter().any(|s| s == "社会保険料"));

    // 開始残高もICSへは出力しない
    db.save_ics_meta("00000203", "x").unwrap();
    assert!(build_export(&db, &client, "2026-02-01", "2027-02-28").is_err());
}

fn line_amount(lines: &[crate::statements::FsLine], label: &str) -> Option<i64> {
    lines.iter().find(|l| l.label == label).and_then(|l| l.amount)
}

/// 開始残高 + 進行期の仕訳から作った決算書を、ICSの進行期試算表(一括税抜)と比べる
#[test]
fn real_statements_vs_ics() {
    let (Some(acc), Some(plain), Some(tb)) = (
        docs_file(&|n| n.starts_with("科目名称一覧")),
        docs_file(&|n| n.starts_with("SW") && n.ends_with("_2027年2月期.CSV") && !n.contains("フォーマット")),
        docs_file(&|n| n.starts_with("試算表・") && n.contains("08年02月")),
    ) else {
        return;
    };
    let read = |p: &std::path::PathBuf| decode_text(&std::fs::read(p).unwrap());
    let mut client = test_client();
    client.period_from = "2026-03-01".into();
    client.period_to = "2027-02-28".into();
    let db = temp_db("real_statements");
    db.import_ics_accounts(&parse_ics_accounts(&read(&acc))).unwrap();
    let (jtext, tbtext) = (read(&plain), read(&tb));
    for missing in [
        journal::preview(&db, &jtext, None).unwrap().missing,
        opening::preview(&db, &client, &tbtext, false).unwrap().missing,
    ] {
        let items: Vec<journal::NewIcsAccount> = missing
            .iter()
            .map(|m| journal::NewIcsAccount { code: m.code, name: m.name.clone(), template_id: m.template_id.unwrap() })
            .collect();
        db.add_ics_accounts(&items).unwrap();
    }
    opening::import(&db, &client, &tbtext, false, false).unwrap();
    assert!(journal::import_journal(&db, &client, &jtext, false, None).unwrap().errors.is_empty());
    // 税抜経理の課税事業者・原則課税
    db.save_tax_setting(crate::db::TaxSetting { method: "exclusive".into(), ..taxable_standard() }).unwrap();

    let fem = client.fiscal_end_month;
    let inc = crate::statements::build(&db, "2026-03-01", "2027-02-28", fem, crate::db::TaxView::Inclusive).unwrap();
    println!("税込 資産合計 {} 当期純利益 {} 警告 {:?}", inc.total_assets, inc.net_profit, inc.warnings);
    assert_eq!(inc.total_assets, inc.total_liab_equity);
    assert_eq!(line_amount(&inc.bs_left, "現金"), Some(130_935));

    let exc = crate::statements::build(&db, "2026-03-01", "2027-02-28", fem, crate::db::TaxView::Exclusive).unwrap();
    println!("税抜 資産合計 {} 当期純利益 {} 警告 {:?}", exc.total_assets, exc.net_profit, exc.warnings);
    for l in exc.pl.iter().filter(|l| ["売上高合計", "売上原価合計", "売上総利益", "販売費及び一般管理費", "営業利益", "経常利益", "当期純利益"].contains(&l.label.as_str())) {
        println!("  PL {} {:?}", l.label, l.amount);
    }
    println!("  仮払消費税 {:?} 仮受消費税 {:?}", line_amount(&exc.bs_left, "仮払消費税"), line_amount(&exc.bs_right, "仮受消費税"));
    println!("  ICS: 売上高 8,970,144 / 売上原価 1,114,010 / 販管費 6,095,133 / 経常利益 1,762,954 / 仮払 411,158 / 仮受 897,006");
    assert_eq!(exc.total_assets, exc.total_liab_equity);
}

/// 税抜経理の消費税の精算(決算整理)で、仮払・仮受消費税が0になり未払消費税に振り替わる
#[test]
fn closing_tax_settlement_clears_suspense_accounts() {
    let db = temp_db("closing_tax");
    let a = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
    db.save_tax_setting(crate::db::TaxSetting { method: "exclusive".into(), ..taxable_standard() }).unwrap();
    let fem = 2;
    let sale = NewEntry::simple("2026-04-01", "売上", (a("現金"), None), (a("売上高"), None), 110_000, "taxable_sale", 10, None, None);
    let buy = NewEntry::simple("2026-05-01", "仕入", (a("仕入高"), None), (a("現金"), None), 33_000, "taxable_purchase", 10, None, Some("registered"));
    db.add_entry(&sale, "manual", None, false, None, None).unwrap();
    db.add_entry(&buy, "manual", None, false, None, None).unwrap();

    let before = crate::statements::build(&db, "2026-03-01", "2027-02-28", fem, crate::db::TaxView::Exclusive).unwrap();
    assert_eq!(line_amount(&before.bs_right, "仮受消費税"), Some(10_000));
    assert_eq!(line_amount(&before.bs_left, "仮払消費税"), Some(3_000));
    assert!(before.warnings.iter().any(|w| w.contains("消費税")));

    // 精算: 仮受消費税 / 仮払消費税 + 未払消費税
    let line = |side: &str, acc: i64, amount: i64| NewLine {
        side: side.into(), account_id: acc, sub_id: None, amount,
        tax_code: "out_of_scope".into(), tax_rate: 0, tax_amount: None, invoice_status: None,
    };
    let settle = NewEntry {
        date: "2027-02-28".into(),
        description: "消費税の精算".into(),
        lines: vec![
            line("debit", a("仮受消費税"), 10_000),
            line("credit", a("仮払消費税"), 3_000),
            line("credit", a("未払消費税"), 7_000),
        ],
    };
    let id = db.add_entry(&settle, "manual", None, false, None, None).unwrap();
    db.set_closing(id, true).unwrap();
    let after = crate::statements::build(&db, "2026-03-01", "2027-02-28", fem, crate::db::TaxView::Exclusive).unwrap();
    assert!(after.warnings.iter().all(|w| !w.contains("仮払消費税") && !w.contains("仮受消費税")), "{:?}", after.warnings);
    assert_eq!(line_amount(&after.bs_right, "未払消費税"), Some(7_000));
    assert_eq!(after.total_assets, after.total_liab_equity);
    // 損益: 売上高100,000 - 仕入高30,000 = 当期純利益70,000
    assert_eq!(line_amount(&after.pl, "当期純利益"), Some(70_000));
}

/// 決算整理仕訳は、ICSへ決修(1)として出力される
#[test]
fn closing_entry_is_exported_as_kessyu() {
    let db = temp_db("closing_export");
    db.save_ics_meta("00000203", "x").unwrap();
    db.import_ics_accounts(&[(224, "未払法人税等".into()), (631, "法人税等".into())]).unwrap();
    let a = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
    let e = NewEntry::simple("2027-02-28", "法人税等の計上", (a("法人税等"), None), (a("未払法人税等"), None), 71_000, "out_of_scope", 0, None, None);
    let normal = NewEntry::simple("2027-02-27", "通常", (a("法人税等"), None), (a("未払法人税等"), None), 1_000, "out_of_scope", 0, None, None);
    let id = db.add_entry(&e, "manual", None, false, None, None).unwrap();
    let id2 = db.add_entry(&normal, "manual", None, false, None, None).unwrap();
    db.set_closing(id, true).unwrap();
    db.confirm_entries(&[id, id2]).unwrap();
    let (bytes, _) = build_export(&db, &test_client(), "2026-03-01", "2027-02-28").unwrap();
    let (text, _, _) = encoding_rs::SHIFT_JIS.decode(&bytes);
    let rows: Vec<&str> = text.lines().skip(5).collect();
    assert!(rows[0].starts_with("R9.2.27,0,"), "{}", rows[0]);
    assert!(rows[1].starts_with("R9.2.28,1,"), "{}", rows[1]);
}

/// 画面から入力した開始残高を保存する(置き換え・貸借一致の検証)
#[test]
fn save_opening_replaces_and_requires_balance() {
    use super::opening::{save, OpeningInput};
    let db = temp_db("save_opening");
    let acc = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
    let line = |account_id: i64, side: &str, amount: i64| OpeningInput {
        account_id,
        sub_id: None,
        side: side.into(),
        amount,
    };
    let mut client = test_client();
    // 会計期間が未設定なら保存できない
    assert!(save(&db, &client, &[line(acc("現金"), "debit", 100), line(acc("資本金"), "credit", 100)]).is_err());
    client.period_from = "2026-06-01".into();
    client.period_to = "2027-05-31".into();

    // 貸借が一致しなければ保存しない
    let err = save(&db, &client, &[line(acc("現金"), "debit", 100), line(acc("資本金"), "credit", 90)]).unwrap_err();
    assert!(err.contains("一致"), "{err}");
    assert!(!db.has_opening("2026-05-31").unwrap());

    // 金額0の行は無視される
    let r = save(&db, &client, &[line(acc("現金"), "debit", 100), line(acc("資本金"), "credit", 100), line(acc("売掛金"), "debit", 0)]).unwrap();
    assert_eq!((r.lines, r.total, r.replaced), (2, 100, false));
    let opening = |db: &Db| db.entries().unwrap().into_iter().filter(|e| e.source == "ics_opening").collect::<Vec<_>>();
    let list = opening(&db);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].date, "2026-05-31", "期首日の前日");
    assert!(list[0].confirmed);

    // もう一度保存すると置き換わる(1本のまま)
    let r = save(&db, &client, &[line(acc("普通預金"), "debit", 500), line(acc("資本金"), "credit", 500)]).unwrap();
    assert!(r.replaced);
    let list = opening(&db);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].amount, 500);

    // 失敗した保存では、元の開始残高が残る
    assert!(save(&db, &client, &[line(acc("現金"), "debit", 1)]).is_err());
    assert_eq!(opening(&db)[0].amount, 500);
}

#[test]
fn prior_year_import_summarizes_pl_by_month() {
    // 前期の仕訳をICSの形式で作り、前期比較用に取り込む(仕訳には入らない)
    let src = temp_db("prior_src");
    src.save_ics_meta("1", "x").unwrap();
    src.import_ics_accounts(&[(101, "現金".into()), (411, "売上高".into()), (722, "備品・消耗品費".into())]).unwrap();
    let a = |n: &str| src.account_by_name(n).unwrap().unwrap().id;
    for (date, d, c, amt) in [
        ("2025-03-05", "現金", "売上高", 1_000),
        ("2025-03-20", "売上高", "現金", 100), // 取消
        ("2025-04-02", "備品・消耗品費", "現金", 300),
    ] {
        let e = NewEntry::simple(date, "x", (a(d), None), (a(c), None), amt, "out_of_scope", 0, None, None);
        let id = src.add_entry(&e, "manual", None, false, None, None).unwrap();
        src.confirm_entries(&[id]).unwrap();
    }
    let (bytes, _) = build_export(&src, &test_client(), "2025-01-01", "2025-12-31").unwrap();
    let (text, _, _) = encoding_rs::SHIFT_JIS.decode(&bytes);

    let db = temp_db("prior_dst");
    db.import_ics_accounts(&[(101, "現金".into()), (411, "売上高".into()), (722, "備品・消耗品費".into())]).unwrap();
    let r = journal::import_prior(&db, &text).unwrap();
    assert!(r.errors.is_empty() && r.unmapped.is_empty(), "{:?} {:?}", r.errors, r.unmapped);
    assert_eq!(db.entries().unwrap().len(), 0, "仕訳には入らない");

    let st = db.prior_status().unwrap();
    assert_eq!((st.month_from.as_str(), st.month_to.as_str()), ("2025-03", "2025-04"));
    // 今期(2026年3月〜4月)に対応する前期
    let tb = db.prior_trial_balance("2026-03-01", "2026-04-30").unwrap();
    let get = |n: &str| tb.rows.iter().find(|r| r.name == n).map(|r| (r.dr, r.cr)).unwrap();
    assert_eq!(get("売上高"), (0, 900));
    assert_eq!(get("備品・消耗品費"), (300, 0));
    let m = db.prior_monthly("2026-03-01", "2026-04-30").unwrap();
    assert_eq!((m[0].month.as_str(), m[0].revenue, m[0].expense), ("2026-03", 900, 0));
    assert_eq!((m[1].month.as_str(), m[1].revenue, m[1].expense), ("2026-04", 0, 300));
    // 再取込は置き換え
    journal::import_prior(&db, &text).unwrap();
    assert_eq!(db.prior_status().unwrap().rows, 2); // 月×科目
}

#[test]
fn opening_balance_is_per_period_and_not_a_movement_of_its_own_period() {
    let db = temp_db("opening_per_period");
    let acc = |n: &str| db.account_by_name(n).unwrap().unwrap().id;
    let line = |id: i64, side: &str, amount: i64| crate::ics::opening::OpeningInput { account_id: id, sub_id: None, side: side.into(), amount };
    let mut client = test_client();
    // 2026年の開始残高(2025-12-31付け)
    client.period_from = "2026-01-01".into();
    client.period_to = "2026-12-31".into();
    crate::ics::opening::save(&db, &client, &[line(acc("現金"), "debit", 100), line(acc("元入金"), "credit", 100)]).unwrap();
    // 2025年の開始残高(2024-12-31付け)を入れても、2026年の分は消えない
    client.period_from = "2025-01-01".into();
    client.period_to = "2025-12-31".into();
    crate::ics::opening::save(&db, &client, &[line(acc("現金"), "debit", 50), line(acc("元入金"), "credit", 50)]).unwrap();
    assert_eq!(db.entries().unwrap().iter().filter(|e| e.source == "ics_opening").count(), 2);
    // 同じ期をもう一度入れると、その期だけ置き換わる
    crate::ics::opening::save(&db, &client, &[line(acc("現金"), "debit", 60), line(acc("元入金"), "credit", 60)]).unwrap();
    assert_eq!(db.entries().unwrap().iter().filter(|e| e.source == "ics_opening").count(), 2);

    // 2025年の試算表: 2026年の開始残高(2025-12-31付け)は、2025年の借方・貸方の動きに入らない
    let tb = db.trial_balance("2025-01-01", "2025-01-01", "2025-12-31", 12, crate::db::TaxView::Settings).unwrap();
    let cash = tb.rows.iter().find(|r| r.name == "現金").unwrap();
    assert_eq!((cash.pre_dr, cash.dr, cash.cr), (60, 0, 0), "前期残高=2025年の開始残高、動きなし");
    // 2026年の試算表: 前期残高は、直前の開始残高(2025-12-31付けの100)だけ。2024-12-31付けの60は足さない
    let tb26 = db.trial_balance("2026-01-01", "2026-01-01", "2026-12-31", 12, crate::db::TaxView::Settings).unwrap();
    let cash26 = tb26.rows.iter().find(|r| r.name == "現金").unwrap();
    assert_eq!((cash26.pre_dr, cash26.dr, cash26.cr), (100, 0, 0));
}
