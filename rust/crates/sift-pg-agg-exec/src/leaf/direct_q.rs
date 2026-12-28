use crate::abi::handles;
use crate::filter::pivot;
use crate::win::spill_run;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_leaf_spill_limit() -> u64;
    pub(super) fn sift_leaf_mvcc(snap: *mut sift_abi::HostSnap) -> bool;
    pub(super) fn sift_leaf_prefetch(heap: *mut c_void, limit: i32) -> i32;
    pub(super) fn sift_leaf_latch(procno: i32);
    pub(super) fn sift_leaf_rows(ps: *const c_void) -> f64;
    pub(super) fn sift_leaf_store(tuple: *mut c_void, slot: *mut sift_abi::HostSlot);
    pub(super) fn sift_leaf_outer(ec: *mut c_void, slot: *mut c_void);
    pub(super) fn sift_leaf_int_key(typ: u32, val: i64) -> u64;
    pub(super) fn sift_leaf_sort_key(ss: *mut c_void, i: i32) -> *mut c_void;
    pub(super) fn sift_leaf_first_bytes(cx: *mut c_void, slot: *mut c_void) -> u64;
    pub(super) fn sift_leaf_reset_row(ps: *mut c_void);
    pub(super) fn sift_leaf_first_free(ps: *mut c_void);
    pub(super) fn sift_leaf_source_close(source: *mut c_void);
    pub(super) fn sift_leaf_finish_eval(h: *mut c_void);
    pub(super) fn sift_leaf_close_hash(h: *mut c_void);
    pub(super) fn sift_leaf_hash_slot(h: *mut c_void, tup: *mut c_void) -> *mut c_void;
    pub(super) fn sift_leaf_install(set: *mut c_void);
    pub(crate) fn sift_leaf_text(
        datum: u64,
        ptr: *mut *const u8,
        len: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_leaf_nvec(spec: *const c_void) -> i32;
    pub(super) fn sift_leaf_takes(g: *const c_void, call: *const c_void, row: u16) -> bool;
    pub(super) fn sift_leaf_needs_check(
        g: *const c_void,
        set: *const c_void,
        bytes: u64,
        near_limit: bool,
        cap: u16,
    ) -> bool;
    pub(super) fn sift_leaf_bytes(set: *const c_void) -> u64;
}
use crate::abi::pg_sys::ExecDropSingleTupleTableSlot;
use crate::abi::pg_sys::{proc_exit_inprogress, sift_gpu_mode};
use crate::pg::externs::MyProcNumber;
use crate::pg::externs::sift_rs_owned_drop;
use crate::pg::externs::{GetCurrentTimestamp, IsTransactionState, get_hash_memory_limit, kill};
use crate::pg::externs::{MemoryContextMemAllocated, MemoryContextReset, MyProcPid};
use crate::shared::externs::{tuplesort_end, tuplestore_end};
use crate::shared::f2::storage::ESRCH;
use core::ffi::{c_int, c_void};
use sift_pg_base::abi::externs::MemoryContextDelete;
fn last_errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}
pub(crate) unsafe fn hash_budget() -> u64 {
    unsafe { get_hash_memory_limit() as u64 }
}
pub(crate) unsafe fn gpu_now_us() -> u64 {
    unsafe { GetCurrentTimestamp() as u64 }
}
pub(crate) unsafe fn gpu_my_pid() -> u64 {
    unsafe { u64::from(MyProcPid as u32) }
}
pub(crate) unsafe fn gpu_my_procno() -> u64 {
    unsafe { u64::from(MyProcNumber as u32) }
}
pub(crate) unsafe fn gpu_set_latch(i0: i64) -> u64 {
    unsafe {
        sift_leaf_latch(i0 as i32);
        0
    }
}
pub(crate) unsafe fn th_plan_rows(p0: *const c_void) -> u64 {
    unsafe { sift_leaf_rows(p0).to_bits() }
}
pub(crate) unsafe fn genkeys_is(p0: *const c_void, i0: i64) -> u64 {
    unsafe { u64::from(crate::host::two_plan_sift_agg_genkeys_is(p0, i0 as c_int)) }
}
pub(crate) unsafe fn topk_tmp_release(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let uses = &mut *p1.cast_mut().cast::<u32>();
        *uses += 1;
        if *uses >= 64 || MemoryContextMemAllocated(p0.cast_mut().cast(), false) > 65536 {
            MemoryContextReset(p0.cast_mut().cast());
            *uses = 0;
        }
        0
    }
}
pub(crate) unsafe fn work_budget() -> u64 {
    unsafe { crate::abi::inline::sift_work_budget() }
}
pub(crate) unsafe fn store_min_tup(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let (a, b) = (p0.cast_mut(), p1.cast_mut());
        sift_leaf_store(a, b.cast());
        b as u64
    }
}
pub(crate) unsafe fn set_outer_tuple(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let (a, b) = (p0.cast_mut(), p1.cast_mut());
        sift_leaf_outer(a, b);
        0
    }
}
pub(crate) unsafe fn f4_datum_wide(i0: i64) -> u64 {
    unsafe { crate::host::sift_f4_datum_wide(i0 as usize).to_bits() }
}
pub(crate) unsafe fn int_key_datum(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_int_key(a as u32, i0)
    }
}
pub(crate) unsafe fn gtopk_ssup_at(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_sort_key(a, i0 as i32) as u64
    }
}
pub(crate) unsafe fn first_over_budget(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let (a, b) = (p0.cast_mut(), p1.cast_mut());
        sift_leaf_first_bytes(a, b)
    }
}
pub(crate) unsafe fn first_row_cx_reset(p0: *const c_void) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_reset_row(a);
        0
    }
}
pub(crate) unsafe fn first_tstore_end(p0: *const c_void) -> u64 {
    unsafe {
        tuplestore_end(p0.cast_mut());
        0
    }
}
pub(crate) unsafe fn first_free_pg(p0: *const c_void) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_first_free(a);
        0
    }
}
pub(crate) unsafe fn first_pass_free_pg(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        if !p1.is_null() {
            crate::host::sift_bsort_end(p1.cast_mut().cast());
        }
        MemoryContextDelete(p0.cast_mut().cast());
        0
    }
}
pub(crate) unsafe fn spill_arena_limit() -> u64 {
    unsafe { sift_leaf_spill_limit() }
}
pub(crate) unsafe fn ps_src_close(p0: *const c_void) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_source_close(a);
        0
    }
}
pub(crate) unsafe fn ps_spill_end(p0: *const c_void) -> u64 {
    unsafe {
        spill_run::sift_win_spill_end(p0.cast_mut().cast());
        0
    }
}
pub(crate) unsafe fn th_finish_eval(p0: *const c_void) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_finish_eval(a);
        0
    }
}
pub(crate) unsafe fn th_close_pg(p0: *const c_void) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_close_hash(a);
        0
    }
}
pub(crate) unsafe fn th_store_slot(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let (a, b) = (p0.cast_mut(), p1.cast_mut());
        sift_leaf_hash_slot(a, b) as u64
    }
}
pub(crate) unsafe fn gtopk_sort_end(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        tuplesort_end(p0.cast_mut());
        ExecDropSingleTupleTableSlot(p1.cast_mut().cast());
        0
    }
}
pub(crate) unsafe fn release_slot(p0: *const c_void) -> u64 {
    unsafe {
        if !p0.is_null() {
            ExecDropSingleTupleTableSlot(p0.cast_mut().cast());
        }
        0
    }
}
pub(crate) unsafe fn bsort_end(p0: *const c_void) -> u64 {
    unsafe {
        if !p0.is_null() {
            crate::host::sift_bsort_end(p0.cast_mut().cast());
        }
        0
    }
}
pub(crate) unsafe fn own_drop(p0: *const c_void) -> u64 {
    unsafe {
        if !p0.is_null() {
            sift_rs_owned_drop(p0.cast_mut());
        }
        0
    }
}
pub(crate) unsafe fn gpu_mode() -> u64 {
    unsafe { sift_gpu_mode as i64 as u64 }
}
pub(crate) unsafe fn tx_live() -> u64 {
    unsafe { u64::from(IsTransactionState() && !proc_exit_inprogress) }
}
pub(crate) unsafe fn tarena_reset(p0: *const c_void) -> u64 {
    unsafe {
        handles::sift_tarena_reset(p0.cast_mut().cast());
        0
    }
}
pub(crate) unsafe fn install_own_cbs(p0: *const c_void) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_install(a);
        0
    }
}
pub(crate) unsafe fn th_spill_drop(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        handles::sift_spill_drop(p0.cast_mut().cast(), i0 as u32);
        0
    }
}
pub(crate) unsafe fn group_acc_op(p0: *const c_void) -> u64 {
    unsafe { u64::from(crate::abi::inline::group_acc_op(p0.cast())) }
}
pub(crate) unsafe fn spec_nvec(p0: *const c_void) -> u64 {
    unsafe { sift_leaf_nvec(p0) as u64 }
}
pub(crate) unsafe fn group_row_takes(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe { u64::from(sift_leaf_takes(p0, p1, i0 as u16)) }
}
pub(crate) unsafe fn fmasks_rows(p0: *const c_void) -> u64 {
    unsafe { pivot::sift_fmasks_rows(p0.cast_mut().cast()) as usize as u64 }
}
pub(crate) unsafe fn collate_is_c(i0: i64) -> u64 {
    unsafe { u64::from(crate::abi::inline::sift_collate_is_c(i0 as u32)) }
}
pub(crate) unsafe fn group_set_needs_check(p0: *const c_void) -> u64 {
    unsafe {
        let args = &*p0.cast::<super::SiftAggLeafArgs>();
        u64::from(sift_leaf_needs_check(
            args.p[0],
            args.p[1],
            args.u[0],
            args.u[1] != 0,
            args.u[2] as u16,
        ))
    }
}
pub(crate) unsafe fn agg_set_bytes(p0: *const c_void) -> u64 {
    unsafe { sift_leaf_bytes(p0) }
}
pub(crate) unsafe fn vet_is_mvcc(p0: *const c_void) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        u64::from(sift_leaf_mvcc(a.cast()))
    }
}
pub(crate) unsafe fn vet_prefetch_dist(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        let a = p0.cast_mut();
        sift_leaf_prefetch(a, i0 as i32) as u64
    }
}
pub(crate) unsafe fn gpu_pid_alive(i0: i64) -> u64 {
    unsafe {
        let rc = kill(i0 as c_int, 0);
        u64::from(rc == 0 || last_errno() != ESRCH)
    }
}
pub(crate) unsafe fn gpu_pid_gone(i0: i64) -> u64 {
    unsafe {
        let rc = kill(i0 as c_int, 0);
        u64::from(rc != 0 && last_errno() == ESRCH)
    }
}
