//! Superblock flushing, DOCMAP trailer emission, and term-phase startup.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::host::{
    r3_host_alloc, r3_host_mcxt_switch, r3_host_pfree, r3_host_repalloc, r3_host_spool_close,
    r3_host_spool_read, r3_host_spool_rewind, r3_host_spool_write, set_err,
};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftAttrDirEntry, CSiftDocSBRef, CSiftFieldDlRef, CSiftFieldDlTrailer, CSiftScoreRef,
    SIFT_ATTR_HAS_FIELDDL, SIFT_ATTR_MAXCOLS, SIFT_ATTR_ZONES, SIFT_MAX_OFFSET,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEGFMT_ATTR,
    SIFT_SEGFMT_F21, SIFT_SEGFMT_FIELDLIVE, SIFT_SEGFMT_PACKED, SIFT_SEGFMT_POSBLK,
    r3_seg_chunk_encode, r3_seg_dictw_begin, r3_seg_postw_open, r3_seg_sw_tell, r3_seg_sw_write,
    r3_seg_sw_write_spool,
};

use super::attrs::{
    dl_code, dl_row_bytes_pack, flush_attr, flush_fields, report_write, slot_bytes, sw_pad4,
    write_region,
};
use super::{CSiftSegmentWriter, OFFMASK_BYTES};

pub(super) unsafe fn flush_sb(
    w: &mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if w.sb_ndocs == 0 {
        return Ok(());
    }
    let code = dl_code(w, w.sb_maxdl);
    // SAFETY: `w.offmask`, `w.dl`, `w.fdl`, `w.sw`, and spools are valid.
    unsafe {
        let mut om_vec = vec![0u64; SIFT_SB_PAGES * SIFT_OFFMASK_WORDS];
        let mut np = 0usize;
        for p in 0..SIFT_SB_PAGES {
            if ((w.pagemask[p / 64] >> (p % 64)) & 1) != 0 {
                ptr::copy_nonoverlapping(
                    w.offmask.add(p * SIFT_OFFMASK_WORDS),
                    om_vec.as_mut_ptr().add(np * SIFT_OFFMASK_WORDS),
                    SIFT_OFFMASK_WORDS,
                );
                np += 1;
            }
        }
        if !w.liverows.is_null() {
            write_region(w, om_vec.as_ptr(), np, err)?;
        }
        let mut pm = [0u64; 4];
        pm[..SIFT_PAGEMASK_WORDS].copy_from_slice(&w.pagemask);
        let mut clen = 0u32;
        status_ok(r3_seg_chunk_encode(
            pm.as_ptr(),
            om_vec.as_ptr(),
            ptr::null_mut(),
            &raw mut clen,
            err,
        ))?;
        let mut chunk = vec![0u8; clen as usize];
        let mut clen2 = 0u32;
        status_ok(r3_seg_chunk_encode(
            pm.as_ptr(),
            om_vec.as_ptr(),
            chunk.as_mut_ptr(),
            &raw mut clen2,
            err,
        ))?;
        if w.attr.ncols > 0 {
            flush_attr(w, err)?;
        }
        if w.nf > 0 {
            flush_fields(w, err)?;
        }
        sw_pad4(w.sw, err)?;
        let sbref = CSiftDocSBRef {
            sb: w.sb,
            ndocs: w.sb_ndocs,
            off: r3_seg_sw_tell(w.sw),
        };
        status_ok(r3_host_spool_write(
            w.sbdir,
            (&raw const sbref).cast(),
            size_of::<CSiftDocSBRef>(),
            err,
        ))?;
        w.nsb += 1;
        let hdr = [w.sb_ndocs | ((code as u32) << 30), clen];
        status_ok(r3_seg_sw_write(
            w.sw,
            hdr.as_ptr().cast(),
            size_of::<[u32; 2]>(),
            err,
        ))?;
        status_ok(r3_seg_sw_write(
            w.sw,
            chunk.as_ptr().cast(),
            clen as usize,
            err,
        ))?;
        sw_pad4(w.sw, err)?;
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
            status_ok(r3_seg_sw_write(w.sw, row_bytes.cast(), rlen, err))?;
            ptr::write_bytes(w.offmask.add(p * SIFT_OFFMASK_WORDS), 0, SIFT_OFFMASK_WORDS);
            w.maxoff[p] = 0;
        }
        w.pagemask.fill(0);
        ptr::write_bytes(w.dl, 0, w.nslots as usize);
        let cap = w.slotcap as usize;
        for f in 0..(w.nf as usize) {
            ptr::write_bytes(w.fdl.add(f * cap), 0, w.nslots as usize);
        }
        w.nslots = 0;
        w.sb_ndocs = 0;
        w.sb_maxdl = 0;
    }
    Ok(())
}

