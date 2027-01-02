use crate::f2::storage::abi::base::{pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::vacuum_vm::{sift_vm_dirty_init, sift_vm_dirty_mark_tail, sift_vm_dirty_scan_words};
use crate::storage::compact::runner::pg_try::{SIFT_BUDGET_MAINT_MEM, pg_try_void, run_pg_call_out};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::vacuum::VacuumRel;
use sift_pg_base::pg::{check_interrupts, guard};
use sift_pg_f2_storage::storage::compact::vacuum_vm::CVmDirtySet;
const SIFT_VM_MAPSIZE: usize = 8192 - 24;
const SIFT_VM_BLOCKS_PER_PAGE: u32 = (SIFT_VM_MAPSIZE as u32) * 4;
use crate::f2::consts::VISIBILITYMAP_ALL_VISIBLE;
const VISIBILITYMAP_ALL_FROZEN: u8 = 0x02;
const PG_MAX_BLOCK_NUMBER: u32 = 0xFFFF_FFFE;
use crate::abi::SIFT_MEM_MIN_MAINT_BYTES;
use crate::f2::consts::{SIFT_MK_COMPACT_PART, SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE};
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::storage::compact::runner::vac::run_api::sift_compact_foreground;
pub use sift_pg_table::types::CSiftMaintWindow;
use sift_pg_table::types::SIFT_MAINT_WINDOW;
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
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2v_par_drain_begin, sift_f2v_par_drain_end, sift_f2v_par_env, sift_f2v_par_leader_ptrs,
    sift_f2v_par_queue_init, sift_f2v_vm_bounds, sift_f2v_vm_read_page,
};
use crate::host::{DeadRowRule, SettleLimits, VacuumTable, settle};
use crate::storage::compact::runner::rust_deps::sift_f2_store_open;
use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_visit;
pub extern "C" fn sift_vm_dirty_capture(
    ds: Option<&mut sift_abi::handles::SiftVmDirtySet>,
    heap: Option<&HostRel>,
    vm_flag: u8,
    mut limit: u32,
) -> u32 {
    let Some(ds) = ds else { return 0 };
    let ds = ptr::from_mut(ds).cast::<CVmDirtySet>();
    unsafe {
        let (mut nblocks, mut nvm) = (0u32, 0u32);
        let Some(heap) = heap else {
            ds.write(CVmDirtySet { all_dirty: true, ..Default::default() });
            return 0;
        };
        let heap = heap.as_ptr();
        if !sift_f2v_vm_bounds(heap, &mut nblocks, &mut nvm) || nvm == 0 {
            ds.write(CVmDirtySet { all_dirty: true, ..Default::default() });
            return 0;
        }
        limit = limit.min(nblocks);
        ds.write(sift_vm_dirty_init(limit));
        let dirty = &mut *ds;
        let nwords = SIFT_VM_MAPSIZE / 8;
        let mut words = [0u64; 1024];
        let mut m = 0u32;
        while u64::from(m) * u64::from(SIFT_VM_BLOCKS_PER_PAGE) < u64::from(limit) {
            let base = m * SIFT_VM_BLOCKS_PER_PAGE;
            if m >= nvm {
                sift_vm_dirty_mark_tail(dirty, base);
                break;
            }
            sift_f2v_vm_read_page(heap, m, words.as_mut_ptr());
            if vm_flag == VISIBILITYMAP_ALL_FROZEN {
                for w in &mut words[..nwords] {
                    *w >>= 1;
                }
            }
            sift_vm_dirty_scan_words(dirty, base, &words[..nwords]);
            m += 1;
        }
        u64::from(nblocks).min(u64::from(nvm) * u64::from(SIFT_VM_BLOCKS_PER_PAGE)) as u32
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_vm_dirty_build(ds: Option<&mut sift_abi::handles::SiftVmDirtySet>, heap: Option<&HostRel>) {
    let _ = sift_vm_dirty_capture(ds, heap, VISIBILITYMAP_ALL_VISIBLE, PG_MAX_BLOCK_NUMBER);
}
pub extern "C" fn sift_maint_par_worker_run(
    heap: Option<&HostRel>,
    index: Option<&HostRel>,
    queue_p: Option<PgRef<'_, CMaintQueue>>,
    window_p: Option<PgRef<'_, CSiftMaintWindow>>,
) {
    unsafe {
        if let Some(heap) = heap {
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_cache_off(true);
            (crate::host::bindings().crt.sift_horizon_vacuum_read_begin)(heap.as_ptr());
            sift_maint_par_drain(heap, queue_p, window_p);
            (crate::host::bindings().crt.sift_horizon_vacuum_read_end)(heap.as_ptr());
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_cache_off(false);
        } else if let Some(index) = index {
            sift_maint_par_drain(index, queue_p, window_p);
        }
    }
}
pub(crate) fn sift_maint_par_drain(
    relation: &HostRel,
    queue_p: Option<PgRef<'_, CMaintQueue>>,
    window_p: Option<PgRef<'_, CSiftMaintWindow>>,
) {
    unsafe {
        let rel = relation.as_ptr();
        crate::storage::compact::runner::pg_try::run_pg_call(Some(relation), || {
            sift_f2v_visit(0);
            let queue = queue_p.ok_or_else(|| sift_host::SiftError::invariant("missing maintenance queue"))?.as_ptr();
            let window =
                window_p.ok_or_else(|| sift_host::SiftError::invariant("missing maintenance window"))?.as_ptr();
            let store = sift_f2_store_open(rel);
            let mut max_m = 0;
            let mut max_p = 0;
            let mut blocked = false;
            let mut is_index = false;
            let mut relid = 0u32;
            sift_f2v_par_env(rel, &mut max_m, &mut max_p, &mut blocked, &mut is_index, &mut relid);
            let table = !is_index;
            let cx = sift_mem_allocset_create(
                sift_pg_base::pg::context(sift_f2d_current_mcxt()),
                c"sift partition compaction",
            )
            .as_ptr();

            let mode = (crate::host::bindings().maint.sift_maint_step_lock)(
                SIFT_MK_COMPACT_PART as u32,
                (*window).entries[0].part_id,
            );
            let mut prev_lock = ptr::null_mut();
            sift_pg_base::host_result!(sift_f2v_par_drain_begin(rel, mode, queue.cast(), &mut prev_lock))?;
            let saved = (crate::host::bindings().crt.sift_maint_set_slice_kb)((*queue).slice_kb);
            struct DrainGuard {
                rel: *mut HostRel,
                mode: c_int,
                prev_lock: *mut c_void,
                saved: c_int,
                cx: *mut HostMemCtx,
            }
            impl Drop for DrainGuard {
                fn drop(&mut self) {
                    unsafe {
                        sift_f2v_par_drain_end(self.rel, self.mode, self.prev_lock.cast());
                        let _ = (crate::host::bindings().crt.sift_maint_set_slice_kb)(self.saved);
                        sift_f2d_mcxt_delete(self.cx);
                    }
                }
            }
            let _g = DrainGuard { rel, mode, prev_lock: prev_lock.cast(), saved, cx };
            let n_win = (*window).n.max(0) as u32;
            loop {
                let i = (*queue).next.fetch_add(1, Ordering::AcqRel);
                if i >= n_win {
                    break;
                }
                let iu = i as usize;
                check_interrupts()?;
                if table {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                    let table = VacuumTable::open(VacuumRel::new(rel))?;
                    let limits = SettleLimits {
                        horizon: (*window).horizon,
                        raw: (*window).raw,
                        target: (*window).target,
                        aggressive: (*window).aggressive,
                    };
                    let entry = &*(&raw const (*window).entries[iu]).cast();
                    let deferred =
                        settle(table, entry, limits, DeadRowRule::of_window((*window).keep_dead), &mut { u64::MAX })?;
                    (*window).steps[iu] = if deferred { SIFT_MSTEP_DEFERRED } else { SIFT_MSTEP_DONE };
                    drop(_mcxt);
                    guard(|| sift_f2d_mcxt_reset(cx))?;
                    continue;
                }
                pg_try_void(move || {
                    let store_ref = &*store;
                    (*window).steps[iu] = sift_compact_foreground(
                        relation,
                        &store_ref.spec,
                        &(*window).entries[iu],
                        (*window).horizon,
                        (*window).cut,
                        &*cx,
                        u64::MAX,
                        &mut (*window).written[iu],
                        (*window).merge_all,
                        (*window).backpressure,
                        None,
                    );
                    sift_f2d_mcxt_reset(cx);
                })?;
            }
            Ok(())
        });
    }
}
pub fn sift_maint_window(rel: &HostRel, window: &mut CSiftMaintWindow) -> bool {
    unsafe {
        run_pg_call_out(rel, false, || {
            let (mut max_maint, mut max_par, mut blocked, mut is_index, mut relid) = (0, 0, false, false, 0u32);
            sift_f2v_par_env(rel.as_ptr(), &mut max_maint, &mut max_par, &mut blocked, &mut is_index, &mut relid);
            let budget = (crate::host::bindings().crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 1, 1);
            let reserved = size_of::<CMaintQueue>() + 2 * size_of::<CSiftMaintWindow>();
            let mut n = window.n.min(max_maint).min(max_par + 1);
            let mem_cap = (budget.saturating_sub(reserved) / SIFT_MEM_MIN_MAINT_BYTES) as i32;
            n = n.min(mem_cap);
            if n < 2 || blocked {
                return Ok(false);
            }
            let leader = (crate::host::bindings().crt.sift_par_enter)(false);
            if !(crate::host::bindings().crt.sift_par_setup)(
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
            let slice_kb = ((budget.saturating_sub(reserved)) / (n as usize) / 1024) as i32;
            sift_f2v_par_queue_init(queue.cast(), is_index, relid, slice_kb);
            sift_pg_base::guard::copy_opt(
                ptr::from_mut(window).cast::<u8>(),
                parts_raw.cast::<u8>(),
                size_of::<CSiftMaintWindow>(),
            );
            let launched = (crate::host::bindings().crt.sift_par_launch)(
                leader,
                c"maintenance".as_ptr(),
                rel.as_ptr(),
                n - 1,
                ptr::null_mut(),
            );
            if launched {
                struct ParEndGuard(*mut sift_abi::HostParallelLeader);
                impl Drop for ParEndGuard {
                    fn drop(&mut self) {
                        unsafe {
                            (crate::host::bindings().crt.sift_par_end)(self.0);
                            pg_free(self.0);
                        }
                    }
                }
                let _g = ParEndGuard(leader);
                pg_try_void(move || {
                    sift_maint_par_drain(rel, PgRef::from_raw(sh_raw.cast()), PgRef::from_raw(parts_raw.cast()));
                    (crate::host::bindings().crt.sift_par_wait)(leader);
                    sift_pg_base::guard::copy_opt(
                        parts_raw.cast::<u8>(),
                        ptr::from_mut(window).cast::<u8>(),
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
pub fn sift_maint_index_window(rel: &HostRel, window: &mut CSiftMaintWindow, entries: &[CSiftPartitionEntry]) -> bool {
    sift_f2v_visit(1);
    let lim = entries.len().min(SIFT_MAINT_WINDOW);
    let mut cd = [false; SIFT_MAINT_WINDOW];
    for (slot, e) in cd.iter_mut().zip(entries) {
        *slot = (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
    }
    let (try_par, width) = sift_f2_compact::vac::sweep::plan_index_window(&cd[..lim], lim);
    window.n = width as i32;
    if !try_par {
        return false;
    }
    window.entries[..width].copy_from_slice(&entries[..width]);
    window.written[..width].fill(sift_pg_base::zero::FromZeros::new_zeroed());
    sift_maint_window(rel, window)
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
