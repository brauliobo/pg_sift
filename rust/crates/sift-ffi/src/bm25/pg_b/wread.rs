//! Write-buffer reader, VACUUM bulkdelete, and structural verification
//! (migrated from `src/host_pg/bm25_wread.c`).

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::wbuf_asm::{WbufPageHost, WbufReaderDriver};
use sift_bm25::wbuf_read::{SIFT_WBUF_WIDE_WORDS, wbuf_collect_page_docs, wbuf_verify_page};
use sift_host::SiftError;

use super::{Bm25PgCall, pg_op, pg_op_st};
use crate::bm25::eval_abi::CSiftWbufDoc;
use crate::bm25::host_ops::{
    r3_host_alloc, r3_host_check_interrupts, r3_host_mcxt_current, r3_host_pfree,
    rs_drop_handle_now, rs_register_drop_handle,
};
use crate::flip1_bm25::SiftSegEntry;
use crate::guard::{opt_slice, opt_slice_mut};

use crate::bm25::consts::{
    SIFT_SEG_WBUF_OPEN, SIFT_WBUF_FORMAT_FIELDS, SIFT_WBUF_FORMAT_WIDE, SIFT_WBUFPAGE_DELETED,
    SIFT_WBUFPAGE_SPANS, SIFT_WBUFPAGE_WIDE,
};
use sift_abi::pg::BLCKSZ;

const HDR_BASE: usize = 48;
const HDR_WIDE: usize = 48 + SIFT_WBUF_WIDE_WORDS * 8;
pub(super) const HDR_FIELD: usize = HDR_WIDE + SIFT_MAX_FIELDS * 4 + 4;

#[inline]
pub(crate) const fn hdr_size(format: u16) -> usize {
    if format >= SIFT_WBUF_FORMAT_FIELDS {
        HDR_FIELD
    } else if format >= SIFT_WBUF_FORMAT_WIDE {
        HDR_WIDE
    } else {
        HDR_BASE
    }
}

pub(crate) type SiftWbufPageFilter = unsafe extern "C" fn(*mut c_void, *const u64, c_int) -> bool;

#[repr(C)]
struct WbufPageHeader {
    next: u32,
    ndocs: u16,
    flags: u16,
    sum_dl: u32,
    _pad: u32,
    bloom: [u64; 4],
}

#[repr(C)]
struct WbufFieldHeader {
    base: WbufPageHeader,
    wide: [u64; SIFT_WBUF_WIDE_WORDS],
    sum_fdl: [u32; SIFT_MAX_FIELDS],
    nfdocs: u32,
}

pub(crate) struct WbufPageState {
    pub index: *mut c_void,
    pub entry: SiftSegEntry,
    pub hs: usize,
    pub force: bool,
    pub filter: Option<SiftWbufPageFilter>,
    pub filter_arg: *mut c_void,
    pub lane_it: *mut c_void,
    pub page: *mut u8,
    pub page_data: *const u8,
    pub used: usize,
    pub noted: Vec<(u64, u64, bool, u64, [u32; SIFT_MAX_FIELDS])>,
}

pub struct RsPgWbufReader {
    pub(crate) st: WbufPageState,
    pub(crate) drv: WbufReaderDriver,
    pub(crate) drop_handle: *mut c_void,
}

impl core::fmt::Debug for RsPgWbufReader {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RsPgWbufReader").finish_non_exhaustive()
    }
}

thread_local! {
    static TEST_WBUF_WALKS: Cell<u64> = const { Cell::new(0) };
}

unsafe extern "C" fn drop_pg_wbuf_reader(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: allocated by `Box::into_raw` in `wbuf_open`.
        drop(unsafe { Box::from_raw(p.cast::<RsPgWbufReader>()) });
    }
}

