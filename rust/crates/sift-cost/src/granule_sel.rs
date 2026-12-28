//! Per-granule snapshot-qualified selection composition (`src/agg/hybrid/sel.{h,c}`).

pub const SIFT_GSEL_SPARSE_MAX: usize = 64;

#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
#[repr(u32)]
pub enum GranuleSelKind {
    #[default]
    Empty = 0,
    All = 1,
    SparseSelected = 2,
    SparseExcluded = 3,
    DenseMixed = 4,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct GranuleSel {
    pub kind: GranuleSelKind,
    pub nrows: u32,
    pub nselected: u32,
    pub nexcluded: u32,
    pub snapshot_exact: bool,
    pub scope_covered: bool,
    pub pred_covered: bool,
    pub text_covered: bool,
    pub derived_covered: bool,
    pub offsets: [u16; SIFT_GSEL_SPARSE_MAX],
}

impl Default for GranuleSel {
    fn default() -> Self {
        Self {
            kind: GranuleSelKind::Empty,
            nrows: 0,
            nselected: 0,
            nexcluded: 0,
            snapshot_exact: false,
            scope_covered: false,
            pred_covered: false,
            text_covered: false,
            derived_covered: false,
            offsets: [0u16; SIFT_GSEL_SPARSE_MAX],
        }
    }
}

#[inline]
fn tail_mask(nrows: u32, word: usize) -> u64 {
    let rem = nrows - (word as u32) * 64;
    if rem >= 64 {
        u64::MAX
    } else {
        (1u64 << rem) - 1
    }
}

#[inline]
fn collect_offsets(dst: &mut [u16], word_idx: usize, mut bits: u64) -> usize {
    let mut n = 0usize;
    let base = (word_idx as u32) * 64;
    while bits != 0 && n < dst.len() {
        dst[n] = (base + bits.trailing_zeros()) as u16;
        n += 1;
        bits &= bits - 1;
    }
    n
}

#[derive(Debug)]
pub struct GranuleSelComposeArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub nrows: u32,
    pub live: Option<&'a0 [u64]>,
    pub maybe: Option<&'a1 [u64]>,
    pub scope_mask: Option<&'a2 [u64]>,
    pub text_mask: Option<&'a3 [u64]>,
    pub snapshot_exact: bool,
    pub derived_ok: bool,
    pub out_live: Option<&'a4 mut [u64]>,
}
/// Composes a granule's live, scope, text, and maybe bitmaps into a [`GranuleSel`].
pub fn granule_sel_compose(
    GranuleSelComposeArgs {
        nrows,
        live,
        maybe,
        scope_mask,
        text_mask,
        snapshot_exact,
        derived_ok,
        mut out_live,
    }: GranuleSelComposeArgs<'_, '_, '_, '_, '_>,
) -> GranuleSel {
    let mut out = GranuleSel {
        nrows,
        snapshot_exact,
        ..GranuleSel::default()
    };
    if nrows == 0 {
        out.kind = GranuleSelKind::Empty;
        out.scope_covered = true;
        out.pred_covered = true;
        out.text_covered = true;
        return out;
    }

    let words = (nrows as usize).div_ceil(64);
    let sparse_cap = (SIFT_GSEL_SPARSE_MAX as u32).min((nrows / 8).max(1));
    let mut nselected = 0u32;
    let mut nscope = 0u32;
    let mut ntext = 0u32;
    let mut has_maybe = false;

    for w in 0..words {
        let valid = tail_mask(nrows, w);
        let lv = live.map_or(valid, |s| s[w]) & valid;
        let sc = scope_mask.map_or(valid, |s| s[w]) & valid;
        let tx = text_mask.map_or(valid, |s| s[w]) & valid;
        let eff = lv & sc & tx;
        if let Some(ref mut dst) = out_live {
            dst[w] = eff;
        }
        nselected += eff.count_ones();
        nscope += sc.count_ones();
        ntext += tx.count_ones();
        if let Some(mb) = maybe
            && (mb[w] & eff) != 0
        {
            has_maybe = true;
        }
    }

    out.nselected = nselected;
    out.nexcluded = nrows - nselected;
    out.scope_covered = scope_mask.is_none() || nscope == nrows;
    out.pred_covered = !has_maybe;
    out.text_covered = text_mask.is_none() || ntext == nrows;

    if nselected == 0 {
        out.kind = GranuleSelKind::Empty;
        return out;
    }
    if nselected == nrows
        && snapshot_exact
        && out.pred_covered
        && out.scope_covered
        && out.text_covered
    {
        out.kind = GranuleSelKind::All;
        out.derived_covered = derived_ok;
        return out;
    }
    let collect_sparse = |out: &mut GranuleSel, limit: usize, invert: bool| {
        let mut pos = 0usize;
        for w in 0..words {
            if pos >= limit {
                break;
            }
            let valid = tail_mask(nrows, w);
            let eff = match out_live.as_deref() {
                Some(dst) => dst[w],
                None => {
                    live.map_or(valid, |s| s[w])
                        & scope_mask.map_or(valid, |s| s[w])
                        & text_mask.map_or(valid, |s| s[w])
                        & valid
                }
            };
            let bits = if invert { (!eff) & valid } else { eff };
            pos += collect_offsets(&mut out.offsets[pos..limit], w, bits);
        }
    };
    if nselected <= sparse_cap {
        out.kind = GranuleSelKind::SparseSelected;
        collect_sparse(&mut out, nselected as usize, false);
        return out;
    }
    if out.nexcluded > 0 && out.nexcluded <= sparse_cap {
        let limit = out.nexcluded as usize;
        out.kind = GranuleSelKind::SparseExcluded;
        collect_sparse(&mut out, limit, true);
        return out;
    }
    out.kind = GranuleSelKind::DenseMixed;
    out
}
