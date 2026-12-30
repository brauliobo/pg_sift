//! Per-part / per-granule column-delta fold index, window sizing, granule digest
//! accumulation, and placement sorting (`src/table/f2/col_delta/fold_idx.c`,
//! `fold_place.c`, `pg_bridge.c`, `maint_pg.c`).

pub const FOLD_WIN_MAX_PATCHES: u32 = 2048;
pub const FOLD_GRAN_TRACK_MAX: usize = 65_536;

#[inline]
pub const fn cd_part_bit(part_gen: u64) -> u64 {
    1u64 << (part_gen.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58)
}

#[derive(Copy, Clone, Debug)]
struct FoldPageInfo {
    part_gen_bloom: u64,
    glo: u32,
    ghi: u32,
}

/// Outcome of probing a cached fold window.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FoldWinProbe {
    /// Window miss: caller must build `[granule_id, win_hi)`.
    Miss { win_hi: u32 },
    /// Window hit: caller uses cached map pointer (if non-null).
    Hit,
    /// Out of range or proven empty window: caller returns NULL immediately.
    Empty,
}

/// Pure safe backing state for `SiftColDeltaFoldIdx`.
#[derive(Clone, Debug)]
pub struct FoldIdxState {
    gens: Vec<u64>,
    has_part: Vec<bool>,
    ngranules: Vec<u32>,
    gcount: Vec<Vec<u32>>,
    pages: Vec<FoldPageInfo>,
    fold_bits: Vec<u64>,
    pub has_win: bool,
    pub win_tid_only: bool,
    pub win_gen: i32,
    pub win_lo: u32,
    pub win_hi: u32,
}

impl FoldIdxState {
    pub fn new(gens: &[u64], npages: usize) -> Self {
        let ng = gens.len().max(1);
        let np = npages.max(1);
        Self {
            gens: gens.to_vec(),
            has_part: vec![false; ng],
            ngranules: vec![0u32; ng],
            gcount: (0..ng).map(|_| Vec::new()).collect(),
            pages: vec![
                FoldPageInfo {
                    part_gen_bloom: 0,
                    glo: u32::MAX,
                    ghi: 0,
                };
                np
            ],
            fold_bits: Vec::new(),
            has_win: false,
            win_tid_only: false,
            win_gen: 0,
            win_lo: 0,
            win_hi: 0,
        }
    }

    pub fn add(
        &mut self,
        gen_idx: usize,
        page: usize,
        seq: u32,
        part_gen: u64,
        granule_id: u32,
        ncols: u8,
    ) {
        if gen_idx < self.has_part.len() {
            self.has_part[gen_idx] = true;
            self.ngranules[gen_idx] = self.ngranules[gen_idx].max(granule_id.saturating_add(1));
            if (granule_id as usize) < FOLD_GRAN_TRACK_MAX {
                let gc = &mut self.gcount[gen_idx];
                if (granule_id as usize) >= gc.len() {
                    let mut ncap = gc.len().max(16);
                    while ncap <= granule_id as usize {
                        ncap = (ncap * 2).min(FOLD_GRAN_TRACK_MAX);
                    }
                    gc.resize(ncap, 0);
                }
                gc[granule_id as usize] += u32::from(ncols);
            }
        }
        let word = (seq >> 6) as usize;
        if word >= self.fold_bits.len() {
            let mut ncap = self.fold_bits.len().max(32);
            while ncap <= word {
                ncap *= 2;
            }
            self.fold_bits.resize(ncap, 0);
        }
        self.fold_bits[word] |= 1u64 << (seq & 63);
        if page < self.pages.len() {
            self.pages[page].part_gen_bloom |= cd_part_bit(part_gen);
            self.pages[page].glo = self.pages[page].glo.min(granule_id);
            self.pages[page].ghi = self.pages[page].ghi.max(granule_id);
        }
    }

    #[inline]
    pub fn has_part(&self, gen_idx: usize) -> bool {
        self.has_part.get(gen_idx).copied().unwrap_or(false)
    }

    #[inline]
    pub fn ngranules(&self, gen_idx: usize) -> u32 {
        self.ngranules.get(gen_idx).copied().unwrap_or(0)
    }

