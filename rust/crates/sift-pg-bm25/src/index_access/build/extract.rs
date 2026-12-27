//! BM25 build document extraction: TOAST streaming, BuildText spill buffer,
//! JSONB/TSVector/OutputFunctionCall key extraction, and single-document sorted
//! run writing.
use crate::index_access::build::progress::extract_analyze_source_rs;
use crate::index_access::build::progress::extract_buffile_read_at_rs;
use crate::index_access::build::progress::extract_tsort_begin_rs;
use crate::index_access::build::progress::table_open_rs;
use crate::index_access::index_support::extract_key_outfn_rs;
use crate::index_access::ranges_exec::extract_doc_run_io_rs;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_bm25::build_plan::{TsvectorHost, decode_tsvector};
use sift_bm25::doc_sort::{
    DocOccurrence, accum_doc_field_dl, coalesce_occurrence, decode_event, encode_doc_term_prefix,
    encode_event, fill_step_varints,
};
use sift_bm25::jsonb_walk::{JsonbWalkHost, walk_jsonb_slices};
use sift_bm25::{SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES};
use sift_host::SiftError;
use sift_pg_base::host_result;

use crate::analyze::sift_term_hash;
use crate::entry::doc_api::sift_bm25_unique_term;
use crate::guard::opt_slice;
use crate::index_access::build::runs::build_key_room;
use crate::index_access::build::runs::build_scan_left;
use crate::index_access::build::{BuildCtx, PageDoc};
use crate::index_access::host::build::Bm25aVarlenaInfo;
use crate::index_access::host::build::bm25a_extract_buffile_close;
use crate::index_access::host::build::bm25a_extract_buffile_create_try;
use crate::index_access::host::build::bm25a_extract_buffile_write_try;
use crate::index_access::host::build::bm25a_extract_inspect_datum;
use crate::index_access::host::build::bm25a_extract_key_fn_kind;
use crate::index_access::host::build::bm25a_extract_numeric_out_try;
use crate::index_access::host::build::bm25a_extract_toast_slice_try;
use crate::index_access::host::build::bm25a_extract_tsort_bytea_get_try;
use crate::index_access::host::build::bm25a_extract_tsort_bytea_perform_try;
use crate::index_access::host::build::bm25a_extract_tsort_bytea_put_try;
use crate::index_access::host::build::bm25a_extract_tsort_end;
use crate::index_access::host::system::Bm25aIndexInfo;
use crate::index_access::host::system::bm25a_blcksz;
use crate::index_access::host::system::bm25a_index_info;
use crate::index_access::host::system::bm25a_limit;
use crate::index_access::host::system::bm25a_max_alloc_size;
use crate::index_access::host::system::bm25a_mcxt_delete;
use crate::index_access::host::system::bm25a_mem_sample;
use crate::index_access::host::system::bm25a_palloc_try;
use crate::index_access::host::system::bm25a_pfree;
use crate::index_access::host::system::bm25a_rel_name;
use crate::index_access::host::system::bm25a_table_close;
use crate::index_access::{check_interrupts, pack_tid, pg_ereport};
use crate::toast_decode::decode_toast_stream;

use crate::consts::{
    ERR_INSUFFICIENT_RESOURCES, ERR_PROGRAM_LIMIT, SIFT_MAX_TF, SIFT_UNIQUE_TERM_BYTES,
};
use sift_bm25::{SIFT_FIELD_BASE, SIFT_FIELD_SEP};
const DOCUMENT_SORT_KB: c_int = 64;
const LIMIT_TERM_TF: c_int = 1;
const LIMIT_DOC_LENGTH: c_int = 2;
const LIMIT_DOC_TERMS: c_int = 4;
const SIFT_MAX_DL: u64 = 65535;
const SIFT_MAX_DOC_TERMS: u64 = 1048576;
const BLCKSZ_BUF: usize = 8192;

pub(crate) fn build_document_space() -> usize {
    let blcksz = bm25a_blcksz();
    (DOCUMENT_SORT_KB as usize) * 1024 + 65536 + 7 * blcksz
}

#[inline]
fn put_uvarint(dst: &mut [u8], mut v: u64) -> usize {
    let mut i = 0usize;
    while v >= 0x80 {
        dst[i] = (v as u8) | 0x80;
        v >>= 7;
        i += 1;
    }
    dst[i] = v as u8;
    i + 1
}

