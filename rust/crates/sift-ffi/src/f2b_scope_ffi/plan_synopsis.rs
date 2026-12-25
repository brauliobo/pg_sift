//! Live Rust FFI implementation replacing `src/col/f2/scope/plan_synopsis.c`,
//! wired directly into `sift_f2_scope_store::plan_synopsis` and `sift_f2_wire::synopses`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::plan_synopsis::{
    PlanSynopsisInput, PlanSynopsisKeyStats, PlanSynopsisLayout, build_plan_synopsis,
};
use sift_f2_wire::caps::SiftDerivedLinkHeader;
use sift_f2_wire::synopses::{
    SIFT_SCOPE_LAYOUT_DIMS, SIFT_SCOPE_LAYOUT_ROLLUPS, SIFT_SCOPE_SYNOPSIS_MAGIC,
    SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS, SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS,
    SIFT_SCOPE_SYNOPSIS_VERSION, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SSYN_HAS_BASE_BINS,
    SIFT_SSYN_HAS_LAYOUT, SIFT_SSYN_HAS_SUMMARY, SIFT_SSYN_MULTI_TOPK, SiftScopeLayoutRollup,
    SiftScopePlanSynopsisHdr, SiftScopePlanSynopsisKey, SiftScopeStampImage,
    scope_synopsis_bloom_test,
};

use crate::ffi_guard;

const SIFT_DERIVED_READY: u8 = 2;
const SCOPE_SYN_CRC_FROM: usize = 16;

/// Exact C ABI layout of `SiftScopePlanSynopsis` (2032 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopePlanSynopsis {
    pub hdr: SiftScopePlanSynopsisHdr,
    pub top_keys: [SiftScopePlanSynopsisKey; SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS],
}

/// Snapshot of metadata extracted from PG `Relation` + `SiftDerivedLedger` + `SiftScopeMeta`
/// by the thin C hook in `f2b_pg_hooks.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPlanSynopsisBuildRaw {
    pub eligible: bool,
    pub ready: bool,
    pub has_root: bool,
    pub has_entity_month: bool,
    pub has_em_day_masks: bool,
    pub has_dsets: bool,
    pub has_map_meas: bool,
    pub has_list_meas: bool,
    pub has_list_cube: bool,
    pub has_base_bins: bool,
    pub base_bins_ok: bool,
    pub clustered: bool,
    pub layout_ok: bool,
    pub njournals: u8,
    pub nrings: u8,
    pub multi_topk: bool,
    pub ndims: u8,
    pub nrollups: u8,
    pub topk: u16,
    pub time_leaf: i16,
    pub ring_leaf: [i16; 3],
    pub dim_leaf: [i16; SIFT_SCOPE_LAYOUT_DIMS],
    pub dim_kind: [u8; SIFT_SCOPE_LAYOUT_DIMS],
    pub rollups: [SiftScopeLayoutRollup; SIFT_SCOPE_LAYOUT_ROLLUPS],
    pub base_bin_meas: u32,
    pub base_bin_cut: [[f64; 2]; SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS],
    pub link_hdr: SiftDerivedLinkHeader,
    pub covered_base_rows: u64,
    pub summary_gen: u64,
    pub schema_hash: u64,
    pub total_granules: u64,
    pub stamps: [SiftScopeStampImage; 3],
    pub nkeys: u32,
    pub keys_ptr: *mut CPlanSynopsisKeyRow,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPlanSynopsisKeyRow {
    pub scope_key: i64,
    pub row_count: u64,
    pub granule_count: u32,
    pub member_count: u32,
    pub time_min: i64,
    pub time_max: i64,
}

