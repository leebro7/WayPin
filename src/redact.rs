//! Privacy auto-redaction: scan OCR word boxes for sensitive information
//! (phone numbers, ID cards, bank cards, emails, IPs, chat IDs, secret keys,
//! verification codes, URLs) and produce opaque rectangles that cover them.
//!
//! Everything runs locally: Tesseract word boxes in, redaction rectangles
//! out. No text or pixels ever leave the machine.

use anyhow::{Context, Result};
use regex::Regex;
use std::sync::OnceLock;

/// One redaction suggestion, a rectangle in image pixel coordinates.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RedactHit {
    /// Rule category label (Chinese, shown in logs / MCP output).
    pub label: String,
    /// The matched text fragment (local only, useful for review).
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Padding added around each hit so OCR box jitter cannot leak glyph edges.
const PAD_X: f64 = 4.0;
const PAD_Y: f64 = 3.0;

fn rules() -> &'static Vec<(Regex, &'static str, Boundary)> {
    static RULES: OnceLock<Vec<(Regex, &'static str, Boundary)>> = OnceLock::new();
    RULES.get_or_init(|| {
        // NOTE: the `regex` crate has no lookaround, so digit rules match the
        // bare value and boundary checks happen in code (`Boundary`).
        let spec: &[(&str, &str, Boundary)] = &[
            (r"1[3-9]\d{9}", "手机号", Boundary::Alnum),
            (r"\d{17}[\dXx]", "身份证号", Boundary::Alnum),
            (r"\d{15,19}", "银行卡号", Boundary::Alnum),
            (r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}", "邮箱", Boundary::None),
            (r"(?:\d{1,3}\.){3}\d{1,3}", "IP地址", Boundary::DigitDot),
            (r"sk-[A-Za-z0-9_\-]{16,}", "API密钥", Boundary::None),
            (r"AKIA[0-9A-Z]{16}", "AWS密钥", Boundary::Alnum),
            (r"eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}", "JWT令牌", Boundary::None),
            (r"(?:https?://|www\.)[^\s，。；、）)\]】]{4,}", "网址", Boundary::None),
            (r"(?:验证码|校验码|动态码)\s*[:：]?\s*\d{4,8}", "验证码", Boundary::None),
            (r"(?:微信号|微信|weixin|wechat|[Vv][Xx]|v信|wx)\s*[:：]?\s*[A-Za-z][A-Za-z0-9_\-]{5,19}", "微信号", Boundary::None),
            (r"(?:QQ|qq|Q Q)\s*[:：]?\s*\d{5,12}", "QQ号", Boundary::None),
            (r"(?:订单号|单号|流水号|快递单号)\s*[:：]?\s*[A-Za-z0-9\-]{6,32}", "订单号", Boundary::None),
            (r"(?:密码|passwo?rd)\s*[:：=]\s*\S{4,32}", "密码", Boundary::None),
            // Chinese name after its label (label行 + 值在同一行).
            (r"(?:姓名|名字)\s*[:：]?\s*[\x{4e00}-\x{9fa5}]{2,4}", "姓名", Boundary::None),
            // Address after its label.
            (r"(?:地址|住址)\s*[:：]?\s*[^\s，。]{6,48}", "地址", Boundary::None),
            // ID-card label with a shorter/damaged number next to it.
            (r"(?:身份证)\s*[:：]?\s*[\dXx]{6,18}", "证件号", Boundary::None),
        ];
        spec.iter()
            .filter_map(|(pat, label, bnd)| {
                Regex::new(pat).ok().map(|re| (re, *label, *bnd))
            })
            .collect()
    })
}

/// Post-match boundary validation, replacing lookaround which `regex`
/// does not support.
#[derive(Clone, Copy, PartialEq)]
enum Boundary {
    /// Neighbours must not be `[0-9A-Za-z]` (phone / ID / bank card).
    Alnum,
    /// Neighbours must not be `[0-9.]` (IPv4).
    DigitDot,
    /// No boundary requirement.
    None,
}

impl Boundary {
    fn rejects(&self, ch: Option<char>) -> bool {
        let Some(ch) = ch else { return false };
        match self {
            Boundary::Alnum => ch.is_ascii_alphanumeric(),
            Boundary::DigitDot => ch.is_ascii_digit() || ch == '.',
            Boundary::None => false,
        }
    }
}

fn chars_at(text: &str, start: usize, end: usize) -> (Option<char>, Option<char>) {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    (before, after)
}

/// Lines that carry only a label (e.g. 「姓名：」 with the value on the next
/// line). When one is found, the following line is redacted entirely.
fn label_only_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^\s*(?:姓\s*名|名\s*字|电\s*话|手\s*机|联系(?:电话|方式)|身份证|银行卡|卡\s*号|邮\s*箱|地\s*址|微\s*信|QQ|q\s*q|订单号|单号|验证码|密\s*码|学号|工号)\s*[:：]?\s*$",
        )
        .unwrap()
    })
}

