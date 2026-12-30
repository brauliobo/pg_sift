use super::host;
use crate::SiftSegEntry;
use crate::consts::{
    SIFT_SEG_WBUF_OPEN, SIFT_WBUF_FORMAT_FIELDS, SIFT_WBUF_FORMAT_POS, SIFT_WBUF_FORMAT_WIDE,
    SIFT_WBUFPAGE_DELETED, SIFT_WBUFPAGE_SPANS, SIFT_WBUFPAGE_WIDE,
};
use crate::dispatch::{pg_alloc, pg_check_interrupts, pg_mcxt_current, pg_pfree};
use crate::eval_abi::CSiftWbufDoc;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::planner_maintenance::write_buffer;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::BLCKSZ;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::wbuf_asm::{WbufPageHost, WbufReaderDriver};
use sift_bm25::wbuf_read::{
    SIFT_WBUF_HDR_BASE, SIFT_WBUF_HDR_FIELD, SIFT_WBUF_HDR_WIDE, SIFT_WBUF_WIDE_WORDS,
    wbuf_collect_page_docs, wbuf_verify_page,
};
use sift_host::SiftError;
#[repr(C)]
pub(super) struct WbufPageHeader {
    pub(super) next: u32,
    pub(super) ndocs: u16,
    pub(super) flags: u16,
    pub(super) sum_dl: u32,
    pub(super) _pad: u32,
    pub(super) bloom: [u64; 4],
}
#[repr(C)]
pub(super) struct WbufWideHeader {
    pub(super) base: WbufPageHeader,
    pub(super) wide: [u64; SIFT_WBUF_WIDE_WORDS],
}
#[repr(C)]
pub(super) struct WbufFieldHeader {
    pub(super) wide: WbufWideHeader,
    pub(super) sum_fdl: [u32; SIFT_MAX_FIELDS],
    pub(super) nfdocs: u32,
}
pub(super) const HDR_BASE: usize = core::mem::size_of::<WbufPageHeader>();
pub(super) const HDR_WIDE: usize = core::mem::size_of::<WbufWideHeader>();
pub(super) const HDR_FIELD: usize = core::mem::size_of::<WbufFieldHeader>();
const _: () = assert!(HDR_BASE == 48 && HDR_BASE == SIFT_WBUF_HDR_BASE);
const _: () = assert!(core::mem::offset_of!(WbufPageHeader, bloom) == 16);
const _: () = assert!(HDR_WIDE == 1072 && HDR_WIDE == SIFT_WBUF_HDR_WIDE);
const _: () = assert!(core::mem::offset_of!(WbufWideHeader, wide) == 48);
const _: () = assert!(HDR_FIELD == 1136 && HDR_FIELD == SIFT_WBUF_HDR_FIELD);
const _: () = assert!(core::mem::offset_of!(WbufFieldHeader, sum_fdl) == 1072);
const _: () = assert!(core::mem::offset_of!(WbufFieldHeader, nfdocs) == 1128);
const _: () = assert!(
    hdr_size(0) == 48
        && hdr_size(SIFT_WBUF_FORMAT_WIDE) == 1072
        && hdr_size(SIFT_WBUF_FORMAT_FIELDS) == 1136
        && hdr_size(SIFT_WBUF_FORMAT_POS) == 1136
);
/// On-disk wbuf page header variants (1.4 base 48B, 1.6 wide 1072B, 1.8+ field-DL 1136B).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum WbufHeaderKind {
    Base,
    Wide,
    Field,
}

impl WbufHeaderKind {
    #[inline]
    pub(crate) const fn from_format(format: u16) -> Self {
        if format >= SIFT_WBUF_FORMAT_FIELDS {
            Self::Field
        } else if format >= SIFT_WBUF_FORMAT_WIDE {
            Self::Wide
        } else {
            Self::Base
        }
    }

    #[inline]
    pub(crate) const fn size(self) -> usize {
        match self {
            Self::Base => HDR_BASE,
            Self::Wide => HDR_WIDE,
            Self::Field => HDR_FIELD,
        }
    }
}