/// Callback invoked from C `sift_lane_iter_next` to test page bloom filter.
pub(crate) fn page_ruled_out_cb(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    // SAFETY: `c.p[0]` is a valid `RsPgWbufReader`, `c.p[1]` is page data (`WBUFPAGE(page)`).
    let r = unsafe { &(*c.p[0].cast::<RsPgWbufReader>()).st };
    let ph = unsafe { &*c.p[1].cast::<WbufPageHeader>() };
    if r.force
        || r.filter.is_none()
        || (ph.flags & (SIFT_WBUFPAGE_SPANS | SIFT_WBUFPAGE_DELETED)) != 0
    {
        c.b[0] = false;
        return Ok(());
    }
    let Some(f) = r.filter else {
        c.b[0] = false;
        return Ok(());
    };
    let (bloom_ptr, nwords) = if (ph.flags & SIFT_WBUFPAGE_WIDE) != 0 {
        let fh = unsafe { &*c.p[1].cast::<WbufFieldHeader>() };
        (fh.wide.as_ptr(), SIFT_WBUF_WIDE_WORDS as c_int)
    } else {
        (ph.bloom.as_ptr(), 4)
    };
    let res = pg_op(3, 5, |x| {
        x.p[0] = f as *mut c_void;
        x.p[1] = r.filter_arg;
        x.p[2] = bloom_ptr.cast_mut().cast();
        x.i[1] = i64::from(nwords);
    })?;
    c.b[0] = !res.b[0];
    Ok(())
}

impl WbufPageHost for WbufPageState {
    fn next_page(&mut self, force: bool) -> Result<Option<(usize, u16, bool)>, SiftError> {
        self.force = force;
        loop {
            let res = pg_op(3, 1, |c| {
                c.p[0] = self.lane_it;
                c.p[1] = self.page.cast();
                c.u[0] = self.hs as u64;
            })?;
            if !res.b[0] {
                return Ok(None);
            }
            let pdata = res.p[2].cast::<u8>();
            self.page_data = pdata;
            let page_used = res.u[1] as usize;
            self.used = page_used.saturating_sub(self.hs);
            let skipped = res.b[1];
            let has_next = res.b[2];
            // SAFETY: `pdata` points to `SiftWbufPageHeaderData` inside `self.page`.
            let ph = unsafe { &*pdata.cast::<WbufPageHeader>() };
            let pflags = ph.flags;
            if !skipped {
                self.noted.push((
                    u64::from(ph.ndocs),
                    u64::from(ph.sum_dl),
                    false,
                    0,
                    [0; SIFT_MAX_FIELDS],
                ));
                return Ok(Some((self.used, pflags, has_next)));
            }
            if u16::from(self.entry.format) >= SIFT_WBUF_FORMAT_FIELDS {
                // SAFETY: format >= FIELDS guarantees `WbufFieldHeader` layout.
                let fh = unsafe { &*pdata.cast::<WbufFieldHeader>() };
                self.noted.push((
                    u64::from(ph.ndocs),
                    u64::from(ph.sum_dl),
                    true,
                    u64::from(fh.nfdocs),
                    fh.sum_fdl,
                ));
            } else {
                self.noted.push((
                    u64::from(ph.ndocs),
                    u64::from(ph.sum_dl),
                    true,
                    0,
                    [0; SIFT_MAX_FIELDS],
                ));
            }
            crate::guard::host_try(|eb| unsafe { r3_host_check_interrupts(eb) })?;
        }
    }

    fn page_recs(&self) -> &[u8] {
        if self.page_data.is_null() || self.used == 0 {
            &[]
        } else {
            // SAFETY: `page_data.add(hs)` has `self.used` bytes inside `self.page`.
            unsafe { opt_slice(self.page_data.add(self.hs), self.used) }
        }
    }
}

