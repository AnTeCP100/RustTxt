//! Command line of the compare / merge modes, including the formats svn calls external tools with.
//!
//! - bigedit --diff A B [C] [--title1 T] [--title2 T] [--title3 T]
//! - bigedit A B [C]                         (bare paths: compare)
//! - bigedit [--diff] -u -L T1 -L T2 A B        (svn --diff-cmd; any "-L" selects this format)
//! - bigedit --merge THEIRS BASE MINE -o MERGED [--title1..3 T]
//! - bigedit --svn-merge BASE THEIRS MINE MERGED WCPATH, or the same 5 paths alone (svn merge-tool-cmd)

use crate::i18n::tr;
use crate::trf;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Compare { paths: Vec<PathBuf>, titles: Vec<Option<String>> },
    Merge { theirs: PathBuf, base: PathBuf, mine: PathBuf, out: PathBuf, titles: Vec<Option<String>> },
}

/// One literal with \n escapes (not a multi-line literal) so the i18n key matches; translate with tr() where shown
pub const USAGE: &str = crate::i18n::n_("比對 / 合併的命令列：\n  bigedit --diff A B [C] [--title1 名稱] [--title2 名稱] [--title3 名稱]\n  bigedit A B [C]                               （只給 2 或 3 個路徑也是比對）\n  bigedit -u -L 標題1 -L 標題2 A B                （svn --diff-cmd）\n  bigedit --merge THEIRS BASE MINE -o MERGED [--title1..3 名稱]\n  bigedit --svn-merge BASE THEIRS MINE MERGED WCPATH（svn merge-tool-cmd，也可省略 --svn-merge）");

/// Compare / merge command, or None when the arguments are for another mode. args excludes the program name
pub fn parse(args: &[String]) -> Option<Result<Cmd, String>> {
    let first = args.first()?.as_str();
    let svn_diff = args.iter().any(|a| a == "-L");
    let svn_merge = first == "--svn-merge" || (args.len() == 5 && args.iter().all(|a| !a.starts_with('-')));
    if svn_merge {
        return Some(parse_svn_merge(if first == "--svn-merge" { &args[1..] } else { args }));
    }
    if first == "--diff" || first == "--merge" || svn_diff {
        return Some(parse_options(args, svn_diff));
    }
    // Bare paths (e.g. TortoiseSVN with no parameters configured passes "%base %mine"): 2 or 3 compare, more is an error
    if args.len() >= 2 && args.iter().all(|a| !a.starts_with('-')) {
        if args.len() > 3 {
            return Some(Err(trf!("收到 {v1} 個路徑：比對需要 2 或 3 個，合併請加 --merge", v1 = args.len())));
        }
        let paths = args.iter().map(PathBuf::from).collect();
        return Some(Ok(Cmd::Compare { paths, titles: vec![None; args.len()] }));
    }
    None
}

/// svn merge-tool-cmd: BASE THEIRS MINE MERGED WCPATH
fn parse_svn_merge(a: &[String]) -> Result<Cmd, String> {
    let [base, theirs, mine, out, wc] = a else {
        return Err(trf!("--svn-merge 需要 5 個路徑（BASE THEIRS MINE MERGED WCPATH），收到 {v1} 個", v1 = a.len()));
    };
    let name = Path::new(wc).file_name().map_or_else(|| wc.clone(), |n| n.to_string_lossy().into_owned());
    let titles = ["theirs", tr("合併結果"), "mine"].iter().map(|t| Some(trf!("{name}（{t}）", name = name, t = t))).collect();
    let p = PathBuf::from;
    Ok(Cmd::Merge { theirs: p(theirs), base: p(base), mine: p(mine), out: p(out), titles })
}

/// --diff / --merge / svn diff format: options anywhere, the rest are paths
fn parse_options(args: &[String], svn: bool) -> Result<Cmd, String> {
    let merge = args[0] == "--merge";
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut titles: Vec<Option<String>> = vec![None; 3];
    let mut labels = 0;
    let mut out = None;
    let mut it = args.iter().skip(usize::from(args[0] == "--diff" || merge));
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| trf!("{a} 後面缺少值", a = a));
        match a.as_str() {
            "--title1" | "--title2" | "--title3" => {
                let i = (a.as_bytes()[7] - b'1') as usize;
                titles[i] = Some(label(&value()?));
            }
            "-L" => {
                let v = value()?;
                if labels < 3 {
                    titles[labels] = Some(label(&v));
                    labels += 1;
                }
            }
            "-o" if merge => out = Some(PathBuf::from(value()?)),
            // svn passes diff options (-u, -b, -w, --ignore-eol-style, ...): not used
            _ if svn && a.starts_with('-') && a.len() > 1 => {}
            _ if a.starts_with("--") => return Err(trf!("不明的參數：{a}", a = a)),
            _ => paths.push(PathBuf::from(a)),
        }
    }
    if merge {
        let Some(out) = out else { return Err(tr("--merge 需要 -o 指定合併結果的檔案").into()) };
        let Ok([theirs, base, mine]) = <[PathBuf; 3]>::try_from(paths) else {
            return Err(tr("--merge 需要 3 個檔案：THEIRS BASE MINE").into());
        };
        return Ok(Cmd::Merge { theirs, base, mine, out, titles });
    }
    if !(2..=3).contains(&paths.len()) {
        return Err(trf!("--diff 需要 2 或 3 個檔案，收到 {v1} 個", v1 = paths.len()));
    }
    titles.truncate(paths.len());
    Ok(Cmd::Compare { paths, titles })
}

