//! Rust leaf wrappers & migrated orchestration for `colstat`, `synopsis`, `card_shm`, `preagg_patch`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::common::sift_host_pg_mcxt_delete;
use crate::preagg::core::abi::CSiftPlanPartList;
use crate::source::totals::CAggAcc;
use crate::stats::card_mstats::{CSiftCardJoint, F2ColCardStats};
use crate::stats::synopsis::{
    CSiftCardPartition, CSiftColPlanSynopsis, CSynBuiltView, CSynMetaInfo, CSynPlanInfo,
};
use sift_pg_f2_storage::storage::leaf_bridge::{
    F2AggLeafArgs, call_b, pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch,
};

use crate::consts::{HEAP_TABLE_AM_OID, SIFT_COL_SYNOPSIS_MAX_COLS, SIFT_CSYN_ALL_PARTS};

// ---- colstat / visibility map ----

pub(crate) unsafe fn sift_f2e_pg_vis_init(m: *mut c_void, cx: *mut c_void) {
    let _a = unsafe { leaf::preaggregate_pg::AggVisMap::new(m, cx).query() };
}

pub(crate) unsafe fn sift_f2e_pg_vis_fence(
    m: *mut c_void,
    index: *mut HostRel,
    snap: *mut c_void,
    manifest_ver: u64,
    err: *mut SiftErrBuf,
) {
    let mut a =
        leaf::preaggregate_pg::VisF2Begin::new(m.cast(), index.cast(), snap.cast(), manifest_ver);
    unsafe { a.call(err) };
}

pub(crate) unsafe fn sift_f2e_pg_vis_open_fields(
    v: *mut c_void,
    heap_out: *mut *mut HostRel,
    snap_out: *mut *mut c_void,
    cur_cx_out: *mut *mut c_void,
) {
    let a = unsafe { leaf::preaggregate_pg::Heap::new(v).query() };
    unsafe {
        *heap_out = a.arg0.cast();
        *snap_out = a.arg1;
        *cur_cx_out = a.arg2;
    }
}

