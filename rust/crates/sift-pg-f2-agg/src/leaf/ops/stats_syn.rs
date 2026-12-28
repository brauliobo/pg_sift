use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::patch::{CPatchCheckView, CRepatchView};
use crate::stats::card_shm::{CCardShmKey, CCardShmViewExport, CCardShmViewImport};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::ffi::CSiftCardZone;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::abi::{SAGG_SRC_ATTR, SIFT_CDCOL_IS_NULL};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaPatchIter;
use sift_pg_f2_storage::manifest::col_delta_types::CSiftColDeltaPatch;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_mcxt_alloc, pg_mcxt_switch};
pub(crate) unsafe fn sift_f2e_pg_card_shm_attach(
    rel: *mut HostRel,
    bytes: usize,
    failed_out: &mut bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    *failed_out = false;
    let mut a = leaf::preaggregate::DsmAttach::new(rel.cast(), bytes as u64);
    if unsafe { a.call(err) } != SiftStatus::Ok {
        *failed_out = true;
        return ptr::null_mut();
    }
    *failed_out = a.flag0;
    a.arg0
}
pub(crate) struct SiftF2ePgCardShmMakeKeyInputsArgs<
    'a0,
    'a1,
    'a2,
    'a3,
    'a4,
    'a5,
    'a6,
    'a7,
    'a8,
    'a9,
    'a10,
    'a11,
    'a12,
