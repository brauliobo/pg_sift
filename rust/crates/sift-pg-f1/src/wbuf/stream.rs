//! Live C-ABI cutover for `src/col/f1/wbuf/stream.c`.

use crate::common::host_out;
use crate::wbuf::core_wbuf::corrupt_index;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::abi::ws::{sift_r3_mcxt_delete, sift_r3_mcxt_switch};
use crate::c_host::sift_host_mem_budget_bytes;
use crate::common::err_from_buf;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::pg_free;
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::core::xstamp::SiftXWaitC;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::read::{
    wbuf_decode_row_impl, wbuf_load_heads_impl, wbuf_open_impl, wbuf_read_lane_impl,
};
use crate::wbuf::{
    INVALID_XID, RawRecC, SIFT_COL_FORMAT_KINDS, SIFT_LANES, SiftCWbufReaderC, SiftSegEntryC,
    WbufLaneC, XST_ABORTED, XST_COMMITTED, XST_OPEN, block_sb, cbatch_add_try, cbatch_create_try,
    cbatch_reset_try, key_block, key_from_tid, tuplesort_begin_try, tuplesort_end_try,
    tuplesort_get_try, tuplesort_put_try, tuplesort_rescan_try, tuplesort_sort_try, wbuf_xst_of,
    xid_follows,
};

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

fn note_inserter(s: &mut SiftCWbufStreamC, xmin: u32, st: u8) {
    if s.xbad {
        return;
    }
    // SAFETY: `s.xwait` is valid.
    let bad = (st != XST_COMMITTED && st != XST_OPEN)
        || (st == XST_OPEN
            && !unsafe { crate::core::xstamp::sift_xwait_note((&raw mut s.xwait), xmin) });
    if bad {
        s.xbad = true;
        s.xwait.top = INVALID_XID;
        return;
    }
    if s.xwait.top == INVALID_XID || xid_follows(xmin, s.xwait.top) {
        s.xwait.top = xmin;
    }
}

fn sort_next(s: &mut SiftCWbufStreamC) -> Result<Option<(*mut u8, usize)>, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        loop {
            let mut p = ptr::null_mut();
            let mut len: usize = 0;
            let got = host_out(false, |output, err| {
                tuplesort_get_try(s.ts, &mut p, &mut len, output, err)
            })?;
            if !got {
                return Ok(None);
            }
            let key = rec_key(p);
            if s.have_prev && key == s.prev {
                pg_free(p);
                continue;
            }
            s.have_prev = true;
            s.prev = key;
            return Ok(Some((p, len)));
        }
    }
}

fn stream_rewind_impl(s: &mut SiftCWbufStreamC) -> Result<(), SiftError> {
    // SAFETY: `s.ahead` is null or a valid PG allocation.
    unsafe { pg_free(s.ahead) };
    s.ahead = ptr::null_mut();
    s.ahead_len = 0;
    s.have_prev = false;
    // SAFETY: rescans tuplesort via `SIFT_HOST_TRY`.
    unsafe { tuplesort_rescan_try(s.ts) }
}

unsafe fn stream_next_impl(
    s: &mut SiftCWbufStreamC,
    b: *mut SiftColBatchC,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut cur = if !s.ahead.is_null() {
            let p = s.ahead;
            let l = s.ahead_len;
            s.ahead = ptr::null_mut();
            s.ahead_len = 0;
            Some((p, l))
        } else {
            sort_next(s)?
        };
        let Some((first_p, _)) = cur else {
            return Ok(false);
        };
        let sb = rec_sb(first_p);
        let mut eb = SiftErrBuf::zeroed();
        cbatch_reset_try(b, sb)?;
        while let Some((rec_p, rec_len)) = cur {
            if rec_sb(rec_p) != sb {
                s.ahead = rec_p;
                s.ahead_len = rec_len;
                return Ok(true);
            }
            let raw = RawRecC {
                tid: ptr::read_unaligned(rec_p.add(REC_TID) as *const CItemPointerData),
                deleted: false,
                xmin: ptr::read_unaligned(rec_p.add(REC_XMIN) as *const u32),
                payload: rec_p.add(REC_HEAD),
                len: rec_len - REC_HEAD,
            };
            let mut row: SiftColRowC = core::mem::zeroed();
            wbuf_decode_row_impl(&mut *s.r, &raw, &mut row)?;
            let st = cbatch_add_try(b, &row, &mut eb);
            pg_free(rec_p);
            if !st.is_ok() {
                return Err(err_from_buf(st, &eb));
            }
            cur = sort_next(s)?;
        }
        Ok(true)
    }
}

/// Direct infallible C-ABI export of `sift_cwbuf_stream_batches`.
///
/// # Safety
/// `s` must be a valid `SiftCWbufStream*`.
pub unsafe fn sift_cwbuf_stream_batches(s: *const SiftCWbufStreamC) -> c_int {
    // SAFETY: `s` is valid.
    unsafe { (*s).nbatches }
}

/// Direct infallible C-ABI export of `sift_cwbuf_stream_rows`.
///
/// # Safety
/// `s` must be a valid `SiftCWbufStream*`.
pub unsafe fn sift_cwbuf_stream_rows(s: *const SiftCWbufStreamC) -> u64 {
    // SAFETY: `s` is valid.
    unsafe { (*s).rows }
}

