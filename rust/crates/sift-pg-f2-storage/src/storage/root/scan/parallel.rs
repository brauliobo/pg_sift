use core::ffi::c_void;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
#[derive(Default)]
#[repr(C)]
pub(super) struct PreparedScan {
    pub(super) irel: *mut sift_abi::HostRel,
    pub(super) snap: *mut HostSnap,
    pub(super) scan_s: *mut c_void,
    pub(super) f: *mut c_void,
    pub(super) router: *mut c_void,
    pub(super) keys: *mut c_void,
    pub(super) time: *mut c_void,
    pub(super) possible: bool,
    pub(super) union_keys: bool,
    pub(super) survey: bool,
    pub(super) recovery: bool,
    pub(super) npreds: i32,
    pub(super) heard_xmin: u64,
}
sift_pg_base::pg_status! {
    pub(super) fn f2e_parallel_wanted(
        rel: *mut HostRel,
        scan: *mut sift_abi::HostIndexScan,
        entry: *mut c_void,
        tail: *mut c_void,
        desc: *mut sift_abi::PgTupleDesc,
        wanted: *mut bool,
    );
    pub(super) fn f2e_parallel_prepare(scan: *mut sift_abi::HostIndexScan, prepared: *mut PreparedScan);
    pub(super) fn f2e_parallel_finish(shared: *mut c_void, data: *mut *mut core::ffi::c_char, words: *mut u32);
    pub(super) fn f2e_parallel_units(
        rel: *mut HostRel,
        scan: *mut sift_abi::HostIndexScan,
        snapshot: *mut HostSnap,
        staged: *const u64,
        n: i32,
        collect: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const crate::f2::storage::build::scan::types::CF2Unit,
            *mut c_void,
        ),
        arg: *mut c_void,
        magic: u64,
        shared: *mut *mut c_void,
    );
    pub(super) fn f2e_parallel_spans(rel: *mut HostRel, scan: *mut sift_abi::HostIndexScan, metadata: *mut c_void, desc: *mut sift_abi::PgTupleDesc, part_id: u32, count: *mut i32, items: *mut *mut u32);
    pub(super) fn f2e_parallel_append(shared: *mut c_void, tail: *mut c_void, offset: *mut u32);
    pub(super) fn f2e_stream_visit(
        visit: *mut c_void,
        arg: *mut c_void,
        stream: *mut c_void,
        entry: *mut c_void,
        tail: *mut c_void,
        version: u64,
        desc: *mut sift_abi::PgTupleDesc,
    );
    pub(super) fn f2e_stream_match(matches: *mut c_void, entry: *mut c_void, arg: *mut c_void, matched: *mut bool);
    pub(super) fn f2e_stream_delta(rel: *mut HostRel, tail: *mut c_void, part_id: u32, version: u64, data: *mut *mut core::ffi::c_char, length: *mut u32);
}
unsafe extern "C" {
    pub(super) fn f2e_stream_note(tail: *mut sift_abi::handles::SiftPartTailView, matched: bool);
}
sift_pg_base::pg_status! {
    pub(super) fn f2e_stream_begin(caller: *mut HostMemCtx, stream: *mut *mut HostMemCtx, part: *mut *mut sift_abi::HostMemCtx, recovery: *mut bool);
    pub(super) fn f2e_stream_emit(emit: *mut c_void, arg: *mut c_void, plan: *mut sift_abi::handles::Plan);
}