pub(crate) fn wbuf_open(
    index: *mut c_void,
    entry: &SiftSegEntry,
    mcxt: *mut c_void,
    filter: Option<SiftWbufPageFilter>,
    filter_arg: *mut c_void,
) -> Result<*mut RsPgWbufReader, SiftError> {
    let mut page_raw: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| unsafe {
        r3_host_alloc(mcxt, BLCKSZ, false, false, &mut page_raw, eb)
    })?;
    let r_box = Box::new(RsPgWbufReader {
        st: WbufPageState {
            index,
            entry: *entry,
            hs: hdr_size(u16::from(entry.format)),
            force: false,
            filter,
            filter_arg,
            lane_it: ptr::null_mut(),
            page: page_raw.cast(),
            page_data: ptr::null(),
            used: 0,
            noted: Vec::new(),
        },
        drv: WbufReaderDriver::new(entry.seg_gen),
        drop_handle: ptr::null_mut(),
    });
    let r_ptr = Box::into_raw(r_box);
    let init = pg_op(3, 0, |c| {
        c.p[0] = mcxt;
        c.p[1] = index;
        c.p[2] = (entry as *const SiftSegEntry).cast_mut().cast();
        c.p[3] = r_ptr.cast();
    });
    let init = match init {
        Ok(v) => v,
        Err(e) => {
            unsafe {
                drop(Box::from_raw(r_ptr));
                r3_host_pfree(page_raw);
            }
            return Err(e);
        }
    };
    unsafe {
        (*r_ptr).st.lane_it = init.p[4];
        (*r_ptr).drop_handle = rs_register_drop_handle(mcxt, r_ptr.cast(), drop_pg_wbuf_reader);
    }
    Ok(r_ptr)
}

pub(crate) unsafe fn wbuf_close(r: *mut RsPgWbufReader) {
    if r.is_null() {
        return;
    }
    unsafe {
        let page = (*r).st.page;
        let lane_it = (*r).st.lane_it;
        let handle = (*r).drop_handle;
        rs_drop_handle_now(handle);
        r3_host_pfree(page.cast());
        r3_host_pfree(lane_it);
    }
}

pub(crate) fn wbuf_next(r: &mut RsPgWbufReader, doc: &mut CSiftWbufDoc) -> Result<bool, SiftError> {
    let res = r.drv.next_doc(&mut r.st);
    for (nd, dl, sk, nf, fdl) in r.st.noted.drain(..) {
        if sk && nf > 0 {
            r.drv.note_page(nd, dl, sk, nf, &fdl);
        } else {
            r.drv.note_page(nd, dl, sk, nf, &[]);
        }
    }
    let Some(d) = res? else {
        return Ok(false);
    };
    let tid = crate::bm25::seg_abi::CItemPointerData {
        bi_hi: u16::from_ne_bytes([d.tid_bytes[0], d.tid_bytes[1]]),
        bi_lo: u16::from_ne_bytes([d.tid_bytes[2], d.tid_bytes[3]]),
        ip_posid: u16::from_ne_bytes([d.tid_bytes[4], d.tid_bytes[5]]),
    };
    if d.assembled {
        *doc = CSiftWbufDoc {
            tid,
            dl: d.dl,
            nfields: d.nfields,
            field_dl: if d.nfields > 0 {
                r.drv.afdl.as_ptr()
            } else {
                ptr::null()
            },
            nterms: d.nterms,
            deleted: d.deleted,
            has_pos: d.has_pos,
            hash: r.drv.ahash.as_ptr(),
            tf: r.drv.atf.as_ptr(),
            len: r.drv.alen.as_ptr(),
            terms: r.drv.aterms.as_ptr(),
            poslen: if d.has_pos {
                r.drv.aposlen.as_ptr()
            } else {
                ptr::null()
            },
            pos: if d.has_pos {
                r.drv.apos.as_ptr()
            } else {
                ptr::null()
            },
        };
    } else {
        // SAFETY: `page_data.add(hs)` has `r.st.used` bytes valid until next `next_page`.
        let base = unsafe { r.st.page_data.add(r.st.hs) };
        *doc = unsafe {
            CSiftWbufDoc {
                tid,
                dl: d.dl,
                nfields: d.nfields,
                field_dl: if d.nfields > 0 {
                    base.add(d.fdl_off).cast::<u16>()
                } else {
                    ptr::null()
                },
                nterms: d.nterms,
                deleted: d.deleted,
                has_pos: d.has_pos,
                hash: base.add(d.hash_off).cast::<u32>(),
                tf: base.add(d.tf_off),
                len: base.add(d.len_off),
                terms: base.add(d.terms_off),
                poslen: if d.has_pos {
                    r.drv.aposlen.as_ptr()
                } else {
                    ptr::null()
                },
                pos: if d.has_pos {
                    base.add(d.pos_off)
                } else {
                    ptr::null()
                },
            }
        };
    }
    Ok(true)
}

