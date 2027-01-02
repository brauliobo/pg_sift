use core::ffi::c_void;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg_try_status_fns;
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
    pub(super) fn f2e_stream_delta(rel: *mut HostRel, tail: *mut c_void, part_id: u32, version: u64, data: *mut *mut core::ffi::c_char, length: *mut u32);
}
unsafe extern "C" {
    pub(super) fn f2e_stream_note(tail: *mut sift_abi::handles::SiftPartTailView, matched: bool);
}
pg_try_status_fns! {
    pub(super) f2e_stream_begin(caller: *mut HostMemCtx, stream: *mut *mut HostMemCtx, part: *mut *mut sift_abi::HostMemCtx, recovery: *mut bool) => {
        let s = sift_pg_sys::pg::AllocSetContextCreateInternal(caller.cast(), c"sift plan stream".as_ptr(), 0, 1024, 8192);
        let p = sift_pg_sys::pg::AllocSetContextCreateInternal(s, c"sift plan part".as_ptr(), 0, 1024, 8192);
        *stream = s.cast();
        *part = p.cast();
        *recovery = sift_pg_base::pg::externs::RecoveryInProgress();
    };
    pub(super) f2e_parallel_finish(shared: *mut c_void, data: *mut *mut core::ffi::c_char, words: *mut u32) => {
        let sb = &mut *shared.cast::<sift_pg_sys::pg::StringInfoData>();
        let pad = ((8 - (sb.len & 7)) & 7) as i32;
        if pad > 0 {
            let zeros = [0u8; 8];
            sift_pg_base::pg::externs::appendBinaryStringInfo(sb, zeros.as_ptr().cast(), pad);
        }
        *data = sb.data;
        *words = (sb.len as u32) / 8;
        crate::c::sift_host_free(shared);
    };
}
