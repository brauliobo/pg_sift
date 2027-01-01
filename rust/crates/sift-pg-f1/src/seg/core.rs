pub use crate::abi::bm::SIFT_COL_FORMAT_CONN;
use crate::abi::bm::{
    SIFT_COL_CUT_MAX, SIFT_COL_FORMAT_CONTAIN, SIFT_COL_FORMAT_KEYED, SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SCOPEKEY,
    SIFT_COL_FORMAT_TWOHOP, SIFT_COL_FORMAT_VERS, SIFT_COL_FORMAT_WIDE, SIFT_COL_MAX_COLS, SIFT_SCOPE_JOURNALS,
    SIFT_SCOPE_MAX, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEG_CUTREC,
    SIFT_SEG_IMMUTABLE, SIFT_SEG_KEYED, SIFT_SEG_SCOPE, SIFT_SEG_VERS, SiftColSBRefC, SiftConnStampC,
    SiftSegHeaderDataC, VersHeaderC, VersUnitC, sift_r3_mcxt_create,
};
pub use crate::abi::consts_shared::{SIFT_COL_FORMAT_MAX_READ, SIFT_COL_FORMAT_MIN_READ};
use crate::bm25::SiftSegEntry;
use crate::common::{align8, align8_u64};
use crate::core::unit::sift_cunit_head_need;
use crate::core::unit_read::sift_cunit_parse_head;
use crate::core::{SIFT_COL_UNIT_MAX_ROWS, SiftCUnitViewC};
use crate::host::{sift_cseg_head_find, sift_cseg_head_keep};
use crate::lane::live::CSiftLiveBridge;
use crate::lane::live2::live_check;
use crate::seg::dict::cseg_dict_release;
use crate::seg::segment::Segment;
use crate::seg::unitbuf::unit_room;
use crate::seg::verify::{mirror_attach, mirror_copy};
use crate::seg::{
    SIFT_COL_PAD, SegHeadC, SegLeaf, SegPriv, SiftColSegmentC, as_cells, head_cached, payload_bytes, seg_corrupt,
    seg_hdrlen, seg_sec_ref,
};
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::buf::release_buffer;
use sift_pg_base::pg::{McxtOps, McxtRef};
pub const SIFT_COL_UNIT_HEAD: u64 = 2048;
pub use crate::consts::SIFT_CUNIT_UNKNOWN;
use crate::consts::{SEG_CUT_MAGIC, SEG_STAMPS_JOURNALS_MAGIC, SEG_STAMPS_MAGIC};
/// C-ABI mirror of `SiftSrRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftSrRangeC {
    pub off: u64,
    pub len: u64,
}
use crate::table::col::api::{sift_cschema_nconn, sift_cschema_nscope, sift_cschema_parse};
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_seg_flip_at: u64;
    #[cfg(feature = "testing")]
    static mut sift_test_seg_flip_mask: u8;
}
pub(crate) use crate::leaf::segment_callbacks::{
    sift_r3_dir_copy, sift_r3_dir_read, sift_r3_dir_segs, sift_r3_dir_set_nsegs, sift_r3_live_dirty_scan,
    sift_r3_live_ndead, sift_r3_sr_read_ranges,
};
use crate::leaf::segment_callbacks::{
    sift_r3_dv_bits, sift_r3_format_error, sift_r3_live_bits, sift_r3_live_byte_kept, sift_r3_seg_read_header_used,
    sift_r3_set_unit_view_fill, sift_r3_sr_get_copy, sift_r3_sr_init, sift_r3_sr_release,
};
#[inline]
fn seg_is_keyed(e: &SiftSegEntry) -> bool {
    (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED
}
#[inline]
pub(crate) fn seg_is_scope(e: &SiftSegEntry) -> bool {
    (e.flags & SIFT_SEG_SCOPE) != 0
}
pub(crate) fn seg_read_stream(seg: Segment<'_>, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
    // SAFETY: `seg` is an open segment, and `dst` is valid for `dst.len()` bytes.
    unsafe { sift_r3_sr_get_copy(seg.as_ptr(), off, dst.len(), dst.as_mut_ptr())? };
    #[cfg(feature = "testing")]
    // SAFETY: test fault-injection globals on backend thread.
    unsafe {
        let corrupt_at = sift_test_seg_flip_at;
        if corrupt_at != u64::MAX && corrupt_at >= off && (corrupt_at - off) < (dst.len() as u64) {
            dst[(corrupt_at - off) as usize] ^= sift_test_seg_flip_mask;
        }
    }
    Ok(())
}
pub(crate) fn seg_read(seg: Segment<'_>, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
    if head_cached() && mirror_copy(seg, off, dst)? {
        return Ok(());
    }
    seg_read_stream(seg, off, dst)
}
pub(crate) unsafe fn seg_read_impl(
    seg: *mut SiftColSegmentC,
    off: u64,
    len: usize,
    dst: *mut u8,
) -> Result<(), SiftError> {
    // SAFETY: caller passes an open segment and a writable buffer of `len` bytes.
    seg_read(unsafe { Segment::from_raw(seg) }, off, unsafe { opt_slice_mut(dst, len) })
}
fn read_tail_u32_pair(schema: &[u8], end: &mut usize, missing_msg: &str) -> Result<(u32, u32), SiftError> {
    if *end < 8 {
        return Err(seg_corrupt(missing_msg));
    }
    *end -= 8;
    let e = *end;
    let t0 = u32::from_ne_bytes([schema[e], schema[e + 1], schema[e + 2], schema[e + 3]]);
    let t1 = u32::from_ne_bytes([schema[e + 4], schema[e + 5], schema[e + 6], schema[e + 7]]);
    Ok((t0, t1))
}
fn head_stamps(seg: &SiftColSegmentC, hd: &mut SegHeadC, schema: &[u8], mut end: usize) -> Result<usize, SiftError> {
    unsafe {
        let nconn = sift_cschema_nconn(hd.schema) as usize;
        let nscope = sift_cschema_nscope(hd.schema) as usize;
        let (tail0, tail1) =
            read_tail_u32_pair(schema, &mut end, "The schema section of a segment with derived leaves has no stamps.")?;
        let journals = tail1 == SEG_STAMPS_JOURNALS_MAGIC;
        if journals && (i32::from(seg.entry.format) < i32::from(SIFT_COL_FORMAT_TWOHOP) || end < nscope * 4) {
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
        hd.nconn = nconn as i32;
        hd.nscope = nscope as i32;
        if nconn > 0 {
            sift_pg_base::guard::copy_opt(
                schema.as_ptr().add(end),
                hd.conn.as_mut_ptr().cast::<u8>(),
                nconn * stamp_sz,
            );
            end += nconn * stamp_sz;
        }
        for (s, &cnt) in counts.iter().enumerate().take(nscope) {
            let c = cnt as usize;
            sift_pg_base::guard::copy_opt(
                schema.as_ptr().add(end),
                hd.scope[s].as_mut_ptr().cast::<u8>(),
                c * stamp_sz,
            );
            hd.scope_journals[s] = c as i32;
            end += c * stamp_sz;
        }
        Ok(start)
    }
}
fn head_cut(hd: &mut SegHeadC, schema: &[u8], mut end: usize) -> Result<(), SiftError> {
    let (tail0, tail1) =
        read_tail_u32_pair(schema, &mut end, "The schema section of a segment cut by a key has no record of the cut.")?;
    if tail1 != SEG_CUT_MAGIC || tail0 < 1 || (tail0 as usize) > SIFT_COL_CUT_MAX || end < (tail0 as usize) * 2 {
        return Err(seg_corrupt(
            "The schema section of a segment cut by a key has no record of the leaves it is cut by.",
        ));
    }
    end -= (tail0 as usize) * 2;
    hd.ncut = tail0 as i32;
    let ncols = unsafe { (&*hd.schema).ncols_raw() };
    for i in 0..(tail0 as usize) {
        let o = end + i * 2;
        let lf = i16::from_ne_bytes([schema[o], schema[o + 1]]);
        if lf < 0 || c_int::from(lf) >= ncols {
            return Err(seg_corrupt(format!("The segment is cut by leaf {lf}, the schema has {ncols}.")));
        }
        hd.cut[i] = c_int::from(lf);
    }
    Ok(())
}
unsafe fn head_read(seg: *mut SiftColSegmentC, cx: *mut HostMemCtx) -> Result<*mut SegHeadC, SiftError> {
    unsafe {
        let sr = &*seg;
        let h = &*sr.hdr;
        let docmap = h.sections[SIFT_SEC_DOCMAP];
        let postings = h.sections[SIFT_SEC_POSTINGS];
        let hdrlen = seg_hdrlen(h);
        let hd: *mut SegHeadC = host_alloc(cx, size_of::<SegHeadC>(), 8, true).cast();
        let hcopy: *mut SiftSegHeaderDataC = host_alloc(cx, hdrlen, 8, false).cast();
        sift_pg_base::guard::copy_opt(sr.hdr.cast::<u8>(), hcopy.cast::<u8>(), hdrlen);
        let hdr_ref = &mut *hd;
        hdr_ref.hdrlen = hdrlen;
        hdr_ref.hdr = hcopy;
        let slen = h.dictroot_off as usize;
        let mut schema_buf = vec![0u8; slen];
        seg_read_impl(seg, docmap.off, slen, schema_buf.as_mut_ptr())?;
        let sc = sift_cschema_parse(cx, schema_buf.as_ptr().cast(), slen);
        if sc.is_null() || (&*sc).ncols_raw() as u64 != h.nterms {
            return Err(seg_corrupt(format!("The schema section is not a schema of {} leaves.", h.nterms)));
        }
        hdr_ref.schema = sc;
        let scr = &*sc;
        for (flag, min_fmt, what) in [
            (scr.wide, i32::from(SIFT_COL_FORMAT_WIDE), "wide leaves"),
            (scr.connected, SIFT_COL_FORMAT_CONN as i32, "connection flags"),
            (scr.scoped, i32::from(SIFT_COL_FORMAT_SCOPE), "a derived scope key"),
            (scr.coded, i32::from(SIFT_COL_FORMAT_SCOPEKEY), "a coded scope key"),
            (scr.contain, i32::from(SIFT_COL_FORMAT_CONTAIN), "containment lanes"),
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
            rem_slen = head_stamps(sr, hdr_ref, &schema_buf, rem_slen)?;
        }
        if (sr.entry.flags & SIFT_SEG_CUTREC) != 0 {
            head_cut(hdr_ref, &schema_buf, rem_slen)?;
        }
        drop(schema_buf);
        let nsb = h.dictroot_n as usize;
        let dir_bytes = nsb * size_of::<SiftColSBRefC>();
        let dir: *mut SiftColSBRefC = host_alloc(cx, dir_bytes.max(1), 8, false).cast();
        seg_read_impl(seg, docmap.off + align8_u64(h.dictroot_off), dir_bytes, dir.cast())?;
        let dir_sl = opt_slice(dir, nsb);
        let mut rank = 0u64;
        for (i, r) in dir_sl.iter().enumerate() {
            let prev_bad = if i > 0 {
                let p = &dir_sl[i - 1];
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
            return Err(seg_corrupt(format!("SBDIR lists {rank} rows, the header {}.", h.ndocs)));
        }
        hdr_ref.sbdir = dir;
        Ok(hd)
    }
}
pub(crate) unsafe fn cseg_open_impl(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    mcxt: *mut HostMemCtx,
) -> Result<*mut SiftColSegmentC, SiftError> {
    unsafe {
        let er = *entry;
        if er.kind != SIFT_SEG_IMMUTABLE {
            return Err(seg_corrupt("The segment is not immutable."));
        }
        if i32::from(er.format) < SIFT_COL_FORMAT_MIN_READ || i32::from(er.format) > SIFT_COL_FORMAT_MAX_READ {
            sift_r3_format_error(index, i32::from(er.format))?;
        }
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
        let res = (|| -> Result<*mut SiftColSegmentC, SiftError> {
            let seg: *mut SiftColSegmentC = host_alloc(mcxt, size_of::<SiftColSegmentC>(), 8, true).cast();
            let pv: *const SegPriv<'static> = McxtRef::from_raw(mcxt).alloc(SegPriv::default())?;
            let (sr, pvr) = (&mut *seg, &*pv);
            sr.index = index;
            sr.entry = er;
            sr.mcxt = mcxt;
            sr.set_state(pvr);
            let (hdr, used) = sift_r3_seg_read_header_used(index, entry)?;
            sr.hdr = hdr;
            let h = &*hdr;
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
            sift_r3_sr_init(seg)?;
            let size = payload_bytes(sr.npages());
            let secs = &h.sections;
            if secs[SIFT_SEC_POSTINGS].off != 0
                || secs[SIFT_SEC_DICT].off != secs[SIFT_SEC_POSTINGS].len
                || secs[SIFT_SEC_DICTIDX].off != secs[SIFT_SEC_DICT].off + secs[SIFT_SEC_DICT].len
                || secs[SIFT_SEC_DOCMAP].off != secs[SIFT_SEC_DICTIDX].off + secs[SIFT_SEC_DICTIDX].len
                || secs[SIFT_SEC_DOCMAP].off + secs[SIFT_SEC_DOCMAP].len > size
                || h.dictroot_off + u64::from(h.dictroot_n) * (size_of::<SiftColSBRefC>() as u64)
                    > secs[SIFT_SEC_DOCMAP].len
            {
                return Err(seg_corrupt(format!("Sections do not tile the {size}-byte stream.")));
            }
            mirror_attach(Segment::from_raw(seg), used as usize)?;
            let mut head: *const SegHeadC = if head_cached() {
                sift_cseg_head_find(index.cast(), entry.cast(), hdr.cast(), mcxt).cast()
            } else {
                ptr::null()
            };
            if head.is_null() {
                let cx: *mut HostMemCtx = sift_r3_mcxt_create(mcxt, c"sift cache segment head", true)?;
                let hd = head_read(seg, cx)?;
                (*hd).mirror_sound.set(pvr.mirror_sound.get());
                if head_cached() {
                    sift_cseg_head_keep(index.cast(), entry.cast(), cx, hd.cast(), mcxt);
                }
                head = hd;
            }
            let hr = &*head;
            pvr.head.set(Some(hr));
            pvr.mirror_sound.set(pvr.mirror_sound.get() | hr.mirror_sound.get());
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
            pvr.vers_at.set(align8(h.dictroot_off as usize) + (sr.nsb as usize) * size_of::<SiftColSBRefC>());
            if (pvr.vers_at.get() as u64) > secs[SIFT_SEC_DOCMAP].len {
                return Err(seg_corrupt("The DOCMAP section ends inside the unit directory."));
            }
            pvr.vers_len.set((secs[SIFT_SEC_DOCMAP].len as usize) - pvr.vers_at.get());
            let min_vers = size_of::<VersHeaderC>() + (sr.nsb as usize) * size_of::<VersUnitC>();
            if pvr.vers_len.get() > 0 && (er.format < SIFT_COL_FORMAT_VERS || pvr.vers_len.get() < min_vers) {
                return Err(seg_corrupt(format!(
                    "The DOCMAP section holds {} bytes after the unit directory, which is no version section of {} units (format 1.{}).",
                    pvr.vers_len.get(),
                    sr.nsb,
                    er.format
                )));
            }
            if (er.flags & SIFT_SEG_VERS) != 0 && pvr.vers_len.get() == 0 {
                return Err(seg_corrupt(
                    "The directory entry says the segment has unfrozen rows but it has no version section.",
                ));
            }
            pvr.live.set(CSiftLiveBridge {
                index: sr.index,
                generation: sr.entry.seg_gen,
                first: h.live_first,
                npages: h.live_npages,
                nsb: h.sb_hi - h.sb_lo + 1,
                _pad: 0,
                nbits: h.ndocs,
            });
            live_check(&pvr.live.get())?;
            let nterms = h.nterms as usize;
            pvr.leaves.set(as_cells(McxtRef::from_raw(mcxt).alloc_slice(&vec![SegLeaf::default(); nterms])?));
            Ok(seg)
        })();
        drop(_old_mcxt);
        res
    }
}
/// What the segment keeps for leaf `col`.
///
pub(crate) unsafe fn cseg_close_impl(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    unsafe {
        release_buffer((*seg).state().live_pin.replace(INVALID_BUFFER));
        cseg_dict_release(crate::seg::segment::Segment::from_raw(seg))?;
        {
            sift_r3_sr_release(seg);
            Ok(())
        }
    }
}
fn unit_lower_bound(dir: &[crate::abi::bm::SiftColSBRefC], sb: u32) -> u32 {
    let nsb = dir.len() as u32;
    if nsb == 0 {
        return 0;
    }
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
    lo + dir[lo as usize..hi as usize].partition_point(|e| e.id < sb) as u32
}
pub unsafe fn sift_cseg_unit_lower_bound(s: &SiftColSegmentC, sb: u32) -> u32 {
    // SAFETY: `s` has `s.nsb` units.
    unit_lower_bound(unsafe { crate::guard::opt_slice(s.sbdir, s.nsb as usize) }, sb)
}
pub(crate) fn unit_of_sb(seg: crate::seg::segment::Segment<'_>, sb: u32) -> u32 {
    if seg_is_keyed(&seg.entry) {
        return SIFT_CUNIT_UNKNOWN;
    }
    let dir = seg.units();
    let u = unit_lower_bound(dir, sb);
    if dir.get(u as usize).is_some_and(|e| e.id == sb) { u } else { seg.nsb }
}
pub unsafe fn sift_cseg_unit_of_sb(seg: *const SiftColSegmentC, sb: u32) -> u32 {
    // SAFETY: the caller passes an open segment.
    unit_of_sb(unsafe { crate::seg::segment::Segment::from_raw(seg) }, sb)
}
pub unsafe extern "C" fn sift_cseg_units_len(seg: *const SiftColSegmentC) -> u64 {
    unsafe { seg_sec_ref(&*seg, SIFT_SEC_POSTINGS).len }
}
pub(crate) fn unit_head_span(seg: Segment<'_>, u: u32) -> (u64, u64) {
    let r = &seg.units()[u as usize];
    (seg.section(SIFT_SEC_POSTINGS).off + r.off, u64::from(r.len).min(SIFT_COL_UNIT_HEAD))
}
pub(crate) fn cseg_unit(seg: Segment<'_>, u: u32) -> Result<(*const u8, u32), SiftError> {
    let pv = seg.state();
    let r = seg.units()[u as usize];
    // SAFETY: `seg.mcxt` is live; `unit_room` ensures `pv.unitbuf` has `r.len + SIFT_COL_PAD` bytes.
    unsafe {
        unit_room(seg.mcxt, pv, r.len)?;
        let off = seg.section(SIFT_SEC_POSTINGS).off + r.off;
        let buf = pv.unitbuf.get();
        seg.read(off, opt_slice_mut(buf, r.len as usize))?;
        sift_pg_base::zero::zero_slice(buf.add(r.len as usize), SIFT_COL_PAD);
        Ok((buf, r.len))
    }
}
pub(crate) fn cseg_unit_fill(seg: Segment<'_>, u: u32, off: u32, len: u32) -> Result<(), SiftError> {
    let pv = seg.state();
    let r = &seg.units()[u as usize];
    let stream_off = seg.section(SIFT_SEC_POSTINGS).off + r.off + u64::from(off);
    // SAFETY: `pv.unitbuf` was sized by `cseg_unit_head` for `r.len + SIFT_COL_PAD` bytes.
    unsafe {
        seg.read(stream_off, opt_slice_mut(pv.unitbuf.get().add(off as usize), len as usize))?;
        sift_pg_base::zero::zero_slice(pv.unitbuf.get().add(r.len as usize), SIFT_COL_PAD);
    }
    Ok(())
}
pub(crate) fn cseg_unit_head(seg: Segment<'_>, u: u32) -> Result<(*const u8, u32, u32), SiftError> {
    let pv = seg.state();
    let r = seg.units()[u as usize];
    let (off, n) = unit_head_span(seg, u);
    let mut avail = n as u32;
    let ncols = seg.columns().len() as c_int;
    // SAFETY: `seg.mcxt` is live; `unit_room` ensures `pv.unitbuf` has `r.len + SIFT_COL_PAD` bytes.
    unsafe {
        unit_room(seg.mcxt, pv, r.len)?;
        let buf = pv.unitbuf.get();
        seg.read(off, opt_slice_mut(buf, avail as usize))?;
        loop {
            if avail >= r.len {
                break;
            }
            let need = sift_cunit_head_need(buf, avail, r.len, ncols);
            if need == 0 {
                break;
            }
            cseg_unit_fill(seg, u, avail, need - avail)?;
            avail = need;
        }
        if avail == r.len {
            sift_pg_base::zero::zero_slice(buf.add(r.len as usize), SIFT_COL_PAD);
        }
        Ok((buf, r.len, avail))
    }
}
pub(crate) fn cseg_unit_view(seg: Segment<'_>, u: u32, v: &mut SiftCUnitViewC) -> Result<bool, SiftError> {
    let (rec, len, avail) = cseg_unit_head(seg, u)?;
    // SAFETY: `rec` holds `avail` bytes of `len`; `seg.schema` is valid.
    let ok = unsafe { sift_cunit_parse_head(rec, avail, len, seg.schema, v) };
    if !ok || v.nrows != seg.units()[u as usize].nrows {
        return Ok(false);
    }
    // SAFETY: `v` and `seg` are valid for the unit view lifetime.
    unsafe { sift_r3_set_unit_view_fill(v, seg.as_ptr(), u) };
    Ok(true)
}
pub(crate) fn unit_stored_dirty(seg: Segment<'_>, u: u32) -> Result<bool, SiftError> {
    let sb_lo = seg.header().sb_lo;
    let dir = seg.units();
    if u >= seg.nsb || dir[u as usize].id < sb_lo {
        let id = if u < seg.nsb { dir[u as usize].id } else { 0 };
        return Err(seg_corrupt(format!(
            "Unit {u} of {} (SB {id}, the segment's SBs start at {sb_lo}) is not a unit of this segment.",
            seg.nsb
        )));
    }
    let idx = dir[u as usize].id - sb_lo;
    // SAFETY: `seg` is an open segment.
    let b = unsafe { sift_r3_live_byte_kept(seg.as_ptr(), idx / 8)? };
    Ok(((b >> (idx % 8)) & 1) != 0)
}
pub(crate) fn unit_dirty(seg: Segment<'_>, u: u32) -> Result<bool, SiftError> {
    // SAFETY: `seg` is an open segment.
    if !unsafe { sift_r3_dv_bits(seg.as_ptr(), u) }.is_null() {
        return Ok(true);
    }
    unit_stored_dirty(seg, u)
}
pub(crate) fn cseg_live(seg: Segment<'_>, u: u32, bits: &mut [u64]) -> Result<(), SiftError> {
    if u >= seg.nsb {
        return Err(seg_corrupt(format!("Unit {u} of {} is not a unit of this segment.", seg.nsb)));
    }
    // SAFETY: `seg` is an open segment.
    let dv_bits = unsafe { sift_r3_dv_bits(seg.as_ptr(), u) };
    let r = &seg.units()[u as usize];
    let n = r.nrows;
    let nw = crate::seg::net::col_nwords(n);
    if unit_stored_dirty(seg, u)? {
        // SAFETY: `seg` is open and `bits` has at least `nw` words.
        unsafe { sift_r3_live_bits(seg.as_ptr(), r.rank_base, n, bits.as_mut_ptr(), nw as u32)? };
    } else {
        let sl = &mut bits[..nw];
        sl.fill(0);
        let full = (n / 64) as usize;
        for w in sl.iter_mut().take(full) {
            *w = u64::MAX;
        }
        if !n.is_multiple_of(64) {
            sl[full] = (1u64 << (n % 64)) - 1;
        }
    }
    let sl = &mut bits[..nw];
    if !dv_bits.is_null() {
        // SAFETY: `dv_bits` has at least `nw` words when non-null.
        for (b, &dv) in sl.iter_mut().zip(unsafe { opt_slice(dv_bits, nw) }) {
            *b &= !dv;
        }
    }
    if !n.is_multiple_of(64) {
        sl[(n / 64) as usize] &= (1u64 << (n % 64)) - 1;
    }
    Ok(())
}
