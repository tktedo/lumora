//! ローカルのAI(Ollama)で動かすための処理。
//!
//! 設定で「ローカル(Ollama)」を選ぶと、「AIに相談」と証憑の自動仕訳を、Claude APIの代わりに
//! このPCで動いている Ollama(http://localhost:11434)のモデル(既定は gemma4:e4b)で行う。
//! 証憑の内容はPCの外に送られない。
//!
//! Claudeとの違い:
//!   - PDFは読めない(Ollamaは画像・テキストだけ)。PDFは処理待ちのまま残し、Claudeに戻したときに処理する
//!   - ツール呼び出しの代わりに、Ollamaの構造化出力(format にJSONスキーマ)で、record_journals と同じ形のJSONを出させる
//!   - 出力は Claudeの応答と同じ形に直して、engine::parse_response(検証の入口)をそのまま使う

use crate::engine::{self, Context, Proposal};
use crate::ics::decode_text;
use crate::processor::AnalyzeError;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::time::Duration;

pub const OLLAMA_URL: &str = "http://localhost:11434";
/// 既定のローカルモデル(設定画面で変更可)
pub const DEFAULT_LOCAL_MODEL: &str = "gemma4:e4b";
/// 文脈の長さ(トークン)。勘定科目一覧・過去の仕訳の標準が入るので、Ollamaの既定より大きくする
const NUM_CTX: u32 = 16_384;
/// 1回の応答で出せる最大トークン数
const NUM_PREDICT: u32 = 6_000;
/// CSV・テキストの証憑を渡す最大文字数(ローカルは文脈が短いので、Claudeより小さい)
const MAX_TEXT_CHARS: usize = 20_000;
/// CPUだけで動かすと遅いので、待ち時間を長めにする
const TIMEOUT_SECS: u64 = 1_800;

/// ローカルのAIに渡す形に直したPDF
pub enum Payload {
    Text(String),
    Images(Vec<Vec<u8>>),
}

/// 文字がこれ以上あれば、文字のPDFとして読む(スキャンのPDFには、文字がほとんどない)
const MIN_PDF_TEXT_CHARS: usize = 40;
/// スキャンのPDFから渡す画像の最大枚数(ページ数が多いと、ローカルでは重いので)
const MAX_PDF_IMAGES: usize = 3;

/// PDFから、AIに渡す文字または画像を取り出す。
/// OllamaはPDFを直接読めないので、文字のPDFは文字を、スキャンのPDFは中のJPEG画像を取り出して渡す
pub fn pdf_payload(bytes: &[u8]) -> Result<Payload, String> {
    let text = pdf_extract::extract_text_from_mem_by_pages(bytes)
        .map(|pages| pages.join("\n"))
        .unwrap_or_default();
    if text.chars().filter(|c| !c.is_whitespace()).count() >= MIN_PDF_TEXT_CHARS {
        return Ok(Payload::Text(text));
    }
    let doc = lopdf::Document::load_mem(bytes).map_err(|e| format!("PDFを読めません: {e}"))?;
    let mut images: Vec<Vec<u8>> = Vec::new();
    for (_, page_id) in doc.get_pages() {
        let (res, refs) = doc.get_page_resources(page_id).map_err(|e| e.to_string())?;
        let mut dicts: Vec<&lopdf::Dictionary> = res.into_iter().collect();
        for r in refs {
            if let Ok(d) = doc.get_dictionary(r) {
                dicts.push(d);
            }
        }
        for d in dicts {
            let Ok(xo) = d.get(b"XObject").and_then(|o| doc.dereference(o).map(|x| x.1)).and_then(|o| o.as_dict()) else { continue };
            for (_, obj) in xo.iter() {
                let Ok(lopdf::Object::Stream(st)) = doc.dereference(obj).map(|x| x.1.clone()) else { continue };
                let is_image = st.dict.get(b"Subtype").and_then(|o| o.as_name()).map(|n| n == b"Image").unwrap_or(false);
                let is_jpeg = match st.dict.get(b"Filter") {
                    Ok(lopdf::Object::Name(n)) => n == b"DCTDecode",
                    Ok(lopdf::Object::Array(a)) => a.last().and_then(|o| o.as_name().ok()).map(|n| n == b"DCTDecode").unwrap_or(false),
                    _ => false,
                };
                if is_image && is_jpeg {
                    images.push(st.content.clone());
                }
            }
        }
        if images.len() >= MAX_PDF_IMAGES {
            break;
        }
    }
    images.truncate(MAX_PDF_IMAGES);
    if images.is_empty() {
        return Err("このPDFは、ローカルのAIでは読めません(文字も、取り出せる画像もありません)。Claude APIに切り替えて処理してください".into());
    }
    Ok(Payload::Images(images))
}

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(TIMEOUT_SECS))
        .build()
        .map_err(|e| e.to_string())
}

