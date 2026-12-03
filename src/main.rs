// Release 版在 Windows 以 GUI 子系統建置：雙擊執行時不會跳出 cmd 視窗。
// 需要文字輸出的模式由 console 模組自行接上主控台。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod buffer;
mod doc;
mod editor;
mod findall;
mod fsutil;
mod gui;
mod hex;
mod pattern;
mod save;
mod search;

use buffer::Buffer;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[cfg(windows)]
mod console {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(pid: u32) -> i32;
        fn AllocConsole() -> i32;
        fn GetConsoleWindow() -> *mut c_void;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

    /// 輸出訊息用（--gen、--bench、用法說明）：接到啟動本程式的終端機。
    pub fn attach_parent() {
        // SAFETY: 單純的 Win32 呼叫，失敗時（例如由檔案總管啟動）什麼都不做。
        unsafe {
            if GetConsoleWindow().is_null() {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }

    /// 終端機編輯器用：開一個專屬的主控台視窗。
    /// 不能共用父終端機，因為 shell 不會等待 GUI 子系統程式，會與編輯器搶鍵盤輸入。
    pub fn alloc() {
        // SAFETY: 同上。
        unsafe {
            if GetConsoleWindow().is_null() {
                AllocConsole();
            }
        }
    }
}

#[cfg(not(windows))]
mod console {
    pub fn attach_parent() {}
    pub fn alloc() {}
}

fn usage() {
    eprintln!(
        "用法:\n  bigedit                        開啟圖形介面\n  bigedit --gui [檔案]           以圖形介面開啟\n  bigedit <檔案>                 以終端機介面開啟\n  bigedit --gen <檔案> <MB>      產生測試用大檔\n  bigedit --bench <檔案>         效能測試（不修改原檔）\n  bigedit --version              顯示版本"
    );
}

fn gen(path: &Path, mb: u64) -> io::Result<()> {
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

/// 依顯示寬度補空白（中文字佔 2 欄），讓輸出對齊
fn pad(s: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    format!("{s}:{}", " ".repeat(width.saturating_sub(s.width() + 1)))
}

fn bench(path: &Path) -> io::Result<()> {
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

    // ---- 搜尋全部 ----
    println!("---- 搜尋全部 ----");
    let snap = b.snapshot();
    let len = snap.len();
    let mid = snap.offset_of_line(snap.line_count().unwrap() / 2).unwrap();
    // 只出現一次的關鍵字：產生的測試檔每行開頭是 10 位數行號，取 90% 處那一行
    let rare = format!("{:010} ", lines * 9 / 10);
    // 最後一欄：大小寫需一致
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
    // 取消的反應時間：背景搜尋找不到的字，20 ms 後取消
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
    // ---- 存檔 ----
    println!("---- 存檔 ----");
    let out = path.with_extension("bench-out");
    // 背景存檔途中取消：反應時間，以及暫存檔是否清除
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
        w.discard(); // 取消前就寫完了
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
    // 另存成新檔：寫暫存檔 + 改名
    let t = Instant::now();
    b.save(&out)?;
    let el = t.elapsed().as_secs_f64();
    println!("{}{:>10.2} ms   {:.2} GB/s", pad("另存新檔 (改名)", 28), el * 1000.0, b.len() as f64 / el / 1e9);
    // 覆蓋既有檔：寫暫存檔 + ReplaceFileW（保留屬性），分開計時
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
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let first = args.get(1).map(String::as_str);
    let is_gui = first.is_none() || (first == Some("--gui") && args.len() <= 3);
    let is_tui = first.is_some_and(|p| !p.starts_with("--"));
    if is_tui {
        console::alloc();
    } else if !is_gui {
        console::attach_parent();
    }
    let res = match args.get(1).map(String::as_str) {
        Some("--gen") if args.len() == 4 => match args[3].parse() {
            Ok(mb) => gen(Path::new(&args[2]), mb),
            Err(_) => {
                usage();
                return;
            }
        },
        Some("--bench") if args.len() == 3 => bench(Path::new(&args[2])),
        Some("--version" | "-V") => {
            println!("BigEdit {}", gui::VERSION);
            return;
        }
        None => gui::run(None),
        Some("--gui") if args.len() <= 3 => gui::run(args.get(2).map(PathBuf::from)),
        Some(p) if !p.starts_with("--") => {
            let default = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                let _ = crossterm::terminal::disable_raw_mode();
                let _ = crossterm::execute!(io::stdout(), crossterm::terminal::LeaveAlternateScreen, crossterm::cursor::Show);
                default(info);
            }));
            editor::run(PathBuf::from(p))
        }
        _ => {
            usage();
            return;
        }
    };
    if let Err(e) = res {
        if is_gui {
            // GUI 模式沒有主控台，用對話框顯示錯誤（例如顯示卡不支援 OpenGL/GPU）
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("BigEdit")
                .set_description(format!("無法啟動：{e}"))
                .show();
        } else {
            eprintln!("錯誤: {e}");
        }
        std::process::exit(1);
    }
}
