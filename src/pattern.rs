//! 搜尋用的關鍵字：大小寫需一致時直接用 memmem；不分大小寫時只比對 ASCII 英文字母（A–Z / a–z），
//! 做法是把資料分塊轉成小寫再用 memmem 找，速度穩定、不受字母出現頻率影響。
//! 中文等非 ASCII 位元組轉小寫時不會改變，所以 UTF-8 文字照常比對。

use memchr::memmem::{self, Finder};

/// 不分大小寫時每次轉小寫的區塊大小：從小區塊開始倍增，
/// 讓「找下一個」等常在附近就找到的情況不用多轉換一整塊
const MIN_BLOCK: usize = 4 << 10;
const MAX_BLOCK: usize = 256 << 10;

#[derive(Clone, Debug)]
pub struct Pattern {
    /// 不分大小寫時已轉成小寫
    bytes: Vec<u8>,
    icase: bool,
    finder: Finder<'static>,
}

impl Pattern {
    /// match_case = false 時不分大小寫（關鍵字沒有英文字母時等同大小寫需一致）
    pub fn new(bytes: &[u8], match_case: bool) -> Pattern {
        let icase = !match_case && bytes.iter().any(u8::is_ascii_alphabetic);
        let bytes = if icase { bytes.to_ascii_lowercase() } else { bytes.to_vec() };
        let finder = Finder::new(&bytes).into_owned();
        Pattern { bytes, icase, finder }
    }

    /// 大小寫需一致（十六進位搜尋、測試用）
    pub fn exact(bytes: &[u8]) -> Pattern {
        Pattern::new(bytes, true)
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// hay 內第一個符合處
    pub fn find(&self, hay: &[u8]) -> Option<usize> {
        if !self.icase {
            return self.finder.find(hay);
        }
        let mut r = None;
        self.blocks(hay, |low, base| {
            r = self.finder.find(low).map(|p| base + p);
            r.is_some()
        });
        r
    }

    /// hay 內最後一個符合處（允許重疊，例如在 "aaa" 找 "aa" 回傳 1）
    pub fn find_last(&self, hay: &[u8]) -> Option<usize> {
        let last_in = |d: &[u8]| {
            let mut last = None;
            let mut i = 0;
            while let Some(p) = self.finder.find(&d[i..]) {
                last = Some(i + p);
                i += p + 1;
            }
            last
        };
        if !self.icase {
            return last_in(hay);
        }
        // 區塊之間有重疊，同一處可能被找到兩次；取最大值即可
        let mut r = None;
        self.blocks(hay, |low, base| {
            if let Some(p) = last_in(low) {
                r = Some(base + p);
            }
            false
        });
        r
    }

    /// hay 內所有不重疊的符合處（標亮用，同 Notepad++）
    pub fn find_iter(&self, hay: &[u8]) -> Vec<usize> {
        if self.bytes.is_empty() {
            return Vec::new();
        }
        if self.icase {
            memmem::find_iter(&hay.to_ascii_lowercase(), &self.bytes).collect()
        } else {
            self.finder.find_iter(hay).collect()
        }
    }

    /// 把 hay 分塊轉成小寫後交給 f(小寫區塊, 區塊起點)，f 回傳 true 時停止。
    /// 相鄰區塊重疊 len-1 個位元組，跨區塊的符合處不會漏掉；
    /// 起點在 [base, base+block) 的符合處一定完整落在該區塊內。
    fn blocks(&self, hay: &[u8], mut f: impl FnMut(&[u8], usize) -> bool) {
        let keep = self.bytes.len().saturating_sub(1);
        let mut buf = Vec::with_capacity(MIN_BLOCK + keep);
        let (mut base, mut block) = (0, MIN_BLOCK);
        while base < hay.len() {
            let end = (base + block + keep).min(hay.len());
            buf.clear();
            buf.extend(hay[base..end].iter().map(u8::to_ascii_lowercase));
            if f(&buf, base) || end == hay.len() {
                return;
            }
            base += block;
            block = (block * 2).min(MAX_BLOCK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 暴力解：所有（可重疊的）不分大小寫符合處
    fn model(hay: &[u8], n: &[u8]) -> Vec<usize> {
        (0..hay.len()).filter(|&i| hay.len() - i >= n.len() && hay[i..i + n.len()].eq_ignore_ascii_case(n)).collect()
    }

    #[test]
    fn ignore_case_matches_model_across_blocks() {
        // 長度跨過多個區塊，符合處落在區塊邊界附近
        let mut hay = Vec::new();
        let mut s = 7u64;
        while hay.len() < MIN_BLOCK * 20 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            hay.extend_from_slice(match s % 5 {
                0 => &b"NeEdLe"[..],
                1 => "中文".as_bytes(),
                2 => b"needle",
                3 => b"NEE",
                _ => b"x",
            });
        }
        for n in [&b"needle"[..], b"NEEDLE", b"e", b"eN", "中文N".as_bytes()] {
            let p = Pattern::new(n, false);
            let all = model(&hay, n);
            assert_eq!(p.find(&hay), all.first().copied(), "{n:?}");
            assert_eq!(p.find_last(&hay), all.last().copied(), "{n:?}");
            for from in [1, MIN_BLOCK - 3, MIN_BLOCK * 3 + 1] {
                assert_eq!(p.find(&hay[from..]), all.iter().find(|&&i| i >= from).map(|i| i - from));
            }
        }
    }

    #[test]
    fn match_case_and_non_letters() {
        let p = Pattern::new(b"Key", true);
        assert_eq!(p.find(b"key KEY Key"), Some(8));
        let p = Pattern::new(b"Key", false);
        assert_eq!(p.find(b"xx kEY"), Some(3));
        assert_eq!(p.find_iter(b"KEY key"), vec![0, 4]);
        // 非 ASCII 不受影響：中文、Latin-1 位元組照原樣比對
        let p = Pattern::new("中文".as_bytes(), false);
        assert!(!p.icase);
        assert_eq!(p.find("測試中文".as_bytes()), Some(6));
        let p = Pattern::new(b"\xC4a", false);
        assert_eq!(p.find(b"\xE4A \xC4A"), Some(3));
        // 不重疊
        assert_eq!(Pattern::new(b"aA", false).find_iter(b"AAAA"), vec![0, 2]);
        assert_eq!(Pattern::new(b"aA", false).find_last(b"AAAA"), Some(2));
    }
}
