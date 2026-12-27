//! Compare-mode load and save data: size / binary checks, encoding detection, decode to UTF-8 into an in-memory buffer;
//! on save, encode the content back to bytes in the original encoding.

use crate::i18n::tr;
use crate::trf;
use super::encoding::{self, Enc, Unmappable};
use crate::core::buffer::{Buffer, Text};
use std::fmt;
use std::io;
use std::path::Path;

/// Per-file limits: code files rarely exceed them; larger files are refused
pub const MAX_BYTES: u64 = 10 << 20;
pub const MAX_LINES: usize = 200_000;
/// Binary check looks only at this many leading bytes (like git: NUL means binary)
const BINARY_PROBE: usize = 64 << 10;

pub struct Loaded {
    /// UTF-8 content (in-memory buffer, file not locked)
    pub buf: Buffer,
    pub enc: Enc,
    /// Bytes that could not be decoded with enc (replaced by U+FFFD): saving changes the file, UI must warn
    pub had_errors: bool,
    /// File does not exist (passed by SVN for added / deleted files); treated as empty
    pub missing: bool,
}

#[derive(Debug)]
pub enum LoadError {
    TooLarge(u64),
    TooManyLines(usize),
    Binary,
    Io(io::Error),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            LoadError::TooLarge(n) => f.write_str(&trf!(
                "檔案太大（{size} MB），比對模式上限為 {max} MB",
                size = format!("{:.1}", *n as f64 / (1 << 20) as f64),
                max = MAX_BYTES >> 20
            )),
            LoadError::TooManyLines(n) => f.write_str(&trf!("行數太多（{n} 行），比對模式上限為 {max} 行", n = n, max = MAX_LINES)),
            LoadError::Binary => f.write_str(tr("這是二進位檔，比對模式只支援文字檔")),
            LoadError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// Load with auto-detected encoding
pub fn load(path: &Path) -> Result<Loaded, LoadError> {
    load_with(path, None)
}

/// Load: auto-detect if enc is None, otherwise decode with it (user changed the encoding from the menu)
pub fn load_with(path: &Path, enc: Option<Enc>) -> Result<Loaded, LoadError> {
    let (bytes, missing) = match std::fs::metadata(path) {
        Ok(m) if m.len() > MAX_BYTES => return Err(LoadError::TooLarge(m.len())),
        Ok(_) => (std::fs::read(path).map_err(LoadError::Io)?, false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Vec::new(), true),
        Err(e) => return Err(LoadError::Io(e)),
    };
    from_bytes(path, &bytes, enc).map(|mut l| {
        l.missing = missing;
        l
    })
}

/// Binary check on the first BINARY_PROBE bytes only (same rule as loading); missing / unreadable = false
pub fn is_binary(path: &Path) -> bool {
    use std::io::Read;
    let Ok(f) = std::fs::File::open(path) else { return false };
    let mut head = Vec::with_capacity(BINARY_PROBE);
    if f.take(BINARY_PROBE as u64).read_to_end(&mut head).is_err() {
        return false;
    }
    let enc = encoding::detect(&head);
    !matches!(enc.encoding.name(), "UTF-16LE" | "UTF-16BE") && memchr::memchr(0, &head).is_some()
}

/// Build from file content (tests and re-decoding)
pub fn from_bytes(path: &Path, bytes: &[u8], enc: Option<Enc>) -> Result<Loaded, LoadError> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(LoadError::TooLarge(bytes.len() as u64));
    }
    let enc = enc.unwrap_or_else(|| encoding::detect(bytes));
    let utf16 = matches!(enc.encoding.name(), "UTF-16LE" | "UTF-16BE");
    if !utf16 && memchr::memchr(0, &bytes[..bytes.len().min(BINARY_PROBE)]).is_some() {
        return Err(LoadError::Binary);
    }
    let d = encoding::decode(bytes, enc);
    let lines = memchr::memchr_iter(b'\n', d.text.as_bytes()).count() + 1;
    if lines > MAX_LINES {
        return Err(LoadError::TooManyLines(lines));
    }
    let mut buf = Buffer::from_bytes(path, d.text.into_bytes());
    buf.wait_index();
    Ok(Loaded { buf, enc, had_errors: d.had_errors, missing: false })
}

