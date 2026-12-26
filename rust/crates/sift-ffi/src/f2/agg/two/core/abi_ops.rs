//! Pure inline cell/layout/arithmetic/offset helpers for two-level preagg ABI.

use core::ptr;

use super::abi::*;

use core::ffi::{c_char, c_int, c_void};

use crate::agg_core::plan::star_abi::CSiftStarDim;
use crate::f2c_preagg_derived_ffi::derived_abi::{
    SiftConnStamp, SiftDerivedLedger, SiftDerivedRecord,
};
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListPart;
use crate::f2c_preagg_derived_ffi::preagg_soa_pack::SiftPreaggGranNulls;
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;
use crate::f2e_f2agg_ffi::preagg_cells::{CSiftPreaggDistRef, CSiftPreaggMeasure};
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::r3_aex_ffi::agg_abi::CSiftAggCall;
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggPart, CPreaggSpan};
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_PDIM_INT64,
};

// ---- Pure inline cell / layout / arithmetic helpers ----

#[inline]
pub const fn pag_bins_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if cd.bin_meas != 0 { 24 } else { 0 }
}

#[inline]
pub const fn pag_enum_size(cd: &CSiftPreaggCubeDesc) -> usize {
    let a = if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        48
    } else {
        0
    };
    let b = if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
        16
    } else {
        0
    };
    a + b
}

#[inline]
pub const fn pag_fact_off(cd: &CSiftPreaggCubeDesc) -> usize {
    144 + (cd.nmeasures as usize) * 48 + pag_bins_size(cd)
}

#[inline]
pub const fn pag_fact_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        8 + (cd.nmeasures as usize) * 48 + pag_bins_size(cd) + pag_enum_size(cd)
    } else {
        0
    }
}

#[inline]
pub const fn pag_cell_ndist(cd: &CSiftPreaggCubeDesc) -> usize {
    (cd.ndistinct as usize) * if cd.bin_meas != 0 { 6 } else { 1 }
}

#[inline]
pub const fn pag_cell_size(cd: &CSiftPreaggCubeDesc) -> usize {
    pag_fact_off(cd) + pag_fact_size(cd) + pag_cell_ndist(cd) * 8 + (cd.nsketches as usize) * 8
}

/// # Safety
/// `cells` must point to at least `(idx + 1) * pag_cell_size(cd)` bytes.
#[inline]
pub unsafe fn pag_group(
    cd: &CSiftPreaggCubeDesc,
    cells: *const c_void,
    idx: u32,
) -> *const CSiftPreaggGroupHdr {
    // SAFETY: caller guarantees `idx` is within `cells`.
    unsafe {
        cells
            .cast::<u8>()
            .add(idx as usize * pag_cell_size(cd))
            .cast::<CSiftPreaggGroupHdr>()
    }
}

/// # Safety
/// `grp` must be a valid cell for `cd` and `m < cd.nmeasures`.
#[inline]
pub unsafe fn pag_measure(grp: *const CSiftPreaggGroupHdr, m: c_int) -> *const CSiftPreaggMeasure {
    // SAFETY: measures start at byte offset 144.
    unsafe {
        grp.cast::<u8>()
            .add(144 + (m as usize) * 48)
            .cast::<CSiftPreaggMeasure>()
    }
}

/// # Safety
/// `grp` must be a valid per-fact cell for `cd`.
#[inline]
pub unsafe fn pag_fact_count(cd: &CSiftPreaggCubeDesc, grp: *const CSiftPreaggGroupHdr) -> u64 {
    // SAFETY: fact_count u64 sits at `pag_fact_off(cd)`.
    unsafe { *grp.cast::<u8>().add(pag_fact_off(cd)).cast::<u64>() }
}

/// # Safety
/// `grp` must be a valid per-fact cell for `cd` and `m < cd.nmeasures`.
#[inline]
pub unsafe fn pag_fact_meas(
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    m: c_int,
) -> *const CSiftPreaggMeasure {
    // SAFETY: per-fact measures sit right after the 8-byte fact_count.
    unsafe {
        grp.cast::<u8>()
            .add(pag_fact_off(cd) + 8 + (m as usize) * 48)
            .cast::<CSiftPreaggMeasure>()
    }
}

/// # Safety
/// `grp` must be a valid cell with bins.
#[inline]
pub unsafe fn pag_bins(
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
) -> *const [u32; 5] {
    // SAFETY: element bins sit right after element measures.
    unsafe {
        grp.cast::<u8>()
            .add(144 + (cd.nmeasures as usize) * 48)
            .cast::<[u32; 5]>()
    }
}

