//! Text encoding: detect, decode to UTF-8, write back in the original encoding (compare mode only).
//!
//! Detection order:
//! 1. BOM (UTF-8 / UTF-16 LE / UTF-16 BE)
//! 2. UTF-16 without BOM: odd (or even) positions in the first 4 KB are mostly 0
//! 3. Whole content is valid UTF-8 (including pure ASCII)
//! 4. chardetng guess (Firefox's detector); if it finds no CJK encoding, guess again with the locale of the system ANSI code page,
//!    e.g. Traditional Chinese Windows (950) prefers Big5; short files with little non-ASCII use the system encoding if it decodes cleanly
//!
//! Encoding uses encoding_rs. Per WHATWG it does not output UTF-16 (falls back to UTF-8), so UTF-16 is encoded manually.

use encoding_rs::{Encoding, BIG5, EUC_KR, GBK, SHIFT_JIS, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252};

/// File encoding: character encoding + whether it has a BOM
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Enc {
    pub encoding: &'static Encoding,
    pub bom: bool,
}

impl Enc {
    pub const UTF8: Enc = Enc { encoding: UTF_8, bom: false };

    /// Display name, e.g. "UTF-8", "UTF-8 BOM", "UTF-16 LE", "Big5"
    pub fn name(&self) -> String {
        let base = match self.encoding.name() {
            "UTF-16LE" => "UTF-16 LE",
            "UTF-16BE" => "UTF-16 BE",
            "gbk" => "GBK",
            "Shift_JIS" => "Shift-JIS",
            n => n,
        };
        if self.bom && self.encoding == UTF_8 {
            "UTF-8 BOM".into()
        } else {
            base.into()
        }
    }

    fn bom_bytes(&self) -> &'static [u8] {
        match (self.bom, self.encoding.name()) {
            (false, _) => b"",
            (true, "UTF-8") => b"\xEF\xBB\xBF",
            (true, "UTF-16LE") => b"\xFF\xFE",
            (true, "UTF-16BE") => b"\xFE\xFF",
            _ => b"",
        }
    }
}

/// Encodings offered in the title bar dropdown
pub fn choices() -> Vec<Enc> {
    let mut v = vec![
        Enc::UTF8,
        Enc { encoding: UTF_8, bom: true },
        Enc { encoding: UTF_16LE, bom: true },
        Enc { encoding: UTF_16BE, bom: true },
    ];
    for e in [BIG5, GBK, SHIFT_JIS, EUC_KR, WINDOWS_1252] {
        v.push(Enc { encoding: e, bom: false });
    }
    v
}

/// Detect the encoding
pub fn detect(bytes: &[u8]) -> Enc {
    if let Some((e, _)) = Encoding::for_bom(bytes) {
        return Enc { encoding: e, bom: true };
    }
    if let Some(e) = utf16_without_bom(bytes) {
        return Enc { encoding: e, bom: false };
    }
    if std::str::from_utf8(bytes).is_ok() {
        return Enc::UTF8;
    }
    let mut det = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    det.feed(bytes, true);
    // No locale hint first: with enough content CJK encodings are distinguishable (a hint turns Simplified GBK into Big5).
    // Only if the guess is not a CJK encoding (too little content) guess again with the system locale as hint
    let e = det.guess(None, chardetng::Utf8Detection::Allow);
    let e = if [BIG5, GBK, SHIFT_JIS, EUC_KR].contains(&e) { e } else { det.guess(system_tld(), chardetng::Utf8Detection::Allow) };
    // Very few non-ASCII bytes (e.g. one or two CJK comments) is not enough to decide:
    // use the system default encoding if it decodes cleanly (old code on Traditional Chinese Windows is mostly Big5)
    if let Some(sys) = system_encoding() {
        if e != sys && bytes.iter().filter(|b| !b.is_ascii()).count() < FEW_NON_ASCII && sys.decode_without_bom_handling_and_without_replacement(bytes).is_some() {
            return Enc { encoding: sys, bom: false };
        }
    }
    Enc { encoding: e, bom: false }
}