/// Ollamaの /api/chat を呼ぶ。エラーは (再試行してよいか, 文言)
async fn post_chat(body: &Value) -> Result<Value, (bool, String)> {
    let client = http().map_err(|e| (true, e))?;
    let res = client
        .post(format!("{OLLAMA_URL}/api/chat"))
        .json(body)
        .send()
        .await
        .map_err(|e| {
            (
                true,
                format!("ローカルのAI(Ollama)に接続できません。Ollamaが起動しているか確認してください({e})"),
            )
        })?;
    let status = res.status();
    let v: Value = res
        .json()
        .await
        .map_err(|e| (true, format!("Ollamaの応答を読み取れません: {e}")))?;
    if !status.is_success() {
        let msg = v["error"].as_str().unwrap_or("不明なエラー");
        let model = body["model"].as_str().unwrap_or("");
        let text = if status.as_u16() == 404 {
            format!("モデル「{model}」が見つかりません。PowerShellで `ollama pull {model}` を実行してください({msg})")
        } else {
            format!("Ollamaのエラー({}): {msg}", status.as_u16())
        };
        return Err((false, text));
    }
    Ok(v)
}

// ---------- AIに相談 ----------

pub async fn chat(model: &str, system: &str, user: &str) -> Result<String, String> {
    let body = json!({
        "model": model,
        "stream": false,
        "think": false,
        "options": { "num_ctx": NUM_CTX },
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ]
    });
    let v = post_chat(&body).await.map_err(|(_, m)| m)?;
    Ok(v["message"]["content"].as_str().unwrap_or("").trim().to_string())
}

// ---------- 証憑 → 仕訳 ----------

pub fn build_request(model: &str, client_name: &str, ctx: &Context, ext: &str, name: &str, bytes: &[u8]) -> Value {
    let payload = if engine::is_text_ext(ext) {
        Payload::Text(decode_text(bytes))
    } else {
        Payload::Images(vec![bytes.to_vec()])
    };
    build_request_with(model, client_name, ctx, name, payload)
}

pub fn build_request_with(model: &str, client_name: &str, ctx: &Context, name: &str, payload: Payload) -> Value {
    let system = format!(
        "{}\n\n【出力の形式】\nこの環境ではツールを使えません。record_journals ツールの入力と同じ形のJSON(is_accounting_document・summary・entries)だけを出力してください。",
        engine::system_prompt(client_name, ctx)
    );
    let mut user = json!({ "role": "user" });
    if let Payload::Text(text) = payload {
        let mut text = text;
        let mut note = String::new();
        if text.chars().count() > MAX_TEXT_CHARS {
            text = text.chars().take(MAX_TEXT_CHARS).collect();
            note = format!("\n(長いため、先頭の{MAX_TEXT_CHARS}文字だけを渡しています)");
        }
        user["content"] = json!(format!("ファイル名: {name}\n【{name} の内容】\n{text}{note}\n\nこの証憑を仕訳にしてください。"));
    } else if let Payload::Images(images) = payload {
        user["content"] = json!(format!("ファイル名: {name}\n添付の画像の証憑を仕訳にしてください。"));
        user["images"] = json!(images.iter().map(|b| STANDARD.encode(b)).collect::<Vec<_>>());
    }
    json!({
        "model": model,
        "stream": false,
        "think": false,
        "format": engine::tool_schema()["input_schema"].clone(),
        "options": { "num_ctx": NUM_CTX, "num_predict": NUM_PREDICT, "temperature": 0 },
        "messages": [{ "role": "system", "content": system }, user]
    })
}

/// 文字列からJSONを取り出す(```json ... ``` で囲まれていても読む)
fn extract_json(s: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(s.trim()) {
        return Some(v);
    }
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    serde_json::from_str(&s[start..=end]).ok()
}

/// Ollamaの応答を、Claudeの応答(record_journals の tool_use)と同じ形に直す
pub fn to_claude_shape(v: &Value) -> Result<Value, AnalyzeError> {
    if v["done_reason"] == "length" {
        return Err(AnalyzeError::Fatal(
            "出力が長すぎて途中で切れました(明細が多い書類は、Claudeに切り替えて処理してください)".into(),
        ));
    }
    let msg = &v["message"];
    // ツール呼び出しで返ってきた場合も読む
    let from_tool = msg["tool_calls"]
        .as_array()
        .and_then(|a| a.iter().find(|c| c["function"]["name"] == "record_journals"))
        .map(|c| {
            let args = &c["function"]["arguments"];
            match args.as_str() {
                Some(s) => extract_json(s).unwrap_or(Value::Null),
                None => args.clone(),
            }
        });
    let input = from_tool
        .filter(|a| a.is_object())
        .or_else(|| extract_json(msg["content"].as_str().unwrap_or("")))
        .filter(|a| a.is_object())
        .ok_or_else(|| AnalyzeError::Fatal("ローカルのAIの出力から、仕訳を読み取れませんでした".into()))?;
    Ok(json!({ "content": [{ "type": "tool_use", "name": "record_journals", "input": input }] }))
}

