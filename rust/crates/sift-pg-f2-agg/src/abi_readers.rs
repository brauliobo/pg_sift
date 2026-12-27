//! Direct `#[repr(C)]` ABI field readers and zero-bounce Rust-to-Rust wrappers for `f2e_f2agg_ffi`.

use core::ffi::c_void;
use core::ptr;

use sift_abi::SiftErrBuf;

use crate::preagg::{elem_month, filter};
use crate::source::totals;
use crate::stats::colstat;

/// Direct ABI field readers for Format 2 descriptors (`SiftGranuleDesc`, `SiftSecDirEntry`,
/// `SiftPart`, `SiftPartDesc`, `SiftPartitionEntry`), eliminating C getter trampolines.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn gd_nrows(gd: *const c_void) -> u32 {
    // SAFETY: caller passes a valid `SiftGranuleDesc` pointer.
    unsafe { (*gd.cast::<sift_abi::ffi::CSiftGranuleDesc>()).nrows as u32 }
}

/// Reads `gds[idx].nrows` directly from a `SiftGranuleDesc` array.
///
/// # Safety
/// `gds` must point to at least `idx + 1` valid `SiftGranuleDesc` entries.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn gds_nrows(gds: *const c_void, idx: u32) -> u32 {
    // SAFETY: caller guarantees `idx` is in bounds of `gds`.
    unsafe {
        (*gds
            .cast::<sift_abi::ffi::CSiftGranuleDesc>()
            .add(idx as usize))
        .nrows as u32
    }
}

/// Reads `zs->len` directly from a `SiftSecDirEntry`.
///
/// # Safety
/// `zs` must be a valid `SiftSecDirEntry` pointer.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn sec_len(zs: *const c_void) -> u64 {
    // SAFETY: caller passes a valid `SiftSecDirEntry` pointer.
    unsafe { (*zs.cast::<sift_abi::ffi::CSiftSecDirEntry>()).len }
}

/// Reads `(part->hdr.ncols, part->hdr.ngranules)` directly from a `SiftPart`.
///
/// # Safety
/// `part` must be a valid `SiftPart` pointer (starts with `SiftPartHeaderData` at offset 0).
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_hdr_dims(part: *const c_void) -> (u32, u32) {
    // SAFETY: `SiftPart.hdr` (`SiftPartHeaderData`) is at offset 0 of `SiftPart`.
    let hdr = unsafe { &*part.cast::<sift_pg_f2_storage::storage::abi::base::CPartHeaderData>() };
    (hdr.ncols as u32, hdr.ngranules)
}

/// Reads `desc->part_gen` directly from a `SiftPartDesc`.
///
/// # Safety
/// `desc` must be a valid `SiftPartDesc` pointer.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn desc_part_gen(desc: *const c_void) -> u64 {
    // SAFETY: caller passes a valid `SiftPartDesc` pointer.
    unsafe { (*desc.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc>()).part_gen }
}

/// Reads `desc->ngranules` directly from a `SiftPartDesc`.
///
/// # Safety
/// `desc` must be a valid `SiftPartDesc` pointer.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn desc_ngranules(desc: *const c_void) -> u32 {
    // SAFETY: caller passes a valid `SiftPartDesc` pointer.
    unsafe { (*desc.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc>()).ngranules }
}

/// Reads `desc->section_flags` directly from a `SiftPartDesc`.
///
/// # Safety
/// `desc` must be a valid `SiftPartDesc` pointer.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn desc_section_flags(desc: *const c_void) -> u32 {
    // SAFETY: caller passes a valid `SiftPartDesc` pointer.
    unsafe {
        (*desc.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc>()).section_flags
    }
}

/// Copies `e->key_lo` and `e->key_hi` directly from a `SiftPartitionEntry`.
///
/// # Safety
/// `e` must be a valid `SiftPartitionEntry` pointer; `lo` and `hi` must be writable 40-byte buffers.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn entry_key_bounds(e: *const c_void, lo: *mut u8, hi: *mut u8) {
    // SAFETY: caller guarantees valid `SiftPartitionEntry` and 40-byte output buffers.
    unsafe {
        let ent = &*e.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartitionEntry>();
        ptr::copy_nonoverlapping(ent.key_lo.as_ptr(), lo, ent.key_lo.len());
        ptr::copy_nonoverlapping(ent.key_hi.as_ptr(), hi, ent.key_hi.len());
    }
}