pub(crate) fn wbuf_note_walked(r: &RsPgWbufReader) -> Result<(), SiftError> {
    if r.st.entry.kind == SIFT_SEG_WBUF_OPEN {
        super::maint::maint_wbuf_walked(
            r.st.index,
            r.st.entry.seg_gen,
            r.drv.nwalked,
            r.drv.ndocs,
        )?;
    }
    Ok(())
}

pub(crate) fn wbuf_totals(r: &RsPgWbufReader) -> (u64, u64) {
    (r.drv.ndocs, r.drv.sum_dl)
}

pub(crate) unsafe fn wbuf_skipped_fields(r: &RsPgWbufReader, ndocs_io: *mut u64, sum_io: *mut u64) {
    unsafe {
        *ndocs_io += r.drv.skipped_fdocs;
        let out = opt_slice_mut(sum_io, SIFT_MAX_FIELDS);
        for (dst, &src) in out.iter_mut().zip(r.drv.skipped_fsum.iter()) {
            *dst += src;
        }
    }
}

pub(crate) fn wbuf_has_docs(index: *mut c_void, entry: &SiftSegEntry) -> Result<bool, SiftError> {
    let mcxt = unsafe { r3_host_mcxt_current() };
    let r = wbuf_open(index, entry, mcxt, None, ptr::null_mut())?;
    let mut doc = CSiftWbufDoc::zeroed();
    let res = wbuf_next(unsafe { &mut *r }, &mut doc);
    unsafe { wbuf_close(r) };
    res
}

pub(crate) fn collect_docs_cb(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let r = unsafe { &(*c.p[0].cast::<RsPgWbufReader>()).st };
    let used = (c.u[0] as usize).saturating_sub(r.hs);
    let rslice = unsafe { opt_slice(c.p[1].cast::<u8>().add(r.hs), used) };
    let docs = wbuf_collect_page_docs(rslice, r.hs).map_err(|msg| SiftError::CorruptIndex {
        msg,
        detail: String::new(),
    })?;
    if !docs.is_empty() && !c.p[2].is_null() && !c.p[3].is_null() {
        let odst = unsafe { opt_slice_mut(c.p[2].cast::<usize>(), docs.len()) };
        let tdst = unsafe { opt_slice_mut(c.p[3].cast::<[u16; 3]>(), docs.len()) };
        for (i, &(off, tid)) in docs.iter().enumerate() {
            odst[i] = off;
            tdst[i] = tid;
        }
    }
    c.i[1] = docs.len() as i64;
    Ok(())
}

pub(crate) fn wbuf_bulkdelete(
    index: *mut c_void,
    entry: &SiftSegEntry,
    cb: *mut c_void,
    cbstate: *mut c_void,
    stats: *mut c_void,
) -> Result<i64, SiftError> {
    let mcxt = unsafe { r3_host_mcxt_current() };
    let r = wbuf_open(index, entry, mcxt, None, ptr::null_mut())?;
    let res = pg_op(3, 2, |c| {
        c.p[0] = index;
        c.p[1] = (entry as *const SiftSegEntry).cast_mut().cast();
        c.u[0] = unsafe { (*r).st.hs as u64 };
        c.p[2] = unsafe { (*r).st.page.cast() };
        c.p[3] = r.cast();
        c.p[4] = cb;
        c.p[5] = cbstate;
        c.p[6] = stats;
    });
    unsafe { wbuf_close(r) };
    Ok(res?.i[1])
}

