//! Thin C-ABI FFI shims bridging pure algorithmic blocks in
//! `src/col/f2/scope/f2b_pg_hooks{7,9,11,13}.c` to `#![forbid(unsafe_code)]`
//! `sift-f2-scope-store::{hooks_exec2, cfg_plan}`.

use core::ffi::{CStr, c_char};

use sift_f2_scope_store::cfg_plan::{
    CfgColMeta, apply_null_filter_rows, classify_ring_kind, eval_null_filter_chunk_fast,
    eval_null_match, is_measure_leaf, is_mem_leaf, is_member_ok, is_path_leaf, is_plain_leaf,
    parse_measure_token, select_auto_cfg_cols, validate_measures_option,
};
use sift_f2_scope_store::hooks_exec2::{
    ScopeRefId, build_group_estart, cow_dir_any_moved, cow_dir_patch_headers,
    filter_live_replaced_rows, merge_unique_i64, pair_cache_entry_bytes, pair_pages_bsearch_span,
    replacement_row_limit, scope_refs_cas_match, scope_refs_superseded_pairs,
    select_delta_patch_rows,
};

use crate::guard::{opt_slice, opt_slice_mut};

// ---------------------------------------------------------------------------
// 1. f2b_pg_hooks7.c shims
// ---------------------------------------------------------------------------

/// Builds `estart[0..=nrows]` for a group column (`f2b_replace_rows`).
///
/// # Safety
/// `counts` and `isnull` cover `nrows`; `estart_out` covers `nrows + 1`.
pub(crate) unsafe fn sift_rs_f2b_build_group_estart(
    counts: *const i64,
    isnull: *const bool,
    nrows: u32,
    estart_out: *mut u32,
) -> u32 {
    let nr = nrows as usize;
    // SAFETY: slices cover declared counts.
    let (cs, nl) = unsafe { (opt_slice(counts, nr), opt_slice(isnull, nr)) };
    let est = build_group_estart(cs, nl);
    let last = *est.last().unwrap_or(&0);
    // SAFETY: `estart_out` covers `nr + 1`.
    unsafe { opt_slice_mut(estart_out, est.len()).copy_from_slice(&est) };
    last
}

/// Selects unique sorted patched row ordinals (`sift_f2b_hook_replacements_run`).
/// Returns `true` on success, `false` with `*bad_row_out` set on corruption.
///
/// # Safety
/// Slices cover declared counts; outputs are writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_select_delta_patch_rows(
    patch_atts: *const i16,
    patch_rows: *const u32,
    npatches: u32,
    nrows: u32,
    is_table: bool,
    att_first: *const i32,
    natt_first: u32,
    ncols: u32,
    has_px: bool,
    want: *const bool,
    patched_leaves: *mut bool,
    rows_out: *mut u16,
    nrows_out: *mut u32,
    bad_row_out: *mut u32,
) -> bool {
    let np = npatches as usize;
    // SAFETY: slices cover declared lengths.
    let (atts, prows, af, w, pl) = unsafe {
        (
            opt_slice(patch_atts, np),
            opt_slice(patch_rows, np),
            opt_slice(att_first, natt_first as usize),
            opt_slice(want, ncols as usize),
            opt_slice_mut(patched_leaves, ncols as usize),
        )
    };
    let pairs: Vec<(i16, u32)> = atts.iter().copied().zip(prows.iter().copied()).collect();
    match select_delta_patch_rows(&pairs, nrows, is_table, af, ncols as usize, has_px, w, pl) {
        Ok(rows) => {
            // SAFETY: `rows_out` covers `nrows >= rows.len()`; `nrows_out` is writable.
            unsafe {
                if !rows.is_empty() {
                    opt_slice_mut(rows_out, rows.len()).copy_from_slice(&rows);
                }
                *nrows_out = rows.len() as u32;
            }
            true
        }
        Err(bad) => {
            // SAFETY: `bad_row_out` is writable.
            unsafe { *bad_row_out = bad };
            false
        }
    }
}

/// Encodes replaced keys and filters out dead/uninserted rows (`f2b_replace_rows`).
///
/// # Safety
/// Slices cover declared counts; `encoded_out` and `live_out` hold `n` items.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_filter_live_replaced(
    g: u32,
    rows: *const u16,
    n: u32,
    dead_sorted: *const u16,
    ndead: u32,
    inserted_ok: *const bool,
    encoded_out: *mut u64,
    live_out: *mut u16,
) -> u32 {
    let nu = n as usize;
    // SAFETY: slices cover declared counts.
    let (rs, ds, ins) = unsafe {
        (
            opt_slice(rows, nu),
            opt_slice(dead_sorted, ndead as usize),
            if inserted_ok.is_null() {
                None
            } else {
                Some(opt_slice(inserted_ok, nu))
            },
        )
    };
    let (enc, live) = filter_live_replaced_rows(g, rs, ds, ins);
    // SAFETY: outputs hold `nu` entries.
    unsafe {
        if !enc.is_empty() {
            opt_slice_mut(encoded_out, enc.len()).copy_from_slice(&enc);
        }
        if !live.is_empty() {
            opt_slice_mut(live_out, live.len()).copy_from_slice(&live);
        }
    }
    live.len() as u32
}

