//! `bigedit.ini` (next to the exe if present, else %APPDATA%\BigEdit): plain `key = value` lines.
//! Missing or invalid values fall back to defaults; unknown keys are kept on save.

use std::io;
use std::path::PathBuf;

pub const FILE_NAME: &str = "bigedit.ini";

/// Upper bound of the editor-mode size limit (MB): the rope keeps the whole text in memory
pub const MAX_EDITOR_MB: u32 = 2048;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub font_size: f32,
    pub highlight: bool,
    pub match_case: bool,
    pub toolbar: bool,
    /// Outer position and inner size in points: x, y, w, h
    pub window: Option<[f32; 4]>,
    pub maximized: bool,
    /// Compare options: whitespace 0 = compare, 1 = ignore ends, 2 = ignore all
    pub cmp_whitespace: u8,
    pub cmp_ignore_case: bool,
    pub cmp_ignore_eol: bool,
    pub cmp_ignore_blank: bool,
    pub cmp_line_numbers: bool,
    pub cmp_syntax: bool,
    /// Compare mode panes: 2 or 3
    pub cmp_panes: u8,
    /// Pane width fractions for two / three panes (empty = equal)
    pub cmp_widths2: Vec<f32>,
    pub cmp_widths3: Vec<f32>,
    /// Tab bar: 0 top, 1 bottom, 2 left, 3 right
    pub tab_pos: u8,
    /// Opening a file adds a tab to the running window instead of starting another
    pub single_instance: bool,
    /// UI language code (i18n::Lang::code), or "auto" for the Windows display language
    pub lang: String,
    /// Files below this size (MB) open in the editor engine, larger ones in the big-file engine
    pub editor_max_mb: u32,
    /// Reopen the last tabs at start-up (first window only)
    pub restore_tabs: bool,
    /// Also keep unsaved editor documents and untitled tabs (snapshots)
    pub restore_unsaved: bool,
    /// Keys this version does not know, written back unchanged
    other: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            font_size: 15.0,
            highlight: true,
            match_case: false,
            toolbar: true,
            window: None,
            maximized: false,
            cmp_whitespace: 1,
            cmp_ignore_case: false,
            cmp_ignore_eol: true,
            cmp_ignore_blank: false,
            cmp_line_numbers: true,
            cmp_syntax: true,
            cmp_panes: 2,
            cmp_widths2: Vec::new(),
            cmp_widths3: Vec::new(),
            tab_pos: 0,
            single_instance: true,
            lang: "auto".into(),
            editor_max_mb: 100,
            restore_tabs: true,
            restore_unsaved: true,
            other: Vec::new(),
        }
    }
}

/// Per-user data folder: %APPDATA%\BigEdit (settings, compare queue)
pub fn app_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("XDG_CONFIG_HOME"))?;
    Some(PathBuf::from(base).join("BigEdit"))
}

/// bigedit.ini next to the exe if it exists (portable), otherwise in app_dir
pub fn path() -> Option<PathBuf> {
    let portable = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join(FILE_NAME)));
    match portable {
        Some(p) if p.exists() => Some(p),
        _ => app_dir().map(|d| d.join(FILE_NAME)).or(portable),
    }
}

impl Settings {
    pub fn load() -> Self {
        path().and_then(|p| std::fs::read_to_string(p).ok()).map_or_else(Settings::default, |s| Settings::parse(&s))
    }