pub(crate) unsafe fn sift_f2e_pg_vis_set_sparse(m: *mut c_void, sparse: bool) {
    let _a = unsafe { leaf::preaggregate_pg::Sparse::new(sparse, m.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_vis_part_settled(v: *const c_void, d: *const c_void) -> bool {
    let a = unsafe {
        leaf::preaggregate_pg::VisPartInsertsSettled::new(v.cast_mut(), d.cast_mut()).query()
    };
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_vis_vet_heap(v: *const c_void) -> *mut c_void {
    let a = unsafe { leaf::preaggregate_pg::Heap::new(v.cast_mut()).query() };
    a.arg0
}

pub(crate) unsafe fn sift_f2e_pg_vis_part(m: *mut c_void, d: *const c_void, err: *mut SiftErrBuf) {
    let mut a = leaf::preaggregate_pg::VisF2Desc::new(m.cast(), d.cast_mut().cast());
    unsafe { a.call(err) };
}

pub(crate) unsafe fn sift_f2e_pg_vis_trusted(m: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let mut a = leaf::preaggregate_pg::VisF2Current::new(m.cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}

pub(crate) unsafe fn sift_f2e_pg_vis_ask_index(
    v: *mut c_void,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate_pg::ColOps::new(v.cast(), index.cast());
    unsafe { a.call(err) };
}

pub(crate) unsafe fn sift_f2e_pg_vis_ask_index_ver(
    v: *mut c_void,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> u64 {
    let mut a = leaf::preaggregate_pg::F2DeletesHeardVer::new(v.cast(), index.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return 0;
    }
    a.value0
}

pub(crate) unsafe fn sift_f2e_pg_vet_f2_row(
    v: *mut c_void,
    guard: *mut c_void,
    vm_blk: *mut u32,
    vm_visible: *mut bool,
    addr: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let blk = (addr >> 16) as u32;
    if blk != unsafe { *vm_blk } {
        unsafe { *vm_blk = blk };
        let mut a = leaf::preaggregate_pg::VisF2Current1009::new(blk, v.cast(), guard.cast());
        if unsafe { a.call(err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *vm_visible = a.flag0 };
    }
    if unsafe { *vm_visible } {
        return true;
    }
    let mut f = leaf::preaggregate_pg::AggVetFetch::new(addr, v.cast());
    unsafe { f.call(err) == SiftStatus::Ok && f.flag0 }
}

pub(crate) unsafe fn sift_f2e_pg_vis_range_all_visible(
    m: *mut c_void,
    heap: *mut HostRel,
    d: *const c_void,
    tid_min: u64,
    tid_max: u64,
    sparse_max: u32,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { sift_f2e_pg_vis_part(m, d, err) };
    if tid_max == 0 || tid_max < tid_min {
        return false;
    }
    let lo = (tid_min >> 16) as u32;
    let hi = (tid_max >> 16) as u32;
    let st_a = unsafe { leaf::preaggregate_pg::Sparse10014::new(m).query() };
    let sparse = st_a.flag0;
    let remapped = st_a.flag1;
    let ok = if sparse {
        if heap.is_null() || hi < lo || hi - lo > sparse_max {
            false
        } else {
            let mut rm = leaf::primitives_pg::RelationGetDescr::new(heap.cast());
            if unsafe { rm.call(err) } != SiftStatus::Ok || rm.oid1 != HEAP_TABLE_AM_OID {
                false
            } else {
                let mut all_vis = true;
                let mut b = lo;
                loop {
                    let mut va = leaf::preaggregate_pg::VisibilitymapGetStatus::new(
                        b,
                        m.cast(),
                        heap.cast(),
                    );
                    if unsafe { va.call(err) } != SiftStatus::Ok || !va.flag0 {
                        all_vis = false;
                        break;
                    }
                    if b == hi {
                        break;
                    }
                    b = b.wrapping_add(1);
                    if (b & 0xFFFF) == 0 {
                        let mut cfi = leaf::primitives_pg::CheckForInterrupts::default();
                        if unsafe { cfi.call(err) } != SiftStatus::Ok {
                            return false;
                        }
                    }
                }
                all_vis
            }
        }
    } else {
        let mut da = leaf::preaggregate_pg::VmDirtyBuild::new(lo, hi, m.cast(), heap.cast());
        unsafe { da.call(err) == SiftStatus::Ok && da.flag0 }
    };
    ok && !remapped && unsafe { sift_f2e_pg_vis_trusted(m, err) }
}

pub(crate) unsafe fn sift_f2e_pg_vis_free(m: *mut c_void) {
    let _a = unsafe { leaf::preaggregate_pg::VmDirtyFree::new(m).query() };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_rel_locator(
    index: *mut HostRel,
    out: &mut CRelFileLocator,
) {
    let a = unsafe { leaf::primitives_pg::RelationGetDescr::new(index.cast()).query() };
    *out = CRelFileLocator {
        spc_oid: a.oid3,
        db_oid: a.oid4,
        rel_number: a.oid5,
    };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_alloc_slots(
    bytes: usize,
    cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { *cx_out = ptr::null_mut() };
    let mut r = leaf::preaggregate_pg::CacheRoom::new(bytes as u64);
    if unsafe { r.call(err) } != SiftStatus::Ok || !r.flag0 {
        return ptr::null_mut();
    }
    let mut c = leaf::primitives_pg::CacheCreateContext::new(
        (ptr::null_mut::<core::ffi::c_void>()).cast(),
        (c"sift cache part column totals".as_ptr().cast_mut()).cast(),
    );
    if unsafe { c.call(err) } != SiftStatus::Ok || c.arg0.is_null() {
        return ptr::null_mut();
    }
    let cx = c.arg0;
    let p = unsafe { pg_mcxt_alloc(cx.cast(), bytes, 32, true, err) };
    if p.is_null() {
        return ptr::null_mut();
    }
    unsafe { *cx_out = cx };
    p
}

pub(crate) unsafe fn sift_f2e_pg_colstat_register_cache(
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
) {
    let _a = unsafe {
        leaf::preaggregate_pg::CacheRegister::new(
            oldest as usize as *mut c_void,
            evict_one as usize as *mut c_void,
        )
        .query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_cache_commit() -> bool {
    let a = unsafe { leaf::preaggregate_pg::CacheCommit::default().query() };
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_colstat_combine_acc(
    spec: *const c_void,
    group: *mut c_void,
    j: c_int,
    acc: *const CAggAcc,
) {
    let _a = unsafe {
        leaf::preaggregate_pg::AggAccCombine::new(j, spec.cast_mut(), group, acc.cast_mut().cast())
            .query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_colstat_batch_info(
    b: *const c_void,
    part_gen_out: &mut u64,
    has_part_out: &mut bool,
    n_out: &mut c_int,
    live_out: *mut *const u64,
) {
    let a = unsafe { leaf::preaggregate_pg::Live::new(-1, b.cast_mut()).query() };
    unsafe {
        *has_part_out = a.flag0;
        *part_gen_out = a.value0;
        *n_out = a.index0;
        *live_out = a.arg0.cast();
    }
}

pub(crate) unsafe fn sift_f2e_pg_colstat_batch_leaf_view(
    b: *const c_void,
    leaf: c_int,
    ints_out: *mut *const i64,
    isnull_out: *mut *const bool,
) {
    let a = unsafe { leaf::preaggregate_pg::Live::new(leaf, b.cast_mut()).query() };
    unsafe {
        *ints_out = a.arg1.cast();
        *isnull_out = a.arg2.cast();
    }
}

// ---- synopsis ----

fn fill_syn_meta(a: &F2AggLeafArgs, mo: *mut CSynMetaInfo) {
    unsafe {
        *mo = CSynMetaInfo {
            compat_flags: a.u[2],
            format_minor: a.w[0] as u16,
            manifest_version: a.u[3],
            total_rows: a.u[4],
            total_dead: a.u[5],
            nscopes: a.w[1],
            npartitions: a.w[2],
        };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_syn_read_tail_inline(
    rel: *mut HostRel,
    ents_out: *mut *mut c_void,
    nents_out: &mut c_int,
    raw: *mut u8,
    cap: usize,
    tlen: &mut usize,
    mo: *mut CSynMetaInfo,
    err: *mut SiftErrBuf,
) {
    unsafe {
        *ents_out = ptr::null_mut();
        *nents_out = 0;
        *tlen = 0;
        *mo = CSynMetaInfo::default();
    }
    let (st, a) = unsafe {
        F2AggLeafArgs::ws(5, 0)
            .us_arr([cap as u64])
            .ptrs((rel, ptr::null_mut::<core::ffi::c_void>(), raw))
            .run_b(101, err)
    };
    if st == SiftStatus::Ok {
        fill_syn_meta(&a, mo);
        unsafe {
            *ents_out = a.p[1];
            *nents_out = a.s[1];
            *tlen = a.u[1] as usize;
        }
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_read_tail(
    rel: *mut HostRel,
    raw: *mut u8,
    cap: usize,
    tlen: &mut usize,
    mo: *mut CSynMetaInfo,
    err: *mut SiftErrBuf,
) {
    unsafe {
        *tlen = 0;
        *mo = CSynMetaInfo::default();
    }
    let mut a = F2AggLeafArgs::ws(5, 1).us_arr([cap as u64]).ptrs((
        rel,
        ptr::null_mut::<core::ffi::c_void>(),
        raw,
    ));
    if unsafe { call_b(101, &mut a, err) } == SiftStatus::Ok {
        fill_syn_meta(&a, mo);
        *tlen = a.u[1] as usize;
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_read_inline_only(
    rel: *mut HostRel,
    ents_out: *mut *mut c_void,
    nents_out: &mut c_int,
    mo: *mut CSynMetaInfo,
    err: *mut SiftErrBuf,
) {
    unsafe {
        *ents_out = ptr::null_mut();
        *nents_out = 0;
        *mo = CSynMetaInfo::default();
    }
    let mut a = F2AggLeafArgs::ws(5, 2).ptrs((rel,));
    if unsafe { call_b(101, &mut a, err) } == SiftStatus::Ok {
        fill_syn_meta(&a, mo);
        unsafe {
            *ents_out = a.p[1];
            *nents_out = a.s[1];
        }
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_plan_info(plan: *const c_void, out: &mut CSynPlanInfo) {
    let a = unsafe { leaf::preaggregate_pg::Partitions::new(plan.cast_mut()).query() };
    let nparts = a.index0;
    let pls: *const CSiftPlanPartList = a.arg1.cast();
    let mut total = 0u32;
    for i in 0..nparts.max(0) as usize {
        total += unsafe { (*pls.add(i)).nparts } as u32;
    }
    *out = CSynPlanInfo {
        manifest_version: a.value0,
        total_rows: a.value1,
        total_dead: a.value2,
        total_bytes: a.value3,
        npartitions: nparts,
        total_parts: total,
        partitions: a.arg0,
    };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_syn_alloc_view(
    rel: *mut HostRel,
    syn: *const CSiftColPlanSynopsis,
    _parts: *const c_void,
    npartitions: c_int,
    live: u64,
    ncols: u32,
    _timed: bool,
    has_l0: bool,
    is_table: bool,
    card_cx: *mut c_void,
    cols_out: *mut *mut F2ColCardStats,
    col_loaded_out: *mut *mut u8,
    parts_out: *mut *mut CSiftCardPartition,
    joints_dst_out: *mut *mut CSiftCardJoint,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let old = unsafe { pg_mcxt_switch(card_cx.cast()) };
    let mut al = leaf::preaggregate_pg::F2CardViewAlloc {
        oid1: ncols,
        oid2: npartitions as u32,
        arg0: rel.cast(),
        arg1: card_cx.cast(),
        ..Default::default()
    };
    let st = unsafe { al.call(err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok || al.arg0.is_null() {
        return ptr::null_mut();
    }
    let fv = al.arg0;
    let sr = unsafe { &*syn };
    let mut wr = leaf::preaggregate_pg::View {
        oid0: 8,
        oid1: ncols,
        oid2: npartitions as u32,
        oid3: sr.hdr.nfiles,
        index1: i32::from(sr.hdr.njoints),
        value0: live,
        value1: sr.hdr.total_granules,
        value2: sr.hdr.column_bytes,
        value3: live,
        flag1: is_table,
        flag2: (sr.hdr.flags & SIFT_CSYN_ALL_PARTS) != 0 && !has_l0,
        flag4: has_l0,
        arg0: fv.cast(),
        ..Default::default()
    };
    unsafe { wr.call(err) };
    let mut rd = leaf::preaggregate_pg::View::new(8, true, fv.cast());
    unsafe { rd.call(err) };
    unsafe {
        *cols_out = rd.arg1.cast();
        *col_loaded_out = rd.arg5.cast();
        *parts_out = rd.arg2.cast();
        *joints_dst_out = rd.arg4.cast();
    }
    rd.arg0
}

pub(crate) unsafe fn sift_f2e_pg_syn_can_refresh(rel: *mut HostRel, err: *mut SiftErrBuf) -> bool {
    let mut a = leaf::preaggregate_pg::F24ExtWriteAllowed::new(rel.cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}

pub(crate) unsafe fn sift_f2e_pg_syn_finish_build(scratch: *mut c_void, old_cx: *mut c_void) {
    unsafe {
        pg_mcxt_switch(old_cx.cast());
        sift_host_pg_mcxt_delete(scratch.cast(), ptr::null_mut());
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_build_view(
    rel: *mut HostRel,
    is_table: bool,
    single_part: bool,
    out: *mut CSynBuiltView,
    err: *mut SiftErrBuf,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let old = unsafe { pg_mcxt_current() };
    let mut mc = leaf::primitives_pg::AllocSetContextCreateInternal::new(
        old.cast(),
        (c"sift col plan synopsis".as_ptr().cast_mut()).cast(),
    );
    if unsafe { mc.call(err) } != SiftStatus::Ok || mc.arg0.is_null() {
        return;
    }
    let scratch = mc.arg0;
    unsafe { pg_mcxt_switch(scratch.cast()) };
    let plan = if single_part {
        let mut sp = leaf::preaggregate_pg::StructReadBegin::new(rel.cast(), scratch.cast());
        if unsafe { sp.call(err) } != SiftStatus::Ok {
            unsafe { sift_f2e_pg_syn_finish_build(scratch, old.cast()) };
            return;
        }
        sp.arg0
    } else {
        let mut pc = leaf::preaggregate_pg::PlanCacheGet::new(rel.cast(), scratch.cast());
        if unsafe { pc.call(err) } != SiftStatus::Ok {
            unsafe { sift_f2e_pg_syn_finish_build(scratch, old.cast()) };
            return;
        }
        pc.arg0
    };
    if !plan.is_null() {
        let mut pi = leaf::preaggregate_pg::Partitions::new(plan.cast());
        unsafe { pi.call(err) };
        if pi.value1 > pi.value2 {
            let mut bf = leaf::preaggregate_pg::F2CardBuildFull::new(
                11,
                is_table,
                rel.cast(),
                plan.cast(),
                scratch.cast(),
            );
            if unsafe { bf.call(err) } != SiftStatus::Ok {
                unsafe { sift_f2e_pg_syn_finish_build(scratch, old.cast()) };
                return;
            }
            let fv = bf.arg0;
            let sh = bf.oid0;
            if !fv.is_null() {
                let mut rd = leaf::preaggregate_pg::View::new(8, true, fv.cast());
                unsafe { rd.call(err) };
                if rd.oid0 > 0 && rd.oid0 <= SIFT_COL_SYNOPSIS_MAX_COLS as u32 {
                    unsafe {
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
                            scratch,
                            old_cx: old.cast(),
                        };
                    }
                    return;
                }
            }
        }
    }
    unsafe {
        (*out).scratch = scratch;
        (*out).old_cx = old.cast();
    }
}

pub(crate) unsafe fn sift_f2e_pg_syn_publish_wire(
    rel: *mut HostRel,
    target_ver: u64,
    wire: *mut u8,
    syn_bytes: usize,
    crc_off: usize,
    crc_from: usize,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate_pg::ManifestPublishLock::new(
        rel.cast(),
        wire.cast(),
        target_ver,
        syn_bytes as u64,
        crc_off as u64,
        crc_from as u64,
    );
    unsafe { a.call(err) };
}
