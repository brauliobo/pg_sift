//! Safe Rust JSONB path resolution, dynamic-JSONB pruning, and scan-planning
//! helpers (`src/col/f2/store/{jsonb_member.c, scan_filter.c, scan_views.c, scan.c}`).

use crate::prune::{SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN};
use crate::store_state::FNV1A_PRIME;

pub use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
};

pub use sift_abi::col::{SIFT_COLT_BOOL, SIFT_COLT_INT2, SIFT_COLT_INT8};

use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_UNSURE};

/// Schema column descriptor for JSONB path leaf resolution (`jsonb_member.c`).
#[derive(Copy, Clone, Debug)]
pub struct JpathColMeta<'a> {
    pub attno: i32,
    pub parent: i32,
    pub lane: u8,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub name: &'a str,
    pub path: &'a str,
}

pub fn is_float_leaf(store: u8) -> bool {
    store == SIFT_COLS_F4 || store == SIFT_COLS_F8
}

pub fn is_value_leaf(store: u8, col_type: u8) -> bool {
    is_float_leaf(store)
        || (store == SIFT_COLS_INT
            && ((SIFT_COLT_INT2..=SIFT_COLT_INT8).contains(&col_type)
                || col_type == SIFT_COLT_BOOL))
}

/// Builds `name.k1.k2` path text; returns `None` if any key contains `.[]*#`.
pub fn format_jsonb_path_text(name: &str, keys: &[&str]) -> Option<String> {
    let mut out = String::from(name);
    for &k in keys {
        if k.bytes()
            .any(|b| matches!(b, b'.' | b'[' | b']' | b'*' | b'#'))
        {
            return None;
        }
        out.push('.');
        out.push_str(k);
    }
    Some(out)
}