/// # Safety
/// `grp` must be a valid per-fact cell with bins.
#[inline]
pub unsafe fn pag_fact_bins(
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
) -> *const [u32; 5] {
    // SAFETY: fact bins sit right after fact measures.
    unsafe {
        grp.cast::<u8>()
            .add(pag_fact_off(cd) + 8 + (cd.nmeasures as usize) * 48)
            .cast::<[u32; 5]>()
    }
}

/// # Safety
/// `grp` must be a valid per-fact cell with `SIFT_PCUBE_ELEM_ENUM`.
#[inline]
pub unsafe fn pag_fact_enum(
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
) -> *const CSiftPreaggElemEnum {
    // SAFETY: enum struct sits after fact bins.
    unsafe {
        grp.cast::<u8>()
            .add(pag_fact_off(cd) + 8 + (cd.nmeasures as usize) * 48 + pag_bins_size(cd))
            .cast::<CSiftPreaggElemEnum>()
    }
}

/// # Safety
/// `grp` must be a valid per-fact cell with `SIFT_PCUBE_ELEM_ENUM_NN`.
#[inline]
pub unsafe fn pag_fact_enum_nn(
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
) -> *const [u32; 4] {
    // SAFETY: nn counts sit 48 bytes after `pag_fact_enum`.
    unsafe {
        pag_fact_enum(cd, grp)
            .cast::<u8>()
            .add(48)
            .cast::<[u32; 4]>()
    }
}

/// # Safety
/// `grp` must be a valid cell for `cd` and `(d, b)` in bounds.
#[inline]
pub unsafe fn pag_dist_ref(
    cd: &CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    d: c_int,
    b: c_int,
) -> *const CSiftPreaggDistRef {
    let base = pag_fact_off(cd) + pag_fact_size(cd) + (cd.nsketches as usize) * 8;
    let slot = if cd.bin_meas != 0 {
        (d as usize) * 6 + (b as usize)
    } else {
        d as usize
    };
    // SAFETY: distinct refs follow sketches in cell layout.
    unsafe {
        grp.cast::<u8>()
            .add(base + slot * 8)
            .cast::<CSiftPreaggDistRef>()
    }
}

/// # Safety
/// `grp` must be a valid cell for `cd` and `pb`.
#[inline]
pub unsafe fn two_preagg_cell_fcnt(
    cd: &CSiftPreaggCubeDesc,
    pb: &CTwoPartBind,
    grp: *const CSiftPreaggGroupHdr,
) -> u64 {
    if pb.nn_meas >= 0 {
        let m = if pb.is_list {
            // SAFETY: caller guarantees `nn_meas` is valid for `cd`.
            unsafe { pag_fact_meas(cd, grp, pb.nn_meas) }
        } else {
            // SAFETY: caller guarantees `nn_meas` is valid for `cd`.
            unsafe { pag_measure(grp, pb.nn_meas) }
        };
        // SAFETY: `m` is valid.
        return unsafe { (*m).count_nonnull };
    }
    if pb.is_list && (cd.flags & SIFT_PCUBE_PER_FACT) == 0 {
        // SAFETY: `grp` is valid.
        return unsafe { (*grp).row_count };
    }
    if pb.is_list {
        // SAFETY: `grp` is valid per-fact cell.
        unsafe { pag_fact_count(cd, grp) }
    } else {
        // SAFETY: `grp` is valid.
        unsafe { (*grp).row_count }
    }
}

#[inline]
pub const fn agg_class(typid: u32) -> u32 {
    match typid {
        TWO_PG_INT2OID | TWO_PG_INT4OID | TWO_PG_DATEOID => TWO_SAGG_C_I32,
        TWO_PG_INT8OID | TWO_PG_TIMESTAMPOID | TWO_PG_TIMESTAMPTZOID | TWO_PG_NUMERICOID => {
            TWO_SAGG_C_I64
        }
        TWO_PG_FLOAT4OID | TWO_PG_FLOAT8OID => TWO_SAGG_C_F64,
        TWO_PG_BOOLOID => TWO_SAGG_C_BOOL,
        TWO_PG_TEXTOID | TWO_PG_VARCHAROID => TWO_SAGG_C_TEXT,
        _ => TWO_SAGG_C_NONE,
    }
}

