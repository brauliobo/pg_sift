use crate::common::sift_host_pg_mcxt_delete;
use crate::consts::{HEAP_TABLE_AM_OID, SIFT_COL_SYNOPSIS_MAX_COLS, SIFT_CSYN_ALL_PARTS};
use crate::preagg::core::abi::CSiftPlanPartList;
use crate::source::totals::CAggAcc;
use crate::stats::card_mstats::{CSiftCardJoint, F2ColCardStats};
use crate::stats::synopsis::{
    CSiftCardPartition, CSiftColPlanSynopsis, CSynBuiltView, CSynMetaInfo, CSynPlanInfo,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostMemCtx, HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_mcxt_alloc, pg_mcxt_current};

pub(crate) unsafe fn sift_f2e_pg_vis_init(m: *mut c_void, cx: *mut HostMemCtx) {
    let _a = unsafe { leaf::preaggregate::AggVisMap::new(m.cast(), cx.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_vis_fence(
    m: *mut c_void,
    index: *mut HostRel,
    snap: *mut HostSnap,
    manifest_ver: u64,
) -> Result<(), SiftError> {
    let mut a =
        leaf::preaggregate::VisF2Begin::new(m.cast(), index.cast(), snap.cast(), manifest_ver);
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn sift_f2e_pg_vis_open_fields(
    v: *mut c_void,
) -> (*mut HostRel, *mut HostSnap, *mut HostMemCtx) {
    let a = unsafe { leaf::preaggregate::Heap::new(v).query() };
    (a.arg0.cast(), a.arg1.cast(), a.arg2.cast())
}

pub(crate) unsafe fn sift_f2e_pg_vis_set_sparse(m: *mut c_void, sparse: bool) {
    let _a = unsafe { leaf::preaggregate::Sparse::new(sparse, m.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_vis_part_settled(v: *const c_void, d: *const c_void) -> bool {
    let a = unsafe {
        leaf::preaggregate::VisPartInsertsSettled::new(
            crate::common::host_arg(v),
            crate::common::host_arg(d),
        )
        .query()
    };
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_vis_vet_heap(v: *const c_void) -> *mut c_void {
    let a = unsafe { leaf::preaggregate::Heap::new(crate::common::host_arg(v)).query() };
    a.arg0
}

pub(crate) unsafe fn sift_f2e_pg_vis_part(
    m: *mut c_void,
    d: *const c_void,
) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::VisF2Desc::new(m.cast(), crate::common::host_arg(d));
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn sift_f2e_pg_vis_trusted(m: *mut c_void) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::VisF2Current::new(m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}

pub(crate) unsafe fn sift_f2e_pg_vis_ask_index(
    v: *mut c_void,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::ColOps::new(v.cast(), index.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn sift_f2e_pg_vis_ask_index_ver(
    v: *mut c_void,
    index: *mut HostRel,
) -> Result<u64, SiftError> {
    let mut a = leaf::preaggregate::F2DeletesHeardVer::new(v.cast(), index.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.value0)
}

pub(crate) unsafe fn sift_f2e_pg_vet_f2_row(
    v: *mut c_void,
    guard: *mut c_void,
    vm_blk: &mut u32,
    vm_visible: &mut bool,
    addr: u64,
) -> Result<bool, SiftError> {
    let blk = (addr >> 16) as u32;
    if blk != *vm_blk {
        *vm_blk = blk;
        let mut a = leaf::preaggregate::VisF2Current1009::new(blk, v.cast(), guard.cast());
        pg_try(|eb| unsafe { a.call(eb) })?;
        *vm_visible = a.flag0;
    }
    if *vm_visible {
        return Ok(true);
    }
    let mut f = leaf::preaggregate::AggVetFetch::new(addr, v.cast());
    pg_try(|eb| unsafe { f.call(eb) })?;
    Ok(f.flag0)
}

pub(crate) unsafe fn sift_f2e_pg_vis_range_all_visible(
    m: *mut c_void,
    heap: *mut HostRel,
    d: *const c_void,
    tid_min: u64,
    tid_max: u64,
    sparse_max: u32,
) -> Result<bool, SiftError> {
    let _ = unsafe { sift_f2e_pg_vis_part(m, d) };
    if tid_max == 0 || tid_max < tid_min {
        return Ok(false);
    }
    let lo = (tid_min >> 16) as u32;
    let hi = (tid_max >> 16) as u32;
    let st_a = unsafe { leaf::preaggregate::Sparse10014::new(m.cast()).query() };
    let sparse = st_a.flag0;
    let remapped = st_a.flag1;
    let ok = if sparse {
        if heap.is_null() || hi < lo || hi - lo > sparse_max {
            false
        } else {
            let mut rm = leaf::primitives::RelationGetDescr::new(heap.cast());
            if pg_try(|eb| unsafe { rm.call(eb) }).is_err() || rm.oid1 != HEAP_TABLE_AM_OID {
                false
            } else {
                let mut all_vis = true;
                let mut b = lo;
                loop {
                    let mut va =
                        leaf::preaggregate::VisibilitymapGetStatus::new(b, m.cast(), heap.cast());
                    if pg_try(|eb| unsafe { va.call(eb) }).is_err() || !va.flag0 {
                        all_vis = false;
                        break;
                    }
                    if b == hi {
                        break;
                    }
                    b = b.wrapping_add(1);
                    if (b & 0xFFFF) == 0 {
                        let mut cfi = leaf::primitives::CheckForInterrupts::default();
                        pg_try(|eb| unsafe { cfi.call(eb) })?;
                    }
                }
                all_vis
            }
        }
    } else {
        let mut da = leaf::preaggregate::VmDirtyBuild::new(lo, hi, m.cast(), heap.cast());
        pg_try(|eb| unsafe { da.call(eb) }).is_ok() && da.flag0
    };
    Ok(ok && !remapped && unsafe { sift_f2e_pg_vis_trusted(m) }.unwrap_or(false))
}

pub(crate) unsafe fn sift_f2e_pg_vis_free(m: *mut c_void) {
    let _a = unsafe { leaf::preaggregate::VmDirtyFree::new(m.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_rel_locator(index: *mut HostRel) -> CRelFileLocator {
    let a = unsafe { leaf::primitives::RelationGetDescr::new(index.cast()).query() };
    CRelFileLocator {
        spc_oid: a.oid3,
        db_oid: a.oid4,
        rel_number: a.oid5,
    }
}

pub(crate) unsafe fn sift_f2e_pg_colstat_alloc_slots(
    bytes: usize,
) -> Result<(*mut c_void, *mut HostMemCtx), SiftError> {
    let mut r = leaf::preaggregate::CacheRoom::new(bytes as u64);
    pg_try(|eb| unsafe { r.call(eb) })?;
    if !r.flag0 {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    }
    let mut c = leaf::primitives::CacheCreateContext::new(
        ptr::null_mut::<u8>().cast(),
        c"sift cache part column totals".as_ptr().cast_mut(),
    );
    pg_try(|eb| unsafe { c.call(eb) })?;
    if c.arg0.is_null() {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    }
    let cx = c.arg0.cast::<HostMemCtx>();
    let p = crate::common::call_eb(|eb| unsafe { pg_mcxt_alloc(cx, bytes, 32, true, eb) })?;
    if p.is_null() {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    }
    Ok((p, cx))
}

pub(crate) unsafe fn sift_f2e_pg_colstat_register_cache(
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
) {
    let _a = unsafe {
        leaf::preaggregate::CacheRegister::new(
            ptr::with_exposed_provenance_mut(oldest as usize),
            ptr::with_exposed_provenance_mut(evict_one as usize),
        )
        .query()
    };
}

pub(crate) fn sift_f2e_pg_colstat_cache_commit() -> bool {
    let a = unsafe { leaf::preaggregate::CacheCommit::default().query() };
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_colstat_combine_acc(
    spec: *const sift_abi::handles::SiftAggSpec,
    group: *mut c_void,
    j: c_int,
    acc: *const CAggAcc,
) {
    let _a = unsafe {
        leaf::preaggregate::AggAccCombine::new(j, spec.cast_mut(), group.cast(), acc.cast_mut())
            .query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_batch_info(
    b: *const c_void,
) -> (u64, bool, c_int, *const u64) {
    let a = unsafe { leaf::preaggregate::Live::new(-1, b.cast_mut()).query() };
    (a.value0, a.flag0, a.index0, a.arg0.cast())
}

pub(crate) unsafe fn sift_f2e_pg_colstat_batch_leaf_view(
    b: *const c_void,
    leaf_idx: c_int,
) -> (*const i64, *const bool) {
    let a = unsafe { leaf::preaggregate::Live::new(leaf_idx, b.cast_mut()).query() };
    (a.arg1.cast(), a.arg2.cast())
}

macro_rules! read_synopsis {
    ($reader:ident, [$($input:expr),*], [$($extra:expr),*]) => {{
        let mut meta = CSynMetaInfo::default();
        let mut minor = 5;
        pg_try(|eb| unsafe {
            leaf::preaggregate::$reader(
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

pub(crate) unsafe fn sift_f2e_pg_syn_read_tail_inline(
    rel: *mut HostRel,
    raw: *mut u8,
    cap: usize,
) -> Result<(*mut c_void, c_int, usize, CSynMetaInfo), SiftError> {
    let mut entries = ptr::null_mut();
    let mut count = 0;
    let mut length = 0;
    let meta = read_synopsis!(
        col_meta_read_tail_inline,
        [
            rel.cast(),
            &mut entries,
            raw.cast(),
            cap as u64,
            &mut length
        ],
        [&mut count]
    )?;
    Ok((entries, count, length as usize, meta))
}

pub(crate) unsafe fn sift_f2e_pg_syn_read_tail(
    rel: *mut HostRel,
    raw: *mut u8,
    cap: usize,
) -> Result<(usize, CSynMetaInfo), SiftError> {
    let mut length = 0;
    let meta = read_synopsis!(
        col_meta_read_tail,
        [rel.cast(), raw.cast(), cap as u64, &mut length],
        []
    )?;
    Ok((length as usize, meta))
}

pub(crate) unsafe fn sift_f2e_pg_syn_read_inline_only(
    rel: *mut HostRel,
) -> Result<(*mut c_void, c_int, CSynMetaInfo), SiftError> {
    let mut entries = ptr::null_mut();
    let mut count = 0;
    let meta = read_synopsis!(
        col_meta_read_inline,
        [rel.cast(), &mut entries],
        [&mut count]
    )?;
    Ok((entries, count, meta))
}

pub(crate) unsafe fn sift_f2e_pg_syn_plan_info(
    plan: *const sift_abi::handles::Plan,
) -> CSynPlanInfo {
    let a = unsafe { leaf::preaggregate::Partitions::new(crate::common::host_arg(plan)).query() };
    let nparts = a.index0;
    let pls: *const CSiftPlanPartList = a.arg1.cast();
    let total: u32 = unsafe { opt_slice(pls, nparts.max(0) as usize) }
        .iter()
        .map(|p| p.nparts as u32)
        .sum();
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

pub(crate) unsafe fn sift_f2e_pg_syn_alloc_view(
    rel: *mut HostRel,
    syn: &CSiftColPlanSynopsis,
    npartitions: c_int,
    live: u64,
    ncols: u32,
    has_l0: bool,
    is_table: bool,
    card_cx: *mut HostMemCtx,
) -> Result<
    (
        *mut c_void,
        *mut F2ColCardStats,
        *mut u8,
        *mut CSiftCardPartition,
        *mut CSiftCardJoint,
    ),
    SiftError,
> {
    let fv = unsafe { super::stats_syn::alloc_card_view(ncols, npartitions as u32, 0, rel, card_cx)? };
    if fv.is_null() {
        return Ok((
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ));
    }
    let mut wr = leaf::preaggregate::View {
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
    let _ = pg_try(|eb| unsafe { wr.call(eb) });
    let mut rd = leaf::preaggregate::View::new(8, true, fv.cast());
    let _ = pg_try(|eb| unsafe { rd.call(eb) });
    Ok((
        rd.arg0,
        rd.arg1.cast(),
        rd.arg5.cast(),
        rd.arg2.cast(),
        rd.arg4.cast(),
    ))
}

pub(crate) unsafe fn sift_f2e_pg_syn_can_refresh(rel: *mut HostRel) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::F24ExtWriteAllowed::new(rel.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}

pub(crate) unsafe fn sift_f2e_pg_syn_finish_build(
    scratch: *mut HostMemCtx,
    guard: Option<PgMcxtGuard>,
) {
    drop(guard);
    unsafe {
        sift_host_pg_mcxt_delete(scratch.cast(), ptr::null_mut());
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_build_view(
    rel: *mut HostRel,
    is_table: bool,
    single_part: bool,
    out: &mut CSynBuiltView,
) -> Option<PgMcxtGuard> {
    unsafe {
        opt_slice_mut((&raw mut *out).cast::<u8>(), core::mem::size_of::<CSynBuiltView>()).fill(0);
    }
    let old = unsafe { pg_mcxt_current() };
    let mut mc = leaf::primitives::AllocSetContextCreateInternal::new(
        old.cast(),
        c"sift col plan synopsis".as_ptr().cast_mut(),
    );
    if pg_try(|eb| unsafe { mc.call(eb) }).is_err() || mc.arg0.is_null() {
        return None;
    }
    let scratch = mc.arg0;
    let guard = Some(unsafe { PgMcxtGuard::switch(scratch.cast()) });
    let plan = if single_part {
        let mut sp = leaf::preaggregate::StructReadBegin::new(rel.cast(), scratch);
        if pg_try(|eb| unsafe { sp.call(eb) }).is_err() {
            unsafe { sift_f2e_pg_syn_finish_build(scratch.cast(), guard) };
            return None;
        }
        sp.arg0
    } else {
        let mut pc = leaf::preaggregate::PlanCacheGet::new(rel.cast(), scratch);
        if pg_try(|eb| unsafe { pc.call(eb) }).is_err() {
            unsafe { sift_f2e_pg_syn_finish_build(scratch.cast(), guard) };
            return None;
        }
        pc.arg0
    };
    if !plan.is_null() {
        let mut pi = leaf::preaggregate::Partitions::new(plan.cast());
        let _ = pg_try(|eb| unsafe { pi.call(eb) });
        if pi.value1 > pi.value2 {
            let mut bf = leaf::preaggregate::F2CardBuildFull::new(
                11,
                is_table,
                rel.cast(),
                plan.cast(),
                scratch,
            );
            if pg_try(|eb| unsafe { bf.call(eb) }).is_err() {
                unsafe { sift_f2e_pg_syn_finish_build(scratch.cast(), guard) };
                return None;
            }
            let fv = bf.arg0;
            let sh = bf.oid0;
            if !fv.is_null() {
                let mut rd = leaf::preaggregate::View::new(8, true, fv.cast());
                let _ = pg_try(|eb| unsafe { rd.call(eb) });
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
                    return guard;
                }
            }
        }
    }
    out.scratch = scratch.cast();
    out.old_cx = old;
    guard
}

pub(crate) unsafe fn sift_f2e_pg_syn_publish_wire(
    rel: *mut HostRel,
    target_ver: u64,
    wire: *mut u8,
    syn_bytes: usize,
    crc_off: usize,
    crc_from: usize,
) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::ManifestPublishLock::new(
        rel.cast(),
        wire.cast(),
        target_ver,
        syn_bytes as u64,
        crc_off as u64,
        crc_from as u64,
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
