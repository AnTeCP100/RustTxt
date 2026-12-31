//! `TextDoc`: what the text view and editing commands need from a document.
//! Implemented by the big-file `Doc` (pure delegation, its code is unchanged) and the editor-mode `EdDoc`.
//! All positions are byte offsets into the UTF-8 / raw content.

use crate::core::doc::Doc;
use crate::core::pattern::Pattern;
use crate::core::search::{Dir, Job};

pub trait TextDoc {
    /// Change history marks (editor engine only)
    fn changes(&self) -> Option<&crate::core::changes::Changes> {
        None
    }

    /// Extended search mode flag (\n \r \t; editor engine only)
    fn extended_mut(&mut self) -> Option<&mut bool> {
        None
    }

    // ---- geometry ----
    fn len(&self) -> u64;
    /// Total lines (None while a line index is being built)
    fn line_count(&self) -> Option<u64>;
    /// 0-based line containing off
    fn line_of(&self, off: u64) -> Option<u64>;
    /// Start of a 0-based line; last line if out of range
    fn offset_of_line(&self, line: u64) -> Option<u64>;
    fn line_start(&self, off: u64) -> u64;
    /// End of line content (before the line break)
    fn line_end(&self, off: u64) -> u64;
    fn next_line(&self, off: u64) -> Option<u64>;
    fn move_lines(&self, ls: u64, n: i64) -> u64;
    fn col_of(&self, ls: u64, off: u64) -> usize;
    fn offset_at_col(&self, ls: u64, want: usize) -> u64;
    fn prev_char(&self, off: u64) -> u64;
    fn next_char(&self, off: u64) -> u64;
    /// Bytes [a, b)
    fn read(&self, a: u64, b: u64) -> Vec<u8>;

    // ---- cursor and selection ----
    fn cursor(&self) -> u64;
    fn anchor(&self) -> Option<u64>;
    /// Set both ends directly (no clamping beyond the length)
    fn set_sel(&mut self, anchor: Option<u64>, cursor: u64);
    fn set_want_col(&mut self, c: Option<usize>);
    fn set_cursor(&mut self, pos: u64, extend: bool);
    fn selection(&self) -> Option<(u64, u64)>;
    fn select_all(&mut self);
    fn move_vert(&mut self, n: i64, extend: bool);
    fn selected_text(&self) -> Option<Result<String, String>>;
    fn selected_bytes(&self, limit: u64) -> Option<Result<Vec<u8>, String>>;

    // ---- editing ----
    fn newline(&self) -> &'static [u8];
    fn insert(&mut self, text: &[u8]);
    fn insert_newline(&mut self);
    fn backspace(&mut self);
    fn delete_forward(&mut self);
    fn delete_selection(&mut self) -> bool;
    fn undo(&mut self) -> bool;
    fn redo(&mut self) -> bool;
    fn break_undo_group(&mut self);

    // ---- search / goto ----
    fn last_search(&self) -> &str;
    fn set_last_search(&mut self, s: String);
    fn search_hex(&self) -> bool;
    fn search_hex_mut(&mut self) -> &mut bool;
    fn match_case(&self) -> bool;
    fn match_case_mut(&mut self) -> &mut bool;
    fn search_pattern(&self) -> Result<Pattern, String>;
    fn find_next(&mut self, include_cursor: bool) -> Result<String, String>;
    fn find_prev(&mut self) -> Result<String, String>;
    fn goto(&mut self, input: &str) -> Result<(), String>;
    fn goto_offset(&mut self, input: &str) -> Result<(), String>;

    /// Changes on every edit (find-all marks results stale)
    fn version(&self) -> u64;
    /// Start a background find-all on a snapshot of this document
    fn spawn_search(&self, pat: Pattern, start: u64, dir: Dir, lines: usize) -> Job;

    /// The big-file document, for features only it has (hex view)
    fn as_doc(&self) -> Option<&Doc> {
        None
    }
}

