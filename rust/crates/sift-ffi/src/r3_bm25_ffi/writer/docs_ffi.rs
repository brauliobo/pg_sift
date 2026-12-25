//! Document-ingestion C-ABI entrypoints for `CSiftSegmentWriter`.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::host::{r3_host_alloc, r3_host_mcxt_switch, r3_host_spool_budget, set_err};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftAttrSrc, CSiftFieldDlTrailer, CSiftScoreRef, SIFT_ATTR_MAXCOLS, SIFT_AV_NULL,
    SIFT_AV_VALUE, SIFT_FIELDDL_MAGIC, SIFT_MAX_FIELDS, SIFT_MAX_OFFSET, SIFT_SB_PAGES,
    SIFT_SEGFMT_ATTR, SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_LIVEROWS,
    r3_seg_spool_pool, r3_seg_sw_begin, r3_seg_test_segfmt, r3_seg_wt_bm25_f21, sift_block_sb,
    sift_key_block,
};

use super::attrs::{attr_spool, report_write, slot_bytes, take_attr, write_segfmt};
use super::sb::{finish_docs_rs, flush_sb, reserve_slots};
use super::{CSiftSegmentWriter, OFFMASK_BYTES};

/* ---- Fallible C-ABI entrypoints (wrapped by 3-line C trampolines in r3_seg.c) ---- */

