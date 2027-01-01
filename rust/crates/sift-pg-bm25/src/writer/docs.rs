use super::attrs::{attr_spool, report_write, slot_bytes, take_attr, write_segfmt};
use super::sb::{finish_docs_rs, flush_sb, reserve_slots};
use super::{CSiftSegmentWriter, DocSlots, OFFMASK_BYTES, docs_finished};
use crate::host::alloc_typed;
use crate::runs::RunSpool;
use crate::seg_abi::{
    CSiftFieldDlTrailer, CSiftScoreRef, SIFT_AV_NULL, SIFT_AV_VALUE, SIFT_FIELDDL_MAGIC, SIFT_MAX_FIELDS,
    SIFT_MAX_OFFSET, SIFT_SB_PAGES, SIFT_SEGFMT_ATTR, SIFT_SEGFMT_FIELDDL, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_LIVEROWS,
    seg_sw_begin, seg_test_segfmt, seg_wt_bm25_f21, sift_block_sb, sift_key_block,
};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::segment::attributes::AttributeLayout;
use sift_host::SiftError;
/* ---- Fallible segment writer operations ---- */
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_r3_segw_begin<'cx>(
    wt: &sift_abi::HostWriteTarget,
    seg_gen: u64,
    rf: &CSiftScoreRef,
    mcxt: &'cx sift_abi::HostMemCtx,
    positions: bool,
    budget: usize,
) -> Result<&'cx mut CSiftSegmentWriter<'cx>, SiftError> {
    unsafe {
        let wt = wt.as_ptr();
        let mcxt = Some(mcxt);
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(crate::host::context_ptr(mcxt));
        let res = (|| -> Result<&'cx mut CSiftSegmentWriter<'cx>, SiftError> {
            let raw = alloc_typed::<CSiftSegmentWriter<'_>>(mcxt, 1, true, false)?;
            let w = &mut *raw;
            w.wt = wt;
            w.seg_gen = seg_gen;
            w.fmt = write_segfmt(seg_wt_bm25_f21(wt));
            w.mcxt = mcxt;
            w.rf = *rf;
            w.positions = positions;
            w.pool.budget = crate::runs::entry::merge_writer_bytes(budget);
            w.sw = seg_sw_begin(wt, seg_gen)?;
            let offmask = zero_slots(mcxt, SIFT_SB_PAGES * SIFT_OFFMASK_WORDS)?;
            w.slotcap = SIFT_MAX_OFFSET as u32;
            w.slots = Some(DocSlots { offmask, dl: zero_slots(mcxt, w.slotcap as usize)?, fdl: &mut [] });
            w.pool.used = OFFMASK_BYTES + slot_bytes(w, w.slotcap);
            w.sbdir = Some(RunSpool::pooled(&mut w.pool)?);
            if w.fmt >= SIFT_SEGFMT_LIVEROWS {
                let live_budget = w.pool.budget / 16;
                w.pool.budget -= live_budget;
                w.liverows = Some(RunSpool::local(live_budget)?);
                w.reg = Some(RunSpool::pooled(&mut w.pool)?);
            }
            w.termlen = -1;
            Ok(w)
        })();
        drop(_old_mcxt);
        res
    }
}
pub unsafe fn sift_rs_r3_segw_fields(w: &mut CSiftSegmentWriter<'_>, nfields: c_int) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(crate::host::context_ptr(w.mcxt));
        let res = (|| -> Result<(), SiftError> {
            if w.ndocs != 0 || nfields <= 0 || (nfields as usize) > SIFT_MAX_FIELDS {
                return Err(SiftError::invariant("sift: field lengths after the first doc or invalid field count"));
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
            w.slots.as_mut().ok_or_else(docs_finished)?.fdl = zero_slots(w.mcxt, bytes / size_of::<u16>())?;
            w.pool.used += bytes;
            w.frecs = Some(RunSpool::pooled(&mut w.pool)?);
            w.fdir = Some(RunSpool::pooled(&mut w.pool)?);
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
pub(crate) unsafe fn configure_columns(w: &mut CSiftSegmentWriter<'_>, layout: u16) -> Result<(), SiftError> {
    unsafe {
        let _context = crate::dispatch::PgMcxtGuard::switch(crate::host::context_ptr(w.mcxt));
        w.attr = AttributeLayout::new(usize::from(layout & 255), (layout >> 8) as u8)?;
        #[cfg(feature = "host-pg")]
        if layout == 0 {
            use sift_pg_base::pg::McxtOps;
            let cx = sift_pg_base::pg::McxtRef::from_raw(crate::host::context_ptr(w.mcxt));
            let index = &*crate::bm25::sift_wt_index(w.wt);
            if let Some(columns) = crate::write::TableColumns::open(index, cx)? {
                w.attr = columns.layout();
                w.columns = Some(Box::new(columns));
            }
        }
        if !w.attr.is_empty() {
            w.fmt = w.fmt.max(SIFT_SEGFMT_ATTR);
            for c in 0..w.attr.columns() {
                w.arecs[c] = Some(attr_spool(w)?);
            }
            w.adir = Some(RunSpool::pooled(&mut w.pool)?);
        }
        Ok(())
    }
}
pub(crate) unsafe fn add_docs(
    w: &mut CSiftSegmentWriter<'_>,
    docs: sift_bm25::segment::batch::DocBatch<'_>,
) -> Result<(), SiftError> {
    unsafe {
        if !w.pw.is_null() {
            return Err(SiftError::invariant("sift: segment docs must be added before terms"));
        }
        if w.nf > 0 && docs.field_lengths.is_empty() {
            return Err(SiftError::invariant("sift: missing field lengths for fielded segment"));
        }
        for (i, &k) in docs.keys.iter().enumerate() {
            let blk = sift_key_block(k);
            let off = (k & 0xFFFF) as u32;
            let page = (blk as usize) & (SIFT_SB_PAGES - 1);
            let d = docs.lengths[i];
            if (w.ndocs > 0 && k <= w.last) || off < 1 || (off as usize) > SIFT_MAX_OFFSET {
                return Err(SiftError::invariant("sift: segment doc out of order or invalid offset"));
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
            let slots = w.slots.as_mut().ok_or_else(docs_finished)?;
            slots.offmask[om_idx] |= 1u64 << ((off - 1) % 64);
            slots.dl[(w.nslots - 1) as usize] = d;
            let nf = w.nf.max(0) as usize;
            let cap = w.slotcap as usize;
            for f in 0..nf {
                let fv = docs.field_lengths[i * nf + f];
                slots.fdl[f * cap + (w.nslots - 1) as usize] = fv;
                w.ft.sum_dl[f] += u64::from(fv);
                if fv > 0 {
                    w.ft.ndocs_nz[f] += 1;
                }
            }
            if let Some(attrs) = docs.attributes {
                let ncols = w.attr.columns();
                let nm = attrs.nulls[i];
                for c in 0..ncols {
                    if w.attr.is_integer(c) {
                        let st_v = if ((nm >> c) & 1) != 0 { SIFT_AV_NULL } else { SIFT_AV_VALUE };
                        take_attr(w, c, attrs.values[i * ncols + c], st_v)?;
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
        if w.ndocs - w.reported_docs >= 1024 {
            report_write(w)?;
            w.reported_docs = w.ndocs;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_r3_segw_finish_docs(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    unsafe { finish_docs_rs(w) }
}
pub(super) unsafe fn zero_slots<T: sift_pg_base::zero::FromZeros>(
    mcxt: Option<&sift_abi::HostMemCtx>,
    count: usize,
) -> Result<&mut [T], SiftError> {
    unsafe { Ok(sift_pg_base::guard::opt_slice_mut(alloc_typed(mcxt, count, true, false)?, count)) }
}