impl TextDoc for Doc {
    fn len(&self) -> u64 { self.buf.len() }
    fn line_count(&self) -> Option<u64> { self.buf.line_count() }
    fn line_of(&self, off: u64) -> Option<u64> { self.buf.line_of(off) }
    fn offset_of_line(&self, line: u64) -> Option<u64> { self.buf.offset_of_line(line) }
    fn line_start(&self, off: u64) -> u64 { Doc::line_start(self, off) }
    fn line_end(&self, off: u64) -> u64 { Doc::line_end(self, off) }
    fn next_line(&self, off: u64) -> Option<u64> { Doc::next_line(self, off) }
    fn move_lines(&self, ls: u64, n: i64) -> u64 { Doc::move_lines(self, ls, n) }
    fn col_of(&self, ls: u64, off: u64) -> usize { Doc::col_of(self, ls, off) }
    fn offset_at_col(&self, ls: u64, want: usize) -> u64 { Doc::offset_at_col(self, ls, want) }
    fn prev_char(&self, off: u64) -> u64 { Doc::prev_char(self, off) }
    fn next_char(&self, off: u64) -> u64 { Doc::next_char(self, off) }
    fn read(&self, a: u64, b: u64) -> Vec<u8> { self.buf.read(a, b) }

    fn cursor(&self) -> u64 { self.cursor }
    fn anchor(&self) -> Option<u64> { self.anchor }
    fn set_sel(&mut self, anchor: Option<u64>, cursor: u64) {
        self.anchor = anchor;
        self.cursor = cursor;
    }
    fn set_want_col(&mut self, c: Option<usize>) { self.want_col = c }
    fn set_cursor(&mut self, pos: u64, extend: bool) { Doc::set_cursor(self, pos, extend) }
    fn selection(&self) -> Option<(u64, u64)> { Doc::selection(self) }
    fn select_all(&mut self) { Doc::select_all(self) }
    fn move_vert(&mut self, n: i64, extend: bool) { Doc::move_vert(self, n, extend) }
    fn selected_text(&self) -> Option<Result<String, String>> { Doc::selected_text(self) }
    fn selected_bytes(&self, limit: u64) -> Option<Result<Vec<u8>, String>> { Doc::selected_bytes(self, limit) }

    fn newline(&self) -> &'static [u8] { self.newline }
    fn insert(&mut self, text: &[u8]) { Doc::insert(self, text) }
    fn insert_newline(&mut self) { Doc::insert_newline(self) }
    fn backspace(&mut self) { Doc::backspace(self) }
    fn delete_forward(&mut self) { Doc::delete_forward(self) }
    fn delete_selection(&mut self) -> bool { Doc::delete_selection(self) }
    fn undo(&mut self) -> bool { Doc::undo(self) }
    fn redo(&mut self) -> bool { Doc::redo(self) }
    fn break_undo_group(&mut self) { Doc::break_undo_group(self) }

    fn last_search(&self) -> &str { &self.last_search }
    fn set_last_search(&mut self, s: String) { self.last_search = s }
    fn search_hex(&self) -> bool { self.search_hex }
    fn search_hex_mut(&mut self) -> &mut bool { &mut self.search_hex }
    fn match_case(&self) -> bool { self.match_case }
    fn match_case_mut(&mut self) -> &mut bool { &mut self.match_case }
    fn search_pattern(&self) -> Result<Pattern, String> { Doc::search_pattern(self) }
    fn find_next(&mut self, include_cursor: bool) -> Result<String, String> { Doc::find_next(self, include_cursor) }
    fn find_prev(&mut self) -> Result<String, String> { Doc::find_prev(self) }
    fn goto(&mut self, input: &str) -> Result<(), String> { Doc::goto(self, input) }
    fn goto_offset(&mut self, input: &str) -> Result<(), String> { Doc::goto_offset(self, input) }

    fn version(&self) -> u64 { self.buf.version() }
    fn spawn_search(&self, pat: Pattern, start: u64, dir: Dir, lines: usize) -> Job {
        Job::spawn(self.buf.snapshot(), pat, start, dir, lines)
    }

    fn as_doc(&self) -> Option<&Doc> { Some(self) }
}
