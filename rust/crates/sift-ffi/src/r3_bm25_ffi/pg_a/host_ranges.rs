//! Extract and Ranges leaf wrappers split from `host_b`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftSegEntry;
use crate::r3_bm25_ffi::pg_a::host_a::{Bm25aCall, leaf_try};
use crate::r3_bm25_ffi::pg_a::host_b::{
    Bm25aRangesInfo, Bm25aVarlenaInfo, bm25a_leaf_extract, bm25a_leaf_ranges,
};
use crate::r3_bm25_ffi::seg_abi::CSiftScoreRef;

unsafe extern "C" {
    fn BufFileCreateTemp(inter_xact: bool) -> *mut c_void;
    fn BufFileWrite(file: *mut c_void, ptr: *const c_void, size: usize);
    fn BufFileClose(file: *mut c_void);
    fn tuplesort_performsort(state: *mut c_void);
    fn tuplesort_rescan(state: *mut c_void);
    fn tuplesort_end(state: *mut c_void);
}

#[inline]
unsafe fn ext_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_extract(op, &mut a, ptr::null_mut()) };
    a
}
#[inline]
unsafe fn rng_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_ranges(op, &mut a, ptr::null_mut()) };
    a
}

pub(crate) unsafe fn bm25a_extract_inspect_datum(val: u64, out: *mut Bm25aVarlenaInfo) {
    let mut a = Bm25aCall::default();
    a.u[0] = val;
    a.p[0] = out.cast();
    unsafe { ext_nf(0, a) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_extract_toast_slice_try(
    rel: *mut c_void,
    valueid: u32,
    total_len: c_int,
    off: c_int,
    take: c_int,
    slice_buf: *mut c_void,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = rel;
    a.p[1] = slice_buf;
    a.p[2] = dst.cast();
    a.u[0] = u64::from(valueid);
    a.i[0] = i64::from(total_len);
    a.i[1] = i64::from(off);
    a.i[2] = i64::from(take);
    unsafe { bm25a_leaf_extract(1, &mut a, err) }
}
pub(crate) unsafe fn bm25a_extract_buffile_create_try(
    out_f: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            *out_f = BufFileCreateTemp(false);
        })
    }
}
pub(crate) unsafe fn bm25a_extract_buffile_write_try(
    f: *mut c_void,
    src: *const u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
            BufFileWrite(f, src.cast(), len.max(0) as usize);
        })
    }
}
pub(crate) unsafe fn bm25a_extract_buffile_read_at_try(
    f: *mut c_void,
    off: i64,
    dst: *mut u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::extract_buffile_read_at_rs(f, off, dst, len, err)
    }
}
pub(crate) unsafe fn bm25a_extract_buffile_close(f: *mut c_void) {
    unsafe { BufFileClose(f) };
}
pub(crate) unsafe fn bm25a_extract_key_fn_kind(keys: *const c_void, col: c_int) -> c_int {
    let mut a = Bm25aCall::default();
    a.p[0] = keys.cast_mut();
    a.i[0] = i64::from(col);
    unsafe { ext_nf(6, a).i[1] as c_int }
}
pub(crate) unsafe fn bm25a_extract_numeric_out_try(
    raw: *const u8,
    len: c_int,
    out_cstr: *mut *mut c_char,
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
pub(crate) unsafe fn bm25a_extract_key_outfn_try(
    keys: *mut c_void,
    col: c_int,
    val: u64,
    out_cstr: *mut *mut c_char,
    space_out: *mut usize,
    scratch_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec_b::extract_key_outfn_rs(
            keys,
            col,
            val,
            out_cstr,
            space_out,
            scratch_out,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_extract_doc_run_io_try(
    op: c_int,
    cxt: *mut c_void,
    home: *mut c_void,
    budget: usize,
    fields: c_int,
    positions: bool,
    attr_layout: u16,
    key: u64,
    dl: u32,
    fdl: *const u16,
    attrs: *const i64,
    nulls: u8,
    term_hdr: *const u8,
    hdr_len: usize,
    term_name: *const u8,
    term_len: c_int,
    pos_file: *mut c_void,
    pos_bytes: u64,
    pos_hdr: usize,
    io_slot: *mut *mut c_void,
    run_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust single-doc RunIO orchestrator.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::extract_doc_run_io_rs(
            op,
            cxt,
            home,
            budget,
            fields,
            positions,
            attr_layout,
            key,
            dl,
            fdl,
            attrs,
            nulls,
            term_hdr,
            hdr_len,
            term_name,
            term_len,
            pos_file,
            pos_bytes,
            pos_hdr,
            io_slot,
            run_slot,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_extract_tsort_bytea_begin_try(
    kb: c_int,
    random_access: bool,
    out_sort: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::core_exec::extract_tsort_begin_rs(
            kb,
            random_access,
            out_sort,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_extract_tsort_bytea_put_try(
    sort: *mut c_void,
    raw: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = sort;
    a.p[1] = raw.cast_mut().cast();
    a.u[0] = len as u64;
    unsafe { bm25a_leaf_extract(13, &mut a, err) }
}
pub(crate) unsafe fn bm25a_extract_tsort_bytea_perform_try(
    sort: *mut c_void,
    rescan: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_bm25_ffi::pg_a::guarded_status(err, || {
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
    ptr_out: *mut *const u8,
    len_out: *mut usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = sort;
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
pub(crate) unsafe fn bm25a_extract_tsort_end(sort: *mut c_void) {
    unsafe { tuplesort_end(sort) };
}
pub(crate) unsafe fn bm25a_ranges_info(shared: *const c_void, out: *mut Bm25aRangesInfo) {
    let mut a = Bm25aCall::default();
    a.p[0] = shared.cast_mut();
    a.p[1] = out.cast();
    unsafe { rng_nf(0, a) };
}
pub(crate) unsafe fn bm25a_ranges_wait_try(
    shared: *mut c_void,
    kind: c_int,
    arg: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = shared;
    a.i[0] = i64::from(kind);
    a.i[1] = i64::from(arg);
    unsafe { bm25a_leaf_ranges(1, &mut a, err) }
}
pub(crate) unsafe fn bm25a_ranges_spin_op(shared: *mut c_void, op: c_int, arg: c_int) -> c_int {
    let mut a = Bm25aCall::default();
    a.p[0] = shared;
    a.i[0] = i64::from(op);
    a.i[1] = i64::from(arg);
    unsafe { rng_nf(2, a).i[2] as c_int }
}
pub(crate) unsafe fn bm25a_ranges_publish_leaf(
    shared: *mut c_void,
    ncuts: c_int,
    writers: c_int,
    stream: bool,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = shared;
    a.i[0] = i64::from(ncuts);
    a.i[1] = i64::from(writers);
    a.b[0] = stream;
    unsafe { rng_nf(3, a) };
}
pub(crate) unsafe fn bm25a_ranges_write_one_try(
    shared: *mut c_void,
    index: *mut c_void,
    seg_gen: c_int,
    range_idx: c_int,
    budget: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust range writer.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::ranges_write_one_rs(
            shared, index, seg_gen, range_idx, budget, err,
        )
    }
}
pub(crate) unsafe fn bm25a_ranges_write_fst_try(
    shared: *mut c_void,
    seg_gen: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust FST stream writer.
    unsafe { crate::r3_bm25_ffi::pg_a::ranges_exec::ranges_write_fst_rs(shared, seg_gen, err) }
}
pub(crate) unsafe fn bm25a_ranges_stream_worker_try(
    shared: *mut c_void,
    index: *mut c_void,
    seg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust stream worker.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::ranges_stream_worker_rs(shared, index, seg, err)
    }
}
pub(crate) unsafe fn bm25a_ranges_stitch_plan_fits(shared: *const c_void) -> bool {
    // SAFETY: delegates to Rust read plan fit check.
    unsafe { crate::r3_bm25_ffi::pg_a::ranges_exec::ranges_stitch_plan_fits_rs(shared) }
}
pub(crate) unsafe fn bm25a_ranges_stitch_one_try(
    shared: *mut c_void,
    sw: *mut c_void,
    seg_gen: c_int,
    range_idx: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust range stitcher.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::ranges_stitch_one_rs(
            shared, sw, seg_gen, range_idx, err,
        )
    }
}
pub(crate) unsafe fn bm25a_ranges_stitch_finish_try(
    shared: *mut c_void,
    sw: *mut c_void,
    seg_gen: c_int,
    external_fst: bool,
    entry_out: *mut SiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust stitch finisher.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::ranges_stitch_finish_rs(
            shared,
            sw,
            seg_gen,
            external_fst,
            entry_out,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_ranges_prepare_write_try(
    shared: *mut c_void,
    runs: *mut *mut c_void,
    nruns: c_int,
    spool: bool,
    writers: c_int,
    writer_mem: usize,
    sref: *const CSiftScoreRef,
    ncuts_out: *mut c_int,
    reader_mem_out: *mut usize,
    splittable_out: *mut bool,
    plan_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust range cut planner.
    unsafe {
        crate::r3_bm25_ffi::pg_a::ranges_exec::ranges_prepare_write_rs(
            shared,
            runs,
            nruns,
            spool,
            writers,
            writer_mem,
            sref,
            ncuts_out,
            reader_mem_out,
            splittable_out,
            plan_out,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_ranges_segw_ext_fst(sw: *mut c_void) {
    unsafe { crate::r3_bm25_ffi::writer::sift_segw_external_fst(sw.cast()) };
}