/// UTF-16 without BOM: mostly-ASCII text has a 0 in every other byte
fn utf16_without_bom(bytes: &[u8]) -> Option<&'static Encoding> {
    let head = &bytes[..bytes.len().min(4096) & !1];
    if head.len() < 4 {
        return None;
    }
    let pairs = head.len() / 2;
    let zero_even = head.iter().step_by(2).filter(|&&b| b == 0).count();
    let zero_odd = head.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    // One side is at least 40% zeros, the other almost none
    if zero_odd * 10 >= pairs * 4 && zero_even * 20 <= pairs {
        Some(UTF_16LE)
    } else if zero_even * 10 >= pairs * 4 && zero_odd * 20 <= pairs {
        Some(UTF_16BE)
    } else {
        None
    }
}

/// Below this many non-ASCII bytes, prefer the system default encoding
const FEW_NON_ASCII: usize = 64;

/// CJK encoding of the system ANSI code page
fn system_encoding() -> Option<&'static Encoding> {
    match acp() {
        950 => Some(BIG5),
        936 => Some(GBK),
        932 => Some(SHIFT_JIS),
        949 => Some(EUC_KR),
        _ => None,
    }
}

/// Locale (TLD) of the system ANSI code page, used as a chardetng hint
fn system_tld() -> Option<&'static [u8]> {
    match acp() {
        950 => Some(b"tw"),
        936 => Some(b"cn"),
        932 => Some(b"jp"),
        949 => Some(b"kr"),
        _ => None,
    }
}

#[cfg(windows)]
fn acp() -> u32 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetACP() -> u32;
    }
    // SAFETY: plain query of the system code page, no arguments
    unsafe { GetACP() }
}

#[cfg(not(windows))]
fn acp() -> u32 {
    0
}

/// Decode result
pub struct Decoded {
    /// UTF-8 content (without BOM)
    pub text: String,
    /// Some bytes could not be decoded (replaced by U+FFFD): saving in this encoding changes the file
    pub had_errors: bool,
}

/// Decode with the given encoding (strip the BOM if present)
pub fn decode(bytes: &[u8], enc: Enc) -> Decoded {
    let body = bytes.strip_prefix(enc.bom_bytes()).unwrap_or(bytes);
    let (text, had_errors) = enc.encoding.decode_without_bom_handling(body);
    Decoded { text: text.into_owned(), had_errors }
}

/// Characters the original encoding cannot represent
#[derive(Debug, PartialEq, Eq)]
pub struct Unmappable {
    /// Unique, at most MAX_REPORT
    pub chars: Vec<char>,
    /// Total occurrences
    pub count: usize,
}

const MAX_REPORT: usize = 10;

