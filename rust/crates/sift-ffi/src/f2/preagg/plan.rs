//! Live C-ABI FFI exports replacing `src/col/f2/preagg/plan.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
pub use sift_abi::agg::SIFT_CELL_F8;
pub use sift_abi::agg::SIFT_CELL_INT;
pub use sift_abi::agg::SIFT_CELL_STR;
pub use sift_abi::col::SIFT_COLTAG_JNULL;
pub use sift_abi::format::SIFT_PDIM_DICT32;
pub use sift_abi::format::SIFT_PDIM_INT64;
pub use sift_abi::format::SIFT_PDIM_NULLFLAG;

use sift_f2_preagg::wire::{
    SIFT_PAG_DIST_BM_BITS, SIFT_PAG_DIST_LIST_MAX, SIFT_PAG_ENUM_SLOTS, SIFT_PCUBE_ELEM_ENUM,
    SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS,
    SIFT_PREAGG_MAX_SKETCHES,
};

use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;

use super::decl::{SiftPreaggDecl, sift_preagg_cube_declared, sift_preagg_decl_distinct};
use super::distinct::SiftDictEnc;
use super::elem::sift_pag_add_elem_cubes;
use super::elem_map::sift_pag_add_map_row_cubes;
use super::soa_pack::SiftPreaggSketchSpec;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_AUTO;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_BOOL;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_F4;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_NUM64;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_CHINT_DOC_PRESENT;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_CHINT_KEY_PRESENT;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_CHINT_LIST;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_CHINT_NUM128;

pub const SIFT_PREAGG_V2_MAX_DIST: usize = 4;
pub const SIFT_PAG_DECLARED_GROUPS: u32 = 4096;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PAG_MONTH_DAY_MAX;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_PAG_MONTH_DAY_MIN;

pub use crate::f2::preagg::common::SIFT_PDIM_MONTH;

pub use crate::f2::preagg::common::SIFT_PMEAS_F4;
pub use crate::f2::preagg::common::SIFT_PMEAS_F8;
pub use crate::f2::preagg::common::SIFT_PMEAS_INT64;
pub use crate::f2::preagg::common::SIFT_PMEAS_NUM64;

const PAG_BUCKET_DIST_MAX_CARD: u32 = 4096;
const PAG_SAMPLE_ROWS: usize = 16384;
const PAG_SPARSE_PERCENT: u32 = 2;

/// C-ABI mirror of `SiftColIn` (120 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColIn {
    pub kind: u32,
    pub pad0: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub hint: u8,
    pub key_leaf: bool,
    pub scale: u8,
    pub pad1: u8,
    pub group1: u16,
    pub pad2: u16,
    pub eoff: *const u32,
    pub pad3: [u8; 16],
    pub dcode: *const u32,
    pub pdict: *const c_void,
    pub astext: bool,
    pub pad4: [u8; 7],
    pub promo: *const c_void,
}

const _: () = assert!(size_of::<SiftColIn>() == 120);
const _: () = assert!(offset_of!(SiftColIn, i) == 8);
const _: () = assert!(offset_of!(SiftColIn, f) == 16);
const _: () = assert!(offset_of!(SiftColIn, isnull) == 40);
const _: () = assert!(offset_of!(SiftColIn, hint) == 56);
const _: () = assert!(offset_of!(SiftColIn, group1) == 60);
const _: () = assert!(offset_of!(SiftColIn, eoff) == 64);
const _: () = assert!(offset_of!(SiftColIn, dcode) == 88);
const _: () = assert!(offset_of!(SiftColIn, pdict) == 96);
const _: () = assert!(offset_of!(SiftColIn, astext) == 104);
const _: () = assert!(offset_of!(SiftColIn, promo) == 112);

/// C-ABI mirror of `SiftRows` (320 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRows {
    pub nrows: c_int,
    pub ncols: c_int,
    pub pad0: [u8; 24],
    pub cols: *const SiftColIn,
    pub pad1: [u8; 8],
    pub sort_cols: *const u16,
    pub pad2: [u8; 8],
    pub nsort: c_int,
    pub pad3: [u8; 28],
    pub preagg_decl: *const SiftPreaggDecl,
    pub pad4: [u8; 8],
    pub preagg_share: *mut SiftPreaggShare,
    pub map_key: *const bool,
    pub pad5: [u8; 4],
    pub time_cols: [c_int; 2],
    pub tail_pad: [u8; 180],
}

