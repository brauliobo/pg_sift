use super::abi::state_tail;
use super::ops_exec::find_arm_agg_st;
use crate::abi::pg_leaves::{c_try, fast_string, list_nth_ptr, u64_p};
use crate::abi::pg_sys::{ExplainPropertyList, ExplainPropertyText, lappend};
use crate::abi::state::agg_state_tail;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
pub(super) fn arm_state<'a>(
    arm: Option<&sift_pg_base::sys::pg::PlanState>,
) -> Result<Option<&'a crate::abi::state::CSiftAggStateTail>, SiftError> {
    let Some(arm) = arm else { return Ok(None) };
    unsafe {
        let state = find_arm_agg_st(ptr::from_ref(arm).cast_mut().cast())?;
        Ok((!state.is_null()).then(|| &*agg_state_tail(state.cast())))
    }
}
pub(super) fn explain_aggregate(
    explain: &mut sift_abi::PgExplainState,
    details: &crate::abi::spec::CSiftAggExplainStats,
) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            crate::host::sift_agg_explain(
                explain,
                details,
                sift_pg_core::sys::runtime::cpu_api::sift_simd_level_name(
                    sift_pg_base::cpu::sift_cpu.active.load(core::sync::atomic::Ordering::Relaxed),
                ),
                0,
                0,
            );
        })
    }
}
pub(super) fn explain_labels(
    state: super::abi::TwoState<'_>,
    explain: &mut sift_abi::PgExplainState,
    key_index: i64,
    cell_index: i64,
    agg_index: i64,
) -> Result<(), SiftError> {
    unsafe {
        let st_p = state_tail(state);
        let es = ptr::from_mut(explain);
        let mut aggs = ptr::null_mut();
        let klist = list_nth_ptr(st_p.labels.cast::<PgList>().as_ref(), key_index as i32);
        let keys: Vec<&CStr> = crate::abi::pg_leaves::list_iter_ptr::<u8>(klist.cast())
            .map(|item| {
                let p = u64_p::<c_char>(fast_string(&*item.cast()));
                if p.is_null() { c"" } else { CStr::from_ptr(p) }
            })
            .collect();
        crate::host::sift_agg_explain_grouping(&*st_p.spec, &keys, &*es)?;
        let cells_node = list_nth_ptr(st_p.labels.cast::<PgList>().as_ref(), cell_index as i32);
        let cells = u64_p::<c_char>(fast_string(&*cells_node.cast()));
        if !cells.is_null() && *cells != 0 {
            c_try(|| ExplainPropertyText(c"Intermediate Group Key".as_ptr(), cells, es))?;
        }
        let alist = list_nth_ptr(st_p.labels.cast::<PgList>().as_ref(), agg_index as i32);
        for item in crate::abi::pg_leaves::list_iter_ptr::<u8>(alist.cast()) {
            let sv = u64_p::<c_void>(fast_string(&*item.cast()));
            aggs = c_try(|| lappend(aggs, sv))?;
        }
        if !aggs.is_null() {
            c_try(|| ExplainPropertyList(c"Aggregates".as_ptr(), aggs.cast(), es))?;
        }
        Ok(())
    }
}