/// Encode with the given encoding (including BOM). Returns unmappable characters instead of any output
pub fn encode(text: &str, enc: Enc) -> Result<Vec<u8>, Unmappable> {
    let mut out = enc.bom_bytes().to_vec();
    let name = enc.encoding.name();
    if name == "UTF-16LE" || name == "UTF-16BE" {
        let le = name == "UTF-16LE";
        out.reserve(text.len() * 2);
        for u in text.encode_utf16() {
            out.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
        }
        return Ok(out);
    }
    if enc.encoding == UTF_8 {
        out.extend_from_slice(text.as_bytes());
        return Ok(out);
    }
    let mut encoder = enc.encoding.new_encoder();
    let mut bad = Unmappable { chars: Vec::new(), count: 0 };
    let mut src = text;
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let (r, read, written) = encoder.encode_from_utf8_without_replacement(src, &mut buf, true);
        out.extend_from_slice(&buf[..written]);
        src = &src[read..];
        match r {
            encoding_rs::EncoderResult::InputEmpty => break,
            encoding_rs::EncoderResult::OutputFull => {}
            encoding_rs::EncoderResult::Unmappable(c) => {
                bad.count += 1;
                if bad.chars.len() < MAX_REPORT && !bad.chars.contains(&c) {
                    bad.chars.push(c);
                }
            }
        }
    }
    if bad.count > 0 {
        Err(bad)
    } else {
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(e: &'static Encoding, bom: bool) -> Enc {
        Enc { encoding: e, bom }
    }

    /// encode → detect → decode → encode: detection is correct, text and bytes are unchanged
    fn round_trip(text: &str, e: Enc) {
        let bytes = encode(text, e).unwrap();
        assert_eq!(detect(&bytes), e, "detect {} failed", e.name());
        let d = decode(&bytes, e);
        assert!(!d.had_errors);
        assert_eq!(d.text, text);
        assert_eq!(encode(&d.text, e).unwrap(), bytes, "{} bytes changed after round trip", e.name());
    }

    #[test]
    fn bom_and_utf16_and_utf8() {
        let text = "fn main() {\r\n    // 中文註解 日本語\r\n    println!(\"hi\");\r\n}\r\n";
        round_trip(text, Enc::UTF8);
        round_trip(text, enc(UTF_8, true));
        round_trip(text, enc(UTF_16LE, true));
        round_trip(text, enc(UTF_16BE, true));
        // UTF-16 without BOM
        round_trip("int main() { return 0; }\n// ascii mostly\n", enc(UTF_16LE, false));
        round_trip("int main() { return 0; }\n// ascii mostly\n", enc(UTF_16BE, false));
        // Pure ASCII and empty files are UTF-8
        assert_eq!(detect(b"plain ascii\n"), Enc::UTF8);
        assert_eq!(detect(b""), Enc::UTF8);
    }

    #[test]
    fn legacy_cjk_encodings() {
        // chardetng needs enough CJK content to be accurate
        let tw = "// 這是繁體中文的註解，用來測試大五碼的偵測與轉換。\n int 數量 = 0; // 計算總數\n /* 檔案讀取失敗時顯示錯誤訊息 */\n";
        let cn = "// 这是简体中文的注释，用来测试编码的检测与转换。\n int 数量 = 0; // 计算总数\n /* 文件读取失败时显示错误信息 */\n";
        let jp = "// これは日本語のコメントです。文字コードの判定と変換をテストします。\n int count = 0; // 合計を計算する\n";
        round_trip(tw, enc(BIG5, false));
        round_trip(cn, enc(GBK, false));
        round_trip(jp, enc(SHIFT_JIS, false));
        // Short files with only a few characters: not enough to decide, prefer the system default encoding
        if system_encoding() == Some(BIG5) {
            for text in ["// 註解\n", "int a; // 數量\n", "x = 1; /* 測試 */\n"] {
                assert_eq!(detect(&encode(text, enc(BIG5, false)).unwrap()), enc(BIG5, false), "{text}");
            }
        }
    }

    #[test]
    fn unmappable_and_decode_errors() {
        // Big5 cannot represent emoji or the Simplified character "这"
        let r = encode("abc 😀 这 😀", enc(BIG5, false));
        assert_eq!(r, Err(Unmappable { chars: vec!['😀', '这'], count: 3 }));
        // Invalid bytes: replaced by U+FFFD and flagged
        let d = decode(b"ok \xFF\xFE\xFD", Enc::UTF8);
        assert!(d.had_errors && d.text.starts_with("ok "));
        // Encoding with BOM requested but the file has no BOM: still decodes
        assert_eq!(decode(b"abc", enc(UTF_8, true)).text, "abc");
    }

    #[test]
    fn names_and_choices() {
        assert_eq!(Enc::UTF8.name(), "UTF-8");
        assert_eq!(enc(UTF_8, true).name(), "UTF-8 BOM");
        assert_eq!(enc(UTF_16LE, true).name(), "UTF-16 LE");
        assert_eq!(enc(BIG5, false).name(), "Big5");
        assert_eq!(enc(GBK, false).name(), "GBK");
        let c = choices();
        assert_eq!(c.len(), 9);
        assert!(c.iter().all(|e| !e.name().is_empty()));
    }
}