pub(crate) fn sift_rs_f2b_replacement_row_limit(cap: u64, eligible: u64) -> u64 {
    replacement_row_limit(cap, eligible)
}

// ---------------------------------------------------------------------------
// 2. f2b_pg_hooks9.c shims
// ---------------------------------------------------------------------------

/// Compact scope-ref identity passed from C (`SiftManifestScopeRef` fields).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bScopeRefIdC {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}

fn to_ref_ids(sl: &[F2bScopeRefIdC]) -> Vec<ScopeRefId> {
    sl.iter()
        .map(|r| ScopeRefId {
            scope_ord: r.scope_ord,
            flags: r.flags,
            header_blk: r.header_blk,
            meta_gen: r.meta_gen,
        })
        .collect()
}

/// Checks CAS equality of manifest scope refs (`sift_f2b_hook_commit_scopes_cas_run`).
///
/// # Safety
/// `cur` covers `ncur`; `expect` covers `nexpect`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_scope_refs_cas_match(
    cur: *const F2bScopeRefIdC,
    ncur: u32,
    expect: *const F2bScopeRefIdC,
    nexpect: u32,
) -> bool {
    // SAFETY: slices cover declared lengths.
    let (c, e) = unsafe {
        (
            opt_slice(cur, ncur as usize),
            opt_slice(expect, nexpect as usize),
        )
    };
    scope_refs_cas_match(&to_ref_ids(c), &to_ref_ids(e))
}

/// Finds `(old_idx, new_idx)` pairs of superseded scope refs (`sift_f2b_hook_commit_scopes_run`).
///
/// # Safety
/// `old` covers `nold`; `refs` covers `nrefs`; `old_idx_out` & `new_idx_out` cover `nold`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_scope_refs_superseded(
    old: *const F2bScopeRefIdC,
    nold: u32,
    refs: *const F2bScopeRefIdC,
    nrefs: u32,
    held_flag: u8,
    old_idx_out: *mut u32,
    new_idx_out: *mut u32,
) -> u32 {
    // SAFETY: slices cover declared lengths.
    let (o, r) = unsafe {
        (
            opt_slice(old, nold as usize),
            opt_slice(refs, nrefs as usize),
        )
    };
    let pairs = scope_refs_superseded_pairs(&to_ref_ids(o), &to_ref_ids(r), held_flag);
    // SAFETY: outputs cover `nold >= pairs.len()`.
    unsafe {
        let oo = opt_slice_mut(old_idx_out, pairs.len());
        let no = opt_slice_mut(new_idx_out, pairs.len());
        for (k, &(oi, ni)) in pairs.iter().enumerate() {
            oo[k] = oi as u32;
            no[k] = ni as u32;
        }
    }
    pairs.len() as u32
}

/// Patches CoW directory span header blocks using moved `(gen, new_blk)` pairs.
///
/// # Safety
/// `span_gens`/`span_blks` cover `nspans`; `moved_gens`/`moved_blks` cover `nmoved`.
pub(crate) unsafe fn sift_rs_f2b_cow_dir_patch_headers(
    span_gens: *const u64,
    span_blks: *mut u32,
    nspans: u32,
    moved_gens: *const u64,
    moved_blks: *const u32,
    nmoved: u32,
) -> bool {
    // SAFETY: slices cover declared counts.
    let (sg, sb, mg, mb) = unsafe {
        (
            opt_slice(span_gens, nspans as usize),
            opt_slice_mut(span_blks, nspans as usize),
            opt_slice(moved_gens, nmoved as usize),
            opt_slice(moved_blks, nmoved as usize),
        )
    };
    cow_dir_patch_headers(sg, sb, mg, mb)
}

/// Checks if any `span_gens` entry is in `moved_gens`.
///
/// # Safety
/// Slices cover declared lengths.
pub(crate) unsafe fn sift_rs_f2b_cow_dir_any_moved(
    span_gens: *const u64,
    nspans: u32,
    moved_gens: *const u64,
    nmoved: u32,
) -> bool {
    // SAFETY: slices cover declared lengths.
    let (sg, mg) = unsafe {
        (
            opt_slice(span_gens, nspans as usize),
            opt_slice(moved_gens, nmoved as usize),
        )
    };
    cow_dir_any_moved(sg, mg)
}

// ---------------------------------------------------------------------------
// 3. f2b_pg_hooks11.c shims
// ---------------------------------------------------------------------------

