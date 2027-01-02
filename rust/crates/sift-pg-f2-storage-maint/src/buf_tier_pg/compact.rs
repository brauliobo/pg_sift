//! Compaction, vacuum, parallel worker, and tail-tier PostgreSQL helpers
//! ported from `postgres/buf/tier/compact.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, AtomicU64};
use core::sync::atomic::{AtomicI32, Ordering};

use sift_abi::ffi::CSiftExtent;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::handles::DsmSegment;
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_f2_fsm::wire::SIFT_TAIL_SHRINK_MIN_BLOCKS;
use sift_host::SiftError;
use sift_host::pg_consts::{SIFT_TIER_P1, SIFT_TIER_P3};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{guard, pg_entry};
use sift_pg_sys::pg;

use crate::f2::manifest::CSiftTailCoarse;
use crate::f2::manifest::common::SIFT_COMPAT_PACK_OWNERS;
use crate::f2::manifest::fsm::core::{sift_fsm_tail_coarse_eligible, sift_fsm_tail_enough};
use crate::f2::manifest::fsm::entry::{
    sift_fsm_suffix_blocks, sift_fsm_tail_coarse, sift_fsm_tail_pending_meta_blocks,
};
#[cfg(feature = "testing")]
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::compact::runner::par_api::sift_compact_par_run_shares;
use crate::f2::storage::leaf::pg_mcxt_mem_allocated;
use crate::f2::storage::root::rel::meta_ops::sift_col_meta_read;
use crate::f2::storage::root::tail::{sift_tail_collect, sift_tail_pick, sift_tail_pick_cut, sift_tail_slab_run_start};
use crate::storage::compact::runner::vac::par_api::{CMaintQueue, sift_maint_par_worker_run};

const SIFT_MAINT_COMMIT_TRANCHE: &CStr = c"sift_f2_maint_commit";
const SIFT_TAIL_MOVE_BLOCKS: u64 = (64u64 << 20) / 8192;
const SIFT_COMPACT_FANOUT: i64 = 4;
const SIFT_COMPACT_L0_FANOUT: i64 = 6;
const SIFT_COMPACT_L0_MAX: i64 = 4 * SIFT_COMPACT_L0_FANOUT;
const SIFT_COMPACT_L1_MAX: i64 = 3;
const SIFT_VM_MAPSIZE: usize = 8192 - 24;
use sift_abi::SIFT_RS_BLCKSZ as BLCKSZ;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_COMPACT: c_int = 11;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_COMPACT_PAR_SHARE: c_int = 46;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_COMPACT_ROWS: c_int = 61;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_VACUUM_COMPACTED: c_int = 64;
#[cfg(feature = "testing")]
const SIFT_CP_COL_DELTA_FOLD_POST_P2: c_int = 2;

#[unsafe(no_mangle)]
pub static mut sift_dead_rewrite_pct: c_int = 10;

#[unsafe(no_mangle)]
pub static mut sift_compact_fold: *const c_void = ptr::null();

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static mut sift_test_compact_delete: c_int = 0;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static mut sift_test_compact_delete_xid: bool = false;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static mut sift_test_compact_parallel_workers: c_int = 0;

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_vm_page_reads: AtomicU64 = AtomicU64::new(0);

static MAINT_COMMIT_TRANCHE_ID: AtomicI32 = AtomicI32::new(0);

#[repr(C)]
struct ParWorker {
    toc: *mut c_void,
    shared: *mut c_void,
    parts: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    info: *mut PgIndexInfo,
    snapshot: *mut HostSnap,
    heaplock: c_int,
    indexlock: c_int,
    restored: bool,
}
impl Default for ParWorker {
    fn default() -> Self {
        Self {
            toc: ptr::null_mut(),
            shared: ptr::null_mut(),
            parts: ptr::null_mut(),
            heap: ptr::null_mut(),
            index: ptr::null_mut(),
            info: ptr::null_mut(),
            snapshot: ptr::null_mut(),
            heaplock: 0,
            indexlock: 0,
            restored: false,
        }
    }
}

