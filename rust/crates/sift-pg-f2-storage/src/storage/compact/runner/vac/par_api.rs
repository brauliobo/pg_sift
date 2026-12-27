//! Direct C-ABI entrypoints replacing `src/col/f2/vacuum/parallel.c` (193 C LOC).

use crate::host::sift_maint_step_lock;
pub(crate) use crate::host::{
    sift_par_end, sift_par_enter, sift_par_launch, sift_par_setup, sift_par_wait,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{HostMemCtx, HostRel};

use crate::f2::storage::abi::base::{
    pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset, sift_f2d_mcxt_switch,
};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::vacuum_vm::{
    sift_vm_dirty_init, sift_vm_dirty_mark_tail, sift_vm_dirty_scan_words,
};
use crate::host::{sift_maint_set_slice_kb, sift_mem_budget_bytes};

use crate::storage::compact::runner::pg_try::SIFT_BUDGET_MAINT_MEM;
use crate::storage::compact::runner::pg_try::pg_try_void;
use crate::storage::compact::runner::pg_try::run_pg_call_out;

const SIFT_VM_MAPSIZE: usize = 8192 - 24;
const SIFT_VM_BLOCKS_PER_PAGE: u32 = (SIFT_VM_MAPSIZE as u32) * 4;

use crate::f2::consts::VISIBILITYMAP_ALL_VISIBLE;
const VISIBILITYMAP_ALL_FROZEN: u8 = 0x02;
const PG_MAX_BLOCK_NUMBER: u32 = 0xFFFF_FFFE;
use crate::storage::compact::runner::vac::run_api::sift_compact_foreground;

use sift_pg_table::types::SIFT_MAINT_WINDOW;

use crate::f2::consts::SIFT_MK_COMPACT_PART;

use crate::f2::consts::SIFT_MSTEP_DONE;

use crate::abi::SIFT_MEM_MIN_MAINT_BYTES;
use crate::f2::consts::SIFT_MSTEP_DEFERRED;
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;

pub use sift_pg_table::types::CSiftMaintWindow;

/// C-ABI mirror of `MaintQueue` (shared DSM struct for `sift_maint_partition_worker`).
#[repr(C)]
#[derive(Debug)]
pub struct CMaintQueue {
    pub common_heap: u32,
    pub common_index: u32,
    pub _common_rest: [u8; 36],
    pub next: AtomicU32,
    pub slice_kb: c_int,
    pub commit_tranche: c_int,
    pub commit_lock: [u8; 16],
}

use crate::host::sift_vac_settle;
use crate::storage::compact::runner::rust_deps::sift_f2_store_open;

use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2v_par_drain_begin, sift_f2v_par_drain_end, sift_f2v_par_env, sift_f2v_par_leader_ptrs,
    sift_f2v_par_queue_init, sift_f2v_vm_bounds, sift_f2v_vm_read_page,
};

use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_check_interrupts;
use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_visit;

/// # Safety
/// `ds` must point to a valid `SiftVmDirtySet`; `heap` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_capture(
    ds: *mut c_void,
    heap: *mut HostRel,
    vm_flag: u8,
    mut limit: u32,
) -> u32 {
    // SAFETY: reads VM fork pages via PG leaf primitive and scans dirty words in Rust.
    unsafe {
        let (mut nblocks, mut nvm) = (0u32, 0u32);
        if heap.is_null() || !sift_f2v_vm_bounds(heap, &mut nblocks, &mut nvm) || nvm == 0 {
            ptr::write_bytes(ds.cast::<u8>(), 0, 32);
            *ds.cast::<u8>().add(24) = 1; // all_dirty = true (offset 24 in SiftVmDirtySet)
            return 0;
        }
        limit = limit.min(nblocks);
        sift_vm_dirty_init(ds.cast(), limit);
        let nwords = SIFT_VM_MAPSIZE / 8;
        let mut words = [0u64; 1024];
        let mut m = 0u32;
        while u64::from(m) * u64::from(SIFT_VM_BLOCKS_PER_PAGE) < u64::from(limit) {
            let base = m * SIFT_VM_BLOCKS_PER_PAGE;
            if m >= nvm {
                sift_vm_dirty_mark_tail(ds.cast(), base);
                break;
            }
            sift_f2v_vm_read_page(heap, m, words.as_mut_ptr());
            if vm_flag == VISIBILITYMAP_ALL_FROZEN {
                for w in &mut words[..nwords] {
                    *w >>= 1;
                }
            }
            sift_vm_dirty_scan_words(ds.cast(), base, words.as_ptr(), nwords as c_int);
            m += 1;
        }
        u64::from(nblocks).min(u64::from(nvm) * u64::from(SIFT_VM_BLOCKS_PER_PAGE)) as u32
    }
}

