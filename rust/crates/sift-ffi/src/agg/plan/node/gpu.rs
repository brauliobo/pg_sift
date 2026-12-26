//! Thin C-ABI shim for `src/agg/gpu.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_vexpr::gpu_ops`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::gpu_ops::{
    CpuGranule, TopkItemInput, bin_shift_base, build_device_topk, cmp_op_from_strategy,
    compare_vec_type, dedup_covered_gens, device_shape_ok, domain_of, in_list_domain_ok,
    is_text_oid, lookup_cpu_granule, partition_covered_rows, slot_of_leaf, topn_forced,
    topn_shape_ok, vec_type_of, zone_domain,
};
use sift_gpu::vk_types::SIFT_VK_RETRY_WORDS;

use crate::agg::plan::common::write_opt;
use crate::guard::{opt_slice, opt_slice_mut};

static EMPTY_RETRY_MASK: [u64; SIFT_VK_RETRY_WORDS] = [0u64; SIFT_VK_RETRY_WORDS];

/// C-ABI transfer struct for one top-K sort item (`device_topk`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuTopkItem {
    pub pos: c_int,
    pub agg_kind: u32,
    pub key_is_text: bool,
    pub collid_valid_c: bool,
    pub ordering_ok: bool,
    pub cmptype: c_int,
    pub nulls_first: bool,
}

impl From<CGpuTopkItem> for TopkItemInput {
    fn from(it: CGpuTopkItem) -> Self {
        Self {
            pos: it.pos,
            agg_kind: it.agg_kind,
            key_is_text: it.key_is_text,
            collid_valid_c: it.collid_valid_c,
            ordering_ok: it.ordering_ok,
            cmptype: it.cmptype,
            nulls_first: it.nulls_first,
        }
    }
}

/// C-ABI transfer struct for `SiftVkTopk` result (`device_topk`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuVkTopk {
    pub k: u32,
    pub ncomp: u32,
    pub comp: [u32; 2],
    pub cover: bool,
}

/// C-ABI transfer struct for one raw covered granule (`covered_rows`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuRawGranule {
    pub gen_id: u64,
    pub granule: u32,
    pub mask: *const u64,
}

/// Returns whether a `SiftAggSpec` satisfies GPU device shape constraints.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_gpu_device_shape(
    gpu_mode: c_int,
    nderive: c_int,
    has_vqual: bool,
    nsets: c_int,
    nfuncs: c_int,
    naggs: c_int,
    has_jsonqual: bool,
    all_keys_plain: bool,
    all_aggs_plain: bool,
) -> bool {
    device_shape_ok(
        gpu_mode,
        nderive,
        has_vqual,
        nsets,
        nfuncs,
        naggs,
        has_jsonqual,
        all_keys_plain,
        all_aggs_plain,
    )
}

/// Checks `topn_shape` for GPU top-N.
pub(crate) fn sift_rs_gpu_topn_shape(nkeys: c_int, with_ties: bool, key0_typid: u32) -> bool {
    topn_shape_ok(nkeys, with_ties, key0_typid)
}

/// Checks `sift_agg_gpu_topn_forced`.
pub(crate) fn sift_rs_gpu_topn_forced(
    gpu_mode: c_int,
    nkeys: c_int,
    with_ties: bool,
    key0_typid: u32,
) -> bool {
    topn_forced(gpu_mode, nkeys, with_ties, key0_typid)
}

/// Returns `SiftVecType` for a GPU expression column OID.
pub(crate) fn sift_rs_gpu_vec_type(typid: u32) -> u32 {
    vec_type_of(typid)
}

/// Returns whether `typid` is a zone-testable integer/date/timestamp domain.
pub(crate) fn sift_rs_gpu_zone_domain(typid: u32) -> bool {
    zone_domain(domain_of(typid))
}

/// Returns whether `typid` is `TEXTOID` or `VARCHAROID`.
pub(crate) fn sift_rs_gpu_is_text(typid: u32) -> bool {
    is_text_oid(typid)
}

/// Maps PG btree strategy (and negator strategy) to `SCMP_*` or `-1`.
pub(crate) fn sift_rs_gpu_cmp_op(strat: c_int, neg_strat: c_int) -> c_int {
    cmp_op_from_strategy(strat, neg_strat)
}

/// Checks comparison domain compatibility and writes the widened `SiftVecType` to `type_out`.
///
/// # Safety
/// `type_out` must be a valid writable pointer when non-null.
pub(crate) unsafe fn sift_rs_gpu_compare_type(
    var_typid: u32,
    const_typid: u32,
    cmp: c_int,
    type_out: *mut u32,
) -> bool {
    let Some(vt) = compare_vec_type(var_typid, const_typid, cmp) else {
        return false;
    };
    // SAFETY: `type_out` is valid when non-null.
    unsafe { write_opt(type_out, vt) };
    true
}

/// Returns whether an `IN` list is eligible on the device.
pub(crate) fn sift_rs_gpu_in_list_ok(var_typid: u32, elem_typid: u32, nin: c_int) -> bool {
    in_list_domain_ok(var_typid, elem_typid, nin.max(0) as usize)
}

/// Computes `base` for GPU `date_bin` compilation (`compile_bin`).
///
/// # Safety
/// `base_out` must be a valid writable pointer when non-null.
pub(crate) unsafe fn sift_rs_gpu_bin_base(
    date_source: bool,
    stride_us: i64,
    origin: i64,
    base_out: *mut i64,
) -> bool {
    let Some(base) = bin_shift_base(date_source, stride_us, origin) else {
        return false;
    };
    // SAFETY: `base_out` is valid when non-null.
    unsafe { write_opt(base_out, base) };
    true
}