/// Spillable text buffer matching `BuildText` in `src/bm25/ffi.h`.
pub(crate) struct BuildTextBuf {
    pub file: *mut c_void,
    pub buf: Vec<u8>,
    pub cap: usize,
    pub len: usize,
}

impl BuildTextBuf {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            file: ptr::null_mut(),
            buf: Vec::with_capacity(cap.min(BLCKSZ_BUF)),
            cap,
            len: 0,
        }
    }

    pub(crate) fn write(&mut self, src: &[u8]) -> Result<(), SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let max_alloc = bm25a_max_alloc_size();
            if src.len() >= max_alloc.saturating_sub(self.len) {
                return Err(SiftError::Invariant {
                    msg: "sift: a build document exceeds the maximum text size".to_owned(),
                });
            }
            if !self.file.is_null() {
                if !src.is_empty() {
                    bm25a_extract_buffile_write_try(self.file, src.as_ptr(), src.len() as c_int)?;
                }
            } else if src.len() <= self.cap.saturating_sub(self.len) {
                self.buf.extend_from_slice(src);
            } else {
                let mut f = ptr::null_mut();
                bm25a_extract_buffile_create_try(&mut f)?;
                self.file = f;
                if !self.buf.is_empty() {
                    bm25a_extract_buffile_write_try(
                        self.file,
                        self.buf.as_ptr(),
                        self.buf.len() as c_int,
                    )?;
                }
                if !src.is_empty() {
                    bm25a_extract_buffile_write_try(self.file, src.as_ptr(), src.len() as c_int)?;
                }
            }
            self.len += src.len();
            Ok(())
        }
    }
}

impl Drop for BuildTextBuf {
    fn drop(&mut self) {
        if !self.file.is_null() {
            unsafe { bm25a_extract_buffile_close(self.file) };
            self.file = ptr::null_mut();
        }
    }
}

struct ToastInputState {
    rel: *mut sift_abi::HostRel,
    valueid: u32,
    len: c_int,
    off: c_int,
    end: c_int,
    slice_buf: *mut c_void,
    cache: Vec<u8>,
    cache_pos: usize,
    inline_data: *const u8,
}

impl ToastInputState {
    fn read_exact(&mut self, dst: &mut [u8]) -> Result<bool, SiftError> {
        let mut rem = dst.len() as c_int;
        if rem > self.len - self.off {
            return Ok(false);
        }
        let mut out_pos = 0usize;
        while rem > 0 {
            if self.off == self.end {
                let take = (BLCKSZ_BUF as c_int).min(self.len - self.off);
                self.cache.resize(take as usize, 0);
                unsafe {
                    bm25a_extract_toast_slice_try(
                        self.rel,
                        self.valueid,
                        self.len,
                        self.off,
                        take,
                        self.slice_buf,
                        self.cache.as_mut_ptr(),
                    )
                }?;
                self.cache_pos = 0;
                self.end += take;
            }
            let take = rem.min(self.end - self.off) as usize;
            if self.rel.is_null() {
                let src = unsafe { opt_slice(self.inline_data.add(self.off as usize), take) };
                dst[out_pos..out_pos + take].copy_from_slice(src);
            } else {
                dst[out_pos..out_pos + take]
                    .copy_from_slice(&self.cache[self.cache_pos..self.cache_pos + take]);
                self.cache_pos += take;
            }
            self.off += take as c_int;
            out_pos += take;
            rem -= take as c_int;
        }
        Ok(true)
    }
}

impl Drop for ToastInputState {
    fn drop(&mut self) {
        if !self.slice_buf.is_null() {
            unsafe { bm25a_pfree(self.slice_buf) };
        }
        if !self.rel.is_null() {
            unsafe { bm25a_table_close(self.rel, false) };
        }
    }
}

