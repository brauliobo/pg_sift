use crate::preagg::{elem_month, filter};
use crate::source::totals;
use crate::stats::colstat;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_pg_base::guard::opt_slice;
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn gd_nrows(gd: *const c_void) -> u32 {
    unsafe { (*gd.cast::<sift_abi::ffi::CSiftGranuleDesc>()).nrows as u32 }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn gds_nrows(gds: *const c_void, idx: u32) -> u32 {
    unsafe {
        (*gds
            .cast::<sift_abi::ffi::CSiftGranuleDesc>()
            .add(idx as usize))
        .nrows as u32
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn sec_len(zs: *const c_void) -> u64 {
    unsafe { (*zs.cast::<sift_abi::ffi::CSiftSecDirEntry>()).len }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn part_hdr_dims(part: *const c_void) -> (u32, u32) {
    let hdr = unsafe { &*part.cast::<sift_pg_f2_storage::storage::abi::base::CPartHeaderData>() };
    (hdr.ncols as u32, hdr.ngranules)
}
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn desc_part_gen(desc: *const c_void) -> u64 {
    unsafe { (*desc.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc>()).part_gen }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn desc_ngranules(desc: *const c_void) -> u32 {
    unsafe { (*desc.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc>()).ngranules }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn desc_section_flags(desc: *const c_void) -> u32 {
    unsafe {
        (*desc.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc>()).section_flags
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn entry_key_bounds(e: *const c_void, lo: *mut u8, hi: *mut u8) {
    unsafe {
        let ent = &*e.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPartitionEntry>();
        ptr::copy_nonoverlapping(ent.key_lo.as_ptr(), lo, ent.key_lo.len());
        ptr::copy_nonoverlapping(ent.key_hi.as_ptr(), hi, ent.key_hi.len());
    }
}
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
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn rdim_nrng(dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim) -> u32 {
    unsafe { (*dim).nrng }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn rdim_ord(
    dim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    r: u32,
) -> u32 {
    unsafe { *(*dim).rng_ord.add(r as usize) }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn rdim_disjoint(dim: &sift_pg_agg_plan::plan::abi::star::CSiftStarDim) -> bool {
    dim.rng_disjoint
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn rdim_pcls(
    dim: &sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    pay: core::ffi::c_int,
) -> u32 {
    dim.shape.pcls[pay as usize]
}
#[cfg(feature = "host-pg")]
pub(crate) struct RdimInitSubArgs {
    pub(crate) orig: *const c_void,
    pub(crate) sub_out: *mut c_void,
    pub(crate) nrng: u32,
    pub(crate) sz: u32,
    pub(crate) ord_buf: *mut u32,
    pub(crate) lo_buf: *mut i64,
    pub(crate) hi_buf: *mut i64,
    pub(crate) max_buf: *mut i64,
    pub(crate) disjoint: bool,
    pub(crate) hull_min: i64,
    pub(crate) hull_max: i64,
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn rdim_init_sub(
    RdimInitSubArgs {
        orig,
        sub_out,
        nrng,
        sz,
        ord_buf,
        lo_buf,
        hi_buf,
        max_buf,
        disjoint,
        hull_min,
        hull_max,
    }: RdimInitSubArgs,
) {
    use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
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
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn star_dim_has(dim_p: *const c_void, key: i64) -> bool {
    unsafe {
        use sift_pg_agg_plan::plan::abi::star::{CSiftStarDim, star_mix64};
        if dim_p.is_null() {
            return false;
        }
        let dim = &*dim_p.cast::<CSiftStarDim>();
        if dim.nrows == 0 {
            return false;
        }
        if dim.dense {
            let off = (key as u64).wrapping_sub(dim.dbase as u64);
            if off >= u64::from(dim.dcap) || dim.dhas.is_null() {
                return false;
            }
            return (((*dim.dhas.add((off >> 6) as usize)) >> (off & 63)) & 1) != 0;
        }
        let h = star_mix64(star_mix64(key as u64));
        let mask = dim.ht_cap.wrapping_sub(1);
        let mut slot = (h as u32) & mask;
        loop {
            let head = *dim.head.add(slot as usize);
            if head == 0 {
                return false;
            }
            let r0 = (head - 1) as usize;
            if *dim.null[0].add(r0) == 0 && *dim.col[0].add(r0) == key as u64 {
                return true;
            }
            slot = slot.wrapping_add(1) & mask;
        }
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn star_dim_int_keys_ok(
    dim_p: *const c_void,
    fslots: *const core::ffi::c_int,
    slot: core::ffi::c_int,
) -> bool {
    unsafe {
        use sift_pg_agg_plan::plan::abi::star::{CSiftStarDim, SSC_INT};
        let dim = &*dim_p.cast::<CSiftStarDim>();
        if dim.shape.nkeys < 1 || dim.shape.kcls[0] != SSC_INT {
            return false;
        }
        for k in 1..(dim.shape.nkeys as usize) {
            if *fslots.add(k) != slot || dim.shape.kcls[k] != SSC_INT {
                return false;
            }
        }
        true
    }
}
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub(crate) fn sift_f2e_pg_part_read_sec(
        rel: *mut HostRel,
        part: *const c_void,
        zs: *const c_void,
        off: u64,
        len: u64,
        dst: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> bool;
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn read_zone_at(
    rel: *mut HostRel,
    part: *const c_void,
    zs: *const c_void,
    leaf: core::ffi::c_int,
    g: u32,
    out: *mut sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone,
) -> bool {
    unsafe {
        if zs.is_null() || leaf < 0 {
            return false;
        }
        let (ncols, ng) = part_hdr_dims(part);
        let zsz =
            core::mem::size_of::<sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone>() as u64;
        if (leaf as u32) >= ncols || g >= ng {
            return false;
        }
        if sec_len(zs) != u64::from(ncols) * u64::from(ng) * zsz {
            return false;
        }
        let off = (u64::from(leaf as u32) * u64::from(ng) + u64::from(g)) * zsz;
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
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn part_read_gran_zone(
    or: &elem_month::CSiftF2GranOffer,
    phys: core::ffi::c_int,
    zv_out: &mut sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone,
) -> bool {
    unsafe {
        use sift_pg_f2_storage::consts::SEC_ZONES;
        let zs =
            sift_pg_f2_storage::storage::part::base::read::sift_part_section(or.part, SEC_ZONES);
        read_zone_at(or.rel, or.part.cast(), zs.cast(), phys, or.g, zv_out)
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn residual_has_zones_sec(or: &elem_month::CSiftF2GranOffer) -> bool {
    unsafe {
        use sift_pg_f2_storage::consts::SEC_ZONES;
        let zs =
            sift_pg_f2_storage::storage::part::base::read::sift_part_section(or.part, SEC_ZONES);
        if zs.is_null() {
            return false;
        }
        let (ncols, ng) = part_hdr_dims(or.part.cast());
        let zsz =
            core::mem::size_of::<sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone>() as u64;
        sec_len(zs.cast()) == u64::from(ncols) * u64::from(ng) * zsz
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn spec_count_star_simple(
    spec_p: *const c_void,
    constant_groups_out: &mut bool,
) -> bool {
    unsafe {
        use sift_abi::agg::SAGG_COUNT_STAR;
        use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
        let s = &*spec_p.cast::<CSiftAggSpec>();
        *constant_groups_out = s.constant_groups;
        if s.nkeys != 0 || s.naggs != 1 || !s.vqual.is_null() || !s.ext.is_null() {
            return false;
        }
        let a0 = &*s.agg;
        a0.kind == SAGG_COUNT_STAR && a0.fclause == 0
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn totals_spec_header(
    spec_p: *const c_void,
    naggs_out: &mut core::ffi::c_int,
    constant_groups_out: &mut bool,
) -> bool {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    let s = unsafe { &*spec_p.cast::<CSiftAggSpec>() };
    *naggs_out = s.naggs;
    *constant_groups_out = s.constant_groups;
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
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn totals_spec_agg(
    spec_p: *const c_void,
    j: core::ffi::c_int,
    out: &mut totals::CTotalsAggInfo,
) {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    let a = unsafe { &*(*spec_p.cast::<CSiftAggSpec>()).agg.add(j as usize) };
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
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn colstat_spec_info(spec_p: *const c_void, out: &mut colstat::CColstatSpecInfo) {
    unsafe {
        use sift_abi::agg::SAGG_COUNT_STAR;
        use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
        let s = &*spec_p.cast::<CSiftAggSpec>();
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
        for a in opt_slice(s.agg, s.naggs.max(0) as usize) {
            if a.kind != SAGG_COUNT_STAR {
                count_only = false;
                break;
            }
        }
        *out = colstat::CColstatSpecInfo {
            plain,
            naggs: s.naggs,
            count_only,
        };
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn colstat_agg_info(
    spec_p: *const c_void,
    j: core::ffi::c_int,
    out: &mut colstat::CColstatAggInfo,
) {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    let a = unsafe { &*(*spec_p.cast::<CSiftAggSpec>()).agg.add(j as usize) };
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
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn fcol_spec_counts(
    spec_p: *const c_void,
    nfcols: &mut core::ffi::c_int,
    nfilters: &mut core::ffi::c_int,
    ndims: &mut core::ffi::c_int,
) {
    unsafe {
        use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
        let s = &*spec_p.cast::<CSiftAggSpec>();
        *nfcols = s.nfcols;
        *nfilters = s.nfilters;
        *ndims = if !s.ext.is_null() { (*s.ext).ndims } else { 0 };
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn fcol_at(
    spec_p: *const c_void,
    c: core::ffi::c_int,
    out: &mut filter::CFcolInfo,
) {
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
    let fc = unsafe { &(*spec_p.cast::<CSiftAggSpec>()).fcol[c as usize] };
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
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn cells_call_info(
    a_p: *const c_void,
    kind_out: &mut u32,
    is_float_out: &mut bool,
) {
    use sift_abi::agg::SAGG_C_F64;
    use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggCall;
    let a = unsafe { &*a_p.cast::<CSiftAggCall>() };
    *kind_out = a.kind;
    *is_float_out =
        sift_pg_agg_exec::compat::agg1_exec_ffi::agg_class_of_oid(a.arg.typid) == SAGG_C_F64;
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn cells_star_key_info(
    pa_p: *const c_void,
    i: core::ffi::c_int,
    dim_out: &mut core::ffi::c_int,
    slot_out: &mut core::ffi::c_int,
) {
    unsafe {
        use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
        let spec = { *pa_p.cast::<*const CSiftAggSpec>() };
        let k = &*(*spec).key.add(i as usize);
        *dim_out = k.dim;
        *slot_out = k.slot;
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn map_counts(spec_p: *const c_void, rows: u64, acc: *mut totals::CAggAcc) {
    unsafe {
        use sift_abi::agg::SAGG_COUNT_STAR;
        use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
        let s = &*spec_p.cast::<CSiftAggSpec>();
        for j in 0..(s.naggs.max(0) as usize) {
            if (*s.agg.add(j)).kind == SAGG_COUNT_STAR {
                (*acc.add(j)).n = rows as i64;
            }
        }
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn scope_scale_all(spec_p: *const c_void, acc_p: *mut c_void, mult: u32) -> bool {
    unsafe {
        use sift_abi::agg::SAGG_COUNT_DISTINCT;
        use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
        let s = &*spec_p.cast::<CSiftAggSpec>();
        let accs = acc_p.cast::<totals::CAggAcc>();
        for j in 0..(s.naggs.max(0) as usize) {
            let a = s.agg.add(j);
            if (*a).kind == SAGG_COUNT_DISTINCT {
                continue;
            }
            if !sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_scale_acc(
                a.cast(),
                accs.add(j),
                mult,
            ) {
                return false;
            }
        }
        true
    }
}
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
    unsafe {
        if is_str {
            sift_pg_agg_plan::plan::star::probe::sift_star_gather_str(
                dim.cast(),
                slot,
                rows,
                n,
                data.cast(),
                valid,
            );
        } else {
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
