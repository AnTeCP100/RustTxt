//! Explorer context menu (classic HKCU verbs) and the comparison queue.
//! Verbs are rewritten on every queue change so the menu matches the queue state.

use crate::i18n::tr;
use crate::trf;
use std::io;
use std::path::{Path, PathBuf};

/// Files the queue can hold; the compare verb adds one more
pub const MAX_QUEUE: usize = 2;

fn queue_path() -> io::Result<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("queue.txt")).ok_or_else(|| io::Error::other(tr("找不到使用者資料夾")))
}

/// Queued paths, oldest first
pub fn queue() -> Vec<PathBuf> {
    let Ok(s) = queue_path().and_then(std::fs::read_to_string) else { return Vec::new() };
    s.lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).take(MAX_QUEUE).collect()
}

fn write_queue(q: &[PathBuf]) -> io::Result<()> {
    let p = queue_path()?;
    if q.is_empty() {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    } else {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let s: String = q.iter().map(|x| format!("{}\n", x.display())).collect();
        std::fs::write(&p, s)?;
    }
    if is_registered() {
        write_verbs(q.len())?;
    }
    Ok(())
}

pub fn enqueue(file: &Path) -> io::Result<()> {
    let mut q = queue();
    if q.len() >= MAX_QUEUE {
        return Err(io::Error::other(trf!("比對佇列已滿（最多 {MAX_QUEUE} 個）", MAX_QUEUE = MAX_QUEUE)));
    }
    q.push(std::path::absolute(file)?);
    write_queue(&q)
}

/// Queued paths; the queue is cleared
pub fn take_queue() -> io::Result<Vec<PathBuf>> {
    let q = queue();
    write_queue(&[])?;
    Ok(q)
}

pub fn clear_queue() -> io::Result<()> {
    write_queue(&[])
}

pub fn register() -> io::Result<()> {
    write_verbs(queue().len())
}

#[cfg(windows)]
mod reg {
    use super::*;
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    const BASE: &str = r"Software\Classes\*\shell";
    /// Cascading menu "BigEdit >"; items live under its own shell key
    const ROOT: &str = r"Software\Classes\*\shell\BigEdit";
    /// Flat verbs written by earlier versions
    const LEGACY: [&str; 4] = ["BigEdit.1Open", "BigEdit.2Queue", "BigEdit.3Compare", "BigEdit.4Clear"];

    fn hkcu() -> RegKey {
        RegKey::predef(HKEY_CURRENT_USER)
    }

    pub fn is_registered() -> bool {
        hkcu().open_subkey(ROOT).is_ok()
    }

    pub fn write_verbs(queued: usize) -> io::Result<()> {
        delete_legacy()?;
        let exe = std::env::current_exe()?.display().to_string();
        let (root, _) = hkcu().create_subkey(ROOT)?;
        root.set_value("MUIVerb", &"BigEdit")?;
        root.set_value("Icon", &exe)?;
        root.set_value("SubCommands", &"")?;
        root.set_value("MultiSelectModel", &"Single")?;
        root.set_value("SeparatorBefore", &"")?;
        root.set_value("SeparatorAfter", &"")?;
        // Key names set the order inside the submenu
        let items = [
            ("1Open", Some("Open with BigEdit".to_string()), "--gui \"%1\""),
            ("2Queue", (queued < MAX_QUEUE).then(|| "Queue for Comparison".to_string()), "--queue \"%1\""),
            ("3Compare", (queued > 0).then(|| format!("Compare File({})", queued + 1)), "--compare-queued \"%1\""),
            ("4Clear", (queued > 0).then(|| "Clear Comparison Queue".to_string()), "--clear-queue"),
        ];
        for (name, label, args) in items {
            let path = format!(r"{ROOT}\shell\{name}");
            let Some(label) = label else {
                delete(&path)?;
                continue;
            };
            let (k, _) = hkcu().create_subkey(&path)?;
            k.set_value("MUIVerb", &label)?;
            match k.delete_value("Icon") {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            let (cmd, _) = k.create_subkey("command")?;
            cmd.set_value("", &format!("\"{exe}\" {args}"))?;
        }
        Ok(())
    }

    pub fn unregister() -> io::Result<()> {
        delete_legacy()?;
        delete(ROOT)
    }

    fn delete_legacy() -> io::Result<()> {
        for name in LEGACY {
            delete(&format!(r"{BASE}\{name}"))?;
        }
        Ok(())
    }

    fn delete(path: &str) -> io::Result<()> {
        match hkcu().delete_subkey_all(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(not(windows))]
mod reg {
    use super::*;

    pub fn is_registered() -> bool {
        false
    }
    pub fn write_verbs(_queued: usize) -> io::Result<()> {
        Err(io::Error::other(tr("只支援 Windows")))
    }
    pub fn unregister() -> io::Result<()> {
        Ok(())
    }
}

pub use reg::{is_registered, unregister};
use reg::write_verbs;