pub(crate) fn extract_varlena(out: &mut BuildTextBuf, val: u64) -> Result<(), SiftError> {
    let mut info = Bm25aVarlenaInfo::default();
    unsafe { bm25a_extract_inspect_datum(val, &mut info) };
    if info.kind == 0 {
        let bytes = unsafe { opt_slice(info.data_ptr, info.raw_size.max(0) as usize) };
        return out.write(bytes);
    }
    let mut tin = ToastInputState {
        rel: ptr::null_mut(),
        valueid: info.toast_valueid,
        len: info.ext_size,
        off: 0,
        end: 0,
        slice_buf: ptr::null_mut(),
        cache: Vec::new(),
        cache_pos: 0,
        inline_data: info.data_ptr,
    };
    if info.kind == 2 {
        unsafe { table_open_rs(info.toast_relid, true, &mut tin.rel) }?;
        let cx = unsafe { crate::index_access::host::system::bm25a_mcxt_current() };
        let blcksz = bm25a_blcksz();
        unsafe {
            sift_pg_base::host_result!(bm25a_palloc_try(
                cx,
                4 + blcksz,
                false,
                false,
                &mut tin.slice_buf
            ))
        }?;
        if info.codec >= 0 {
            let mut hdr = [0u8; 4];
            if !tin.read_exact(&mut hdr)? {
                return Err(SiftError::Invariant {
                    msg: "sift: truncated toast header for build".to_owned(),
                });
            }
        }
    } else {
        tin.len = info.data_len;
        tin.end = info.data_len;
    }

    if info.codec >= 0 {
        let ok = decode_toast_stream(
            info.codec,
            info.raw_size,
            |dst| tin.read_exact(dst),
            |src| {
                check_interrupts()?;
                out.write(src)
            },
        )?;
        if !ok {
            return Err(SiftError::Invariant {
                msg: "sift: invalid compressed toast input for build".to_owned(),
            });
        }
        bm25a_mem_sample();
    } else {
        let mut bytes = [0u8; BLCKSZ_BUF];
        while tin.off < tin.len {
            let count = (BLCKSZ_BUF as c_int).min(tin.len - tin.off) as usize;
            check_interrupts()?;
            if !tin.read_exact(&mut bytes[..count])? {
                return Err(SiftError::Invariant {
                    msg: "sift: truncated toast input for build".to_owned(),
                });
            }
            out.write(&bytes[..count])?;
        }
    }
    Ok(())
}

struct BuildDatumSrc<'a> {
    spool: BuildTextBuf,
    flat: Option<&'a [u8]>,
    pages: [(i32, [u8; 4096]); 4],
    next_slot: usize,
}

impl<'a> BuildDatumSrc<'a> {
    fn new() -> Self {
        Self {
            spool: BuildTextBuf::new(0),
            flat: None,
            pages: [(-1, [0u8; 4096]); 4],
            next_slot: 0,
        }
    }

    fn read_at(&mut self, mut off: i32, dst: &mut [u8]) -> Result<(), SiftError> {
        let total = self.flat.map_or(self.spool.len, |f| f.len()) as i32;
        if off < 0 || off > total || dst.len() as i32 > total - off {
            return Err(SiftError::Invariant {
                msg: "sift: invalid native build key offset".to_owned(),
            });
        }
        if let Some(flat) = self.flat {
            let u = off as usize;
            dst.copy_from_slice(&flat[u..u + dst.len()]);
            return Ok(());
        }
        let mut pos = 0usize;
        while pos < dst.len() {
            let base = off - (off % 4096);
            let slot = if let Some(i) = self.pages.iter().position(|(o, _)| *o == base) {
                i
            } else {
                let i = self.next_slot % self.pages.len();
                self.next_slot += 1;
                let take = 4096.min(total - base);
                self.pages[i].0 = base;
                unsafe {
                    host_result!(extract_buffile_read_at_rs(
                        self.spool.file,
                        i64::from(base),
                        self.pages[i].1.as_mut_ptr(),
                        take
                    ))
                }?;
                i
            };
            let in_page = (off - base) as usize;
            let n = (dst.len() - pos).min(4096 - in_page);
            dst[pos..pos + n].copy_from_slice(&self.pages[slot].1[in_page..in_page + n]);
            off += n as i32;
            pos += n;
        }
        Ok(())
    }
}

struct NativeWalkHost<'a, 'b> {
    out: &'a mut BuildTextBuf,
    src: &'a mut BuildDatumSrc<'b>,
}

