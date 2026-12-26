//! Live C-ABI cutover for `src/col/f1/wbuf/stream.c`.

use crate::f1::wbuf::core_wbuf::corrupt_index;
use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::c_host::sift_host_mem_budget_bytes;
use crate::f1::abi::ws::{sift_r3_mcxt_delete, sift_r3_mcxt_switch};
use crate::f1::common::err_from_buf;
use crate::f1::common::pg_alloc_aligned as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::core::SiftColBatchC;
use crate::f1::core::batch::SiftColRowC;
use crate::f1::core::xstamp::SiftXWaitC;
use crate::f1::wbuf::read::{
    wbuf_decode_row_impl, wbuf_load_heads_impl, wbuf_open_impl, wbuf_read_lane_impl,
};
use crate::f1::wbuf::{
    INVALID_XID, RawRecC, SIFT_COL_FORMAT_KINDS, SIFT_LANES, SiftCWbufReaderC, SiftSegEntryC,
    WbufLaneC, XST_ABORTED, XST_COMMITTED, XST_OPEN, block_sb, key_block, key_from_tid,
    r3_b_cbatch_add_try, r3_b_cbatch_create_try, r3_b_cbatch_kinds_exact, r3_b_cbatch_reset_try,
    r3_b_tuplesort_begin_try, r3_b_tuplesort_end_try, r3_b_tuplesort_get_try,
    r3_b_tuplesort_put_try, r3_b_tuplesort_rescan_try, r3_b_tuplesort_sort_try,
    r3_b_wbuf_xst_forget, r3_b_xwait_note, wbuf_xst_of, xid_follows,
};
use crate::ffi_guard;

const REC_SEQ: usize = size_of::<u64>();
const REC_TID: usize = REC_SEQ + size_of::<u32>();
const REC_XMIN: usize = REC_TID + size_of::<CItemPointerData>();
const REC_HEAD: usize = REC_XMIN + size_of::<u32>();

/// Opaque Rust-owned C-ABI struct for `SiftCWbufStream`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftCWbufStreamC {
    cx: *mut HostMemCtx,
    r: *mut SiftCWbufReaderC,
    ts: *mut c_void,
    xwait: SiftXWaitC,
    xbad: bool,
    seq: u32,
    rows: u64,
    nbatches: c_int,
    kinds_exact: bool,
    ahead: *mut u8,
    ahead_len: usize,
    have_prev: bool,
    prev: u64,
}

#[inline]
unsafe fn rec_key(rec: *const u8) -> u64 {
    // SAFETY: `rec` holds at least 8 big-endian key bytes at offset 0.
    u64::from_be(unsafe { ptr::read_unaligned(rec as *const u64) })
}

#[inline]
unsafe fn rec_sb(rec: *const u8) -> u32 {
    // SAFETY: `rec` holds valid record header.
    block_sb(key_block(unsafe { rec_key(rec) }))
}

unsafe fn note_inserter(s: &mut SiftCWbufStreamC, xmin: u32, st: u8) {
    if s.xbad {
        return;
    }
    // SAFETY: `s.xwait` is valid.
    let bad = (st != XST_COMMITTED && st != XST_OPEN)
        || (st == XST_OPEN
            && !unsafe { r3_b_xwait_note((&mut s.xwait as *mut SiftXWaitC).cast(), xmin) });
    if bad {
        s.xbad = true;
        s.xwait.top = INVALID_XID;
        return;
    }
    if s.xwait.top == INVALID_XID || xid_follows(xmin, s.xwait.top) {
        s.xwait.top = xmin;
    }
}

unsafe fn sort_next(s: &mut SiftCWbufStreamC) -> Result<Option<(*mut u8, usize)>, SiftError> {
    loop {
        let mut p: *mut u8 = ptr::null_mut();
        let mut len: usize = 0;
        let mut got = false;
        crate::guard::host_try(|eb| {
            // SAFETY: reads next bytea payload from tuplesort via `SIFT_HOST_TRY`.
            unsafe { r3_b_tuplesort_get_try(s.ts, &mut p, &mut len, &mut got, eb) }
        })?;
        if !got {
            return Ok(None);
        }
        // SAFETY: `p` starts with 8-byte key.
        let key = unsafe { rec_key(p) };
        if s.have_prev && key == s.prev {
            // SAFETY: frees returned datum copy.
            unsafe { pg_free(p.cast()) };
            continue;
        }
        s.have_prev = true;
        s.prev = key;
        return Ok(Some((p, len)));
    }
}