const _: () = assert!(size_of::<SiftRows>() == 320);
const _: () = assert!(offset_of!(SiftRows, cols) == 32);
const _: () = assert!(offset_of!(SiftRows, sort_cols) == 48);
const _: () = assert!(offset_of!(SiftRows, nsort) == 64);
const _: () = assert!(offset_of!(SiftRows, preagg_decl) == 96);
const _: () = assert!(offset_of!(SiftRows, preagg_share) == 112);
const _: () = assert!(offset_of!(SiftRows, map_key) == 120);
const _: () = assert!(offset_of!(SiftRows, time_cols) == 132);

/// C-ABI mirror of `SiftPreaggPlan` (13472 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggPlan {
    pub packed_distinct: bool,
    pub extrema_counts: bool,
    pub _pad_head: u16,
    pub ncubes: c_int,
    pub ncols: c_int,
    pub pad_mid: u32,
    pub exempt: u64,
    pub keep_rollups: u64,
    pub cube: [SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub sketches: [[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES],
}

const _: () = assert!(size_of::<SiftPreaggPlan>() == 13472);
const _: () = assert!(offset_of!(SiftPreaggPlan, ncubes) == 4);
const _: () = assert!(offset_of!(SiftPreaggPlan, ncols) == 8);
const _: () = assert!(offset_of!(SiftPreaggPlan, exempt) == 16);
const _: () = assert!(offset_of!(SiftPreaggPlan, cube) == 32);
const _: () = assert!(offset_of!(SiftPreaggPlan, sketches) == 7328);

/// C-ABI mirror of `SiftPreaggShare` (13544 bytes, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggShare {
    pub planned: bool,
    pub pad0: [u8; 7],
    pub plan: SiftPreaggPlan,
    pub tail_pad: [u8; 64],
}

const _: () = assert!(size_of::<SiftPreaggShare>() == 13544);
const _: () = assert!(offset_of!(SiftPreaggShare, plan) == 8);

#[derive(Copy, Clone, Default)]
struct ColInfo {
    numeric: bool,
    dist: bool,
    dkind: u8,
    mkind: u8,
    card: u32,
}

#[inline]
pub(crate) const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

#[inline]
pub(crate) fn pag_date_month(day: i32) -> i32 {
    let z = i64::from(day) + 10_957 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    ((y - 2000) * 12 + (m - 1)) as i32
}

#[inline]
fn listed(v: &[c_int], n: c_int, leaf: c_int) -> bool {
    let len = (n.max(0) as usize).min(v.len());
    v[..len].contains(&leaf)
}

#[inline]
fn col_plain(c: &SiftColIn) -> bool {
    c.group1 == 0
        && !c.astext
        && c.hint != SIFT_CHINT_LIST
        && c.hint != SIFT_CHINT_KEY_PRESENT
        && c.hint != SIFT_CHINT_DOC_PRESENT
}

/// Counts distinct non-null values in a strided sample of `col` up to `cap + 1`.
///
/// # Safety
/// `col` must be valid with `col.i` (and optional `col.isnull`) covering `n` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pag_sample_distinct(
    col: *const SiftColIn,
    n: c_int,
    cap: u32,
) -> u32 {
    if col.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: `col` is valid per caller contract.
    let c = unsafe { &*col };
    let nu = n as usize;
    let size = ((cap as usize).saturating_mul(4))
        .next_power_of_two()
        .max(1);
    let mask = size - 1;
    let step = (nu / PAG_SAMPLE_ROWS).max(1);
    let mut vals = vec![0i64; size];
    let mut used = vec![false; size];
    let mut nd = 0u32;
    let mut r = 0usize;
    while r < nu && nd <= cap {
        // SAFETY: `r < nu` lies within `c.isnull` when non-null.
        if !c.isnull.is_null() && unsafe { *c.isnull.add(r) } {
            r += step;
            continue;
        }
        // SAFETY: `r < nu` lies within `c.i`.
        let v = unsafe { *c.i.add(r) };
        let mut h = (fmix64(v as u64) as usize) & mask;
        while used[h] && vals[h] != v {
            h = (h + 1) & mask;
        }
        if !used[h] {
            used[h] = true;
            vals[h] = v;
            nd += 1;
        }
        r += step;
    }
    nd
}