/// # Safety
/// `ds` must point to a valid `SiftVmDirtySet`; `heap` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_dirty_build(ds: *mut c_void, heap: *mut HostRel) {
    // SAFETY: forwards to `sift_vm_dirty_capture`.
    unsafe {
        let _ = sift_vm_dirty_capture(ds, heap, VISIBILITYMAP_ALL_VISIBLE, PG_MAX_BLOCK_NUMBER);
    }
}

/// Drains partition window items across leader and background workers.
///
/// # Safety
/// `rel`, `queue`, and `window` must be valid DSM/PG pointers.
/// Parallel maintenance worker body (replaces `if (w.heap) ...` orchestration in C).
///
/// # Safety
/// Called from `sift_maint_partition_worker` with valid worker pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_par_worker_run(
    heap: *mut HostRel,
    index: *mut HostRel,
    queue_p: *mut c_void,
    window_p: *mut c_void,
) {
    unsafe {
        if !heap.is_null() {
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_cache_off(true);
            crate::storage::compact::runner::vac::maint_api::sift_horizon_vacuum_read_begin(heap);
            sift_maint_par_drain(heap, queue_p, window_p);
            crate::host::sift_horizon_vacuum_read_end(heap);
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_cache_off(false);
        } else {
            sift_maint_par_drain(index, queue_p, window_p);
        }
    }
}