/// Allocates or finds the device column slot for `leaf` (`slot_of_attno`).
///
/// # Safety
/// `leaves` covers `max_cols`; `ncols` is a valid writable pointer.
pub(crate) unsafe fn sift_rs_gpu_slot_of_leaf(
    leaves: *mut c_int,
    ncols: *mut c_int,
    max_cols: c_int,
    leaf: c_int,
) -> c_int {
    // SAFETY: `ncols` is validated before dereferencing.
    let Some(nc_ref) = (unsafe { ncols.as_mut() }) else {
        return -1;
    };
    let cap = max_cols.max(0) as usize;
    // SAFETY: `leaves` covers `cap` entries.
    let buf = unsafe { opt_slice_mut(leaves, cap) };
    let mut n = (*nc_ref).max(0) as usize;
    let Some(slot) = slot_of_leaf(buf, &mut n, leaf) else {
        return -1;
    };
    *nc_ref = n as c_int;
    slot as c_int
}

/// Computes `SiftVkTopk` descriptor (`device_topk`).
///
/// # Safety
/// `items` covers `nitems` entries; `out` is a valid writable pointer.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_gpu_device_topk(
    having: bool,
    topk: u32,
    ntopk: c_int,
    nkeys: c_int,
    naggs: c_int,
    items: *const CGpuTopkItem,
    nitems: c_int,
    out: *mut CGpuVkTopk,
) {
    let n = nitems.max(0) as usize;
    // SAFETY: `items` covers `n` entries.
    let raw = unsafe { opt_slice(items, n) };
    let safe_items: Vec<TopkItemInput> = raw.iter().copied().map(TopkItemInput::from).collect();
    let res = build_device_topk(having, topk, ntopk, nkeys, naggs, &safe_items);
    // SAFETY: `out` is valid when non-null.
    unsafe {
        write_opt(
            out,
            CGpuVkTopk {
                k: res.k,
                ncomp: res.ncomp,
                comp: res.comp,
                cover: res.cover,
            },
        );
    }
}

/// Sorts and deduplicates `gens[..ngran]` in place; returns deduplicated count (`covered_gens`).
///
/// # Safety
/// `gens` covers `ngran` writable `u64` entries.
pub(crate) unsafe fn sift_rs_gpu_dedup_gens(gens: *mut u64, ngran: u32) -> c_int {
    let n = ngran as usize;
    // SAFETY: `gens` covers `n` writable entries.
    let buf = unsafe { opt_slice_mut(gens, n) };
    let mut v = buf.to_vec();
    dedup_covered_gens(&mut v);
    buf[..v.len()].copy_from_slice(&v);
    v.len() as c_int
}

/// Builds the owned Rust `Vec<CpuGranule>` lookup table for partial GPU retry masks and writes
/// fully-covered generation IDs to `skip_out[..*nskip_out]`.
///
/// # Safety
/// `raw` covers `ngran`; `skip_out` covers `ngran`; `nskip_out` is valid.
pub(crate) unsafe fn sift_rs_gpu_build_cpu_rows(
    raw: *const CGpuRawGranule,
    ngran: u32,
    skip_out: *mut u64,
    nskip_out: *mut c_int,
) -> *mut c_void {
    let n = ngran as usize;
    // SAFETY: `raw` and `skip_out` cover `n` entries.
    let (src, dst) = unsafe { (opt_slice(raw, n), opt_slice_mut(skip_out, n)) };
    let grans: Vec<CpuGranule> = src
        .iter()
        .map(|g| CpuGranule {
            gen_id: g.gen_id,
            granule: g.granule,
            mask_ptr: g.mask as usize,
        })
        .collect();
    let (skip, partial) = partition_covered_rows(grans);
    let copy_n = skip.len().min(dst.len());
    dst[..copy_n].copy_from_slice(&skip[..copy_n]);
    // SAFETY: `nskip_out` is valid when non-null.
    unsafe { write_opt(nskip_out, copy_n as c_int) };
    Box::into_raw(Box::new(partial)).cast::<c_void>()
}

/// Drops a `Vec<CpuGranule>` allocated by `sift_rs_gpu_build_cpu_rows`.
///
/// # Safety
/// `ptr` must be null or a pointer returned by `sift_rs_gpu_build_cpu_rows`.
pub(crate) unsafe extern "C" fn sift_rs_gpu_drop_cpu_rows(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` came from `Box::into_raw(Box::new(Vec<CpuGranule>))`.
        unsafe { drop(Box::from_raw(ptr.cast::<Vec<CpuGranule>>())) };
    }
}

/// `SiftScanRowMask.rows` callback backed by safe Rust binary search (`cpu_rows`).
///
/// # Safety
/// `arg` must be a valid pointer returned by `sift_rs_gpu_build_cpu_rows`.
pub(crate) unsafe extern "C" fn sift_rs_gpu_cpu_rows_cb(
    arg: *const c_void,
    gen_id: u64,
    granule: u32,
) -> *const u64 {
    if arg.is_null() {
        return ptr::null();
    }
    // SAFETY: `arg` points to a live `Vec<CpuGranule>`.
    let partial = unsafe { &*arg.cast::<Vec<CpuGranule>>() };
    match lookup_cpu_granule(partial, gen_id, granule) {
        None => ptr::null(),
        Some(0) => EMPTY_RETRY_MASK.as_ptr(),
        Some(p) => p as *const u64,
    }
}