/// Returns true iff dictionary codes are available for column `c` / encoder `d`.
///
/// # Safety
/// `c` must be valid; `d` may be null.
pub(crate) unsafe extern "C" fn sift_pag_dict_codes_kept(
    c: *const SiftColIn,
    d: *const SiftDictEnc,
) -> bool {
    if c.is_null() || d.is_null() {
        return false;
    }
    // SAFETY: `c` and `d` are non-null and valid.
    let cr = unsafe { &*c };
    // SAFETY: `d` is valid.
    let dr = unsafe { &*d };
    !cr.dcode.is_null() || !cr.pdict.is_null() || !dr.row_codes.is_null()
}

unsafe fn sample_sparse(col: &SiftColIn, n: usize) -> bool {
    if col.isnull.is_null() || n == 0 {
        return false;
    }
    let step = (n / PAG_SAMPLE_ROWS).max(1);
    let mut sampled = 0u32;
    let mut nonnull = 0u32;
    let mut r = 0usize;
    while r < n {
        sampled += 1;
        // SAFETY: `r < n` lies within `col.isnull`.
        if !unsafe { *col.isnull.add(r) } {
            nonnull += 1;
        }
        r += step;
    }
    nonnull > 0 && nonnull * 100 <= sampled * PAG_SPARSE_PERCENT
}

unsafe fn sample_astext_tags(col: &SiftColIn, n: usize) -> (u32, u32) {
    let step = (n / PAG_SAMPLE_ROWS).max(1);
    let mut nonnull = 0u32;
    let mut bad = 0u32;
    let mut r = 0usize;
    while r < n {
        // SAFETY: `r < n` lies within `col.isnull` when non-null.
        if !col.isnull.is_null() && unsafe { *col.isnull.add(r) } {
            r += step;
            continue;
        }
        nonnull += 1;
        if !col.tag.is_null() {
            // SAFETY: `r < n` lies within `col.tag`.
            let t = unsafe { *col.tag.add(r) };
            if t != 0 && t != SIFT_COLTAG_JNULL {
                bad += 1;
            }
        }
        r += step;
    }
    (nonnull, bad)
}

unsafe fn col_info(rows: &SiftRows, dicts: *const *const SiftDictEnc, c: usize) -> ColInfo {
    // SAFETY: `c < rows.ncols`.
    let col = unsafe { &*rows.cols.add(c) };
    // SAFETY: `rows.preagg_decl` is null or valid.
    let dc = unsafe { rows.preagg_decl.as_ref() };
    let buckets = dc.is_some_and(|d| d.nbuckets > 0);
    // SAFETY: `rows.preagg_decl` is null or valid.
    let distinct = unsafe { sift_preagg_decl_distinct(rows.preagg_decl, c as c_int) };
    let astext_str = col.group1 == 0
        && col.kind == SIFT_CELL_STR
        && col.astext
        && col.hint == SIFT_CHINT_AUTO
        && col.promo.is_null();
    let mut ci = ColInfo::default();
    if !col_plain(col) && !astext_str {
        return ci;
    }
    let mut ax_bad = 0u32;
    if astext_str {
        // SAFETY: `col` covers `rows.nrows` elements.
        let (ax_nn, bad) = unsafe { sample_astext_tags(col, rows.nrows.max(0) as usize) };
        ax_bad = bad;
        if ax_bad * 20 > ax_nn.max(1) {
            return ci;
        }
    }
    if col.kind == SIFT_CELL_INT && col.hint != SIFT_CHINT_NUM128 {
        let num = col.hint == SIFT_CHINT_NUM64;
        ci.numeric = !(col.key_leaf && col.hint == SIFT_CHINT_BOOL);
        ci.mkind = if num {
            SIFT_PMEAS_NUM64
        } else {
            SIFT_PMEAS_INT64
        };
        if !num {
            let declared_dim = dc.is_some_and(|d| listed(&d.dim, d.ndims, c as c_int));
            // SAFETY: `col` covers `rows.nrows` elements.
            let sparse = (buckets || declared_dim)
                && unsafe { sample_sparse(col, rows.nrows.max(0) as usize) };
            ci.dkind = if sparse {
                SIFT_PDIM_NULLFLAG
            } else {
                SIFT_PDIM_INT64
            };
            ci.card = if sparse {
                2
            } else if buckets {
                // SAFETY: `col` covers `rows.nrows` elements.
                unsafe { sift_pag_sample_distinct(col, rows.nrows, PAG_BUCKET_DIST_MAX_CARD) }
            } else {
                0
            };
            ci.dist = distinct || (!sparse && ci.card > 0 && ci.card <= PAG_BUCKET_DIST_MAX_CARD);
        }
    } else if col.kind == SIFT_CELL_F8 {
        ci.numeric = true;
        ci.mkind = if col.hint == SIFT_CHINT_F4 {
            SIFT_PMEAS_F4
        } else {
            SIFT_PMEAS_F8
        };
    } else if col.kind == SIFT_CELL_STR && col.hint == SIFT_CHINT_AUTO && !dicts.is_null() {
        // SAFETY: `dicts` holds `rows.ncols` pointers.
        let dc_ptr = unsafe { *dicts.add(c) };
        // SAFETY: `col` and `dc_ptr` are valid.
        if unsafe { sift_pag_dict_codes_kept(col, dc_ptr) } {
            // SAFETY: `dc_ptr` is non-null because `sift_pag_dict_codes_kept` returned true.
            ci.card = unsafe { (*dc_ptr).n };
            ci.dkind = SIFT_PDIM_DICT32;
            ci.dist = (distinct || !astext_str || ax_bad == 0)
                && ci.card > 0
                && (ci.card as usize) <= SIFT_PAG_DIST_BM_BITS;
        }
    }
    ci
}

