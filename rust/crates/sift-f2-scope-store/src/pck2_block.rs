//! Pure-Rust decoded pair-checkpoint v2 block lookup and key-member scanning (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

pub const PCK2_DECODED_CACHE_MAX: usize = 16 * 1024 * 1024;
pub const PCK2_DIR_CACHE_MAX: u64 = 16 * 1024 * 1024;
pub const PCK2_KEY_INDEX_CACHE_MAX: usize = 4 * 1024 * 1024;
pub const PCK2_KEY_INDEX_MAX_ENTRIES: usize = 64;
pub const PCK2_KEY_INDEX_MAX_SCAN_MEMBERS: u64 = 2_000_000;
pub const PCK2_KEY_PROBE_TRACK_SLOTS: usize = 16;

#[derive(Copy, Clone, Debug, Default)]
pub struct KeyProbeTrack {
    pub key: i64,
    pub calls: u16,
    pub probed: u32,
}

#[derive(Debug)]
pub struct DecodedPck2Block {
    pub members: Box<[i64]>,
    pub keys: Box<[i64]>,
    pub offs: Box<[u32]>,
}

impl DecodedPck2Block {
    #[inline]
    pub fn keys_at(&self, idx: usize) -> &[i64] {
        if self.offs.is_empty() {
            &self.keys[idx..idx + 1]
        } else {
            let s = self.offs[idx] as usize;
            let e = self.offs[idx + 1] as usize;
            &self.keys[s..e]
        }
    }

    #[inline]
    pub fn byte_size(&self) -> usize {
        self.members.len() * size_of::<i64>()
            + self.keys.len() * size_of::<i64>()
            + self.offs.len() * size_of::<u32>()
    }

    pub fn collect_key_members(&self, key: i64, out: &mut Vec<i64>) {
        if self.offs.is_empty() {
            for (&m, &k) in self.members.iter().zip(self.keys.iter()) {
                if k == key {
                    out.push(m);
                }
            }
        } else {
            for (i, &m) in self.members.iter().enumerate() {
                let ks = self.keys_at(i);
                let hit = if ks.len() == 1 {
                    ks[0] == key
                } else {
                    ks.binary_search(&key).is_ok()
                };
                if hit {
                    out.push(m);
                }
            }
        }
    }

    #[inline]
    fn bsearch_range(
        ms: &[i64],
        lo: usize,
        hi: usize,
        member: i64,
        hint: &mut usize,
    ) -> Option<usize> {
        match ms[lo..hi].binary_search(&member) {
            Ok(off) => {
                let pos = lo + off;
                *hint = pos;
                Some(pos)
            }
            Err(off) => {
                *hint = lo + off;
                None
            }
        }
    }

    pub fn find_member(&self, member: i64, hint_idx: &mut usize) -> Option<usize> {
        let ms = &self.members;
        let len = ms.len();
        if len == 0 {
            return None;
        }
        let h = *hint_idx;
        if h < len {
            let cur = ms[h];
            if cur == member {
                return Some(h);
            }
            if cur < member {
                let next = h + 1;
                if next >= len || member > ms[len - 1] {
                    *hint_idx = len;
                    return None;
                }
                let nv = ms[next];
                if nv == member {
                    *hint_idx = next;
                    return Some(next);
                }
                if nv > member {
                    return None;
                }
                let mut lo = next + 1;
                let mut step = 1usize;
                while lo + step < len && ms[lo + step] < member {
                    lo += step;
                    step <<= 1;
                }
                return Self::bsearch_range(ms, lo, (lo + step + 1).min(len), member, hint_idx);
            }
            if member < ms[0] {
                *hint_idx = 0;
                return None;
            }
            return Self::bsearch_range(ms, 0, h, member, hint_idx);
        }
        if member < ms[0] {
            *hint_idx = 0;
            return None;
        }
        if member > ms[len - 1] {
            *hint_idx = len;
            return None;
        }
        Self::bsearch_range(ms, 0, len, member, hint_idx)
    }
}