pub(super) unsafe fn reserve_slots(
    w: &mut CSiftSegmentWriter,
    need: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if need <= w.slotcap {
        return Ok(());
    }
    let cap = need.max(w.slotcap.saturating_mul(2));
    // SAFETY: `w.dl` and optional `w.fdl` are valid host allocations in `w.mcxt`.
    unsafe {
        w.pool.used += slot_bytes(w, cap) - slot_bytes(w, w.slotcap);
        let mut ndl: *mut c_void = ptr::null_mut();
        status_ok(r3_host_repalloc(
            w.dl.cast(),
            (cap as usize) * size_of::<u16>(),
            false,
            &raw mut ndl,
            err,
        ))?;
        w.dl = ndl.cast();
        ptr::write_bytes(w.dl.add(w.slotcap as usize), 0, (cap - w.slotcap) as usize);
        if w.nf > 0 {
            let mut nfdl: *mut c_void = ptr::null_mut();
            status_ok(r3_host_alloc(
                w.mcxt,
                (w.nf as usize) * (cap as usize) * size_of::<u16>(),
                true,
                false,
                &raw mut nfdl,
                err,
            ))?;
            let fdl = nfdl.cast::<u16>();
            for f in 0..(w.nf as usize) {
                ptr::copy_nonoverlapping(
                    w.fdl.add(f * (w.slotcap as usize)),
                    fdl.add(f * (cap as usize)),
                    w.nslots as usize,
                );
            }
            r3_host_pfree(w.fdl.cast());
            w.fdl = fdl;
        }
        w.slotcap = cap;
    }
    Ok(())
}

pub(super) unsafe fn postw_open(
    w: &mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut pw: *mut c_void = ptr::null_mut();
    // SAFETY: `w.sw`, `w.rf`, and `w.mcxt` are valid.
    status_ok(unsafe {
        r3_seg_postw_open(
            w.sw,
            &raw const w.rf,
            w.mcxt,
            w.spool_bytes,
            w.fmt,
            &raw mut pw,
            err,
        )
    })?;
    w.pw = pw;
    Ok(())
}

