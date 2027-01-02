use crate::consts::{SIFT_COL_SYNOPSIS_MAX_COLS, SIFT_CSYN_ALL_PARTS};
use crate::preagg::core::abi::CSiftPlanPartList;
use crate::stats::card_mstats::{CSiftCardJoint, F2ColCardStats};
use crate::stats::synopsis::{CSiftCardPartition, CSiftColPlanSynopsis, CSynBuiltView, CSynMetaInfo, CSynPlanInfo};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_mcxt_alloc, pg_mcxt_current};

pub(crate) fn sift_f2e_pg_colstat_alloc_slots(bytes: usize) -> Result<(*mut c_void, *mut HostMemCtx), SiftError> {
    unsafe {
        let mut r = crate::leaf::preaggregate::CacheRoom::new(bytes as u64);
        pg_try(|eb| r.call(eb))?;
        if !r.flag0 {
            return Ok((ptr::null_mut(), ptr::null_mut()));
        }
        let mut c = leaf::primitives::CacheCreateContext::new(
            ptr::null_mut::<u8>().cast(),
            c"sift cache part column totals".as_ptr().cast_mut(),
        );
        pg_try(|eb| c.call(eb))?;
        if c.arg0.is_null() {
            return Ok((ptr::null_mut(), ptr::null_mut()));
        }
        let cx = c.arg0.cast::<HostMemCtx>();
        let p = pg_mcxt_alloc(cx.as_ref(), bytes, 32, true)?.into_raw().cast::<core::ffi::c_void>();
        if p.is_null() {
            return Ok((ptr::null_mut(), ptr::null_mut()));
        }
        Ok((p, cx))
    }
}

pub(crate) unsafe fn sift_f2e_pg_colstat_register_cache(
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
) {
    let _a = unsafe {
        crate::leaf::preaggregate::CacheRegister::new(
            ptr::with_exposed_provenance_mut(oldest as usize),
            ptr::with_exposed_provenance_mut(evict_one as usize),
        )
        .query()
    };
}

pub(crate) fn sift_f2e_pg_colstat_cache_commit() -> bool {
    let a = unsafe { crate::leaf::preaggregate::CacheCommit::default().query() };
    a.flag0
}

pub(crate) fn sift_f2e_pg_colstat_combine_acc<G>(
    spec: &sift_abi::handles::SiftAggSpec,
    group: &mut G,
    j: c_int,
    acc: &Acc,
) {
    let _a = unsafe {
        crate::leaf::preaggregate::AggAccCombine::new(
            j,
            ptr::from_ref(spec).cast_mut(),
            ptr::from_mut(group).cast(),
            ptr::from_ref(acc).cast_mut(),
        )
        .query()
    };
}

macro_rules! read_synopsis {
    ($reader:ident, [$($input:expr),*], [$($extra:expr),*]) => {{
        let mut meta = CSynMetaInfo::default();
        let mut minor = 5;
        pg_try(|eb| unsafe {
            crate::leaf::preaggregate::$reader(
                $($input,)*
                &mut meta.compat_flags,
                &mut meta.manifest_version,
                &mut meta.total_rows,
                &mut meta.total_dead,
                &mut 0,
                &mut minor,
                &mut meta.nscopes,
                &mut meta.npartitions,
                $($extra,)*
                eb,
            )
        }).map(|()| {
            meta.format_minor = minor as u16;
            meta
        })
    }};
}

pub(crate) fn sift_f2e_pg_syn_read_tail_inline(
    rel: &HostRel,
    raw: &mut [u8],
) -> Result<(*mut c_void, c_int, usize, CSynMetaInfo), SiftError> {
    let mut entries = ptr::null_mut();
    let mut count = 0;
    let mut length = 0;
    let meta = read_synopsis!(
        col_meta_read_tail_inline,
        [rel.as_ptr().cast(), &mut entries, raw.as_mut_ptr().cast(), raw.len() as u64, &mut length],
        [&mut count]
    )?;
    Ok((entries, count, length as usize, meta))
}

pub(crate) fn sift_f2e_pg_syn_read_tail(rel: &HostRel, raw: &mut [u8]) -> Result<(usize, CSynMetaInfo), SiftError> {
    let mut length = 0;
    let meta = read_synopsis!(
        col_meta_read_tail,
        [rel.as_ptr().cast(), raw.as_mut_ptr().cast(), raw.len() as u64, &mut length],
        []
    )?;
    Ok((length as usize, meta))
}

pub(crate) fn sift_f2e_pg_syn_read_inline_only(rel: &HostRel) -> Result<(*mut c_void, c_int, CSynMetaInfo), SiftError> {
    let mut entries = ptr::null_mut();
    let mut count = 0;
    let meta = read_synopsis!(col_meta_read_inline, [rel.as_ptr().cast(), &mut entries], [&mut count])?;
    Ok((entries, count, meta))
}

pub(crate) fn sift_f2e_pg_syn_plan_info(plan: Option<&sift_pg_sys::pg::Plan>) -> CSynPlanInfo {
    unsafe {
        let a =
            crate::leaf::preaggregate::Partitions::new(plan.map_or(ptr::null_mut(), |p| crate::common::host_arg(p)))
                .query();
        let nparts = a.index0;
        let pls: *const CSiftPlanPartList = a.arg1.cast();
        let total: u32 = (opt_slice(pls, nparts.max(0) as usize)).iter().map(|p| p.nparts as u32).sum();
        CSynPlanInfo {
            manifest_version: a.value0,
            total_rows: a.value1,
            total_dead: a.value2,
            total_bytes: a.value3,
            npartitions: nparts,
            total_parts: total,
            partitions: a.arg0,
        }
    }
}

