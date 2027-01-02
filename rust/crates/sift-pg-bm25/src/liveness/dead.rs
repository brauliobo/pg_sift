#[cfg(feature = "host-pg")]
use super::core::{SIFT_DEAD_RECOUNT_PCT, delete_bits2, delete_ranks, seg_page_live_rs};
use super::core::{live_rows_for, live2_rs};
use crate::SiftTermInfo;
use crate::bitmap_api::{cur_seek, sift_cur_peek_gid};
#[cfg(feature = "host-pg")]
use crate::fielddl_api::sift_seg_doc_field_dl;
use crate::host::{check_interrupts_err, mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_mcxt_reset};
use crate::livebounds_api::seg_post_open;
#[cfg(feature = "host-pg")]
use crate::livebounds_api::sift_seg_refresh_bounds;
#[cfg(feature = "host-pg")]
use crate::seg_abi::OffsetMask;
#[cfg(feature = "host-pg")]
use crate::seg_abi::SIFT_SEGFMT_LIVEROWS;
#[cfg(feature = "host-pg")]
use crate::seg_abi::{
    CItemPointerData, CSiftDocChunk, CSiftLive2Dead, CSiftLive2RegionData, CSiftScoreRef, SIFT_SB_PAGES,
    seg_live2_header,
};
use crate::seg_abi::{
    CSiftLive2HeaderData, CSiftSegment, SIFT_SEG_DIRTY, live2_dirty_start, seg_bump_dead_windows, seg_live_copy,
    seg_live_ndead, seg_live_of, seg_maint_budget, seg_sr_release, seg_sr_unlock,
};
use crate::segment::{docmap_rs, docref_rs, load_sb_rs, seg_corrupt_err};
#[cfg(feature = "host-pg")]
use crate::segment::{seg_docs_next_rs, seg_page_rs};

