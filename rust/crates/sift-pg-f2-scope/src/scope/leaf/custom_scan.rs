use super::{host_call, pg_safe_fns};
use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::run::abi::{CScopeState, CScopeStateTail};
use core::ffi::c_char;
use sift_abi::{PgCustomScanState, SiftStatus};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::leaf;

pg_safe_fns! {
    #[inline]
    pub(crate) fn f2s_pg_state_tail(st: &mut PgCustomScanState) -> &mut CScopeStateTail {
        &mut (*st.as_ptr().cast::<CScopeState>()).tail
    }
    pub(crate) fn f2s_pg_phase_visit(id: u32) {
        if id < 10 {
            let _a = leaf::primitives::LeafAPhaseVisit::new(50 + (id as i32)).query();
        }
    }
    pub(crate) fn store_result_row(st: &mut PgCustomScanState, v: &mut [Datum], n: &mut [bool]) -> Result<(), SiftError> {
        sift_pg_base::guard::call_host(|err| {
            let state = &mut *st.as_ptr().cast::<CScopeState>();
            let scan_slot = state.css.ss.ss_ScanTupleSlot.cast::<sift_abi::HostSlot>();
            let tr = &mut state.tail;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tr.rcx);
            let mut sl = leaf::custom_scan::TtsValues::new(21, scan_slot);
            sl.call(err);
            let td = sl.arg2;
            if tr.ts.is_null() {
                let mut ts = leaf::custom_scan::TuplestoreBeginHeap::default();
                let st1 = ts.call(err);
                if st1 != SiftStatus::Ok {
                    return st1;
                }
                tr.ts = ts.arg0.cast();
                let mut mk = leaf::custom_scan::MakeSingleTupleTableSlot { flag0: true, arg0: td };
                let st2 = mk.call(err);
                if st2 != SiftStatus::Ok {
                    return st2;
                }
                tr.ts_slot = mk.arg0.cast();
            }
            let mut pv = leaf::custom_scan::TuplestorePutvalues::new(
                tr.ts.cast(),
                td,
                v.as_mut_ptr().cast(),
                n.as_mut_ptr().cast(),
            );
            let st3 = pv.call(err);
            if st3 == SiftStatus::Ok {
                tr.nrows += 1;
                if (tr.nrows & 255) == 0 && tr.mt_init {
                    let mut mu = leaf::primitives::MemUsed::new((&raw mut tr.mt).cast());
                    mu.call(err);
                }
            }
            drop(_mcxt);
            st3
        })
    }
    #[inline]
    pub(crate) fn fallback_reason(_st: &PgCustomScanState, f0: bool, f1: bool) -> *const c_char {
        let xs = &*sift_pg_f2_scope_maint::scope::store::unnamed::sift_scope_xs.as_ptr();
        if !xs.fallback.is_null() {
            xs.fallback
        } else {
            sift_pg_agg_plan::plan::fuse::show::sift_agg_scope_repair_reason(f0, f1, xs.delta[4] > 0)
        }
    }
    pub(crate) fn start_memory_tracking(st: &mut PgCustomScanState) -> Result<(), SiftError> {
        let tr = &mut (*st.as_ptr().cast::<CScopeState>()).tail;
        if !tr.mt_init {
            host_call!(leaf::primitives::MemInit {
                arg0: (&raw mut tr.mt).cast(),
                arg1: (c"agg_scope_summary".as_ptr().cast_mut()).cast(),
                arg2: tr.rcx.cast(),
                index0: SIFT_BUDGET_WORK_MEM,
                index1: 1,
                index2: 1,
                ..Default::default()
            })?;
            tr.mt_init = true;
        }
        Ok(())
    }
}

pub(crate) use leaf::primitives::{f2s_pg_datum_op, f2s_pg_tz_op};