/// Merges two `i64` slices into sorted unique `out`, returning count.
///
/// # Safety
/// `a` covers `na`; `b` covers `nb`; `out` covers `na + nb`.
pub(crate) unsafe fn sift_rs_f2b_merge_unique_i64(
    a: *const i64,
    na: u32,
    b: *const i64,
    nb: u32,
    out: *mut i64,
) -> u32 {
    // SAFETY: slices cover declared lengths.
    let (sa, sb) = unsafe { (opt_slice(a, na as usize), opt_slice(b, nb as usize)) };
    let merged = merge_unique_i64(sa, sb);
    if !merged.is_empty() {
        // SAFETY: `out` covers `na + nb >= merged.len()`.
        unsafe { opt_slice_mut(out, merged.len()).copy_from_slice(&merged) };
    }
    merged.len() as u32
}

/// Binary searches `span_ids[0..n]` for the first entry `>= target` (`f2b_plb`).
///
/// # Safety
/// `span_ids` covers `n` elements.
pub(crate) unsafe fn sift_rs_f2b_pair_pages_bsearch(
    span_ids: *const i64,
    n: u32,
    target: i64,
) -> u32 {
    // SAFETY: `span_ids` covers `n` elements.
    let sl = unsafe { opt_slice(span_ids, n as usize) };
    pair_pages_bsearch_span(sl, target) as u32
}

pub(crate) fn sift_rs_f2b_pair_cache_bytes(
    pair_map_size: usize,
    nmembers: u32,
    nkeys: u32,
    npairs: u64,
    nk: u32,
    nunk: u32,
) -> usize {
    pair_cache_entry_bytes(pair_map_size, nmembers, nkeys, npairs, nk, nunk)
}

// ---------------------------------------------------------------------------
// 4. f2b_pg_hooks13.c shims
// ---------------------------------------------------------------------------

/// Compact C-ABI column metadata for scope cfg classification (`f2b_pg_hooks13.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bCfgColMetaC {
    pub parent: i32,
    pub flags: u32,
    pub lanes: u16,
    pub lane: u16,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub has_path: bool,
    pub kept: bool,
    pub is_key_order: bool,
    pub pad: [u8; 2],
}

fn to_cfg_meta(c: &F2bCfgColMetaC) -> CfgColMeta {
    CfgColMeta {
        parent: c.parent,
        flags: c.flags,
        lanes: c.lanes,
        lane: c.lane,
        kind: c.kind,
        store: c.store,
        col_type: c.col_type,
        has_path: c.has_path,
        kept: c.kept,
        is_key_order: c.is_key_order,
    }
}

/// # Safety
/// `c` is a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_is_plain_leaf(c: *const F2bCfgColMetaC) -> bool {
    // SAFETY: `c` is valid.
    is_plain_leaf(&to_cfg_meta(unsafe { &*c }))
}

/// # Safety
/// `c` is a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_ring_kind(c: *const F2bCfgColMetaC) -> i32 {
    // SAFETY: `c` is valid.
    classify_ring_kind(&to_cfg_meta(unsafe { &*c }))
}

/// # Safety
/// `c` is a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_is_path_leaf(c: *const F2bCfgColMetaC) -> bool {
    // SAFETY: `c` is valid.
    is_path_leaf(&to_cfg_meta(unsafe { &*c }))
}

/// # Safety
/// `c` is a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_is_measure_leaf(c: *const F2bCfgColMetaC) -> bool {
    // SAFETY: `c` is valid.
    is_measure_leaf(&to_cfg_meta(unsafe { &*c }))
}

/// # Safety
/// `c` is a valid pointer.
pub(crate) unsafe fn sift_rs_f2b_cfg_is_mem_leaf(c: *const F2bCfgColMetaC) -> bool {
    // SAFETY: `c` is valid.
    is_mem_leaf(&to_cfg_meta(unsafe { &*c }))
}

/// # Safety
/// `c` is a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_is_member_ok(
    is_table: bool,
    c: *const F2bCfgColMetaC,
) -> bool {
    // SAFETY: `c` is valid.
    is_member_ok(is_table, &to_cfg_meta(unsafe { &*c }))
}

/// Parses one token of a `measures` option string (`f2b_meas_nm`).
///
/// # Safety
/// `input` is a valid NUL-terminated C string; output pointers are writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_parse_measure_token(
    input: *const c_char,
    name_start_out: *mut usize,
    name_len_out: *mut usize,
    next_off_out: *mut usize,
    has_bins_out: *mut bool,
    cut_out: *mut f64,
) -> bool {
    if input.is_null() {
        return false;
    }
    // SAFETY: `input` is a valid NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(input) }.to_bytes();
    let Some(tok) = parse_measure_token(bytes, 0) else {
        return false;
    };
    // SAFETY: output pointers are writable (`cut_out` holds 2 `f64`s).
    unsafe {
        *name_start_out = tok.name_start;
        *name_len_out = tok.name_len;
        *next_off_out = tok.next_pos;
        *has_bins_out = tok.has_bins;
        *cut_out = tok.cut[0];
        *cut_out.add(1) = tok.cut[1];
    }
    true
}

