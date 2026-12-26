//! Direct Rust implementations of non-throwing `leaf_q` queries split from `leaf/direct.rs`.

use core::ffi::{c_int, c_void};

use crate::agg_pwt_ffi::pg_sys::{
    ExecDropSingleTupleTableSlot, MemoryContextDelete, MemoryContextMemAllocated,
    MemoryContextReset, MyProcPid,
};
use crate::agg_pwt_ffi::sift_externs::sift_rs_owned_drop;
use crate::bm25::pg_b::pg_syms::{tuplesort_end, tuplestore_end};
use crate::f2::storage::abi::ESRCH;
use crate::pg::externs::{GetCurrentTimestamp, IsTransactionState, get_hash_memory_limit, kill};

unsafe extern "C" {
    static MyProcNumber: c_int;
    static sift_gpu_mode: c_int;
    static proc_exit_inprogress: bool;
    fn __errno_location() -> *mut c_int;
}

#[inline]
pub(super) unsafe fn try_direct_q(
    op: u32,
    p0: *const c_void,
    p1: *const c_void,
    i0: i64,
) -> Option<u64> {
    unsafe {
        let v = match op {
            1 => get_hash_memory_limit() as u64,
            2 => crate::agg_pwt_ffi::inline_helpers::sift_work_budget(),
            4 => sift_gpu_mode as i64 as u64,
            5 => u64::from(crate::agg_pwt_ffi::inline_helpers::sift_collate_is_c(
                i0 as u32,
            )),
            8 => {
                let rc = kill(i0 as c_int, 0);
                u64::from(rc == 0 || *__errno_location() != ESRCH)
            }
            9 => {
                let rc = kill(i0 as c_int, 0);
                u64::from(rc != 0 && *__errno_location() == ESRCH)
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
            18 => u64::from(crate::r3_f2su_ffi::unnest_two_plan::sift_agg_genkeys_is(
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
            22 => crate::plan_pg_ffi::sift_f4_datum_wide(i0 as usize).to_bits(),
            27 => {
                tuplestore_end(p0.cast_mut());
                0
            }
            29 => {
                if !p1.is_null() {
                    crate::r3_apc_ffi::bsort::sift_bsort_end(p1.cast_mut().cast());
                }
                MemoryContextDelete(p0.cast_mut().cast());
                0
            }
            31 => {
                crate::agg_pwt_ffi::win_spill_run::sift_win_spill_end(p0.cast_mut().cast());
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
                    crate::r3_apc_ffi::bsort::sift_bsort_end(p0.cast_mut().cast());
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
                super::super::handles::sift_tarena_reset(p0.cast_mut().cast());
                0
            }
            44 => {
                super::super::handles::sift_spill_drop(p0.cast_mut().cast(), i0 as u32);
                0
            }
            46 => u64::from(crate::agg_pwt_ffi::inline_helpers::group_acc_op(p0.cast())),
            49 => crate::agg_exec_f2_ffi::filter_pivot::sift_fmasks_rows(p0.cast_mut().cast())
                as usize as u64,
            _ => return None,
        };
        Some(v)
    }
}