impl JsonbWalkHost for NativeWalkHost<'_, '_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts()
    }

    fn read_datum(&mut self, off: i32, dst: &mut [u8]) -> Result<(), SiftError> {
        self.src.read_at(off, dst)
    }

    fn write_text(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.out.write(bytes)
    }

    fn emit_numeric(&mut self, off: i32, len: i32) -> Result<(), SiftError> {
        let mut raw = vec![0u8; len.max(0) as usize];
        self.src.read_at(off, &mut raw)?;
        let cstr = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
            bm25a_extract_numeric_out_try(raw.as_ptr(), len, output, eb)
        })?;
        let s = unsafe { CStr::from_ptr(cstr).to_bytes() };
        let res = self.out.write(s);
        unsafe {
            bm25a_mem_sample();
            bm25a_pfree(cstr.cast());
        }
        res
    }
}

impl TsvectorHost for NativeWalkHost<'_, '_> {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        check_interrupts()
    }

    fn read_datum(&mut self, off: i32, dst: &mut [u8]) -> Result<(), SiftError> {
        self.src.read_at(off, dst)
    }

    fn write_text(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.out.write(bytes)
    }
}

fn write_native(out: &mut BuildTextBuf, val: u64, is_jsonb: bool) -> Result<(), SiftError> {
    let mut info = Bm25aVarlenaInfo::default();
    unsafe { bm25a_extract_inspect_datum(val, &mut info) };
    let mut src = BuildDatumSrc::new();
    if info.kind != 0 {
        extract_varlena(&mut src.spool, val)?;
    } else {
        let len = info.raw_size.max(0) as usize;
        src.flat = Some(unsafe { opt_slice(info.data_ptr, len) });
        src.spool.len = len;
    }
    let mut host = NativeWalkHost { out, src: &mut src };
    if is_jsonb {
        walk_jsonb_slices(&mut host)?;
    } else {
        decode_tsvector(&mut host)?;
    }
    bm25a_mem_sample();
    Ok(())
}

fn output_too_large(bs: &BuildCtx) -> SiftError {
    let rname = unsafe { CStr::from_ptr(bm25a_rel_name(bs.index)) }
        .to_str()
        .unwrap_or("");
    pg_ereport(
        ERR_INSUFFICIENT_RESOURCES,
        &format!("a converted key of index \"{rname}\" exceeds its build memory budget"),
        None,
        Some("Increase maintenance_work_mem."),
    )
}

pub(crate) fn extract_key_text(
    bs: &mut BuildCtx,
    out: &mut BuildTextBuf,
    values: *const u64,
    isnull: *const bool,
) -> Result<(), SiftError> {
    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(bs.index, &mut info) };
    let n = info.nkeyatts.max(0) as usize;
    let (vals, nulls) = unsafe { (opt_slice(values, n), opt_slice(isnull, n)) };
    let mut parked = build_key_room(bs, bs.key_space)?;
    let res = (|| {
        for i in 0..n {
            if i > 0 {
                out.write(&[SIFT_FIELD_SEP])?;
            }
            if nulls[i] {
                continue;
            }
            let kind = unsafe { bm25a_extract_key_fn_kind(bs.keys_buf, i as c_int) };
            match kind {
                0 => extract_varlena(out, vals[i])?,
                1 => write_native(out, vals[i], true)?,
                2 => write_native(out, vals[i], false)?,
                _ => {
                    let left = build_scan_left(bs);
                    let (mut cstr, mut space, mut scratch) =
                        (ptr::null_mut(), 0usize, ptr::null_mut());
                    unsafe {
                        extract_key_outfn_rs(
                            bs.keys_buf,
                            i as c_int,
                            vals[i],
                            &mut cstr,
                            &mut space,
                            &mut scratch,
                        )
                    }?;
                    bm25a_mem_sample();
                    let wres = if space > bs.scan_budget {
                        Err(output_too_large(bs))
                    } else {
                        let s = unsafe { CStr::from_ptr(cstr).to_bytes() };
                        out.write(s)
                    };
                    unsafe { bm25a_mcxt_delete(scratch) };
                    wres?;
                    if space > left {
                        if !parked {
                            parked = build_key_room(bs, space)?;
                        }
                        if space > build_scan_left(bs) {
                            return Err(output_too_large(bs));
                        }
                    }
                }
            }
        }
        Ok(())
    })();
    if parked {
        let _ = bs.unpark_inv();
    }
    res
}

/* ---- Single-document sorted run ---- */

struct DocSortState {
    sort: *mut c_void,
    event: DocOccurrence,
    has_event: bool,
    pending: Vec<DocOccurrence>,
    err: Option<SiftError>,
}

