//! Compare mode (spec: docs/compare-spec.md).
//!
//! - `diff`: diff engine (line + intra-line, ignore options), UI-independent.
//! - `encoding`: encoding detection, decoding, writing back in the original encoding.
//! - `merge`: three-way merge (base + theirs + mine), conflicts.
//! - `file`: loading (size / binary checks, decode into an in-memory buffer) and save data.
//! - `bindiff`: binary compare (offset-to-offset, background thread).

// Engine and file handling only; UI is wired up from C4
#![allow(dead_code)]

pub mod bindiff;
pub mod diff;
pub mod encoding;
pub mod file;
pub mod merge;
