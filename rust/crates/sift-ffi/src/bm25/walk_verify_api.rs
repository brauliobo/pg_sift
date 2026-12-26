//! Liveness verification passes for `sift_seg_walk` (split from `walk_api.rs`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use crate::bm25::bmw128::sift_live2_bounds_checksum;
use crate::bm25::host::{host_alloc_arr_checked, r3_host_mcxt_current, r3_host_pfree};
use crate::bm25::livebounds_api::{CSiftLive2BoundsHdr, seg_live_of};
use crate::bm25::livebounds_walk::{
    SiftLive2BoundEntry, sift_rs_verify_live2_bounds, sift_rs_verify_live2_page,
};
use crate::bm25::liveness::{sift_rs_r3_count_dead, sift_rs_r3_live2, sift_rs_r3_live2_rows};
use crate::bm25::query_api::check_r3;
use crate::bm25::seg_abi::{
    CDocMap, CLive2, CSiftDocSBRef, CSiftLive2HeaderData, CSiftLive2RegionData, SIFT_SB_PAGES,
    SIFT_SEG_DIRTY,
};
use crate::bm25::segment::{
    sift_rs_r3_docmap, sift_rs_r3_docref, sift_rs_r3_index_sb, sift_rs_r3_load_sb,
};
use crate::bm25::walk_api::{
    CSiftLiveHeaderData, Walk, dl_row_of, r3_host_live2_bounds_header, r3_host_live2_dead_all,
    r3_seg_live_copy, r3_seg_live2_dirty, r3_seg_live2_header, typealign8, walk_corrupt,
    walk_corrupt_fmt,
};
use crate::bm25::walk_post::sift_rs_walk_verify_live_legacy;
use crate::bm25_simd::SiftGrp;

use crate::bm25::consts::SIFT_LIVE2_BOUNDS_MAX;

pub(super) unsafe fn verify_live(w: *mut Walk) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: verifies format-1 legacy liveness run.
    unsafe {
        let seg = (*w).seg;
        let l = seg_live_of(seg);
        let nsb = l.nsb;
        let h = &*(*seg).hdr;
        let dlen = (nsb as usize).div_ceil(8);
        let llen = (h.ndocs as usize).div_ceil(8);
        let mut lh = CSiftLiveHeaderData::default();
        check_r3(
            r3_seg_live_copy(
                &l,
                0,
                size_of::<CSiftLiveHeaderData>(),
                (&raw mut lh).cast::<u8>(),
                &mut eb,
            ),
            &eb,
        );
        if sift_rs_walk_verify_live_legacy(
            nsb,
            h.live_npages,
            h.ndocs,
            lh.nsb,
            lh.ndead,
            ptr::null(),
            0,
            ptr::null(),
            0,
            false,
            ptr::null_mut(),
        ) == 1
        {
            walk_corrupt_fmt(
                seg,
                format_args!(
                    "Liveness header lists {} SBs in {} pages, expected {nsb}.",
                    lh.nsb, h.live_npages
                ),
            );
        }
        let cur = r3_host_mcxt_current();
        let d_raw = host_alloc_arr_checked::<u8>(cur, dlen, false, false).cast::<c_void>();
        let l_raw = host_alloc_arr_checked::<u8>(cur, llen, false, false).cast::<c_void>();
        check_r3(
            r3_seg_live_copy(
                &l,
                size_of::<CSiftLiveHeaderData>() as u64,
                dlen,
                d_raw.cast(),
                &mut eb,
            ),
            &eb,
        );
        let live_start = typealign8((size_of::<CSiftLiveHeaderData>() as u64) + (dlen as u64));
        check_r3(
            r3_seg_live_copy(&l, live_start, llen, l_raw.cast(), &mut eb),
            &eb,
        );
        let mut live: u64 = 0;
        let dirty_flag = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
        let rc = sift_rs_walk_verify_live_legacy(
            nsb,
            h.live_npages,
            h.ndocs,
            lh.nsb,
            lh.ndead,
            d_raw.cast(),
            dlen,
            l_raw.cast(),
            llen,
            dirty_flag,
            &mut live,
        );
        r3_host_pfree(d_raw);
        r3_host_pfree(l_raw);
        if rc == 2 {
            walk_corrupt(seg, "Liveness bits are set past the last doc.");
        }
        if rc == 3 {
            walk_corrupt_fmt(
                seg,
                format_args!(
                    "{live} live and {} dead of {} docs (dirty flag {}).",
                    lh.ndead,
                    h.ndocs,
                    c_int::from(dirty_flag)
                ),
            );
        }
    }
}

