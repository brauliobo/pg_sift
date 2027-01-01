use crate::abi::bm::{
    BLCKSZ, DICT_BLOCKS, DICT_LOOKUP, SEG_CUT_MAGIC, SEG_HDR_EXTENTS_OFF, SEG_STAMPS_JOURNALS_MAGIC, SEG_STAMPS_MAGIC,
    SIFT_CGORD_ROWS_FINE, SIFT_COL_FORMAT_ADDRPACK, SIFT_COL_FORMAT_CONN, SIFT_COL_FORMAT_CONTAIN,
    SIFT_COL_FORMAT_COUNT, SIFT_COL_FORMAT_DICTIDX, SIFT_COL_FORMAT_DICTPACK, SIFT_COL_FORMAT_ENDORD,
    SIFT_COL_FORMAT_EXACTSLOT, SIFT_COL_FORMAT_EXCEPT, SIFT_COL_FORMAT_FINEORD, SIFT_COL_FORMAT_GORDER,
    SIFT_COL_FORMAT_GROUPORD, SIFT_COL_FORMAT_HASH, SIFT_COL_FORMAT_HEADS, SIFT_COL_FORMAT_HLL, SIFT_COL_FORMAT_KEYED,
    SIFT_COL_FORMAT_KTAB, SIFT_COL_FORMAT_MEASLEN, SIFT_COL_FORMAT_ORDLAYOUT, SIFT_COL_FORMAT_PACKED,
    SIFT_COL_FORMAT_POINTTID, SIFT_COL_FORMAT_PRESENCE, SIFT_COL_FORMAT_ROOT, SIFT_COL_FORMAT_RUNL,
    SIFT_COL_FORMAT_RUNS, SIFT_COL_FORMAT_SCOPE, SIFT_COL_FORMAT_SCOPEKEY, SIFT_COL_FORMAT_SEEKORD,
    SIFT_COL_FORMAT_SETS, SIFT_COL_FORMAT_TABFIRST, SIFT_COL_FORMAT_TEXTORD, SIFT_COL_FORMAT_TEXTPERM,
    SIFT_COL_FORMAT_TWOHOP, SIFT_PAGE_PAYLOAD, SIFT_SCOPE_MAX, SIFT_SEC_DICT, SIFT_SEC_DICTIDX, SIFT_SEC_DOCMAP,
    SIFT_SEC_POSTINGS, SIFT_SEG_BYKEY, SIFT_SEG_BYTID, SIFT_SEG_CUTREC, SIFT_SEG_IMMUTABLE, SIFT_SEG_KEYED,
    SIFT_SEG_LSTATS, SIFT_SEG_VERS, SiftColSBRefC, SiftConnStampC, SiftSectionRefC, SiftSegHeaderDataC,
    sift_r3_fill_scope_journals, sift_r3_fill_scope_stamp, sift_r3_fill_stamp, sift_r3_mcxt_current, sift_r3_si_init,
    sift_r3_sw_finish, sift_r3_sw_write,
};
use crate::bm25::SiftSegEntry;
use crate::common::{align8, corrupt_err};
use crate::core::f1_limit;
use crate::leaf::pg;
use crate::seg_write::dict::segw_write_dicts;
use crate::seg_write::points::{segw_build_points, segw_free_points, segw_put8, segw_rooted_ok};
use crate::seg_write::summary::{segw_write_vers, segw_write_zones};
use crate::seg_write::types::sift_colw_bytes;
use crate::seg_write::{CDICT_LOOKUP_MIN, ColSegWriter, MirrorPiece, MirrorPrio, segw_sw_pad8};
use crate::table::col::api::{cschema_serialize_vec, sift_cschema_nconn, sift_cschema_nscope};
use crate::table::col::gorder::meta::sift_cgord_rows;
use crate::table::col::ktab::sift_ktab_finish;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f1_store::mirror::{MIRROR_HEAD, MIRROR_RANGE, MirrorRange, seal_mirror};
use sift_host::SiftError;