/// Extracts row `r`'s group key for planning cardinality checks.
///
/// # Safety
/// `col` must cover row `r`; `dict` must cover `r` if `col` is a string without `dcode`.
pub(crate) unsafe extern "C" fn sift_pag_plan_key(
    col: *const SiftColIn,
    dict: *const SiftDictEnc,
    kind: u32,
    r: c_int,
) -> i64 {
    // SAFETY: `col` is valid per caller contract.
    let c = unsafe { &*col };
    let ru = r as usize;
    if kind == u32::from(SIFT_PDIM_NULLFLAG) {
        // SAFETY: `ru` lies within `c.isnull` when non-null.
        return i64::from(c.isnull.is_null() || !unsafe { *c.isnull.add(ru) });
    }
    // SAFETY: `ru` lies within `c.isnull` when non-null.
    if !c.isnull.is_null() && unsafe { *c.isnull.add(ru) } {
        return -1;
    }
    if kind == u32::from(SIFT_PDIM_MONTH) {
        // SAFETY: `ru` lies within `c.i`.
        let v = unsafe { *c.i.add(ru) };
        return if !(SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&v) {
            i64::MIN
        } else {
            i64::from(pag_date_month(v as i32))
        };
    }
    if c.kind == SIFT_CELL_STR {
        let code = if !c.dcode.is_null() {
            // SAFETY: `ru` lies within `c.dcode`.
            unsafe { *c.dcode.add(ru) }
        } else {
            // SAFETY: `dict` and `dict.row_codes` cover `ru`.
            unsafe { *(*dict).row_codes.add(ru) }
        };
        i64::from(code)
    } else {
        // SAFETY: `ru` lies within `c.i`.
        unsafe { *c.i.add(ru) }
    }
}

unsafe fn groups_fit(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    ci: &[ColInfo],
    cols: &[c_int],
    gstart: &[c_int],
    ng: usize,
    limit: u32,
) -> bool {
    let size = ((limit as usize + 1) * 2).next_power_of_two();
    let mut seen = vec![0u64; size];
    let nsample = ng.min(4);
    for i in 0..nsample {
        let g = (i * ng.saturating_sub(1)) / nsample.saturating_sub(1).max(1);
        let mut groups = 0u32;
        seen.fill(0);
        for r in gstart[g]..gstart[g + 1] {
            if groups > limit {
                break;
            }
            let mut h = 0u64;
            for (k, &leaf) in cols.iter().enumerate() {
                let lu = leaf as usize;
                // SAFETY: `lu < rows.ncols`.
                let cp = unsafe { rows.cols.add(lu) };
                let dp = if dicts.is_null() {
                    ptr::null()
                } else {
                    // SAFETY: `lu < rows.ncols`.
                    unsafe { *dicts.add(lu) }
                };
                // SAFETY: `cp`, `dp`, and `r` are valid.
                let key = unsafe { sift_pag_plan_key(cp, dp, u32::from(ci[lu].dkind), r) };
                h = fmix64(h ^ (key as u64)).wrapping_add(k as u64);
            }
            if super::hash_insert_unique(&mut seen, h) {
                groups += 1;
            }
        }
        if groups > limit {
            return false;
        }
    }
    true
}

