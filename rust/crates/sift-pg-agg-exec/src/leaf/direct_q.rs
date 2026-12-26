//! Direct Rust implementations of non-throwing `leaf_q` queries split from `leaf/direct.rs`.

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
pub unsafe fn try_direct_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> Option<u64> {
    unsafe {
        let v = match op {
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
            _ => return None,
        };
        Some(v)
    }
}