/// A logical OCR line: joined text plus, for each char, the owning word index.
struct OcrLine {
    text: String,
    /// char index -> word index into `words`
    char_word: Vec<usize>,
    words: Vec<(i32, i32, i32, i32)>, // x, y, w, h per word
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

fn group_lines(words: &[crate::ocr::OcrWord]) -> Vec<OcrLine> {
    let mut order: Vec<usize> = (0..words.len()).collect();
    order.sort_by_key(|&i| {
        let w = &words[i];
        (w.block, w.par, w.line, w.y, w.x)
    });
    let mut lines: Vec<OcrLine> = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut flush = |cur: &mut Vec<usize>, lines: &mut Vec<OcrLine>| {
        if cur.is_empty() {
            return;
        }
        let mut text = String::new();
        let mut char_word = Vec::new();
        let mut boxes = Vec::new();
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, 0, 0);
        for (idx, &wi) in cur.iter().enumerate() {
            let w = &words[wi];
            if idx > 0 {
                // Tesseract splits CJK text per glyph; only separate words
                // with a space when both sides are ASCII (latin/digits),
                // otherwise 中文 runs would match nothing.
                let prev = text.chars().next_back();
                let next = w.text.chars().next();
                let sep = prev.map(|c| c.is_ascii()).unwrap_or(false)
                    && next.map(|c| c.is_ascii()).unwrap_or(false);
                if sep {
                    text.push(' ');
                    char_word.push(usize::MAX); // separator maps to nothing
                }
            }
            let start = text.chars().count();
            text.push_str(&w.text);
            for _ in 0..w.text.chars().count() {
                char_word.push(idx);
            }
            boxes.push((w.x, w.y, w.w, w.h));
            x0 = x0.min(w.x);
            y0 = y0.min(w.y);
            x1 = x1.max(w.x + w.w);
            y1 = y1.max(w.y + w.h);
        }
        lines.push(OcrLine {
            text,
            char_word,
            words: boxes,
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        });
        cur.clear();
    };
    for &wi in &order {
        let w = &words[wi];
        let key = (w.block, w.par, w.line);
        let prev = cur.last().map(|&pi| (words[pi].block, words[pi].par, words[pi].line));
        if prev.map(|p| p != key).unwrap_or(false) {
            flush(&mut cur, &mut lines);
        }
        cur.push(wi);
    }
    flush(&mut cur, &mut lines);
    lines
}

fn union_box(line: &OcrLine, from: usize, to: usize) -> (f64, f64, f64, f64) {
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, 0, 0);
    let mut any = false;
    for &wi in &line.char_word[from..to] {
        if wi == usize::MAX {
            continue;
        }
        let (x, y, w, h) = line.words[wi];
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x + w);
        y1 = y1.max(y + h);
        any = true;
    }
    if any {
        (x0 as f64, y0 as f64, (x1 - x0) as f64, (y1 - y0) as f64)
    } else {
        // Fall back to the whole line box.
        (line.x as f64, line.y as f64, line.w as f64, line.h as f64)
    }
}

fn merge_hits(mut hits: Vec<RedactHit>) -> Vec<RedactHit> {
    hits.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
    let mut out: Vec<RedactHit> = Vec::new();
    for hit in hits {
        if let Some(last) = out.last_mut() {
            let overlap_x = hit.x < last.x + last.w + 2.0 * PAD_X;
            let overlap_y = hit.y < last.y + last.h + 2.0 * PAD_Y
                && last.y < hit.y + hit.h + 2.0 * PAD_Y;
            if overlap_x && overlap_y {
                let x1 = (last.x + last.w).max(hit.x + hit.w);
                let y1 = (last.y + last.h).max(hit.y + hit.h);
                last.x = last.x.min(hit.x);
                last.y = last.y.min(hit.y);
                last.w = x1 - last.x;
                last.h = y1 - last.y;
                if !last.text.contains(&hit.text) {
                    last.text.push(' ');
                    last.text.push_str(&hit.text);
                }
                continue;
            }
        }
        out.push(hit);
    }
    out
}