use super::pg_leaf::sift_pg_syn_page_meta_ok as sift_f2b_hook_syn_page_meta_ok;
use super::syn_rt::syn_apply as sift_f2b_hook_syn_apply;
use super::syn_rt::syn_collect as sift_f2b_hook_syn_collect;
use super::syn_rt::syn_crc_ok as sift_f2b_hook_syn_crc_ok;
use super::syn_rt::syn_fill_layout_apply as sift_f2b_hook_syn_fill_layout_apply;
use super::syn_rt::syn_links_match as sift_f2b_hook_syn_links_match;
use super::syn_rt::syn_tail_check as sift_f2b_hook_syn_tail_check;

#[inline]
const fn synopsis_bytes(ntop_keys: u16) -> usize {
    size_of::<SiftScopePlanSynopsisHdr>()
        + (ntop_keys as usize) * size_of::<SiftScopePlanSynopsisKey>()
}

/// Replaces `sift_scope_plan_synopsis_decode` (`src/col/f2/scope/plan_synopsis.c`).
///
/// # Safety
/// `meta`, `tail`, and `out` must be valid pointers for their respective sizes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_plan_synopsis_decode(
    meta: *const c_void,
    tail: *const c_void,
    tail_len: usize,
    out: *mut CScopePlanSynopsis,
) -> bool {
    if meta.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller provides writable `out` of size `sizeof(SiftScopePlanSynopsis)`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    let mut hdr = SiftScopePlanSynopsisHdr::default();
    // SAFETY: `sift_f2b_hook_syn_tail_check` is pure header validation (no `ereport`).
    let hdr_ok = unsafe {
        sift_f2b_hook_syn_tail_check(
            meta,
            tail,
            tail_len,
            size_of::<SiftScopePlanSynopsisHdr>(),
            &mut hdr,
        )
    };
    if !hdr_ok
        || hdr.magic != SIFT_SCOPE_SYNOPSIS_MAGIC
        || hdr.version != SIFT_SCOPE_SYNOPSIS_VERSION
        || usize::from(hdr.ntop_keys) > SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS
        || usize::from(hdr.ndims) > SIFT_SCOPE_LAYOUT_DIMS
        || usize::from(hdr.nrollups) > SIFT_SCOPE_LAYOUT_ROLLUPS
        || hdr.nrings > SIFT_SCOPE_TOPK_RINGS_CAP
        || tail_len != synopsis_bytes(hdr.ntop_keys)
    {
        return false;
    }
    // SAFETY: pure derived-links and CRC32C checks (no `ereport`).
    let valid = unsafe {
        sift_f2b_hook_syn_links_match(
            meta,
            hdr.derived_link_gen,
            hdr.derived_link_blk,
            hdr.nderived_links,
        ) && sift_f2b_hook_syn_crc_ok(tail, tail_len, SCOPE_SYN_CRC_FROM, hdr.crc32c)
    };
    if !valid {
        return false;
    }
    // SAFETY: `out` is writable and `tail` has `tail_len == synopsis_bytes(hdr.ntop_keys)`.
    unsafe {
        (*out).hdr = hdr;
        if hdr.ntop_keys > 0 {
            let src = tail.cast::<u8>().add(size_of::<SiftScopePlanSynopsisHdr>());
            ptr::copy_nonoverlapping(
                src.cast::<SiftScopePlanSynopsisKey>(),
                (*out).top_keys.as_mut_ptr(),
                usize::from(hdr.ntop_keys),
            );
        }
    }
    true
}

/// Replaces `sift_scope_plan_synopsis_find_key` (`src/col/f2/scope/plan_synopsis.c`).
///
/// # Safety
/// `syn` must be a valid `const SiftScopePlanSynopsis *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_plan_synopsis_find_key(
    syn: *const CScopePlanSynopsis,
    scope_key: i64,
) -> *const SiftScopePlanSynopsisKey {
    if syn.is_null() {
        return ptr::null();
    }
    // SAFETY: `syn` is a valid pointer and `ntop_keys <= SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS`.
    let syn_ref = unsafe { &*syn };
    let n = usize::from(syn_ref.hdr.ntop_keys).min(SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS);
    let keys = &syn_ref.top_keys[..n];
    match keys.binary_search_by_key(&scope_key, |k| k.scope_key) {
        Ok(idx) => &raw const keys[idx],
        Err(_) => ptr::null(),
    }
}