/// svn labels look like "file.c\t(revision 12)"
fn label(s: &str) -> String {
    s.replace('\t', "  ").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    fn some(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    #[test]
    fn not_compare() {
        assert_eq!(parse(&args(&["file.txt"])), None);
        assert_eq!(parse(&args(&["--gen", "a", "10"])), None);
        assert_eq!(parse(&[]), None);
    }

    #[test]
    fn diff_with_titles() {
        let c = parse(&args(&["--diff", "a", "b", "--title1", "Base", "--title2", "Mine"])).unwrap().unwrap();
        assert_eq!(c, Cmd::Compare { paths: vec!["a".into(), "b".into()], titles: vec![some("Base"), some("Mine")] });
        let c = parse(&args(&["--diff", "a", "b", "c"])).unwrap().unwrap();
        assert_eq!(c, Cmd::Compare { paths: vec!["a".into(), "b".into(), "c".into()], titles: vec![None; 3] });
    }

    #[test]
    fn bare_paths_compare() {
        let c = parse(&args(&["a", "b"])).unwrap().unwrap();
        assert_eq!(c, Cmd::Compare { paths: vec!["a".into(), "b".into()], titles: vec![None; 2] });
        assert!(matches!(parse(&args(&["a", "b", "c"])), Some(Ok(Cmd::Compare { .. }))));
        assert!(parse(&args(&["a", "b", "c", "d"])).unwrap().is_err());
    }

    #[test]
    fn svn_diff_cmd() {
        let c = parse(&args(&["-u", "-L", "x.c\t(revision 3)", "-L", "x.c\t(working copy)", "/tmp/x.c.r3", "x.c"])).unwrap().unwrap();
        assert_eq!(
            c,
            Cmd::Compare { paths: vec!["/tmp/x.c.r3".into(), "x.c".into()], titles: vec![some("x.c  (revision 3)"), some("x.c  (working copy)")] }
        );
        // Diff extensions instead of -u
        let c = parse(&args(&["--diff", "-b", "--ignore-eol-style", "-L", "l", "-L", "r", "a", "b"])).unwrap().unwrap();
        assert!(matches!(c, Cmd::Compare { ref paths, .. } if paths.len() == 2));
    }

    #[test]
    fn merge_with_titles() {
        let c = parse(&args(&["--merge", "t", "b", "m", "-o", "out", "--title2", "Base"])).unwrap().unwrap();
        assert_eq!(
            c,
            Cmd::Merge { theirs: "t".into(), base: "b".into(), mine: "m".into(), out: "out".into(), titles: vec![None, some("Base"), None] }
        );
    }

    #[test]
    fn svn_merge_tool() {
        let expect = Cmd::Merge {
            theirs: "t".into(),
            base: "b".into(),
            mine: "m".into(),
            out: "o".into(),
            titles: vec![some("x.c（theirs）"), some("x.c（合併結果）"), some("x.c（mine）")],
        };
        assert_eq!(parse(&args(&["--svn-merge", "b", "t", "m", "o", "src/x.c"])).unwrap().unwrap(), expect);
        assert_eq!(parse(&args(&["b", "t", "m", "o", "src/x.c"])).unwrap().unwrap(), expect);
    }

    #[test]
    fn errors() {
        let err = |s: &[&str]| parse(&args(s)).unwrap().unwrap_err();
        assert!(err(&["--diff", "a"]).contains("2 或 3"));
        assert!(err(&["--diff", "a", "b", "--title1"]).contains("缺少值"));
        assert!(err(&["--diff", "a", "b", "--bogus"]).contains("不明的參數"));
        assert!(err(&["--merge", "t", "b", "m"]).contains("-o"));
        assert!(err(&["--merge", "t", "b", "-o", "x"]).contains("3 個檔案"));
        assert!(err(&["--svn-merge", "a", "b"]).contains("5 個路徑"));
    }
}