/// # Safety
/// Caller provides valid `wt`, `rf`, `mcxt`, `out_w`.
pub unsafe extern "C" fn sift_rs_r3_segw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    rf: *const CSiftScoreRef,
    mcxt: *mut c_void,
    positions: bool,
    budget: usize,
    out_w: *mut *mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: host callbacks wrap fallible PG/SQLite calls in `R3_TRY`.
    unsafe {
        let old = r3_host_mcxt_switch(mcxt);
        let res = (|| -> Result<*mut CSiftSegmentWriter, SiftStatus> {
            let raw = crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftSegmentWriter>(
                mcxt, 1, true, false, err,
            )?;
            let w = &mut *raw;
            w.wt = wt;
            w.seg_gen = seg_gen;
            w.fmt = write_segfmt(r3_seg_wt_bm25_f21(wt));
            w.mcxt = mcxt;
            w.rf = *rf;
            w.positions = positions;
            w.pool.budget = budget / 4;
            status_ok(r3_seg_sw_begin(wt, seg_gen, &raw mut w.sw, err))?;
            let mut om: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                mcxt,
                OFFMASK_BYTES,
                true,
                false,
                &raw mut om,
                err,
            ))?;
            w.offmask = om.cast();
            w.slotcap = SIFT_MAX_OFFSET as u32;
            let mut dl: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                mcxt,
                (w.slotcap as usize) * size_of::<u16>(),
                true,
                false,
                &raw mut dl,
                err,
            ))?;
            w.dl = dl.cast();
            w.pool.used = OFFMASK_BYTES + slot_bytes(w, w.slotcap);
            status_ok(r3_seg_spool_pool(&raw mut w.pool, &raw mut w.sbdir, err))?;
            if w.fmt >= SIFT_SEGFMT_LIVEROWS {
                let live_budget = w.pool.budget / 16;
                w.pool.budget -= live_budget;
                status_ok(r3_host_spool_budget(live_budget, &raw mut w.liverows, err))?;
                status_ok(r3_seg_spool_pool(&raw mut w.pool, &raw mut w.reg, err))?;
            }
            w.termlen = -1;
            Ok(raw.cast())
        })();
        r3_host_mcxt_switch(old);
        match res {
            Ok(p) => {
                *out_w = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_fields(
    w: *mut CSiftSegmentWriter,
    nfields: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `w`.
    unsafe {
        let w = &mut *w;
        let old = r3_host_mcxt_switch(w.mcxt);
        let res = (|| -> Result<(), SiftStatus> {
            if w.ndocs != 0 || nfields <= 0 || (nfields as usize) > SIFT_MAX_FIELDS {
                return Err(set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "sift: field lengths after the first doc or invalid field count",
                ));
            }
            let knob = r3_seg_test_segfmt();
            if knob > 0 && (knob as u8) < SIFT_SEGFMT_FIELDDL {
                return Ok(());
            }
            w.nf = nfields;
            w.fmt = w.fmt.max(SIFT_SEGFMT_FIELDLIVE);
            if knob > 0 {
                w.fmt = w.fmt.min(knob as u8);
            }
            let bytes = (nfields as usize) * (w.slotcap as usize) * size_of::<u16>();
            let mut fdl: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(w.mcxt, bytes, true, false, &raw mut fdl, err))?;
            w.fdl = fdl.cast();
            w.pool.used += bytes;
            status_ok(r3_seg_spool_pool(&raw mut w.pool, &raw mut w.frecs, err))?;
            status_ok(r3_seg_spool_pool(&raw mut w.pool, &raw mut w.fdir, err))?;
            w.ft = CSiftFieldDlTrailer {
                magic: SIFT_FIELDDL_MAGIC,
                nfields: nfields as u32,
                ..CSiftFieldDlTrailer::default()
            };
            Ok(())
        })();
        r3_host_mcxt_switch(old);
        res.err().unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// `w` and `src` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_attrs(
    w: *mut CSiftSegmentWriter,
    src: *const CSiftAttrSrc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `w` and `src`.
    unsafe {
        let w = &mut *w;
        let s = &*src;
        let old = r3_host_mcxt_switch(w.mcxt);
        let res = (|| -> Result<(), SiftStatus> {
            if w.ndocs != 0 || s.ncols <= 0 || (s.ncols as usize) > SIFT_ATTR_MAXCOLS {
                return Err(set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "sift: INCLUDE columns after the first doc or invalid count",
                ));
            }
            w.attr = *s;
            w.fmt = w.fmt.max(SIFT_SEGFMT_ATTR);
            for c in 0..(s.ncols as usize) {
                w.arecs[c] = attr_spool(w, err)?;
            }
            status_ok(r3_seg_spool_pool(&raw mut w.pool, &raw mut w.adir, err))
        })();
        r3_host_mcxt_switch(old);
        res.err().unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_captured_attrs(
    w: *mut CSiftSegmentWriter,
    layout: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ncols = (layout & 0xff) as c_int;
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
    // SAFETY: forwarded to `sift_rs_r3_segw_attrs`.
    unsafe { sift_rs_r3_segw_attrs(w, &raw const src, err) }
}

/// # Safety
/// Caller provides valid `w` and arrays for `n` documents.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_r3_segw_add_docs_attrs(
    w: *mut CSiftSegmentWriter,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    values: *const i64,
    nulls: *const u8,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid slices of length `n`.
    unsafe {
        let w = &mut *w;
        if !w.pw.is_null() {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "sift: segment docs must be added before terms",
            );
        }
        if w.nf > 0 && fdl.is_null() {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "sift: missing field lengths for fielded segment",
            );
        }
        for i in 0..(n.max(0) as usize) {
            let k = *keys.add(i);
            let blk = sift_key_block(k);
            let off = (k & 0xFFFF) as u32;
            let page = (blk as usize) & (SIFT_SB_PAGES - 1);
            let d = *dl.add(i);
            if (w.ndocs > 0 && k <= w.last) || off < 1 || (off as usize) > SIFT_MAX_OFFSET {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "sift: segment doc out of order or invalid offset",
                );
            }
            let sb = sift_block_sb(blk);
            if sb != w.sb {
                if let Err(st) = flush_sb(w, err) {
                    return st;
                }
                w.sb = sb;
            }
            if w.ndocs == 0 {
                w.hdr.sb_lo = w.sb;
            }
            if ((w.pagemask[page / 64] >> (page % 64)) & 1) == 0 {
                w.rowstart[page] = w.nslots;
            }
            if let Err(st) = reserve_slots(w, w.rowstart[page] + off, err) {
                return st;
            }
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
                        if let Err(st) = take_attr(w, c, *values.add(i * ncols + c), st_v, err) {
                            return st;
                        }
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
            if let Err(st) = report_write(w, err) {
                return st;
            }
            w.reported_docs = w.ndocs;
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// `w` must be valid.
pub unsafe extern "C" fn sift_rs_r3_segw_finish_docs(
    w: *mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides valid `w`.
    unsafe { finish_docs_rs(&mut *w, err).err().unwrap_or(SiftStatus::Ok) }
}