fn cube_payload(
    cd: &mut SiftPreaggCubeDesc,
    dc: &SiftPreaggDecl,
    ci: &[ColInfo],
    nc: usize,
    dims: &[c_int],
) {
    for pass in 0..2 {
        for (c, info) in ci.iter().enumerate().take(nc) {
            if usize::from(cd.nmeasures) >= SIFT_PREAGG_MAX_MEAS {
                break;
            }
            let is_dim = dims.contains(&(c as c_int));
            if !info.numeric || is_dim != (pass == 1) {
                continue;
            }
            let m = usize::from(cd.nmeasures);
            cd.meas_leaf[m] = c as u16;
            cd.meas_kind[m] = info.mkind;
            cd.nmeasures += 1;
        }
    }
    for d in 0..(dc.ndist.max(0) as usize) {
        let leaf = dc.dist[d];
        if leaf >= 0 && (leaf as usize) < nc && ci[leaf as usize].dist {
            let idx = usize::from(cd.ndistinct);
            cd.dist_leaf[idx] = leaf as u16;
            cd.ndistinct += 1;
        }
    }
}

fn add_cube(
    plan: &mut SiftPreaggPlan,
    dc: &SiftPreaggDecl,
    ci: &[ColInfo],
    nc: usize,
    dims: &[c_int],
) {
    let idx = plan.ncubes as usize;
    plan.ncubes += 1;
    let cd = &mut plan.cube[idx];
    cd.ndims = dims.len() as u8;
    cd.max_groups_per_gran = if dims.is_empty() {
        1
    } else {
        SIFT_PAG_DECLARED_GROUPS
    };
    for (i, &dim) in dims.iter().enumerate() {
        cd.dim_leaf[i] = dim as u16;
        cd.dim_kind[i] = ci[dim as usize].dkind;
    }
    cube_payload(cd, dc, ci, nc, dims);
}

fn declared_dims(dc: &SiftPreaggDecl, ci: &[ColInfo], nc: usize) -> Vec<c_int> {
    let mut dims = Vec::new();
    for i in 0..(dc.ndims.max(0) as usize) {
        let leaf = dc.dim[i];
        if leaf >= 0
            && (leaf as usize) < nc
            && ci[leaf as usize].dkind != 0
            && ci[leaf as usize].mkind != SIFT_PMEAS_NUM64
        {
            dims.push(leaf);
        }
    }
    dims
}

