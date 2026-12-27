//! Rust leaf wrappers & migrated orchestration for `colstat`, `synopsis`, `card_shm`, `preagg_patch`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::agg::SIFT_CELL_INT;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::patch::{CPatchCheckView, CRepatchView};
use crate::stats::card_shm::{CCardShmKey, CCardShmViewExport, CCardShmViewImport};
use sift_abi::ffi::CSiftCardZone;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaPatchIter;
use sift_pg_f2_storage::manifest::col_delta_types::CSiftColDeltaPatch;
use sift_pg_f2_storage::storage::leaf_bridge::{pg_mcxt_alloc, pg_mcxt_switch};

use sift_pg_base::abi::{SAGG_SRC_ATTR, SIFT_CDCOL_IS_NULL};

// ---- card_shm ----

pub(crate) unsafe fn sift_f2e_pg_card_shm_attach(
    rel: *mut HostRel,
    bytes: usize,
    failed_out: &mut bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    *failed_out = false;
    let mut a = leaf::preaggregate_pg::DsmAttach::new(rel.cast(), bytes as u64);
    if unsafe { a.call(err) } != SiftStatus::Ok {
        *failed_out = true;
        return ptr::null_mut();
    }
    *failed_out = a.flag0;
    a.arg0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_card_shm_make_key_inputs(
    rel: *mut HostRel,
    cr: *const c_void,
    plan: *const c_void,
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
    let ra = unsafe { leaf::primitives_pg::RelationGetDescr::new(rel.cast()).query() };
    let ca = unsafe {
        leaf::preaggregate_pg::AggCardLeaf {
            oid0: 15,
            flag0: true,
            arg0: cr.cast_mut().cast(),
            ..Default::default()
        }
        .query()
    };
    let pa = unsafe { leaf::preaggregate_pg::Partitions::new(plan.cast_mut()).query() };
    let an = unsafe { leaf::preaggregate_pg::PlanPartAnchor::new(14, plan.cast_mut()).query() };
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_view(
    rel: *mut HostRel,
    card_cx: *mut c_void,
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
    out: *mut CCardShmViewImport,
    err: *mut SiftErrBuf,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let old = unsafe { pg_mcxt_switch(card_cx.cast()) };
    let mut al = leaf::preaggregate_pg::F2CardViewAlloc::new(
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
    let mut wr = leaf::preaggregate_pg::View {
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
        arg1: key.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { wr.call(err) };
    let mut rd = leaf::preaggregate_pg::View::new(8, true, fv.cast());
    unsafe { rd.call(err) };
    unsafe {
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
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_zones(
    card_cx: *mut c_void,
    n_sample: u32,
    src: *const CSiftCardZone,
    err: *mut SiftErrBuf,
) -> *const CSiftCardZone {
    let bytes = (n_sample as usize) * size_of::<CSiftCardZone>();
    let cz = unsafe { pg_mcxt_alloc(card_cx.cast(), bytes, 0, false, err) };
    if !cz.is_null() && bytes > 0 {
        unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), cz.cast::<u8>(), bytes) };
    }
    cz.cast()
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_export_view(
    fv: *const c_void,
    out: &mut CCardShmViewExport,
) {
    let rd = unsafe { leaf::preaggregate_pg::View::new(8, true, fv.cast_mut().cast()).query() };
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

// ---- preagg_patch (migrated loops from f2_agg_pg_f2e_stats.c) ----

pub(crate) unsafe fn sift_f2e_pg_patch_agg_at(
    pa: *const c_void,
    pb: *const c_void,
    j: c_int,
    src_out: &mut u32,
    idx_out: &mut c_int,
    jleaf_out: &mut c_int,
) {
    let a = unsafe {
        leaf::preaggregate_pg::AggClass::new(3, j, pa.cast_mut().cast(), pb.cast_mut().cast())
            .query()
    };
    *src_out = a.oid1;
    *idx_out = a.index3;
    *jleaf_out = a.index1;
}

pub(crate) unsafe fn sift_f2e_pg_patch_check_view(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    out: *mut CPatchCheckView,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let a0 = unsafe { leaf::preaggregate_pg::Spec::new(pa.cast_mut(), pb.cast_mut()).query() };
    let a1 =
        unsafe { leaf::preaggregate_pg::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query() };
    let a2 = unsafe { leaf::preaggregate_pg::Vec::new(pa.cast_mut()).query() };
    let oa = unsafe { leaf::preaggregate_pg::Rel1064::new(4, o.cast_mut().cast()).query() };

    let sp = unsafe { &*a0.arg0.cast::<CSiftAggSpec>() };
    let first: *const c_int = a2.arg9.cast();
    let fcol_dim: *const c_int = a1.arg7.cast();
    let ov = unsafe { &mut *out };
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
    let a0 = unsafe { leaf::preaggregate_pg::Spec::new(pa.cast_mut(), pb.cast_mut()).query() };
    let a2 = unsafe { leaf::preaggregate_pg::Vec::new(pa.cast_mut()).query() };
    let oa = unsafe { leaf::preaggregate_pg::Rel1064::new(4, o.cast_mut().cast()).query() };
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

#[allow(clippy::too_many_arguments)]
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
    let oa = unsafe { leaf::preaggregate_pg::Rel1064::new(4, o.cast_mut().cast()).query() };
    let mut it: CSiftColDeltaPatchIter = unsafe { core::mem::zeroed() };
    let _init = unsafe {
        leaf::preaggregate_pg::ColDeltaPatchesOf::new(
            i32::from(attno),
            (&raw mut it).cast(),
            (oa.arg3).cast(),
        )
        .query()
    };
    let mut n = 0u16;
    let mut d = 0i32;
    loop {
        let nx =
            unsafe { leaf::preaggregate_pg::ColDeltaPatchNext::new((&raw mut it).cast()).query() };
        if nx.arg0.is_null() {
            break;
        }
        let p = unsafe { &*nx.arg0.cast::<CSiftColDeltaPatch>() };
        while d < ndead && unsafe { *dead.add(d as usize) } < p.row_ordinal {
            d += 1;
        }
        if d < ndead && unsafe { *dead.add(d as usize) } == p.row_ordinal {
            continue;
        }
        let is_nl = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
        let kind = u32::from((p.flags >> 1) & 0x07);
        if !is_nl && kind != SIFT_CELL_INT {
            *n_out = n;
            return false;
        }
        unsafe {
            *rows.add(usize::from(n)) = p.row_ordinal;
            *values.add(usize::from(n)) = p.val_bits as i64;
            *isnull.add(usize::from(n)) = is_nl;
        }
        n += 1;
    }
    *n_out = n;
    true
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
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate_pg::AggCorrectionView {
        oid1: u32::from(n),
        index1: m,
        arg0: cd.cast_mut().cast(),
        arg1: o.cast_mut().cast(),
        arg2: gran.cast(),
        arg3: want.cast_mut().cast(),
        arg4: rows.cast_mut().cast(),
        arg5: values.cast_mut().cast(),
        arg6: isnull.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