    pub fn save(&self) -> io::Result<()> {
        let p = path().ok_or_else(|| io::Error::other("settings path unknown"))?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, self.to_ini())
    }

    pub fn parse(s: &str) -> Self {
        let mut st = Settings::default();
        for line in s.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "font_size" => {
                    if let Some(x) = v.parse::<f32>().ok().filter(|x| (8.0..=48.0).contains(x)) {
                        st.font_size = x;
                    }
                }
                "highlight" => set_bool(&mut st.highlight, v),
                "match_case" => set_bool(&mut st.match_case, v),
                "toolbar" => set_bool(&mut st.toolbar, v),
                "maximized" => set_bool(&mut st.maximized, v),
                "window" => st.window = parse_window(v),
                "cmp_whitespace" => {
                    if let Some(x) = v.parse::<u8>().ok().filter(|x| *x <= 2) {
                        st.cmp_whitespace = x;
                    }
                }
                "cmp_ignore_case" => set_bool(&mut st.cmp_ignore_case, v),
                "cmp_ignore_eol" => set_bool(&mut st.cmp_ignore_eol, v),
                "cmp_ignore_blank" => set_bool(&mut st.cmp_ignore_blank, v),
                "cmp_line_numbers" => set_bool(&mut st.cmp_line_numbers, v),
                "cmp_syntax" => set_bool(&mut st.cmp_syntax, v),
                "cmp_panes" => {
                    if let Ok(x @ 2..=3) = v.parse::<u8>() {
                        st.cmp_panes = x;
                    }
                }
                "cmp_widths2" => st.cmp_widths2 = parse_widths(v, 2),
                "cmp_widths3" => st.cmp_widths3 = parse_widths(v, 3),
                "single_instance" => set_bool(&mut st.single_instance, v),
                "restore_tabs" => set_bool(&mut st.restore_tabs, v),
                "restore_unsaved" => set_bool(&mut st.restore_unsaved, v),
                "lang" => st.lang = v.to_string(),
                "editor_max_mb" => {
                    if let Some(x) = v.parse::<u32>().ok().filter(|x| (1..=MAX_EDITOR_MB).contains(x)) {
                        st.editor_max_mb = x;
                    }
                }
                "tab_pos" => {
                    if let Some(x) = v.parse::<u8>().ok().filter(|x| *x <= 3) {
                        st.tab_pos = x;
                    }
                }
                _ => st.other.push((k.to_string(), v.to_string())),
            }
        }
        st
    }

    pub fn to_ini(&self) -> String {
        let mut s = String::from("; BigEdit settings\n");
        let mut kv = |k: &str, v: String| s.push_str(&format!("{k} = {v}\n"));
        kv("font_size", self.font_size.to_string());
        kv("highlight", self.highlight.to_string());
        kv("match_case", self.match_case.to_string());
        kv("toolbar", self.toolbar.to_string());
        if let Some([x, y, w, h]) = self.window {
            kv("window", format!("{x:.0},{y:.0},{w:.0},{h:.0}"));
        }
        kv("maximized", self.maximized.to_string());
        kv("cmp_whitespace", self.cmp_whitespace.to_string());
        kv("cmp_ignore_case", self.cmp_ignore_case.to_string());
        kv("cmp_ignore_eol", self.cmp_ignore_eol.to_string());
        kv("cmp_ignore_blank", self.cmp_ignore_blank.to_string());
        kv("cmp_line_numbers", self.cmp_line_numbers.to_string());
        kv("cmp_syntax", self.cmp_syntax.to_string());
        kv("cmp_panes", self.cmp_panes.to_string());
        kv("tab_pos", self.tab_pos.to_string());
        kv("single_instance", self.single_instance.to_string());
        kv("lang", self.lang.clone());
        kv("editor_max_mb", self.editor_max_mb.to_string());
        kv("restore_tabs", self.restore_tabs.to_string());
        kv("restore_unsaved", self.restore_unsaved.to_string());
        for (k, w) in [("cmp_widths2", &self.cmp_widths2), ("cmp_widths3", &self.cmp_widths3)] {
            if !w.is_empty() {
                kv(k, w.iter().map(|x| format!("{x:.3}")).collect::<Vec<_>>().join(","));
            }
        }
        for (k, v) in &self.other {
            kv(k, v.clone());
        }
        s
    }
}

fn set_bool(dst: &mut bool, v: &str) {
    match v {
        "true" | "1" => *dst = true,
        "false" | "0" => *dst = false,
        _ => {}
    }
}

/// n fractions between 0.05 and 1; anything else = empty (equal widths)
fn parse_widths(v: &str, n: usize) -> Vec<f32> {
    let w: Option<Vec<f32>> = v.split(',').map(|x| x.trim().parse().ok()).collect();
    w.filter(|w: &Vec<f32>| w.len() == n && w.iter().all(|x| (0.05..=1.0).contains(x))).unwrap_or_default()
}

fn parse_window(v: &str) -> Option<[f32; 4]> {
    let n: Vec<f32> = v.split(',').map(|x| x.trim().parse().ok()).collect::<Option<_>>()?;
    let [x, y, w, h] = <[f32; 4]>::try_from(n).ok()?;
    (w >= 200.0 && h >= 150.0 && [x, y, w, h].iter().all(|v| v.is_finite())).then_some([x, y, w, h])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_unknown_keys() {
        let mut s = Settings::default();
        s.font_size = 18.0;
        s.match_case = true;
        s.cmp_whitespace = 2;
        s.cmp_ignore_eol = false;
        s.cmp_panes = 3;
        s.tab_pos = 2;
        s.single_instance = false;
        s.lang = "en-US".into();
        s.editor_max_mb = 250;
        s.restore_tabs = false;
        s.restore_unsaved = false;
        s.cmp_widths3 = vec![0.25, 0.5, 0.25];
        s.window = Some([10.0, 20.0, 800.0, 600.0]);
        s.other.push(("future_key".into(), "abc".into()));
        let back = Settings::parse(&s.to_ini());
        assert_eq!(back, s);
    }

    #[test]
    fn bad_values_use_defaults() {
        let s = Settings::parse("font_size = 999\nhighlight = maybe\nwindow = 1,2,3\njunk line\n; comment\nmatch_case=1\ncmp_panes=4\ncmp_widths2=0.5,x");
        let d = Settings::default();
        assert_eq!(s.font_size, d.font_size);
        assert_eq!(s.highlight, d.highlight);
        assert_eq!(s.window, None);
        assert!(s.match_case);
        assert_eq!(s.cmp_panes, 2);
        assert!(s.cmp_widths2.is_empty());
        assert!(s.other.is_empty());
        assert_eq!(Settings::parse(""), d);
        assert!(!Settings::parse("\u{feff}single_instance = false").single_instance);
    }
}