/// Pure-Rust time-bound zone safety check (`sift_plan_ir::agg2_time_bounds::time_bound_zone_safe`).
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn time_bound_zone_safe(
    safe_type: u32,
    safe_allow_inf: bool,
    safe_lo: i64,
    safe_hi: i64,
    zmin: i64,
    zmax: i64,
) -> bool {
    sift_plan_ir::agg2_time_bounds::time_bound_zone_safe(
        safe_type,
        true,
        safe_allow_inf,
        safe_lo,
        safe_hi,
        zmin,
        zmax,
    )
}

/// Returns the L0 slab/tail block of a `CSiftPartitionEntry`, or `u32::MAX` when absent.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) const fn partentry_l0_blk(
    e: &sift_pg_f2_storage::storage::abi::structs::CSiftPartitionEntry,
) -> u32 {
    if (e.flags & sift_f2_manifest::SIFT_PARTENTRY_TAIL_BACKED) != 0 {
        e.pend_del_blk
    } else {
        e.l0_slab_blk
    }
}

/// Direct `SiftStarDim` accessors eliminating `sift_f2e_pg_rdim_*` & `sift_f2e_pg_star_dim_*` C hooks.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn rdim_nrng(dim: *const c_void) -> u32 {
    // SAFETY: caller guarantees `dim` is a valid `SiftStarDim`.
    unsafe { (*dim.cast::<sift_pg_agg_plan::plan::abi::star::CSiftStarDim>()).nrng }
}

/// Reads `dim->rng_ord[r]`.
///
/// # Safety
/// `dim` must be a valid `SiftStarDim` with `r < dim->nrng`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn rdim_ord(dim: *const c_void, r: u32) -> u32 {
    // SAFETY: caller guarantees `dim` is valid and `r` is in bounds.
    unsafe {
        *(*dim.cast::<sift_pg_agg_plan::plan::abi::star::CSiftStarDim>())
            .rng_ord
            .add(r as usize)
    }
}

/// Reads `dim->rng_disjoint`.
///
/// # Safety
/// `dim` must be a valid `SiftStarDim`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn rdim_disjoint(dim: *const c_void) -> bool {
    // SAFETY: caller guarantees `dim` is a valid `SiftStarDim`.
    unsafe { (*dim.cast::<sift_pg_agg_plan::plan::abi::star::CSiftStarDim>()).rng_disjoint }
}

/// Reads `dim->shape.pcls[pay]`.
///
/// # Safety
/// `dim` must be a valid `SiftStarDim` and `pay` in bounds of `pcls`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn rdim_pcls(dim: *const c_void, pay: core::ffi::c_int) -> u32 {
    // SAFETY: caller guarantees `dim` is valid and `pay` is in bounds.
    unsafe {
        (*dim.cast::<sift_pg_agg_plan::plan::abi::star::CSiftStarDim>())
            .shape
            .pcls[pay as usize]
    }
}

/// Initializes a sub-range `SiftStarDim` copy directly in Rust.
///
/// # Safety
/// `orig` and `sub_out` must point to valid `SiftStarDim` structs.
#[cfg(feature = "host-pg")]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rdim_init_sub(
    orig: *const c_void,
    sub_out: *mut c_void,
    nrng: u32,
    sz: u32,
    ord_buf: *mut u32,
    lo_buf: *mut i64,
    hi_buf: *mut i64,
    max_buf: *mut i64,
    disjoint: bool,
    hull_min: i64,
    hull_max: i64,
) {
    use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
    // SAFETY: caller guarantees `orig` is readable and `sub_out` is writable.
    unsafe {
        let dst = &mut *sub_out.cast::<CSiftStarDim>();
        *dst = *orig.cast::<CSiftStarDim>();
        dst.shape.lo_inc = true;
        dst.shape.hi_inc = true;
        dst.nrng = nrng;
        dst.rng_size = sz;
        dst.rng_ord = ord_buf;
        dst.rng_lo = lo_buf;
        dst.rng_hi = hi_buf;
        dst.rng_max = max_buf;
        dst.rng_disjoint = disjoint;
        dst.hull_min = hull_min;
        dst.hull_max = hull_max;
    }
}