unsafe fn bucket_dist(
    rows: &SiftRows,
    ci: &[ColInfo],
    nc: usize,
    gstart: &[c_int],
    ng: usize,
    dist: &mut [c_int],
) -> usize {
    // SAFETY: `rows.preagg_decl` is null or valid.
    let Some(dc) = (unsafe { rows.preagg_decl.as_ref() }) else {
        return 0;
    };
    if dc.nbuckets <= 0 {
        return 0;
    }
    let mut nedist = 0usize;
    for d in 0..(dc.ndist.max(0) as usize) {
        if nedist >= SIFT_PREAGG_V2_MAX_DIST {
            break;
        }
        let leaf = dc.dist[d];
        if leaf >= 0 && (leaf as usize) < nc && ci[leaf as usize].dist {
            dist[nedist] = leaf;
            nedist += 1;
        }
    }
    if nedist == SIFT_PREAGG_V2_MAX_DIST {
        return nedist;
    }
    if rows.nsort > 0 && !rows.sort_cols.is_null() && ng > 0 {
        // SAFETY: `rows.sort_cols` holds at least 1 entry.
        let c = usize::from(unsafe { *rows.sort_cols });
        if c < nc && !listed(dist, nedist as c_int, c as c_int) {
            // SAFETY: `c < rows.ncols`.
            let col = unsafe { &*rows.cols.add(c) };
            if (col.kind == SIFT_CELL_INT && ci[c].dkind == SIFT_PDIM_INT64)
                || (col.kind == SIFT_CELL_STR && ci[c].dist)
            {
                let mut ok = true;
                if col.kind == SIFT_CELL_INT {
                    let mut sl = *col;
                    // SAFETY: `gstart[0]` lies within column data.
                    sl.i = unsafe { sl.i.add(gstart[0] as usize) };
                    if !sl.isnull.is_null() {
                        // SAFETY: `gstart[0]` lies within column data.
                        sl.isnull = unsafe { sl.isnull.add(gstart[0] as usize) };
                    }
                    // SAFETY: `sl` covers `gstart[1] - gstart[0]` rows.
                    ok = unsafe {
                        sift_pag_sample_distinct(
                            &sl,
                            gstart[1] - gstart[0],
                            SIFT_PAG_DIST_LIST_MAX as u32,
                        )
                    } <= SIFT_PAG_DIST_LIST_MAX as u32;
                }
                if ok {
                    dist[nedist] = c as c_int;
                    nedist += 1;
                }
            }
        }
    }
    let mut cand: Vec<c_int> = (0..nc)
        .filter(|&c| ci[c].dist && ci[c].dkind != SIFT_PDIM_NULLFLAG)
        .map(|c| c as c_int)
        .collect();
    cand.sort_by(|&x, &y| {
        let cx = ci[x as usize].card;
        let cy = ci[y as usize].card;
        cx.cmp(&cy).then_with(|| x.cmp(&y))
    });
    for c in cand {
        if nedist >= SIFT_PREAGG_V2_MAX_DIST {
            break;
        }
        if !listed(dist, nedist as c_int, c) {
            dist[nedist] = c;
            nedist += 1;
        }
    }
    if ng > 0 {
        for (c, info) in ci.iter().enumerate().take(nc) {
            if nedist >= SIFT_PREAGG_V2_MAX_DIST {
                break;
            }
            // SAFETY: `c < rows.ncols`.
            let col = unsafe { &*rows.cols.add(c) };
            if col.kind == SIFT_CELL_INT
                && info.dkind == SIFT_PDIM_INT64
                && !listed(dist, nedist as c_int, c as c_int)
            {
                let mut sl = *col;
                // SAFETY: `gstart[0]` lies within column data.
                sl.i = unsafe { sl.i.add(gstart[0] as usize) };
                if !sl.isnull.is_null() {
                    // SAFETY: `gstart[0]` lies within column data.
                    sl.isnull = unsafe { sl.isnull.add(gstart[0] as usize) };
                }
                // SAFETY: `sl` covers `gstart[1] - gstart[0]` rows.
                if unsafe {
                    sift_pag_sample_distinct(
                        &sl,
                        gstart[1] - gstart[0],
                        SIFT_PAG_DIST_LIST_MAX as u32,
                    )
                } <= SIFT_PAG_DIST_LIST_MAX as u32
                {
                    dist[nedist] = c as c_int;
                    nedist += 1;
                }
            }
        }
    }
    nedist
}

/// Computes the bucket-distinct leaf list for derived-list planning.
///
/// # Safety
/// `rows`, `dicts`, and `dist` (`SIFT_PREAGG_MAX_DIST` entries) must be valid.
pub(crate) unsafe extern "C" fn sift_pag_derived_dist(
    rows: *const SiftRows,
    dicts: *const *const SiftDictEnc,
    ncols: c_int,
    dist: *mut c_int,
) -> c_int {
    // SAFETY: `rows` is valid per caller contract.
    let r = unsafe { &*rows };
    let nc = ncols.max(0) as usize;
    let mut info = Vec::with_capacity(nc);
    for c in 0..nc {
        // SAFETY: `c < nc`.
        info.push(unsafe { col_info(r, dicts, c) });
    }
    let dir = [0, r.nrows];
    // SAFETY: `dist` holds `SIFT_PREAGG_MAX_DIST` writable entries.
    let dist_s = unsafe { slice::from_raw_parts_mut(dist, SIFT_PREAGG_MAX_DIST) };
    // SAFETY: valid inputs.
    unsafe { bucket_dist(r, &info, nc, &dir, 1, dist_s) as c_int }
}

/// Initializes a basic 1-cube (`count(*)`) plan for `ncols`.
///
/// # Safety
/// `plan` must be valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_basic_plan(ncols: c_int, plan: *mut SiftPreaggPlan) {
    // SAFETY: `plan` is valid and writable.
    unsafe {
        ptr::write_bytes(plan, 0, 1);
        (*plan).ncubes = 1;
        (*plan).ncols = ncols;
        (*plan).cube[0].max_groups_per_gran = 1;
    }
}

