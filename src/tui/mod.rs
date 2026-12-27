//! Terminal UI: the view is positioned by byte offset, so scrolling/editing works before the line index is ready.

use crate::i18n::tr;
use crate::trf;
use crate::core::doc::{char_width, decode, human, Doc, MAX_LINE_READ};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Print, SetAttribute};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute, queue};
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy)]
enum PromptKind {
    Find,
    Goto,
}

fn fit(s: &str, w: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw > w {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.extend(std::iter::repeat(' ').take(w - used));
    out
}

pub struct Editor {
    doc: Doc,
    top: u64,
    col_off: usize,
    w: usize,
    h: usize,
    msg: String,
    prompt: Option<(PromptKind, String)>,
    quit_armed: bool,
}

impl Editor {
    fn new(doc: Doc) -> Self {
        Editor { doc, top: 0, col_off: 0, w: 80, h: 24, msg: String::new(), prompt: None, quit_armed: false }
    }

    fn text_rows(&self) -> usize {
        self.h.saturating_sub(1).max(1)
    }

    // ---------- scrolling and drawing ----------

    fn scroll(&mut self) {
        let d = &self.doc;
        let rows = self.text_rows();
        let cursor = d.cursor.min(d.buf.len());
        self.top = d.line_start(self.top.min(d.buf.len()));
        let cls = d.line_start(cursor);
        if cls < self.top {
            self.top = cls;
        } else if self.row_of(cls).is_none() {
            self.top = d.move_lines(cls, -(rows as i64 - 1));
        }
        let textw = self.text_width();
        let cx = self.doc.col_of(cls, cursor);
        if cx < self.col_off {
            self.col_off = cx;
        } else if cx >= self.col_off + textw {
            self.col_off = cx + 1 - textw;
        }
    }

    fn row_of(&self, cls: u64) -> Option<usize> {
        let mut off = self.top;
        for r in 0..self.text_rows() {
            if off == cls {
                return Some(r);
            }
            if off > cls {
                return None;
            }
            off = self.doc.next_line(off)?;
        }
        None
    }

    fn gutter(&self) -> usize {
        self.doc.buf.line_count().map_or(0, |n| n.to_string().len() + 1)
    }

    fn text_width(&self) -> usize {
        self.w.saturating_sub(self.gutter()).max(1)
    }

    fn render_line(&self, bytes: &[u8], width: usize) -> String {
        let mut s = String::with_capacity(width + 8);
        let (mut col, mut i) = (0, 0);
        let end = self.col_off + width;
        while i < bytes.len() && col < end {
            let (c, l) = decode(bytes, i);
            let cw = char_width(c, col);
            if col + cw > end {
                break;
            }
            if col >= self.col_off {
                match c {
                    Some('\t') => s.extend(std::iter::repeat(' ').take(cw)),
                    Some(ch) if ch.is_control() => s.push('?'),
                    Some(ch) => s.push(ch),
                    None => s.push('?'),
                }
            } else if col + cw > self.col_off {
                s.extend(std::iter::repeat(' ').take(col + cw - self.col_off));
            }
            col += cw;
            i += l;
        }
        s
    }

    fn render(&self, out: &mut impl Write) -> io::Result<()> {
        let d = &self.doc;
        queue!(out, cursor::Hide)?;
        let rows = self.text_rows();
        let gutter = self.gutter();
        let textw = self.text_width();
        let first_line = d.buf.line_of(self.top);
        let cls = d.line_start(d.cursor);
        let mut cur_row = 0;
        let mut off = Some(self.top);
        for r in 0..rows {
            queue!(out, cursor::MoveTo(0, r as u16))?;
            match off {
                Some(ls) => {
                    if ls == cls {
                        cur_row = r;
                    }
                    if let Some(fl) = first_line {
                        queue!(
                            out,
                            SetAttribute(Attribute::Dim),
                            Print(format!("{:>w$} ", fl + r as u64 + 1, w = gutter - 1)),
                            SetAttribute(Attribute::Reset)
                        )?;
                    }
                    let le = d.line_end(ls);
                    let need = ((self.col_off + textw) as u64 * 4 + 16).min(MAX_LINE_READ);
                    let bytes = d.buf.read(ls, le.min(ls + need));
                    queue!(out, Print(self.render_line(&bytes, textw)), Clear(ClearType::UntilNewLine))?;
                    off = d.next_line(ls);
                }
                None => queue!(out, SetAttribute(Attribute::Dim), Print("~"), SetAttribute(Attribute::Reset), Clear(ClearType::UntilNewLine))?,
            }
        }

        // status bar
        let (text, prompt_x) = if let Some((kind, input)) = &self.prompt {
            let label = match kind {
                PromptKind::Find => tr("搜尋"),
                PromptKind::Goto => tr("跳至行號 (或 50%)"),
            };
            let t = format!(" {label}: {input}");
            let x = t.width();
            (t, Some(x))
        } else {
            let line = d.buf.line_of(d.cursor).map_or("?".into(), |l| (l + 1).to_string());
            let total = d.buf.line_count().map_or("?".into(), |n| n.to_string());
            let idx = d.buf.index_progress().map_or(String::new(), |p| trf!(" | 建立行索引 {v1}%", v1 = format!("{:.0}", p * 100.0)));
            let mut t = trf!(
                " {name}{dirty} | 行 {line}/{total} 欄 {col} | {size}{idx}",
                name = d.name,
                dirty = if d.buf.is_dirty() { " [+]" } else { "" },
                line = line,
                total = total,
                col = d.col_of(cls, d.cursor) + 1,
                size = human(d.buf.len()),
                idx = idx
            );
            if !self.msg.is_empty() {
                t.push_str(" | ");
                t.push_str(&self.msg);
            }
            (t, None)
        };
        queue!(
            out,
            cursor::MoveTo(0, (self.h - 1) as u16),
            SetAttribute(Attribute::Reverse),
            Print(fit(&text, self.w)),
            SetAttribute(Attribute::Reset)
        )?;

        let (cx, cy) = match prompt_x {
            Some(x) => (x.min(self.w - 1), self.h - 1),
            None => (gutter + d.col_of(cls, d.cursor) - self.col_off, cur_row),
        };
        queue!(out, cursor::MoveTo(cx as u16, cy as u16), cursor::Show)?;
        out.flush()
    }

    // ---------- commands ----------

    fn center_on_cursor(&mut self) {
        let cls = self.doc.line_start(self.doc.cursor);
        self.top = self.doc.move_lines(cls, -(self.text_rows() as i64 / 2));
    }

    fn find_next(&mut self, include_cursor: bool) {
        let r = self.doc.find_next(include_cursor);
        self.show_find(r);
    }

    fn find_prev(&mut self) {
        let r = self.doc.find_prev();
        self.show_find(r);
    }

    fn show_find(&mut self, r: Result<String, String>) {
        match r {
            Ok(m) => {
                // No selection display in the terminal: put the cursor at the start of the match
                if let Some((s, _)) = self.doc.selection() {
                    self.doc.set_cursor(s, false);
                }
                self.center_on_cursor();
                self.msg = trf!("{m} F3 下一個 / Shift+F3 上一個", m = m);
            }
            Err(m) => self.msg = m,
        }
    }

    fn goto(&mut self, input: &str) {
        match self.doc.goto(input) {
            Ok(()) => self.center_on_cursor(),
            Err(m) => self.msg = m,
        }
    }

    fn handle_prompt(&mut self, k: KeyEvent) {
        let Some((kind, input)) = self.prompt.as_mut() else { return };
        match k.code {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) || k.modifiers.contains(KeyModifiers::ALT) => {
                input.push(c)
            }
            KeyCode::Enter => {
                let (kind, input) = (*kind, std::mem::take(input));
                self.prompt = None;
                match kind {
                    PromptKind::Find => {
                        self.doc.last_search = input;
                        self.find_next(true);
                    }
                    PromptKind::Goto => self.goto(&input),
                }
            }
            _ => {}
        }
    }

    /// Returns true to quit
    fn handle_key(&mut self, k: KeyEvent) -> bool {
        if self.prompt.is_some() {
            self.handle_prompt(k);
            return false;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if !matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown) {
            self.doc.want_col = None;
        }
        let was_armed = std::mem::replace(&mut self.quit_armed, false);
        if !matches!(k.code, KeyCode::F(3)) {
            self.msg.clear();
        }
        let rows = self.text_rows() as i64;
        let d = &mut self.doc;
        match k.code {
            KeyCode::Char('q') if ctrl && !alt => {
                if d.buf.is_dirty() && !was_armed {
                    self.quit_armed = true;
                    self.msg = tr("有未儲存的修改！再按一次 Ctrl+Q 放棄並離開").into();
                    return false;
                }
                return true;
            }
            KeyCode::Char('s') if ctrl && !alt => self.msg = d.save(None).unwrap_or_else(|e| e),
            KeyCode::Char('z') if ctrl && !alt => {
                if !d.undo() {
                    self.msg = tr("沒有可復原的動作").into();
                }
            }
            KeyCode::Char('y') if ctrl && !alt => {
                if !d.redo() {
                    self.msg = tr("沒有可重做的動作").into();
                }
            }
            KeyCode::Char('f') if ctrl && !alt => self.prompt = Some((PromptKind::Find, d.last_search.clone())),
            KeyCode::Char('g') if ctrl && !alt => self.prompt = Some((PromptKind::Goto, String::new())),
            KeyCode::F(3) if k.modifiers.contains(KeyModifiers::SHIFT) => self.find_prev(),
            KeyCode::F(3) => self.find_next(false),
            KeyCode::Char(c) if !ctrl || alt => {
                let mut b = [0u8; 4];
                d.insert(c.encode_utf8(&mut b).as_bytes());
            }
            KeyCode::Tab => d.insert(b"\t"),
            KeyCode::Enter => d.insert_newline(),
            KeyCode::Backspace => d.backspace(),
            KeyCode::Delete => d.delete_forward(),
            KeyCode::Left => d.set_cursor(d.prev_char(d.cursor), false),
            KeyCode::Right => d.set_cursor(d.next_char(d.cursor), false),
            KeyCode::Up => d.move_vert(-1, false),
            KeyCode::Down => d.move_vert(1, false),
            KeyCode::PageUp => {
                d.move_vert(-(rows - 1), false);
                self.top = self.doc.move_lines(self.top, -(rows - 1));
            }
            KeyCode::PageDown => {
                d.move_vert(rows - 1, false);
                self.top = self.doc.move_lines(self.top, rows - 1);
            }
            KeyCode::Home if ctrl => d.set_cursor(0, false),
            KeyCode::End if ctrl => d.set_cursor(d.buf.len(), false),
            KeyCode::Home => d.set_cursor(d.line_start(d.cursor), false),
            KeyCode::End => d.set_cursor(d.line_end(d.cursor), false),
            _ => {}
        }
        false
    }

    fn main_loop(&mut self, out: &mut impl Write) -> io::Result<()> {
        loop {
            self.doc.buf.refresh_lines();
            let (w, h) = terminal::size()?;
            self.w = (w as usize).max(10);
            self.h = (h as usize).max(2);
            self.scroll();
            self.render(out)?;
            let timeout = if self.doc.buf.index_progress().is_some() {
                Duration::from_millis(150)
            } else {
                Duration::from_secs(3600)
            };
            if !event::poll(timeout)? {
                continue;
            }
            // Handle all pending events before redrawing (smoother key repeat)
            loop {
                if let Event::Key(k) = event::read()? {
                    if k.kind != KeyEventKind::Release && self.handle_key(k) {
                        return Ok(());
                    }
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }
}

pub fn run(path: PathBuf) -> io::Result<()> {
    let t = Instant::now();
    let doc = Doc::open(&path)?;
    let mut ed = Editor::new(doc);
    ed.msg = trf!(
        "開檔 {ms} ms | ^S 存檔 ^Q 離開 ^F 搜尋 ^G 跳行 ^Z/^Y 復原/重做",
        ms = format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)
    );
    let mut out = BufWriter::with_capacity(1 << 16, io::stdout());
    terminal::enable_raw_mode()?;
    execute!(out, EnterAlternateScreen)?;
    let res = ed.main_loop(&mut out);
    execute!(out, LeaveAlternateScreen, cursor::Show)?;
    terminal::disable_raw_mode()?;
    res
}
