use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::patch::{CPatchCheckView, CRepatchView};
use crate::stats::card_shm::{CCardShmKey, CCardShmViewExport, CCardShmViewImport};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::ffi::{CRelFileLocator, CSiftCardZone};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::abi::{SAGG_SRC_ATTR, SIFT_CDCOL_IS_NULL};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaPatchIter;
use sift_pg_f2_storage::manifest::col_delta_types::CSiftColDeltaPatch;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_alloc;

pub(crate) unsafe fn sift_f2e_pg_card_shm_attach(
    rel: *mut HostRel,
    bytes: usize,
) -> (*mut c_void, bool) {
    let mut a = leaf::preaggregate::DsmAttach::new(rel.cast(), bytes as u64);
    if pg_try(|eb| unsafe { a.call(eb) }).is_err() {
        return (ptr::null_mut(), true);
    }
    (a.arg0.cast(), a.flag0)
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_make_key_inputs(
    rel: *mut HostRel,
    cr: *const c_void,
    plan: *const sift_abi::handles::Plan,
    slabs: &mut bool,
    ncols: &mut c_int,
    timed: &mut bool,
    shash: &mut u32,
    nparts: &mut c_int,
    loc: &mut CRelFileLocator,
    mver: &mut u64,
    trows: &mut u64,
    tdead: &mut u64,
    tbytes: &mut u64,
    fgen: &mut u64,
    fblk: &mut u32,
    tparts: &mut u32,
) {
    let ra = unsafe { leaf::primitives::RelationGetDescr::new(rel.cast()).query() };
    let ca = unsafe {
        leaf::preaggregate::AggCardLeaf {
            oid0: 15,
            flag0: true,
            arg0: cr.cast_mut(),
            ..Default::default()
        }
        .query()
    };
    let plan_m = plan.cast_mut();
    let pa = unsafe { leaf::preaggregate::Partitions::new(plan_m.cast()).query() };
    let an = unsafe { leaf::preaggregate::PlanPartAnchor::new(14, plan_m.cast()).query() };
    *slabs = pa.flag0;
    *ncols = ca.index0;
    *timed = ca.flag0;
    *shash = ca.oid0;
    *nparts = pa.index0;
    *loc = CRelFileLocator {
        spc_oid: ra.oid3,
        db_oid: ra.oid4,
        rel_number: ra.oid5,
    };
    *mver = pa.value0;
    *trows = pa.value1;
    *tdead = pa.value2;
    *tbytes = pa.value3;
    *fgen = an.value0;
    *fblk = an.oid0;
    *tparts = an.oid1;
}

pub(super) unsafe fn alloc_card_view(
    ncols: u32,
    nparts: u32,
    n_sample: u32,
    rel: *mut HostRel,
    card_cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    let mut al = leaf::preaggregate::F2CardViewAlloc::new(
        ncols,
        nparts,
        n_sample,
        rel.cast(),
        card_cx.cast(),
    );
    let _old_mcxt = unsafe { PgMcxtGuard::switch(card_cx) };
    pg_try(|eb| unsafe { al.call(eb) })?;
    Ok(al.arg0.cast())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_view(
    rel: *mut HostRel,
    card_cx: *mut sift_abi::HostMemCtx,
    key: *const CCardShmKey,
    tlr: u64,
    tg: u64,
    tb: u64,
    rrows: u64,
    ncols: u32,
    nparts: u32,
    nfiles: u32,
    n_sample: u32,
    nchosen: u32,
    granules: u32,
    stride: u32,
    all_parts: bool,
    n_joints: u32,
) -> Result<CCardShmViewImport, SiftError> {
    let fv = unsafe { alloc_card_view(ncols, nparts, n_sample, rel, card_cx)? };
    if fv.is_null() {
        return Ok(CCardShmViewImport::default());
    }
    let kr = unsafe { &*key };
    let mut wr = leaf::preaggregate::View {
        oid0: 8,
        oid1: ncols,
        oid2: nparts,
        oid3: nfiles,
        oid4: nchosen,
        oid5: granules,
        index0: stride as i32,
        index1: n_joints as i32,
        index2: n_sample as i32,
        value0: tlr,
        value1: tg,
        value2: tb,
        value3: rrows,
        flag1: kr.is_table,
        flag2: all_parts,
        flag3: true,
        flag4: kr.has_l0,
        arg0: fv.cast(),
        arg1: crate::common::host_arg(key),
        ..Default::default()
    };
    let _ = pg_try(|eb| unsafe { wr.call(eb) });
    let mut rd = leaf::preaggregate::View::new(8, true, fv.cast());
    let _ = pg_try(|eb| unsafe { rd.call(eb) });
    Ok(CCardShmViewImport {
        view: rd.arg0,
        cols: rd.arg1.cast(),
        parts: rd.arg2.cast(),
        sample: rd.arg3.cast(),
        joints: rd.arg4.cast(),
        col_loaded: rd.arg5.cast(),
        col_zones: rd.arg6.cast(),
    })
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_zones(
    card_cx: *mut sift_abi::HostMemCtx,
    n_sample: u32,
    src: *const CSiftCardZone,
) -> *const CSiftCardZone {
    unsafe {
        let bytes = (n_sample as usize) * size_of::<CSiftCardZone>();
        let cz = crate::common::call_eb(|eb| pg_mcxt_alloc(card_cx, bytes, 0, false, eb))
            .unwrap_or(ptr::null_mut());
        if !cz.is_null() && bytes > 0 {
            sift_pg_base::guard::copy_opt(src.cast::<u8>(), cz.cast::<u8>(), bytes);
        }
        cz.cast()
    }
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_export_view(
    fv: *const c_void,
    out: &mut CCardShmViewExport,
) {
    let rd = unsafe { leaf::preaggregate::View::new(8, true, fv.cast_mut()).query() };
    unsafe {
        *out = CCardShmViewExport {
            total_live_rows: rd.value0,
            total_granules: rd.value1,
            total_bytes: rd.value2,
            represented_rows: rd.value3,
            ncols: rd.oid0,
            nparts: rd.oid1,
            nfiles: rd.oid2,
            n_sample: rd.oid3,
            nchosen: rd.oid4,
            granules: rd.oid5,
            stride: rd.index0 as u32,
            all_parts: rd.flag0,
            n_joints: rd.index1 as u32,
            shm_key: *rd.arg7.cast::<CCardShmKey>(),
            cols: rd.arg1.cast(),
            parts: rd.arg2.cast(),
            sample: rd.arg3.cast(),
            joints: rd.arg4.cast(),
            col_loaded: rd.arg5.cast(),
            col_zones: rd.arg6.cast(),
        };
    }
}

pub(crate) unsafe fn sift_f2e_pg_patch_agg_at(
    pa: *const c_void,
    pb: *const c_void,
    j: c_int,
    src_out: &mut u32,
    idx_out: &mut c_int,
    jleaf_out: &mut c_int,
) {
    let a =
        unsafe { leaf::preaggregate::AggClass::new(3, j, pa.cast_mut(), pb.cast_mut()).query() };
    *src_out = a.oid1;
    *idx_out = a.index3;
    *jleaf_out = a.index1;
}

pub(crate) unsafe fn sift_f2e_pg_patch_check_view(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    out: &mut CPatchCheckView,
) {
    unsafe {
        opt_slice_mut((&raw mut *out).cast::<u8>(), size_of::<CPatchCheckView>()).fill(0);
    }
    let a0 = unsafe { leaf::preaggregate::Spec::new(pa.cast_mut(), pb.cast_mut()).query() };
    let a1 = unsafe { leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query() };
    let a2 = unsafe { leaf::preaggregate::Vec::new(pa.cast_mut()).query() };
    let oa = unsafe { leaf::preaggregate::Rel1064::new(4, crate::common::host_arg(o)).query() };
    let sp = unsafe { &*a0.arg0.cast::<CSiftAggSpec>() };
    let first: *const c_int = a2.arg9.cast();
    let fcol_dim: *const c_int = a1.arg7.cast();
    out.patch_attnum_bloom = oa.value0;
    out.patch_attno = oa.arg4.cast();
    out.nkeys = sp.nkeys;
    out.key_leaf = core::ptr::with_exposed_provenance::<c_int>(a2.value0 as usize);
    out.naggs = sp.naggs;
    out.agg_leaf = core::ptr::with_exposed_provenance::<c_int>(a2.value1 as usize);
    out.cd = a0.arg4.cast();
    out.reads_minmax = a1.oid1;
    if a0.flag0 {
        let ext = unsafe { &*sp.ext };
        for dim in 0..ext.ndims as usize {
            for k in 0..ext.dim[dim].nkeys as usize {
                if out.star_leaves_n >= 64 {
                    break;
                }
                let att = ext.dim[dim].fatt[k] as usize;
                out.star_leaves[out.star_leaves_n as usize] =
                    unsafe { opt_slice(first, att + 1)[att] };
                out.star_leaves_n += 1;
            }
        }
    }
    let has_cond = a1.flag2;
    let has_res = a1.value1 != 0;
    let fcol_dims = unsafe {
        opt_slice(
            fcol_dim,
            if fcol_dim.is_null() {
                0
            } else {
                sp.nfcols as usize
            },
        )
    };
    for (c, fc) in sp.fcol[..sp.nfcols as usize].iter().enumerate() {
        if out.fcol_leaves_n >= 64 {
            break;
        }
        let fdim = fcol_dims.get(c).copied().unwrap_or(-1);
        if fc.src == SAGG_SRC_ATTR && (fdim >= 0 || has_cond || has_res) {
            let leaf = if fc.jleaf > 0 {
                fc.jleaf - 1
            } else {
                let att = fc.attno as usize;
                unsafe { opt_slice(first, att + 1)[att] }
            };
            out.fcol_leaves[out.fcol_leaves_n as usize] = leaf;
            out.fcol_leaves_n += 1;
        }
    }
}

pub(crate) unsafe fn sift_f2e_pg_repatch_view(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    out: &mut CRepatchView,
) {
    let a0 = unsafe { leaf::preaggregate::Spec::new(pa.cast_mut(), pb.cast_mut()).query() };
    let a2 = unsafe { leaf::preaggregate::Vec::new(pa.cast_mut()).query() };
    let oa = unsafe { leaf::preaggregate::Rel1064::new(4, crate::common::host_arg(o)).query() };
    *out = CRepatchView {
        cd: a0.arg4.cast(),
        naggs: a0.index0,
        agg_leaf: core::ptr::with_exposed_provenance::<c_int>(a2.value1 as usize),
        nrows: oa.oid1,
        part_ncols: oa.oid2,
        patch_attnum_bloom: oa.value0,
        patch_attno: oa.arg4.cast(),
    };
}

pub(crate) unsafe fn sift_f2e_pg_patch_collect_int_meas(
    o: *const CSiftF2GranOffer,
    attno: i16,
    dead: *const u16,
    ndead: c_int,
    rows: *mut u16,
    values: *mut i64,
    isnull: *mut bool,
    n_out: &mut u16,
) -> bool {
    unsafe {
        let oa = leaf::preaggregate::Rel1064::new(4, crate::common::host_arg(o)).query();
        let mut it: CSiftColDeltaPatchIter = sift_pg_base::zero::FromZeros::new_zeroed();
        let _init = leaf::preaggregate::ColDeltaPatchesOf::new(
            i32::from(attno),
            (&raw mut it).cast(),
            oa.arg3,
        )
        .query();
        let mut n = 0u16;
        let dead_slice = opt_slice(dead, ndead.max(0) as usize);
        let mut d = 0usize;
        loop {
            let nx = leaf::preaggregate::ColDeltaPatchNext::new((&raw mut it).cast()).query();
            let Some(p) = nx.arg0.cast::<CSiftColDeltaPatch>().as_ref() else {
                break;
            };
            d += dead_slice[d..].partition_point(|&row| row < p.row_ordinal);
            if dead_slice.get(d) == Some(&p.row_ordinal) {
                continue;
            }
            let is_nl = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
            let kind = u32::from((p.flags >> 1) & 0x07);
            if !is_nl && kind != SIFT_CELL_INT {
                *n_out = n;
                return false;
            }
            *rows.add(usize::from(n)) = p.row_ordinal;
            *values.add(usize::from(n)) = p.val_bits as i64;
            *isnull.add(usize::from(n)) = is_nl;
            n += 1;
        }
        *n_out = n;
        true
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_repatch_apply(
    cd: *const CSiftPreaggCubeDesc,
    o: *const CSiftF2GranOffer,
    gran: *mut c_void,
    want: *const bool,
    m: c_int,
    rows: *const u16,
    values: *const i64,
    isnull: *const bool,
    n: u16,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::AggCorrectionView {
        oid1: u32::from(n),
        index1: m,
        arg0: crate::common::host_arg(cd),
        arg1: crate::common::host_arg(o),
        arg2: gran.cast(),
        ..Default::default()
    };
    (a.arg3, a.arg4, a.arg5, a.arg6) = (
        want.cast_mut(),
        rows.cast_mut(),
        values.cast_mut(),
        isnull.cast_mut(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