/// Replaces `sift_scope_plan_synopsis_may_have_key` (`src/col/f2/scope/plan_synopsis.c`).
///
/// # Safety
/// `syn` must be a valid `const SiftScopePlanSynopsis *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_plan_synopsis_may_have_key(
    syn: *const CScopePlanSynopsis,
    scope_key: i64,
) -> bool {
    if syn.is_null() {
        return false;
    }
    // SAFETY: `syn` is valid.
    let hdr = unsafe { &(*syn).hdr };
    if hdr.total_keys == 0 {
        return false;
    }
    // SAFETY: forwards to `sift_scope_plan_synopsis_find_key`.
    if !unsafe { sift_scope_plan_synopsis_find_key(syn, scope_key) }.is_null() {
        return true;
    }
    if hdr.total_keys <= u64::from(hdr.ntop_keys) {
        return false;
    }
    if scope_key < hdr.key_min || scope_key > hdr.key_max {
        return false;
    }
    scope_synopsis_bloom_test(&hdr.key_bloom, scope_key)
}

/// Replaces `sift_scope_plan_synopsis_build` (`src/col/f2/scope/plan_synopsis.c`),
/// delegating Bloom, top-64 selection, and quantile computation to
/// `sift_f2_scope_store::plan_synopsis::build_plan_synopsis`.
///
/// # Safety
/// `index`, `ledger`, `out`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_plan_synopsis_build(
    index: *mut c_void,
    ledger: *const c_void,
    out: *mut CScopePlanSynopsis,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out` is writable.
        unsafe { ptr::write_bytes(out, 0, 1) };
        let mut raw = core::mem::MaybeUninit::<CPlanSynopsisBuildRaw>::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_syn_collect` guards all PG catalog/storage reads in `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_syn_collect(index, ledger, raw.as_mut_ptr(), eb) }
        })?;
        // SAFETY: populated by `sift_f2b_hook_syn_collect`.
        let raw = unsafe { raw.assume_init() };
        if !raw.eligible {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        // SAFETY: write baseline header fields into `out`.
        let out_ref = unsafe { &mut *out };
        out_ref.hdr.magic = SIFT_SCOPE_SYNOPSIS_MAGIC;
        out_ref.hdr.version = SIFT_SCOPE_SYNOPSIS_VERSION;
        out_ref.hdr.link_hdr = raw.link_hdr;
        out_ref.hdr.covered_base_rows = raw.covered_base_rows;
        out_ref.hdr.time_leaf = -1;
        out_ref.hdr.ring_leaf = [-1; 3];
        out_ref.hdr.dim_leaf = [-1; SIFT_SCOPE_LAYOUT_DIMS];
        if !raw.ready || !raw.has_root {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = true };
            return Ok(());
        }

        let keys_slice: &[CPlanSynopsisKeyRow] = if !raw.keys_ptr.is_null() && raw.nkeys > 0 {
            // SAFETY: `sift_f2b_hook_syn_collect` allocated `raw.nkeys` items via `palloc`.
            unsafe { slice::from_raw_parts(raw.keys_ptr, raw.nkeys as usize) }
        } else {
            &[]
        };
        let mut key_stats = Vec::with_capacity(keys_slice.len());
        for k in keys_slice {
            key_stats.push(PlanSynopsisKeyStats {
                scope_key: k.scope_key,
                row_count: k.row_count,
                granule_count: k.granule_count,
                member_count: k.member_count,
                has_time: k.row_count > 0 && k.time_min <= k.time_max,
                time_min: k.time_min,
                time_max: k.time_max,
            });
        }
        if !raw.keys_ptr.is_null() {
            // SAFETY: `raw.keys_ptr` was allocated by PG `palloc`.
            unsafe { super::host_pfree(raw.keys_ptr.cast::<c_void>()) };
        }

        let mut ring_leaves = Vec::new();
        if raw.multi_topk {
            for q in 1..(usize::from(raw.nrings).min(usize::from(SIFT_SCOPE_TOPK_RINGS_CAP))) {
                ring_leaves.push(raw.ring_leaf[q - 1]);
            }
        }
        let mut dim_leaves = Vec::new();
        let mut rollups = Vec::new();
        if raw.layout_ok {
            for d in 0..usize::from(raw.ndims) {
                dim_leaves.push((raw.dim_leaf[d], raw.dim_kind[d]));
            }
            for r in 0..usize::from(raw.nrollups) {
                rollups.push(raw.rollups[r]);
            }
        }

        let input = PlanSynopsisInput {
            derived_link_gen: 0,
            derived_link_blk: 0,
            nderived_links: 0,
            link_hdr: raw.link_hdr,
            summary_gen: raw.summary_gen,
            covered_base_rows: raw.covered_base_rows,
            schema_hash: raw.schema_hash,
            total_granules: raw.total_granules,
            njournals: raw.njournals,
            stamps: raw.stamps,
            layout: PlanSynopsisLayout {
                has_entity_month: raw.has_entity_month,
                has_em_day_masks: raw.has_em_day_masks,
                has_dsets: raw.has_dsets,
                has_map_meas: raw.has_map_meas,
                has_list_meas: raw.has_list_meas,
                has_list_cube: raw.has_list_cube,
                clustered: raw.clustered,
                topk: raw.topk,
                time_leaf: raw.time_leaf,
                ring_leaves,
                dim_leaves,
                rollups,
                base_bin_meas: if raw.has_base_bins && raw.base_bins_ok {
                    raw.base_bin_meas
                } else {
                    0
                },
                base_bin_cut: raw.base_bin_cut,
            },
            keys: key_stats,
        };
        let built = build_plan_synopsis(&input);

        out_ref.hdr = built.hdr;
        if raw.has_base_bins {
            out_ref.hdr.flags |= SIFT_SSYN_HAS_BASE_BINS;
        }
        if !raw.layout_ok {
            out_ref.hdr.flags &= !SIFT_SSYN_HAS_LAYOUT;
            out_ref.hdr.ndims = 0;
            out_ref.hdr.nrollups = 0;
        }
        out_ref.hdr.nrings = raw.nrings;
        if raw.multi_topk {
            out_ref.hdr.flags |= SIFT_SSYN_MULTI_TOPK;
            out_ref.hdr.ring_leaf = raw.ring_leaf;
        }
        if raw.has_base_bins && raw.base_bins_ok {
            out_ref.hdr.base_bin_meas = raw.base_bin_meas;
            out_ref.hdr.base_bin_cut = raw.base_bin_cut;
        }
        for (i, k) in built
            .top_keys
            .iter()
            .take(SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS)
            .enumerate()
        {
            out_ref.top_keys[i] = *k;
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Replaces `sift_scope_plan_synopsis_apply` (`src/col/f2/scope/plan_synopsis.c`).
///
/// # Safety
/// `page` and `err` must be valid; `syn` may be null when `has_syn` is false.
pub(crate) unsafe fn sift_rs_f2b_plan_synopsis_apply(
    page: *mut c_void,
    syn: *const CScopePlanSynopsis,
    has_syn: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pure header check on `page`.
        let page_ok = unsafe { sift_f2b_hook_syn_page_meta_ok(page) };
        let ntop = if syn.is_null() {
            0
        } else {
            // SAFETY: `syn` is non-null.
            unsafe { (*syn).hdr.ntop_keys }
        };
        let valid = has_syn
            && !syn.is_null()
            && page_ok
            && usize::from(ntop) <= SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS;
        let syn_bytes = if valid { synopsis_bytes(ntop) } else { 0 };
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_syn_apply` guards tail apply in `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_syn_apply(
                    page,
                    syn,
                    syn_bytes,
                    valid,
                    12, // offsetof(SiftScopePlanSynopsisHdr, crc32c)
                    SCOPE_SYN_CRC_FROM,
                    eb,
                )
            }
        })
    })
}

/// Replaces `sift_scope_plan_synopsis_read_meta` (`src/col/f2/scope/plan_synopsis.c`).
///
/// # Safety
/// `index`, `meta_out`, and `err` must be valid; `syn_out`/`has_syn_out` may be null.
pub(crate) unsafe fn sift_rs_f2b_plan_synopsis_read_meta(
    index: *mut c_void,
    syn_out: *mut CScopePlanSynopsis,
    has_syn_out: *mut bool,
    meta_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut raw_syn = core::mem::MaybeUninit::<CScopePlanSynopsis>::zeroed();
        let mut tlen = 0usize;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_syn_read_meta` guards Block 0 read in `SIFT_HOST_TRY`.
            unsafe {
                super::pg_leaf::sift_pg_col_meta_read_tail(
                    index,
                    raw_syn.as_mut_ptr().cast(),
                    size_of::<CScopePlanSynopsis>(),
                    &mut tlen,
                    meta_out,
                    eb,
                )
            }
        })?;
        let ok = if !syn_out.is_null() && tlen > 0 {
            // SAFETY: `meta_out` and `raw_syn` are initialized.
            unsafe {
                sift_scope_plan_synopsis_decode(
                    meta_out,
                    raw_syn.as_ptr().cast::<c_void>(),
                    tlen,
                    syn_out,
                )
            }
        } else {
            false
        };
        if !has_syn_out.is_null() {
            // SAFETY: `has_syn_out` is writable.
            unsafe { *has_syn_out = ok };
        }
        Ok(())
    })
}

