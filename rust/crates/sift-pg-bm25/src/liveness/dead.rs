use super::core::{SIFT_DEAD_RECOUNT_PCT, live2_rows_rs, live2_rs};
#[cfg(feature = "host-pg")]
use super::core::{delete_bits2, delete_ranks, seg_page_live_rs};
use crate::SiftTermInfo;
use crate::host::{
    check_interrupts_err, mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset, res_out_to_status, res_to_status,
};
#[cfg(feature = "host-pg")]
use crate::seg_abi::{
    CItemPointerData, CSiftDocChunk, CSiftLive2Dead, CSiftLive2RegionData, SIFT_SB_PAGES, seg_doc_field_dl,
};
use crate::seg_abi::{
    CSiftLive, CSiftLive2HeaderData, CSiftScoreRef, CSiftSegment, SIFT_PAGEMASK_WORDS, SIFT_SEG_DIRTY,
    SIFT_SEGFMT_LIVEROWS, live2_dirty_start, seg_bump_dead_windows, seg_cur_peek_gid, seg_cur_seek, seg_live_copy,
    seg_live_ndead, seg_live_of, seg_live2_header, seg_live2_set_dead, seg_maint_budget, seg_post_open,
    seg_refresh_bounds, seg_sr_release, seg_sr_unlock,
};
use crate::segment::{docmap_rs, docref_rs, load_sb_rs, seg_corrupt_err};
#[cfg(feature = "host-pg")]
use crate::segment::{seg_docs_next_rs, seg_page_rs};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::zero::FromZeros;
use sift_pg_core::bm25::simd::SiftGrp;
/* ---- Dead-posting table scan (`count_dead` / `sift_seg_refresh_dead`) ---- */
struct DeadGroup {
    sb: u32,
    rows: SiftGrp,
    buf: Vec<u64>,
}
struct DeadScanCtx {
    seg: *mut CSiftSegment,
    termcx: *mut sift_abi::HostMemCtx,
    groups: Vec<DeadGroup>,
    prev_counts: Vec<u32>,
    next_counts: Vec<u32>,
    has_prev: bool,
    is_last: bool,
    slot: u32,
    nslots: u32,
    put: unsafe fn(*mut c_void, u32, u32) -> Result<(), SiftError>,
    put_arg: *mut c_void,
}
unsafe fn dead_term(ds: &mut DeadScanCtx, info: &SiftTermInfo) -> Result<bool, SiftError> {
    unsafe {
        let seg = &mut *ds.seg;
        if info.slot < 0 {
            return Ok(true);
        }
        if (info.slot as u32) != ds.slot || ds.slot >= ds.nslots {
            return Err(seg_corrupt_err(seg, c"Unexpected term slot in dictionary."));
        }
        let mut n = 0u32;
        if !ds.groups.is_empty() {
            let pc = seg_post_open(seg, info, ds.termcx.as_ref(), false);
            let cur = crate::posting_api::sift_post_cursor(pc.cast()).cast();
            let (sb_lo, sb_hi) = ((*seg.hdr).sb_lo, (*seg.hdr).sb_hi);
            let mut i = 0usize;
            while let Some(grp) = ds.groups.get(i) {
                let dsb = grp.sb;
                let pg = seg_cur_peek_gid(cur, dsb);
                if pg == u32::MAX {
                    break;
                }
                if pg < sb_lo || pg > sb_hi {
                    return Err(seg_corrupt_err(seg, c"A posting lies outside the segment superblock range."));
                }
                if pg == dsb {
                    let g = seg_cur_seek(cur, pg);
                    seg_sr_unlock(&raw mut seg.sr);
                    n += crate::chunk::sift_grp_and_count(g, &raw const grp.rows) as u32;
                    i += 1;
                } else {
                    let tail = &ds.groups[i + 1..];
                    i += 1 + tail.partition_point(|dg| dg.sb < pg);
                }
            }
        }
        seg_sr_release(&raw mut seg.sr);
        if ds.has_prev {
            n += ds.prev_counts[ds.slot as usize];
        }
        if !ds.is_last {
            ds.next_counts.push(n);
        } else {
            (ds.put)(ds.put_arg, ds.slot, n)?;
        }
        ds.slot += 1;
        pg_mcxt_reset(ds.termcx);
        check_interrupts_err()?;
        Ok(true)
    }
}
fn dead_window_rs(ds: &mut DeadScanCtx, last: bool) -> Result<(), SiftError> {
    ds.slot = 0;
    ds.is_last = last;
    ds.next_counts.clear();
    unsafe {
        let seg = &mut *ds.seg;
        seg.dict_mut().scan(None, None, |_, info| dead_term(ds, info))?;
        if ds.slot != ds.nslots {
            return Err(seg_corrupt_err(seg, c"Dictionary slot count does not match dead table."));
        }
        if !last {
            core::mem::swap(&mut ds.prev_counts, &mut ds.next_counts);
            ds.has_prev = true;
        } else {
            ds.prev_counts.clear();
            ds.has_prev = false;
        }
        if !ds.groups.is_empty() {
            seg_bump_dead_windows();
        }
    }
    Ok(())
}
unsafe fn scan_dead_rs(
    seg: &mut CSiftSegment,
    h: &CSiftLive2HeaderData,
    put: unsafe fn(*mut c_void, u32, u32) -> Result<(), SiftError>,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let l = seg_live_of(seg);
        let dm = &mut *docmap_rs(seg)?;
        let cx = mcxt_create(pg_mcxt_current().as_ref(), c"sift dead postings", false)?;
        let termcx = match mcxt_create(cx.as_ref(), c"sift dead postings term", false) {
            Ok(t) => t,
            Err(e) => {
                pg_mcxt_delete(cx);
                return Err(e);
            }
        };
        let budget = seg_maint_budget() / 2;
        let mut ds = DeadScanCtx {
            seg,
            termcx,
            groups: Vec::new(),
            prev_counts: Vec::new(),
            next_counts: Vec::new(),
            has_prev: false,
            is_last: false,
            slot: 0,
            nslots: h.nslots,
            put,
            put_arg: arg,
        };
        let res = (|| -> Result<(), SiftError> {
            (*live2_rs(seg)?).rok = false;
            let mut window_bytes = 0usize;
            let mut dirty_page = u32::MAX;
            let mut dirty = [0u8; BLCKSZ];
            let sb_lo = (*seg.hdr).sb_lo;
            for i in 0..i64::from(dm.nsb) {
                let sb = docref_rs(seg, dm, i as u32)?.sb;
                let byte = (sb - sb_lo) / 8;
                let base = (byte / (BLCKSZ as u32)) * (BLCKSZ as u32);
                if base != dirty_page {
                    let nbytes = (BLCKSZ as u32).min(h.nsb.div_ceil(8) - base) as usize;
                    seg_live_copy(&raw const l, live2_dirty_start(h) + u64::from(base), nbytes, dirty.as_mut_ptr())?;
                    dirty_page = base;
                }
                if (dirty[(byte - base) as usize] & (1u8 << ((sb - sb_lo) % 8))) == 0 {
                    continue;
                }
                if window_bytes >= budget && !ds.groups.is_empty() {
                    dead_window_rs(&mut ds, false)?;
                    ds.groups.clear();
                    window_bytes = 0;
                }
                load_sb_rs(seg, dm, i)?;
                let rows_ptr = live2_rows_rs(seg, sb)?;
                if rows_ptr.is_null() || (&(*rows_ptr).pages)[..SIFT_PAGEMASK_WORDS] != dm.pagemask {
                    return Err(seg_corrupt_err(seg, c"The live rows of SB are not those of its pages."));
                }
                let rows = &*rows_ptr;
                let nw = (rows.w / 8) as usize;
                let np = dm.np as usize;
                let mut buf = vec![0u64; np * nw];
                let r_u64 = rows.off.cast::<u64>();
                for k in 0..np {
                    for wd in 0..SIFT_OFFMASK_WORDS {
                        let om = *dm.om.add(k * SIFT_OFFMASK_WORDS + wd);
                        if wd >= nw {
                            if om != 0 {
                                return Err(seg_corrupt_err(seg, c"The live rows of SB are narrower than its docs."));
                            }
                            continue;
                        }
                        buf[k * nw + wd] = om & !*r_u64.add(k * nw + wd);
                    }
                }
                let g = SiftGrp { gid: sb, w: rows.w, pages: rows.pages, off: buf.as_ptr().cast(), base: 0, n: 0 };
                window_bytes += np * (rows.w as usize) + size_of::<DeadGroup>();
                ds.groups.push(DeadGroup { sb, rows: g, buf });
                let _ = ds.groups.last().map(|dg| dg.buf.as_ptr());
                seg_sr_release(&raw mut seg.sr);
                check_interrupts_err()?;
            }
            dead_window_rs(&mut ds, true)?;
            (*live2_rs(seg)?).rok = false;
            seg_sr_release(&raw mut seg.sr);
            Ok(())
        })();
        pg_mcxt_delete(cx);
        res
    }
}
unsafe fn save_dead_count(arg: *mut c_void, slot: u32, count: u32) -> Result<(), SiftError> {
    unsafe { arg.cast::<u32>().add(slot as usize).write_unaligned(count) };
    Ok(())
}
pub unsafe fn sift_rs_r3_count_dead(
    seg: &mut CSiftSegment,
    h: &CSiftLive2HeaderData,
    dead: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { res_to_status(scan_dead_rs(seg, h, save_dead_count, dead.cast()), err) }
}
struct DeadWrite {
    live: CSiftLive,
    header: CSiftLive2HeaderData,
    counts: Vec<u32>,
}
unsafe fn write_dead_count(arg: *mut c_void, slot: u32, count: u32) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *arg.cast::<DeadWrite>();
        let cap = w.counts.len() as u32;
        let n = (slot % cap) + 1;
        w.counts[(n - 1) as usize] = count;
        if n == cap || slot + 1 == w.header.nslots {
            seg_live2_set_dead(&raw const w.live, &raw const w.header, slot + 1 - n, n, w.counts.as_ptr())?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_seg_refresh_dead(
    seg: *mut CSiftSegment,
    rf: *const CSiftScoreRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let s = &mut *seg;
        if s.fmt < SIFT_SEGFMT_LIVEROWS {
            return SiftStatus::Ok;
        }
        res_to_status(
            (|| -> Result<(), SiftError> {
                seg_refresh_bounds(s, rf);
                let l = seg_live_of(s);
                let mut h = CSiftLive2HeaderData::default();
                seg_live2_header(&raw const l, &raw mut h)?;
                if h.tbl_ndead == h.ndead
                    || u64::from(h.ndead - h.tbl_ndead) * 100 < (*s.hdr).ndocs * SIFT_DEAD_RECOUNT_PCT
                {
                    return Ok(());
                }
                let mut dw = DeadWrite { live: l, header: h, counts: vec![0u32; BLCKSZ] };
                scan_dead_rs(s, &h, write_dead_count, (&raw mut dw).cast())?;
                if h.nslots == 0 {
                    seg_live2_set_dead(&raw const l, &raw const h, 0, 0, ptr::null())?;
                }
                seg_sr_release(&raw mut s.sr);
                Ok(())
            })(),
            err,
        )
    }
}
#[cfg(feature = "host-pg")]
#[derive(Debug, Default)]
pub struct VacuumCounts {
    pub kept: i64,
    pub removed: i64,
}
#[cfg(feature = "host-pg")]
impl VacuumCounts {
    pub fn add_to(self, stats: &mut sift_pg_sys::pg::IndexBulkDeleteResult) {
        stats.num_index_tuples += self.kept as f64;
        stats.tuples_removed += self.removed as f64;
    }
}
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn bulkdelete(
    s: &mut CSiftSegment,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
) -> Result<VacuumCounts, SiftError> {
    unsafe {
        let rows_mode = s.fmt >= SIFT_SEGFMT_LIVEROWS;
        let mut dead: Vec<u64> = Vec::new();
        let mut counts = VacuumCounts::default();
        let (mut sb, sb_hi) = ((*s.hdr).sb_lo, (*s.hdr).sb_hi);
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        let res = (|| -> Result<(), SiftError> {
            loop {
                if sb > sb_hi || !seg_docs_next_rs(s, sb, &mut dc)? {
                    break;
                }
                let mut sums = CSiftLive2Dead::default();
                dead.clear();
                if rows_mode {
                    let rows_ptr = live2_rows_rs(s, dc.sb)?;
                    if rows_ptr.is_null() || (&(*rows_ptr).pages)[..SIFT_PAGEMASK_WORDS] != dc.pagemask {
                        return Err(seg_corrupt_err(s, c"The live rows of SB are not those of its pages."));
                    }
                    let rows = &*rows_ptr;
                    let first = ((*live2_rs(s)?).rstart + size_of::<CSiftLive2RegionData>() as u64) * 8;
                    let nfields = crate::segment::seg_nfields_rs(s)?;
                    let mut k = 0usize;
                    for p in 0..SIFT_SB_PAGES {
                        if ((dc.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                            continue;
                        }
                        let mut present = [0u64; SIFT_OFFMASK_WORDS];
                        let mut dl = ptr::null();
                        seg_page_rs(s, &dc, p, present.as_mut_ptr(), &raw mut dl)?;
                        let live = rows.off.add(k * (rows.w as usize)).cast::<u64>();
                        let nw = (rows.w / 8) as usize;
                        for (wd, &pm) in present.iter().enumerate().take(SIFT_OFFMASK_WORDS) {
                            let lw = if wd < nw { *live.add(wd) } else { 0 };
                            let mut m = pm & lw;
                            while m != 0 {
                                let o = wd * 64 + m.trailing_zeros() as usize;
                                let mut tid =
                                    CItemPointerData::new(dc.sb * (SIFT_SB_PAGES as u32) + (p as u32), (o + 1) as u16);
                                let is_dead = crate::dispatch::host_try(|| cb(&mut tid, cbstate))?;
                                if is_dead {
                                    dead.push(first + (k as u64) * u64::from(rows.w) * 8 + (o as u64));
                                    sums.dl += u64::from(*dl.add(o));
                                    for f in 0..(nfields as usize) {
                                        sums.fdl[f] += u64::from(seg_doc_field_dl(
                                            s,
                                            &raw const dc,
                                            p as i32,
                                            o as i32,
                                            ptr::null(),
                                            0,
                                            f as i32,
                                        ));
                                    }
                                } else {
                                    counts.kept += 1;
                                }
                                m &= m - 1;
                            }
                        }
                        k += 1;
                    }
                    if !dead.is_empty() {
                        delete_bits2(s, dc.sb, &dead, &mut sums)?;
                    }
                } else {
                    let dm = docmap_rs(s)?;
                    for p in 0..SIFT_SB_PAGES {
                        if ((dc.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                            continue;
                        }
                        let mut present = [0u64; SIFT_OFFMASK_WORDS];
                        let mut live = [0u64; SIFT_OFFMASK_WORDS];
                        seg_page_rs(s, &dc, p, present.as_mut_ptr(), ptr::null_mut())?;
                        seg_page_live_rs(s, &dc, p, live.as_mut_ptr())?;
                        let mut r = dc.rank_base + u64::from((*(*dm).ix).before[p]);
                        for wd in 0..SIFT_OFFMASK_WORDS {
                            let mut m = present[wd];
                            while m != 0 {
                                let low = m & m.wrapping_neg();
                                if (live[wd] & low) != 0 {
                                    let mut tid = CItemPointerData::new(
                                        dc.sb * (SIFT_SB_PAGES as u32) + (p as u32),
                                        (wd * 64 + m.trailing_zeros() as usize + 1) as u16,
                                    );
                                    let is_dead = crate::dispatch::host_try(|| cb(&mut tid, cbstate))?;
                                    if is_dead {
                                        dead.push(r);
                                    } else {
                                        counts.kept += 1;
                                    }
                                }
                                r += 1;
                                m &= m - 1;
                            }
                        }
                    }
                    if !dead.is_empty() {
                        delete_ranks(s, dc.sb, &dead)?;
                    }
                }
                counts.removed += dead.len() as i64;
                check_interrupts_err()?;
                sb = dc.sb + 1;
            }
            Ok(())
        })();
        seg_sr_release(&raw mut s.sr);
        res.map(|()| counts)
    }
}
pub unsafe fn sift_rs_r3_seg_live_docs(seg: *mut CSiftSegment, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let s = &*seg;
        if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
            *out = (*s.hdr).ndocs;
            return SiftStatus::Ok;
        }
        let l = seg_live_of(s);
        res_out_to_status(seg_live_ndead(&raw const l).map(|ndead| (*s.hdr).ndocs - ndead), out, err)
    }
}