pub async fn analyze(
    model: &str,
    client_name: &str,
    ctx: &Context,
    ext: &str,
    name: &str,
    bytes: &[u8],
) -> Result<Proposal, AnalyzeError> {
    let body = if ext == "pdf" {
        build_request_with(model, client_name, ctx, name, pdf_payload(bytes).map_err(AnalyzeError::Fatal)?)
    } else {
        build_request(model, client_name, ctx, ext, name, bytes)
    };
    let v = post_chat(&body).await.map_err(|(transient, m)| {
        if transient { AnalyzeError::Transient(m) } else { AnalyzeError::Auth(m) }
    })?;
    engine::parse_response(&to_claude_shape(&v)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_json_becomes_tool_use() {
        let v = json!({
            "message": { "role": "assistant", "content": "```json\n{\"is_accounting_document\":true,\"summary\":\"領収書 ㈱サンプル商会\",\"entries\":[{\"date\":\"2026-10-01\",\"description\":\"㈱サンプル商会 文具\",\"confidence\":0.9,\"reason\":\"\",\"lines\":[{\"side\":\"debit\",\"account\":\"消耗品費\",\"amount\":12345,\"tax_code\":\"taxable_purchase\",\"tax_rate\":10},{\"side\":\"credit\",\"account\":\"現金\",\"amount\":12345,\"tax_code\":\"out_of_scope\",\"tax_rate\":0}]}]}\n```" },
            "done_reason": "stop"
        });
        let p = engine::parse_response(&to_claude_shape(&v).ok().unwrap()).ok().unwrap();
        assert!(p.is_document);
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].lines[0].amount, 12345);
        assert_eq!(p.entries[0].lines[1].account, "現金");
    }

    #[test]
    fn tool_call_arguments_are_read() {
        let v = json!({
            "message": { "content": "", "tool_calls": [{ "function": { "name": "record_journals", "arguments": { "is_accounting_document": false, "summary": "見積書", "entries": [] } } }] },
            "done_reason": "stop"
        });
        let p = engine::parse_response(&to_claude_shape(&v).ok().unwrap()).ok().unwrap();
        assert!(!p.is_document);
        assert_eq!(p.summary, "見積書");
    }

    #[test]
    fn broken_output_is_an_error() {
        let v = json!({ "message": { "content": "すみません、読めませんでした" }, "done_reason": "stop" });
        assert!(to_claude_shape(&v).is_err());
        let cut = json!({ "message": { "content": "{\"entries\": [" }, "done_reason": "length" });
        assert!(to_claude_shape(&cut).is_err());
    }

    #[test]
    fn request_uses_schema_and_images() {
        let ctx = Context { catalog: String::new(), digest: String::new(), rules: String::new() };
        let img = build_request("gemma4:e4b", "テスト商事", &ctx, "png", "a.png", b"xyz");
        assert_eq!(img["format"]["type"], "object");
        assert!(img["messages"][1]["images"].is_array());
        let csv = build_request("gemma4:e4b", "テスト商事", &ctx, "csv", "a.csv", "日付,金額\n".as_bytes());
        assert!(csv["messages"][1]["images"].is_null());
        assert!(csv["messages"][1]["content"].as_str().unwrap().contains("日付,金額"));
        let multi = build_request_with("gemma4:e4b", "テスト商事", &ctx, "a.pdf", Payload::Images(vec![vec![1], vec![2]]));
        assert_eq!(multi["messages"][1]["images"].as_array().unwrap().len(), 2);
    }
}

#[cfg(test)]
mod pdf_tests {
    use super::*;

    /// 実データの見本(docs/にあるときだけ): スキャンのPDFからJPEGを取り出せるか
    #[test]
    fn real_scanned_pdf_gives_jpeg_images() {
        let p = std::path::Path::new("../docs/証憑見本_LumoraStorageにはこの状態で来る.pdf");
        if !p.exists() {
            return;
        }
        let bytes = std::fs::read(p).unwrap();
        match pdf_payload(&bytes) {
            Ok(Payload::Images(v)) => {
                println!("画像 {} 枚、1枚目 {} バイト", v.len(), v[0].len());
                assert!(!v.is_empty() && v.len() <= MAX_PDF_IMAGES);
                assert_eq!(&v[0][..2], &[0xFF, 0xD8], "JPEGの先頭");
            }
            Ok(Payload::Text(t)) => println!("文字のPDFとして読みました: {}", t.chars().take(30).collect::<String>()),
            Err(e) => panic!("{e}"),
        }
    }

    /// 振り分けで1ページに分けたスキャンPDFから、JPEG画像を取り出せる(実データの見本があるときだけ)
    #[test]
    fn real_single_page_scan_gives_one_jpeg() {
        let p = std::path::Path::new("../docs/証憑見本_LumoraStorageにはこの状態で来る.pdf");
        if !p.exists() {
            return;
        }
        let bytes = std::fs::read(p).unwrap();
        let doc = lopdf::Document::load_mem(&bytes).unwrap();
        let total = doc.get_pages().len() as u32;
        let one = crate::intake::single_page(&doc, total, 2).unwrap();
        match pdf_payload(&one).unwrap() {
            Payload::Images(v) => {
                println!("1ページのPDF {} バイト → 画像 {} 枚({} バイト)", one.len(), v.len(), v[0].len());
                assert_eq!(v.len(), 1);
                assert_eq!(&v[0][..2], &[0xFF, 0xD8]);
            }
            Payload::Text(_) => panic!("文字のPDFと判定された"),
        }
    }
}
