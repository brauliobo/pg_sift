use crate::c::sift_host_mem_budget_bytes;
use crate::common::{pg_alloc_aligned as pg_alloc, pg_free};
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::core::xstamp::SiftXWaitC;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::core_wbuf::corrupt_index;
use crate::wbuf::read::{wbuf_decode_row_impl, wbuf_load_heads_impl, wbuf_open_impl, wbuf_read_lane_impl};
use crate::wbuf::{
    INVALID_XID, RawRec, SIFT_COL_FORMAT_KINDS, SIFT_LANES, SiftCWbufReaderC, SiftSegEntryC, WbufLaneC, XST_ABORTED,
    XST_COMMITTED, XST_OPEN, block_sb, cbatch_add_try, cbatch_create_try, cbatch_reset_try, key_block, key_from_tid,
    tuplesort_begin_try, tuplesort_end_try, tuplesort_get_try, tuplesort_put_try, tuplesort_rescan_try,
    tuplesort_sort_try, wbuf_xst_of,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::xid::xid_follows;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard, PgMemCtx};
const REC_SEQ: usize = size_of::<u64>();
const REC_TID: usize = REC_SEQ + size_of::<u32>();
const REC_XMIN: usize = REC_TID + size_of::<CItemPointerData>();
const REC_HEAD: usize = REC_XMIN + size_of::<u32>();
/// Owned PG tuplesort state that ends on drop (or explicitly via `finish`).
#[derive(Debug)]
struct OwnedTuplesort(*mut sift_pg_base::sys::pg::Tuplesortstate);
impl OwnedTuplesort {
    fn as_ptr(&self) -> *mut sift_pg_base::sys::pg::Tuplesortstate {
        self.0
    }
    fn end(mut self) -> Result<(), SiftError> {
        let p = core::mem::replace(&mut self.0, ptr::null_mut());
        if p.is_null() { Ok(()) } else { unsafe { tuplesort_end_try(p) } }
    }
}
impl Drop for OwnedTuplesort {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { tuplesort_end_try(self.0) };
        }
    }
}
/// Owned PG-allocated record buffer freed on drop.
#[derive(Debug)]
struct OwnedSortRec {
    ptr: *mut u8,
    len: usize,
}
impl OwnedSortRec {
    fn bytes(&self) -> &[u8] {
        unsafe { crate::guard::opt_slice(self.ptr, self.len) }
    }
}
impl Drop for OwnedSortRec {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { pg_free(self.ptr) };
        }
    }
}
#[derive(Debug)]
pub struct SiftCWbufStreamC {
    ts: Option<OwnedTuplesort>,
    ahead: Option<OwnedSortRec>,
    r: Box<SiftCWbufReaderC>,
    _cx: Option<PgMemCtx<'static>>,
    xwait: SiftXWaitC,
    xbad: bool,
    seq: u32,
    rows: u64,
    nbatches: c_int,
    kinds_exact: bool,
    have_prev: bool,
    prev: u64,
}
#[inline]
fn rec_key(rec: &[u8]) -> u64 {
    u64::from_be_bytes(rec[..8].try_into().unwrap_or([0; 8]))
}
#[inline]
fn rec_sb(rec: &[u8]) -> u32 {
    block_sb(key_block(rec_key(rec)))
}
fn note_inserter(xwait: &mut SiftXWaitC, xbad: &mut bool, xmin: u32, st: u8) {
    if *xbad {
        return;
    }
    let bad = (st != XST_COMMITTED && st != XST_OPEN)
        || (st == XST_OPEN && !unsafe { crate::core::xstamp::sift_xwait_note(xwait, xmin) });
    if bad {
        *xbad = true;
        xwait.top = INVALID_XID;
        return;
    }
    if xwait.top == INVALID_XID || xid_follows(xmin, xwait.top) {
        xwait.top = xmin;
    }
}
fn sort_next(s: &mut SiftCWbufStreamC) -> Result<Option<OwnedSortRec>, SiftError> {
    let ts = s.ts.as_ref().map_or(ptr::null_mut(), OwnedTuplesort::as_ptr);
    loop {
        let Some((p, len)) = (unsafe { tuplesort_get_try(ts)? }) else {
            return Ok(None);
        };
        let rec = OwnedSortRec { ptr: p, len };
        let key = rec_key(rec.bytes());
        if s.have_prev && key == s.prev {
            continue;
        }
        s.have_prev = true;
        s.prev = key;
        return Ok(Some(rec));
    }
}
fn stream_rewind_impl(s: &mut SiftCWbufStreamC) -> Result<(), SiftError> {
    s.ahead = None;
    s.have_prev = false;
    let ts = s.ts.as_ref().map_or(ptr::null_mut(), OwnedTuplesort::as_ptr);
    unsafe { tuplesort_rescan_try(ts) }
}
fn stream_next_impl(s: &mut SiftCWbufStreamC, b: &mut SiftColBatchC) -> Result<bool, SiftError> {
    let mut cur = match s.ahead.take() {
        Some(rec) => Some(rec),
        None => sort_next(s)?,
    };
    let Some(first) = cur.as_ref() else {
        return Ok(false);
    };
    let sb = rec_sb(first.bytes());
    unsafe {
        cbatch_reset_try(b, sb)?;
        while let Some(rec) = cur {
            let bytes = rec.bytes();
            if rec_sb(bytes) != sb {
                s.ahead = Some(rec);
                return Ok(true);
            }
            let raw = RawRec {
                tid: ptr::read_unaligned(bytes[REC_TID..].as_ptr().cast::<CItemPointerData>()),
                xmin: u32::from_ne_bytes(bytes[REC_XMIN..REC_HEAD].try_into().unwrap_or([0; 4])),
                payload: &bytes[REC_HEAD..],
            };
            let mut row = SiftColRowC::default();
            wbuf_decode_row_impl(&mut s.r, &raw, &mut row)?;
            cbatch_add_try(b, &row)?;
            cur = sort_next(s)?;
        }
    }
    Ok(true)
}
pub fn sift_cwbuf_stream_batches(s: &SiftCWbufStreamC) -> c_int {
    s.nbatches
}
pub fn sift_cwbuf_stream_rows(s: &SiftCWbufStreamC) -> u64 {
    s.rows
}
pub fn sift_cwbuf_stream_kinds_exact(s: &SiftCWbufStreamC) -> bool {
    s.kinds_exact
}
pub fn sift_rs_cwbuf_stream_rewind(s: &mut SiftCWbufStreamC) -> Result<(), SiftError> {
    stream_rewind_impl(s)
}
pub unsafe fn sift_rs_cwbuf_stream_next(
    s: *mut SiftCWbufStreamC,
    b: *mut SiftColBatchC,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (sref, bref) = (
            s.as_mut().ok_or_else(|| SiftError::invalid("null stream"))?,
            b.as_mut().ok_or_else(|| SiftError::invalid("null batch"))?,
        );
        sift_pg_base::guard::write_opt(out, stream_next_impl(sref, bref)?);
        Ok(())
    }
}
fn stream_open_ref(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
) -> Result<(Box<SiftCWbufStreamC>, SiftXWaitC), SiftError> {
    unsafe {
        let cx_raw = crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer stream")?;
        let cx = PgMemCtx::from_owned(cx_raw);
        let _old_mcxt = PgMcxtGuard::switch(cx_raw);
        let budget = sift_host_mem_budget_bytes(sift_alloc::BudgetClass::MaintMem as u8, 1, 2);
        let r = wbuf_open_impl(index, entry, schema, cx_raw.as_ref())?;
        let work_kb = (budget / 2048).max(64) as i32;
        let ts = OwnedTuplesort(tuplesort_begin_try(work_kb)?);
        let mut xwait: SiftXWaitC = sift_pg_base::zero::FromZeros::new_zeroed();
        xwait.top = INVALID_XID;
        let mut s = Box::new(SiftCWbufStreamC {
            ts: Some(ts),
            ahead: None,
            r,
            _cx: cx,
            xwait,
            xbad: false,
            seq: 0,
            rows: 0,
            nbatches: 0,
            kinds_exact: true,
            have_prev: false,
            prev: 0,
        });
        let mut lanes = [WbufLaneC { blk: INVALID_BLOCK_NUMBER, pos: 0 }; SIFT_LANES];
        crate::core::misc_state::wbuf_xst_forget();
        wbuf_load_heads_impl(&mut s.r)?;
        let mut rec_buf = Vec::<u8>::with_capacity(256);
        let ts_ptr = s.ts.as_ref().map_or(ptr::null_mut(), OwnedTuplesort::as_ptr);
        for (l, lane_st) in lanes.iter_mut().enumerate() {
            let head = s.r.it.heads()[l];
            if head == INVALID_BLOCK_NUMBER {
                continue;
            }
            let (xwait_ref, xbad_ref, seq_ref) = (&mut s.xwait, &mut s.xbad, &mut s.seq);
            wbuf_read_lane_impl(&mut s.r, head, lane_st, None, |_rr, rec| {
                let xst = wbuf_xst_of(rec.xmin);
                if xst == XST_ABORTED {
                    return Ok(());
                }
                note_inserter(xwait_ref, xbad_ref, rec.xmin, xst);
                rec_buf.clear();
                rec_buf.reserve(REC_HEAD + rec.payload.len());
                rec_buf.extend_from_slice(&key_from_tid(rec.tid).to_be_bytes());
                let seq = *seq_ref;
                *seq_ref = seq.wrapping_add(1);
                rec_buf.extend_from_slice(&seq.to_be_bytes());
                let tid_bytes =
                    crate::guard::opt_slice((&raw const rec.tid).cast::<u8>(), size_of::<CItemPointerData>());
                rec_buf.extend_from_slice(tid_bytes);
                rec_buf.extend_from_slice(&rec.xmin.to_ne_bytes());
                rec_buf.extend_from_slice(rec.payload);
                tuplesort_put_try(ts_ptr, rec_buf.as_ptr(), rec_buf.len())
            })?;
        }
        tuplesort_sort_try(ts_ptr)?;
        let mut sb = 0u32;
        while let Some(rec) = sort_next(&mut s)? {
            let rsb = rec_sb(rec.bytes());
            if s.rows == 0 || rsb != sb {
                s.nbatches += 1;
            }
            sb = rsb;
            s.rows += 1;
        }
        stream_rewind_impl(&mut s)?;
        if u16::from(s.r.entry.format) < SIFT_COL_FORMAT_KINDS && s.rows > 0 {
            let b = cbatch_create_try(McxtRef::from_raw(cx_raw), s.r.schema())?;
            while stream_next_impl(&mut s, b)? {
                s.kinds_exact &= crate::core::batch_copy::sift_cbatch_kinds_exact(Some(b));
            }
            stream_rewind_impl(&mut s)?;
        }
        let stamp = s.xwait;
        Ok((s, stamp))
    }
}
pub unsafe fn sift_rs_cwbuf_stream_open(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    stamp: *mut SiftXWaitC,
    out: &mut *mut SiftCWbufStreamC,
) -> Result<(), SiftError> {
    unsafe {
        let (stream, xwait) = stream_open_ref(&*index, &*entry, &*schema)?;
        sift_pg_base::guard::write_opt(stamp, xwait);
        *out = Box::into_raw(stream);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cwbuf_stream_collect(
    sref: &mut SiftCWbufStreamC,
    mcxt: *mut HostMemCtx,
    out: &mut *mut *mut SiftColBatchC,
) -> Result<(), SiftError> {
    unsafe {
        let nb = sref.nbatches.max(0) as usize;
        let arr = pg_alloc(mcxt, nb.max(1) * size_of::<*mut SiftColBatchC>(), 8, false)? as *mut *mut SiftColBatchC;
        for i in 0..nb {
            let b = ptr::from_mut(cbatch_create_try(McxtRef::from_raw(mcxt), sref.r.schema())?);
            *arr.add(i) = b;
            if !stream_next_impl(sref, &mut *b)? {
                let seg_gen = sref.r.entry.r#gen;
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
pub unsafe fn sift_rs_cwbuf_stream_close(s: *mut SiftCWbufStreamC) -> Result<(), SiftError> {
    let Some(mut boxed) = (unsafe { sift_pg_base::guard::take_raw_box(s) }) else {
        return Ok(());
    };
    let res = boxed.ts.take().map_or(Ok(()), OwnedTuplesort::end);
    drop(boxed);
    res
}