/// Resolves `leaf_at` (`jsonb_member.c`) on `cols[first..]` matching `att`.
pub fn find_jsonb_leaf_at(
    cols: &[JpathColMeta<'_>],
    first: Option<usize>,
    att: i32,
    keys: &[&str],
    suffix: &str,
    scalar: bool,
) -> Option<usize> {
    let f = first?;
    let root_name = cols.get(f)?.name;
    if root_name.is_empty() {
        return None;
    }
    let text = format_jsonb_path_text(root_name, keys)?;
    let full = if suffix.is_empty() {
        text
    } else {
        format!("{text}{suffix}")
    };
    for (c, d) in cols.iter().enumerate().skip(f) {
        if d.attno != att {
            break;
        }
        if d.path == full
            && d.lane == 0
            && (!scalar || (d.kind == SIFT_COLK_SCALAR && d.parent < 0))
        {
            return Some(c);
        }
    }
    None
}

/// Resolves `map_value_leaf` (`jsonb_member.c`): value leaf of map `doc.a.*` for `doc->'a'->'k'`.
pub fn find_jsonb_map_value_leaf(
    cols: &[JpathColMeta<'_>],
    first: Option<usize>,
    att: i32,
    keys: &[&str],
) -> Option<usize> {
    if keys.is_empty() {
        return None;
    }
    let group = find_jsonb_leaf_at(cols, first, att, &keys[..keys.len() - 1], ".*", false)?;
    let mut key_col = None;
    let mut val_col = None;
    for (c, d) in cols.iter().enumerate().skip(group + 1) {
        if d.parent == group as i32 {
            if d.path.contains("#key") {
                key_col = Some(c);
            } else {
                val_col = Some(c);
            }
        }
    }
    let k = key_col?;
    let v = val_col?;
    if cols[k].store == SIFT_COLS_STR
        && (is_value_leaf(cols[v].store, cols[v].col_type) || cols[v].store == SIFT_COLS_STR)
    {
        Some(v)
    } else {
        None
    }
}

/// Checks `sift_f2_path_tag_exact`: tag == 0 or tag == SIFT_COLTAG_JNULL (or tag == 0 when strict).
pub fn col_tags_all_exact(tags: &[u8], strict: bool) -> bool {
    if strict {
        tags.iter().all(|&t| t == 0)
    } else {
        tags.iter().all(|&t| t == 0 || t == SIFT_COLTAG_JNULL)
    }
}

/// Checks `col_float8_bounded` (`jsonb_member.c`).
pub fn col_float8_all_bounded(
    vals: &[f64],
    isnull: Option<&[bool]>,
    tags: Option<&[u8]>,
    limit: f64,
) -> bool {
    for (r, &v) in vals.iter().enumerate() {
        if let Some(ts) = tags
            && ts.get(r).copied().unwrap_or(0) != 0
        {
            return false;
        }
        if let Some(ns) = isnull
            && ns.get(r).copied().unwrap_or(false)
        {
            continue;
        }
        if v.is_nan() || !(v >= -limit && v <= limit) {
            return false;
        }
    }
    true
}

/// Checks `float8_zones_bounded` for one column's zone array (`(flags, fmin, fmax, nnull, gran_nrows)`).
pub fn float8_col_zones_bounded(
    zones: &[(u32, f64, f64, u32, u32)],
    scalar: bool,
    limit: f64,
) -> bool {
    for &(flags, fmin, fmax, nnull, gran_nrows) in zones {
        if (flags & SIFT_ZONE_HAS_NAN) != 0 {
            return false;
        }
        let ok = if (flags & SIFT_ZONE_FLOAT) != 0 {
            fmin >= -limit && fmax <= limit
        } else {
            !scalar || nnull == gran_nrows
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Folds FNV-1a tail hash over `(u64)` words (`plan_unhydrated_tail_hash` / `jpath_make_key`).
pub fn jpath_hash_words(mut h: u64, words: &[u64]) -> u64 {
    for &w in words {
        h = h.wrapping_mul(FNV1A_PRIME) ^ w;
    }
    h
}

/// Computes `sift_cd_att_bit(attno)` bloom mask across a list of attnums.
pub fn cd_att_bloom(attnos: &[i16]) -> u64 {
    let mut bloom = 0u64;
    for &att in attnos {
        bloom |= 1u64 << ((att as u32) & 63);
    }
    bloom
}

// ---------------------------------------------------------------------------
// Scan filter, view planning & granule ordering (`scan_filter.c`, `scan_views.c`, `scan.c`)
// ---------------------------------------------------------------------------

/// Checks whether dynamic-JSONB granules align 1:1 with part granules (`dyn_granules_aligned`).
pub fn dyn_granules_aligned_check(
    part_ng: u32,
    part_nrows: u64,
    dyn_ng: u32,
    dyn_nrows: u64,
    gdir_nrows: &[u32],
) -> bool {
    if dyn_ng == 0
        || dyn_ng != part_ng
        || dyn_nrows != part_nrows
        || gdir_nrows.len() < dyn_ng as usize
    {
        return false;
    }
    if dyn_ng == 1 {
        return true;
    }
    let g0 = u64::from(gdir_nrows[0]);
    if g0 == 0
        || u64::from(dyn_ng - 1).saturating_mul(g0) >= dyn_nrows
        || u64::from(dyn_ng).saturating_mul(g0) < dyn_nrows
    {
        return false;
    }
    for &nr in &gdir_nrows[1..(dyn_ng as usize - 1)] {
        if u64::from(nr) != g0 {
            return false;
        }
    }
    u64::from(gdir_nrows[dyn_ng as usize - 1]) <= g0
}

/// Checks `sift_store_pred_likely_selective`: whether any predicate op is selective.
pub fn pred_ops_likely_selective(has_out_only: bool, ops: &[i32]) -> bool {
    if !has_out_only || ops.is_empty() {
        return false;
    }
    // SIFT_COLOP_EQ=1, IN=7, PREFIX=11, CONTAINS=12, SUFFIX=14, ICONTAINS=15
    ops.iter()
        .any(|&op| matches!(op, 1 | 7 | 11 | 12 | 14 | 15))
}

/// Builds a physical column bitmap from logical `want`, `phys_col`, and `parent`
/// (`build_phys_bitmap` in `scan_views.c`). Returns `(phys_want, nset)`.
pub fn build_phys_col_bitmap(
    logical_want: &[bool],
    phys_col: Option<&[i16]>,
    parents: &[i16],
    pncols: usize,
) -> (Vec<bool>, usize) {
    let mut pw = vec![false; pncols.max(1)];
    let mut cnt = 0usize;
    let map_p = |l: usize| -> i32 {
        match phys_col {
            Some(m) => i32::from(m[l]),
            None => l as i32,
        }
    };
    for (leaf, &w) in logical_want.iter().enumerate() {
        if !w {
            continue;
        }
        let p = map_p(leaf);
        if p >= 0 && (p as usize) < pncols && !pw[p as usize] {
            pw[p as usize] = true;
            cnt += 1;
        }
        let par = parents.get(leaf).copied().unwrap_or(-1);
        if par >= 0 {
            let pp = map_p(par as usize);
            if pp >= 0 && (pp as usize) < pncols && !pw[pp as usize] {
                pw[pp as usize] = true;
                cnt += 1;
            }
        }
    }
    (pw, cnt)
}

/// Plans chunk indices to ensure loaded (`sift_store_ensure_want_chunks` in `scan_views.c`).
pub fn plan_ensure_want_chunks_into(
    want: Option<&[bool]>,
    loaded: &[bool],
    phys_col: Option<&[i16]>,
    parents: &[i16],
    need_tids: bool,
    tid_chunk_idx: i32,
    out: &mut [i32],
) -> usize {
    let mut n = 0usize;
    let mut push = |v: i32| {
        if n < out.len() {
            out[n] = v;
            n += 1;
        }
    };
    if need_tids {
        push(tid_chunk_idx);
    }
    let Some(w) = want else {
        return n;
    };
    let map_p = |l: usize| -> i32 {
        match phys_col {
            Some(m) => i32::from(m[l]),
            None => l as i32,
        }
    };
    for (leaf, &needed) in w.iter().enumerate() {
        if !needed || loaded.get(leaf).copied().unwrap_or(false) {
            continue;
        }
        let p = map_p(leaf);
        if p >= 0 {
            push(p + 1);
        }
        let par = parents.get(leaf).copied().unwrap_or(-1);
        if par >= 0 {
            let pp = map_p(par as usize);
            if pp >= 0 {
                push(pp + 1);
            }
        }
    }
    n
}

pub fn plan_ensure_want_chunks(
    want: Option<&[bool]>,
    loaded: &[bool],
    phys_col: Option<&[i16]>,
    parents: &[i16],
    need_tids: bool,
    tid_chunk_idx: i32,
) -> Vec<i32> {
    let cap = want.map_or(1, |w| w.len() * 2 + 1);
    let mut chunks = vec![0i32; cap];
    let n = plan_ensure_want_chunks_into(
        want,
        loaded,
        phys_col,
        parents,
        need_tids,
        tid_chunk_idx,
        &mut chunks,
    );
    chunks.truncate(n);
    chunks
}

/// Checks whether any live row in `live_mask` has `(isnull[r] && tag[r] == SIFT_COLTAG_UNSURE)`
/// across active check columns (`sift_store_scan_refuse_unsure` in `scan_views.c`).
pub fn has_unsure_live_row(nrows: usize, live_mask: &[u64], cols: &[(&[bool], &[u8])]) -> bool {
    if cols.is_empty() {
        return false;
    }
    let nwords = nrows.div_ceil(64).min(live_mask.len());
    for (w, &word) in live_mask.iter().enumerate().take(nwords) {
        let mut bits = word;
        while bits != 0 {
            let r = w * 64 + (bits.trailing_zeros() as usize);
            bits &= bits - 1;
            if r >= nrows {
                break;
            }
            for &(isnull, tags) in cols {
                if isnull[r] && tags[r] == SIFT_COLTAG_UNSURE {
                    return true;
                }
            }
        }
    }
    false
}

/// Orders granules across `spans` by ascending bound rank (`part_order_granules` in `scan.c`).
/// Returns `(ordered_granules, best_rank)`.
pub fn order_granules_by_bound(
    spans: &[(u32, u32)],
    ranks_of: impl Fn(u32) -> i64,
) -> (Vec<u32>, i64) {
    let mut pairs: Vec<(i64, u32)> = Vec::new();
    for &(lo, hi) in spans {
        for g in lo..hi {
            pairs.push((ranks_of(g), g));
        }
    }
    pairs.sort_unstable();
    let best = pairs.first().map_or(i64::MAX, |&(r, _)| r);
    let order = pairs.into_iter().map(|(_, g)| g).collect();
    (order, best)
}
