use super::attrs::{
    dl_code, dl_row_bytes_pack, flush_attr, flush_fields, report_write, slot_bytes, sw_pad4,
    write_region,
};
use super::{CSiftSegmentWriter, OFFMASK_BYTES};
use crate::host::{
    pg_alloc_res, pg_pfree, pg_spool_close, repalloc_res, spool_read, spool_rewind, spool_write,
};
use crate::seg_abi::{
    CSiftAttrDirEntry, CSiftDocSBRef, CSiftFieldDlRef, CSiftFieldDlTrailer, CSiftScoreRef,
    SIFT_ATTR_HAS_FIELDDL, SIFT_ATTR_MAXCOLS, SIFT_ATTR_ZONES, SIFT_MAX_OFFSET,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEGFMT_ATTR,
    SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_PACKED, SIFT_SEGFMT_POSBLK,
    seg_chunk_encode, seg_dictw_begin, seg_postw_open, seg_sw_tell, seg_sw_write,
    seg_sw_write_spool,
};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
pub(super) unsafe fn flush_sb(w: &mut CSiftSegmentWriter) -> Result<(), SiftError> {
    if w.sb_ndocs == 0 {
        return Ok(());
    }
    let code = dl_code(w, w.sb_maxdl);
    unsafe {
        let mut om_vec = vec![0u64; SIFT_SB_PAGES * SIFT_OFFMASK_WORDS];
        let mut np = 0usize;
        for p in 0..SIFT_SB_PAGES {
            if ((w.pagemask[p / 64] >> (p % 64)) & 1) != 0 {
                sift_pg_base::guard::copy_opt(
                    w.offmask.add(p * SIFT_OFFMASK_WORDS),
                    om_vec.as_mut_ptr().add(np * SIFT_OFFMASK_WORDS),
                    SIFT_OFFMASK_WORDS,
                );
                np += 1;
            }
        }
        if !w.liverows.is_null() {
            write_region(w, om_vec.as_ptr(), np)?;
        }
        let mut pm = [0u64; 4];
        pm[..SIFT_PAGEMASK_WORDS].copy_from_slice(&w.pagemask);
        let clen = seg_chunk_encode(pm.as_ptr(), om_vec.as_ptr(), ptr::null_mut());
        let mut chunk = vec![0u8; clen as usize];
        let _clen2 = seg_chunk_encode(pm.as_ptr(), om_vec.as_ptr(), chunk.as_mut_ptr());
        if w.attr.ncols > 0 {
            flush_attr(w)?;
        }
        if w.nf > 0 {
            flush_fields(w)?;
        }
        sw_pad4(w.sw)?;
        let sbref = CSiftDocSBRef {
            sb: w.sb,
            ndocs: w.sb_ndocs,
            off: seg_sw_tell(w.sw),
        };
        spool_write(
            w.sbdir,
            (&raw const sbref).cast(),
            size_of::<CSiftDocSBRef>(),
        )?;
        w.nsb += 1;
        let hdr = [w.sb_ndocs | ((code as u32) << 30), clen];
        seg_sw_write(w.sw, hdr.as_ptr().cast(), size_of::<[u32; 2]>())?;
        seg_sw_write(w.sw, chunk.as_ptr().cast(), clen as usize)?;
        sw_pad4(w.sw)?;
        for p in 0..SIFT_SB_PAGES {
            if ((w.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                continue;
            }
            let mut buf = [0u8; SIFT_MAX_OFFSET];
            let (row_bytes, rlen) = dl_row_bytes_pack(
                w.dl.add(w.rowstart[p] as usize),
                w.maxoff[p] as usize,
                code,
                &mut buf,
            );
            seg_sw_write(w.sw, row_bytes.cast(), rlen)?;
            sift_pg_base::guard::opt_slice_mut(
                w.offmask.add(p * SIFT_OFFMASK_WORDS),
                SIFT_OFFMASK_WORDS,
            )
            .fill(0);
            w.maxoff[p] = 0;
        }
        w.pagemask.fill(0);
        sift_pg_base::guard::opt_slice_mut(w.dl, w.nslots as usize).fill(0);
        let cap = w.slotcap as usize;
        for f in 0..(w.nf as usize) {
            sift_pg_base::guard::opt_slice_mut(w.fdl.add(f * cap), w.nslots as usize).fill(0);
        }
        w.nslots = 0;
        w.sb_ndocs = 0;
        w.sb_maxdl = 0;
    }
    Ok(())
}
pub(super) unsafe fn reserve_slots(w: &mut CSiftSegmentWriter, need: u32) -> Result<(), SiftError> {
    if need <= w.slotcap {
        return Ok(());
    }
    let cap = need.max(w.slotcap.saturating_mul(2));
    unsafe {
        w.pool.used += slot_bytes(w, cap) - slot_bytes(w, w.slotcap);
        w.dl = repalloc_res(w.dl, (cap as usize) * size_of::<u16>(), false)?;
        sift_pg_base::guard::opt_slice_mut(
            w.dl.add(w.slotcap as usize),
            (cap - w.slotcap) as usize,
        )
        .fill(0);
        if w.nf > 0 {
            let fdl = pg_alloc_res::<u16>(
                w.mcxt,
                (w.nf as usize) * (cap as usize) * size_of::<u16>(),
                true,
                false,
            )?;
            for f in 0..(w.nf as usize) {
                sift_pg_base::guard::copy_opt(
                    w.fdl.add(f * (w.slotcap as usize)),
                    fdl.add(f * (cap as usize)),
                    w.nslots as usize,
                );
            }
            pg_pfree(w.fdl);
            w.fdl = fdl;
        }
        w.slotcap = cap;
    }
    Ok(())
}
pub(super) unsafe fn postw_open(w: &mut CSiftSegmentWriter) {
    // SAFETY: `w` holds valid writer handles.
    w.pw = unsafe { seg_postw_open(w.sw, &raw const w.rf, w.mcxt, w.spool_bytes, w.fmt) };
}
unsafe fn write_trailer(w: &mut CSiftSegmentWriter) -> Result<(), SiftError> {
    unsafe {
        let recs_end = seg_sw_tell(w.sw);
        let mut astart = [0u64; SIFT_ATTR_MAXCOLS];
        let mut fstart = 0u64;
        let nc = w.attr.ncols.max(0) as u32;
        let colflags = if nc > 0 { nc | SIFT_ATTR_ZONES } else { 0 }
            | if w.fmt >= SIFT_SEGFMT_F21 && w.nf > 0 {
                SIFT_ATTR_HAS_FIELDDL
            } else {
                0
            };
        for (c, slot) in astart.iter_mut().enumerate().take(nc as usize) {
            *slot = seg_sw_tell(w.sw);
            seg_sw_write_spool(w.sw, w.arecs[c].cast())?;
            w.arecs[c] = ptr::null_mut();
        }
        if w.nf > 0 {
            fstart = seg_sw_tell(w.sw);
            seg_sw_write_spool(w.sw, w.frecs.cast())?;
            w.frecs = ptr::null_mut();
            sw_pad4(w.sw)?;
        }
        seg_sw_write_spool(w.sw, w.sbdir.cast())?;
        if nc > 0 {
            spool_rewind(w.adir)?;
            for _ in 0..w.nsb {
                for &base_off in astart.iter().take(nc as usize) {
                    let mut entry = CSiftAttrDirEntry::default();
                    spool_read(
                        w.adir,
                        (&raw mut entry).cast(),
                        size_of::<CSiftAttrDirEntry>(),
                    )?;
                    entry.rf.off += base_off;
                    seg_sw_write(
                        w.sw,
                        (&raw const entry).cast(),
                        size_of::<CSiftAttrDirEntry>(),
                    )?;
                }
            }
            pg_spool_close(w.adir);
        }
        if w.nf > 0 {
            w.ft.fdir_off = seg_sw_tell(w.sw);
            spool_rewind(w.fdir)?;
            for _ in 0..((w.nsb as usize) * (w.nf as usize)) {
                let mut entry = CSiftFieldDlRef::default();
                spool_read(
                    w.fdir,
                    (&raw mut entry).cast(),
                    size_of::<CSiftFieldDlRef>(),
                )?;
                entry.off += fstart;
                seg_sw_write(
                    w.sw,
                    (&raw const entry).cast(),
                    size_of::<CSiftFieldDlRef>(),
                )?;
            }
            pg_spool_close(w.fdir);
            seg_sw_write(
                w.sw,
                (&raw const w.ft).cast(),
                size_of::<CSiftFieldDlTrailer>(),
            )?;
        }
        for (p, sz) in [
            ((&raw const recs_end).cast::<u8>(), size_of::<u64>()),
            ((&raw const colflags).cast::<u8>(), size_of::<u32>()),
            ((&raw const w.nsb).cast::<u8>(), size_of::<u32>()),
        ] {
            seg_sw_write(w.sw, p.cast(), sz)?;
        }
    }
    Ok(())
}
pub(super) fn score_ref_of(w: &CSiftSegmentWriter) -> CSiftScoreRef {
    let mut rf = w.rf;
    rf.avgdl = (w.sum_dl as f64 / w.ndocs as f64) as f32;
    if w.fmt >= SIFT_SEGFMT_FIELDLIVE {
        for f in 0..(w.nf.max(0) as usize) {
            rf.avgdl_ref[f] = (w.ft.sum_dl[f] as f64 / w.ndocs as f64) as f32;
        }
    }
    rf
}
pub(super) unsafe fn finish_docs_rs(w: &mut CSiftSegmentWriter) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(w.mcxt);
        let res = (|| -> Result<(), SiftError> {
            if w.ndocs == 0 {
                return Err(SiftError::invariant("sift: segment terms without docs"));
            }
            flush_sb(w)?;
            w.hdr.sb_hi = w.sb;
            sw_pad4(w.sw)?;
            if w.fmt >= SIFT_SEGFMT_ATTR {
                write_trailer(w)?;
            } else {
                seg_sw_write_spool(w.sw, w.sbdir.cast())?;
                seg_sw_write(w.sw, (&raw const w.nsb).cast(), size_of::<u32>())?;
            }
            report_write(w)?;
            let pos = seg_sw_tell(w.sw);
            w.hdr.sections[SIFT_SEC_DOCMAP].len = pos;
            w.hdr.sections[SIFT_SEC_POSTINGS].off = pos;
            w.rf = score_ref_of(w);
            w.pool.used = w
                .pool
                .used
                .saturating_sub(OFFMASK_BYTES + slot_bytes(w, w.slotcap));
            pg_pfree(w.offmask);
            w.offmask = ptr::null_mut();
            pg_pfree(w.dl);
            w.dl = ptr::null_mut();
            if !w.fdl.is_null() {
                pg_pfree(w.fdl);
                w.fdl = ptr::null_mut();
            }
            Ok(())
        })();
        drop(_old_mcxt);
        res
    }
}
pub(super) unsafe fn start_terms(w: &mut CSiftSegmentWriter) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(w.mcxt);
        let res = (|| -> Result<(), SiftError> {
            if !w.offmask.is_null() {
                finish_docs_rs(w)?;
            }
            postw_open(w);
            w.dw = seg_dictw_begin(
                w.sw,
                w.fmt >= SIFT_SEGFMT_PACKED,
                w.fmt >= SIFT_SEGFMT_POSBLK,
                w.fmt >= SIFT_SEGFMT_F21,
                &raw mut w.pool,
                w.arena,
                w.external_fst,
            )?;
            Ok(())
        })();
        drop(_old_mcxt);
        res
    }
}