/// Replaces `sift_scope_plan_synopsis_fill_layout` (`src/col/f2/scope/plan_synopsis.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_plan_synopsis_fill_layout(
    rel: *mut c_void,
    owner: *mut c_void,
    store: *const c_void,
    time_leaf: i32,
    dims_layout: *mut c_void,
    has_base_bins: *mut bool,
    base_bins: *mut c_void,
    summary_gen: *mut u64,
    topk: *mut i32,
    rings: *mut *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut syn = core::mem::MaybeUninit::<CScopePlanSynopsis>::zeroed();
        let mut has_syn = false;
        let mut meta_buf = [0u64; 64];
        crate::guard::host_try(|eb| {
            // SAFETY: reads Block 0 tail via our own `sift_rs_f2b_plan_synopsis_read_meta`.
            unsafe {
                sift_rs_f2b_plan_synopsis_read_meta(
                    owner,
                    syn.as_mut_ptr(),
                    &mut has_syn,
                    meta_buf.as_mut_ptr().cast::<c_void>(),
                    eb,
                )
            }
        })?;
        // SAFETY: `syn` was zero-initialized and populated if `has_syn`.
        let syn = unsafe { syn.assume_init() };
        if !has_syn
            || (syn.hdr.flags & SIFT_SSYN_HAS_SUMMARY) == 0
            || (syn.hdr.flags & SIFT_SSYN_HAS_LAYOUT) == 0
            || syn.hdr.link_hdr.derived_state != SIFT_DERIVED_READY
        {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_syn_fill_layout_apply` guards PG bitmapset/layout writes.
            unsafe {
                sift_f2b_hook_syn_fill_layout_apply(
                    rel,
                    owner,
                    store,
                    time_leaf,
                    &raw const syn,
                    dims_layout,
                    has_base_bins,
                    base_bins,
                    summary_gen,
                    topk,
                    rings,
                    &mut ok,
                    eb,
                )
            }
        })?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}