pub(crate) fn verify_page_cb(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let r = unsafe { &(*c.p[0].cast::<RsPgWbufReader>()).st };
    let used = c.u[0] as usize;
    let blk = c.u[1] as u32;
    let pslice = unsafe { opt_slice(c.p[1].cast::<u8>(), used) };
    let live = wbuf_verify_page(
        pslice,
        used,
        r.hs,
        u16::from(r.entry.format) >= SIFT_WBUF_FORMAT_FIELDS,
        r.entry.seg_gen,
        blk,
    )
    .map_err(|msg| SiftError::CorruptIndex {
        msg,
        detail: String::new(),
    })?;
    c.u[2] = live;
    Ok(())
}

pub(crate) fn wbuf_verify(index: *mut c_void, entry: &SiftSegEntry) -> Result<u64, SiftError> {
    let mcxt = unsafe { r3_host_mcxt_current() };
    let r = wbuf_open(index, entry, mcxt, None, ptr::null_mut())?;
    let res = pg_op(3, 3, |c| {
        c.p[0] = index;
        c.p[1] = (entry as *const SiftSegEntry).cast_mut().cast();
        c.u[0] = unsafe { (*r).st.hs as u64 };
        c.p[2] = r.cast();
    });
    unsafe { wbuf_close(r) };
    Ok(res?.u[1])
}

unsafe extern "C" fn no_page_filter(_arg: *mut c_void, _bloom: *const u64, _nwords: c_int) -> bool {
    false
}

pub(crate) fn wbuf_walk_totals(
    index: *mut c_void,
    entry: &SiftSegEntry,
) -> Result<(u64, u64), SiftError> {
    #[cfg(feature = "testing")]
    TEST_WBUF_WALKS.with(|c| c.set(c.get() + 1));
    let mcxt = unsafe { r3_host_mcxt_current() };
    let r = wbuf_open(index, entry, mcxt, Some(no_page_filter), ptr::null_mut())?;
    let mut doc = CSiftWbufDoc::zeroed();
    let res = (|| -> Result<(u64, u64), SiftError> {
        let rr = unsafe { &mut *r };
        while wbuf_next(rr, &mut doc)? {}
        Ok(wbuf_totals(rr))
    })();
    unsafe { wbuf_close(r) };
    res
}

pub(crate) fn sql_test_wbuf_walk_calls(
    fcinfo: *mut c_void,
    out: *mut u64,
) -> Result<(), SiftError> {
    let c = pg_op(3, 4, |c| c.p[0] = fcinfo)?;
    let val = TEST_WBUF_WALKS.with(|w| {
        let v = w.get();
        if c.b[0] {
            w.set(0);
        }
        v
    });
    unsafe { *out = val };
    Ok(())
}

/* ---- Direct SiftStatus bridges for `bm25::host_ops::eval_ops` ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn wbuf_open_st(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut c_void,
    filter: Option<SiftWbufPageFilter>,
    arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let r = wbuf_open(index, unsafe { &*entry }, mcxt, filter, arg)?;
        unsafe { *out = r.cast() };
        Ok(())
    })
}

pub(crate) unsafe fn wbuf_next_st(
    r: *mut c_void,
    doc: *mut CSiftWbufDoc,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let got = wbuf_next(unsafe { &mut *r.cast::<RsPgWbufReader>() }, unsafe {
            &mut *doc
        })?;
        unsafe { *out = got };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn wbuf_finish_st(
    r: *mut c_void,
    note_walked: bool,
    fields: bool,
    fdocs: *mut u64,
    fsum: *mut u64,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let rr = unsafe { &mut *r.cast::<RsPgWbufReader>() };
        if note_walked {
            wbuf_note_walked(rr)?;
        }
        if fields {
            unsafe { wbuf_skipped_fields(rr, fdocs, fsum) };
        }
        let (nd, dl) = wbuf_totals(rr);
        unsafe {
            if !ndocs.is_null() {
                *ndocs = nd;
            }
            if !sum_dl.is_null() {
                *sum_dl = dl;
            }
            wbuf_close(r.cast());
        }
        Ok(())
    })
}

#[allow(dead_code)]
pub(crate) fn wbuf_unused_pg_op_st()
-> fn(i32, i64, fn(&mut Bm25PgCall), *mut SiftErrBuf) -> (SiftStatus, Bm25PgCall) {
    pg_op_st
}