use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::BLCKSZ;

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
struct DeadScanCtx<'a> {
    termcx: &'a sift_abi::HostMemCtx,
    groups: Vec<DeadGroup>,
    prev_counts: Vec<u32>,
    next_counts: Vec<u32>,
    has_prev: bool,
    is_last: bool,
    slot: u32,
    nslots: u32,
    put: &'a mut dyn FnMut(u32, u32) -> Result<(), SiftError>,
}
crate::pg_safe_fns! {
fn dead_term(seg: &mut CSiftSegment, ds: &mut DeadScanCtx<'_>, info: &SiftTermInfo) -> Result<bool, SiftError> {
        if info.slot < 0 {
            return Ok(true);
        }
        if (info.slot as u32) != ds.slot || ds.slot >= ds.nslots {
            return Err(seg_corrupt_err(seg, c"Unexpected term slot in dictionary."));
        }
        let mut n = 0u32;
        if !ds.groups.is_empty() {
            let pc = seg_post_open(seg, info, Some(ds.termcx), false);
            let cur = crate::posting_api::sift_post_cursor(pc);
            let (sb_lo, sb_hi) = (seg.header().sb_lo, seg.header().sb_hi);
            let mut i = 0usize;
            while let Some(grp) = ds.groups.get(i) {
                let dsb = grp.sb;
                let pg = sift_cur_peek_gid(&mut *cur, dsb);
                if pg == u32::MAX {
                    break;
                }
                if pg < sb_lo || pg > sb_hi {
                    return Err(seg_corrupt_err(seg, c"A posting lies outside the segment superblock range."));
                }
                if pg == dsb {
                    let g = cur_seek(&mut *cur, pg);
                    seg_sr_unlock(&mut seg.sr);
                    let g = g.ok_or_else(|| seg_corrupt_err(seg, c"Missing posting group after lookup."))?;
                    let rows = SiftGrp { off: grp.buf.as_ptr().cast(), ..grp.rows };
                    n += crate::chunk::sift_grp_and_count(g, &rows) as u32;
                    i += 1;
                } else {
                    let tail = &ds.groups[i + 1..];
                    i += 1 + tail.partition_point(|dg| dg.sb < pg);
                }
            }
        }
        seg_sr_release(&mut seg.sr);
        if ds.has_prev {
            n += ds.prev_counts[ds.slot as usize];
        }
        if !ds.is_last {
            ds.next_counts.push(n);
        } else {
            (ds.put)(ds.slot, n)?;
        }
        ds.slot += 1;
        pg_mcxt_reset(Some(ds.termcx));
        check_interrupts_err()?;
        Ok(true)
    }
}
fn dead_window_rs(seg: &mut CSiftSegment, ds: &mut DeadScanCtx<'_>, last: bool) -> Result<(), SiftError> {
    ds.slot = 0;
    ds.is_last = last;
    ds.next_counts.clear();
    unsafe {
        let dict = &mut *seg.dict;
        dict.scan(None, None, |_, info| dead_term(seg, ds, info))?;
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
crate::pg_safe_fns! {
pub(crate) fn scan_dead_rs(
    seg: &mut CSiftSegment,
    h: &CSiftLive2HeaderData,
    mut put: impl FnMut(u32, u32) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
        let l = seg_live_of(seg);
        let dm = core::ptr::from_mut(docmap_rs(seg)?);
        let cx = mcxt_create(pg_mcxt_current().as_ref(), c"sift dead postings", false)?;
        let termcx = match mcxt_create(Some(cx), c"sift dead postings term", false) {
            Ok(t) => t,
            Err(e) => {
                pg_mcxt_delete(Some(cx));
                return Err(e);
            }
        };
        let budget = seg_maint_budget() / 2;
        let mut ds = DeadScanCtx {
            termcx: termcx,
            groups: Vec::new(),
            prev_counts: Vec::new(),
            next_counts: Vec::new(),
            has_prev: false,
            is_last: false,
            slot: 0,
            nslots: h.nslots,
            put: &mut put,
        };
        let res = (|| -> Result<(), SiftError> {
            (*live2_rs(seg)?).rok = false;
            let mut window_bytes = 0usize;
            let mut dirty_page = u32::MAX;
            let mut dirty = [0u8; BLCKSZ];
            let sb_lo = seg.header().sb_lo;
            for i in 0..i64::from((*dm).nsb) {
                let sb = docref_rs(seg, &mut *dm, i as u32)?.sb;
                let byte = (sb - sb_lo) / 8;
                let base = (byte / (BLCKSZ as u32)) * (BLCKSZ as u32);
                if base != dirty_page {
                    let nbytes = (BLCKSZ as u32).min(h.nsb.div_ceil(8) - base) as usize;
                    seg_live_copy(&l, live2_dirty_start(h) + u64::from(base), &mut dirty[..nbytes])?;
                    dirty_page = base;
                }
                if (dirty[(byte - base) as usize] & (1u8 << ((sb - sb_lo) % 8))) == 0 {
                    continue;
                }
                if window_bytes >= budget && !ds.groups.is_empty() {
                    dead_window_rs(seg, &mut ds, false)?;
                    ds.groups.clear();
                    window_bytes = 0;
                }
                load_sb_rs(seg, &mut *dm, i)?;
                let rows = live_rows_for(seg, sb, &(*dm).pagemask)?;
                let nw = (rows.w / 8) as usize;
                let np = (*dm).np as usize;
                let om_all = sift_pg_base::guard::opt_slice((*dm).om, np * SIFT_OFFMASK_WORDS);
                let mut buf = vec![0u64; np * nw];
                let r_words = crate::seg_abi::grp_offsets(&rows).as_chunks::<8>().0;
                for k in 0..np {
                    for wd in 0..SIFT_OFFMASK_WORDS {
                        let om = om_all[k * SIFT_OFFMASK_WORDS + wd];
                        if wd >= nw {
                            if om != 0 {
                                return Err(seg_corrupt_err(seg, c"The live rows of SB are narrower than its docs."));
                            }
                            continue;
                        }
                        buf[k * nw + wd] = om & !u64::from_ne_bytes(r_words[k * nw + wd]);
                    }
                }
                let g = SiftGrp { gid: sb, w: rows.w, pages: rows.pages, off: ptr::null(), base: 0, n: 0 };
                window_bytes += np * (rows.w as usize) + size_of::<DeadGroup>();
                ds.groups.push(DeadGroup { sb, rows: g, buf });
                seg_sr_release(&mut seg.sr);
                check_interrupts_err()?;
            }
            dead_window_rs(seg, &mut ds, true)?;
            (*live2_rs(seg)?).rok = false;
            seg_sr_release(&mut seg.sr);
            Ok(())
        })();
        pg_mcxt_delete(Some(cx));
        res
    }
#[cfg(feature = "host-pg")]
pub(crate) fn refresh_dead(s: &mut CSiftSegment, score: &CSiftScoreRef) -> Result<(), SiftError> {
        if s.fmt < SIFT_SEGFMT_LIVEROWS {
            return Ok(());
        }
        sift_seg_refresh_bounds(s, score)?;
        let l = seg_live_of(s);
        let h = seg_live2_header(&l)?;
        if h.tbl_ndead == h.ndead || u64::from(h.ndead - h.tbl_ndead) * 100 < s.header().ndocs * SIFT_DEAD_RECOUNT_PCT {
            return Ok(());
        }
        let set_dead = |slot, counts: &[u32]| {
            crate::dispatch::host_try(|| {
                crate::bm25::sift_live2_set_dead(&*ptr::from_ref(&l).cast(), &*ptr::from_ref(&h).cast(), slot, counts)
            })
        };
        let mut counts = Vec::with_capacity(BLCKSZ);
        scan_dead_rs(s, &h, |slot, count| {
            counts.push(count);
            if counts.len() == BLCKSZ || slot + 1 == h.nslots {
                set_dead(slot + 1 - counts.len() as u32, &counts)?;
                counts.clear();
            }
            Ok(())
        })?;
        if h.nslots == 0 {
            set_dead(0, &[])?;
        }
        seg_sr_release(&mut s.sr);
        Ok(())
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
crate::pg_safe_fns! {
#[cfg(feature = "host-pg")]
pub(crate) fn bulkdelete(
    s: &mut CSiftSegment,
    mut is_dead: impl FnMut(&mut CItemPointerData) -> Result<bool, SiftError>,
) -> Result<VacuumCounts, SiftError> {
        let rows_mode = s.fmt >= SIFT_SEGFMT_LIVEROWS;
        let mut dead: Vec<u64> = Vec::new();
        let mut counts = VacuumCounts::default();
        let (mut sb, sb_hi) = (s.header().sb_lo, s.header().sb_hi);
        let mut dc = <CSiftDocChunk as FromZeros>::new_zeroed();
        let res = (|| -> Result<(), SiftError> {
            loop {
                if sb > sb_hi || !seg_docs_next_rs(s, sb, &mut dc)? {
                    break;
                }
                let mut sums = CSiftLive2Dead::default();
                dead.clear();
                if rows_mode {
                    let rows = live_rows_for(s, dc.sb, &dc.pagemask)?;
                    let (rows_off, rw) = (crate::seg_abi::grp_offsets(&rows), rows.w as usize);
                    let first = ((*live2_rs(s)?).rstart + size_of::<CSiftLive2RegionData>() as u64) * 8;
                    let nfields = crate::segment::seg_nfields_rs(s)?;
                    let mut k = 0usize;
                    for p in 0..SIFT_SB_PAGES {
                        if ((dc.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                            continue;
                        }
                        let mut present = OffsetMask::default();
                        let dl = seg_page_rs(s, &dc, p, Some(&mut present))?.ok_or_else(|| {
                            sift_host::SiftError::invariant("missing document lengths for present page")
                        })?;
                        let live = crate::seg_abi::copy_grp_mask(&rows_off[k * rw..][..rw]);
                        let base_bit = first + (k as u64) * u64::from(rows.w) * 8;
                        let dead_start = dead.len();
                        for (wd, &pm) in present.iter().enumerate().take(SIFT_OFFMASK_WORDS) {
                            let mut m = pm & live[wd];
                            while m != 0 {
                                let o = wd * 64 + m.trailing_zeros() as usize;
                                let mut tid =
                                    CItemPointerData::new(dc.sb * (SIFT_SB_PAGES as u32) + (p as u32), (o + 1) as u16);
                                if is_dead(&mut tid)? {
                                    dead.push(base_bit + (o as u64));
                                    sums.dl += u64::from(dl[o]);
                                } else {
                                    counts.kept += 1;
                                }
                                m &= m - 1;
                            }
                        }
                        for &bit in &dead[dead_start..] {
                            let o = (bit - base_bit) as i32;
                            for f in 0..(nfields as usize) {
                                sums.fdl[f] += u64::from(sift_seg_doc_field_dl(s, &dc, p as i32, o, f as i32));
                            }
                        }
                        k += 1;
                    }
                    if !dead.is_empty() {
                        delete_bits2(s, dc.sb, &dead, &mut sums)?;
                    }
                } else {
                    let dm = core::ptr::from_mut(docmap_rs(s)?);
                    for p in 0..SIFT_SB_PAGES {
                        if ((dc.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                            continue;
                        }
                        let mut present = OffsetMask::default();
                        let mut live = OffsetMask::default();
                        seg_page_rs(s, &dc, p, Some(&mut present))?;
                        seg_page_live_rs(s, &dc, p, &mut live)?;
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
                                    if is_dead(&mut tid)? {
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
        seg_sr_release(&mut s.sr);
        res.map(|()| counts)
    }
}
pub(crate) fn live_docs(s: &CSiftSegment) -> Result<u64, SiftError> {
    let docs = s.header().ndocs;
    if (s.entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(docs);
    }
    Ok(docs - seg_live_ndead(&seg_live_of(s))?)
}