impl DocSortState {
    fn put_event(&mut self, e: &DocOccurrence) -> Result<(), SiftError> {
        let mut buf = [0u8; 2 * SIFT_MAX_TERM_BYTES + 1 + 3 * 4 + 1];
        let len = encode_event(e, &mut buf);
        unsafe {
            sift_pg_base::host_result!(bm25a_extract_tsort_bytea_put_try(
                self.sort,
                buf.as_ptr(),
                len
            ))
        }
    }

    fn get_event(&mut self) -> Result<bool, SiftError> {
        let (p, len, ok) = sift_pg_base::guard::host_out(
            (ptr::null(), 0usize, false),
            |(p, len, ok), eb| unsafe {
                bm25a_extract_tsort_bytea_get_try(self.sort, p, len, ok, eb)
            },
        )?;
        if !ok {
            self.event.len = 0;
            self.has_event = false;
            return Ok(false);
        }
        let slice = unsafe { opt_slice(p, len) };
        if !decode_event(slice, &mut self.event) {
            return Err(SiftError::Invariant {
                msg: "sift: invalid term in document sort".to_owned(),
            });
        }
        self.has_event = true;
        Ok(true)
    }

    fn flush_pending(&mut self) -> Result<(), SiftError> {
        for i in 0..self.pending.len() {
            if self.pending[i].len > 0 {
                let ev = self.pending[i];
                self.put_event(&ev)?;
            }
        }
        Ok(())
    }

    fn get_term(&mut self, pos_file: *mut c_void) -> Result<DocumentTerm, SiftError> {
        let mut term = DocumentTerm {
            name: self.event.term,
            len: self.event.len as usize,
            count: 0,
            first: self.event.pos,
            posbytes: 0,
            positioned: self.event.positioned,
        };
        let mut last = self.event.pos;
        loop {
            let ev = self.event;
            if !pos_file.is_null() && term.positioned {
                if term.count > 0 {
                    let mut gap = [0u8; 10];
                    let glen = put_uvarint(&mut gap, u64::from(ev.pos - last - 1));
                    unsafe {
                        bm25a_extract_buffile_write_try(pos_file, gap.as_ptr(), glen as c_int)
                    }?;
                    term.posbytes += glen as u64;
                }
                if ev.count > 1 {
                    let mut bytes = [0u8; BLCKSZ_BUF];
                    let (vlen, fill) = fill_step_varints(ev.step, ev.count - 1, &mut bytes);
                    let mut rem = ev.count - 1;
                    while rem > 0 {
                        let take = (rem as usize).min(fill);
                        check_interrupts()?;
                        unsafe {
                            bm25a_extract_buffile_write_try(
                                pos_file,
                                bytes.as_ptr(),
                                (take * vlen) as c_int,
                            )
                        }?;
                        term.posbytes += (take * vlen) as u64;
                        rem -= take as u32;
                    }
                }
            }
            last = ev.pos + (ev.count - 1) * ev.step;
            term.count += ev.count;
            if !self.get_event()? {
                break;
            }
            if self.event.len as usize != term.len
                || self.event.term[..term.len] != term.name[..term.len]
            {
                break;
            }
        }
        Ok(term)
    }
}

struct DocumentTerm {
    name: [u8; SIFT_MAX_TERM_BYTES],
    len: usize,
    count: u32,
    first: u32,
    posbytes: u64,
    positioned: bool,
}

unsafe extern "C" fn doc_sort_emit_cb(
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    pos: u32,
    positioned: bool,
) {
    let ds = unsafe { &mut *(arg.cast::<DocSortState>()) };
    if ds.err.is_some() {
        return;
    }
    let h = unsafe { sift_term_hash(term, len) } as usize;
    let slot_idx = h % ds.pending.len();
    let tbytes = unsafe { opt_slice(term.cast::<u8>(), len.max(0) as usize) };
    let mut evicted = DocOccurrence::default();
    if coalesce_occurrence(
        &mut ds.pending[slot_idx],
        tbytes,
        pos,
        positioned,
        &mut evicted,
    ) {
        if let Err(e) = ds.put_event(&evicted) {
            ds.err = Some(e);
        }
    }
}

struct SourceReader<'a> {
    file: *mut c_void,
    flat: &'a [u8],
    err: Option<SiftError>,
}