unsafe fn plan_rows(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    gstart: &[c_int],
    ng: usize,
    plan: &mut SiftPreaggPlan,
) {
    let nc = rows.ncols.max(0) as usize;
    // SAFETY: `plan` is valid and writable.
    unsafe { sift_preagg_basic_plan(rows.ncols, plan) };
    // SAFETY: `rows.preagg_decl` is null or valid.
    let Some(dc) = (unsafe { rows.preagg_decl.as_ref() }) else {
        return;
    };
    let mut ci = Vec::with_capacity(nc.max(1));
    for c in 0..nc {
        // SAFETY: `c < nc`.
        ci.push(unsafe { col_info(rows, dicts, c) });
    }
    let mut edist: [c_int; SIFT_PREAGG_MAX_DIST] = [0; SIFT_PREAGG_MAX_DIST];
    // SAFETY: valid inputs.
    let nedist = unsafe { bucket_dist(rows, &ci, nc, gstart, ng, &mut edist) };
    // SAFETY: valid pointers.
    unsafe {
        sift_pag_add_elem_cubes(rows, dicts, plan, edist.as_ptr(), nedist as c_int, true);
    }
    if dc.nmeas > 0 {
        for (c, info) in ci.iter_mut().enumerate().take(nc) {
            info.numeric &= listed(&dc.meas, dc.nmeas, c as c_int);
        }
    }
    let dims = declared_dims(dc, &ci, nc);
    if dc.ndims > 0 || dc.ndist > 0 {
        cube_payload(&mut plan.cube[0], dc, &ci, nc, &[]);
    }
    let row_first = plan.ncubes;
    for &d in &dims {
        if plan.ncubes as usize >= SIFT_PREAGG_MAX_CUBES {
            break;
        }
        add_cube(plan, dc, &ci, nc, &[d]);
    }
    let row_last = plan.ncubes;
    if dims.len() > 1
        && (plan.ncubes as usize) < SIFT_PREAGG_MAX_CUBES
        // SAFETY: valid inputs.
        && unsafe { groups_fit(rows, dicts, &ci, &dims, gstart, ng, SIFT_PAG_DECLARED_GROUPS) }
    {
        add_cube(plan, dc, &ci, nc, &dims);
    }
    let mut kinds = [0u8; SIFT_PREAGG_MAX_DIMS];
    for (i, &d) in dims.iter().enumerate() {
        kinds[i] = ci[d as usize].dkind;
    }
    let mut map_rank = [0u32; SIFT_PREAGG_MAX_CUBES];
    for k in (row_first.max(0) as usize)..(row_last.max(0) as usize) {
        map_rank[k] = if plan.cube[k].dim_kind[0] == SIFT_PDIM_NULLFLAG {
            0
        } else {
            ci[usize::from(plan.cube[k].dim_leaf[0])].card + 1
        };
    }
    // SAFETY: valid pointers.
    unsafe {
        sift_pag_add_map_row_cubes(
            rows,
            dicts,
            plan,
            row_first,
            row_last,
            map_rank.as_ptr(),
            dims.as_ptr(),
            kinds.as_ptr(),
            dims.len() as c_int,
            edist.as_ptr(),
            nedist as c_int,
        );
    }
    for k in 0..(plan.ncubes.max(0) as usize) {
        // SAFETY: `rows.preagg_decl` and `&plan.cube[k]` are valid.
        if unsafe { sift_preagg_cube_declared(rows.preagg_decl, &plan.cube[k]) } {
            plan.exempt |= 1u64 << k;
        }
    }
}

unsafe fn leaf_holds(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    leaf: usize,
    is_str: bool,
    is_flt: bool,
) -> bool {
    if leaf >= rows.ncols.max(0) as usize {
        return false;
    }
    // SAFETY: `leaf < rows.ncols`.
    let c = unsafe { &*rows.cols.add(leaf) };
    if is_str {
        if c.kind != SIFT_CELL_STR || dicts.is_null() {
            return false;
        }
        // SAFETY: `leaf < rows.ncols`.
        let dp = unsafe { *dicts.add(leaf) };
        // SAFETY: valid pointers.
        return unsafe { sift_pag_dict_codes_kept(c, dp) };
    }
    c.kind == if is_flt { SIFT_CELL_F8 } else { SIFT_CELL_INT }
}

