use super::attrs::{
    dl_code, dl_row_bytes_pack, flush_attr, flush_fields, report_write, slot_bytes, sw_pad4, write_region,
};
use super::{CSiftSegmentWriter, OFFMASK_BYTES, docs_finished, opened, taken};
use crate::chunk::encode_chunk;
use crate::dict_api::{dict_writer_begin, sift_dict_writer_external_fst};
use crate::host::pg_pfree;
use crate::postw_api::sift_postw_begin;
use crate::record::{bytes_of, bytes_of_mut};
use crate::seg_abi::GroupPages;
use crate::seg_abi::SegFormat;
use crate::seg_abi::{
    CSiftAttrDirEntry, CSiftDocSBRef, CSiftFieldDlRef, CSiftScoreRef, SIFT_ATTR_HAS_FIELDDL, SIFT_ATTR_MAXCOLS,
    SIFT_ATTR_ZONES, SIFT_MAX_OFFSET, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS,
    SIFT_SEGFMT_ATTR, SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_PACKED, SIFT_SEGFMT_POSBLK, seg_sw_tell,
    seg_sw_write,
};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
pub(super) unsafe fn flush_sb(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    if w.sb_ndocs == 0 {
        return Ok(());
    }
    let code = dl_code(w, w.sb_maxdl);
    unsafe {
        let mut om_vec = vec![0u64; SIFT_SB_PAGES * SIFT_OFFMASK_WORDS];
        let mut np = 0usize;
        let offmask = &w.slots.as_ref().ok_or_else(docs_finished)?.offmask;
        for p in 0..SIFT_SB_PAGES {
            if ((w.pagemask[p / 64] >> (p % 64)) & 1) != 0 {
                om_vec[np * SIFT_OFFMASK_WORDS..(np + 1) * SIFT_OFFMASK_WORDS]
                    .copy_from_slice(&offmask[p * SIFT_OFFMASK_WORDS..(p + 1) * SIFT_OFFMASK_WORDS]);
                np += 1;
            }
        }
        if w.liverows.is_some() {
            write_region(w, &om_vec[..np * SIFT_OFFMASK_WORDS])?;
        }
        let mut pm = GroupPages::default();
        pm[..SIFT_PAGEMASK_WORDS].copy_from_slice(&w.pagemask);
        let chunk = encode_chunk(&pm, &om_vec);
        if !w.attr.is_empty() {
            flush_attr(w)?;
        }
        if w.nf > 0 {
            flush_fields(w)?;
        }
        sw_pad4(&mut *w.sw)?;
        let sbref = CSiftDocSBRef { sb: w.sb, ndocs: w.sb_ndocs, off: seg_sw_tell(&*w.sw) };
        opened(&w.sbdir)?.write(bytes_of(&sbref))?;
        w.nsb += 1;
        let hdr = [w.sb_ndocs | ((code as u32) << 30), chunk.len() as u32];
        seg_sw_write(&mut *w.sw, hdr.map(u32::to_ne_bytes).as_flattened())?;
        seg_sw_write(&mut *w.sw, &chunk)?;
        sw_pad4(&mut *w.sw)?;
        let slots = w.slots.as_mut().ok_or_else(docs_finished)?;
        for p in 0..SIFT_SB_PAGES {
            if ((w.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                continue;
            }
            let mut buf = [0u8; 2 * SIFT_MAX_OFFSET];
            let start = w.rowstart[p] as usize;
            let row = &slots.dl[start..start + w.maxoff[p] as usize];
            seg_sw_write(&mut *w.sw, dl_row_bytes_pack(row, code, &mut buf))?;
            slots.offmask[p * SIFT_OFFMASK_WORDS..(p + 1) * SIFT_OFFMASK_WORDS].fill(0);
            w.maxoff[p] = 0;
        }
        w.pagemask.fill(0);
        slots.dl[..w.nslots as usize].fill(0);
        let cap = w.slotcap as usize;
        for f in 0..(w.nf as usize) {
            slots.fdl[f * cap..f * cap + w.nslots as usize].fill(0);
        }
        w.nslots = 0;
        w.sb_ndocs = 0;
        w.sb_maxdl = 0;
    }
    Ok(())
}
pub(super) unsafe fn reserve_slots(w: &mut CSiftSegmentWriter<'_>, need: u32) -> Result<(), SiftError> {
    if need <= w.slotcap {
        return Ok(());
    }
    let cap = need.max(w.slotcap.saturating_mul(2));
    unsafe {
        w.pool.used += slot_bytes(w, cap) - slot_bytes(w, w.slotcap);
        let n = w.nslots as usize;
        let slots = w.slots.as_mut().ok_or_else(docs_finished)?;
        let dl = super::docs::zero_slots(w.mcxt, cap as usize)?;
        dl[..n].copy_from_slice(&slots.dl[..n]);
        pg_pfree(core::mem::replace(&mut slots.dl, dl).as_mut_ptr());
        if w.nf > 0 {
            let fdl = super::docs::zero_slots(w.mcxt, w.nf as usize * cap as usize)?;
            for (out, src) in fdl.chunks_exact_mut(cap as usize).zip(slots.fdl.chunks_exact(w.slotcap as usize)) {
                out[..n].copy_from_slice(&src[..n]);
            }
            pg_pfree(core::mem::replace(&mut slots.fdl, fdl).as_mut_ptr());
        }
        w.slotcap = cap;
    }
    Ok(())
}
pub(super) unsafe fn postw_open(w: &mut CSiftSegmentWriter<'_>) {
    // SAFETY: `w` holds valid writer handles.
    w.pw = unsafe { sift_postw_begin(w.sw, &raw const w.rf, crate::host::context_ptr(w.mcxt)) };
    // SAFETY: the posting writer just began.
    unsafe { &mut *w.pw }.configure(w.spool_bytes, SegFormat(w.fmt));
}
unsafe fn write_trailer(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    unsafe {
        let recs_end = seg_sw_tell(&*w.sw);
        let mut astart = [0u64; SIFT_ATTR_MAXCOLS];
        let mut fstart = 0u64;
        let nc = w.attr.columns() as u32;
        let colflags = if nc > 0 { nc | SIFT_ATTR_ZONES } else { 0 }
            | if w.fmt >= SIFT_SEGFMT_F21 && w.nf > 0 { SIFT_ATTR_HAS_FIELDDL } else { 0 };
        for (c, slot) in astart.iter_mut().enumerate().take(nc as usize) {
            *slot = seg_sw_tell(&*w.sw);
            taken(&mut w.arecs[c])?.drain_into(&mut *w.sw)?;
        }
        if w.nf > 0 {
            fstart = seg_sw_tell(&*w.sw);
            taken(&mut w.frecs)?.drain_into(&mut *w.sw)?;
            sw_pad4(&mut *w.sw)?;
        }
        taken(&mut w.sbdir)?.drain_into(&mut *w.sw)?;
        if nc > 0 {
            let adir = taken(&mut w.adir)?;
            adir.rewind()?;
            for _ in 0..w.nsb {
                for &base_off in astart.iter().take(nc as usize) {
                    let mut entry = CSiftAttrDirEntry::default();
                    adir.read(bytes_of_mut(&mut entry))?;
                    entry.rf.off += base_off;
                    seg_sw_write(&mut *w.sw, bytes_of(&entry))?;
                }
            }
        }
        if w.nf > 0 {
            w.ft.fdir_off = seg_sw_tell(&*w.sw);
            let fdir = taken(&mut w.fdir)?;
            fdir.rewind()?;
            for _ in 0..((w.nsb as usize) * (w.nf as usize)) {
                let mut entry = CSiftFieldDlRef::default();
                fdir.read(bytes_of_mut(&mut entry))?;
                entry.off += fstart;
                seg_sw_write(&mut *w.sw, bytes_of(&entry))?;
            }
            seg_sw_write(&mut *w.sw, bytes_of(&w.ft))?;
        }
        for bytes in [&recs_end.to_ne_bytes()[..], &colflags.to_ne_bytes(), &w.nsb.to_ne_bytes()] {
            seg_sw_write(&mut *w.sw, bytes)?;
        }
    }
    Ok(())
}
pub(super) fn score_ref_of(w: &CSiftSegmentWriter<'_>) -> CSiftScoreRef {
    let mut rf = w.rf;
    rf.avgdl = (w.sum_dl as f64 / w.ndocs as f64) as f32;
    if w.fmt >= SIFT_SEGFMT_FIELDLIVE {
        for f in 0..(w.nf.max(0) as usize) {
            rf.avgdl_ref[f] = (w.ft.sum_dl[f] as f64 / w.ndocs as f64) as f32;
        }
    }
    rf
}
pub(super) unsafe fn finish_docs_rs(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(crate::host::context_ptr(w.mcxt));
        let res = (|| -> Result<(), SiftError> {
            if w.ndocs == 0 {
                return Err(SiftError::invariant("sift: segment terms without docs"));
            }
            flush_sb(w)?;
            w.hdr.sb_hi = w.sb;
            sw_pad4(&mut *w.sw)?;
            if w.fmt >= SIFT_SEGFMT_ATTR {
                write_trailer(w)?;
            } else {
                taken(&mut w.sbdir)?.drain_into(&mut *w.sw)?;
                seg_sw_write(&mut *w.sw, &w.nsb.to_ne_bytes())?;
            }
            report_write(w)?;
            let pos = seg_sw_tell(&*w.sw);
            w.hdr.sections[SIFT_SEC_DOCMAP].len = pos;
            w.hdr.sections[SIFT_SEC_POSTINGS].off = pos;
            w.rf = score_ref_of(w);
            w.pool.used = w.pool.used.saturating_sub(OFFMASK_BYTES + slot_bytes(w, w.slotcap));
            let slots = w.slots.take().ok_or_else(docs_finished)?;
            pg_pfree(slots.offmask.as_mut_ptr());
            pg_pfree(slots.dl.as_mut_ptr());
            if !slots.fdl.is_empty() {
                pg_pfree(slots.fdl.as_mut_ptr());
            }
            Ok(())
        })();
        drop(_old_mcxt);
        res
    }
}
pub(super) unsafe fn start_terms(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(crate::host::context_ptr(w.mcxt));
        let res = (|| -> Result<(), SiftError> {
            if w.slots.is_some() {
                finish_docs_rs(w)?;
            }
            postw_open(w);
            let (packed, posblk, f21) =
                (w.fmt >= SIFT_SEGFMT_PACKED, w.fmt >= SIFT_SEGFMT_POSBLK, w.fmt >= SIFT_SEGFMT_F21);
            let dw = dict_writer_begin(w.sw, packed, posblk, f21, &mut w.pool, w.arena)?;
            if w.external_fst {
                sift_dict_writer_external_fst(&mut *dw);
            }
            w.dw = dw.cast();
            Ok(())
        })();
        drop(_old_mcxt);
        res
    }
}
