//! PostgreSQL aggregate state, tuple and spill accessors.

use sift_abi::{SiftErrBuf, SiftStatus};

unsafe extern "C" {
    pub(super) fn sift_leaf_spill_limit() -> u64;
    pub(super) fn sift_leaf_mvcc(snap: *mut c_void) -> bool;
    pub(super) fn sift_leaf_prefetch(heap: *mut c_void, limit: i32) -> i32;
    pub(super) fn sift_leaf_latch(procno: i32);
    pub(super) fn sift_leaf_rows(ps: *const c_void) -> f64;
    pub(super) fn sift_leaf_store(tuple: *mut c_void, slot: *mut c_void);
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
    pub(super) fn sift_leaf_own(
        cx: *mut sift_abi::HostMemCtx,
        ptr: *mut c_void,
        drop: unsafe extern "C" fn(*mut c_void),
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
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

use crate::abi::pg_sys::proc_exit_inprogress;
use crate::abi::pg_sys::sift_gpu_mode;
use crate::pg::externs::MyProcNumber;
use core::ffi::{c_int, c_void};

use crate::abi::pg_sys::ExecDropSingleTupleTableSlot;
use crate::pg::externs::sift_rs_owned_drop;
use crate::pg::externs::{GetCurrentTimestamp, IsTransactionState, get_hash_memory_limit, kill};
use crate::pg::externs::{MemoryContextMemAllocated, MemoryContextReset, MyProcPid};
use crate::shared::externs::{tuplesort_end, tuplestore_end};
use crate::shared::f2_storage::ESRCH;
use sift_pg_base::abi::externs::MemoryContextDelete;

fn last_errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

#[inline]
pub(super) unsafe fn query(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let (a, b) = (p0.cast_mut(), p1.cast_mut());
        match op {
            1 => get_hash_memory_limit() as u64,
            2 => crate::abi::inline::sift_work_budget(),
            4 => sift_gpu_mode as i64 as u64,
            5 => u64::from(crate::abi::inline::sift_collate_is_c(i0 as u32)),
            8 => {
                let rc = kill(i0 as c_int, 0);
                u64::from(rc == 0 || last_errno() != ESRCH)
            }
            9 => {
                let rc = kill(i0 as c_int, 0);
                u64::from(rc != 0 && last_errno() == ESRCH)
            }
            10 => GetCurrentTimestamp() as u64,
            11 => u64::from(MyProcPid as u32),
            12 => u64::from(MyProcNumber as u32),
            14 => {
                MemoryContextReset(p0.cast_mut().cast());
                0
            }
            15 => {
                MemoryContextDelete(p0.cast_mut().cast());
                0
            }
            16 => MemoryContextMemAllocated(p0.cast_mut().cast(), i0 != 0) as u64,
            18 => u64::from(crate::host::two_plan_sift_agg_genkeys_is(
                p0.cast(),
                i0 as c_int,
            )),
            19 => {
                let uses = &mut *p1.cast_mut().cast::<u32>();
                *uses += 1;
                if *uses >= 64 || MemoryContextMemAllocated(p0.cast_mut().cast(), false) > 65536 {
                    MemoryContextReset(p0.cast_mut().cast());
                    *uses = 0;
                }
                0
            }
            22 => crate::host::sift_f4_datum_wide(i0 as usize).to_bits(),
            27 => {
                tuplestore_end(p0.cast_mut());
                0
            }
            29 => {
                if !p1.is_null() {
                    crate::host::sift_bsort_end(p1.cast_mut().cast());
                }
                MemoryContextDelete(p0.cast_mut().cast());
                0
            }
            31 => {
                crate::win::spill_run::sift_win_spill_end(p0.cast_mut().cast());
                0
            }
            35 => {
                tuplesort_end(p0.cast_mut());
                ExecDropSingleTupleTableSlot(p1.cast_mut());
                0
            }
            36 => {
                if !p0.is_null() {
                    ExecDropSingleTupleTableSlot(p0.cast_mut());
                }
                0
            }
            37 => {
                if !p0.is_null() {
                    crate::host::sift_bsort_end(p0.cast_mut().cast());
                }
                0
            }
            39 => {
                if !p0.is_null() {
                    sift_rs_owned_drop(p0.cast_mut());
                }
                0
            }
            40 => u64::from(IsTransactionState() && !proc_exit_inprogress),
            41 => {
                crate::abi::handles::sift_tarena_reset(p0.cast_mut().cast());
                0
            }
            44 => {
                crate::abi::handles::sift_spill_drop(p0.cast_mut().cast(), i0 as u32);
                0
            }
            46 => u64::from(crate::abi::inline::group_acc_op(p0.cast())),
            49 => crate::filter::pivot::sift_fmasks_rows(p0.cast_mut().cast()) as usize as u64,
            3 => sift_leaf_spill_limit(),
            6 => u64::from(sift_leaf_mvcc(a)),
            7 => sift_leaf_prefetch(a, i0 as i32) as u64,
            13 => {
                sift_leaf_latch(i0 as i32);
                0
            }
            17 => sift_leaf_rows(p0).to_bits(),
            20 => {
                sift_leaf_store(a, b);
                b as u64
            }
            21 => {
                sift_leaf_outer(a, b);
                0
            }
            23 => sift_leaf_int_key(a as u32, i0),
            24 => sift_leaf_sort_key(a, i0 as i32) as u64,
            25 => sift_leaf_first_bytes(a, b),
            26 => {
                sift_leaf_reset_row(a);
                0
            }
            28 => {
                sift_leaf_first_free(a);
                0
            }
            30 => {
                sift_leaf_source_close(a);
                0
            }
            32 => {
                sift_leaf_finish_eval(a);
                0
            }
            33 => {
                sift_leaf_close_hash(a);
                0
            }
            34 => sift_leaf_hash_slot(a, b) as u64,
            42 => {
                sift_leaf_install(a);
                0
            }
            47 => sift_leaf_nvec(p0) as u64,
            48 => u64::from(sift_leaf_takes(p0, p1, i0 as u16)),
            50 => {
                let args = &*p0.cast::<super::SiftAggLeafArgs>();
                u64::from(sift_leaf_needs_check(
                    args.p[0],
                    args.p[1],
                    args.u[0],
                    args.u[1] != 0,
                    args.u[2] as u16,
                ))
            }
            51 => sift_leaf_bytes(p0),
            _ => unreachable!(),
        }
    }
}
