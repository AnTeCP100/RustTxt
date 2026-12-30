//! Developer commands: --gen creates a large test file, --bench runs benchmarks (original file untouched).

use crate::core::buffer::{self, Buffer};
use crate::core::{pattern, save, search};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::time::Instant;

pub fn gen(path: &Path, mb: u64) -> io::Result<()> {
    let target = mb << 20;
    let mut w = BufWriter::with_capacity(8 << 20, std::fs::File::create(path)?);
    let (mut n, mut written) = (0u64, 0u64);
    let t = Instant::now();
    while written < target {
        let line = format!("{n:010} The quick brown fox jumps over the lazy dog. 中文測試 0123456789\n");
        w.write_all(line.as_bytes())?;
        written += line.len() as u64;
        n += 1;
    }
    w.flush()?;
    println!("已產生 {} 行, {} MB, 耗時 {:.2?}", n, written >> 20, t.elapsed());
    Ok(())
}

/// Pad with spaces by display width (CJK = 2 columns) to align output
fn pad(s: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    format!("{s}:{}", " ".repeat(width.saturating_sub(s.width() + 1)))
}

pub fn bench(path: &Path) -> io::Result<()> {
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    let mut b = Buffer::open(path)?;
    println!("開檔 (mmap):           {:>10.2} ms   大小 {} MB", ms(t), b.len() >> 20);
    let t = Instant::now();
    b.wait_index();
    let lines = b.line_count().unwrap();
    let el = t.elapsed().as_secs_f64();
    println!("行索引 (背景平行):     {:>10.2} ms   {} 行, {:.2} GB/s", el * 1000.0, lines, b.len() as f64 / el / 1e9);
    let t = Instant::now();
    let mid = b.offset_of_line(lines / 2).unwrap();
    println!("跳到中間行:            {:>10.4} ms", ms(t));
    let t = Instant::now();
    for i in 0..10_000 {
        b.insert(mid + i, b"x");
    }
    println!("中間連續插入 10000 字: {:>10.2} ms", ms(t));
    let t = Instant::now();
    for i in 0..1000u64 {
        let pos = (b.len() / 1000) * i;
        b.insert(pos, b"EDIT\n");
    }
    println!("分散插入 1000 處:      {:>10.2} ms", ms(t));
    let t = Instant::now();
    b.delete(mid / 2, mid / 2 + (1 << 20));
    println!("刪除 1 MB:             {:>10.4} ms", ms(t));
    let t = Instant::now();
    let l = b.line_of(b.len() * 3 / 4).unwrap();
    println!("位移 -> 行號:          {:>10.4} ms   (行 {})", ms(t), l + 1);
    let t = Instant::now();
    let r = b.find(b"\x01NOT-FOUND\x02", 0);
    let el = t.elapsed().as_secs_f64();
    println!("全文搜尋 (無結果):     {:>10.2} ms   {:.2} GB/s  {:?}", el * 1000.0, b.len() as f64 / el / 1e9, r);
    let t = Instant::now();
    let r = b.rfind(b"\x01NOT-FOUND\x02", b.len());
    let el = t.elapsed().as_secs_f64();
    println!("反向搜尋 (無結果):     {:>10.2} ms   {:.2} GB/s  {:?}", el * 1000.0, b.len() as f64 / el / 1e9, r);

    // ---- find all ----
    println!("---- 搜尋全部 ----");
    let snap = b.snapshot();
    let len = snap.len();
    let mid = snap.offset_of_line(snap.line_count().unwrap() / 2).unwrap();
    // Keyword that occurs once: each generated line starts with a 10-digit line number; take the line at 90%
    let rare = format!("{:010} ", lines * 9 / 10);
    // Last column: match case
    let cases: [(&str, &[u8], u64, search::Dir, usize, bool); 11] = [
        ("常見字 之後 200 行", b"fox", mid, search::Dir::After, 200, true),
        ("常見字 之前 200 行", b"fox", mid, search::Dir::Before, 200, true),
        ("常見字 前後 2000 行", b"fox", mid, search::Dir::Around, 2000, true),
        ("中文 之後 2000 行", "中文測試".as_bytes(), mid, search::Dir::After, 2000, true),
        ("罕見字 從頭往後", rare.as_bytes(), 0, search::Dir::After, 200, true),
        ("找不到 從頭往後", b"\x01NOT-FOUND\x02", 0, search::Dir::After, 200, true),
        ("找不到 從尾往前", b"\x01NOT-FOUND\x02", len, search::Dir::Before, 200, true),
        ("不分大小寫 常見字 前後 2000", b"FOX", mid, search::Dir::Around, 2000, false),
        ("不分大小寫 之後 200 行", b"Lazy DOG", mid, search::Dir::After, 200, false),
        ("不分大小寫 找不到 往後", b"\x01Not-Found\x02", 0, search::Dir::After, 200, false),
        ("不分大小寫 找不到 往前", b"\x01Not-Found\x02", len, search::Dir::Before, 200, false),
    ];
    for (name, needle, start, dir, n, case) in cases {
        let ctl = search::Ctl::default();
        let t = Instant::now();
        let r = search::search(&snap, &pattern::Pattern::new(needle, case), start, dir, n, &ctl);
        let el = t.elapsed().as_secs_f64();
        let scanned = ctl.scanned.load(std::sync::atomic::Ordering::Relaxed);
        println!(
            "{}{:>10.2} ms   {} 行  掃描 {} MB  {:.2} GB/s",
            pad(name, 28),
            el * 1000.0,
            r.hits.len(),
            scanned >> 20,
            scanned as f64 / el.max(1e-9) / 1e9
        );
    }
    // Cancel latency: background search for a missing word, cancelled after 20 ms
    let mut job = search::Job::spawn(snap.clone(), pattern::Pattern::exact(b"\x01NOT-FOUND\x02"), 0, search::Dir::After, 200);
    std::thread::sleep(std::time::Duration::from_millis(20));
    let t = Instant::now();
    let r = job.cancel_and_wait();
    println!(
        "{}{:>10.4} ms   已取消={}",
        pad("背景搜尋 取消反應", 28),
        ms(t),
        r.is_some_and(|b| b.cancelled)
    );
    // ---- save ----
    println!("---- 存檔 ----");
    let out = path.with_extension("bench-out");
    // Cancel during background save: latency, and whether the tmp file is removed
    let mut job = save::SaveJob::spawn(snap.clone(), out.clone());
    std::thread::sleep(std::time::Duration::from_millis(200));
    let done_before = job.progress();
    let t = Instant::now();
    job.cancel();
    let r = loop {
        if let Some(r) = job.poll() {
            break r;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    };
    let cancel_ms = ms(t);
    let interrupted = r.as_ref().err().is_some_and(|e| e.kind() == io::ErrorKind::Interrupted);
    if let Ok(w) = r {
        w.discard(); // finished before cancel
    }
    println!(
        "{}{:>10.2} ms   取消時已寫 {:.0}%  已取消={}  暫存檔已刪除={}",
        pad("背景存檔 取消反應", 28),
        cancel_ms,
        done_before * 100.0,
        interrupted,
        !buffer::tmp_path(&out).exists()
    );
    drop(snap);
    // Save as new file: write tmp + rename
    let t = Instant::now();
    b.save(&out)?;
    let el = t.elapsed().as_secs_f64();
    println!("{}{:>10.2} ms   {:.2} GB/s", pad("另存新檔 (改名)", 28), el * 1000.0, b.len() as f64 / el / 1e9);
    // Overwrite existing file: write tmp + ReplaceFileW (keeps attributes), timed separately
    let t = Instant::now();
    let w = b.snapshot().write_tmp(&out, &buffer::SaveCtl::default())?;
    let t_write = ms(t);
    let t2 = Instant::now();
    b.commit_save(w, false).map_err(buffer::CommitError::into_io)?;
    let t_commit = ms(t2);
    let el = t.elapsed().as_secs_f64();
    println!(
        "{}{:>10.2} ms   {:.2} GB/s  (寫入 {:.0} ms + 取代 {:.0} ms)",
        pad("覆蓋存檔 (ReplaceFile)", 28),
        el * 1000.0,
        b.len() as f64 / el / 1e9,
        t_write,
        t_commit
    );
    drop(b);
    std::fs::remove_file(&out)?;
    bench_editor(path)
}

/// Editor mode (ropey): load cost decides the editor size limit
fn bench_editor(path: &Path) -> io::Result<()> {
    use crate::core::rope_doc::{self, EdDoc};
    use crate::core::textdoc::TextDoc;
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    println!("---- 編輯器模式 (ropey) ----");
    let size = std::fs::metadata(path)?.len();
    if size > 300 << 20 {
        println!("略過：檔案超過 300 MB");
        return Ok(());
    }
    let t = Instant::now();
    let mut d = EdDoc::new(path, rope_doc::load(path)?);
    let el = t.elapsed().as_secs_f64();
    println!("{}{:>10.2} ms   {} 行, {:.2} GB/s, {}", pad("載入 (讀檔+偵測+解碼+建樹)", 28), el * 1000.0, d.line_count().unwrap(), size as f64 / el / 1e9, d.enc.name());
    let t = Instant::now();
    let mid = d.offset_of_line(d.line_count().unwrap() / 2).unwrap();
    println!("{}{:>10.4} ms", pad("跳到中間行", 28), ms(t));
    d.set_cursor(mid, false);
    let t = Instant::now();
    for _ in 0..10_000 {
        d.insert(b"x");
    }
    println!("{}{:>10.2} ms", pad("中間連續輸入 10000 字", 28), ms(t));
    d.last_search = "NOT-THERE-XYZ".into();
    let t = Instant::now();
    let r = d.find_next(false);
    let el = t.elapsed().as_secs_f64();
    println!("{}{:>10.2} ms   {:.2} GB/s  {}", pad("搜尋 (無結果)", 28), el * 1000.0, size as f64 / el / 1e9, r.is_err());
    let out = path.with_extension("bench_ed.tmp");
    let t = Instant::now();
    let enc = d.enc;
    d.write(&out, enc, None, false).map_err(|_| io::Error::other("save failed"))?;
    let el = t.elapsed().as_secs_f64();
    println!("{}{:>10.2} ms   {:.2} GB/s", pad("另存新檔 (UTF-8)", 28), el * 1000.0, size as f64 / el / 1e9);
    std::fs::remove_file(&out)?;
    bench_syntax(path)
}

/// Syntax highlighting (syntect) throughput: decides whether big-file mode can highlight
pub fn bench_syntax(path: &Path) -> io::Result<()> {
    use std::io::Read;
    use syntect::highlighting::{HighlightIterator, HighlightState, Highlighter, ThemeSet};
    use syntect::parsing::{ParseState, ScopeStack, SyntaxSet};
    println!("---- 語法標色 (syntect) ----");
    let t = Instant::now();
    let ss = SyntaxSet::load_defaults_newlines();
    println!("{}{:>10.2} ms", pad("載入語法定義", 28), t.elapsed().as_secs_f64() * 1000.0);
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(syn) = ss.find_syntax_by_extension(&ext).filter(|s| s.name != "Plain Text") else {
        println!("略過：副檔名 .{ext} 沒有對應的語法");
        return Ok(());
    };
    let themes: ThemeSet = syntect::dumps::from_binary(include_bytes!("../assets/themes.themedump"));
    let hl = Highlighter::new(&themes.themes["light"]);
    let mut data = Vec::new();
    std::fs::File::open(path)?.take(32 << 20).read_to_end(&mut data)?;
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<&str> = text.split_inclusive('\n').map(|l| if l.len() > 4096 { "\n" } else { l }).collect();
    let mb = data.len() as f64 / 1e6;
    // Parse + highlight from the start (exact colors need every line before the view)
    let run = |from: usize, to: usize, colors: bool| {
        let mut ps = ParseState::new(syn);
        let mut hs = HighlightState::new(&hl, ScopeStack::new());
        for l in &lines[from..to] {
            let ops = ps.parse_line(l, &ss).unwrap_or_default();
            if colors {
                HighlightIterator::new(&mut hs, &ops, l, &hl).for_each(drop);
            }
        }
    };
    let t = Instant::now();
    run(0, lines.len(), true);
    let el = t.elapsed().as_secs_f64();
    println!("{}{:>10.2} ms   {} ({} 行, {:.1} MB) {:.1} MB/s", pad("解析+標色 從頭", 28), el * 1000.0, syn.name, lines.len(), mb, mb / el);
    let t = Instant::now();
    run(0, lines.len(), false);
    let el = t.elapsed().as_secs_f64();
    println!("{}{:>10.2} ms   {:.1} MB/s", pad("只解析 從頭", 28), el * 1000.0, mb / el);
    // Approximate: start fresh some lines above the view (one screen = 60 lines)
    let mid = lines.len() / 2;
    for back in [0usize, 200, 1000] {
        let from = mid.saturating_sub(back);
        let t = Instant::now();
        run(from, (mid + 60).min(lines.len()), true);
        println!("{}{:>10.3} ms", pad(&format!("中間一頁 (往回 {back} 行起算)"), 28), t.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(())
}
