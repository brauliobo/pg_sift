//! Format 1 column segment core reader (`src/col/f1/seg/seg.c` part 1:
//! `seg_read`, `sift_cseg_open/close`, unit directory/read/view/plan, directory helpers, liveness).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::unit::sift_cunit_head_need;
use crate::flip2_f1::unit_read::sift_cunit_parse_head;
use crate::flip2_f1::{SIFT_COL_UNIT_MAX_ROWS, SiftCUnitViewC};
use crate::flip7_core_root::col_dictcache_api::{sift_cseg_head_find, sift_cseg_head_keep};
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, SIFT_COL_FORMAT_CONTAIN, SIFT_COL_FORMAT_KEYED, SIFT_COL_FORMAT_SCOPE,
    SIFT_COL_FORMAT_SCOPEKEY, SIFT_COL_FORMAT_TWOHOP, SIFT_COL_FORMAT_VERS, SIFT_COL_FORMAT_WIDE,
    SIFT_COL_MAX_COLS, SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SIFT_SEC_DICT, SIFT_SEC_DICTIDX,
    SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEG_CUTREC, SIFT_SEG_IMMUTABLE, SIFT_SEG_KEYED,
    SIFT_SEG_SCOPE, SIFT_SEG_VERS, SiftColSBRefC, SiftConnStampC, SiftSegHeaderDataC, VersHeaderC,
    VersUnitC, ZoneArraysC, sift_r3_mcxt_create, sift_r3_mcxt_switch,
};
use crate::r3_f1_bm_ffi::seg::dict::cseg_dict_release_impl;
use crate::r3_f1_bm_ffi::seg::unitbuf::cseg_unit_room_impl;
use crate::r3_f1_bm_ffi::seg::verify::{sift_rs_seg_mirror_attach, sift_rs_seg_mirror_copy};
use crate::r3_f1_bm_ffi::seg::{
    DictLookC, SIFT_COL_PAD, SegHeadC, SegPrivC, SiftColSegmentC, head_cached, payload_bytes,
    seg_corrupt, seg_hdrlen, seg_sec_ref,
};
use crate::r3_f1_bm_ffi::{align8, align8_u64};

pub const SIFT_COL_FORMAT_MIN_READ: i32 = 3;
pub const SIFT_COL_FORMAT_MAX_READ: i32 = 55;
pub const SIFT_COL_FORMAT_CONN: i32 = 44;
pub const SIFT_COL_UNIT_HEAD: u64 = 2048;
pub const SIFT_CUNIT_UNKNOWN: u32 = u32::MAX;
const SEG_STAMPS_MAGIC: u32 = 0x5054_5343;
const SEG_STAMPS_JOURNALS_MAGIC: u32 = 0x4A54_5343;
const SEG_CUT_MAGIC: u32 = 0x5455_4343;

/// C-ABI mirror of `SiftSrRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrRangeC {
    pub off: u64,
    pub len: u64,
}