/// Validates a `measures` option string (`sift_f2b_hook_cfg_validate_opt` kind==2).
///
/// # Safety
/// `val` is null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_validate_measures(
    val: *const c_char,
    max_meas: u32,
) -> bool {
    let bytes = if val.is_null() {
        None
    } else {
        // SAFETY: `val` is a valid NUL-terminated C string.
        Some(unsafe { CStr::from_ptr(val) }.to_bytes())
    };
    validate_measures_option(bytes, max_meas as usize)
}

/// Auto-selects measures and boolean dimensions (`f2b_cfg_auto`).
///
/// # Safety
/// `cols` covers `ncols`; `meas_out` covers `meas_cap`; `dims_out` covers `dims_cap`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_select_auto(
    cols: *const F2bCfgColMetaC,
    ncols: u32,
    member_leaf: i32,
    time_leaf: i32,
    auto_dims: bool,
    auto_meas: bool,
    cur_nmeas: u32,
    cur_ndims: u32,
    meas_cap: u32,
    dims_cap: u32,
    meas_out: *mut i32,
    nmeas_out: *mut u32,
    dims_out: *mut i32,
    ndims_out: *mut u32,
) {
    // SAFETY: `cols` covers `ncols` entries.
    let raw = unsafe { opt_slice(cols, ncols as usize) };
    let metas: Vec<CfgColMeta> = raw.iter().map(to_cfg_meta).collect();
    let sel = select_auto_cfg_cols(
        &metas,
        member_leaf,
        time_leaf,
        auto_dims,
        auto_meas,
        cur_nmeas as usize,
        cur_ndims as usize,
        meas_cap as usize,
        dims_cap as usize,
    );
    // SAFETY: outputs cover declared capacities.
    unsafe {
        if !sel.meas_leaves.is_empty() {
            opt_slice_mut(meas_out, sel.meas_leaves.len()).copy_from_slice(&sel.meas_leaves);
        }
        *nmeas_out = sel.meas_leaves.len() as u32;
        if !sel.bool_dim_leaves.is_empty() {
            opt_slice_mut(dims_out, sel.bool_dim_leaves.len())
                .copy_from_slice(&sel.bool_dim_leaves);
        }
        *ndims_out = sel.bool_dim_leaves.len() as u32;
    }
}

/// Fast-path chunk-flag evaluation for `WHERE col IS [NOT] NULL`.
/// Returns `-1` when chunk must be opened, `0` when no rows match, `1` when all rows match.
pub(crate) fn sift_rs_f2b_cfg_null_filter_fast(chunk_flags: u16, want_null: bool) -> i32 {
    match eval_null_filter_chunk_fast(chunk_flags, want_null) {
        None => -1,
        Some(false) => 0,
        Some(true) => 1,
    }
}

/// Evaluates `f2b_null_match` for one cell. Returns `-1` on invalid tag, `0` false, `1` true.
pub(crate) fn sift_rs_f2b_cfg_null_match(
    col_type: u8,
    is_table: bool,
    want_null: bool,
    is_null: bool,
    tag: u8,
) -> i32 {
    match eval_null_match(col_type, is_table, want_null, is_null, tag) {
        Err(_) => -1,
        Ok(false) => 0,
        Ok(true) => 1,
    }
}

/// Evaluates `WHERE col IS [NOT] NULL` over `nrows` rows.
/// Returns `-1` on invalid tag, `0` when no row survives, `1` when at least one row survives.
///
/// # Safety
/// Non-null slices cover `nrows`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_cfg_null_filter_rows(
    col_type: u8,
    is_table: bool,
    want_null: bool,
    prev_excluded: *const u8,
    row_valid: *const bool,
    row_tags: *const u8,
    nrows: u32,
    excluded_out: *mut u8,
) -> i32 {
    let nr = nrows as usize;
    // SAFETY: slices cover `nr`.
    let (prev, valid, tags, out) = unsafe {
        (
            if prev_excluded.is_null() {
                None
            } else {
                Some(opt_slice(prev_excluded, nr))
            },
            opt_slice(row_valid, nr),
            if row_tags.is_null() {
                None
            } else {
                Some(opt_slice(row_tags, nr))
            },
            opt_slice_mut(excluded_out, nr),
        )
    };
    match apply_null_filter_rows(col_type, is_table, want_null, prev, valid, tags, out) {
        Err(_) => -1,
        Ok(false) => 0,
        Ok(true) => 1,
    }
}