unsafe fn write_trailer(
    w: &mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `w.sw` and spools are valid.
    unsafe {
        let recs_end = r3_seg_sw_tell(w.sw);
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
            *slot = r3_seg_sw_tell(w.sw);
            status_ok(r3_seg_sw_write_spool(w.sw, w.arecs[c], err))?;
            w.arecs[c] = ptr::null_mut();
        }
        if w.nf > 0 {
            fstart = r3_seg_sw_tell(w.sw);
            status_ok(r3_seg_sw_write_spool(w.sw, w.frecs, err))?;
            w.frecs = ptr::null_mut();
            sw_pad4(w.sw, err)?;
        }
        status_ok(r3_seg_sw_write_spool(w.sw, w.sbdir, err))?;
        if nc > 0 {
            status_ok(r3_host_spool_rewind(w.adir, err))?;
            for _ in 0..w.nsb {
                for &base_off in astart.iter().take(nc as usize) {
                    let mut entry = CSiftAttrDirEntry::default();
                    status_ok(r3_host_spool_read(
                        w.adir,
                        (&raw mut entry).cast(),
                        size_of::<CSiftAttrDirEntry>(),
                        err,
                    ))?;
                    entry.rf.off += base_off;
                    status_ok(r3_seg_sw_write(
                        w.sw,
                        (&raw const entry).cast(),
                        size_of::<CSiftAttrDirEntry>(),
                        err,
                    ))?;
                }
            }
            r3_host_spool_close(w.adir);
        }
        if w.nf > 0 {
            w.ft.fdir_off = r3_seg_sw_tell(w.sw);
            status_ok(r3_host_spool_rewind(w.fdir, err))?;
            for _ in 0..((w.nsb as usize) * (w.nf as usize)) {
                let mut entry = CSiftFieldDlRef::default();
                status_ok(r3_host_spool_read(
                    w.fdir,
                    (&raw mut entry).cast(),
                    size_of::<CSiftFieldDlRef>(),
                    err,
                ))?;
                entry.off += fstart;
                status_ok(r3_seg_sw_write(
                    w.sw,
                    (&raw const entry).cast(),
                    size_of::<CSiftFieldDlRef>(),
                    err,
                ))?;
            }
            r3_host_spool_close(w.fdir);
            status_ok(r3_seg_sw_write(
                w.sw,
                (&raw const w.ft).cast(),
                size_of::<CSiftFieldDlTrailer>(),
                err,
            ))?;
        }
        for (p, sz) in [
            ((&raw const recs_end).cast::<c_void>(), size_of::<u64>()),
            ((&raw const colflags).cast::<c_void>(), size_of::<u32>()),
            ((&raw const w.nsb).cast::<c_void>(), size_of::<u32>()),
        ] {
            status_ok(r3_seg_sw_write(w.sw, p, sz, err))?;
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

pub(super) unsafe fn finish_docs_rs(
    w: &mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `w.mcxt` and buffers are valid.
    unsafe {
        let old = r3_host_mcxt_switch(w.mcxt);
        let res = (|| -> Result<(), SiftStatus> {
            if w.ndocs == 0 {
                return Err(set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "sift: segment terms without docs",
                ));
            }
            flush_sb(w, err)?;
            w.hdr.sb_hi = w.sb;
            sw_pad4(w.sw, err)?;
            if w.fmt >= SIFT_SEGFMT_ATTR {
                write_trailer(w, err)?;
            } else {
                status_ok(r3_seg_sw_write_spool(w.sw, w.sbdir, err))?;
                status_ok(r3_seg_sw_write(
                    w.sw,
                    (&raw const w.nsb).cast(),
                    size_of::<u32>(),
                    err,
                ))?;
            }
            report_write(w, err)?;
            let pos = r3_seg_sw_tell(w.sw);
            w.hdr.sections[SIFT_SEC_DOCMAP].len = pos;
            w.hdr.sections[SIFT_SEC_POSTINGS].off = pos;
            w.rf = score_ref_of(w);
            w.pool.used = w
                .pool
                .used
                .saturating_sub(OFFMASK_BYTES + slot_bytes(w, w.slotcap));
            r3_host_pfree(w.offmask.cast());
            w.offmask = ptr::null_mut();
            r3_host_pfree(w.dl.cast());
            w.dl = ptr::null_mut();
            if !w.fdl.is_null() {
                r3_host_pfree(w.fdl.cast());
                w.fdl = ptr::null_mut();
            }
            Ok(())
        })();
        r3_host_mcxt_switch(old);
        res
    }
}

pub(super) unsafe fn start_terms(
    w: &mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `w.mcxt` is valid.
    unsafe {
        let old = r3_host_mcxt_switch(w.mcxt);
        let res = (|| -> Result<(), SiftStatus> {
            if !w.offmask.is_null() {
                finish_docs_rs(w, err)?;
            }
            postw_open(w, err)?;
            let mut dw: *mut c_void = ptr::null_mut();
            status_ok(r3_seg_dictw_begin(
                w.sw,
                w.fmt >= SIFT_SEGFMT_PACKED,
                w.fmt >= SIFT_SEGFMT_POSBLK,
                w.fmt >= SIFT_SEGFMT_F21,
                &raw mut w.pool,
                w.arena,
                w.external_fst,
                &raw mut dw,
                err,
            ))?;
            w.dw = dw;
            Ok(())
        })();
        r3_host_mcxt_switch(old);
        res
    }
}
