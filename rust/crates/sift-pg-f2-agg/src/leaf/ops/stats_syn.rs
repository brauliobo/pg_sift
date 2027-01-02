use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::stats::card_shm::{CCardShmKey, CCardShmViewExport, CCardShmViewImport};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use sift_abi::HostRel;
use sift_abi::ffi::{CRelFileLocator, CSiftCardZone};
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_alloc;

pub(crate) unsafe fn sift_f2e_pg_card_shm_attach(
    rel: *mut HostRel,
    bytes: usize,
) -> Result<(*mut c_void, bool), SiftError> {
    let mut a = leaf::preaggregate::DsmAttach::new(rel.cast(), bytes as u64);
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok((a.arg0.cast(), a.flag0))
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_make_key_inputs(
    rel: *mut HostRel,
    cr: *const c_void,
    plan: *const sift_pg_sys::pg::Plan,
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
) -> Result<(), SiftError> {
    unsafe {
        let ra = leaf::primitives::RelationGetDescr::new(rel.cast()).query();
        let ca = leaf::preaggregate::AggCardLeaf { oid0: 15, flag0: true, arg0: cr.cast_mut(), ..Default::default() }
            .query();
        let plan_ref = &*plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>();
        let mut fg = 0u64;
        let mut fb = sift_abi::pg::INVALID_BLOCK_NUMBER;
        for i in 0..plan_ref.npartitions() {
            if let core::ops::ControlFlow::Break((g, b)) =
                plan_ref.visit_parts(&*rel, i, |d| core::ops::ControlFlow::Break((d.part_gen, d.header_blk)))?
            {
                fg = g;
                fb = b;
                break;
            }
        }
        *slabs = plan_ref.slabs_in_memory;
        *ncols = ca.index0;
        *timed = ca.flag0;
        *shash = ca.oid0;
        *nparts = plan_ref.npartitions() as i32;
        *loc = CRelFileLocator { spc_oid: ra.oid3, db_oid: ra.oid4, rel_number: ra.oid5 };
        *mver = plan_ref.manifest_version;
        *trows = plan_ref.total_rows;
        *tdead = plan_ref.total_dead;
        *tbytes = plan_ref.total_bytes;
        *fgen = fg;
        *fblk = fb;
        *tparts = plan_ref.total_nparts() as u32;
        Ok(())
    }
}

pub(super) unsafe fn alloc_card_view(
    ncols: u32,
    nparts: u32,
    n_sample: u32,
    rel: *mut HostRel,
    card_cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    let mut al = leaf::preaggregate::F2CardViewAlloc::new(ncols, nparts, n_sample, rel.cast(), card_cx.cast());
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
    unsafe {
        let fv = alloc_card_view(ncols, nparts, n_sample, rel, card_cx)?;
        if fv.is_null() {
            return Ok(CCardShmViewImport::default());
        }
        let kr = &*key;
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
        pg_try(|eb| wr.call(eb))?;
        let mut rd = leaf::preaggregate::View::new(8, true, fv.cast());
        pg_try(|eb| rd.call(eb))?;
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
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_alloc_zones(
    card_cx: *mut sift_abi::HostMemCtx,
    n_sample: u32,
    src: *const CSiftCardZone,
) -> Result<*const CSiftCardZone, SiftError> {
    unsafe {
        let bytes = (n_sample as usize) * size_of::<CSiftCardZone>();
        let cz = pg_mcxt_alloc(card_cx.as_ref(), bytes, 0, false)?.into_raw().cast::<core::ffi::c_void>();
        if bytes > 0 {
            sift_pg_base::guard::copy_opt(src.cast::<u8>(), cz.cast::<u8>(), bytes);
        }
        Ok(cz.cast())
    }
}

pub(crate) unsafe fn sift_f2e_pg_card_shm_export_view(fv: *const c_void, out: &mut CCardShmViewExport) {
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_repatch_apply(
    cd: *const CSiftPreaggCubeDesc,
    o: &GranuleOffer<'_>,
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
    (a.arg3, a.arg4, a.arg5, a.arg6) = (want.cast_mut(), rows.cast_mut(), values.cast_mut(), isnull.cast_mut());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