use crate::am_table_ffi::col_api::{sift_cschema_nconn, sift_cschema_nscope, sift_cschema_parse};

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_seg_flip_at: u64;
    #[cfg(feature = "testing")]
    static mut sift_test_seg_flip_mask: u8;

    fn sift_r3_sr_get_copy(
        seg: *mut SiftColSegmentC,
        off: u64,
        len: usize,
        dst: *mut u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_sr_init(seg: *mut SiftColSegmentC, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_sr_release(seg: *mut SiftColSegmentC, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_r3_sr_read_ranges(
        seg: *mut SiftColSegmentC,
        r: *const SiftSrRangeC,
        n: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_format_error(index: *mut c_void, fmt: c_int, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_seg_read_header_used(
        index: *mut c_void,
        entry: *const SiftSegEntry,
        used: *mut u32,
        out: *mut *mut SiftSegHeaderDataC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_live_init_check(seg: *mut SiftColSegmentC, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_release_live_pin(seg: *mut SiftColSegmentC, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_set_unit_view_fill(v: *mut SiftCUnitViewC, seg: *mut SiftColSegmentC, u: u32);
    fn sift_r3_dv_bits(seg: *const SiftColSegmentC, u: u32) -> *const u64;
    fn sift_r3_live_byte_kept(
        seg: *mut SiftColSegmentC,
        byte_off: u32,
        out: *mut u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_live_dirty_scan(
        seg: *mut SiftColSegmentC,
        first: u32,
        n: u32,
        bits_out: *mut u64,
        any_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_live_bits(
        seg: *mut SiftColSegmentC,
        rank_base: u64,
        nrows: u32,
        bits: *mut u64,
        nw: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_live_ndead(
        seg: *mut SiftColSegmentC,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_dir_read(
        index: *mut c_void,
        kind: c_int,
        keys: *const c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_dir_copy(
        snap: *const c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_dir_segs(snap: *const c_void, nsegs_out: *mut c_int)
    -> *mut SiftSegEntry;
    pub(crate) fn sift_r3_dir_set_nsegs(snap: *mut c_void, nsegs: c_int);
}

#[inline]
fn seg_is_keyed(e: &SiftSegEntry) -> bool {
    (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED
}

#[inline]
pub(crate) fn seg_is_scope(e: &SiftSegEntry) -> bool {
    (e.flags & SIFT_SEG_SCOPE) != 0
}

pub(crate) unsafe fn seg_read_stream_impl(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut u8,
) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: reads `len` bytes in chunks via `sift_sr_get` and unlocks stream reader.
        unsafe { sift_r3_sr_get_copy(seg, off, len, dst, eb) }
    })?;
    #[cfg(feature = "testing")]
    // SAFETY: testing flip hook.
    unsafe {
        let flip = sift_test_seg_flip_at;
        if flip != u64::MAX && flip >= off && (flip - off) < (len as u64) {
            *dst.add((flip - off) as usize) ^= sift_test_seg_flip_mask;
        }
    }
    Ok(())
}

pub(crate) unsafe fn seg_read_impl(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut u8,
) -> Result<(), SiftError> {
    if head_cached() {
        let mut copied = false;
        crate::guard::host_try(|eb| {
            // SAFETY: checks header mirror cache first.
            unsafe { sift_rs_seg_mirror_copy(seg, off, len, dst.cast(), &mut copied, eb) }
        })?;
        if copied {
            return Ok(());
        }
    }
    // SAFETY: reads from stream.
    unsafe { seg_read_stream_impl(seg, off, len, dst) }
}

fn read_tail_u32_pair(
    schema: &[u8],
    end: &mut usize,
    missing_msg: &str,
) -> Result<(u32, u32), SiftError> {
    if *end < 8 {
        return Err(seg_corrupt(missing_msg));
    }
    *end -= 8;
    let e = *end;
    let t0 = u32::from_ne_bytes([schema[e], schema[e + 1], schema[e + 2], schema[e + 3]]);
    let t1 = u32::from_ne_bytes([schema[e + 4], schema[e + 5], schema[e + 6], schema[e + 7]]);
    Ok((t0, t1))
}

unsafe fn head_stamps(
    seg: &SiftColSegmentC,
    hd: &mut SegHeadC,
    schema: &[u8],
    mut end: usize,
) -> Result<usize, SiftError> {
    // SAFETY: `hd.schema` is valid.
    let nconn = unsafe { sift_cschema_nconn(hd.schema) } as usize;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cschema_nscope`.
    let nscope = unsafe { sift_cschema_nscope(hd.schema) } as usize;
    let (tail0, tail1) = read_tail_u32_pair(
        schema,
        &mut end,
        "The schema section of a segment with derived leaves has no stamps.",
    )?;
    let journals = tail1 == SEG_STAMPS_JOURNALS_MAGIC;
    if journals
        && (i32::from(seg.entry.format) < i32::from(SIFT_COL_FORMAT_TWOHOP) || end < nscope * 4)
    {
        return Err(seg_corrupt(format!(
            "The scopes have a stamp for each journal, a segment of column format 1.{} cannot.",
            seg.entry.format
        )));
    }
    if !journals && tail1 != SEG_STAMPS_MAGIC {
        return Err(seg_corrupt(format!(
            "The stamps of the {nconn} connections and {nscope} scopes of the schema are not there."
        )));
    }
    let mut counts = [1u32; SIFT_SCOPE_MAX];
    if journals {
        end -= nscope * 4;
        for (s, cnt) in counts.iter_mut().enumerate().take(nscope) {
            let o = end + s * 4;
            *cnt = u32::from_ne_bytes([schema[o], schema[o + 1], schema[o + 2], schema[o + 3]]);
        }
    }
    let mut total = nconn as u32;
    for (s, &cnt) in counts.iter().enumerate().take(nscope) {
        if cnt < 1 || (cnt as usize) > SIFT_SCOPE_JOURNALS {
            return Err(seg_corrupt(format!(
                "The scope {s} of the schema has {cnt} stamps, not one to {SIFT_SCOPE_JOURNALS}."
            )));
        }
        total += cnt;
    }
    let stamp_sz = size_of::<SiftConnStampC>();
    if tail0 != total || end < (total as usize) * stamp_sz {
        return Err(seg_corrupt(format!(
            "The stamps of the {nconn} connections and {nscope} scopes of the schema are not there."
        )));
    }
    end -= (total as usize) * stamp_sz;
    let start = end;
    hd.nconn = nconn as c_int;
    hd.nscope = nscope as c_int;
    if nconn > 0 {
        // SAFETY: `hd.conn` has `SIFT_CONN_MAX_CONNECTIONS >= nconn` slots.
        unsafe {
            ptr::copy_nonoverlapping(
                schema.as_ptr().add(end),
                hd.conn.as_mut_ptr().cast::<u8>(),
                nconn * stamp_sz,
            );
        }
        end += nconn * stamp_sz;
    }
    for (s, &cnt) in counts.iter().enumerate().take(nscope) {
        let c = cnt as usize;
        // SAFETY: `c <= SIFT_SCOPE_JOURNALS`.
        unsafe {
            ptr::copy_nonoverlapping(
                schema.as_ptr().add(end),
                hd.scope[s].as_mut_ptr().cast::<u8>(),
                c * stamp_sz,
            );
        }
        hd.scope_journals[s] = c as c_int;
        end += c * stamp_sz;
    }
    Ok(start)
}

unsafe fn head_cut(hd: &mut SegHeadC, schema: &[u8], mut end: usize) -> Result<(), SiftError> {
    let (tail0, tail1) = read_tail_u32_pair(
        schema,
        &mut end,
        "The schema section of a segment cut by a key has no record of the cut.",
    )?;
    if tail1 != SEG_CUT_MAGIC
        || tail0 < 1
        || (tail0 as usize) > SIFT_COL_CUT_MAX
        || end < (tail0 as usize) * 2
    {
        return Err(seg_corrupt(
            "The schema section of a segment cut by a key has no record of the leaves it is cut by.",
        ));
    }
    end -= (tail0 as usize) * 2;
    hd.ncut = tail0 as c_int;
    // SAFETY: `hd.schema` is valid.
    let ncols = unsafe { (*hd.schema).ncols };
    for i in 0..(tail0 as usize) {
        let o = end + i * 2;
        let lf = i16::from_ne_bytes([schema[o], schema[o + 1]]);
        if lf < 0 || c_int::from(lf) >= ncols {
            return Err(seg_corrupt(format!(
                "The segment is cut by leaf {lf}, the schema has {ncols}."
            )));
        }
        hd.cut[i] = c_int::from(lf);
    }
    Ok(())
}

unsafe fn head_read(
    seg: *mut SiftColSegmentC,
    cx: *mut HostMemCtx,
) -> Result<*mut SegHeadC, SiftError> {
    // SAFETY: `seg` and `seg.hdr` are valid.
    let sr = unsafe { &*seg };
    // SAFETY: `sr.hdr` is valid and properly aligned per caller contract.
    let h = unsafe { &*sr.hdr };
    let docmap = h.sections[SIFT_SEC_DOCMAP];
    let postings = h.sections[SIFT_SEC_POSTINGS];
    let hdrlen = seg_hdrlen(h);
    // SAFETY: allocates `SegHead`, header copy, and `sbdir` in `cx`.
    let hd: *mut SegHeadC = unsafe { host_alloc(cx, size_of::<SegHeadC>(), 8, true) }.cast();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
    let hcopy: *mut SiftSegHeaderDataC = unsafe { host_alloc(cx, hdrlen, 8, false) }.cast();
    // SAFETY: Source and destination buffers are valid, non-overlapping, and sized for the copy.
    unsafe { ptr::copy_nonoverlapping(sr.hdr.cast::<u8>(), hcopy.cast::<u8>(), hdrlen) };
    // SAFETY: `hd` is valid and properly aligned per caller contract.
    let hdr_ref = unsafe { &mut *hd };
    hdr_ref.hdrlen = hdrlen;
    hdr_ref.hdr = hcopy;

    let slen = h.dictroot_off as usize;
    let mut schema_buf = vec![0u8; slen];
    // SAFETY: reads schema bytes.
    unsafe { seg_read_impl(seg, docmap.off, slen, schema_buf.as_mut_ptr())? };
    // SAFETY: parses schema into `cx`.
    let sc = unsafe { sift_cschema_parse(cx, schema_buf.as_ptr().cast(), slen) };
    // SAFETY: `sc` is valid and non-null per caller contract.
    if sc.is_null() || unsafe { (*sc).ncols as u64 } != h.nterms {
        return Err(seg_corrupt(format!(
            "The schema section is not a schema of {} leaves.",
            h.nterms
        )));
    }
    hdr_ref.schema = sc;
    // SAFETY: `sc` is valid and properly aligned per caller contract.
    let scr = unsafe { &*sc };
    for (flag, min_fmt, what) in [
        (scr.wide, i32::from(SIFT_COL_FORMAT_WIDE), "wide leaves"),
        (scr.connected, SIFT_COL_FORMAT_CONN, "connection flags"),
        (
            scr.scoped,
            i32::from(SIFT_COL_FORMAT_SCOPE),
            "a derived scope key",
        ),
        (
            scr.coded,
            i32::from(SIFT_COL_FORMAT_SCOPEKEY),
            "a coded scope key",
        ),
        (
            scr.contain,
            i32::from(SIFT_COL_FORMAT_CONTAIN),
            "containment lanes",
        ),
    ] {
        if flag && i32::from(sr.entry.format) < min_fmt {
            return Err(seg_corrupt(format!(
                "The schema has {what}, a segment of column format 1.{} cannot.",
                sr.entry.format
            )));
        }
    }
    let mut rem_slen = slen;
    if scr.connected || scr.scoped {
        // SAFETY: parses trailing stamps.
        rem_slen = unsafe { head_stamps(sr, hdr_ref, &schema_buf, rem_slen)? };
    }
    if (sr.entry.flags & SIFT_SEG_CUTREC) != 0 {
        // SAFETY: parses trailing cut record.
        unsafe { head_cut(hdr_ref, &schema_buf, rem_slen)? };
    }
    drop(schema_buf);

    let nsb = h.dictroot_n as usize;
    let dir_bytes = nsb * size_of::<SiftColSBRefC>();
    // SAFETY: allocates `sbdir` in `cx`.
    let dir: *mut SiftColSBRefC = unsafe { host_alloc(cx, dir_bytes.max(1), 8, false) }.cast();
    // SAFETY: reads `sbdir`.
    unsafe {
        seg_read_impl(
            seg,
            docmap.off + align8_u64(h.dictroot_off),
            dir_bytes,
            dir.cast(),
        )?
    };
    let mut rank = 0u64;
    for i in 0..nsb {
        // SAFETY: `i < nsb`.
        let r = unsafe { &*dir.add(i) };
        let prev_bad = if i > 0 {
            // SAFETY: `dir.add` is valid and properly aligned per caller contract.
            let p = unsafe { &*dir.add(i - 1) };
            r.id <= p.id || r.off < p.off + u64::from(p.len)
        } else {
            false
        };
        if r.id < h.sb_lo
            || r.id > h.sb_hi
            || prev_bad
            || !r.off.is_multiple_of(8)
            || r.nrows == 0
            || r.nrows > SIFT_COL_UNIT_MAX_ROWS
            || r.rank_base != rank
            || r.off + u64::from(r.len) > postings.len
        {
            return Err(seg_corrupt(format!(
                "SBDIR entry {i} (SB {} at {}, {} rows, rank {}) is out of order.",
                r.id, r.off, r.nrows, r.rank_base
            )));
        }
        rank += u64::from(r.nrows);
    }
    if rank != h.ndocs {
        return Err(seg_corrupt(format!(
            "SBDIR lists {rank} rows, the header {}.",
            h.ndocs
        )));
    }
    hdr_ref.sbdir = dir;
    Ok(hd)
}

pub(crate) unsafe fn cseg_open_impl(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
) -> Result<*mut SiftColSegmentC, SiftError> {
    // SAFETY: `entry` is valid.
    let er = unsafe { *entry };
    if er.kind != SIFT_SEG_IMMUTABLE {
        return Err(seg_corrupt("The segment is not immutable."));
    }
    if i32::from(er.format) < SIFT_COL_FORMAT_MIN_READ
        || i32::from(er.format) > SIFT_COL_FORMAT_MAX_READ
    {
        crate::guard::host_try(|eb| {
            // SAFETY: reports PG format mismatch error via `SIFT_HOST_TRY`.
            unsafe { sift_r3_format_error(index, i32::from(er.format), eb) }
        })?;
    }
    // SAFETY: switches to `mcxt` for segment allocation and header read.
    let old = unsafe { sift_r3_mcxt_switch(mcxt) };
    let res = (|| -> Result<*mut SiftColSegmentC, SiftError> {
        // SAFETY: allocates `SiftColSegment` and `SegPriv` in `mcxt`.
        let seg: *mut SiftColSegmentC =
            unsafe { host_alloc(mcxt, size_of::<SiftColSegmentC>(), 8, true) }.cast();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        let pv: *mut SegPrivC = unsafe { host_alloc(mcxt, size_of::<SegPrivC>(), 8, true) }.cast();
        // SAFETY: `seg` is valid and properly aligned per caller contract.
        let sr = unsafe { &mut *seg };
        // SAFETY: `pv` is valid and properly aligned per caller contract.
        let pvr = unsafe { &mut *pv };
        sr.index = index;
        sr.entry = er;
        sr.mcxt = mcxt;
        sr.priv_ptr = pv;

        let mut used = 0u32;
        let mut hdr: *mut SiftSegHeaderDataC = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: reads segment header page.
            unsafe { sift_r3_seg_read_header_used(index, entry, &mut used, &mut hdr, eb) }
        })?;
        sr.hdr = hdr;
        // SAFETY: `hdr` is valid and properly aligned per caller contract.
        let h = unsafe { &*hdr };
        if h.seg_gen != er.seg_gen
            || h.ndocs != er.ndocs
            || h.ndocs == 0
            || h.sb_lo != er.sb_lo
            || h.sb_hi != er.sb_hi
            || h.sb_lo > h.sb_hi
            || h.live_npages == 0
            || h.dictroot_n == 0
            || h.dictroot_n > h.sb_hi - h.sb_lo + 1
            || h.nterms == 0
            || h.nterms > (SIFT_COL_MAX_COLS as u64)
        {
            return Err(seg_corrupt(format!(
                "Header (gen {}, {} rows, SBs {}-{}, {} units) does not match its directory entry.",
                h.seg_gen, h.ndocs, h.sb_lo, h.sb_hi, h.dictroot_n
            )));
        }
        // SAFETY: initializes stream reader.
        crate::guard::host_try(|eb| unsafe { sift_r3_sr_init(seg, eb) })?;
        let size = payload_bytes(sr.sr.npages);
        let secs = &h.sections;
        if secs[SIFT_SEC_POSTINGS].off != 0
            || secs[SIFT_SEC_DICT].off != secs[SIFT_SEC_POSTINGS].len
            || secs[SIFT_SEC_DICTIDX].off != secs[SIFT_SEC_DICT].off + secs[SIFT_SEC_DICT].len
            || secs[SIFT_SEC_DOCMAP].off != secs[SIFT_SEC_DICTIDX].off + secs[SIFT_SEC_DICTIDX].len
            || secs[SIFT_SEC_DOCMAP].off + secs[SIFT_SEC_DOCMAP].len > size
            || h.dictroot_off + u64::from(h.dictroot_n) * (size_of::<SiftColSBRefC>() as u64)
                > secs[SIFT_SEC_DOCMAP].len
        {
            return Err(seg_corrupt(format!(
                "Sections do not tile the {size}-byte stream."
            )));
        }
        crate::guard::host_try(|eb| {
            // SAFETY: attaches header mirror if present.
            unsafe { sift_rs_seg_mirror_attach(seg, used as usize, eb) }
        })?;

        let mut head: *const SegHeadC = if head_cached() {
            // SAFETY: checks backend head cache.
            unsafe { sift_cseg_head_find(index, entry.cast(), hdr.cast(), mcxt.cast()) }.cast()
        } else {
            ptr::null()
        };
        if head.is_null() {
            let mut cx: *mut HostMemCtx = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: creates small context under `mcxt`.
                unsafe {
                    sift_r3_mcxt_create(
                        mcxt,
                        c"sift cache segment head".as_ptr(),
                        true,
                        &mut cx,
                        eb,
                    )
                }
            })?;
            // SAFETY: parses head into `cx`.
            let hd = unsafe { head_read(seg, cx)? };
            // SAFETY: `hd` is valid and non-null per caller contract.
            unsafe { (*hd).mirror_sound = pvr.mirror_sound };
            if head_cached() {
                // SAFETY: stores parsed head into backend cache.
                unsafe {
                    sift_cseg_head_keep(index, entry.cast(), cx.cast(), hd.cast(), mcxt.cast())
                };
            }
            head = hd;
        }
        // SAFETY: `head` is valid and properly aligned per caller contract.
        let hr = unsafe { &*head };
        pvr.head = head.cast_mut();
        pvr.mirror_sound |= hr.mirror_sound;
        sr.schema = hr.schema;
        sr.nconn = hr.nconn;
        sr.ncut = hr.ncut;
        sr.cut = hr.cut;
        sr.conn = hr.conn;
        sr.nscope = hr.nscope;
        sr.scope = hr.scope;
        sr.scope_journals = hr.scope_journals;
        sr.nsb = h.dictroot_n;
        sr.sbdir = hr.sbdir;
        pvr.vers_at =
            align8(h.dictroot_off as usize) + (sr.nsb as usize) * size_of::<SiftColSBRefC>();
        if (pvr.vers_at as u64) > secs[SIFT_SEC_DOCMAP].len {
            return Err(seg_corrupt(
                "The DOCMAP section ends inside the unit directory.",
            ));
        }
        pvr.vers_len = (secs[SIFT_SEC_DOCMAP].len as usize) - pvr.vers_at;
        let min_vers = size_of::<VersHeaderC>() + (sr.nsb as usize) * size_of::<VersUnitC>();
        if pvr.vers_len > 0 && (er.format < SIFT_COL_FORMAT_VERS || pvr.vers_len < min_vers) {
            return Err(seg_corrupt(format!(
                "The DOCMAP section holds {} bytes after the unit directory, which is no version section of {} units (format 1.{}).",
                pvr.vers_len, sr.nsb, er.format
            )));
        }
        if (er.flags & SIFT_SEG_VERS) != 0 && pvr.vers_len == 0 {
            return Err(seg_corrupt(
                "The directory entry says the segment has unfrozen rows but it has no version section.",
            ));
        }
        // SAFETY: initializes `pv->live` and calls `sift_live_check`.
        crate::guard::host_try(|eb| unsafe { sift_r3_live_init_check(seg, eb) })?;
        let nterms = h.nterms as usize;
        // SAFETY: allocates per-leaf lazy cache arrays in `mcxt`.
        unsafe {
            pvr.dict = host_alloc(mcxt, nterms * size_of::<*mut SiftCDictC>(), 8, true).cast();
            pvr.stream_cx = host_alloc(mcxt, nterms * size_of::<*mut HostMemCtx>(), 8, true).cast();
            pvr.look = host_alloc(mcxt, nterms * size_of::<*mut DictLookC>(), 8, true).cast();
            pvr.look_checked = host_alloc(mcxt, nterms * size_of::<bool>(), 1, true).cast();
            pvr.zones = host_alloc(mcxt, nterms * size_of::<*mut ZoneArraysC>(), 8, true).cast();
        }
        Ok(seg)
    })();
    // SAFETY: always restores previous memory context even on error.
    unsafe { sift_r3_mcxt_switch(old) };
    res
}

pub(crate) unsafe fn cseg_close_impl(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    // SAFETY: releases pinned live page buffer if valid.
    crate::guard::host_try(|eb| unsafe { sift_r3_release_live_pin(seg, eb) })?;
    // SAFETY: releases stream dictionary contexts.
    unsafe { cseg_dict_release_impl(seg)? };
    // SAFETY: releases stream reader buffer pin.
    crate::guard::host_try(|eb| unsafe { sift_r3_sr_release(seg, eb) })
}

/// Pure C-ABI export for `sift_cseg_unit_lower_bound`.
///
/// # Safety
/// `seg` and `seg.sbdir` must be valid.
pub unsafe extern "C" fn sift_cseg_unit_lower_bound(seg: *const SiftColSegmentC, sb: u32) -> u32 {
    // SAFETY: `seg` and `seg.sbdir` are valid.
    let s = unsafe { &*seg };
    let nsb = s.nsb;
    if nsb == 0 {
        return 0;
    }
    // SAFETY: `s.sbdir` is valid and readable for the slice length.
    let dir = unsafe { core::slice::from_raw_parts(s.sbdir, nsb as usize) };
    let id0 = dir[0].id;
    let id_last = dir[(nsb - 1) as usize].id;
    if sb <= id0 {
        return 0;
    }
    if sb > id_last {
        return nsb;
    }
    let g = (u64::from(sb - id0) * u64::from(nsb - 1) / u64::from(id_last - id0)) as u32;
    let (mut lo, mut hi);
    let mut step = 1u32;
    if dir[g as usize].id < sb {
        lo = g + 1;
        while lo + step < nsb && dir[(lo + step - 1) as usize].id < sb {
            lo += step;
            step <<= 1;
        }
        hi = (lo + step).min(nsb);
    } else {
        hi = g;
        while hi >= step && dir[(hi - step) as usize].id >= sb {
            hi -= step;
            step <<= 1;
        }
        lo = if hi >= step { hi - step + 1 } else { 0 };
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if dir[mid as usize].id < sb {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Pure C-ABI export for `sift_cseg_unit_of_sb`.
///
/// # Safety
/// `seg` and `seg.sbdir` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_unit_of_sb(seg: *const SiftColSegmentC, sb: u32) -> u32 {
    // SAFETY: `seg` is valid.
    let s = unsafe { &*seg };
    if seg_is_keyed(&s.entry) {
        return SIFT_CUNIT_UNKNOWN;
    }
    // SAFETY: `seg` is valid.
    let u = unsafe { sift_cseg_unit_lower_bound(seg, sb) };
    // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
    if u < s.nsb && unsafe { (*s.sbdir.add(u as usize)).id } == sb {
        u
    } else {
        s.nsb
    }
}

/// Pure C-ABI export for `sift_cseg_units_len`.
///
/// # Safety
/// `seg` and `seg.hdr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cseg_units_len(seg: *const SiftColSegmentC) -> u64 {
    // SAFETY: `seg.hdr` is valid.
    unsafe { seg_sec_ref(&*seg, SIFT_SEC_POSTINGS).len }
}

/// Pure C-ABI export for `sift_cseg_unit_head_span`.
///
/// # Safety
/// `seg`, `off`, and `len` must be valid.
pub unsafe extern "C" fn sift_cseg_unit_head_span(
    seg: *const SiftColSegmentC,
    u: u32,
    off: *mut u64,
    len: *mut u64,
) {
    // SAFETY: `seg`, `off`, `len` are valid.
    unsafe {
        let s = &*seg;
        let r = &*s.sbdir.add(u as usize);
        *off = seg_sec_ref(s, SIFT_SEC_POSTINGS).off + r.off;
        *len = u64::from(r.len).min(SIFT_COL_UNIT_HEAD);
    }
}

pub(crate) unsafe fn cseg_unit_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    len_out: *mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: `seg`, `seg.priv_ptr`, `seg.sbdir` are valid.
    let s = unsafe { &*seg };
    let pv = s.priv_ptr;
    // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
    let r = unsafe { &*s.sbdir.add(u as usize) };
    // SAFETY: ensures unit buffer room.
    unsafe { cseg_unit_room_impl(seg, pv, r.len)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
    let off = unsafe { seg_sec_ref(s, SIFT_SEC_POSTINGS).off } + r.off;
    // SAFETY: reads unit bytes and zeroes padding.
    unsafe {
        let buf = (*pv).unitbuf;
        seg_read_impl(seg, off, r.len as usize, buf)?;
        ptr::write_bytes(buf.add(r.len as usize), 0, SIFT_COL_PAD);
        *len_out = r.len;
        Ok(buf)
    }
}

pub(crate) unsafe fn cseg_unit_fill_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    off: u32,
    len: u32,
) -> Result<(), SiftError> {
    // SAFETY: `seg`, `seg.priv_ptr`, `seg.sbdir` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.priv_ptr` is valid and properly aligned per caller contract.
    let pv = unsafe { &*s.priv_ptr };
    // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
    let r = unsafe { &*s.sbdir.add(u as usize) };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `seg_sec_ref`.
    let stream_off = unsafe { seg_sec_ref(s, SIFT_SEC_POSTINGS).off } + r.off + u64::from(off);
    // SAFETY: reads chunk bytes into `unitbuf + off` and zeroes tail pad.
    unsafe {
        seg_read_impl(seg, stream_off, len as usize, pv.unitbuf.add(off as usize))?;
        ptr::write_bytes(pv.unitbuf.add(r.len as usize), 0, SIFT_COL_PAD);
    }
    Ok(())
}

pub(crate) unsafe fn cseg_unit_head_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    len_out: *mut u32,
    avail_out: *mut u32,
) -> Result<*const u8, SiftError> {
    // SAFETY: `seg`, `seg.priv_ptr`, `seg.sbdir` are valid.
    let s = unsafe { &*seg };
    let pv = s.priv_ptr;
    // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
    let r = unsafe { &*s.sbdir.add(u as usize) };
    // SAFETY: ensures unit buffer room.
    unsafe { cseg_unit_room_impl(seg, pv, r.len)? };
    let mut off = 0u64;
    let mut n = 0u64;
    // SAFETY: computes head span.
    unsafe { sift_cseg_unit_head_span(seg, u, &mut off, &mut n) };
    let mut avail = n as u32;
    // SAFETY: `pv` is valid and non-null per caller contract.
    let buf = unsafe { (*pv).unitbuf };
    // SAFETY: reads initial head bytes.
    unsafe { seg_read_impl(seg, off, avail as usize, buf)? };
    // SAFETY: `s.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*s.schema).ncols };
    while avail < r.len {
        // SAFETY: checks whether unit header/directory extends past `avail`.
        let need = unsafe { sift_cunit_head_need(buf, avail, r.len, ncols) };
        if need == 0 {
            break;
        }
        // SAFETY: reads remaining header bytes.
        unsafe { cseg_unit_fill_impl(seg, u, avail, need - avail)? };
        avail = need;
    }
    if avail == r.len {
        // SAFETY: zeroes trailing SIMD pad.
        unsafe { ptr::write_bytes(buf.add(r.len as usize), 0, SIFT_COL_PAD) };
    }
    // SAFETY: writes outputs.
    unsafe {
        *len_out = r.len;
        *avail_out = avail;
    }
    Ok(buf)
}

pub(crate) unsafe fn cseg_unit_view_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    v: *mut SiftCUnitViewC,
) -> Result<bool, SiftError> {
    let mut len = 0u32;
    let mut avail = 0u32;
    // SAFETY: reads unit head.
    let rec = unsafe { cseg_unit_head_impl(seg, u, &mut len, &mut avail)? };
    // SAFETY: parses unit head.
    let ok = unsafe { sift_cunit_parse_head(rec, avail, len, (*seg).schema, v) };
    // SAFETY: `v` is valid and non-null per caller contract.
    if !ok || unsafe { (*v).nrows != (*(*seg).sbdir.add(u as usize)).nrows } {
        return Ok(false);
    }
    // SAFETY: wires `v.fill` to C `SIFT_RS_CALL` trampoline.
    unsafe { sift_r3_set_unit_view_fill(v, seg, u) };
    Ok(true)
}

pub(crate) unsafe fn unit_stored_dirty(
    seg: *mut SiftColSegmentC,
    u: u32,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` and `seg.hdr` are valid.
    let s = unsafe { &*seg };
    // SAFETY: `s.hdr` is valid and non-null per caller contract.
    let sb_lo = unsafe { (*s.hdr).sb_lo };
    // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
    if u >= s.nsb || unsafe { (*s.sbdir.add(u as usize)).id } < sb_lo {
        let id = if u < s.nsb {
            // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
            unsafe { (*s.sbdir.add(u as usize)).id }
        } else {
            0
        };
        return Err(seg_corrupt(format!(
            "Unit {u} of {} (SB {id}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
            s.nsb
        )));
    }
    // SAFETY: `s.sbdir.add` is valid and within bounds per caller contract.
    let idx = unsafe { (*s.sbdir.add(u as usize)).id } - sb_lo;
    let mut b = 0u8;
    crate::guard::host_try(|eb| {
        // SAFETY: reads dirty byte from LIVE page.
        unsafe { sift_r3_live_byte_kept(seg, idx / 8, &mut b, eb) }
    })?;
    Ok(((b >> (idx % 8)) & 1) != 0)
}

pub(crate) unsafe fn unit_dirty_impl(seg: *mut SiftColSegmentC, u: u32) -> Result<bool, SiftError> {
    // SAFETY: checks DV unit overlay first.
    if !unsafe { sift_r3_dv_bits(seg, u) }.is_null() {
        return Ok(true);
    }
    // SAFETY: checks stored dirty bit.
    unsafe { unit_stored_dirty(seg, u) }
}

pub(crate) unsafe fn cseg_live_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    bits: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: `seg` is valid.
    let s = unsafe { &*seg };
    if u >= s.nsb {
        return Err(seg_corrupt(format!(
            "Unit {u} of {} is not a unit of this segment.",
            s.nsb
        )));
    }
    // SAFETY: reads DV bits BEFORE stored liveness (ordering invariant with fold).
    let dv_bits = unsafe { sift_r3_dv_bits(seg, u) };
    // SAFETY: `s.sbdir.add` is valid and properly aligned per caller contract.
    let r = unsafe { &*s.sbdir.add(u as usize) };
    let n = r.nrows;
    let nw = crate::r3_f1_bm_ffi::seg::net::col_nwords(n) as u32;
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `unit_stored_dirty`.
    if unsafe { unit_stored_dirty(seg, u)? } {
        crate::guard::host_try(|eb| {
            // SAFETY: reads live bits from LIVE pages.
            unsafe { sift_r3_live_bits(seg, r.rank_base, n, bits, nw, eb) }
        })?;
    } else {
        // SAFETY: `bits` has `nw` words.
        unsafe {
            let sl = core::slice::from_raw_parts_mut(bits, nw as usize);
            sl.fill(0);
            let full = (n / 64) as usize;
            for w in sl.iter_mut().take(full) {
                *w = u64::MAX;
            }
            if !n.is_multiple_of(64) {
                sl[full] = (1u64 << (n % 64)) - 1;
            }
        }
    }
    if !dv_bits.is_null() {
        // SAFETY: `dv_bits` has `nw` words.
        unsafe {
            for w in 0..(nw as usize) {
                *bits.add(w) &= !*dv_bits.add(w);
            }
        }
    }
    if !n.is_multiple_of(64) {
        // SAFETY: last partial word is at index `n / 64 < nw`; clear unused trailing bits.
        unsafe {
            *bits.add((n / 64) as usize) &= (1u64 << (n % 64)) - 1;
        }
    }
    Ok(())
}
