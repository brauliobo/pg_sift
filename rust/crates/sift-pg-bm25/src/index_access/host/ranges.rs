//! Extract and Ranges leaf wrappers.

use crate::index_access::guarded_call;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::index_access::host::build::Bm25aRangesInfo;
use crate::index_access::host::build::Bm25aVarlenaInfo;
use crate::index_access::host::build::bm25a_leaf_extract;
use crate::index_access::host::build::bm25a_leaf_ranges;
use crate::index_access::host::system::Bm25aCall;
use crate::index_access::host::system::leaf_try;

use crate::pg::server::BufFileWrite;
use crate::planner_maintenance::pg_syms::tuplesort_performsort;

unsafe extern "C" {
    pub fn BufFileCreateTemp(inter_xact: bool) -> *mut c_void;
    fn tuplesort_rescan(state: *mut c_void);
}

pub(crate) unsafe fn bm25a_extract_inspect_datum(val: u64, out: *mut Bm25aVarlenaInfo) {
    let a = Bm25aCall::new((out,)).uints([val]);
    unsafe { a.invoke_infallible(bm25a_leaf_extract, 0) };
}
#[allow(clippy::too_many_arguments)]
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
        Bm25aCall::new((rel, slice_buf, dst))
            .uints([u64::from(valueid)])
            .ints([i64::from(total_len), i64::from(off), i64::from(take)])
            .invoke(bm25a_leaf_extract, 1)
    }?;
    Ok(())
}
pub(crate) unsafe fn bm25a_extract_buffile_create_try(
    out_f: &mut *mut c_void,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { *out_f = BufFileCreateTemp(false) })
}
pub(crate) unsafe fn bm25a_extract_buffile_write_try(
    f: *mut c_void,
    src: *const u8,
    len: c_int,
) -> Result<(), SiftError> {
    guarded_call(|| unsafe { BufFileWrite(f, src.cast(), len.max(0) as usize) })
}
pub(crate) use crate::pg::externs::BufFileClose as bm25a_extract_buffile_close;
pub(crate) unsafe fn bm25a_extract_key_fn_kind(keys: *const c_void, col: c_int) -> c_int {
    let a = Bm25aCall::new((keys.cast_mut(),)).ints([i64::from(col)]);
    unsafe { a.invoke_infallible(bm25a_leaf_extract, 6).i[1] as c_int }
}
pub(crate) unsafe fn bm25a_extract_numeric_out_try(
    raw: *const u8,
    len: c_int,
    out_cstr: &mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_extract,
            7,
            err,
            |a| {
                a.p[0] = raw.cast_mut().cast();
                a.i[0] = i64::from(len);
            },
            |a| *out_cstr = a.p[1].cast(),
        )
    }
}
pub(crate) unsafe fn bm25a_extract_tsort_bytea_put_try(
    sort: *mut c_void,
    raw: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::new((sort, raw.cast_mut())).uints([len as u64]);
    unsafe { bm25a_leaf_extract(13, &mut a, err) }
}
pub(crate) unsafe fn bm25a_extract_tsort_bytea_perform_try(
    sort: *mut c_void,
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
    sort: *mut c_void,
    ptr_out: &mut *const u8,
    len_out: &mut usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::new((sort,));
    let st = unsafe { bm25a_leaf_extract(15, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ptr_out = a.p[1].cast();
            *len_out = a.u[0] as usize;
            *ok_out = a.b[0];
        }
    }
    st
}
pub(crate) use crate::planner_maintenance::pg_syms::tuplesort_end as bm25a_extract_tsort_end;
pub(crate) unsafe fn bm25a_ranges_info(shared: *const c_void, out: *mut Bm25aRangesInfo) {
    let a = Bm25aCall::new((shared.cast_mut(), out));
    unsafe { a.invoke_infallible(bm25a_leaf_ranges, 0) };
}
pub(crate) unsafe fn bm25a_ranges_wait_try(
    shared: *mut c_void,
    kind: c_int,
    arg: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::new((shared,)).ints([i64::from(kind), i64::from(arg)]);
    unsafe { bm25a_leaf_ranges(1, &mut a, err) }
}
pub(crate) unsafe fn bm25a_ranges_spin_op(shared: *mut c_void, op: c_int, arg: c_int) -> c_int {
    let a = Bm25aCall::new((shared,)).ints([i64::from(op), i64::from(arg)]);
    unsafe { a.invoke_infallible(bm25a_leaf_ranges, 2).i[2] as c_int }
}
pub(crate) unsafe fn bm25a_ranges_publish_leaf(
    shared: *mut c_void,
    ncuts: c_int,
    writers: c_int,
    stream: bool,
) {
    let a = Bm25aCall::new((shared,))
        .ints([i64::from(ncuts), i64::from(writers)])
        .flags([stream]);
    unsafe { a.invoke_infallible(bm25a_leaf_ranges, 3) };
}
pub(crate) unsafe fn bm25a_ranges_segw_ext_fst(sw: *mut c_void) {
    unsafe { crate::writer::sift_segw_external_fst(sw.cast()) };
}