#[inline]
pub(crate) const fn hdr_size(format: u16) -> usize {
    WbufHeaderKind::from_format(format).size()
}
pub(crate) type SiftWbufPageFilter = unsafe extern "C" fn(*mut c_void, *const u64, c_int) -> bool;
pub(crate) struct WbufPageState {
    pub index: *mut HostRel,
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
    pub(crate) drop_handle: *mut sift_abi::handles::SiftRsOwned,
}
impl core::fmt::Debug for RsPgWbufReader {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RsPgWbufReader").finish_non_exhaustive()
    }
}
sift_pg_base::pg_backend_local! {
    static TEST_WBUF_WALKS: Cell<u64> = const { Cell::new(0) };
}
pub(crate) fn page_ruled_out_cb(
    reader: *mut RsPgWbufReader,
    data: *mut u8,
) -> Result<bool, SiftError> {
    let r = unsafe { &(*reader).st };
    let ph = unsafe { &*data.cast::<WbufPageHeader>() };
    if r.force
        || r.filter.is_none()
        || (ph.flags & (SIFT_WBUFPAGE_SPANS | SIFT_WBUFPAGE_DELETED)) != 0
    {
        return Ok(false);
    }
    let Some(f) = r.filter else {
        return Ok(false);
    };
    let (bloom_ptr, nwords) = if (ph.flags & SIFT_WBUFPAGE_WIDE) != 0 {
        let wh = unsafe { &*data.cast::<WbufWideHeader>() };
        (wh.wide.as_ptr(), SIFT_WBUF_WIDE_WORDS as c_int)
    } else {
        (ph.bloom.as_ptr(), 4)
    };
    let res = host::filter_page(
        (f as *mut u8).cast(),
        r.filter_arg,
        crate::host::ffi_input(bloom_ptr),
        i64::from(nwords),
    )?;
    Ok(!res)
}
impl WbufPageHost for WbufPageState {
    fn next_page(&mut self, force: bool) -> Result<Option<(usize, u16, bool)>, SiftError> {
        self.force = force;
        loop {
            let res = host::lane_next(self.lane_it, self.page.cast(), self.hs as u64)?;
            if !res.valid {
                return Ok(None);
            }
            let pdata = res.data.cast::<u8>();
            self.page_data = pdata;
            let page_used = res.used as usize;
            self.used = page_used.saturating_sub(self.hs);
            let skipped = res.skipped;
            let has_next = res.more;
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
            unsafe { host_status!(pg_check_interrupts) }?;
        }
    }
    fn page_recs(&self) -> &[u8] {
        if self.page_data.is_null() || self.used == 0 {
            &[]
        } else {
            unsafe { opt_slice(self.page_data.add(self.hs), self.used) }
        }
    }
}
pub(crate) fn wbuf_open(
    index: *mut HostRel,
    entry: &SiftSegEntry,
    mcxt: *mut sift_abi::HostMemCtx,
    filter: Option<SiftWbufPageFilter>,
    filter_arg: *mut c_void,
) -> Result<*mut RsPgWbufReader, SiftError> {
    wbuf_open_ex(index, entry, mcxt, filter, filter_arg, true)
}
pub(crate) fn wbuf_open_ex(
    index: *mut HostRel,
    entry: &SiftSegEntry,
    mcxt: *mut sift_abi::HostMemCtx,
    filter: Option<SiftWbufPageFilter>,
    filter_arg: *mut c_void,
    need_pos: bool,
) -> Result<*mut RsPgWbufReader, SiftError> {
    unsafe {
        let mut page_raw = ptr::null_mut();
        host_status!(pg_alloc, mcxt, BLCKSZ, false, false, &mut page_raw)?;
        let (r_ptr, drop_handle) = match sift_pg_base::pg::mcxt::pg_own_box(
            mcxt,
            RsPgWbufReader {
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
                drv: WbufReaderDriver::with_need_pos(entry.seg_gen, need_pos),
                drop_handle: ptr::null_mut(),
            },
        ) {
            Ok(v) => v,
            Err(e) => {
                pg_pfree(page_raw);
                return Err(e);
            }
        };
        let init = host::lane_iter(
            mcxt,
            index,
            crate::host::ffi_input(core::ptr::from_ref(entry)),
            r_ptr.cast(),
        );
        let init = match init {
            Ok(v) => v,
            Err(e) => {
                sift_pg_base::pg::externs::sift_rs_owned_drop(drop_handle);
                pg_pfree(page_raw);
                return Err(e);
            }
        };
        (*r_ptr).st.lane_it = init;
        (*r_ptr).drop_handle = drop_handle;
        Ok(r_ptr)
    }
}
pub(crate) unsafe fn wbuf_close(r: *mut RsPgWbufReader) {
    if r.is_null() {
        return;
    }
    unsafe {
        let (page, lane_it, handle) = ((*r).st.page, (*r).st.lane_it, (*r).drop_handle);
        sift_pg_base::pg::externs::sift_rs_owned_drop(handle);
        pg_pfree(page);
        pg_pfree(lane_it);
    }
}
pub(crate) fn wbuf_next(r: &mut RsPgWbufReader, doc: &mut CSiftWbufDoc) -> Result<bool, SiftError> {
    unsafe {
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
        let tid = crate::seg_abi::CItemPointerData {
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
            let base = r.st.page_data.add(r.st.hs);
            *doc = CSiftWbufDoc {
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
            };
        }
        Ok(true)
    }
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
pub(crate) fn wbuf_has_docs(index: *mut HostRel, entry: &SiftSegEntry) -> Result<bool, SiftError> {
    unsafe {
        let mcxt = pg_mcxt_current();
        let r = wbuf_open_ex(index, entry, mcxt, None, ptr::null_mut(), false)?;
        let mut doc = CSiftWbufDoc::zero();
        let res = wbuf_next(&mut *r, &mut doc);
        wbuf_close(r);
        res
    }
}
pub(crate) fn collect_docs_cb(
    reader: *mut RsPgWbufReader,
    data: *mut u8,
    offsets: *mut c_void,
    tids: *mut c_void,
    size: u64,
) -> Result<i32, SiftError> {
    unsafe {
        let r = &(*reader.cast::<RsPgWbufReader>()).st;
        let used = (size as usize).saturating_sub(r.hs);
        let rslice = opt_slice(data.cast::<u8>().add(r.hs), used);
        let docs =
            wbuf_collect_page_docs(rslice, r.hs).map_err(|msg| SiftError::corrupt_index(msg))?;
        if !docs.is_empty() && !offsets.is_null() && !tids.is_null() {
            let odst = {
                let ptr: *mut usize = offsets.cast();
                opt_slice_mut(ptr, docs.len())
            };
            let tdst = opt_slice_mut(tids.cast::<[u16; 3]>(), docs.len());
            for (i, &(off, tid)) in docs.iter().enumerate() {
                odst[i] = off;
                tdst[i] = tid;
            }
        }
        Ok(docs.len() as i32)
    }
}
pub(crate) fn wbuf_bulkdelete(
    index: *mut HostRel,
    entry: &SiftSegEntry,
    cb: *mut c_void,
    cbstate: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) -> Result<i64, SiftError> {
    unsafe {
        let mcxt = pg_mcxt_current();
        let r = wbuf_open(index, entry, mcxt, None, ptr::null_mut())?;
        let res = host::lane_delete(
            index,
            crate::host::ffi_input(core::ptr::from_ref(entry)),
            (*r).st.page.cast(),
            r.cast(),
            cb,
            cbstate,
            stats.cast(),
            (*r).st.hs as u64,
        );
        wbuf_close(r);
        res
    }
}
pub(crate) fn verify_page_cb(
    reader: *mut RsPgWbufReader,
    data: *mut u8,
    size: u64,
    block: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let r = &(*reader.cast::<RsPgWbufReader>()).st;
        let (used, blk) = (size as usize, block as u32);
        let pslice = opt_slice(data.cast::<u8>(), used);
        let live = wbuf_verify_page(
            pslice,
            used,
            r.hs,
            u16::from(r.entry.format) >= SIFT_WBUF_FORMAT_FIELDS,
            r.entry.seg_gen,
            blk,
        )
        .map_err(|msg| SiftError::corrupt_index(msg))?;
        Ok(live)
    }
}
pub(crate) fn wbuf_verify(index: *mut HostRel, entry: &SiftSegEntry) -> Result<u64, SiftError> {
    let mcxt = unsafe { pg_mcxt_current() };
    let r = wbuf_open(index, entry, mcxt, None, ptr::null_mut())?;
    let res = write_buffer::verify_lane(
        index,
        crate::host::ffi_input(core::ptr::from_ref(entry)),
        r.cast(),
        unsafe { (*r).st.hs as u64 },
    );
    unsafe { wbuf_close(r) };
    res
}
unsafe extern "C" fn no_page_filter(_arg: *mut c_void, _bloom: *const u64, _nwords: c_int) -> bool {
    false
}
pub(crate) fn wbuf_walk_totals(
    index: *mut HostRel,
    entry: &SiftSegEntry,
) -> Result<(u64, u64), SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        TEST_WBUF_WALKS.with(|c| c.set(c.get() + 1));
        let mcxt = pg_mcxt_current();
        let r = wbuf_open_ex(
            index,
            entry,
            mcxt,
            Some(no_page_filter),
            ptr::null_mut(),
            false,
        )?;
        let mut doc = CSiftWbufDoc::zero();
        let res = (|| -> Result<(u64, u64), SiftError> {
            let rr = &mut *r;
            while wbuf_next(rr, &mut doc)? {}
            Ok(wbuf_totals(rr))
        })();
        wbuf_close(r);
        res
    }
}
pub(crate) fn sql_test_wbuf_walk_calls(
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
) -> Result<(), SiftError> {
    let c = host::bool_arg(fcinfo);
    let val = TEST_WBUF_WALKS.with(|w| {
        let v = w.get();
        if c {
            w.set(0);
        }
        v
    });
    unsafe { *out = val };
    Ok(())
}
/* ---- Direct SiftStatus bridges for `bm25::host::eval_ops` ---- */
pub(crate) unsafe fn wbuf_open_st(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut sift_abi::HostMemCtx,
    filter: Option<SiftWbufPageFilter>,
    arg: *mut c_void,
    need_pos: bool,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let r = wbuf_open_ex(index, &*entry, mcxt, filter, arg, need_pos)?;
        *out = r.cast();
        Ok(())
    }
}
pub(crate) unsafe fn wbuf_next_st(
    r: *mut RsPgWbufReader,
    doc: *mut CSiftWbufDoc,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let got = wbuf_next(unsafe { &mut *r }, unsafe { &mut *doc })?;
    unsafe { *out = got };
    Ok(())
}
pub(crate) unsafe fn wbuf_finish_st(
    r: *mut RsPgWbufReader,
    note_walked: bool,
    fields: bool,
    fdocs: *mut u64,
    fsum: *mut u64,
    ndocs: *mut u64,
    sum_dl: *mut u64,
) -> Result<(), sift_host::SiftError> {
    let rr = unsafe { &mut *r };
    if note_walked {
        wbuf_note_walked(rr)?;
    }
    if fields {
        unsafe { wbuf_skipped_fields(rr, fdocs, fsum) };
    }
    let (nd, dl) = wbuf_totals(rr);
    unsafe {
        sift_pg_base::guard::write_opt(ndocs, nd);
        sift_pg_base::guard::write_opt(sum_dl, dl);
        wbuf_close(r.cast());
    }
    Ok(())
}