#[inline]
pub const fn vec_cell_size(vtype: u32) -> usize {
    match vtype {
        TWO_SVEC_I32 => 4,
        TWO_SVEC_BOOL => 1,
        TWO_SVEC_STRVIEW => 16,
        _ => 8,
    }
}

#[inline]
pub fn offer_leaf(o: &CSiftF2GranOffer, leaf: c_int) -> c_int {
    if o.phys.is_null() {
        leaf
    } else {
        // SAFETY: `leaf` is a valid logical schema leaf index within `o.phys`.
        c_int::from(unsafe { *o.phys.add(leaf as usize) })
    }
}

#[inline]
pub const fn zone_has_int_range(z: &CSiftZone) -> bool {
    (z.flags & 0x30) == 0 && (z.flags & 0x1) == 0
}

#[inline]
pub const fn cell_day(cd: &CSiftPreaggCubeDesc, grp: &CSiftPreaggGroupHdr, dim: usize) -> i32 {
    let key = grp.keys[dim];
    if cd.dim_kind[dim] == SIFT_PDIM_INT64 {
        return key as i32;
    }
    if key == i64::MIN || key == i64::MAX {
        return if key < 0 { i32::MIN } else { i32::MAX };
    }
    const DAY_US: i64 = 86_400_000_000;
    key.div_euclid(DAY_US) as i32
}

#[inline]
pub const fn is_any_month_dim(kind: u8) -> bool {
    matches!(kind, 4 | 5 | 6 | 13 | 14)
}

#[inline]
pub const fn stored_slot(record: *const SiftDerivedRecord, g: u32) -> u32 {
    if record.is_null() {
        return g;
    }
    // SAFETY: checked non-null.
    let rec = unsafe { &*record };
    let off = if (rec.link.flags & TWO_DERIVED_PAYLOAD_SLICE) != 0 {
        rec.payload_slice & 0xFFFF
    } else {
        0
    };
    off.wrapping_add(g.wrapping_sub(rec.granule))
}

#[inline]
pub const fn gran_nulls_all_have(gn: &SiftPreaggGranNulls, flags: u32, dim: c_int) -> bool {
    if (flags & TWO_PAG_HAS_DIM_NULLS_ZERO) == 0 || dim < 0 || dim >= 16 {
        return false;
    }
    let n = gn.n & !TWO_PAG_NULLS_HAS_ZERO;
    if (gn.n & TWO_PAG_NULLS_HAS_ZERO) != 0 || n == 0 || n == TWO_PAG_NULLS_OVERFLOW {
        return false;
    }
    ((gn.pat[0] >> (dim as u32)) & 1) != 0
}

#[inline]
pub const fn gran_nulls_none_have_mask(gn: &SiftPreaggGranNulls, flags: u32, mask: u16) -> bool {
    if (flags & TWO_PAG_HAS_DIM_NULLS_ANY) == 0 || gn.n == 0 {
        return false;
    }
    (gn.pat[1] & mask) == 0
}

#[inline]
pub fn record_unit(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    desc: *const CSiftPartDesc,
) -> u32 {
    if stored.is_null() || record.is_null() || desc.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let (st, rec, d) = unsafe { (&*stored, &*record, &*desc) };
    if st.granularity == TWO_PREAGG_GRANULE || st.has_lookup {
        return 2;
    }
    if st.granularity != TWO_PREAGG_PART {
        return 0;
    }
    if (rec.link.flags & TWO_DERIVED_PAYLOAD_SLICE) != 0 {
        return 2;
    }
    let span = if (rec.link.flags & TWO_DERIVED_PAYLOAD_SLICE) != 0 {
        rec.payload_slice >> 16
    } else if (rec.link.flags & TWO_DERIVED_GRANULE_PAYLOAD) != 0 {
        1
    } else {
        rec.part.ngranules
    };
    if ((rec.link.flags & TWO_DERIVED_PART_PARTIALS) != 0
        || (rec.link.flags & TWO_DERIVED_BATCH_DV) == 0)
        && rec.granule == 0
        && span == d.ngranules
    {
        return if d.ngranules == 1 { 3 } else { 1 };
    }
    if st.ledger.header.link_mode == TWO_DERIVED_GRANULE_LINKS {
        return if rec.part.ngranules == 1 && d.ngranules == 1 {
            3
        } else {
            2
        };
    }
    if rec.part.ngranules == 1 && d.ngranules == 1 {
        return 3;
    }
    if rec.part.ngranules == 1 {
        return 1;
    }
    if rec.part.ngranules == d.ngranules {
        return 2;
    }
    0
}