/// Probes integer `key` against a `SiftStarDim` (dense bitmap or open-addressed hash).
///
/// # Safety
/// `dim_p` must be null or a valid finished `SiftStarDim`.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn star_dim_has(dim_p: *const c_void, key: i64) -> bool {
    use sift_pg_agg_plan::plan::abi::star::{CSiftStarDim, star_mix64};
    if dim_p.is_null() {
        return false;
    }
    // SAFETY: `dim_p` is a valid `SiftStarDim`.
    let dim = unsafe { &*dim_p.cast::<CSiftStarDim>() };
    if dim.nrows == 0 {
        return false;
    }
    if dim.dense {
        let off = (key as u64).wrapping_sub(dim.dbase as u64);
        if off >= u64::from(dim.dcap) || dim.dhas.is_null() {
            return false;
        }
        // SAFETY: `off < dcap` within `dhas`.
        return ((unsafe { *dim.dhas.add((off >> 6) as usize) } >> (off & 63)) & 1) != 0;
    }
    let h = star_mix64(star_mix64(key as u64));
    let mask = dim.ht_cap.wrapping_sub(1);
    let mut slot = (h as u32) & mask;
    loop {
        // SAFETY: `slot < ht_cap`.
        let head = unsafe { *dim.head.add(slot as usize) };
        if head == 0 {
            return false;
        }
        let r0 = (head - 1) as usize;
        // SAFETY: `r0 < nrows`.
        if unsafe { *dim.null[0].add(r0) == 0 && *dim.col[0].add(r0) == key as u64 } {
            return true;
        }
        slot = slot.wrapping_add(1) & mask;
    }
}

/// Checks that all keys of `dim_p` are `SSC_INT` and keys `1..` map to `slot`.
///
/// # Safety
/// `dim_p` must be a valid `SiftStarDim` and `fslots` valid for `dim->shape.nkeys`.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn star_dim_int_keys_ok(
    dim_p: *const c_void,
    fslots: *const core::ffi::c_int,
    slot: core::ffi::c_int,
) -> bool {
    use sift_pg_agg_plan::plan::abi::star::{CSiftStarDim, SSC_INT};
    // SAFETY: `dim_p` is valid.
    let dim = unsafe { &*dim_p.cast::<CSiftStarDim>() };
    if dim.shape.nkeys < 1 || dim.shape.kcls[0] != SSC_INT {
        return false;
    }
    for k in 1..(dim.shape.nkeys as usize) {
        // SAFETY: `k < nkeys` within `fslots` and `kcls`.
        if unsafe { *fslots.add(k) } != slot || dim.shape.kcls[k] != SSC_INT {
            return false;
        }
    }
    true
}

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) fn sift_f2e_pg_part_read_sec(
        rel: *mut c_void,
        part: *const c_void,
        zs: *const c_void,
        off: u64,
        len: u64,
        dst: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> bool;
}

