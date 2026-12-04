//! Generates assets/themes.themedump: the two syntect themes used by compare mode (the full bundled theme set is not shipped).
//! Run: cargo run --example gen_syntax
//!
//! Syntaxes use syntect's bundled set (feature default-syntaxes, about 340 KB). A subset cannot be cut from it:
//! the bundled definitions are already linked and cannot be rebuilt into a smaller set.

use syntect::dumps::dump_to_file;
use syntect::highlighting::ThemeSet;

/// (name in the bundled set, name in the dump)
const THEMES: &[(&str, &str)] = &[("InspiredGitHub", "light"), ("base16-ocean.dark", "dark")];
const OUT: &str = "assets/themes.themedump";

fn main() {
    let ts = ThemeSet::load_defaults();
    let mut out = ThemeSet::new();
    for (from, to) in THEMES {
        out.themes.insert(to.to_string(), ts.themes[*from].clone());
    }
    dump_to_file(&out, OUT).unwrap();
    println!("{OUT}: {} bytes", std::fs::metadata(OUT).unwrap().len());
}