pub(super) unsafe fn verify_live2(w: *mut Walk) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: verifies format >= 2 live2 rows, dirty bitmap, and persisted bound overrides.
    unsafe {
        let seg = (*w).seg;
        let l = seg_live_of(seg);
        let mut h = CSiftLive2HeaderData::default();
        check_r3(r3_seg_live2_header(&l, &mut h, &mut eb), &eb);
        let mut dm: *mut CDocMap = ptr::null_mut();
        check_r3(sift_rs_r3_docmap(seg, &mut dm, &mut eb), &eb);
        let dbytes = (h.nsb as usize).div_ceil(8);
        let dirty = host_alloc_arr_checked::<u8>(r3_host_mcxt_current(), dbytes, false, false);
        let dirty_raw = dirty.cast::<c_void>();
        check_r3(r3_seg_live2_dirty(&l, &h, dirty, &mut eb), &eb);
        let mut anydirty = false;
        for i in 0..dbytes {
            anydirty |= *dirty.add(i) != 0;
        }
        let mut l2: *mut CLive2 = ptr::null_mut();
        check_r3(sift_rs_r3_live2(seg, &mut l2, &mut eb), &eb);
        (*l2).rok = false;
        let mut dead: u64 = 0;
        let mut dead_dl: u64 = 0;
        let mut rowbytes: u64 = 0;
        for i in 0..i64::from((*dm).nsb) {
            let mut r = CSiftDocSBRef::default();
            check_r3(sift_rs_r3_docref(seg, dm, i as u32, &mut r, &mut eb), &eb);
            let sb = r.sb;
            let idx = (sb - (*(*seg).hdr).sb_lo) as usize;
            check_r3(sift_rs_r3_load_sb(seg, dm, i, &mut eb), &eb);
            check_r3(sift_rs_r3_index_sb(seg, dm, &mut eb), &eb);
            (*l2).rok = false;
            let mut rows: *const SiftGrp = ptr::null();
            check_r3(sift_rs_r3_live2_rows(seg, sb, &mut rows, &mut eb), &eb);
            let pages_match = if rows.is_null() {
                false
            } else {
                let rp = (*rows).pages;
                let dp = (*dm).pagemask;
                rp[..dp.len()] == dp[..] && rp[dp.len()..].iter().all(|&w| w == 0)
            };
            if !pages_match {
                walk_corrupt_fmt(
                    seg,
                    format_args!("The live rows of SB {sb} are not those of its pages."),
                );
            }
            rowbytes += (size_of::<CSiftLive2RegionData>() as u64)
                + ((*dm).np as u64) * u64::from((*rows).w);
            let mut sbdead: u64 = 0;
            let mut k: usize = 0;
            for p in 0..SIFT_SB_PAGES {
                if (*(*dm).ix).rows[p].is_null() {
                    continue;
                }
                let mut bad_wd: c_int = 0;
                let om = (*dm)
                    .om
                    .add(usize::from((*(*dm).ix).maskidx[p]) * SIFT_OFFMASK_WORDS);
                let dl = dl_row_of(dm, p as c_int, &mut eb);
                if !sift_rs_verify_live2_page(
                    om,
                    (*rows).off.add(k * ((*rows).w as usize)),
                    (*rows).w as usize,
                    dl,
                    &mut sbdead,
                    &mut dead_dl,
                    &mut bad_wd,
                ) {
                    walk_corrupt_fmt(
                        seg,
                        format_args!(
                            "The live row of page {p} of SB {sb} holds offsets the docmap does not (word {bad_wd})."
                        ),
                    );
                }
                k += 1;
            }
            if sbdead > 0 && ((*dirty.add(idx / 8) >> (idx % 8)) & 1) == 0 {
                walk_corrupt_fmt(
                    seg,
                    format_args!("SB {sb} has {sbdead} dead docs and no dirty bit."),
                );
            }
            dead += sbdead;
        }
        let dirty_flag = ((*seg).entry.flags & SIFT_SEG_DIRTY) != 0;
        if dead != u64::from(h.ndead)
            || dead_dl != h.dead_dl
            || rowbytes != h.tbl_off - h.rows_off
            || (!dirty_flag && (anydirty || h.ndead != 0))
        {
            walk_corrupt_fmt(
                seg,
                format_args!(
                    "{dead} dead docs ({dead_dl} tokens) in {rowbytes} bytes of rows; the header {} ({}), {} bytes (dirty flag {}).",
                    h.ndead,
                    h.dead_dl,
                    h.tbl_off - h.rows_off,
                    c_int::from(dirty_flag)
                ),
            );
        }
        r3_host_pfree(dirty_raw);

        let mut bh = CSiftLive2BoundsHdr::default();
        let mut has_bh = false;
        check_r3(
            r3_host_live2_bounds_header(&l, &h, &mut bh, &mut has_bh, &mut eb),
            &eb,
        );
        if has_bh && bh.nentries > 0 {
            let off = typealign8(h.tbl_off + u64::from(h.nslots) * (size_of::<u32>() as u64))
                + (size_of::<CSiftLive2BoundsHdr>() as u64);
            let n = bh.nentries.min(SIFT_LIVE2_BOUNDS_MAX);
            let entries = host_alloc_arr_checked::<SiftLive2BoundEntry>(
                r3_host_mcxt_current(),
                n as usize,
                false,
                false,
            );
            let eraw = entries.cast::<c_void>();
            check_r3(
                r3_seg_live_copy(
                    &l,
                    off,
                    (n as usize) * size_of::<SiftLive2BoundEntry>(),
                    entries.cast::<u8>(),
                    &mut eb,
                ),
                &eb,
            );
            if sift_live2_bounds_checksum(entries.cast(), bh.nentries) != bh.checksum {
                r3_host_pfree(eraw);
                walk_corrupt_fmt(
                    seg,
                    format_args!(
                        "Bound override checksum mismatch ({} entries).",
                        bh.nentries
                    ),
                );
            }
            let mut reason: c_int = 0;
            let bad = sift_rs_verify_live2_bounds(
                entries,
                bh.nentries,
                (*(*seg).hdr).sb_lo,
                (*(*seg).hdr).sb_hi,
                &mut reason,
            );
            if bad >= 0 {
                let bad_sb = (*entries.add(bad as usize)).sb;
                let msg = if reason == 1 {
                    format!(
                        "Bound override SB {bad_sb} outside segment range {}-{}.",
                        (*(*seg).hdr).sb_lo,
                        (*(*seg).hdr).sb_hi
                    )
                } else {
                    format!("Bound override entries out of order at {}.", bad as u32)
                };
                let mut sbuf = [0u8; 256];
                let nn = msg.len().min(sbuf.len() - 1);
                sbuf[..nn].copy_from_slice(&msg.as_bytes()[..nn]);
                drop(msg);
                r3_host_pfree(eraw);
                walk_corrupt(seg, core::str::from_utf8_unchecked(&sbuf[..nn]));
            }
            r3_host_pfree(eraw);
        }
    }
}