/// Reads a single `SiftZone` for `(leaf, g)` via `sift_f2e_pg_part_read_sec`.
///
/// # Safety
/// `rel`, `part`, `zs`, `out` must be valid pointers.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn read_zone_at(
    rel: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    leaf: core::ffi::c_int,
    g: u32,
    out: *mut sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone,
) -> bool {
    if zs.is_null() || leaf < 0 {
        return false;
    }
    // SAFETY: `part` and `zs` are valid.
    let (ncols, ng) = unsafe { part_hdr_dims(part) };
    let zsz =
        core::mem::size_of::<sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone>() as u64;
    if (leaf as u32) >= ncols || g >= ng {
        return false;
    }
    // SAFETY: `zs` is valid.
    if unsafe { sec_len(zs) } != u64::from(ncols) * u64::from(ng) * zsz {
        return false;
    }
    let off = (u64::from(leaf as u32) * u64::from(ng) + u64::from(g)) * zsz;
    // SAFETY: guarded PG section read into `out`.
    unsafe {
        sift_f2e_pg_part_read_sec(
            rel,
            part,
            zs,
            off,
            zsz,
            out.cast(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}

/// Reads a single granule zone `(phys, o->g)` using `sift_part_section` + `read_zone_at`.
///
/// # Safety
/// `o` and `zv_out` must be valid pointers.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn part_read_gran_zone(
    o: *const elem_month::CSiftF2GranOffer,
    phys: core::ffi::c_int,
    zv_out: *mut sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone,
) -> bool {
    use sift_pg_f2_storage::consts::SEC_ZONES;
    // SAFETY: `o` is a valid `CSiftF2GranOffer`.
    let or = unsafe { &*o };
    // SAFETY: `or.part` is a valid `SiftPart`.
    let zs = unsafe {
        sift_pg_f2_storage::storage::part::base::read::sift_part_section(or.part, SEC_ZONES)
    };
    // SAFETY: `or.rel`, `or.part`, `zs`, `zv_out` are valid.
    unsafe { read_zone_at(or.rel, or.part, zs.cast(), phys, or.g, zv_out) }
}

/// Checks whether `o->part` has a valid `SEC_ZONES` section matching `ncols * ng * sizeof(SiftZone)`.
///
/// # Safety
/// `o` must be a valid `CSiftF2GranOffer`.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn residual_has_zones_sec(o: *const elem_month::CSiftF2GranOffer) -> bool {
    use sift_pg_f2_storage::consts::SEC_ZONES;
    // SAFETY: `o` is valid.
    let or = unsafe { &*o };
    // SAFETY: `or.part` is valid.
    let zs = unsafe {
        sift_pg_f2_storage::storage::part::base::read::sift_part_section(or.part, SEC_ZONES)
    };
    if zs.is_null() {
        return false;
    }
    // SAFETY: `or.part` and `zs` are valid.
    let (ncols, ng) = unsafe { part_hdr_dims(or.part) };
    let zsz =
        core::mem::size_of::<sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone>() as u64;
    // SAFETY: `zs` is non-null.
    unsafe { sec_len(zs.cast()) == u64::from(ncols) * u64::from(ng) * zsz }
}

/// Direct `SiftAggSpec` / `SiftAggCall` readers eliminating `sift_f2e_pg_*_spec_*` C hooks.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn spec_count_star_simple(
    spec_p: *const c_void,
    constant_groups_out: *mut bool,
) -> bool {
    use sift_abi::agg::SAGG_COUNT_STAR;
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` is a valid `SiftAggSpec`.
    let s = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    // SAFETY: `constant_groups_out` is writable.
    unsafe { *constant_groups_out = s.constant_groups };
    if s.nkeys != 0 || s.naggs != 1 || !s.vqual.is_null() || !s.ext.is_null() {
        return false;
    }
    // SAFETY: `s.naggs == 1`, so `s.agg` has at least 1 entry.
    let a0 = unsafe { &*s.agg };
    a0.kind == SAGG_COUNT_STAR && a0.fclause == 0
}

/// Checks `spec` eligibility for `agg_totals` directly via `CSiftAggSpec`.
///
/// # Safety
/// `spec_p`, `naggs_out`, and `constant_groups_out` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn totals_spec_header(
    spec_p: *const c_void,
    naggs_out: *mut core::ffi::c_int,
    constant_groups_out: *mut bool,
) -> bool {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` is valid.
    let s = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    // SAFETY: outputs are valid.
    unsafe {
        *naggs_out = s.naggs;
        *constant_groups_out = s.constant_groups;
    }
    s.naggs > 0
        && s.vqual.is_null()
        && s.nkeys == 0
        && s.nsets == 0
        && s.nbins == 0
        && s.nfilters == 0
        && s.nderive == 0
        && !s.affine
        && s.ext.is_null()
        && s.scope_weights.is_null()
}