unsafe extern "C" fn source_read_cb(arg: *mut c_void, off: c_int, dst: *mut u8, len: c_int) {
    let sr = unsafe { &mut *(arg.cast::<SourceReader<'_>>()) };
    if sr.err.is_some() {
        return;
    }
    let n = len.max(0) as usize;
    if sr.file.is_null() {
        let u = off.max(0) as usize;
        let out = unsafe { crate::guard::opt_slice_mut(dst, n) };
        out.copy_from_slice(&sr.flat[u..u + n]);
    } else if let Err(e) = unsafe {
        sift_pg_base::host_result!(extract_buffile_read_at_rs(
            sr.file,
            i64::from(off),
            dst,
            len
        ))
    } {
        sr.err = Some(e);
    }
}

fn analyze_reader(
    bs: &mut BuildCtx,
    file: *mut c_void,
    flat: &[u8],
    len: c_int,
    ds: &mut DocSortState,
) -> Result<u32, SiftError> {
    let mut reader = SourceReader {
        file,
        flat,
        err: None,
    };
    let mut dl = 0u32;
    unsafe {
        extract_analyze_source_rs(
            bs.an,
            len,
            source_read_cb,
            (&raw mut reader).cast::<c_void>(),
            doc_sort_emit_cb,
            core::ptr::from_mut(ds).cast::<c_void>(),
            &mut dl,
        )
    }?;
    if let Some(e) = reader.err.take() {
        return Err(e);
    }
    if let Some(e) = ds.err.take() {
        return Err(e);
    }
    Ok(dl)
}

fn analyze_build_text(
    bs: &mut BuildCtx,
    source: Option<&BuildTextBuf>,
    values: *const u64,
    isnull: *const bool,
    ds: &mut DocSortState,
) -> Result<u32, SiftError> {
    if let Some(src) = source {
        return analyze_reader(bs, src.file, &src.buf, src.len as c_int, ds);
    }

    let mut info = Bm25aIndexInfo::default();
    unsafe { bm25a_index_info(bs.index, &mut info) };
    let n = info.nkeyatts.max(0) as usize;
    let (vals, nulls) = unsafe { (opt_slice(values, n), opt_slice(isnull, n)) };
    if n == 1 && !nulls[0] {
        let mut vinfo = Bm25aVarlenaInfo::default();
        unsafe { bm25a_extract_inspect_datum(vals[0], &mut vinfo) };
        if vinfo.kind == 0 {
            let flat = unsafe { opt_slice(vinfo.data_ptr, vinfo.raw_size.max(0) as usize) };
            return analyze_reader(bs, ptr::null_mut(), flat, vinfo.raw_size, ds);
        }
    }

    let mut spooled = BuildTextBuf::new(0);
    for i in 0..n {
        if i > 0 {
            spooled.write(&[SIFT_FIELD_SEP])?;
        }
        if !nulls[i] {
            extract_varlena(&mut spooled, vals[i])?;
        }
    }
    analyze_reader(bs, spooled.file, &spooled.buf, spooled.len as c_int, ds)
}

pub(crate) fn build_document_run(
    bs: &mut BuildCtx,
    doc: &PageDoc,
    source: Option<&BuildTextBuf>,
    values: *const u64,
    isnull: *const bool,
) -> Result<*mut c_void, SiftError> {
    let fields = usize::from(bs.cfg.nfields);
    let mut fdl = [0u16; SIFT_MAX_FIELDS];
    let sort = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        extract_tsort_begin_rs(DOCUMENT_SORT_KB, fields > 0, output, eb)
    })?;
    let blcksz = bm25a_blcksz();
    let npend = (blcksz / core::mem::size_of::<DocOccurrence>()).max(1);
    let mut ds = DocSortState {
        sort,
        event: DocOccurrence::default(),
        has_event: false,
        pending: vec![DocOccurrence::default(); npend],
        err: None,
    };
    let mut pos_file = ptr::null_mut();

    let run_res = (|| {
        let mut dl = analyze_build_text(bs, source, values, isnull, &mut ds)?;
        if doc.keyed {
            let mut uterm = [0u8; SIFT_UNIQUE_TERM_BYTES];
            unsafe {
                sift_bm25_unique_term(doc.key, uterm.as_mut_ptr().cast::<c_char>());
                doc_sort_emit_cb(
                    (&raw mut ds).cast::<c_void>(),
                    uterm.as_ptr().cast::<c_char>(),
                    SIFT_UNIQUE_TERM_BYTES as c_int,
                    0,
                    false,
                );
            }
            if let Some(e) = ds.err.take() {
                return Err(e);
            }
            dl = dl.max(1);
        }
        ds.flush_pending()?;
        unsafe { host_result!(bm25a_extract_tsort_bytea_perform_try(ds.sort, false)) }?;
        ds.get_event()?;

        let max_tf = bm25a_limit(LIMIT_TERM_TF, u64::from(SIFT_MAX_TF)) as u32;
        let max_dl = bm25a_limit(LIMIT_DOC_LENGTH, SIFT_MAX_DL) as u32;
        let max_terms = bm25a_limit(LIMIT_DOC_TERMS, SIFT_MAX_DOC_TERMS);

        if fields > 0 {
            while ds.has_event {
                let term = ds.get_term(ptr::null_mut())?;
                accum_doc_field_dl(
                    &term.name[..term.len],
                    term.count,
                    fields,
                    max_tf,
                    max_dl,
                    &mut fdl[..fields],
                );
            }
            unsafe { host_result!(bm25a_extract_tsort_bytea_perform_try(ds.sort, true)) }?;
            ds.get_event()?;
        }

        if bs.positions {
            unsafe { bm25a_extract_buffile_create_try(&mut pos_file) }?;
        }
        let key = pack_tid(doc.blk, doc.off_num);
        let (mut io_handle, mut run_handle) = (ptr::null_mut(), ptr::null_mut());
        let mut doc_run_io = |op: c_int,
                              term_dl: u32,
                              hdr_ptr: *const u8,
                              hdr_len: usize,
                              tname: *const u8,
                              tlen: c_int,
                              pfile: *mut c_void,
                              pbytes: u64,
                              phdr: usize|
         -> Result<(), SiftError> {
            unsafe {
                extract_doc_run_io_rs(
                    op,
                    bs.cxt,
                    bs.home,
                    bs.budget,
                    fields as c_int,
                    bs.positions,
                    bs.attr_layout,
                    key,
                    term_dl,
                    fdl.as_ptr(),
                    doc.attrs.as_ptr(),
                    doc.nulls,
                    hdr_ptr,
                    hdr_len,
                    tname,
                    tlen,
                    pfile,
                    pbytes,
                    phdr,
                    &mut io_handle,
                    &mut run_handle,
                )
            }
        };
        doc_run_io(0, dl, ptr::null(), 0, ptr::null(), 0, ptr::null_mut(), 0, 0)?;

        let mut nterms = 0u64;
        let mut hdr = [0u8; SIFT_MAX_TERM_BYTES + 80];
        while ds.has_event {
            let term = ds.get_term(pos_file)?;
            nterms += 1;
            if nterms > max_terms {
                return Err(pg_ereport(
                    ERR_PROGRAM_LIMIT,
                    &format!("sift: document has more than {max_terms} distinct terms"),
                    None,
                    Some("Index smaller documents."),
                ));
            }
            let c0 = term.name[0];
            let field_dl = if fields > 0
                && c0 >= SIFT_FIELD_BASE
                && usize::from(c0 - SIFT_FIELD_BASE) < fields
            {
                u32::from(fdl[usize::from(c0 - SIFT_FIELD_BASE)])
            } else {
                dl
            };
            let (hlen, pos_hdr) = encode_doc_term_prefix(
                &term.name[..term.len],
                term.count,
                term.first,
                term.positioned,
                key,
                field_dl,
                max_tf,
                &mut hdr,
            );
            doc_run_io(
                2,
                field_dl,
                hdr.as_ptr(),
                hlen,
                term.name.as_ptr(),
                term.len as c_int,
                pos_file,
                if term.positioned { term.posbytes } else { 0 },
                pos_hdr,
            )?;
            check_interrupts()?;
        }
        bm25a_mem_sample();
        doc_run_io(3, dl, ptr::null(), 0, ptr::null(), 0, ptr::null_mut(), 0, 0)?;
        Ok(run_handle)
    })();

    if !pos_file.is_null() {
        unsafe { bm25a_extract_buffile_close(pos_file) };
    }
    unsafe { bm25a_extract_tsort_end(ds.sort) };
    run_res
}