unsafe fn plan_holds(
    rows: &SiftRows,
    dicts: *const *const SiftDictEnc,
    plan: &SiftPreaggPlan,
) -> bool {
    let nc = rows.ncols.max(0) as usize;
    for k in 0..(plan.ncubes.max(0) as usize) {
        let cd = &plan.cube[k];
        for d in 0..usize::from(cd.ndims) {
            if cd.dim_kind[d] == SIFT_PDIM_NULLFLAG {
                continue;
            }
            let leaf = usize::from(cd.dim_leaf[d]);
            // SAFETY: valid inputs.
            if !unsafe { leaf_holds(rows, dicts, leaf, cd.dim_kind[d] == SIFT_PDIM_DICT32, false) }
            {
                return false;
            }
            if cd.dim_kind[d] == SIFT_PDIM_MONTH {
                // SAFETY: `leaf < nc` verified by `leaf_holds`.
                let col = unsafe { &*rows.cols.add(leaf) };
                if col.hint != SIFT_CHINT_AUTO || col.astext || col.group1 != 0 {
                    return false;
                }
            }
        }
        for m in 0..usize::from(cd.nmeasures) {
            let leaf = usize::from(cd.meas_leaf[m]);
            // SAFETY: valid inputs.
            if !unsafe { leaf_holds(rows, dicts, leaf, false, cd.meas_kind[m] >= SIFT_PMEAS_F4) } {
                return false;
            }
        }
        for d in 0..usize::from(cd.ndistinct) {
            let leaf = usize::from(cd.dist_leaf[d]);
            // SAFETY: `leaf < nc` checked before indexing.
            let is_str = leaf < nc && unsafe { (*rows.cols.add(leaf)).kind } == SIFT_CELL_STR;
            // SAFETY: valid inputs.
            if !unsafe { leaf_holds(rows, dicts, leaf, is_str, false) } {
                return false;
            }
            // SAFETY: `leaf_holds` verified `dicts[leaf]` is non-null when `is_str`.
            if is_str && (unsafe { (**dicts.add(leaf)).n } as usize) > SIFT_PAG_DIST_BM_BITS {
                return false;
            }
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            let el = usize::from(cd.enum_leaf);
            // SAFETY: valid inputs.
            if !unsafe { leaf_holds(rows, dicts, el, true, false) } {
                return false;
            }
            // SAFETY: `leaf_holds` verified `dicts[el]` is non-null.
            if (unsafe { (**dicts.add(el)).n } as usize) > SIFT_PAG_ENUM_SLOTS {
                return false;
            }
        }
    }
    true
}

/// Chooses the PAG2 cube plan for a part (reusing shared plan when compatible).
///
/// # Safety
/// `rows`, `dicts`, `gstart` (`ng + 1` entries), and `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_plan(
    rows: *const SiftRows,
    dicts: *const *const SiftDictEnc,
    gstart: *const c_int,
    ng: c_int,
    plan: *mut SiftPreaggPlan,
) -> bool {
    // SAFETY: `rows` and `plan` are valid per caller contract.
    let r = unsafe { &*rows };
    // SAFETY: `plan` is valid and writable.
    let pl = unsafe { &mut *plan };
    let ngu = ng.max(0) as usize;
    let gs = if gstart.is_null() {
        &[]
    } else {
        // SAFETY: `gstart` holds `ng + 1` entries.
        unsafe { slice::from_raw_parts(gstart, ngu + 1) }
    };
    if r.preagg_share.is_null() {
        // SAFETY: valid inputs.
        unsafe { plan_rows(r, dicts, gs, ngu, pl) };
        return true;
    }
    // SAFETY: `r.preagg_share` is non-null and mutable.
    let share = unsafe { &mut *r.preagg_share };
    if !share.planned {
        // SAFETY: valid inputs.
        unsafe { plan_rows(r, dicts, gs, ngu, &mut share.plan) };
        share.planned = true;
    }
    // SAFETY: valid inputs.
    if unsafe { plan_holds(r, dicts, &share.plan) } {
        *pl = share.plan;
    } else {
        // SAFETY: valid inputs.
        unsafe { plan_rows(r, dicts, gs, ngu, pl) };
    }
    true
}
