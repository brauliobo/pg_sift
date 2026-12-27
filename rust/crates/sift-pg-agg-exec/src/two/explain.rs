use super::abi::state_tail;
use super::ops_exec::find_arm_agg_st;
use crate::abi::pg_leaves::{c_try, fast, list_len, list_nth_ptr, p_u64, u64_p};
use crate::abi::pg_sys::{ExplainPropertyList, ExplainPropertyText, lappend};
use crate::abi::state::agg_state_tail;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;

pub(super) unsafe fn arm_state<'a>(
    arm: *mut c_void,
) -> Result<Option<&'a crate::abi::state::CSiftAggStateTail>, SiftError> {
    let state = unsafe { find_arm_agg_st(arm)? };
    Ok((!state.is_null()).then(|| unsafe { &*agg_state_tail(state) }))
}

pub(super) unsafe fn explain_aggregate(
    explain: *mut c_void,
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
    state: *mut c_void,
    explain: *mut c_void,
    key_index: i64,
    cell_index: i64,
    agg_index: i64,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let es = explain;
        let mut keys = ptr::null_mut();
        let mut aggs = ptr::null_mut();
        let klist = list_nth_ptr(st_p.labels, key_index as c_int);
        for i in 0..list_len(klist) {
            let sv = u64_p::<c_void>(fast(13, p_u64(list_nth_ptr(klist, i)), 0, 0));
            keys = c_try(|| lappend(keys, sv))?;
        }
        c_try(|| {
            crate::host::sift_agg_explain_grouping(st_p.spec, keys, es);
        })?;
        let cells_node = list_nth_ptr(st_p.labels, cell_index as c_int);
        let cells = u64_p::<c_char>(fast(13, p_u64(cells_node), 0, 0));
        if !cells.is_null() && *cells != 0 {
            c_try(|| ExplainPropertyText(c"Intermediate Group Key".as_ptr(), cells, es))?;
        }
        let alist = list_nth_ptr(st_p.labels, agg_index as c_int);
        for i in 0..list_len(alist) {
            let sv = u64_p::<c_void>(fast(13, p_u64(list_nth_ptr(alist, i)), 0, 0));
            aggs = c_try(|| lappend(aggs, sv))?;
        }
        if !aggs.is_null() {
            c_try(|| ExplainPropertyList(c"Aggregates".as_ptr(), aggs, es))?;
        }

        Ok(())
    }
}