unsafe fn stream_rewind_impl(s: &mut SiftCWbufStreamC) -> Result<(), SiftError> {
    // SAFETY: `s.ahead` is null or a valid PG allocation.
    unsafe { pg_free(s.ahead.cast()) };
    s.ahead = ptr::null_mut();
    s.ahead_len = 0;
    s.have_prev = false;
    crate::guard::host_try(|eb| {
        // SAFETY: rescans tuplesort via `SIFT_HOST_TRY`.
        unsafe { r3_b_tuplesort_rescan_try(s.ts, eb) }
    })?;
    Ok(())
}

unsafe fn stream_next_impl(
    s: &mut SiftCWbufStreamC,
    b: *mut SiftColBatchC,
) -> Result<bool, SiftError> {
    let mut cur = if !s.ahead.is_null() {
        let p = s.ahead;
        let l = s.ahead_len;
        s.ahead = ptr::null_mut();
        s.ahead_len = 0;
        Some((p, l))
    } else {
        // SAFETY: pulls next unique record from tuplesort.
        unsafe { sort_next(s)? }
    };
    let Some((first_p, _)) = cur else {
        return Ok(false);
    };
    // SAFETY: `first_p` holds valid key header.
    let sb = unsafe { rec_sb(first_p) };
    let mut eb = SiftErrBuf::zeroed();
    crate::guard::host_try(|eb| {
        // SAFETY: resets batch `b` for `sb` via `SIFT_HOST_TRY`.
        unsafe { r3_b_cbatch_reset_try(b, sb, eb) }
    })?;
    while let Some((rec_p, rec_len)) = cur {
        // SAFETY: `rec_p` holds valid key header.
        if unsafe { rec_sb(rec_p) } != sb {
            s.ahead = rec_p;
            s.ahead_len = rec_len;
            return Ok(true);
        }
        // SAFETY: decodes `RawRecC` fields packed at `REC_TID`, `REC_XMIN`, `REC_HEAD`.
        let raw = unsafe {
            RawRecC {
                tid: ptr::read_unaligned(rec_p.add(REC_TID) as *const CItemPointerData),
                deleted: false,
                xmin: ptr::read_unaligned(rec_p.add(REC_XMIN) as *const u32),
                payload: rec_p.add(REC_HEAD),
                len: rec_len - REC_HEAD,
            }
        };
        // SAFETY: zero-init `SiftColRowC`.
        let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
        // SAFETY: decodes row payload.
        unsafe { wbuf_decode_row_impl(&mut *s.r, &raw, &mut row)? };
        // SAFETY: appends row to batch via `SIFT_HOST_TRY`.
        let st = unsafe { r3_b_cbatch_add_try(b, &row, &mut eb) };
        // SAFETY: frees temporary datum copy regardless of error.
        unsafe { pg_free(rec_p.cast()) };
        if !st.is_ok() {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: pulls next record.
        cur = unsafe { sort_next(s)? };
    }
    Ok(true)
}

/// Direct infallible C-ABI export of `sift_cwbuf_stream_batches`.
///
/// # Safety
/// `s` must be a valid `SiftCWbufStream*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_stream_batches(s: *const SiftCWbufStreamC) -> c_int {
    // SAFETY: `s` is valid.
    unsafe { (*s).nbatches }
}

/// Direct infallible C-ABI export of `sift_cwbuf_stream_rows`.
///
/// # Safety
/// `s` must be a valid `SiftCWbufStream*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_stream_rows(s: *const SiftCWbufStreamC) -> u64 {
    // SAFETY: `s` is valid.
    unsafe { (*s).rows }
}