/// Reads `SiftAggSpec::agg[j]` into `CTotalsAggInfo`.
///
/// # Safety
/// `spec_p` and `out` must be valid and `0 <= j < spec.naggs`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn totals_spec_agg(
    spec_p: *const c_void,
    j: core::ffi::c_int,
    out: *mut totals::CTotalsAggInfo,
) {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` and `j` are in bounds.
    let a = unsafe { &*(*spec_p.cast::<CSiftAggSpec>()).agg.add(j as usize) };
    // SAFETY: `out` is writable.
    unsafe {
        *out = totals::CTotalsAggInfo {
            kind: a.kind,
            fclause: a.fclause as u32,
            nxcols: a.nxcols,
            derive: a.arg.derive,
            jleaf: a.arg.jleaf,
            attno: a.arg.attno as i16,
            typid: a.arg.typid,
            scale: a.arg.scale,
        };
    }
}

/// Reads `SiftAggSpec` header fields for `colstat.rs`.
///
/// # Safety
/// `spec_p` and `out` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn colstat_spec_info(spec_p: *const c_void, out: *mut colstat::CColstatSpecInfo) {
    use sift_abi::agg::SAGG_COUNT_STAR;
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` is valid.
    let s = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    let plain = s.naggs > 0
        && s.vqual.is_null()
        && s.nkeys == 0
        && s.nsets == 0
        && s.nbins == 0
        && s.nfilters == 0
        && s.nderive == 0
        && !s.affine
        && s.ext.is_null()
        && !s.constant_groups;
    let mut count_only = true;
    for a in unsafe { sift_pg_base::guard::opt_slice(s.agg, s.naggs.max(0) as usize) } {
        if a.kind != SAGG_COUNT_STAR {
            count_only = false;
            break;
        }
    }
    // SAFETY: `out` is writable.
    unsafe {
        *out = colstat::CColstatSpecInfo {
            plain,
            naggs: s.naggs,
            count_only,
        };
    }
}

/// Reads `SiftAggSpec::agg[j]` for `colstat.rs`.
///
/// # Safety
/// `spec_p` and `out` must be valid and `0 <= j < spec.naggs`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn colstat_agg_info(
    spec_p: *const c_void,
    j: core::ffi::c_int,
    out: *mut colstat::CColstatAggInfo,
) {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` and `j` are in bounds.
    let a = unsafe { &*(*spec_p.cast::<CSiftAggSpec>()).agg.add(j as usize) };
    // SAFETY: `out` is writable.
    unsafe {
        *out = colstat::CColstatAggInfo {
            kind: a.kind,
            fclause: a.fclause as u32,
            nxcols: a.nxcols,
            derive: a.arg.derive,
            jleaf: a.arg.jleaf,
            scale: a.arg.scale,
            typid: a.arg.typid,
            attno: a.arg.attno as i16,
            agg_class: sift_pg_agg_exec::compat::agg1_exec_ffi::agg_class_of_oid(a.arg.typid),
        };
    }
}

/// Reads `nfcols`, `nfilters`, `ndims` from `SiftAggSpec`.
///
/// # Safety
/// `spec_p` and output pointers must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn fcol_spec_counts(
    spec_p: *const c_void,
    nfcols: *mut core::ffi::c_int,
    nfilters: *mut core::ffi::c_int,
    ndims: *mut core::ffi::c_int,
) {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` is valid.
    let s = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    // SAFETY: output pointers are valid; `s.ext` is null-checked.
    unsafe {
        *nfcols = s.nfcols;
        *nfilters = s.nfilters;
        *ndims = if !s.ext.is_null() { (*s.ext).ndims } else { 0 };
    }
}