> {
    pub(crate) rel: *mut HostRel,
    pub(crate) cr: *const c_void,
    pub(crate) plan: *const c_void,
    pub(crate) slabs: &'a0 mut bool,
    pub(crate) ncols: &'a1 mut c_int,
    pub(crate) timed: &'a2 mut bool,
    pub(crate) shash: &'a3 mut u32,
    pub(crate) nparts: &'a4 mut c_int,
    pub(crate) loc: &'a5 mut CRelFileLocator,
    pub(crate) mver: &'a6 mut u64,
    pub(crate) trows: &'a7 mut u64,
    pub(crate) tdead: &'a8 mut u64,
    pub(crate) tbytes: &'a9 mut u64,
    pub(crate) fgen: &'a10 mut u64,
    pub(crate) fblk: &'a11 mut u32,
    pub(crate) tparts: &'a12 mut u32,
}
pub(crate) unsafe fn sift_f2e_pg_card_shm_make_key_inputs(
    SiftF2ePgCardShmMakeKeyInputsArgs {
        rel,
        cr,
        plan,
        slabs,
        ncols,
        timed,
        shash,
        nparts,
        loc,
        mver,
        trows,
        tdead,
        tbytes,
        fgen,
        fblk,
        tparts,
    }: SiftF2ePgCardShmMakeKeyInputsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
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
    let pa = unsafe { leaf::preaggregate::Partitions::new(plan.cast_mut()).query() };
    let an = unsafe { leaf::preaggregate::PlanPartAnchor::new(14, plan.cast_mut()).query() };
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
pub(crate) struct SiftF2ePgCardShmAllocViewArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) card_cx: *mut sift_abi::HostMemCtx,
    pub(crate) key: *const CCardShmKey,
    pub(crate) tlr: u64,
    pub(crate) tg: u64,
    pub(crate) tb: u64,
    pub(crate) rrows: u64,
    pub(crate) ncols: u32,
    pub(crate) nparts: u32,
    pub(crate) nfiles: u32,
    pub(crate) n_sample: u32,
    pub(crate) nchosen: u32,
    pub(crate) granules: u32,
    pub(crate) stride: u32,
    pub(crate) all_parts: bool,
    pub(crate) n_joints: u32,
    pub(crate) out: &'a0 mut CCardShmViewImport,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_view(
    SiftF2ePgCardShmAllocViewArgs {
        rel,
        card_cx,
        key,
        tlr,
        tg,
        tb,
        rrows,
        ncols,
        nparts,
        nfiles,
        n_sample,
        nchosen,
        granules,
        stride,
        all_parts,
        n_joints,
        out,
        err,
    }: SiftF2ePgCardShmAllocViewArgs<'_>,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let old = unsafe { pg_mcxt_switch(card_cx) };
    let mut al = leaf::preaggregate::F2CardViewAlloc::new(
        ncols,
        nparts,
        n_sample,
        rel.cast(),
        card_cx.cast(),
    );
    let st = unsafe { al.call(err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok || al.arg0.is_null() {
        return;
    }
    let fv = al.arg0;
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
        arg0: fv,
        arg1: key.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { wr.call(err) };
    let mut rd = leaf::preaggregate::View::new(8, true, fv);
    unsafe { rd.call(err) };
    *out = CCardShmViewImport {
        view: rd.arg0,
        cols: rd.arg1.cast(),
        parts: rd.arg2.cast(),
        sample: rd.arg3.cast(),
        joints: rd.arg4.cast(),
        col_loaded: rd.arg5.cast(),
        col_zones: rd.arg6.cast(),
    };
}
pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_zones(
    card_cx: *mut sift_abi::HostMemCtx,
    n_sample: u32,
    src: *const CSiftCardZone,
    err: *mut SiftErrBuf,
) -> *const CSiftCardZone {
    unsafe {
        let bytes = (n_sample as usize) * size_of::<CSiftCardZone>();
        let cz = pg_mcxt_alloc(card_cx, bytes, 0, false, err);
        if !cz.is_null() && bytes > 0 {
            ptr::copy_nonoverlapping(src.cast::<u8>(), cz.cast::<u8>(), bytes);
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
        let o = &mut *out;
        o.total_live_rows = rd.value0;
        o.total_granules = rd.value1;
        o.total_bytes = rd.value2;
        o.represented_rows = rd.value3;
        o.ncols = rd.oid0;
        o.nparts = rd.oid1;
        o.nfiles = rd.oid2;
        o.n_sample = rd.oid3;
        o.nchosen = rd.oid4;
        o.granules = rd.oid5;
        o.stride = rd.index0 as u32;
        o.all_parts = rd.flag0;
        o.n_joints = rd.index1 as u32;
        o.shm_key = *rd.arg7.cast::<CCardShmKey>();
        o.cols = rd.arg1.cast();
        o.parts = rd.arg2.cast();
        o.sample = rd.arg3.cast();
        o.joints = rd.arg4.cast();
        o.col_loaded = rd.arg5.cast();
        o.col_zones = rd.arg6.cast();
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
    unsafe { ptr::write_bytes(out, 0, 1) };
    let a0 = unsafe { leaf::preaggregate::Spec::new(pa.cast_mut(), pb.cast_mut()).query() };
    let a1 = unsafe { leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query() };
    let a2 = unsafe { leaf::preaggregate::Vec::new(pa.cast_mut()).query() };
    let oa = unsafe { leaf::preaggregate::Rel1064::new(4, o.cast_mut().cast()).query() };
    let sp = unsafe { &*a0.arg0.cast::<CSiftAggSpec>() };
    let first: *const c_int = a2.arg9.cast();
    let fcol_dim: *const c_int = a1.arg7.cast();
    let ov = &mut *out;
    ov.patch_attnum_bloom = oa.value0;
    ov.patch_attno = oa.arg4.cast();
    ov.nkeys = sp.nkeys;
    ov.key_leaf = a2.value0 as usize as *const c_int;
    ov.naggs = sp.naggs;
    ov.agg_leaf = a2.value1 as usize as *const c_int;
    ov.cd = a0.arg4.cast();
    ov.reads_minmax = a1.oid1;
    if a0.flag0 {
        let ext = unsafe { &*sp.ext };
        for dim in 0..ext.ndims as usize {
            for k in 0..ext.dim[dim].nkeys as usize {
                if ov.star_leaves_n >= 64 {
                    break;
                }
                let att = ext.dim[dim].fatt[k] as usize;
                ov.star_leaves[ov.star_leaves_n as usize] = unsafe { *first.add(att) };
                ov.star_leaves_n += 1;
            }
        }
    }
    let has_cond = a1.flag2;
    let has_res = a1.value1 != 0;
    for c in 0..sp.nfcols as usize {
        if ov.fcol_leaves_n >= 64 {
            break;
        }
        let fc = &sp.fcol[c];
        let fdim = if fcol_dim.is_null() {
            -1
        } else {
            unsafe { *fcol_dim.add(c) }
        };
        if fc.src == SAGG_SRC_ATTR && (fdim >= 0 || has_cond || has_res) {
            let leaf = if fc.jleaf > 0 {
                fc.jleaf - 1
            } else {
                unsafe { *first.add(fc.attno as usize) }
            };
            ov.fcol_leaves[ov.fcol_leaves_n as usize] = leaf;
            ov.fcol_leaves_n += 1;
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
    let oa = unsafe { leaf::preaggregate::Rel1064::new(4, o.cast_mut().cast()).query() };
    *out = CRepatchView {
        cd: a0.arg4.cast(),
        naggs: a0.index0,
        agg_leaf: a2.value1 as usize as *const c_int,
        nrows: oa.oid1,
        part_ncols: oa.oid2,
        patch_attnum_bloom: oa.value0,
        patch_attno: oa.arg4.cast(),
    };
}
pub(crate) struct SiftF2ePgPatchCollectIntMeasArgs<'a0> {
    pub(crate) o: *const CSiftF2GranOffer,
    pub(crate) attno: i16,
    pub(crate) dead: *const u16,
    pub(crate) ndead: c_int,
    pub(crate) rows: *mut u16,
    pub(crate) values: *mut i64,
    pub(crate) isnull: *mut bool,
    pub(crate) n_out: &'a0 mut u16,
}
pub(crate) unsafe fn sift_f2e_pg_patch_collect_int_meas(
    SiftF2ePgPatchCollectIntMeasArgs {
        o,
        attno,
        dead,
        ndead,
        rows,
        values,
        isnull,
        n_out,
    }: SiftF2ePgPatchCollectIntMeasArgs<'_>,
) -> bool {
    unsafe {
        let oa = leaf::preaggregate::Rel1064::new(4, o.cast_mut().cast()).query();
        let mut it: CSiftColDeltaPatchIter = FromZeros::new_zeroed();
        let _init = leaf::preaggregate::ColDeltaPatchesOf::new(
            i32::from(attno),
            (&raw mut it).cast(),
            oa.arg3,
        )
        .query();
        let mut n = 0u16;
        let mut d = 0i32;
        loop {
            let nx = leaf::preaggregate::ColDeltaPatchNext::new((&raw mut it).cast()).query();
            if nx.arg0.is_null() {
                break;
            }
            let p = &*nx.arg0.cast::<CSiftColDeltaPatch>();
            while d < ndead && *dead.add(d as usize) < p.row_ordinal {
                d += 1;
            }
            if d < ndead && *dead.add(d as usize) == p.row_ordinal {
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
pub(crate) struct SiftF2ePgRepatchApplyArgs {
    pub(crate) cd: *const CSiftPreaggCubeDesc,
    pub(crate) o: *const CSiftF2GranOffer,
    pub(crate) gran: *mut c_void,
    pub(crate) want: *const bool,
    pub(crate) m: c_int,
    pub(crate) rows: *const u16,
    pub(crate) values: *const i64,
    pub(crate) isnull: *const bool,
    pub(crate) n: u16,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2e_pg_repatch_apply(
    SiftF2ePgRepatchApplyArgs {
        cd,
        o,
        gran,
        want,
        m,
        rows,
        values,
        isnull,
        n,
        err,
    }: SiftF2ePgRepatchApplyArgs,
) -> bool {
    let mut a = leaf::preaggregate::AggCorrectionView {
        oid1: u32::from(n),
        index1: m,
        arg0: cd.cast_mut().cast(),
        arg1: o.cast_mut().cast(),
        arg2: gran,
        arg3: want.cast_mut().cast(),
        arg4: rows.cast_mut().cast(),
        arg5: values.cast_mut().cast(),
        arg6: isnull.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