pub(crate) unsafe fn sift_maint_par_drain(
    rel: *mut HostRel,
    queue_p: *mut c_void,
    window_p: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals in outer C-ABI frame.
    unsafe {
        crate::storage::compact::runner::pg_try::run_pg_call(rel, || {
            sift_f2v_visit(0);
            let queue = queue_p.cast::<CMaintQueue>();
            let window = window_p.cast::<CSiftMaintWindow>();
            let store = sift_f2_store_open(rel);
            let mut max_m = 0;
            let mut max_p = 0;
            let mut blocked = false;
            let mut is_index = false;
            let mut relid = 0u32;
            sift_f2v_par_env(
                rel,
                &mut max_m,
                &mut max_p,
                &mut blocked,
                &mut is_index,
                &mut relid,
            );
            let table = !is_index;
            let cx = sift_mem_allocset_create(
                sift_f2d_current_mcxt(),
                c"sift partition compaction".as_ptr(),
            );
            let mode =
                sift_maint_step_lock(SIFT_MK_COMPACT_PART as u32, (*window).entries[0].part_id);
            let mut prev_lock = ptr::null_mut();
            sift_f2v_par_drain_begin(rel, mode, queue.cast(), &mut prev_lock);
            let saved = sift_maint_set_slice_kb((*queue).slice_kb);
            struct DrainGuard {
                rel: *mut HostRel,
                mode: c_int,
                prev_lock: *mut c_void,
                saved: c_int,
                cx: *mut HostMemCtx,
            }
            impl Drop for DrainGuard {
                fn drop(&mut self) {
                    // SAFETY: restores commit lock, slice_kb, relation lock, and deletes `cx`.
                    unsafe {
                        sift_f2v_par_drain_end(self.rel, self.mode, self.prev_lock);
                        let _ = sift_maint_set_slice_kb(self.saved);
                        sift_f2d_mcxt_delete(self.cx);
                    }
                }
            }
            let _g = DrainGuard {
                rel,
                mode,
                prev_lock,
                saved,
                cx,
            };
            let n_win = (*window).n.max(0) as u32;
            loop {
                let i = (*queue).next.fetch_add(1, Ordering::AcqRel);
                if i >= n_win {
                    break;
                }
                let iu = i as usize;
                pg_try_void(move || {
                    sift_f2v_check_interrupts();
                    let w = &mut *window;
                    if table {
                        let old = sift_f2d_mcxt_switch(cx);
                        let mut b = u64::MAX;
                        let deferred = sift_vac_settle(
                            rel.cast(),
                            store.cast(),
                            &w.entries[iu],
                            sift_pg_core::sys::common::CFullTransactionId { value: w.horizon },
                            sift_pg_core::sys::common::CFullTransactionId { value: w.raw },
                            sift_pg_core::sys::common::CFullTransactionId { value: w.target },
                            w.aggressive,
                            w.keep_dead,
                            &mut b,
                        );
                        w.steps[iu] = if deferred {
                            SIFT_MSTEP_DEFERRED
                        } else {
                            SIFT_MSTEP_DONE
                        };
                        sift_f2d_mcxt_switch(old);
                    } else {
                        w.steps[iu] = sift_compact_foreground(
                            rel,
                            &(*store).spec,
                            &w.entries[iu],
                            w.horizon,
                            w.cut,
                            cx,
                            u64::MAX,
                            &mut w.written[iu],
                            false,
                            w.backpressure,
                            ptr::null_mut(),
                        );
                    }
                    sift_f2d_mcxt_reset(cx);
                })?;
            }
            Ok(())
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_maint_window`.
pub unsafe extern "C" fn sift_maint_window(
    rel: *mut HostRel,
    window: *mut CSiftMaintWindow,
) -> bool {
    // SAFETY: zero live `Drop` locals in C-ABI frame.
    unsafe {
        run_pg_call_out(rel, false, || {
            let (mut max_maint, mut max_par, mut blocked, mut is_index, mut relid) =
                (0, 0, false, false, 0u32);
            sift_f2v_par_env(
                rel,
                &mut max_maint,
                &mut max_par,
                &mut blocked,
                &mut is_index,
                &mut relid,
            );
            let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
            let reserved = size_of::<CMaintQueue>() + 2 * size_of::<CSiftMaintWindow>();
            let mut n = (*window).n.min(max_maint).min(max_par + 1);
            let mem_cap = (budget.saturating_sub(reserved) / SIFT_MEM_MIN_MAINT_BYTES) as c_int;
            n = n.min(mem_cap);
            if n < 2 || blocked {
                return Ok(false);
            }
            let leader = sift_par_enter(false);
            if !sift_par_setup(
                leader,
                c"sift_maint_partition_worker".as_ptr(),
                n - 1,
                size_of::<CMaintQueue>(),
                size_of::<CSiftMaintWindow>(),
                ptr::null_mut(),
            ) {
                pg_free(leader);
                return Ok(false);
            }
            let (mut sh_raw, mut parts_raw) = (ptr::null_mut(), ptr::null_mut());
            sift_f2v_par_leader_ptrs(leader, &mut sh_raw, &mut parts_raw);
            let queue = sh_raw.cast::<CMaintQueue>();
            let slice_kb = ((budget.saturating_sub(reserved)) / (n as usize) / 1024) as c_int;
            sift_f2v_par_queue_init(queue.cast(), is_index, relid, slice_kb);
            ptr::copy_nonoverlapping(
                window.cast::<u8>(),
                parts_raw.cast::<u8>(),
                size_of::<CSiftMaintWindow>(),
            );
            let launched =
                sift_par_launch(leader, c"maintenance".as_ptr(), rel, n - 1, ptr::null_mut());
            if launched {
                struct ParEndGuard(*mut sift_abi::HostParallelLeader);
                impl Drop for ParEndGuard {
                    fn drop(&mut self) {
                        // SAFETY: tears down parallel context unconditionally.
                        unsafe {
                            sift_par_end(self.0);
                            pg_free(self.0);
                        }
                    }
                }
                let _g = ParEndGuard(leader);
                pg_try_void(move || {
                    sift_maint_par_drain(rel, sh_raw, parts_raw);
                    sift_par_wait(leader);
                    ptr::copy_nonoverlapping(
                        parts_raw.cast::<u8>(),
                        window.cast::<u8>(),
                        size_of::<CSiftMaintWindow>(),
                    );
                })?;
            } else {
                pg_free(leader);
            }
            Ok(launched)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_maint_index_window`.
pub unsafe fn sift_maint_index_window(
    rel: *mut HostRel,
    window: *mut CSiftMaintWindow,
    entries: *const CSiftPartitionEntry,
    remaining: c_int,
) -> bool {
    // SAFETY: slices up to `SIFT_MAINT_WINDOW` non-delta partitions and launches parallel window.
    unsafe {
        sift_f2v_visit(1);
        let lim = (remaining.max(0) as usize).min(SIFT_MAINT_WINDOW);
        let mut n = 0usize;
        while n < lim && ((*entries.add(n)).flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
            n += 1;
        }
        (*window).n = n.max(1) as c_int;
        if n < 2 {
            return false;
        }
        ptr::copy_nonoverlapping(entries, (*window).entries.as_mut_ptr(), n);
        ptr::write_bytes((*window).written.as_mut_ptr(), 0, n);
        sift_maint_window(rel, window)
    }
}

pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