/// Reads `SiftAggSpec::fcol[c]` into `CFcolInfo`.
///
/// # Safety
/// `spec_p` and `out` must be valid and `0 <= c < spec.nfcols`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn fcol_at(
    spec_p: *const c_void,
    c: core::ffi::c_int,
    out: *mut filter::CFcolInfo,
) {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` and `c` are in bounds.
    let fc = unsafe { &(*spec_p.cast::<CSiftAggSpec>()).fcol[c as usize] };
    // SAFETY: `out` is writable.
    unsafe {
        *out = filter::CFcolInfo {
            src: fc.src,
            derive: fc.derive,
            jleaf: fc.jleaf,
            jmember: fc.jmember,
            jtype: fc.jtype,
            attno: fc.attno as i16,
            dim: fc.dim,
            slot: fc.slot,
            typid: fc.typid,
            agg_class: sift_pg_agg_exec::compat::agg1_exec_ffi::agg_class_of_oid(fc.typid),
        };
    }
}

/// Reads `SiftAggCall` kind and float-class flag directly.
///
/// # Safety
/// `a_p`, `kind_out`, and `is_float_out` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn cells_call_info(
    a_p: *const c_void,
    kind_out: *mut u32,
    is_float_out: *mut bool,
) {
    use sift_abi::agg::SAGG_C_F64;
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggCall;
    // SAFETY: `a_p` is valid.
    let a = unsafe { &*a_p.cast::<CSiftAggCall>() };
    // SAFETY: outputs are writable.
    unsafe {
        *kind_out = a.kind;
        *is_float_out =
            sift_pg_agg_exec::compat::agg1_exec_ffi::agg_class_of_oid(a.arg.typid) == SAGG_C_F64;
    }
}

/// Reads `SiftAggSpec::key[i]` `dim` and `slot` directly.
///
/// # Safety
/// `pa_p`, `dim_out`, and `slot_out` must be valid (`pa->spec` at offset 0 of `SiftAggPreagg`).
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn cells_star_key_info(
    pa_p: *const c_void,
    i: core::ffi::c_int,
    dim_out: *mut core::ffi::c_int,
    slot_out: *mut core::ffi::c_int,
) {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `SiftAggPreagg.spec` is at offset 0 of `SiftAggPreagg`.
    let spec = unsafe { *pa_p.cast::<*const CSiftAggSpec>() };
    // SAFETY: `i < spec.nkeys`.
    let k = unsafe { &*(*spec).key.add(i as usize) };
    // SAFETY: outputs are writable.
    unsafe {
        *dim_out = k.dim;
        *slot_out = k.slot;
    }
}

/// Sets `acc[j].n = rows` for every `SAGG_COUNT_STAR` aggregate in `spec`.
///
/// # Safety
/// `spec_p` and `acc` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn map_counts(spec_p: *const c_void, rows: u64, acc: *mut totals::CAggAcc) {
    use sift_abi::agg::SAGG_COUNT_STAR;
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` is valid.
    let s = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    for j in 0..(s.naggs.max(0) as usize) {
        // SAFETY: `j < s.naggs`.
        if unsafe { (*s.agg.add(j)).kind } == SAGG_COUNT_STAR {
            // SAFETY: `j < s.naggs` within `acc`.
            unsafe { (*acc.add(j)).n = rows as i64 };
        }
    }
}

/// Scales all non-DISTINCT accumulators in `acc` by `mult` directly in Rust.
///
/// # Safety
/// `spec_p` and `acc_p` must be valid.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn scope_scale_all(spec_p: *const c_void, acc_p: *mut c_void, mult: u32) -> bool {
    use sift_abi::agg::SAGG_COUNT_DISTINCT;
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    // SAFETY: `spec_p` is valid.
    let s = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    let accs = acc_p.cast::<totals::CAggAcc>();
    for j in 0..(s.naggs.max(0) as usize) {
        // SAFETY: `j < s.naggs`.
        let a = unsafe { s.agg.add(j) };
        // SAFETY: `a` is valid.
        if unsafe { (*a).kind } == SAGG_COUNT_DISTINCT {
            continue;
        }
        // SAFETY: calls pure Rust `sift_agg_scope_scale_acc`.
        if !unsafe {
            sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_scale_acc(
                a.cast(),
                accs.add(j).cast(),
                mult,
            )
        } {
            return false;
        }
    }
    true
}

/// Gathers star dimension column (str or bits) directly via `agg2_planner_ffi::star_probe`.
///
/// # Safety
/// `dim` must be a valid `SiftStarDim`; `rows`, `data`, `valid` valid for `n`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn star_gather_col(
    dim: *const c_void,
    slot: core::ffi::c_int,
    is_str: bool,
    rows: *const u32,
    n: u16,
    data: *mut c_void,
    valid: *mut u64,
) {
    if is_str {
        // SAFETY: delegates directly to Rust `sift_star_gather_str`.
        unsafe {
            sift_pg_agg_plan::plan::star::probe::sift_star_gather_str(
                dim.cast(),
                slot,
                rows,
                n,
                data.cast(),
                valid,
            );
        }
    } else {
        // SAFETY: delegates directly to Rust `sift_star_gather_bits`.
        unsafe {
            sift_pg_agg_plan::plan::star::probe::sift_star_gather_bits(
                dim.cast(),
                slot,
                rows,
                n,
                data.cast(),
                valid,
            );
        }
    }
}