#[inline]
pub fn offer_reads_partials(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: &CSiftF2GranOffer,
) -> bool {
    if o.gd.is_null() || stored.is_null() || record.is_null() {
        return false;
    }
    // SAFETY: checked non-null.
    let (st, rec, d) = unsafe { (&*stored, &*record, &*o.desc.cast::<CSiftPartDesc>()) };
    if st.has_lookup || (rec.link.flags & TWO_DERIVED_PART_PARTIALS) == 0 {
        return false;
    }
    if (rec.link.flags & TWO_DERIVED_PAYLOAD_SLICE) != 0 {
        return true;
    }
    let dv_cur = (rec.link.flags & TWO_DERIVED_UNSETTLED_DV) == 0
        && rec.link.src_dv_gen
            == if d.dv_blk == u32::MAX {
                0
            } else {
                u64::from(d.dv_gen)
            }
        && u64::from(rec.link.src_ndead) == d.ndead;
    record_unit(stored, record, d) == 1
        && (st.ledger.header.link_mode == TWO_DERIVED_GRANULE_LINKS
            || !dv_cur
            || (rec.link.flags & TWO_DERIVED_BATCH_CD) != 0)
}

#[inline]
pub fn record_covers_offer(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: &CSiftF2GranOffer,
) -> bool {
    let unit = record_unit(stored, record, o.desc.cast::<CSiftPartDesc>());
    if o.gd.is_null() {
        unit == 1 || unit == 3
    } else {
        unit == 2 || unit == 3 || offer_reads_partials(stored, record, o)
    }
}

#[inline]
pub fn dead_baked(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: &CSiftF2GranOffer,
) -> bool {
    if stored.is_null() || record.is_null() {
        return false;
    }
    // SAFETY: checked non-null.
    let rec = unsafe { &*record };
    (rec.link.flags & TWO_DERIVED_BATCH_DV) != 0 || offer_reads_partials(stored, record, o)
}

#[inline]
pub fn conn_stamp_apply_cert(cert: &SiftConnStamp, cur: &mut SiftConnStamp, replace: bool) {
    let xid_prec = (cur.xmin.wrapping_sub(cert.xmin) as i32) < 0;
    if replace || (cur.lineage == cert.lineage && xid_prec) {
        *cur = *cert;
    }
}

#[inline]
fn apply_lookup_stamp_pair(
    stamps: &[SiftConnStamp; 2],
    entity_stamp: &mut SiftConnStamp,
    lookup_stamp: &mut SiftConnStamp,
    full: bool,
) {
    conn_stamp_apply_cert(&stamps[0], entity_stamp, full);
    conn_stamp_apply_cert(&stamps[1], lookup_stamp, full);
}

#[inline]
pub fn apply_lookup_cert(
    ledger: *const SiftDerivedLedger,
    record: *const SiftDerivedRecord,
    entity_stamp: &mut SiftConnStamp,
    lookup_stamp: &mut SiftConnStamp,
) {
    let rec_flags = if record.is_null() {
        0
    } else {
        // SAFETY: checked non-null.
        unsafe { (*record).link.flags }
    };
    let rec_has_lookup =
        (rec_flags & (TWO_DERIVED_GRANULE_PAYLOAD | TWO_DERIVED_LOOKUP_STAMPS)) != 0;
    let led_cert = !ledger.is_null() && unsafe { (*ledger).lookup_certified };
    if led_cert {
        // SAFETY: `led_cert` implies `!ledger.is_null()`.
        apply_lookup_stamp_pair(
            &unsafe { &*ledger }.certified_lookup,
            entity_stamp,
            lookup_stamp,
            !rec_has_lookup,
        );
    }
    if rec_has_lookup {
        // SAFETY: `rec_has_lookup` implies `!record.is_null()`.
        apply_lookup_stamp_pair(
            &unsafe { &*record }.lookup_stamp,
            entity_stamp,
            lookup_stamp,
            !led_cert,
        );
    }
}

