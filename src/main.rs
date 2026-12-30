// Release builds on Windows use the GUI subsystem: no cmd window on double-click.
// Modes that print text attach a console via the console module.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod bench;
mod cli;
mod compare;
mod core;
mod gui;
mod i18n;
mod ipc;
mod settings;
mod shell;
mod tui;

use crate::i18n::tr;
use std::io;
use std::path::{Path, PathBuf};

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

    /// For messages (--gen, --bench, usage): attach to the launching terminal.
    pub fn attach_parent() {
        // SAFETY: plain Win32 call; does nothing on failure (e.g. started from Explorer).
        unsafe {
            if GetConsoleWindow().is_null() {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }

    /// For the terminal editor: open a dedicated console window.
    /// Cannot share the parent terminal: the shell does not wait for GUI-subsystem programs and would compete for keyboard input.
    pub fn alloc() {
        // SAFETY: same as above.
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
        "{}",
        trf!("用法:\n  bigedit                        開啟圖形介面\n  bigedit --gui [檔案]           以圖形介面開啟\n  bigedit <檔案>                 以終端機介面開啟\n  bigedit --gen <檔案> <MB>      產生測試用大檔\n  bigedit --bench <檔案>         效能測試（不修改原檔）\n  bigedit --version              顯示版本\n\n{usage}\n  合併模式的結束碼：已儲存 0，取消或未儲存 1", usage = tr(cli::USAGE))
    );
}

fn error_dialog(text: &str) {
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("BigEdit").set_description(text).show();
}

/// Explorer context menu and installer commands; None when args are for another mode
fn shell_cmd(args: &[String]) -> Option<()> {
    let res = match args {
        [c, f] if c == "--queue" => shell::enqueue(Path::new(f)),
        [c] if c == "--clear-queue" => shell::clear_queue(),
        [c] if c == "--shell-register" => shell::register(),
        [c] if c == "--shell-unregister" => shell::unregister(),
        [c, f] if c == "--compare-queued" => {
            let paths = match shell::take_queue() {
                Ok(mut q) => {
                    q.push(PathBuf::from(f));
                    q
                }
                Err(e) => {
                    error_dialog(&trf!("無法讀取比對佇列：{e}", e = e));
                    std::process::exit(2);
                }
            };
            if paths.len() < 2 {
                error_dialog(tr("比對佇列是空的，請先對檔案選「Queue for Comparison」"));
                std::process::exit(2);
            }
            let titles = vec![None; paths.len()];
            if let Err(e) = gui::run(gui::Start::Compare { paths, titles }) {
                error_dialog(&trf!("無法啟動：{e}", e = e));
                std::process::exit(2);
            }
            std::process::exit(gui::exit_code());
        }
        _ => return None,
    };
    if let Err(e) = res {
        error_dialog(&e.to_string());
        std::process::exit(1);
    }
    Some(())
}

/// Normal GUI start: hand the file to the running window if there is one, else become that window
fn open_gui(file: Option<PathBuf>) -> io::Result<()> {
    let start = gui::Start::File(file.clone());
    if !settings::Settings::load().single_instance {
        // Still claim the pipe: its owner is the first window, which remembers tabs
        return gui::run_with(start, ipc::serve());
    }
    let paths: Vec<PathBuf> = file.into_iter().collect();
    if ipc::send(&paths) {
        return Ok(());
    }
    let server = ipc::serve();
    // Lost a start-up race to another process: it owns the pipe now
    if server.is_none() && ipc::send(&paths) {
        return Ok(());
    }
    gui::run_with(start, server)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    i18n::set(i18n::resolve(&settings::Settings::load().lang));
    if shell_cmd(&args[1..]).is_some() {
        return;
    }
    // Compare / merge: called by SVN without a console, so errors go to a dialog
    if let Some(cmd) = cli::parse(&args[1..]) {
        let start = match cmd {
            Ok(cli::Cmd::Compare { paths, titles }) => gui::Start::Compare { paths, titles },
            Ok(cli::Cmd::Merge { theirs, base, mine, out, titles }) => gui::Start::Merge { theirs, base, mine, out, titles },
            Err(e) => {
                error_dialog(&trf!("參數錯誤：{e}\n\n{usage}", e = e, usage = tr(cli::USAGE)));
                std::process::exit(2);
            }
        };
        if let Err(e) = gui::run(start) {
            error_dialog(&trf!("無法啟動：{e}", e = e));
            std::process::exit(2);
        }
        std::process::exit(gui::exit_code());
    }
    let first = args.get(1).map(String::as_str);
    let is_gui = first.is_none() || (first == Some("--gui") && args.len() <= 3);
    let is_tui = first.is_some_and(|p| !p.starts_with("--"));
    if is_tui {
        console::alloc();
    } else if !is_gui {
        console::attach_parent();
    }
    let res = match first {
        Some("--gen") if args.len() == 4 => match args[3].parse() {
            Ok(mb) => bench::gen(Path::new(&args[2]), mb),
            Err(_) => {
                usage();
                return;
            }
        },
        Some("--bench") if args.len() == 3 => bench::bench(Path::new(&args[2])),
        Some("--bench-syntax") if args.len() == 3 => bench::bench_syntax(Path::new(&args[2])),
        Some("--version" | "-V") => {
            println!("BigEdit {}", gui::VERSION);
            return;
        }
        None => open_gui(None),
        Some("--gui") if args.len() <= 3 => open_gui(args.get(2).map(PathBuf::from)),
        Some(p) if !p.starts_with("--") => {
            let default = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                let _ = crossterm::terminal::disable_raw_mode();
                let _ = crossterm::execute!(io::stdout(), crossterm::terminal::LeaveAlternateScreen, crossterm::cursor::Show);
                default(info);
            }));
            tui::run(PathBuf::from(p))
        }
        _ => {
            usage();
            return;
        }
    };
    if let Err(e) = res {
        if is_gui {
            // GUI mode has no console: show the error in a dialog (e.g. GPU/OpenGL unsupported)
            error_dialog(&trf!("無法啟動：{e}", e = e));
        } else {
            eprintln!("{}", trf!("錯誤: {e}", e = e));
        }
        std::process::exit(1);
    }
}