use sift_pg_base::zero::FromZeros;
const LST_SHARE_DIV: i64 = 33;
const SEG_MIRROR_BYTES: i64 = 6144;
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_cut_record: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
#[inline]
fn cut_record_enabled() -> bool {
    #[cfg(feature = "testing")]
    {
        sift_test_col_cut_record.load(core::sync::atomic::Ordering::Relaxed) == 0
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}
#[inline]
fn cut_flags_enabled() -> bool {
    #[cfg(feature = "testing")]
    {
        sift_test_col_cut_record.load(core::sync::atomic::Ordering::Relaxed) < 2
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}
pub(crate) fn segw_mirror(w: &mut ColSegWriter, prio: MirrorPrio, off: u64, data: &[u8]) {
    if f1_limit(c"mirror_bytes", SEG_MIRROR_BYTES) == 0 || data.is_empty() || data.len() > SIFT_PAGE_PAYLOAD {
        return;
    }
    let at = w.mirror_bytes.len() as u32;
    w.mirror.push(MirrorPiece { off, len: data.len() as u32, at, prio });
    w.mirror_bytes.extend_from_slice(data);
}
pub(crate) fn segw_write_mirrored(w: &mut ColSegWriter, prio: MirrorPrio, data: &[u8]) -> Result<(), SiftError> {
    let off = sift_colw_bytes(w);
    segw_mirror(w, prio, off, data);
    if !data.is_empty() {
        unsafe { sift_r3_sw_write(&mut *w.sw.as_ptr(), data) }?;
    }
    Ok(())
}
fn mirror_block_size(w: &ColSegWriter, prio: MirrorPrio) -> usize {
    let mut size = MIRROR_HEAD;
    let mut end = 0u64;
    let mut open = false;
    for p in &w.mirror {
        if p.prio > prio {
            continue;
        }
        if !open || p.off != end {
            size += MIRROR_RANGE;
        }
        open = true;
        end = p.off + u64::from(p.len);
        size += p.len as usize;
    }
    size + 8 * w.mirror.len()
}
fn segw_mirror_block(w: &ColSegWriter, nextents: u32) -> Option<Vec<u8>> {
    if w.mirror.is_empty() {
        return None;
    }
    let limit = f1_limit(c"mirror_bytes", SEG_MIRROR_BYTES).max(0) as usize;
    let max_room = SIFT_PAGE_PAYLOAD.saturating_sub(SEG_HDR_EXTENTS_OFF + (nextents as usize) * 8);
    let room = limit.min(max_room);
    let prios = [
        MirrorPrio::ZoneArr,
        MirrorPrio::Head,
        MirrorPrio::Sets,
        MirrorPrio::Pagg,
        MirrorPrio::Zones,
        MirrorPrio::Points,
        MirrorPrio::Order,
    ];
    let picked = prios.into_iter().find(|&p| mirror_block_size(w, p) <= room)?;
    let mut nranges = 0u32;
    let mut end = 0u64;
    for p in &w.mirror {
        if p.prio <= picked {
            if nranges == 0 || p.off != end {
                nranges += 1;
            }
            end = p.off + u64::from(p.len);
        }
    }
    let mut blk = vec![0u8; mirror_block_size(w, picked) + 8];
    let mut at = align8(MIRROR_HEAD + (nranges as usize) * MIRROR_RANGE);
    let mut ranges: Vec<MirrorRange> = Vec::with_capacity(nranges as usize);
    end = 0;
    for p in &w.mirror {
        if p.prio > picked {
            continue;
        }
        if ranges.is_empty() || p.off != end {
            at = align8(at);
            ranges.push(MirrorRange { off: p.off, len: 0, at: at as u32 });
        }
        let plen = p.len as usize;
        let pat = p.at as usize;
        blk[at..at + plen].copy_from_slice(&w.mirror_bytes[pat..pat + plen]);
        if let Some(last) = ranges.last_mut() {
            last.len += p.len;
        }
        at += plen;
        end = p.off + u64::from(p.len);
    }
    let hlen = align8(at);
    blk.truncate(hlen);
    seal_mirror(&mut blk, &ranges);
    Some(blk)
}
fn segw_scope_journals(w: &ColSegWriter, s: c_int) -> Result<c_int, SiftError> {
    let Some(fill) = w.fill else { return Ok(1) };
    let fill = unsafe { fill.as_ref() };
    if fill.scope_journals.is_none() {
        return Ok(1);
    }
    let out = unsafe { sift_r3_fill_scope_journals(fill, s) }?;
    Ok(out)
}
fn segw_scope_multi(w: &ColSegWriter) -> Result<bool, SiftError> {
    let nscope = sift_cschema_nscope(Some(&w.schema));
    for s in 0..nscope {
        if segw_scope_journals(w, s)? > 1 {
            return Ok(true);
        }
    }
    Ok(false)
}
fn segw_put_stamps(w: &ColSegWriter, schema_buf: &mut Vec<u8>) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nconn = sift_cschema_nconn(Some(&w.schema));
        let nscope = sift_cschema_nscope(Some(&w.schema));
        let multi = segw_scope_multi(w)?;
        let mut total_stamps = nconn as u32;
        let mut counts = [0u32; SIFT_SCOPE_MAX];
        for i in 0..nconn {
            let mut st_val = SiftConnStampC::default();
            if let Some(fill) = w.fill {
                sift_r3_fill_stamp(fill.as_ref(), i, &mut st_val)?;
            }
            schema_buf.extend_from_slice(&st_val.lineage.to_ne_bytes());
            schema_buf.extend_from_slice(&st_val.xmin.to_ne_bytes());
            schema_buf.extend_from_slice(&st_val.reserved.to_ne_bytes());
        }
        for s in 0..nscope {
            let nj = segw_scope_journals(w, s)?;
            counts[s as usize] = nj as u32;
            total_stamps += nj as u32;
            for j in 0..nj {
                let mut st_val = SiftConnStampC::default();
                if let Some(fill) = w.fill
                    && fill.as_ref().scope_stamp.is_some()
                {
                    sift_r3_fill_scope_stamp(fill.as_ref(), s, j, &mut st_val)?;
                }
                schema_buf.extend_from_slice(&st_val.lineage.to_ne_bytes());
                schema_buf.extend_from_slice(&st_val.xmin.to_ne_bytes());
                schema_buf.extend_from_slice(&st_val.reserved.to_ne_bytes());
            }
        }
        if multi {
            for &cnt in counts.iter().take(nscope as usize) {
                schema_buf.extend_from_slice(&cnt.to_ne_bytes());
            }
        }
        let magic = if multi { SEG_STAMPS_JOURNALS_MAGIC } else { SEG_STAMPS_MAGIC };
        schema_buf.extend_from_slice(&total_stamps.to_ne_bytes());
        schema_buf.extend_from_slice(&magic.to_ne_bytes());
        Ok(())
    }
}
fn segw_cut_flags(w: &ColSegWriter) -> u16 {
    if !cut_flags_enabled() {
        return SIFT_SEG_KEYED;
    }
    if w.ncut == 0 {
        return SIFT_SEG_KEYED | SIFT_SEG_BYTID;
    }
    SIFT_SEG_KEYED | SIFT_SEG_BYKEY | if cut_record_enabled() && !w.arrival { SIFT_SEG_CUTREC } else { 0 }
}
fn segw_put_cut(w: &ColSegWriter, schema_buf: &mut Vec<u8>) {
    for &leaf in w.cut.iter().take(w.ncut) {
        schema_buf.extend_from_slice(&(leaf as i16).to_ne_bytes());
    }
    schema_buf.extend_from_slice(&(w.ncut as u32).to_ne_bytes());
    schema_buf.extend_from_slice(&SEG_CUT_MAGIC.to_ne_bytes());
}
pub unsafe fn sift_rs_colw_finish(w: &mut ColSegWriter, entry: &mut SiftSegEntry) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(w.mcxt.as_ptr());
        if w.nsb == 0 {
            return Err(corrupt_err("sift_col: a segment needs at least one unit"));
        }
        let s = w.schema;
        let ncols = s.ncols();
        for (flag, fmt) in [
            (w.anysets, if w.anypres { SIFT_COL_FORMAT_PRESENCE as u8 } else { SIFT_COL_FORMAT_SETS }),
            (w.anyrunl, SIFT_COL_FORMAT_RUNL),
            (w.anyruns, if w.anyheads { SIFT_COL_FORMAT_HEADS } else { SIFT_COL_FORMAT_RUNS }),
            (w.anyexc, SIFT_COL_FORMAT_EXCEPT),
            (w.anyhll, SIFT_COL_FORMAT_HLL),
        ] {
            if flag {
                w.format = w.format.max(fmt);
            }
        }
        segw_build_points(w)?;
        if w.anypoints {
            let fmt = if w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 {
                SIFT_COL_FORMAT_EXACTSLOT
            } else if w.anytids {
                SIFT_COL_FORMAT_POINTTID
            } else {
                SIFT_COL_FORMAT_DICTIDX
            };
            w.format = w.format.max(fmt);
        }
        if w.anypacked {
            w.format = w.format.max(SIFT_COL_FORMAT_PACKED);
        }
        if segw_rooted_ok(w) {
            w.format = w.format.max(SIFT_COL_FORMAT_ROOT);
        }
        if w.anyord {
            let fmt = if sift_cgord_rows() == SIFT_CGORD_ROWS_FINE {
                SIFT_COL_FORMAT_FINEORD
            } else {
                SIFT_COL_FORMAT_GORDER
            };
            w.format = w.format.max(fmt);
        }
        if w.anydense {
            w.format = w.format.max(SIFT_COL_FORMAT_ADDRPACK);
        }
        if w.anydual {
            w.format = w.format.max(SIFT_COL_FORMAT_GROUPORD);
        }
        if w.anytextord {
            w.format = w.format.max(SIFT_COL_FORMAT_TEXTORD);
        }
        if w.anytextperm {
            w.format = w.format.max(SIFT_COL_FORMAT_TEXTPERM);
        }
        if w.anyends {
            w.format = w.format.max(SIFT_COL_FORMAT_ENDORD);
        }
        if w.anycompact {
            w.format = w.format.max(SIFT_COL_FORMAT_ORDLAYOUT);
        }
        if w.anyseek {
            w.format = w.format.max(SIFT_COL_FORMAT_SEEKORD);
        }
        if w.keyed {
            w.format = w.format.max(if w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 {
                SIFT_COL_FORMAT_TABFIRST
            } else {
                SIFT_COL_FORMAT_KEYED
            });
        }
        if s.contain {
            w.format = w.format.max(SIFT_COL_FORMAT_CONTAIN);
        }
        if s.connected {
            w.format = w.format.max(SIFT_COL_FORMAT_CONN);
        }
        if s.scoped {
            let multi = segw_scope_multi(w)?;
            w.format = w.format.max(if multi { SIFT_COL_FORMAT_TWOHOP } else { SIFT_COL_FORMAT_SCOPE });
        }
        if s.coded {
            w.format = w.format.max(SIFT_COL_FORMAT_SCOPEKEY);
        }
        if w.anymeaslen {
            w.format = w.format.max(SIFT_COL_FORMAT_MEASLEN);
        }
        if w.setting >= SIFT_COL_FORMAT_DICTIDX && !w.inexact {
            let mut order_bytes = 0usize;
            let mut seg_bytes = sift_colw_bytes(w) as usize;
            w.dform.resize(ncols, 0);
            if w.pagg.lookup_pct != 0 {
                for &dptr in w.dict.as_slice() {
                    if let Some(dptr) = dptr {
                        let d = dptr.as_ref();
                        seg_bytes += d.nbytes + ((d.n as usize) + 1) * size_of::<u32>();
                    }
                }
            }
            let min_lookup = f1_limit(c"dict_lookup_min", CDICT_LOOKUP_MIN) as u32;
            for (c, &dptr) in w.dict.as_slice().iter().enumerate() {
                let Some(mut dptr) = dptr else { continue };
                if !w.pagg.lookup[c] {
                    continue;
                }
                let d = dptr.as_mut();
                if d.n < min_lookup {
                    continue;
                }
                let add_bytes = (d.n as usize) * size_of::<u32>();
                if w.pagg.lookup_pct != 0
                    && (order_bytes + add_bytes) * 100 > usize::from(w.pagg.lookup_pct) * seg_bytes
                {
                    continue;
                }
                order_bytes += add_bytes;
                w.dform[c] = DICT_LOOKUP as u8;
                w.format = w.format.max(SIFT_COL_FORMAT_DICTIDX);
                if w.setting >= SIFT_COL_FORMAT_PRESENCE as u8 {
                    d.hashed = true;
                    w.format = w.format.max(SIFT_COL_FORMAT_HASH);
                    let pack_ok = {
                        #[cfg(feature = "testing")]
                        {
                            use core::sync::atomic::Ordering;
                            !(crate::seg_write::points::SIFT_TEST_COL_DICT_UNPACKED.load(Ordering::Relaxed)
                                || crate::seg_write::points::SIFT_TEST_COL_POINT_UNROOTED.load(Ordering::Relaxed))
                        }
                        #[cfg(not(feature = "testing"))]
                        {
                            true
                        }
                    };
                    if pack_ok {
                        d.packperm = true;
                        w.format = w.format.max(SIFT_COL_FORMAT_DICTPACK);
                    }
                }
                if !w.cnt.is_empty() && w.pagg.count[c] {
                    let cnt = &mut w.cnt[c];
                    if !cnt.bad && cnt.rows.len() >= d.n as usize {
                        d.rows = cnt.rows.data().map_or(ptr::null_mut(), |slice| slice.as_ptr().cast_mut());
                        w.format = w.format.max(SIFT_COL_FORMAT_COUNT);
                    }
                }
            }
            for c in 0..ncols {
                if !w.pt.is_empty()
                    && w.pt[c].tperm
                    && w.dict[c].is_some()
                    && w.dform[c] == 0
                    && w.dictionary(c).is_some_and(|d| d.n >= min_lookup)
                {
                    w.dform[c] = DICT_BLOCKS as u8;
                }
            }
        }
        let mut h = SiftSegHeaderDataC::default();
        h.sections[SIFT_SEC_POSTINGS] = SiftSectionRefC { off: 0, len: sift_colw_bytes(w) };
        segw_write_dicts(w, &mut h.sections[SIFT_SEC_DICT])?;
        let cur = sift_r3_mcxt_current();
        sift_r3_si_init(sift_pg_base::pg::context(cur), &mut w.ktab)?;
        if let Some(kt) = w.kt.map(|p| p.as_ref()) {
            let bytes = sift_colw_bytes(w) as usize;
            sift_ktab_finish(kt, bytes, &mut *(&raw mut w.ktab).cast())?;
        }
        if w.ktab.len > 0 {
            w.format = w.format.max(SIFT_COL_FORMAT_KTAB);
        }
        segw_write_zones(w, &mut h.sections[SIFT_SEC_DICTIDX])?;
        let mut schema_bytes = cschema_serialize_vec(Some(&w.schema));
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        if w.ncut > 0 && cut_record_enabled() && !w.arrival {
            segw_put_cut(w, &mut schema_bytes);
        }
        if s.connected || s.scoped {
            segw_put_stamps(w, &mut schema_bytes)?;
        }
        let docmap_off = sift_colw_bytes(w);
        h.sections[SIFT_SEC_DOCMAP].off = docmap_off;
        h.dictroot_off = schema_bytes.len() as u64;
        segw_write_mirrored(w, MirrorPrio::Head, &schema_bytes)?;
        let sbdir_bytes =
            crate::guard::opt_slice(w.sbdir.as_ptr().cast::<u8>(), (w.nsb as usize) * size_of::<SiftColSBRefC>());
        let sbdir_off = segw_put8(w, sbdir_bytes)?;
        segw_mirror(w, MirrorPrio::Head, sbdir_off, sbdir_bytes);
        segw_sw_pad8(&mut *w.sw.as_ptr())?;
        if w.anyver {
            segw_write_vers(w)?;
        }
        h.sections[SIFT_SEC_DOCMAP].len = sift_colw_bytes(w) - docmap_off;
        let lst_div = f1_limit(c"lst_share_div", LST_SHARE_DIV).max(0) as u64;
        if !w.lst.is_empty() && (core::mem::size_of_val(&w.lst[..]) as u64) * lst_div <= sift_colw_bytes(w) {
            segw_sw_pad8(&mut *w.sw.as_ptr())?;
            sift_r3_sw_write(
                &mut *w.sw.as_ptr(),
                crate::guard::opt_slice(w.lst.as_ptr().cast(), core::mem::size_of_val(&w.lst[..])),
            )?;
        } else {
            w.lst.release();
        }
        let ext = sift_r3_sw_finish(&mut *w.sw.as_ptr())?;
        let (first, npages) = pg::live_write(
            w.wt.map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr).cast(),
            w.seg_gen,
            u64::from(w.sb_hi - w.sb_lo + 1),
            w.rows,
        )?;
        h.live_first = first as u32;
        h.live_npages = npages as u32;
        h.seg_gen = w.seg_gen;
        h.ndocs = w.rows;
        h.nterms = ncols as u64;
        h.sb_lo = w.sb_lo;
        h.sb_hi = w.sb_hi;
        h.dictroot_n = w.nsb;
        h.nextents = ext.len() as u32;
        let blocks = 1 + u64::from(h.live_npages) + ext.iter().map(|e| u64::from(e.nblocks)).sum::<u64>();
        let mirror = segw_mirror_block(w, h.nextents);
        let (m_ptr, m_len) = match mirror {
            Some(ref v) => (v.as_ptr().cast(), v.len() as u32),
            None => (ptr::null(), 0u32),
        };
        let header_blk = pg::wt_write_seghdr(
            w.wt.map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr).cast(),
            (&raw const h).cast(),
            ext.as_ptr().cast(),
            ext.len() as u64,
            m_ptr,
            u64::from(m_len),
        )? as u32;
        *entry = FromZeros::new_zeroed();
        entry.seg_gen = w.seg_gen;
        entry.kind = SIFT_SEG_IMMUTABLE;
        entry.format = w.format;
        entry.header_blk = header_blk;
        entry.sb_lo = w.sb_lo;
        entry.sb_hi = w.sb_hi;
        if w.anyver {
            entry.flags |= SIFT_SEG_VERS;
            entry.reserved = w.vmin;
        }
        if w.keyed {
            entry.flags |= segw_cut_flags(w);
        }
        if !w.lst.is_empty() {
            entry.flags |= SIFT_SEG_LSTATS;
        }
        entry.ndocs = w.rows;
        entry.bytes = blocks * (BLCKSZ as u64);
        segw_free_points(w);
        Ok(())
    }
}
