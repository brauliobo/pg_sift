use super::attrs::{attr_spool, report_write, slot_bytes, take_attr, write_segfmt};
use super::sb::{finish_docs_rs, flush_sb, reserve_slots};
use super::{CSiftSegmentWriter, OFFMASK_BYTES};
use crate::host::{alloc_typed, pg_alloc_res, spool_budget, spool_pool};
use crate::seg_abi::{
    CSiftAttrSrc, CSiftFieldDlTrailer, CSiftScoreRef, SIFT_ATTR_MAXCOLS, SIFT_AV_NULL,
    SIFT_AV_VALUE, SIFT_FIELDDL_MAGIC, SIFT_MAX_FIELDS, SIFT_MAX_OFFSET, SIFT_SB_PAGES,
    SIFT_SEGFMT_ATTR, SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_LIVEROWS,
    seg_sw_begin, seg_test_segfmt, seg_wt_bm25_f21, sift_block_sb, sift_key_block,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
/* ---- Fallible segment writer operations ---- */
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_segw_begin(
    wt: *mut sift_abi::HostWriteTarget,
    seg_gen: u64,
    rf: *const CSiftScoreRef,
    mcxt: *mut sift_abi::HostMemCtx,
    positions: bool,
    budget: usize,
) -> Result<*mut CSiftSegmentWriter, SiftError> {
    unsafe {
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(mcxt);
        let res = (|| -> Result<*mut CSiftSegmentWriter, SiftError> {
            let raw = alloc_typed::<CSiftSegmentWriter>(mcxt, 1, true, false)?;
            let w = &mut *raw;
            w.wt = wt;
            w.seg_gen = seg_gen;
            w.fmt = write_segfmt(seg_wt_bm25_f21(wt));
            w.mcxt = mcxt;
            w.rf = *rf;
            w.positions = positions;
            w.pool.budget = crate::runs::entry::merge_writer_bytes(budget);
            w.sw = seg_sw_begin(wt, seg_gen)?;
            w.offmask = pg_alloc_res(mcxt, OFFMASK_BYTES, true, false)?;
            w.slotcap = SIFT_MAX_OFFSET as u32;
            w.dl = pg_alloc_res(mcxt, (w.slotcap as usize) * size_of::<u16>(), true, false)?;
            w.pool.used = OFFMASK_BYTES + slot_bytes(w, w.slotcap);
            w.sbdir = spool_pool(&raw mut w.pool)?;
            if w.fmt >= SIFT_SEGFMT_LIVEROWS {
                let live_budget = w.pool.budget / 16;
                w.pool.budget -= live_budget;
                w.liverows = spool_budget(live_budget)?;
                w.reg = spool_pool(&raw mut w.pool)?;
            }
            w.termlen = -1;
            Ok(raw)
        })();
        drop(_old_mcxt);
        res
    }
}
pub unsafe fn sift_rs_r3_segw_fields(
    w: *mut CSiftSegmentWriter,
    nfields: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *w;
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(w.mcxt);
        let res = (|| -> Result<(), SiftError> {
            if w.ndocs != 0 || nfields <= 0 || (nfields as usize) > SIFT_MAX_FIELDS {
                return Err(SiftError::invariant(
                    "sift: field lengths after the first doc or invalid field count",
                ));
            }
            let knob = seg_test_segfmt();
            if knob > 0 && (knob as u8) < SIFT_SEGFMT_FIELDDL {
                return Ok(());
            }
            w.nf = nfields;
            w.fmt = w.fmt.max(SIFT_SEGFMT_FIELDLIVE);
            if knob > 0 {
                w.fmt = w.fmt.min(knob as u8);
            }
            let bytes = (nfields as usize) * (w.slotcap as usize) * size_of::<u16>();
            w.fdl = pg_alloc_res(w.mcxt, bytes, true, false)?;
            w.pool.used += bytes;
            w.frecs = spool_pool(&raw mut w.pool)?;
            w.fdir = spool_pool(&raw mut w.pool)?;
            w.ft = CSiftFieldDlTrailer {
                magic: SIFT_FIELDDL_MAGIC,
                nfields: nfields as u32,
                ..CSiftFieldDlTrailer::default()
            };
            Ok(())
        })();
        drop(_old_mcxt);
        res
    }
}
pub unsafe fn sift_rs_r3_segw_attrs(
    w: *mut CSiftSegmentWriter,
    src: *const CSiftAttrSrc,
) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *w;
        let s = &*src;
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(w.mcxt);
        let res = (|| -> Result<(), SiftError> {
            if w.ndocs != 0 || s.ncols <= 0 || (s.ncols as usize) > SIFT_ATTR_MAXCOLS {
                return Err(SiftError::invariant(
                    "sift: INCLUDE columns after the first doc or invalid count",
                ));
            }
            w.attr = *s;
            w.fmt = w.fmt.max(SIFT_SEGFMT_ATTR);
            for c in 0..(s.ncols as usize) {
                w.arecs[c] = attr_spool(w)?;
            }
            w.adir = spool_pool(&raw mut w.pool)?;
            Ok(())
        })();
        drop(_old_mcxt);
        res
    }
}
pub unsafe fn sift_rs_r3_segw_captured_attrs(
    w: *mut CSiftSegmentWriter,
    layout: u16,
) -> Result<(), SiftError> {
    let ncols = i32::from(layout & 0xff);
    let mask = (layout >> 8) as u8;
    let mut src = CSiftAttrSrc {
        ncols,
        intlike: [false; SIFT_ATTR_MAXCOLS],
        fetch: None,
        arg: ptr::null_mut(),
        close: None,
    };
    for c in 0..(ncols.max(0) as usize).min(SIFT_ATTR_MAXCOLS) {
        src.intlike[c] = ((mask >> c) & 1) != 0;
    }
    unsafe { sift_rs_r3_segw_attrs(w, &raw const src) }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_segw_add_docs_attrs(
    w: *mut CSiftSegmentWriter,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    values: *const i64,
    nulls: *const u8,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let w = &mut *w;
        if !w.pw.is_null() {
            return Err(SiftError::invariant(
                "sift: segment docs must be added before terms",
            ));
        }
        if w.nf > 0 && fdl.is_null() {
            return Err(SiftError::invariant(
                "sift: missing field lengths for fielded segment",
            ));
        }
        for i in 0..(n.max(0) as usize) {
            let k = *keys.add(i);
            let blk = sift_key_block(k);
            let off = (k & 0xFFFF) as u32;
            let page = (blk as usize) & (SIFT_SB_PAGES - 1);
            let d = *dl.add(i);
            if (w.ndocs > 0 && k <= w.last) || off < 1 || (off as usize) > SIFT_MAX_OFFSET {
                return Err(SiftError::invariant(
                    "sift: segment doc out of order or invalid offset",
                ));
            }
            let sb = sift_block_sb(blk);
            if sb != w.sb {
                flush_sb(w)?;
                w.sb = sb;
            }
            if w.ndocs == 0 {
                w.hdr.sb_lo = w.sb;
            }
            if ((w.pagemask[page / 64] >> (page % 64)) & 1) == 0 {
                w.rowstart[page] = w.nslots;
            }
            reserve_slots(w, w.rowstart[page] + off)?;
            w.nslots = w.rowstart[page] + off;
            w.pagemask[page / 64] |= 1u64 << (page % 64);
            let om_idx = page * SIFT_OFFMASK_WORDS + ((off - 1) as usize) / 64;
            *w.offmask.add(om_idx) |= 1u64 << ((off - 1) % 64);
            *w.dl.add((w.nslots - 1) as usize) = d;
            let nf = w.nf.max(0) as usize;
            let cap = w.slotcap as usize;
            for f in 0..nf {
                let fv = *fdl.add(i * nf + f);
                *w.fdl.add(f * cap + (w.nslots - 1) as usize) = fv;
                w.ft.sum_dl[f] += u64::from(fv);
                if fv > 0 {
                    w.ft.ndocs_nz[f] += 1;
                }
            }
            if !values.is_null() {
                let ncols = w.attr.ncols.max(0) as usize;
                let nm = *nulls.add(i);
                for c in 0..ncols {
                    if w.attr.intlike[c] {
                        let st_v = if ((nm >> c) & 1) != 0 {
                            SIFT_AV_NULL
                        } else {
                            SIFT_AV_VALUE
                        };
                        take_attr(w, c, *values.add(i * ncols + c), st_v)?;
                    }
                }
            }
            w.maxoff[page] = w.maxoff[page].max(off as u16);
            w.sb_maxdl = w.sb_maxdl.max(d);
            w.sb_ndocs += 1;
            w.ndocs += 1;
            w.sum_dl += u64::from(d);
            w.last = k;
        }
        if w.progress.is_some() && w.ndocs - w.reported_docs >= 1024 {
            report_write(w)?;
            w.reported_docs = w.ndocs;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_segw_finish_docs(w: &mut CSiftSegmentWriter) -> Result<(), SiftError> {
    unsafe { finish_docs_rs(w) }
}