/// Direct infallible C-ABI export of `sift_cwbuf_stream_kinds_exact`.
///
/// # Safety
/// `s` must be a valid `SiftCWbufStream*`.
pub unsafe fn sift_cwbuf_stream_kinds_exact(s: *const SiftCWbufStreamC) -> bool {
    // SAFETY: `s` is valid.
    unsafe { (*s).kinds_exact }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_rewind`.
///
/// # Safety
/// `s` must be valid pointers.
pub unsafe fn sift_rs_cwbuf_stream_rewind(s: *mut SiftCWbufStreamC) -> Result<(), SiftError> {
    // SAFETY: `s` is valid.
    unsafe { stream_rewind_impl(&mut *s) }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_next`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_stream_next(
    s: *mut SiftCWbufStreamC,
    b: *mut SiftColBatchC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    let got = unsafe { stream_next_impl(&mut *s, b)? };
    // SAFETY: `out` is valid.
    unsafe { *out = got };
    Ok(())
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_open`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_stream_open(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    stamp: *mut SiftXWaitC,
    out: &mut *mut SiftCWbufStreamC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let cx =
                crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer stream")?;
            let old = sift_r3_mcxt_switch(cx);
            let res = (|| -> Result<*mut SiftCWbufStreamC, SiftError> {
                let s_ptr =
                    pg_alloc(cx, size_of::<SiftCWbufStreamC>(), 8, true)? as *mut SiftCWbufStreamC;
                let s = &mut *s_ptr;
                s.cx = cx;
                let budget =
                    sift_host_mem_budget_bytes(sift_alloc::BudgetClass::MaintMem as u8, 1, 2);
                s.r = wbuf_open_impl(index, &*entry, schema, cx)?;
                let work_kb = (budget / 2048).max(64) as c_int;
                host_result!(tuplesort_begin_try(work_kb, &mut s.ts))?;
                s.xwait.top = INVALID_XID;

                // stream_fill
                let mut lanes = [WbufLaneC {
                    blk: INVALID_BLOCK_NUMBER,
                    pos: 0,
                }; SIFT_LANES];

                crate::core::misc_state::wbuf_xst_forget();
                wbuf_load_heads_impl(&mut *s.r)?;

                let mut rec_buf = Vec::<u8>::with_capacity(256);
                for (l, lane_st) in lanes.iter_mut().enumerate() {
                    let head = (*s.r).it.head[l];
                    if head == INVALID_BLOCK_NUMBER {
                        continue;
                    }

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
                            (&raw const rec.tid).cast::<u8>(),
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
                        tuplesort_put_try(s.ts, rec_buf.as_ptr(), rec_buf.len())
                    })?;
                }
                tuplesort_sort_try(s.ts)?;

                // stream_count
                let mut sb = 0u32;
                while let Some((rec_p, _)) = sort_next(s)? {
                    let rsb = rec_sb(rec_p);
                    if s.rows == 0 || rsb != sb {
                        s.nbatches += 1;
                    }
                    sb = rsb;
                    s.rows += 1;
                    pg_free(rec_p);
                }
                stream_rewind_impl(s)?;
                s.kinds_exact = true;
                if u16::from((*s.r).entry.format) < SIFT_COL_FORMAT_KINDS && s.rows > 0 {
                    let b: *mut SiftColBatchC = host_out(ptr::null_mut(), |output, err| {
                        cbatch_create_try(s.cx, (*s.r).schema, output, err)
                    })?;
                    while stream_next_impl(s, b)? {
                        s.kinds_exact &= crate::core::batch_copy::sift_cbatch_kinds_exact(b);
                    }
                    stream_rewind_impl(s)?;
                }
                *stamp = s.xwait;
                Ok(s_ptr)
            })();
            sift_r3_mcxt_switch(old);
            let s_ptr = res?;
            *out = s_ptr;
            Ok(())
        }
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_collect`.
///
/// # Safety
/// Caller must pass valid pointers.
pub(crate) unsafe fn sift_rs_cwbuf_stream_collect(
    s: *mut SiftCWbufStreamC,
    mcxt: *mut HostMemCtx,
    out: &mut *mut *mut SiftColBatchC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sref = &mut *s;
        let nb = sref.nbatches.max(0) as usize;
        let arr = pg_alloc(mcxt, nb.max(1) * size_of::<*mut SiftColBatchC>(), 8, false)?
            as *mut *mut SiftColBatchC;
        for i in 0..nb {
            let b: *mut SiftColBatchC = host_out(ptr::null_mut(), |output, err| {
                cbatch_create_try(mcxt, (*sref.r).schema, output, err)
            })?;
            *arr.add(i) = b;
            if !stream_next_impl(sref, b)? {
                let seg_gen = (*sref.r).entry.r#gen;
                return Err(corrupt_index(format!(
                    "The sorted records of write buffer {seg_gen} ended before its {} superblocks.",
                    sref.nbatches
                )));
            }
        }

        stream_rewind_impl(sref)?;
        *out = arr;

        Ok(())
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_stream_close`.
///
/// # Safety
/// `s` must be valid pointers.
pub unsafe fn sift_rs_cwbuf_stream_close(s: *mut SiftCWbufStreamC) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (ts, cx) = ((*s).ts, (*s).cx);
        let mut eb = SiftErrBuf::zeroed();
        let st = tuplesort_end_try(ts, &mut eb);
        sift_r3_mcxt_delete(cx);
        if !st.is_ok() {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }
}
