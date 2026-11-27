# Lumora

税理士事務所向けの会計ソフト(Tauri v2 + React/TypeScript + Rust/SQLite)。
証憑(PDF・画像・CSV)をClaude APIで読み取って、確認待ちの仕訳(複合仕訳を含む)を作り、人が確認して確定し、
ICS または マネーフォワード クラウド会計(MF)へ取り込むCSVを出力する。

## 最優先のルール

- **実データを、Gitに入れない。** 顧問先名・取引先名・金額・トークンを、コード・テスト・コメント・コミットメッセージに書かない。
  テストの例は、架空の名前・金額にする(`㈱サンプル商会`、`12_345` など)。コミットの前に、追加行をスキャンして確認する。
- 実データは `docs/`(`.gitignore` 済み)か、顧問先のフォルダに置く。モック(ダミーデータのHTML)は `design/`。
- コミット・プッシュは、ユーザーに頼まれたときだけ行う。
- Claude API を呼ぶ作業(証憑の処理)は、費用がかかる。まとめて流す前に、少数のファイルで試す。
- UIの文言・コミットメッセージ・コメントは、日本語。

## 構成

| 場所 | 内容 |
|---|---|
| `src-tauri/src/engine.rs` | **証憑 → 仕訳**。プロンプト、ツール定義、検証、過去の仕訳の標準(history_digest / counterparty_digest) |
| `src-tauri/src/local_llm.rs` | **ローカルのAI(Ollama)**。設定で「ローカル」を選ぶと、相談と自動仕訳を Claude の代わりにこれで行う。PDFは読めないので処理待ちのまま残す。出力は Claude の形に直して `parse_response` に渡す |
| `src-tauri/src/intake.rs` | **LumoraStorage の振り分け**。PDFの先頭の表紙(「QRコード＝顧問先ID(番号)」の文字)で顧問先を判定し、表紙を外して1ページずつ、顧問先の証憑フォルダの `未処理` に置く。元ファイルは `振り分け済み`、判定不能は `振り分け不能` へ。顧問先の「顧問先ID」(`client_code`)と照合 |
| `src-tauri/src/processor.rs` | フォルダの巡回、証憑の登録、`engine` の呼び出し、APIキー(Windows資格情報) |
| `src-tauri/src/evaluate.rs` | **正解との照合**(正解はMFまたはICSの仕訳CSV)。範囲を絞った一致率 |
| `src-tauri/src/mf*.rs` | MF連携。`mf.rs`=出力、`mf_journal.rs`=仕訳の取込、`mf_opening.rs`=開始残高の取込 |
| `src-tauri/src/ics*.rs` | ICS連携(出力・科目コードの対応づけ・仕訳/開始残高の取込) |
| `src-tauri/src/db.rs` | 顧問先ごとのSQLite(`%APPDATA%\com.lumora.app\clients\<ID>\kaikei.sqlite3`)、集計、消費税 |
| `src/` | 画面。左サイドバー(`ClientView.tsx`)、確認画面(`Review.tsx`)、仕訳帳、振替伝票、試算表 など |

## コマンド

- 画面を起動(PowerShellで、このフォルダ): `npm run tauri dev`
- Rustのテスト(WSLから): `cd src-tauri && cargo.exe test --lib`(約1分。WindowsのCargoを使うので、PATHに `/mnt/c/Users/<ユーザー名>/.cargo/bin` を足しておく。実データのテスト `real_*` は、ファイルがなければ何もせず終了する)
- 型チェック: `npx tsc --noEmit`(このフォルダで)
- WSLからは、`npm run tauri dev`・`vite build` は動かない(Windows用のバイナリのため)。画面は、ユーザーがPowerShellで起動して確認する。
- 環境変数で実データの通しテスト: `MF_OPENING_CSV` / `MF_JOURNAL_CSV` に、MFのエクスポートのパスを渡す(`WSLENV` で引き継ぐ)。

## 設計メモ

- **仕訳の流れ**: 証憑 → Claude(`record_journals` ツール)→ 検証(`apply_proposal`)→ 確認待ち(未確定)→ 確認画面で確定 → CSV出力。
  `tool_choice` の強制指定は、モデルによっては使えない(400エラー)ので、指定しない。
- **MFの顧問先**: 銀行・カード・Airレジなどは、MFが自動取得する。Lumoraが担当するのは、連携のない資料(OTAの精算書・請求書・給与)。
  連携済みの資料は、顧問先ごとの「処理ルール」(画面で書く)で、仕訳にしないと指示する。**ICSの顧問先は、自動取得がないので、通帳・カード明細も対象**。
- **MFの仕訳CSVの税額欄**は、インボイス経過措置(80%控除など)の行では、**控除後の税額**。そのまま使うと二重に控除される。
  → 経過措置の行は、金額から全体の消費税を計算し直す。控除額は、MFと同じ端数処理(切り捨て前の正確な税額 × 割合)。
- **取込の元データ(source)**: `manual` / `evidence`(証憑から) / `ics` / `mf` / `ics_opening`(開始残高)。
  `ics`・`mf`・`ics_opening` は、出力の対象にしない(すでに相手のソフトにあるため)。
- **精度の測り方**: テスト用の顧問先に、過去の仕訳を「この日付まで」だけ取り込み、残りの月の証憑を処理して、正解(CSV)と照合する。
  全部取り込むと、正解がClaudeに見えて、結果が良く出すぎる。

## 状態

- 作業の経過・検証結果・次の候補は、`docs/` の作業まとめ(Gitに入らない)を参照。