pub(super) unsafe fn verify_dead2(w: *mut Walk) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: verifies dead-posting counts per term slot in live2 table.
    unsafe {
        let seg = (*w).seg;
        let l = seg_live_of(seg);
        let mut h = CSiftLive2HeaderData::default();
        check_r3(r3_seg_live2_header(&l, &mut h, &mut eb), &eb);
        if h.tbl_ndead == h.ndead {
            let nslots = h.nslots.max(1) as usize;
            let cur = r3_host_mcxt_current();
            let have = host_alloc_arr_checked::<u32>(cur, nslots, false, false);
            let want = host_alloc_arr_checked::<u32>(cur, nslots, false, false);
            let have_raw = have.cast::<c_void>();
            let want_raw = want.cast::<c_void>();
            if (*w).nslots != h.nslots {
                walk_corrupt_fmt(
                    seg,
                    format_args!(
                        "The dictionary has {} terms with a slot, the table {}.",
                        (*w).nslots,
                        h.nslots
                    ),
                );
            }
            check_r3(r3_host_live2_dead_all(&l, &h, have, &mut eb), &eb);
            check_r3(sift_rs_r3_count_dead(seg, &h, want, &mut eb), &eb);
            for i in 0..(h.nslots as usize) {
                if *have.add(i) != *want.add(i) {
                    r3_host_pfree(have_raw);
                    r3_host_pfree(want_raw);
                    walk_corrupt_fmt(
                        seg,
                        format_args!(
                            "The table counts {} dead postings for slot {i}, the postings {}.",
                            *have.add(i),
                            *want.add(i)
                        ),
                    );
                }
            }
            r3_host_pfree(have_raw);
            r3_host_pfree(want_raw);
        }
    }
}