#[inline]
pub fn vstr_make(ptr: *const u8, len: u32) -> CTwoKeyValue {
    let mut kv = CTwoKeyValue::default();
    let dst = kv.words.as_mut_ptr().cast::<u8>();
    // SAFETY: writing into our own 16-byte `CTwoKeyValue` stack slot.
    unsafe {
        dst.cast::<u32>().write(len);
        if len <= 12 {
            if len > 0 && !ptr.is_null() {
                core::ptr::copy_nonoverlapping(ptr, dst.add(4), len as usize);
            }
        } else {
            if !ptr.is_null() {
                core::ptr::copy_nonoverlapping(ptr, dst.add(4), 4);
            }
            dst.add(8).cast::<*const u8>().write(ptr);
        }
    }
    kv
}

#[inline]
pub fn vstr_bytes(kv: &CTwoKeyValue) -> (*const u8, u32) {
    let base = kv.words.as_ptr().cast::<u8>();
    // SAFETY: reading from 16-byte `CTwoKeyValue` in `SiftStrView` layout.
    unsafe {
        let len = base.cast::<u32>().read();
        let ptr = if len <= 12 {
            base.add(4)
        } else {
            base.add(8).cast::<*const u8>().read()
        };
        (ptr, len)
    }
}

#[inline]
pub unsafe fn preagg_span_ref(span: *mut CPreaggSpan) {
    if !span.is_null() {
        // SAFETY: caller holds valid span pointer on main thread.
        unsafe { (*span).refs += 1 };
    }
}

#[inline]
pub unsafe fn preagg_span_unref(span: *mut CPreaggSpan) {
    if !span.is_null() {
        // SAFETY: caller holds valid span pointer on main thread.
        unsafe {
            (*span).refs -= 1;
            if (*span).refs == 0 {
                if !(*span).owned.is_null() {
                    super::pg::sift_f2pg_two_pfree((*span).owned);
                }
                super::pg::sift_f2pg_two_pfree(span.cast::<c_void>());
            }
        }
    }
}

#[inline]
pub fn physical_cost(
    cube_bytes: f64,
    est_cells: f64,
    uncovered_rows: f64,
    boundary_rows: f64,
    fallback_work: f64,
    cell_size: u32,
    ndims: u8,
) -> f64 {
    let io_work = cube_bytes / 144.0;
    let base_work = uncovered_rows + boundary_rows + fallback_work;
    let tie = (ndims as f64) * 0.01 + (cell_size as f64) * 0.0001;
    let empty_pen = if cube_bytes <= 0.0 && est_cells <= 0.0 {
        1e12
    } else {
        0.0
    };
    empty_pen + base_work + io_work + est_cells + tie
}

#[inline]
pub fn fallback_work(uncovered_nf: i32, elem_only: bool, extra_checks: i32, gran_rows: f64) -> f64 {
    (uncovered_nf as f64) * (gran_rows * 0.25)
        + if elem_only { gran_rows * 0.5 } else { 0.0 }
        + (extra_checks as f64) * (gran_rows * 0.02)
}

#[inline]
pub fn reads_for_aggs(
    cd: &CSiftPreaggCubeDesc,
    aggs: &[CSiftAggCall],
    meas_idx: &[c_int],
    nn_meas: c_int,
    has_bin: bool,
    has_dist: bool,
    per_fact: bool,
) -> crate::f2e_f2agg_ffi::preagg_core_ffi::CSiftPreaggReads {
    let mut reads = crate::f2e_f2agg_ffi::preagg_core_ffi::CSiftPreaggReads {
        meas: 0,
        minmax: 0,
        float_sum: 0,
        dist: if has_dist { u32::MAX } else { 0 },
        per_fact,
        _pad0: [0; 31],
    };
    for (j, a) in aggs.iter().enumerate() {
        let m = meas_idx.get(j).copied().unwrap_or(-1);
        if (0..TWO_MAX_MEAS as c_int).contains(&m) {
            let bit = 1u32 << (m as u32);
            reads.meas |= bit;
            if matches!(
                a.kind,
                TWO_SAGG_MIN | TWO_SAGG_MAX | TWO_SAGG_BOOL_OR | TWO_SAGG_BOOL_AND
            ) {
                reads.minmax |= bit;
            }
            if matches!(a.kind, TWO_SAGG_SUM | TWO_SAGG_AVG)
                && agg_class(a.arg.typid) == TWO_SAGG_C_F64
            {
                reads.float_sum |= bit;
            }
        }
    }
    if (0..TWO_MAX_MEAS as c_int).contains(&nn_meas) {
        reads.meas |= 1u32 << (nn_meas as u32);
    }
    if has_bin && cd.bin_meas > 0 {
        reads.meas |= 1u32 << (cd.bin_meas as u32 - 1);
    }
    reads
}