    #[inline]
    pub fn npages(&self) -> usize {
        self.pages.len()
    }

    #[inline]
    pub fn part_gen(&self, gen_idx: usize) -> u64 {
        self.gens.get(gen_idx).copied().unwrap_or(0)
    }

    #[inline]
    pub fn granule_patches(&self, gen_idx: usize, granule_id: u32) -> u32 {
        self.gcount
            .get(gen_idx)
            .and_then(|gc| gc.get(granule_id as usize))
            .copied()
            .unwrap_or(0)
    }

    pub fn win_probe(
        &mut self,
        gen_idx: i32,
        granule_id: u32,
        tid_remap_only: bool,
        win_map_is_null: bool,
    ) -> FoldWinProbe {
        let Ok(g) = usize::try_from(gen_idx) else {
            return FoldWinProbe::Empty;
        };
        let ngran = self.ngranules.get(g).copied().unwrap_or(0);
        if granule_id >= ngran {
            return FoldWinProbe::Empty;
        }
        if self.has_win
            && self.win_gen == gen_idx
            && granule_id >= self.win_lo
            && granule_id < self.win_hi
            && (!self.win_tid_only || tid_remap_only)
        {
            return if win_map_is_null {
                FoldWinProbe::Empty
            } else {
                FoldWinProbe::Hit
            };
        }
        let mut win_hi = granule_id + 1;
        let gc = &self.gcount[g];
        if (granule_id as usize) < gc.len() {
            let mut patches = gc[granule_id as usize];
            let hi_cap = ngran.min(gc.len() as u32);
            for &gcnt in &gc[win_hi as usize..hi_cap as usize] {
                if patches + gcnt > FOLD_WIN_MAX_PATCHES {
                    break;
                }
                patches += gcnt;
                win_hi += 1;
            }
            if patches == 0 {
                self.has_win = true;
                self.win_gen = gen_idx;
                self.win_lo = granule_id;
                self.win_hi = win_hi;
                self.win_tid_only = tid_remap_only;
                return FoldWinProbe::Empty;
            }
        }
        FoldWinProbe::Miss { win_hi }
    }

    pub fn win_set(&mut self, has_win: bool, gen_idx: i32, lo: u32, hi: u32, tid_only: bool) {
        self.has_win = has_win;
        self.win_gen = gen_idx;
        self.win_lo = lo;
        self.win_hi = hi;
        self.win_tid_only = tid_only;
    }

    pub fn page_hits(&self, gen_idx: usize, page_idx: usize, granule_lo: u32, win_hi: u32) -> bool {
        let (Some(&part_gen), Some(pi)) = (self.gens.get(gen_idx), self.pages.get(page_idx)) else {
            return false;
        };
        (pi.part_gen_bloom & cd_part_bit(part_gen)) != 0 && pi.ghi >= granule_lo && pi.glo < win_hi
    }

    #[inline]
    pub fn bit_test(&self, seq: u32) -> bool {
        let word = (seq >> 6) as usize;
        self.fold_bits
            .get(word)
            .is_some_and(|&w| (w & (1u64 << (seq & 63))) != 0)
    }
}

/// Finalizes per-column granule digests by XOR-ing finished `(hash_lo, hash_hi)`
/// pairs and sorting columns by ascending `attnum`.
/// Ensures `(h0, h1)` is never `(0, 0)` when `cols` is non-empty.
pub fn finalize_gran_col_digests<T>(
    cols: &mut [T],
    mut finish_one: impl FnMut(&mut T) -> (u64, u64),
    attnum_of: impl Fn(&T) -> i16,
) -> (u64, u64) {
    let mut h0 = 0u64;
    let mut h1 = 0u64;
    for col in cols.iter_mut() {
        let (lo, hi) = finish_one(col);
        h0 ^= lo;
        h1 ^= hi;
    }
    if h0 == 0 && h1 == 0 {
        h0 = 1;
    }
    if cols.len() > 1 {
        sift_host::sort::sort_unstable_by_key(&mut cols[..], |c| attnum_of(c));
    }
    (h0, h1)
}