const MAX_ALLOC_SIZE: i64 = 0x3fff_ffff;
const ROWBUF_MAX_ROWS: i64 = MAX_ALLOC_SIZE / SIFT_BOUND_BYTES as i64;
const ROWBUF_MAX_ELEMS: i64 = MAX_ALLOC_SIZE / 8;

unsafe extern "C" {
    static mut sift_maint_par_commit_lock_ptr: *mut pg::LWLock;
    static sift_maintenance_naptime: c_int;
    static sift_vacuum_parallel_workers: c_int;
    #[cfg(feature = "testing")]
    static sift_test_release_gate: AtomicBool;
    fn sift_tranche_shared(name: *const c_char) -> c_int;
    #[cfg(feature = "testing")]
    fn sift_test_phase_wait(phase: c_int);
    #[cfg(feature = "testing")]
    fn sift_compact_note(res: *const c_void, is_join: bool, done: bool);
}

unsafe extern "C-unwind" {
    fn sift_mem_allocset_create(parent: pg::MemoryContext, name: *const c_char) -> pg::MemoryContext;
    #[cfg(feature = "testing")]
    fn sift_test_wait(key: c_int);
}

fn tail_reclaimable_blocks(
    rel: &HostRel,
    hw: u32,
    nblocks: u32,
    coarse: &CSiftTailCoarse,
    matured_out: &mut u64,
) -> u64 {
    unsafe {
        let rel_ptr = rel.as_ptr();
        let mut matured = 0u64;
        let mut suffix = sift_fsm_suffix_blocks(rel, nblocks, &mut matured);
        let room = coarse.reusable + matured;
        *matured_out = matured;
        if suffix < u64::from(nblocks)
            && coarse.struct_pending + coarse.meta_free > 0
            && !sift_fsm_tail_enough(suffix, nblocks, false)
        {
            let end = if u64::from(nblocks) > suffix { nblocks - suffix as u32 } else { 0 };
            if end > 0 {
                suffix += sift_fsm_tail_pending_meta_blocks(rel, end);
            }
        }
        if (suffix > 0 && nblocks > hw)
            || sift_fsm_tail_enough(suffix, nblocks, false)
            || room < SIFT_TAIL_SHRINK_MIN_BLOCKS
        {
            return suffix;
        }
        let cx = sift_mem_allocset_create(pg::CurrentMemoryContext, c"sift tail preview".as_ptr());
        let old = pg::CurrentMemoryContext;
        pg::CurrentMemoryContext = cx;
        (crate::host::bindings().crt.sift_horizon_vacuum_read_begin)(rel_ptr);
        let preview = guard(|| {
            let meta = sift_col_meta_read(rel_ptr);
            let mut key = [0u8; SIFT_BOUND_BYTES];
            let slab_start = sift_tail_slab_run_start(rel, hw);
            let t = sift_tail_collect(rel, &meta, slab_start, &mut key, None);
            let mut cut = 0u32;
            let mut pick = sift_f2_wire::tail_plan::Pick::default();
            let lo_cut = hw - (room.min(u64::from(hw)) as u32);
            if sift_tail_pick_cut(
                t.span,
                t.part,
                t.n,
                hw,
                t.slab_lo == hw || t.slab_pins,
                room.min(SIFT_TAIL_MOVE_BLOCKS),
                SIFT_TAIL_SHRINK_MIN_BLOCKS as u32,
                lo_cut,
                &mut cut,
            ) {
                u64::from(hw - cut)
            } else if sift_tail_pick(t.span, t.n, hw, room, SIFT_TAIL_SHRINK_MIN_BLOCKS as u32, &mut pick) {
                room.min(u64::from(hw - pick.below_cut))
            } else {
                suffix
            }
        });
        (crate::host::bindings().crt.sift_horizon_vacuum_read_end)(rel_ptr);
        pg::CurrentMemoryContext = old;
        pg::MemoryContextDelete(cx);
        match preview {
            Ok(v) => v,
            Err(e) => {
                pg_global::result(|| Err(SiftError::from(e)));
                0
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2v_tail_tier(rel: *mut HostRel) -> c_int {
    // SAFETY: `rel` is a valid open relation.
    unsafe {
        let meta = sift_col_meta_read(rel);
        if (meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) == 0 {
            return -1;
        }
        let nblocks = pg::RelationGetNumberOfBlocksInFork(rel.cast(), pg::ForkNumber::MAIN_FORKNUM);
        let hw = meta.high_water;
        let coarse = sift_fsm_tail_coarse(&*rel, hw, nblocks);
        if !sift_fsm_tail_coarse_eligible(Some(&coarse), hw, false) {
            return -1;
        }
        if (crate::host::bindings().maint.sift_maint_standby_blocks_tail)() {
            (crate::host::bindings().maint.sift_maint_note_tail_deferred)(pg::MyDatabaseId);
            return -1;
        }
        let mut matured = 0u64;
        let suffix = tail_reclaimable_blocks(&*rel, hw, nblocks, &coarse, &mut matured);
        if (suffix == 0 || (nblocks <= hw && !sift_fsm_tail_enough(suffix, nblocks, false)))
            && !sift_fsm_tail_enough(matured, nblocks, false)
        {
            return -1;
        }
        if !(crate::host::bindings().f1.sift_maint_standby_streams)() && suffix * 4 >= u64::from(hw) {
            SIFT_TIER_P1
        } else {
            SIFT_TIER_P3
        }
    }
}

#[pg_entry(export)]
pub unsafe fn sift_compact_par_worker(seg: *mut DsmSegment, toc: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: PostgreSQL invokes this parallel worker entry with live DSM segment and TOC pointers.
    guard(|| unsafe {
        let mut w = ParWorker::default();
        (crate::host::bindings().crt.sift_par_worker_begin)((&raw mut w).cast(), toc.cast());
        let shared = sift_pg_base::guard::opt_slice_mut(w.shared.cast::<u8>(), 140 + size_of::<pg::SharedFileSet>());
        pg::SharedFileSetAttach(shared[140..].as_mut_ptr().cast(), seg.cast());
        let rel = if !w.index.is_null() { w.index } else { w.heap };
        sift_compact_par_run_shares(&*rel, w.shared, w.parts);
        (crate::host::bindings().crt.sift_par_worker_end)((&raw mut w).cast());
    })
    .map_err(SiftError::from)
}

#[pg_entry(export)]
pub unsafe fn sift_maint_partition_worker(_seg: *mut DsmSegment, toc: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: PostgreSQL invokes this parallel worker entry with a live TOC pointer.
    guard(|| unsafe {
        let mut w = ParWorker::default();
        (crate::host::bindings().crt.sift_par_worker_begin)((&raw mut w).cast(), toc.cast());
        let q = &*w.shared.cast::<CMaintQueue>();
        sift_pg_sys::version::tranche_register(q.commit_tranche, SIFT_MAINT_COMMIT_TRANCHE.as_ptr());
        sift_maint_par_worker_run(
            w.heap.as_ref(),
            w.index.as_ref(),
            PgRef::from_raw(w.shared.cast()),
            PgRef::from_raw(w.parts.cast()),
        );
        (crate::host::bindings().crt.sift_par_worker_end)((&raw mut w).cast());
    })
    .map_err(SiftError::from)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_fanout() -> i64 {
    // SAFETY: static limit name.
    unsafe { crate::c::sift_host_limit_get(c"compact_fanout".as_ptr(), SIFT_COMPACT_FANOUT) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_l0_fanout() -> i64 {
    // SAFETY: static limit name.
    unsafe { crate::c::sift_host_limit_get(c"compact_l0_fanout".as_ptr(), SIFT_COMPACT_L0_FANOUT) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_l0_max() -> i64 {
    // SAFETY: static limit name.
    unsafe { crate::c::sift_host_limit_get(c"compact_l0_max".as_ptr(), SIFT_COMPACT_L0_MAX) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_l1_max() -> i64 {
    // SAFETY: static limit name.
    unsafe { crate::c::sift_host_limit_get(c"compact_l1_max".as_ptr(), SIFT_COMPACT_L1_MAX) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2v_naptime_ms() -> c_int {
    // SAFETY: single-backend GUC integer.
    unsafe { sift_maintenance_naptime }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2v_is_autovac() -> bool {
    // SAFETY: backend global `MyBackendType`.
    unsafe { pg::MyBackendType == pg::BackendType::B_AUTOVAC_WORKER }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_rowbuf_caps(rows: *mut c_int, elems: *mut u32) {
    // SAFETY: caller passes valid output pointers.
    unsafe {
        *rows = crate::c::sift_host_limit_get(c"rowbuf_rows".as_ptr(), ROWBUF_MAX_ROWS) as c_int;
        *elems = crate::c::sift_host_limit_get(c"rowbuf_elems".as_ptr(), ROWBUF_MAX_ELEMS) as u32;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_gate_compact() {
    #[cfg(feature = "testing")]
    // SAFETY: test phase gate hook.
    unsafe {
        sift_test_phase_wait(SIFT_F2_GATE_COMPACT);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_gate_release() {
    #[cfg(feature = "testing")]
    unsafe {
        if sift_test_release_gate.load(Ordering::Relaxed) {
            sift_test_wait(6);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_gate_rows() {
    #[cfg(feature = "testing")]
    // SAFETY: test phase gate hook.
    unsafe {
        sift_test_phase_wait(SIFT_F2_GATE_COMPACT_ROWS);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_gate_parallel() {
    #[cfg(feature = "testing")]
    // SAFETY: test phase gate hook.
    unsafe {
        sift_test_phase_wait(SIFT_F2_GATE_COMPACT_PAR_SHARE);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_gate_fold(folded: bool) {
    #[cfg(feature = "testing")]
    if folded {
        // SAFETY: test crash point hook.
        (crate::host::bindings().crt.sift_crash_point)(SIFT_CP_COL_DELTA_FOLD_POST_P2);
    }
    #[cfg(not(feature = "testing"))]
    let _ = folded;
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2c_gate_vacuum() {
    #[cfg(feature = "testing")]
    // SAFETY: test phase gate hook.
    unsafe {
        sift_test_phase_wait(SIFT_F2_GATE_VACUUM_COMPACTED);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_bridge_slots_finish(list: *mut pg::List, committed: bool) {
    // SAFETY: `list` is null or a valid PostgreSQL integer `List`.
    unsafe {
        if list.is_null() {
            return;
        }
        for cell in sift_pg_base::guard::opt_slice((*list).elements, (*list).length.max(0) as usize) {
            (crate::host::bindings().scope.sift_f2s_bridge_finish)(cell.int_value, committed);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_compact_note(res: *const c_void, is_join: bool, done: bool) {
    #[cfg(feature = "testing")]
    // SAFETY: caller passes a valid `SiftCompactResult` pointer.
    unsafe {
        sift_compact_note(res, is_join, done);
    }
    #[cfg(not(feature = "testing"))]
    let _ = (res, is_join, done);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_mem_cx_allocated(cx: *mut HostMemCtx, recurse: bool) -> usize {
    // SAFETY: `cx` is a valid PostgreSQL `MemoryContext`.
    unsafe { if recurse { pg::MemoryContextMemAllocated(cx.cast(), true) } else { pg_mcxt_mem_allocated(&*cx) } }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_par_env(
    rel: *mut HostRel,
    w: *mut c_int,
    mm: *mut c_int,
    mp: *mut c_int,
    blk: *mut bool,
    rid: *mut u32,
) {
    // SAFETY: `rel` and all output pointers are valid.
    unsafe {
        #[cfg(feature = "testing")]
        let workers = sift_vacuum_parallel_workers.max(sift_test_compact_parallel_workers);
        #[cfg(not(feature = "testing"))]
        let workers = sift_vacuum_parallel_workers;
        *w = workers;
        let rel_d = &*rel.cast::<pg::RelationData>();
        let local_bufs = (*rel_d.rd_rel).relpersistence == pg::RELPERSISTENCE_TEMP as c_char;
        *blk = sift_f2v_is_autovac() || pg::IsInParallelMode() || local_bufs;
        *mm = pg::max_parallel_maintenance_workers;
        *mp = pg::max_parallel_workers;
        *rid = rel_d.rd_id;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2v_par_env(
    rel: *mut HostRel,
    mm: *mut c_int,
    mp: *mut c_int,
    blk: *mut bool,
    is_idx: *mut bool,
    rid: *mut u32,
) {
    // SAFETY: `rel` and all output pointers are valid.
    unsafe {
        let rel_d = &*rel.cast::<pg::RelationData>();
        let local_bufs = (*rel_d.rd_rel).relpersistence == pg::RELPERSISTENCE_TEMP as c_char;
        *blk = pg::IsInParallelMode() || local_bufs;
        *is_idx = !rel_d.rd_index.is_null();
        *mm = pg::max_parallel_maintenance_workers;
        *mp = pg::max_parallel_workers;
        *rid = rel_d.rd_id;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2v_sweep_env(
    rel: *mut HostRel,
    pw: *mut bool,
    ip: *mut bool,
    lb: *mut bool,
    vw: *mut c_int,
    pwk: *mut c_int,
    mw: *mut c_int,
) {
    // SAFETY: `rel` and all output pointers are valid.
    unsafe {
        let rel_d = &*rel.cast::<pg::RelationData>();
        *pw = pg::ParallelWorkerNumber >= 0;
        *ip = pg::IsInParallelMode();
        *lb = (*rel_d.rd_rel).relpersistence == pg::RELPERSISTENCE_TEMP as c_char;
        *vw = sift_vacuum_parallel_workers;
        *pwk = pg::max_parallel_workers;
        *mw = pg::max_parallel_maintenance_workers;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_par_fileset_init(fs: *mut pg::SharedFileSet, pcxt: *mut pg::ParallelContext) {
    // SAFETY: `fs` and `pcxt` are valid PostgreSQL pointers.
    unsafe { pg::SharedFileSetInit(fs, (*pcxt).seg) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_par_finish_workers(pcxt: *mut pg::ParallelContext, cx: *mut HostMemCtx) -> bool {
    // SAFETY: `pcxt` and `cx` are valid PostgreSQL pointers.
    unsafe {
        let mut space = false;
        for w in sift_pg_base::guard::opt_slice((*pcxt).worker, (*pcxt).nworkers_launched.max(0) as usize) {
            if let Err(e) = guard(|| pg::WaitForBackgroundWorkerShutdown(w.bgwhandle)) {
                pg::CurrentMemoryContext = cx.cast();
                let err: SiftError = e.into();
                if let Some(rep) = err.report() {
                    if rep.sqlerrcode == pg::ERRCODE_DISK_FULL as c_int || rep.sqlerrcode == pg::ERRCODE_OUT_OF_MEMORY {
                        space = true;
                    }
                }
            }
        }
        space
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_par_write_wide(
    fs: *mut pg::SharedFileSet,
    share: u32,
    ext: *const CSiftExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = guard(|| {
            let name = format!("sift_compact_wide.{share}\0");
            let f = pg::BufFileCreateFileSet(&mut (*fs).fs, name.as_ptr().cast());
            pg::BufFileWrite(f, ext.cast(), (n as usize) * size_of::<CSiftExtent>());
            pg::BufFileClose(f);
        })
        .map_err(SiftError::from);
        super::write_status(err.as_mut(), res)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2v_par_queue_init(q: *mut CMaintQueue, is_index: bool, relid: u32, slice_kb: c_int) {
    // SAFETY: `q` points to a valid `CMaintQueue` in shared memory.
    unsafe {
        let mut tranche = MAINT_COMMIT_TRANCHE_ID.load(Ordering::Relaxed);
        if tranche <= 0 {
            tranche = sift_tranche_shared(SIFT_MAINT_COMMIT_TRANCHE.as_ptr());
            MAINT_COMMIT_TRANCHE_ID.store(tranche, Ordering::Relaxed);
        }
        let q = &mut *q;
        q.common_heap = if is_index { 0 } else { relid };
        q.common_index = if is_index { relid } else { 0 };
        q._common_rest = [0u8; 36];
        q.slice_kb = slice_kb;
        q.commit_tranche = tranche;
        pg::LWLockInitialize(q.commit_lock.as_mut_ptr().cast(), tranche);
        q.next.store(0, Ordering::Relaxed);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2v_par_drain_begin(
    rel: *mut HostRel,
    mode: pg::LOCKMODE,
    q: *mut CMaintQueue,
    prev: *mut *mut pg::LWLock,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = guard(|| {
            pg::LockRelation(rel.cast(), mode);
            *prev = sift_maint_par_commit_lock_ptr;
            sift_maint_par_commit_lock_ptr = (*q).commit_lock.as_mut_ptr().cast();
        })
        .map_err(SiftError::from);
        super::write_status(err.as_mut(), res)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2v_par_drain_end(rel: *mut HostRel, mode: pg::LOCKMODE, prev: *mut pg::LWLock) {
    // SAFETY: restores the saved commit lock pointer and releases `rel`'s lock.
    unsafe {
        sift_maint_par_commit_lock_ptr = prev;
        pg::UnlockRelation(rel.cast(), mode);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2v_vm_read_page(heap: *mut HostRel, blk: u32, words: *mut u64) {
    // SAFETY: `heap` is a valid relation and `words` points to an 8 KiB buffer.
    unsafe {
        let buf = pg::ReadBufferExtended(
            heap.cast(),
            pg::ForkNumber::VISIBILITYMAP_FORKNUM,
            blk,
            pg::ReadBufferMode::RBM_ZERO_ON_ERROR,
            ptr::null_mut(),
        );
        pg::LockBuffer(buf, pg::BufferLockMode::BUFFER_LOCK_SHARE);
        let dst = sift_pg_base::guard::opt_slice_mut(words.cast::<u8>(), BLCKSZ);
        let src = sift_pg_base::guard::opt_slice(pg::BufferGetPage(buf).cast::<u8>(), BLCKSZ);
        dst.fill(0);
        if let (Some(d), Some(s)) = (dst.get_mut(..SIFT_VM_MAPSIZE), src.get(24..24 + SIFT_VM_MAPSIZE)) {
            d.copy_from_slice(s);
        }
        pg::UnlockReleaseBuffer(buf);
        #[cfg(feature = "testing")]
        sift_vm_page_reads.fetch_add(1, Ordering::Relaxed);
        #[cfg(target_endian = "big")]
        for w in sift_pg_base::guard::opt_slice_mut(words, SIFT_VM_MAPSIZE / size_of::<u64>()) {
            *w = w.swap_bytes();
        }
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2c_test_delete_aborted_subxact(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    d: *const CSiftPartDesc,
    spec: *const CSiftPartSpec,
    n: c_int,
) {
    // SAFETY: caller runs inside an active transaction with valid pointers.
    unsafe {
        let cx = pg::CurrentMemoryContext;
        let owner = pg::CurrentResourceOwner;
        pg::BeginInternalSubTransaction(ptr::null());
        let xid = pg::GetCurrentTransactionId();
        crate::f2::storage::compact::runner::adopt_api::sift_compact_test_delete_first(
            &*rel,
            part_id,
            &*key_lo.cast::<[u8; SIFT_BOUND_BYTES]>(),
            &*d,
            &*spec,
            n,
            xid,
        );
        pg::RollbackAndReleaseCurrentSubTransaction();
        pg::CurrentMemoryContext = cx;
        pg::CurrentResourceOwner = owner;
    }
}