/// Direct infallible C-ABI export of `sift_cwbuf_stream_kinds_exact`.
///
/// # Safety
/// `s` must be a valid `SiftCWbufStream*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_stream_kinds_exact(s: *const SiftCWbufStreamC) -> bool {
    // SAFETY: `s` is valid.
    unsafe { (*s).kinds_exact }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_rewind`.
///
/// # Safety
/// `s` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_stream_rewind(
    s: *mut SiftCWbufStreamC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is valid.
        unsafe { stream_rewind_impl(&mut *s) }
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_next`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_stream_next(
    s: *mut SiftCWbufStreamC,
    b: *mut SiftColBatchC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let got = unsafe { stream_next_impl(&mut *s, b)? };
        // SAFETY: `out` is valid.
        unsafe { *out = got };
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_open`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_stream_open(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    stamp: *mut SiftXWaitC,
    out: *mut *mut SiftCWbufStreamC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cx =
            crate::f1::common::allocset_create(ptr::null_mut(), c"sift col write buffer stream")?;
        // SAFETY: switches into `cx` and always restores `old`.
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let res = (|| -> Result<*mut SiftCWbufStreamC, SiftError> {
            // SAFETY: allocates stream state in `cx`.
            let s_ptr = unsafe { pg_alloc(cx, size_of::<SiftCWbufStreamC>(), 8, true)? }
                as *mut SiftCWbufStreamC;
            // SAFETY: `s_ptr` was just allocated.
            let s = unsafe { &mut *s_ptr };
            s.cx = cx;
            // SAFETY: queries maintenance memory budget.
            let budget = unsafe {
                sift_host_mem_budget_bytes(sift_alloc::BudgetClass::MaintMem as u8, 1, 2)
            };
            // SAFETY: opens write buffer reader.
            s.r = unsafe { wbuf_open_impl(index, &*entry, schema, cx)? };
            let work_kb = (budget / 2048).max(64) as c_int;
            crate::guard::host_try(|eb| {
                // SAFETY: initializes tuplesort via `SIFT_HOST_TRY`.
                unsafe { r3_b_tuplesort_begin_try(work_kb, &mut s.ts, eb) }
            })?;
            s.xwait.top = INVALID_XID;

            // stream_fill
            let mut lanes = [WbufLaneC {
                blk: INVALID_BLOCK_NUMBER,
                pos: 0,
            }; SIFT_LANES];
            // SAFETY: resets xid status cache and loads heads.
            unsafe {
                r3_b_wbuf_xst_forget();
                wbuf_load_heads_impl(&mut *s.r)?;
            }
            let mut rec_buf = Vec::<u8>::with_capacity(256);
            for (l, lane_st) in lanes.iter_mut().enumerate() {
                // SAFETY: `s.r` is valid.
                let head = unsafe { (*s.r).it.head[l] };
                if head == INVALID_BLOCK_NUMBER {
                    continue;
                }
                // SAFETY: iterates lane records into tuplesort.
                unsafe {
                    wbuf_read_lane_impl(&mut *s.r, head, lane_st, |_rr, rec| {
                        let xst = wbuf_xst_of(rec.xmin);
                        if xst == XST_ABORTED {
                            return Ok(());
                        }
                        note_inserter(s, rec.xmin, xst);
                        rec_buf.clear();
                        rec_buf.reserve(REC_HEAD + rec.len);
                        rec_buf.extend_from_slice(&key_from_tid(rec.tid).to_be_bytes());
                        let seq = s.seq;
                        s.seq = s.seq.wrapping_add(1);
                        rec_buf.extend_from_slice(&seq.to_be_bytes());
                        let tid_bytes = core::slice::from_raw_parts(
                            (&rec.tid as *const CItemPointerData).cast::<u8>(),
                            size_of::<CItemPointerData>(),
                        );
                        rec_buf.extend_from_slice(tid_bytes);
                        rec_buf.extend_from_slice(&rec.xmin.to_ne_bytes());
                        if rec.len > 0 {
                            rec_buf.extend_from_slice(core::slice::from_raw_parts(
                                rec.payload,
                                rec.len,
                            ));
                        }
                        host_try(|eb| {
                            r3_b_tuplesort_put_try(s.ts, rec_buf.as_ptr(), rec_buf.len(), eb)
                        })
                    })?;
                }
            }
            crate::guard::host_try(|eb| {
                // SAFETY: performs sort via `SIFT_HOST_TRY`.
                unsafe { r3_b_tuplesort_sort_try(s.ts, eb) }
            })?;

            // stream_count
            let mut sb = 0u32;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sort_next`.
            while let Some((rec_p, _)) = unsafe { sort_next(s)? } {
                // SAFETY: `rec_p` holds valid key header.
                let rsb = unsafe { rec_sb(rec_p) };
                if s.rows == 0 || rsb != sb {
                    s.nbatches += 1;
                }
                sb = rsb;
                s.rows += 1;
                // SAFETY: frees temporary datum copy.
                unsafe { pg_free(rec_p.cast()) };
            }
            // SAFETY: rewinds tuplesort.
            unsafe { stream_rewind_impl(s)? };
            s.kinds_exact = true;
            // SAFETY: `s.r` is valid.
            if u16::from(unsafe { (*s.r).entry.format }) < SIFT_COL_FORMAT_KINDS && s.rows > 0 {
                let mut b: *mut SiftColBatchC = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: creates temporary batch in `s.cx`.
                    unsafe { r3_b_cbatch_create_try(s.cx, (*s.r).schema, &mut b, eb) }
                })?;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `stream_next_impl`.
                while unsafe { stream_next_impl(s, b)? } {
                    // SAFETY: pure batch inspection.
                    s.kinds_exact &= unsafe { r3_b_cbatch_kinds_exact(b) };
                }
                // SAFETY: rewinds tuplesort.
                unsafe { stream_rewind_impl(s)? };
            }
            // SAFETY: `stamp` is valid.
            unsafe { *stamp = s.xwait };
            Ok(s_ptr)
        })();
        // SAFETY: always restores previous MemoryContext.
        unsafe { sift_r3_mcxt_switch(old) };
        let s_ptr = res?;
        // SAFETY: `out` is valid.
        unsafe { *out = s_ptr };
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_collect`.
///
/// # Safety
/// Caller must pass valid pointers.
pub(crate) unsafe extern "C" fn sift_rs_cwbuf_stream_collect(
    s: *mut SiftCWbufStreamC,
    mcxt: *mut HostMemCtx,
    out: *mut *mut *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is valid.
        let sref = unsafe { &mut *s };
        let nb = sref.nbatches.max(0) as usize;
        // SAFETY: allocates output batch array in `mcxt`.
        let arr = unsafe { pg_alloc(mcxt, nb.max(1) * size_of::<*mut SiftColBatchC>(), 8, false)? }
            as *mut *mut SiftColBatchC;
        for i in 0..nb {
            let mut b: *mut SiftColBatchC = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: creates batch in `mcxt`.
                unsafe { r3_b_cbatch_create_try(mcxt, (*sref.r).schema, &mut b, eb) }
            })?;
            // SAFETY: `arr[i]` is valid.
            unsafe { *arr.add(i) = b };
            // SAFETY: fills batch `b`.
            if !unsafe { stream_next_impl(sref, b)? } {
                // SAFETY: `sref.r` is valid.
                let seg_gen = unsafe { (*sref.r).entry.seg_gen };
                return Err(corrupt_index(format!(
                    "The sorted records of write buffer {seg_gen} ended before its {} superblocks.",
                    sref.nbatches
                )));
            }
        }
        // SAFETY: rewinds stream and writes `out`.
        unsafe {
            stream_rewind_impl(sref)?;
            *out = arr;
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_close`.
///
/// # Safety
/// `s` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_stream_close(
    s: *mut SiftCWbufStreamC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `s` is valid.
        let (ts, cx) = unsafe { ((*s).ts, (*s).cx) };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: ends tuplesort via `SIFT_HOST_TRY`.
        let st = unsafe { r3_b_tuplesort_end_try(ts, &mut eb) };
        // SAFETY: deletes stream context.
        unsafe { sift_r3_mcxt_delete(cx) };
        if !st.is_ok() {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    })
}
