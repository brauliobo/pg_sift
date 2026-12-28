use crate::ile::sip;
use crate::plan::node::callbacks as agg;
use crate::plan::order::{first_exec as first, rank_ops as rank};
use core::ffi::{c_char, c_void};
use sift_abi::handles::{ParallelContext, ScanState};
use sift_abi::{HostSlot, PgCustomScanState, PgExecutorState, PgExplainState, PgList, PgNode};
use sift_pg_agg_exec::{
    pipe::stream_exec as stream,
    scan::{col, exec},
    two::exec as two,
    vexpr::ordered_set_scan,
};

type Ptr = *mut c_void;
type Fetch<S = ScanState> = unsafe extern "C" fn(*mut S) -> *mut HostSlot;
type ParallelInit<T> = unsafe extern "C" fn(*mut T, *mut ParallelContext, Ptr);
type ParallelWorker<T> = unsafe extern "C" fn(*mut T, Ptr, Ptr);
unsafe extern "C" {
    fn sift_pg_exec_custom_scan(node: *mut PgCustomScanState) -> *mut HostSlot;
}

#[repr(C)]
struct ScanMethods<T = PgCustomScanState, E = PgCustomScanState> {
    name: *const c_char,
    begin: unsafe extern "C" fn(*mut T, *mut PgExecutorState, i32),
    exec: Fetch<E>,
    end: unsafe extern "C" fn(*mut T),
    rescan: unsafe extern "C" fn(*mut T),
    mark: Option<unsafe extern "C" fn(*mut T)>,
    restore: Option<unsafe extern "C" fn(*mut T)>,
    estimate: Option<unsafe extern "C" fn(*mut PgCustomScanState, *mut ParallelContext) -> usize>,
    init: Option<ParallelInit<T>>,
    reinit: Option<ParallelInit<T>>,
    worker: Option<ParallelWorker<T>>,
    shutdown: Option<unsafe extern "C" fn(*mut T)>,
    explain: unsafe extern "C" fn(*mut T, *mut PgList, *mut PgExplainState),
    next: Option<Fetch>,
}
impl<T, E> ScanMethods<T, E> {
    const fn new(
        name: &'static core::ffi::CStr,
        begin: unsafe extern "C" fn(*mut T, *mut PgExecutorState, i32),
        exec: Fetch<E>,
        end: unsafe extern "C" fn(*mut T),
        rescan: unsafe extern "C" fn(*mut T),
        explain: unsafe extern "C" fn(*mut T, *mut PgList, *mut PgExplainState),
    ) -> Self {
        Self {
            name: name.as_ptr(),
            begin,
            exec,
            end,
            rescan,
            explain,
            mark: None,
            restore: None,
            estimate: None,
            init: None,
            reinit: None,
            worker: None,
            shutdown: None,
            next: None,
        }
    }
}
#[repr(C)]
struct ScanRegistry {
    aggregate: ScanMethods,
    first: ScanMethods,
    sip: ScanMethods,
    column: ScanMethods,
    stream: ScanMethods,
    rank: ScanMethods<PgNode, PgNode>,
    two: ScanMethods<PgCustomScanState, PgNode>,
}
unsafe impl Sync for ScanRegistry {}
const _: () = assert!(size_of::<ScanRegistry>() == 7 * 14 * size_of::<Ptr>());
#[unsafe(no_mangle)]
static sift_pg_scan_methods: ScanRegistry = ScanRegistry {
    aggregate: ScanMethods {
        next: Some(agg::sift_ca_agg_next),
        estimate: Some(agg::sift_ca_agg_par_estimate),
        init: Some(exec::exec_agg_par_initialize),
        reinit: Some(exec::exec_agg_par_reinitialize),
        worker: Some(exec::exec_agg_par_worker),
        shutdown: Some(exec::exec_agg_shutdown),
        ..ScanMethods::new(
            c"Sift Aggregate",
            agg::sift_ca_agg_begin,
            agg::sift_ca_agg_exec,
            agg::sift_ca_agg_end,
            agg::sift_ca_agg_rescan,
            ordered_set_scan::exec_agg_explain,
        )
    },
    first: ScanMethods {
        next: Some(first::sift_ca_first_next),
        ..ScanMethods::new(
            c"Sift Distinct On",
            first::sift_ca_first_begin,
            first::sift_ca_first_exec,
            first::sift_ca_first_end,
            first::sift_ca_first_rescan,
            first::sift_ca_first_explain,
        )
    },
    sip: ScanMethods {
        next: Some(sip::sift_ile_sip_next),
        estimate: Some(sip::sift_ile_sip_par_estimate),
        init: Some(sip::sift_ile_sip_par_init),
        reinit: Some(sip::sift_ile_sip_par_reinit),
        worker: Some(sip::sift_ile_sip_par_worker),
        shutdown: Some(sip::sift_ile_sip_par_shutdown),
        ..ScanMethods::new(
            c"Sift Join Filter",
            sip::sift_ile_sip_begin,
            sift_pg_exec_custom_scan,
            sip::sift_ile_sip_end,
            sip::sift_ile_sip_rescan,
            sip::sift_ile_sip_explain,
        )
    },
    column: ScanMethods {
        next: Some(col::sift_col_scan_next_rs),
        ..ScanMethods::new(
            c"Sift Scan",
            col::sift_col_scan_begin_rs,
            sift_pg_exec_custom_scan,
            col::sift_col_scan_end_rs,
            col::sift_col_scan_rescan_rs,
            col::sift_col_scan_explain_rs,
        )
    },
    stream: ScanMethods {
        next: Some(stream::sift_stream_next_rs),
        ..ScanMethods::new(
            c"Sift Streaming Aggregate",
            stream::sift_stream_begin_rs,
            sift_pg_exec_custom_scan,
            stream::sift_stream_end_rs,
            stream::sift_stream_rescan_rs,
            stream::sift_stream_explain_rs,
        )
    },
    rank: ScanMethods {
        mark: Some(rank::sift_tgv_rank_mark),
        restore: Some(rank::sift_tgv_rank_restore),
        ..ScanMethods::new(
            c"Sift Sort",
            rank::sift_tgv_rank_begin,
            rank::sift_tgv_rank_exec,
            rank::sift_tgv_rank_end,
            rank::sift_tgv_rank_rescan,
            rank::sift_tgv_rank_explain,
        )
    },
    two: ScanMethods {
        shutdown: Some(two::sift_tgv_two_shutdown),
        ..ScanMethods::new(
            c"Sift Two-Level Aggregate",
            two::sift_tgv_two_begin,
            two::sift_tgv_two_exec,
            two::sift_tgv_two_end,
            two::sift_tgv_two_rescan,
            two::sift_tgv_two_explain,
        )
    },
};
