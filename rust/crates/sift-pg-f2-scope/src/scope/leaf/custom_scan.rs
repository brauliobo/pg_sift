use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::run::abi::CScopeStateTail;
use crate::scope::leaf::call_host_init;
use core::ffi::c_char;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::leaf;
#[inline]
pub(crate) unsafe fn f2s_pg_state_tail(st: *mut sift_abi::PgCustomScanState) -> *mut CScopeStateTail {
    unsafe {
        let a = leaf::custom_scan::Spec::new(st.cast()).query();
        a.arg0.cast()
    }
}
pub(crate) fn f2s_pg_phase_visit(id: u32) {
    if id < 10 {
        let _a = unsafe { leaf::primitives::LeafAPhaseVisit::new(50 + (id as i32)).query() };
    }
}
pub(crate) unsafe fn store_result_row(
    st: *mut sift_abi::PgCustomScanState,
    v: *mut Datum,
    n: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut m = leaf::custom_scan::Spec::new(st.cast());
        unsafe { m.call(err) };
        let tail: *mut CScopeStateTail = m.arg0.cast();
        let scan_slot = m.arg8;

        let tr = unsafe { &mut *tail };

        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(tr.rcx) };
        let mut sl = leaf::custom_scan::TtsValues::new(21, scan_slot);
        unsafe { sl.call(err) };
        let td = sl.arg2;
        if tr.ts.is_null() {
            let mut ts = leaf::custom_scan::TuplestoreBeginHeap::default();
            let st1 = unsafe { ts.call(err) };
            if st1 != SiftStatus::Ok {
                return st1;
            }
            tr.ts = ts.arg0.cast();
            let mut mk = leaf::custom_scan::MakeSingleTupleTableSlot { flag0: true, arg0: td };
            let st2 = unsafe { mk.call(err) };
            if st2 != SiftStatus::Ok {
                return st2;
            }
            tr.ts_slot = mk.arg0.cast();
        }
        let mut pv = leaf::custom_scan::TuplestorePutvalues::new(tr.ts.cast(), td, v.cast(), n.cast());
        let st3 = unsafe { pv.call(err) };
        if st3 == SiftStatus::Ok {
            tr.nrows += 1;
            if (tr.nrows & 255) == 0 && tr.mt_init {
                let mut mu = leaf::primitives::MemUsed::new((&raw mut tr.mt).cast());
                unsafe { mu.call(err) };
            }
        }
        drop(_mcxt);
        st3
    })
}
pub(crate) unsafe fn scan_column_type(st: *mut sift_abi::PgCustomScanState, i0: i32) -> u32 {
    unsafe {
        let m = leaf::custom_scan::Spec::new(st.cast()).query();
        let sl = leaf::custom_scan::TtsValues::new(21, m.arg8).query();
        leaf::primitives::TupleDescAttr::new(9, i0 + 1, sl.arg2).query().oid0
    }
}
#[inline]
pub(crate) unsafe fn fallback_reason(st: *mut sift_abi::PgCustomScanState, f0: bool, f1: bool) -> *const c_char {
    unsafe {
        let _ = leaf::custom_scan::Spec::new(st.cast()).query();
        leaf::custom_scan::AggScopeRepairReason::new(f0, f1).query().arg0.cast()
    }
}
pub(crate) unsafe fn start_memory_tracking(st: *mut sift_abi::PgCustomScanState) -> Result<(), SiftError> {
    let m = unsafe { leaf::custom_scan::Spec::new(st.cast()).query() };
    let tr = unsafe { &mut *m.arg0.cast::<CScopeStateTail>() };
    if !tr.mt_init {
        call_host_init(
            leaf::primitives::MemInit {
                arg0: (&raw mut tr.mt).cast(),
                arg1: (c"agg_scope_summary".as_ptr().cast_mut()).cast(),
                arg2: tr.rcx.cast(),
                index0: SIFT_BUDGET_WORK_MEM,
                index1: 1,
                index2: 1,
                ..Default::default()
            },
            |r, e| unsafe { r.call(e) },
        )?;
        tr.mt_init = true;
    }
    Ok(())
}

sift_pg_base::pg_plain_fns! {
    pub(crate) f2s_pg_datum_op(op: i32, fval: f64, lo: u64, hi: i64, i0: i32, i1: i32, k0: i64, s: *const c_char, out: &mut Datum, err: *mut SiftErrBuf) -> SiftStatus => leaf::primitives::f2s_pg_datum_op(op, fval, lo, hi, i0, i1, k0, s, out, err);
    pub(crate) f2s_pg_tz_op(op: i32, a_in: i64, o0: *mut i64, o1: *mut i64, o2: *mut i64, oi: &mut i32, err: *mut SiftErrBuf) -> SiftStatus => leaf::primitives::f2s_pg_tz_op(op, a_in, o0, o1, o2, oi, err);
}
