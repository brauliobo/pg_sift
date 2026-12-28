use super::abi::state_tail;
use super::ops_exec::find_arm_agg_st;
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{c_try, fast_string, list_len, list_nth_ptr, u64_p};
use crate::abi::pg_sys::{ExplainPropertyList, ExplainPropertyText, lappend};
use crate::abi::state::agg_state_tail;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
pub(super) unsafe fn arm_state<'a>(
    arm: *mut c_void,
) -> Result<Option<&'a crate::abi::state::CSiftAggStateTail>, SiftError> {
    unsafe {
        let state = find_arm_agg_st(arm)?;
        Ok((!state.is_null()).then(|| &*agg_state_tail(state)))
    }
}
pub(super) unsafe fn explain_aggregate(
    explain: *mut sift_abi::PgExplainState,
    details: &crate::abi::spec::CSiftAggExplainStats,
) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            crate::host::sift_agg_explain(
                explain,
                details,
                sift_pg_core::sys::runtime::cpu_api::sift_simd_level_name(
                    sift_pg_base::cpu::sift_cpu
                        .active
                        .load(core::sync::atomic::Ordering::Relaxed),
                ),
                0,
                0,
            );
        })
    }
}
pub(super) unsafe fn explain_labels(
    state: *mut sift_abi::PgCustomScanState,
    explain: *mut sift_abi::PgExplainState,
    key_index: i64,
    cell_index: i64,
    agg_index: i64,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let es = explain;
        let (mut keys, mut aggs) = (ptr::null_mut(), ptr::null_mut());
        let klist = list_nth_ptr(st_p.labels.cast(), key_index as c_int);
        for i in 0..list_len(klist.cast()) {
            let sv = u64_p::<c_void>(fast_string(opaque(list_nth_ptr(klist.cast(), i))));
            keys = c_try(|| lappend(keys, sv))?;
        }
        c_try(|| {
            crate::host::sift_agg_explain_grouping(st_p.spec, keys, es);
        })?;
        let cells_node = list_nth_ptr(st_p.labels.cast(), cell_index as c_int);
        let cells = u64_p::<c_char>(fast_string(opaque(cells_node)));
        if !cells.is_null() && *cells != 0 {
            c_try(|| ExplainPropertyText(c"Intermediate Group Key".as_ptr(), cells, es))?;
        }
        let alist = list_nth_ptr(st_p.labels.cast(), agg_index as c_int);
        for i in 0..list_len(alist.cast()) {
            let sv = u64_p::<c_void>(fast_string(opaque(list_nth_ptr(alist.cast(), i))));
            aggs = c_try(|| lappend(aggs, sv))?;
        }
        if !aggs.is_null() {
            c_try(|| ExplainPropertyList(c"Aggregates".as_ptr(), aggs.cast(), es))?;
        }
        Ok(())
    }
}
