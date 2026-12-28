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
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch};
pub(crate) unsafe fn sift_f2e_pg_vis_init(m: *mut c_void, cx: *mut sift_abi::HostMemCtx) {
    let _a = unsafe { leaf::preaggregate::AggVisMap::new(m.cast(), cx.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_vis_fence(
    m: *mut c_void,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    manifest_ver: u64,
    err: *mut SiftErrBuf,
) {
    let mut a =
        leaf::preaggregate::VisF2Begin::new(m.cast(), index.cast(), snap.cast(), manifest_ver);
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2e_pg_vis_open_fields(
    v: *mut c_void,
    heap_out: &mut *mut HostRel,
    snap_out: &mut *mut sift_abi::HostSnap,
    cur_cx_out: &mut *mut sift_abi::HostMemCtx,
) {
    let a = unsafe { leaf::preaggregate::Heap::new(v).query() };
    *heap_out = a.arg0.cast();
    *snap_out = a.arg1.cast();
    *cur_cx_out = a.arg2.cast();
}
pub(crate) unsafe fn sift_f2e_pg_vis_set_sparse(m: *mut c_void, sparse: bool) {
    let _a = unsafe { leaf::preaggregate::Sparse::new(sparse, m.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_vis_part_settled(v: *const c_void, d: *const c_void) -> bool {
    let a = unsafe {
        leaf::preaggregate::VisPartInsertsSettled::new(v.cast_mut().cast(), d.cast_mut().cast())
            .query()
    };
    a.flag0
}
pub(crate) unsafe fn sift_f2e_pg_vis_vet_heap(v: *const c_void) -> *mut c_void {
    let a = unsafe { leaf::preaggregate::Heap::new(v.cast_mut()).query() };
    a.arg0
}
pub(crate) unsafe fn sift_f2e_pg_vis_part(m: *mut c_void, d: *const c_void, err: *mut SiftErrBuf) {
    let mut a = leaf::preaggregate::VisF2Desc::new(m.cast(), d.cast_mut().cast());
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2e_pg_vis_trusted(m: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let mut a = leaf::preaggregate::VisF2Current::new(m.cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_f2e_pg_vis_ask_index(
    v: *mut c_void,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate::ColOps::new(v.cast(), index.cast());
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2e_pg_vis_ask_index_ver(
    v: *mut c_void,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) -> u64 {
    let mut a = leaf::preaggregate::F2DeletesHeardVer::new(v.cast(), index.cast());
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
        let mut a = leaf::preaggregate::VisF2Current1009::new(blk, v.cast(), guard.cast());
        if unsafe { a.call(err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *vm_visible = a.flag0 };
    }
    if unsafe { *vm_visible } {
        return true;
    }
    let mut f = leaf::preaggregate::AggVetFetch::new(addr, v.cast());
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
    let st_a = unsafe { leaf::preaggregate::Sparse10014::new(m.cast()).query() };
    let sparse = st_a.flag0;
    let remapped = st_a.flag1;
    let ok = if sparse {
        if heap.is_null() || hi < lo || hi - lo > sparse_max {
            false
        } else {
            let mut rm = leaf::primitives::RelationGetDescr::new(heap.cast());
            if unsafe { rm.call(err) } != SiftStatus::Ok || rm.oid1 != HEAP_TABLE_AM_OID {
                false
            } else {
                let mut all_vis = true;
                let mut b = lo;
                loop {
                    let mut va =
                        leaf::preaggregate::VisibilitymapGetStatus::new(b, m.cast(), heap.cast());
                    if unsafe { va.call(err) } != SiftStatus::Ok || !va.flag0 {
                        all_vis = false;
                        break;
                    }
                    if b == hi {
                        break;
                    }
                    b = b.wrapping_add(1);
                    if (b & 0xFFFF) == 0 {
                        let mut cfi = leaf::primitives::CheckForInterrupts::default();
                        if unsafe { cfi.call(err) } != SiftStatus::Ok {
                            return false;
                        }
                    }
                }
                all_vis
            }
        }
    } else {
        let mut da = leaf::preaggregate::VmDirtyBuild::new(lo, hi, m.cast(), heap.cast());
        unsafe { da.call(err) == SiftStatus::Ok && da.flag0 }
    };
    ok && !remapped && unsafe { sift_f2e_pg_vis_trusted(m, err) }
}
pub(crate) unsafe fn sift_f2e_pg_vis_free(m: *mut c_void) {
    let _a = unsafe { leaf::preaggregate::VmDirtyFree::new(m.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_colstat_rel_locator(
    index: *mut HostRel,
    out: &mut CRelFileLocator,
) {
    let a = unsafe { leaf::primitives::RelationGetDescr::new(index.cast()).query() };
    *out = CRelFileLocator {
        spc_oid: a.oid3,
        db_oid: a.oid4,
        rel_number: a.oid5,
    };
}
pub(crate) unsafe fn sift_f2e_pg_colstat_alloc_slots(
    bytes: usize,
    cx_out: &mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    *cx_out = ptr::null_mut();
    let mut r = leaf::preaggregate::CacheRoom::new(bytes as u64);
    if unsafe { r.call(err) } != SiftStatus::Ok || !r.flag0 {
        return ptr::null_mut();
    }
    let mut c = leaf::primitives::CacheCreateContext::new(
        ptr::null_mut::<u8>().cast::<u8>().cast(),
        (c"sift cache part column totals".as_ptr().cast_mut()).cast(),
    );
    if unsafe { c.call(err) } != SiftStatus::Ok || c.arg0.is_null() {
        return ptr::null_mut();
    }
    let cx = c.arg0.cast::<sift_abi::HostMemCtx>();
    let p = unsafe { pg_mcxt_alloc(cx, bytes, 32, true, err) };
    if p.is_null() {
        return ptr::null_mut();
    }
    *cx_out = cx;
    p
}
pub(crate) unsafe fn sift_f2e_pg_colstat_register_cache(
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
) {
    let _a = unsafe {
        leaf::preaggregate::CacheRegister::new(
            core::ptr::with_exposed_provenance_mut(oldest as usize),
            core::ptr::with_exposed_provenance_mut(evict_one as usize),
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
        leaf::preaggregate::AggAccCombine::new(
            j,
            spec.cast_mut().cast(),
            group.cast(),
            acc.cast_mut().cast(),
        )
        .query()
    };
}
pub(crate) unsafe fn sift_f2e_pg_colstat_batch_info(
    b: *const c_void,
    part_gen_out: &mut u64,
    has_part_out: &mut bool,
    n_out: &mut c_int,
    live_out: &mut *const u64,
) {
    let a = unsafe { leaf::preaggregate::Live::new(-1, b.cast_mut()).query() };
    *has_part_out = a.flag0;
    *part_gen_out = a.value0;
    *n_out = a.index0;
    *live_out = a.arg0.cast();
}
pub(crate) unsafe fn sift_f2e_pg_colstat_batch_leaf_view(
    b: *const c_void,
    leaf: c_int,
    ints_out: &mut *const i64,
    isnull_out: &mut *const bool,
) {
    let a = unsafe { leaf::preaggregate::Live::new(leaf, b.cast_mut()).query() };
    *ints_out = a.arg1.cast();
    *isnull_out = a.arg2.cast();
}
macro_rules! read_synopsis {
    ($reader:ident, $out:expr, $err:expr, [$($input:expr),*], [$($extra:expr),*]) => {{
        let mut meta = CSynMetaInfo::default();
        let mut minor = 5;
        let status = unsafe {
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
                $err,
            )
        };
        if status.is_ok() {
            meta.format_minor = minor as u16;
            *$out = meta;
        }
        status
    }};
}
pub(crate) struct SiftF2ePgSynReadTailInlineArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) rel: *mut HostRel,
    pub(crate) ents_out: &'a0 mut *mut c_void,
    pub(crate) nents_out: &'a1 mut c_int,
    pub(crate) raw: *mut u8,
    pub(crate) cap: usize,
    pub(crate) tlen: &'a2 mut usize,
    pub(crate) mo: &'a3 mut CSynMetaInfo,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2e_pg_syn_read_tail_inline(
    SiftF2ePgSynReadTailInlineArgs {
        rel,
        ents_out,
        nents_out,
        raw,
        cap,
        tlen,
        mo,
        err,
    }: SiftF2ePgSynReadTailInlineArgs<'_, '_, '_, '_>,
) {
    *ents_out = ptr::null_mut();
    *nents_out = 0;
    *tlen = 0;
    *mo = CSynMetaInfo::default();
    let mut entries = ptr::null_mut();
    let mut count = 0;
    let mut length = 0;
    if read_synopsis!(
        col_meta_read_tail_inline,
        mo,
        err,
        [
            rel.cast(),
            &mut entries,
            raw.cast(),
            cap as u64,
            &mut length
        ],
        [&mut count]
    )
    .is_ok()
    {
        *ents_out = entries;
        *nents_out = count;
        *tlen = length as usize;
    }
}
pub(crate) unsafe fn sift_f2e_pg_syn_read_tail(
    rel: *mut HostRel,
    raw: *mut u8,
    cap: usize,
    tlen: &mut usize,
    mo: &mut CSynMetaInfo,
    err: *mut SiftErrBuf,
) {
    *tlen = 0;
    *mo = CSynMetaInfo::default();
    let mut length = 0;
    if read_synopsis!(
        col_meta_read_tail,
        mo,
        err,
        [rel.cast(), raw.cast(), cap as u64, &mut length],
        []
    )
    .is_ok()
    {
        *tlen = length as usize;
    }
}
pub(crate) unsafe fn sift_f2e_pg_syn_read_inline_only(
    rel: *mut HostRel,
    ents_out: &mut *mut c_void,
    nents_out: &mut c_int,
    mo: &mut CSynMetaInfo,
    err: *mut SiftErrBuf,
) {
    *ents_out = ptr::null_mut();
    *nents_out = 0;
    *mo = CSynMetaInfo::default();
    let mut entries = ptr::null_mut();
    let mut count = 0;
    if read_synopsis!(
        col_meta_read_inline,
        mo,
        err,
        [rel.cast(), &mut entries],
        [&mut count]
    )
    .is_ok()
    {
        *ents_out = entries;
        *nents_out = count;
    }
}
pub(crate) unsafe fn sift_f2e_pg_syn_plan_info(
    plan: *const sift_abi::handles::Plan,
    out: &mut CSynPlanInfo,
) {
    let a = unsafe { leaf::preaggregate::Partitions::new(plan.cast_mut().cast()).query() };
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
pub(crate) struct SiftF2ePgSynAllocViewArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) rel: *mut HostRel,
    pub(crate) syn: &'a0 CSiftColPlanSynopsis,
    pub(crate) _parts: *const c_void,
    pub(crate) npartitions: c_int,
    pub(crate) live: u64,
    pub(crate) ncols: u32,
    pub(crate) _timed: bool,
    pub(crate) has_l0: bool,
    pub(crate) is_table: bool,
    pub(crate) card_cx: *mut sift_abi::HostMemCtx,
    pub(crate) cols_out: &'a1 mut *mut F2ColCardStats,
    pub(crate) col_loaded_out: &'a2 mut *mut u8,
    pub(crate) parts_out: &'a3 mut *mut CSiftCardPartition,
    pub(crate) joints_dst_out: &'a4 mut *mut CSiftCardJoint,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2e_pg_syn_alloc_view(
    SiftF2ePgSynAllocViewArgs {
        rel,
        syn,
        _parts,
        npartitions,
        live,
        ncols,
        _timed,
        has_l0,
        is_table,
        card_cx,
        cols_out,
        col_loaded_out,
        parts_out,
        joints_dst_out,
        err,
    }: SiftF2ePgSynAllocViewArgs<'_, '_, '_, '_, '_>,
) -> *mut c_void {
    let old = unsafe { pg_mcxt_switch(card_cx) };
    let mut al = sift_pg_base::req!(leaf::preaggregate::F2CardViewAlloc; oid1: ncols, oid2: npartitions as u32, arg0: rel.cast(), arg1: card_cx.cast());
    let st = unsafe { al.call(err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok || al.arg0.is_null() {
        return ptr::null_mut();
    }
    let fv = al.arg0;
    let sr = syn;
    let mut wr = leaf::preaggregate::View {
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
    let mut rd = leaf::preaggregate::View::new(8, true, fv.cast());
    unsafe { rd.call(err) };
    *cols_out = rd.arg1.cast();
    *col_loaded_out = rd.arg5.cast();
    *parts_out = rd.arg2.cast();
    *joints_dst_out = rd.arg4.cast();
    rd.arg0
}
pub(crate) unsafe fn sift_f2e_pg_syn_can_refresh(rel: *mut HostRel, err: *mut SiftErrBuf) -> bool {
    let mut a = leaf::preaggregate::F24ExtWriteAllowed::new(rel.cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_f2e_pg_syn_finish_build(
    scratch: *mut sift_abi::HostMemCtx,
    old_cx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        pg_mcxt_switch(old_cx);
        sift_host_pg_mcxt_delete(scratch.cast(), ptr::null_mut());
    }
}
pub(crate) unsafe fn sift_f2e_pg_syn_build_view(
    rel: *mut HostRel,
    is_table: bool,
    single_part: bool,
    out: &mut CSynBuiltView,
    err: *mut SiftErrBuf,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let old = unsafe { pg_mcxt_current() };
    let mut mc = leaf::primitives::AllocSetContextCreateInternal::new(
        old.cast(),
        (c"sift col plan synopsis".as_ptr().cast_mut()).cast(),
    );
    if unsafe { mc.call(err) } != SiftStatus::Ok || mc.arg0.is_null() {
        return;
    }
    let scratch = mc.arg0;
    unsafe { pg_mcxt_switch(scratch.cast()) };
    let plan = if single_part {
        let mut sp = leaf::preaggregate::StructReadBegin::new(rel.cast(), scratch);
        if unsafe { sp.call(err) } != SiftStatus::Ok {
            unsafe { sift_f2e_pg_syn_finish_build(scratch.cast(), old) };
            return;
        }
        sp.arg0
    } else {
        let mut pc = leaf::preaggregate::PlanCacheGet::new(rel.cast(), scratch);
        if unsafe { pc.call(err) } != SiftStatus::Ok {
            unsafe { sift_f2e_pg_syn_finish_build(scratch.cast(), old) };
            return;
        }
        pc.arg0
    };
    if !plan.is_null() {
        let mut pi = leaf::preaggregate::Partitions::new(plan.cast());
        unsafe { pi.call(err) };
        if pi.value1 > pi.value2 {
            let mut bf = leaf::preaggregate::F2CardBuildFull::new(
                11,
                is_table,
                rel.cast(),
                plan.cast(),
                scratch,
            );
            if unsafe { bf.call(err) } != SiftStatus::Ok {
                unsafe { sift_f2e_pg_syn_finish_build(scratch.cast(), old) };
                return;
            }
            let fv = bf.arg0;
            let sh = bf.oid0;
            if !fv.is_null() {
                let mut rd = leaf::preaggregate::View::new(8, true, fv.cast());
                unsafe { rd.call(err) };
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
                    return;
                }
            }
        }
    }
    (*out).scratch = scratch.cast();
    (*out).old_cx = old;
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
    let mut a = leaf::preaggregate::ManifestPublishLock::new(
        rel.cast(),
        wire.cast(),
        target_ver,
        syn_bytes as u64,
        crc_off as u64,
        crc_from as u64,
    );
    unsafe { a.call(err) };
}