use crate::agg_core::consts::SSC_INT;

#[inline]
pub unsafe fn star_pay_null(dim: &CSiftStarDim, pay: usize, i: u32) -> bool {
    let iu = i as usize;
    // SAFETY: matches `sift_star_pay_null` (`src/agg/star/dense.h`).
    unsafe {
        if dim.dense {
            ((*dim.dnull[pay].add(iu >> 6) >> (i & 63)) & 1) != 0
        } else {
            let idx = (dim.shape.nkeys as usize) + pay;
            *dim.null[idx].add(iu) != 0
        }
    }
}

#[inline]
pub unsafe fn star_pay_bits(dim: &CSiftStarDim, pay: usize, i: u32) -> u64 {
    let iu = i as usize;
    // SAFETY: matches `sift_star_pay_bits` / `sift_star_dense_bits` (`src/agg/star/dense.h`).
    unsafe {
        if dim.dense {
            let w = if dim.shape.pcls[pay] == SSC_INT && dim.shape.pwidth[pay] != 0 {
                dim.shape.pwidth[pay]
            } else {
                8
            };
            let p = dim.dpay[pay];
            match w {
                1 => i64::from(*p.cast::<i8>().add(iu)) as u64,
                2 => i64::from(*p.cast::<i16>().add(iu)) as u64,
                4 => i64::from(*p.cast::<i32>().add(iu)) as u64,
                _ => *p.cast::<u64>().add(iu),
            }
        } else {
            let idx = (dim.shape.nkeys as usize) + pay;
            *dim.col[idx].add(iu)
        }
    }
}

#[inline]
pub unsafe fn star_pay_len(dim: &CSiftStarDim, pay: usize, i: u32) -> u32 {
    let iu = i as usize;
    // SAFETY: matches `sift_star_pay_len` (`src/agg/star/dense.h`).
    unsafe {
        if dim.dense {
            *dim.dlen[pay].add(iu)
        } else {
            let idx = (dim.shape.nkeys as usize) + pay;
            *dim.len[idx].add(iu)
        }
    }
}

// ---- Byte-exact accessors for `SiftDerivedListPart` (408 B) and `SiftDerivedListHdr` (168 B) ----

#[inline]
pub unsafe fn dlp_source(dlp: *const SiftDerivedListPart) -> *mut c_void {
    // SAFETY: `offsetof(SiftDerivedListPart, source) == 8`.
    unsafe { *dlp.cast::<u8>().add(8).cast::<*mut c_void>() }
}

#[inline]
pub unsafe fn dlp_preagg(dlp: *const SiftDerivedListPart) -> *const CPreaggPart {
    // SAFETY: `offsetof(SiftDerivedListPart, preagg) == 272`.
    unsafe { *dlp.cast::<u8>().add(272).cast::<*const CPreaggPart>() }
}

#[inline]
pub unsafe fn dlp_where(dlp: *const SiftDerivedListPart) -> *const c_char {
    // SAFETY: `offsetof(SiftDerivedListPart, where) == 288`.
    unsafe { *dlp.cast::<u8>().add(288).cast::<*const c_char>() }
}

#[inline]
pub unsafe fn dlp_lookup_stale(dlp: *const SiftDerivedListPart) -> bool {
    // SAFETY: `offsetof(SiftDerivedListPart, lookup_stale) == 401`.
    unsafe { *dlp.cast::<u8>().add(401).cast::<bool>() }
}

#[inline]
pub unsafe fn dlp_set_lookup_stale(dlp: *mut SiftDerivedListPart, v: bool) {
    // SAFETY: `offsetof(SiftDerivedListPart, lookup_stale) == 401`.
    unsafe { *dlp.cast::<u8>().add(401).cast::<bool>() = v };
}

#[inline]
pub unsafe fn dlp_set_mvcc_cached(dlp: *mut SiftDerivedListPart, v: bool) {
    // SAFETY: `offsetof(SiftDerivedListPart, mvcc_cached) == 402`.
    unsafe { *dlp.cast::<u8>().add(402).cast::<bool>() = v };
}