/// Scan OCR word boxes and return padded, merged redaction rectangles.
pub fn scan_words(words: &[crate::ocr::OcrWord]) -> Vec<RedactHit> {
    if words.is_empty() {
        return Vec::new();
    }
    let lines = group_lines(words);
    let mut hits = Vec::new();
    let mut redact_next_line = false;
    for line in &lines {
        let char_count = line.text.chars().count();
        let mut matched_here = false;
        // Collect matches per line, then drop spans overlapped by an earlier
        // (longer) one — e.g. the bank-card rule inside an 18-digit ID.
        let mut spans: Vec<(usize, usize, &'static str)> = Vec::new();
        for (re, label, bnd) in rules().iter() {
            for m in re.find_iter(&line.text) {
                let (before, after) = chars_at(&line.text, m.start(), m.end());
                if bnd.rejects(before) || bnd.rejects(after) {
                    continue;
                }
                spans.push((m.start(), m.end(), label));
            }
        }
        spans.sort_by_key(|(a, _, _)| *a);
        let mut last_end = 0usize;
        for (start, end, label) in spans {
            if start < last_end {
                continue;
            }
            last_end = end;
            let cs = line.text[..start].chars().count();
            let ce = cs + line.text[start..end].chars().count();
            let (x, y, w, h) = union_box(line, cs.min(char_count), ce.min(char_count));
            hits.push(RedactHit {
                label: label.to_string(),
                text: line.text[start..end].to_string(),
                x: x - PAD_X,
                y: y - PAD_Y,
                w: w + 2.0 * PAD_X,
                h: h + 2.0 * PAD_Y,
            });
            matched_here = true;
        }
        if redact_next_line {
            hits.push(RedactHit {
                label: "标签下一行".to_string(),
                text: line.text.clone(),
                x: line.x as f64 - PAD_X,
                y: line.y as f64 - PAD_Y,
                w: line.w as f64 + 2.0 * PAD_X,
                h: line.h as f64 + 2.0 * PAD_Y,
            });
            redact_next_line = false;
        } else if !matched_here && label_only_re().is_match(&line.text) {
            redact_next_line = true;
        }
    }
    merge_hits(hits)
}

/// Run Tesseract TSV on PNG bytes and scan for sensitive content.
pub fn scan_png(png: &[u8]) -> Result<Vec<RedactHit>> {
    let words = crate::ocr::run_tesseract_tsv(png).context("OCR 识别失败")?;
    if std::env::var_os("WAYPIN_REDACT_DEBUG").is_some() {
        for w in &words {
            log::info!("redact word: {:?} ({},{},{},{}) conf={}", w.text, w.x, w.y, w.w, w.h, w.conf);
        }
    }
    Ok(scan_words(&words))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrWord;

    fn w(text: &str, x: i32, y: i32, w: i32, h: i32) -> OcrWord {
        OcrWord { text: text.into(), x, y, w, h, conf: 90.0, block: 1, par: 1, line: 1 }
    }

    fn one_line(words: Vec<OcrWord>) -> Vec<RedactHit> {
        scan_words(&words)
    }

    #[test]
    fn detects_phone_and_formats() {
        let hits = one_line(vec![w("电话：13812345678", 10, 10, 200, 20)]);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].label, "手机号");
        assert!(hits[0].x <= 10.0 + 50.0);
    }

    #[test]
    fn detects_id_bank_email_ip_key_url() {
        let cases = [
            ("身份证号110101199003077578", "身份证号", "身份证号"),
            ("卡号6222020200112233456", "银行卡号", "卡号"),
            ("邮箱zhangsan@example.com", "邮箱", "邮箱"),
            ("IP192.168.1.100", "IP地址", "IP地址"),
            ("sk-Abcdefghijklmnopqrstuvwx", "API密钥", "sk-"),
            ("AKIAIOSFODNN7EXAMPLE", "AWS密钥", "AKIA"),
            ("https://example.com/secret/path", "网址", "网址"),
        ];
        for (text, label, _frag) in cases {
            let hits = one_line(vec![w(text, 0, 0, 400, 20)]);
            assert!(!hits.is_empty(), "no hit for {text}");
            assert_eq!(hits[0].label, label, "{text}");
        }
    }

    #[test]
    fn detects_wechat_and_qq_labels() {
        let hits = one_line(vec![w("微信号：wxid_abc123", 0, 0, 200, 20)]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].label, "微信号");
        let hits = one_line(vec![w("QQ:123456789", 0, 0, 150, 20)]);
        assert_eq!(hits[0].label, "QQ号");
    }

    #[test]
    fn label_only_redacts_next_line() {
        let mut words = vec![
            w("姓名", 0, 0, 40, 20),
            w("张三丰", 50, 0, 60, 20), // same line: value found, no next-line rule
        ];
        words[0].line = 1;
        words[1].line = 1;
        assert!(scan_words(&words).iter().all(|h| h.label != "标签下一行"));
        // Pure label line followed by a value line.
        words[1] = w("李四", 0, 30, 40, 20);
        words[1].line = 2;
        words[1].y = 30;
        let hits = scan_words(&words);
        assert!(hits.iter().any(|h| h.label == "标签下一行"), "{hits:?}");
    }

    #[test]
    fn plain_text_is_ignored() {
        let hits = one_line(vec![w("今天天气不错 适合爬山", 0, 0, 300, 20)]);
        assert!(hits.is_empty(), "{hits:?}");
    }

    #[test]
    fn nearby_hits_are_merged() {
        let hits = one_line(vec![
            w("13812345678", 10, 10, 100, 20),
            w("13812345679", 115, 11, 100, 20),
        ]);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].w > 200.0);
    }

    #[test]
    fn multi_line_words_are_grouped_by_line() {
        let mut words = vec![
            w("电话13812345678", 10, 10, 150, 20),
            w("天气晴朗", 10, 60, 80, 20),
        ];
        words[0].line = 1;
        words[1].line = 2;
        words[1].y = 60;
        let hits = scan_words(&words);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].y < 50.0, "hit should be on the first line: {hits:?}");
    }

    #[test]
    fn hits_are_padded() {
        let hits = one_line(vec![w("13812345678", 100, 100, 110, 20)]);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].x <= 100.0 - PAD_X);
        assert!(hits[0].w >= 110.0);
    }
}