pub(crate) fn sift_f2e_pg_syn_alloc_view(
    rel: &HostRel,
    syn: &CSiftColPlanSynopsis,
    npartitions: c_int,
    live: u64,
    ncols: u32,
    has_l0: bool,
    is_table: bool,
    card_cx: Option<&HostMemCtx>,
) -> Result<(*mut c_void, *mut F2ColCardStats, *mut u8, *mut CSiftCardPartition, *mut CSiftCardJoint), SiftError> {
    unsafe {
        let fv = super::stats_syn::alloc_card_view(ncols, npartitions as u32, 0, rel, card_cx)?;
        if fv.is_null() {
            return Ok((ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut()));
        }
        let mut wr = crate::leaf::preaggregate::View {
            oid0: 8,
            oid1: ncols,
            oid2: npartitions as u32,
            oid3: syn.hdr.nfiles,
            index1: i32::from(syn.hdr.njoints),
            value0: live,
            value1: syn.hdr.total_granules,
            value2: syn.hdr.column_bytes,
            value3: live,
            flag1: is_table,
            flag2: (syn.hdr.flags & SIFT_CSYN_ALL_PARTS) != 0 && !has_l0,
            flag4: has_l0,
            arg0: fv.cast(),
            ..Default::default()
        };
        pg_try(|eb| wr.call(eb))?;
        let mut rd = crate::leaf::preaggregate::View::new(8, true, fv.cast());
        pg_try(|eb| rd.call(eb))?;
        Ok((rd.arg0, rd.arg1.cast(), rd.arg5.cast(), rd.arg2.cast(), rd.arg4.cast()))
    }
}

pub(crate) fn sift_f2e_pg_syn_can_refresh(rel: &HostRel) -> Result<bool, SiftError> {
    let mut a = crate::leaf::preaggregate::F24ExtWriteAllowed::new(rel.as_ptr().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}

pub(crate) fn sift_f2e_pg_syn_finish_build(scratch: Option<&mut HostMemCtx>, guard: Option<PgMcxtGuard>) {
    drop(guard);
    if let Some(cx) = scratch {
        unsafe { pg_mcxt_delete(cx.as_ptr().cast()) };
    }
}

pub(crate) fn sift_f2e_pg_syn_build_view(
    rel: &HostRel,
    is_table: bool,
    single_part: bool,
    out: &mut CSynBuiltView,
) -> Result<Option<PgMcxtGuard>, SiftError> {
    let rel = rel.as_ptr();
    unsafe {
        opt_slice_mut((&raw mut *out).cast::<u8>(), core::mem::size_of::<CSynBuiltView>()).fill(0);

        let old = pg_mcxt_current();
        let mut mc = leaf::primitives::AllocSetContextCreateInternal::new(
            old.cast(),
            c"sift col plan synopsis".as_ptr().cast_mut(),
        );
        pg_try(|eb| mc.call(eb))?;
        let scratch = mc.arg0;
        let guard = Some(PgMcxtGuard::switch(scratch.cast()));
        let plan = if single_part {
            let mut sp = crate::leaf::preaggregate::StructReadBegin::new(rel.cast(), scratch);
            pg_try(|eb| sp.call(eb))?;
            sp.arg0
        } else {
            let mut pc = crate::leaf::preaggregate::PlanCacheGet::new(rel.cast(), scratch);
            pg_try(|eb| pc.call(eb))?;
            pc.arg0
        };
        if !plan.is_null() {
            let mut pi = crate::leaf::preaggregate::Partitions::new(plan.cast());
            pg_try(|eb| pi.call(eb))?;
            if pi.value1 > pi.value2 {
                let mut bf =
                    crate::leaf::preaggregate::F2CardBuildFull::new(11, is_table, rel.cast(), plan.cast(), scratch);
                pg_try(|eb| bf.call(eb))?;
                let fv = bf.arg0;
                let sh = bf.oid0;
                if !fv.is_null() {
                    let mut rd = crate::leaf::preaggregate::View::new(8, true, fv.cast());
                    pg_try(|eb| rd.call(eb))?;
                    if rd.oid0 > 0 && rd.oid0 <= SIFT_COL_SYNOPSIS_MAX_COLS as u32 {
                        *out = CSynBuiltView {
                            ok: true,
                            all_parts: rd.flag0,
                            ncols: rd.oid0,
                            nfiles: rd.oid2,
                            n_joints: rd.index1 as u32,
                            total_live_rows: rd.value0,
                            total_granules: rd.value1,
                            total_bytes: rd.value2,
                            plan_total_bytes: pi.value3,
                            manifest_version: pi.value0,
                            schema_hash: sh,
                            cols: rd.arg1.cast(),
                            joints: rd.arg4.cast(),
                            scratch: scratch.cast(),
                            old_cx: old,
                        };
                        return Ok(guard);
                    }
                }
            }
        }
        out.scratch = scratch.cast();
        out.old_cx = old;
        Ok(guard)
    }
}

pub(crate) fn sift_f2e_pg_syn_publish_wire(
    rel: &HostRel,
    target_ver: u64,
    wire: &mut [u8],
    syn_bytes: usize,
    crc_off: usize,
    crc_from: usize,
) -> Result<(), SiftError> {
    let mut a = crate::leaf::preaggregate::ManifestPublishLock::new(
        rel.as_ptr().cast(),
        wire.as_mut_ptr().cast(),
        target_ver,
        syn_bytes as u64,
        crc_off as u64,
        crc_from as u64,
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