#[inline]
pub unsafe fn dlh_entity_stamp_mut(
    h: *mut crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> *mut SiftConnStamp {
    // SAFETY: `offsetof(SiftDerivedListHdr, entity_stamp) == 40`.
    unsafe { h.cast::<u8>().add(40).cast::<SiftConnStamp>() }
}

#[inline]
pub unsafe fn dlh_lookup_stamp_mut(
    h: *mut crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> *mut SiftConnStamp {
    // SAFETY: `offsetof(SiftDerivedListHdr, lookup_stamp) == 88`.
    unsafe { h.cast::<u8>().add(88).cast::<SiftConnStamp>() }
}

#[inline]
pub unsafe fn dlh_lookup_relid(
    h: &crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> u32 {
    // SAFETY: `offsetof(SiftDerivedListHdr, lookup_relid) == 56`.
    unsafe { *(h as *const _ as *const u8).add(56).cast::<u32>() }
}

#[inline]
pub unsafe fn dlh_fk_leaf(
    h: &crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> i32 {
    // SAFETY: `offsetof(SiftDerivedListHdr, fk_leaf) == 104` (int16).
    i32::from(unsafe { *(h as *const _ as *const u8).add(104).cast::<i16>() })
}

#[inline]
pub unsafe fn dlh_list_group1(
    h: &crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> i32 {
    // SAFETY: `offsetof(SiftDerivedListHdr, list_group1) == 106` (uint16).
    i32::from(unsafe { *(h as *const _ as *const u8).add(106).cast::<u16>() })
}

#[inline]
pub unsafe fn dlh_bypass_leaf(
    h: &crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> i32 {
    // SAFETY: `offsetof(SiftDerivedListHdr, bypass_leaf) == 108` (int16).
    i32::from(unsafe { *(h as *const _ as *const u8).add(108).cast::<i16>() })
}

#[inline]
pub unsafe fn dlh_n_out(
    h: &crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> usize {
    // SAFETY: `offsetof(SiftDerivedListHdr, n_out) == 110` (uint16).
    usize::from(unsafe { *(h as *const _ as *const u8).add(110).cast::<u16>() }).min(2)
}

#[inline]
pub unsafe fn dlh_raw_key_leaf(
    h: &crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> [i32; 2] {
    // SAFETY: `offsetof(SiftDerivedListHdr, raw_key_leaf) == 112` (int16[2]).
    let a = unsafe { *(h as *const _ as *const u8).add(112).cast::<[i16; 2]>() };
    [i32::from(a[0]), i32::from(a[1])]
}

#[inline]
pub unsafe fn dlh_out_attnum(
    h: &crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListHdr,
) -> [i16; 2] {
    // SAFETY: `offsetof(SiftDerivedListHdr, out_attnum) == 116` (int16[2]).
    unsafe { *(h as *const _ as *const u8).add(116).cast::<[i16; 2]>() }
}

/// Copies pointers out of a PG `List *` into a `Vec<*mut c_void>`.
///
/// # Safety
/// `list` must be null or a valid PostgreSQL `List *`.
pub unsafe fn pg_list_ptrs(list: *mut c_void) -> Vec<*mut c_void> {
    if list.is_null() {
        return Vec::new();
    }
    let mut buf = [ptr::null_mut::<c_void>(); 64];
    // SAFETY: `sift_f2pg_two_list_copy` safely handles any valid PG `List *`.
    unsafe {
        let n = crate::f2_source::two_core::pg::sift_f2pg_two_list_copy(
            list,
            false,
            buf.as_mut_ptr().cast::<c_void>(),
            64,
        );
        if n <= 0 {
            return Vec::new();
        }
        let nu = n as usize;
        if nu <= 64 {
            buf[..nu].to_vec()
        } else {
            let mut vec = vec![ptr::null_mut::<c_void>(); nu];
            crate::f2_source::two_core::pg::sift_f2pg_two_list_copy(
                list,
                false,
                vec.as_mut_ptr().cast::<c_void>(),
                n,
            );
            vec
        }
    }
}

/// Resolves key `i`'s plan entry (when `ctx.ext` is present) and key kind.
///
/// # Safety
/// `ctx.plan` (and `ctx.ext` when non-null) must be valid pointers.
#[inline]
pub unsafe fn resolve_key_kind(ctx: &CTwoPreaggCtx, i: usize) -> (Option<&CSiftTwoKeyPlan>, u8) {
    // SAFETY: caller guarantees `ctx.plan` and optional `ctx.ext` are valid.
    unsafe {
        let key = if ctx.ext.is_null() {
            None
        } else {
            Some(&(*ctx.ext).keys[i])
        };
        let kind = match key {
            Some(k) => k.kind,
            None => {
                if (i as c_int) == (*ctx.plan).month_key_idx {
                    TWO_KEY_MONTH
                } else {
                    TWO_KEY_ELEM
                }
            }
        };
        (key, kind)
    }
}

/// Invokes `sift_rs_preagg_elem_live_subtract` for `ctx.pb.stored` / `ctx.pb.record`.
///
/// # Safety
/// `ctx`, `o`, `cd`, `dicts`, `reads`, `gran`, and `err` must be valid pointers.
pub unsafe fn call_elem_live_subtract(
    ctx: &CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    reads: &crate::f2e_f2agg_ffi::preagg_core_ffi::CSiftPreaggReads,
    gran: &mut crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggGran,
    err: *mut sift_abi::SiftErrBuf,
) -> bool {
    // SAFETY: caller guarantees valid pointers; `stored` may be null.
    unsafe {
        let (att_bloom, inputs) = if !ctx.pb.stored.is_null() {
            ((*ctx.pb.stored).att_bloom, (*ctx.pb.stored).inputs)
        } else {
            (0, ptr::null())
        };
        let sub_ok = crate::f2e_f2agg_ffi::preagg_live_ffi::elem::elem_live_subtract_inner(
            ctx.pb.stored.cast(),
            ctx.pb.record,
            o,
            cd,
            dicts,
            ptr::from_ref(reads).cast(),
            att_bloom,
            inputs,
            ptr::from_mut(gran).cast(),
            err,
        );
        return !crate::f2_source::err_failed(err) && sub_ok;
    }
}

/// Allocates `count` items of `T` in a PG `MemoryContext` via `sift_f2pg_two_mcxt_alloc`.
///
/// # Safety
/// `cx` (when non-null) and `err` must be valid pointers.
#[inline]
pub unsafe fn alloc_typed_mcxt<T>(
    cx: *mut sift_abi::HostMemCtx,
    count: usize,
    align: usize,
    zero: bool,
    err: *mut sift_abi::SiftErrBuf,
) -> *mut T {
    // SAFETY: delegates to `F2AGG_TRY`-guarded PG allocation wrapper.
    unsafe {
        crate::f2_source::two_core::pg::sift_f2pg_two_mcxt_alloc(
            cx,
            count * core::mem::size_of::<T>(),
            align,
            zero,
            err,
        )
        .cast::<T>()
    }
}

/// Applies lookup certificate stamps from `stored`/`record` onto `dlp->hdr`.
///
/// # Safety
/// `dlp` must be valid; `stored` and `record` may be null.
pub unsafe fn apply_dlp_lookup_cert(
    dlp: *mut SiftDerivedListPart,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
) {
    // SAFETY: `dlp` is valid; `stored` and `record` are null-checked.
    unsafe {
        let ledger = if stored.is_null() {
            ptr::null()
        } else {
            &raw const (*stored).ledger
        };
        apply_lookup_cert(
            ledger,
            record,
            &mut *dlh_entity_stamp_mut(&mut (*dlp).hdr),
            &mut *dlh_lookup_stamp_mut(&mut (*dlp).hdr),
        );
    }
}

/// Applies lookup certificate stamps and checks MVCC/bypass freshness for a derived list part.
///
/// # Safety
/// `mvcc_cache`, `cache_cx`, `dlp`, `snap`, and `err` must be valid pointers.
pub unsafe fn check_derived_mvcc(
    mvcc_cache: &mut *mut c_void,
    cache_cx: *mut sift_abi::HostMemCtx,
    dlp: *mut SiftDerivedListPart,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    snap: *mut c_void,
    err: *mut sift_abi::SiftErrBuf,
) -> bool {
    // SAFETY: `dlp` is non-null; `stored` and `record` may be null.
    unsafe {
        apply_dlp_lookup_cert(dlp, stored, record);
        let mut mvcc_ok = false;
        let _ = crate::f2_source::agg_small::sift_r3_rs_derived_list_mvcc_cached(
            mvcc_cache,
            cache_cx,
            dlp.cast::<c_void>(),
            snap,
            &mut mvcc_ok,
            err,
        );
        if crate::f2_source::err_failed(err) {
            return false;
        }
        dlp_set_lookup_stale(dlp, !mvcc_ok);
        !dlp_lookup_stale(dlp)
            || crate::f2_source::two_core::pg::sift_f2pg_two_misc_op(
                6,
                dlp.cast::<c_void>(),
                snap,
                err,
            )
    }
}