/// For saving: encode the current content with enc
pub fn encode(text: &Text, enc: Enc) -> Result<Vec<u8>, Unmappable> {
    let bytes = text.read(0, text.len());
    // Edits only insert UTF-8 text, so content is valid UTF-8; otherwise use replacement chars
    let s = String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    encoding::encode(&s, enc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::BIG5;

    fn dir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("bigedit_cmpfile_test_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn load_edit_encode_round_trip_without_locking() {
        let p = dir().join("big5.c");
        let big5 = Enc { encoding: BIG5, bom: false };
        let orig = "// 這是繁體中文的註解，用來測試大五碼的偵測與轉換。\r\nint 數量 = 0; // 計算總數\r\n";
        std::fs::write(&p, encoding::encode(orig, big5).unwrap()).unwrap();
        let mut l = load(&p).unwrap();
        assert_eq!(l.enc, big5);
        assert!(!l.had_errors && !l.missing);
        assert!(l.buf.in_memory());
        assert_eq!(l.buf.line_count(), Some(3));
        // File is not locked while open: it can be deleted (SVN deletes temp files on exit)
        std::fs::remove_file(&p).unwrap();
        // Save back as Big5 after editing: only the edit differs, line endings stay CRLF
        l.buf.insert(l.buf.len(), "// 新增一行\r\n".as_bytes());
        let out = encode(&l.buf, big5).unwrap();
        let back = encoding::decode(&out, big5);
        assert_eq!(back.text, format!("{orig}// 新增一行\r\n"));
        // Marked as saved after saving
        l.buf.mark_saved();
        assert!(!l.buf.is_dirty());
    }

    #[test]
    fn limits_binary_missing() {
        let d = dir();
        // Missing: empty content
        let l = load(&d.join("no-such-file.txt")).unwrap();
        assert!(l.missing && l.buf.len() == 0);
        // Binary (has NUL and is not UTF-16)
        assert!(matches!(from_bytes(Path::new("x"), b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\xFF\xFF", None), Err(LoadError::Binary)));
        // UTF-16 has many zeros but is not binary
        let u16 = encoding::encode("hello\n", Enc { encoding: encoding_rs::UTF_16LE, bom: true }).unwrap();
        assert_eq!(from_bytes(Path::new("x"), &u16, None).unwrap().buf.len(), 6);
        // Size / line limits
        let many = "\n".repeat(MAX_LINES);
        assert!(matches!(from_bytes(Path::new("x"), many.as_bytes(), None), Err(LoadError::TooManyLines(_))));
        let p = d.join("big.txt");
        std::fs::write(&p, vec![b'a'; MAX_BYTES as usize + 1]).unwrap();
        let e = load(&p).err().unwrap();
        assert!(matches!(e, LoadError::TooLarge(_)));
        assert!(e.to_string().contains("10 MB"));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn reload_with_other_encoding() {
        // User switches to another encoding: re-decode, invalid bytes set had_errors
        let bytes = encoding::encode("數量", Enc { encoding: BIG5, bom: false }).unwrap();
        let l = from_bytes(Path::new("x"), &bytes, Some(Enc::UTF8)).unwrap();
        assert!(l.had_errors);
        let l = from_bytes(Path::new("x"), &bytes, Some(Enc { encoding: BIG5, bom: false })).unwrap();
        assert!(!l.had_errors);
        assert_eq!(l.buf.read(0, l.buf.len()), "數量".as_bytes());
    }

    #[test]
    fn commit_save_is_refused_for_memory_buffers() {
        let p = dir().join("mem.txt");
        let mut l = from_bytes(&p, b"abc\n", None).unwrap();
        let w = l.buf.snapshot().write_tmp(&p, &Default::default()).unwrap();
        assert!(l.buf.commit_save(w, false).is_err());
        assert!(!crate::core::buffer::tmp_path(&p).exists(), "tmp file must be removed");
        assert!(!p.exists());
    }
}
