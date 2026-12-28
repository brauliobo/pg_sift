use crate::index_access::guarded_call;
use crate::index_access::host::build::{Bm25aRangesInfo, Bm25aVarlenaInfo};
use crate::index_access::requests::{self, Request};
pub use crate::pg::server::BufFileCreateTemp;
use crate::pg::server::BufFileWrite;
use crate::planner_maintenance::pg_syms::tuplesort_performsort;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
unsafe extern "C" {
    fn tuplesort_rescan(state: *mut sift_abi::handles::Tuplesortstate);
}
pub(crate) unsafe fn bm25a_extract_inspect_datum(val: u64, out: *mut Bm25aVarlenaInfo) {
    let a = requests::InspectDatum {
        datum: val,
        info: out.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_extract_toast_slice_try(
    rel: *mut HostRel,
    valueid: u32,
    total_len: c_int,
    off: c_int,
    take: c_int,
    slice_buf: *mut c_void,
    dst: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        requests::ToastSlice {
            size: i64::from(total_len),
            offset: i64::from(off),
            length: i64::from(take),
            value_id: u64::from(valueid),
            relation: rel.cast(),
            buffer: slice_buf.cast(),
            output: dst.cast(),
        }
        .invoke()
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_extract_buffile_create_try(
    out_f: &mut *mut sift_abi::HostBufFile,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { *out_f = BufFileCreateTemp(false) })
}
pub(crate) unsafe fn bm25a_extract_buffile_write_try(
    f: *mut sift_abi::HostBufFile,
    src: *const u8,
    len: c_int,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { BufFileWrite(f, src.cast(), len.max(0) as usize) })
}
pub(crate) use crate::pg::externs::BufFileClose as bm25a_extract_buffile_close;
pub(crate) unsafe fn bm25a_extract_key_fn_kind(keys: *const c_void, col: c_int) -> c_int {
    let a = sift_pg_base::req!(requests::OutputKind; column: i64::from(col), keys: keys.cast_mut().cast());
    unsafe { a.invoke_infallible().kind as c_int }
}
pub(crate) unsafe fn bm25a_extract_numeric_out_try(
    raw: *const u8,
    len: c_int,
    out_cstr: &mut *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        requests::NumericText::run(
            err,
            |a| {
                a.data = raw.cast_mut().cast();
                a.length = i64::from(len);
            },
            |a| *out_cstr = a.text.cast(),
        )
    }
}
pub(crate) unsafe fn bm25a_extract_tsort_bytea_put_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
    raw: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = requests::SortPut {
        length: len as u64,
        sort: sort.cast(),
        data: raw.cast_mut().cast(),
    };
    unsafe { a.call(err) }
}
pub(crate) unsafe fn bm25a_extract_tsort_bytea_perform_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
    rescan: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::index_access::guarded_status(err, || {
            if rescan {
                tuplesort_rescan(sort);
            } else {
                tuplesort_performsort(sort);
            }
        })
    }
}
pub(crate) unsafe fn bm25a_extract_tsort_bytea_get_try(
    sort: *mut sift_abi::handles::Tuplesortstate,
    ptr_out: &mut *const u8,
    len_out: &mut usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = sift_pg_base::req!(requests::SortGet; sort: sort.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ptr_out = a.data.cast();
            *len_out = a.length as usize;
            *ok_out = a.found;
        }
    }
    st
}
pub(crate) use crate::planner_maintenance::pg_syms::tuplesort_end as bm25a_extract_tsort_end;
pub(crate) unsafe fn bm25a_ranges_info(shared: *const c_void, out: *mut Bm25aRangesInfo) {
    let a = requests::RangesInfo {
        shared: shared.cast_mut().cast(),
        info: out.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_ranges_wait_try(
    shared: *mut c_void,
    kind: c_int,
    arg: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = requests::WaitRanges {
        kind: i64::from(kind),
        argument: i64::from(arg),
        shared: shared.cast(),
    };
    unsafe { a.call(err) }
}
pub(crate) unsafe fn bm25a_ranges_spin_op(shared: *mut c_void, op: c_int, arg: c_int) -> c_int {
    let a = sift_pg_base::req!(requests::RangeLock; action: i64::from(op), argument: i64::from(arg), shared: shared.cast());
    unsafe { a.invoke_infallible().result as c_int }
}
pub(crate) unsafe fn bm25a_ranges_publish_leaf(
    shared: *mut c_void,
    ncuts: c_int,
    writers: c_int,
    stream: bool,
) {
    let a = requests::PublishRange {
        ready: stream,
        start: i64::from(ncuts),
        end: i64::from(writers),
        shared: shared.cast(),
    };
    unsafe { a.invoke_infallible() };
}
pub(crate) unsafe fn bm25a_ranges_segw_ext_fst(sw: *mut c_void) {
    unsafe { crate::writer::sift_segw_external_fst(sw.cast()) };
}
