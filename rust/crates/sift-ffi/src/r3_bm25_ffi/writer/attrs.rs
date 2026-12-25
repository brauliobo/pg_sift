//! Segment writer DL/field-DL packing and INCLUDE attribute encoding helpers.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::varint::align4;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::host::{
    r3_host_mcxt_switch, r3_host_spool_close, r3_host_spool_len, r3_host_spool_read,
    r3_host_spool_rewind, r3_host_spool_write,
};
use crate::r3_bm25_ffi::seg_abi::{
    CSiftAttrColHdr, CSiftAttrDirEntry, CSiftAttrRef, CSiftFieldDlRef, CSiftLive2RegionData,
    CSiftLive2RegionRef, SIFT_ATTR_MAXCOLS, SIFT_ATTR_MAXWIDTH, SIFT_ATTR_NOROWS, SIFT_ATTR_NOUNK,
    SIFT_ATTR_RAW, SIFT_AV_NULL, SIFT_AV_UNKNOWN, SIFT_AV_VALUE, SIFT_MAX_OFFSET, SIFT_SB_PAGES,
    SIFT_SB_SHIFT, SIFT_SEGFMT_FMT11, SIFT_SEGFMT_PACKED, SIFT_WRITE_SEGFMT, attr_row_bytes,
    dl_code_bits, dl_row_bytes, r3_seg_call_attr_fetch, r3_seg_call_progress, r3_seg_spool_pool,
    r3_seg_spool_shared, r3_seg_sw_tell, r3_seg_sw_write, r3_seg_test_segfmt,
};

use super::{CSiftAttrInput, CSiftSegmentWriter};

#[inline]
pub(super) fn slot_bytes(w: &CSiftSegmentWriter, cap: u32) -> usize {
    (1 + w.nf.max(0) as usize) * (cap as usize) * size_of::<u16>()
}

#[inline]
pub(super) fn write_segfmt(f21: bool) -> u8 {
    let base = if f21 {
        SIFT_SEGFMT_FMT11
    } else {
        SIFT_WRITE_SEGFMT
    };
    // SAFETY: reads optional test knob.
    let knob = unsafe { r3_seg_test_segfmt() };
    if knob > 0 {
        (knob as u8).min(base)
    } else {
        base
    }
}

pub(super) unsafe fn report_write(
    w: &CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if let Some(cb) = w.progress {
        // SAFETY: `r3_seg_call_progress` runs callback inside `R3_TRY`.
        status_ok(unsafe { r3_seg_call_progress(cb, w.progress_arg, w.ndocs, err) })?;
    }
    Ok(())
}

pub(super) unsafe fn sw_pad4(sw: *mut c_void, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    // SAFETY: `sw` is a valid `SiftStreamWriter`.
    unsafe {
        let pos = r3_seg_sw_tell(sw);
        let pad = (align4(pos) - pos) as usize;
        if pad > 0 {
            let zeros = [0u8; 4];
            status_ok(r3_seg_sw_write(sw, zeros.as_ptr().cast(), pad, err))?;
        }
    }
    Ok(())
}

#[inline]
pub(super) fn dl_code(w: &CSiftSegmentWriter, maxdl: u16) -> c_int {
    if w.fmt < SIFT_SEGFMT_PACKED || maxdl > 255 {
        0
    } else if maxdl > 15 {
        1
    } else {
        2
    }
}

pub(super) unsafe fn dl_row_bytes_pack(
    dl: *const u16,
    n: usize,
    code: c_int,
    buf: &mut [u8; SIFT_MAX_OFFSET],
) -> (*const u8, usize) {
    let len = dl_row_bytes(code, n);
    if code == 0 {
        return (dl.cast(), len);
    }
    let bits = dl_code_bits(code);
    buf[..len].fill(0);
    // SAFETY: `dl` has at least `n` elements.
    unsafe {
        for i in 0..n {
            let v = *dl.add(i) as u8;
            buf[(i * bits) / 8] |= v << ((i * bits) % 8);
        }
    }
    (buf.as_ptr(), len)
}

pub(super) unsafe fn write_region(
    w: &mut CSiftSegmentWriter,
    om: *const u64,
    np: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut r = CSiftLive2RegionData {
        w: 0,
        np: np as u32,
        pages: w.pagemask,
    };
    let idx = w.sb - w.hdr.sb_lo;
    let mut nw = 1usize;
    for p in 0..SIFT_SB_PAGES {
        nw = nw.max((w.maxoff[p] as usize).div_ceil(64));
    }
    r.w = (nw * size_of::<u64>()) as u32;
    // SAFETY: `w.liverows` and `w.reg` are valid spools; `om` holds `np * SIFT_OFFMASK_WORDS` u64s.
    unsafe {
        status_ok(r3_host_spool_write(
            w.liverows,
            (&raw const r).cast(),
            size_of::<CSiftLive2RegionData>(),
            err,
        ))?;
        for k in 0..np {
            status_ok(r3_host_spool_write(
                w.liverows,
                om.add(SIFT_OFFMASK_WORDS * k).cast(),
                r.w as usize,
                err,
            ))?;
        }
        let end = r3_host_spool_len(w.liverows);
        let rref = CSiftLive2RegionRef {
            after: idx + 1,
            end,
        };
        status_ok(r3_host_spool_write(
            w.reg,
            (&raw const rref).cast(),
            size_of::<CSiftLive2RegionRef>(),
            err,
        ))?;
    }
    Ok(())
}

pub(super) unsafe fn flush_fields(
    w: &mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let cap = w.slotcap as usize;
    // SAFETY: `w.fdl` has `nf * cap` elements; `w.frecs` and `w.fdir` are valid spools.
    unsafe {
        for f in 0..(w.nf as usize) {
            let mut fref = CSiftFieldDlRef {
                off: w.frec_len,
                len: 0,
                dlcode: 0,
                pad: [0; 3],
            };
            let mut maxdl = 0u16;
            for p in 0..SIFT_SB_PAGES {
                if ((w.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                    continue;
                }
                let base = f * cap + (w.rowstart[p] as usize);
                for s in 0..(w.maxoff[p] as usize) {
                    maxdl = maxdl.max(*w.fdl.add(base + s));
                }
            }
            if maxdl > 0 {
                fref.dlcode = dl_code(w, maxdl) as u8;
            }
            for p in 0..SIFT_SB_PAGES {
                if ((w.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                    continue;
                }
                if maxdl > 0 {
                    let row = w.fdl.add(f * cap + (w.rowstart[p] as usize));
                    let mut buf = [0u8; SIFT_MAX_OFFSET];
                    let (bytes, len) = dl_row_bytes_pack(
                        row,
                        w.maxoff[p] as usize,
                        c_int::from(fref.dlcode),
                        &mut buf,
                    );
                    status_ok(r3_host_spool_write(w.frecs, bytes.cast(), len, err))?;
                    fref.len += len as u32;
                }
            }
            w.frec_len += u64::from(fref.len);
            status_ok(r3_host_spool_write(
                w.fdir,
                (&raw const fref).cast(),
                size_of::<CSiftFieldDlRef>(),
                err,
            ))?;
        }
    }
    Ok(())
}

pub(super) unsafe fn attr_spool(
    w: &mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut sp: *mut c_void = ptr::null_mut();
    // SAFETY: `w.arena` or `&mut w.pool` is valid.
    status_ok(unsafe {
        if !w.arena.is_null() {
            r3_seg_spool_shared(w.arena, &raw mut sp, err)
        } else {
            r3_seg_spool_pool(&raw mut w.pool, &raw mut sp, err)
        }
    })?;
    Ok(sp)
}

pub(super) unsafe fn take_attr(
    w: &mut CSiftSegmentWriter,
    col: usize,
    value: i64,
    state: u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `col < SIFT_ATTR_MAXCOLS`; `w.mcxt` is valid.
    unsafe {
        if w.ain[col].rows.is_null() {
            let old = r3_host_mcxt_switch(w.mcxt);
            let sp = attr_spool(w, err);
            r3_host_mcxt_switch(old);
            w.ain[col].rows = sp?;
            w.ain[col].lo = i64::MAX;
            w.ain[col].hi = i64::MIN;
            w.ain[col].unknown = false;
        }
        let inp = &mut w.ain[col];
        if state == SIFT_AV_VALUE {
            inp.lo = inp.lo.min(value);
            inp.hi = inp.hi.max(value);
        }
        inp.unknown |= state == SIFT_AV_UNKNOWN;
        let mut row = [0u8; 9];
        row[..8].copy_from_slice(&value.to_ne_bytes());
        row[8] = state;
        status_ok(r3_host_spool_write(
            inp.rows,
            row.as_ptr().cast(),
            row.len(),
            err,
        ))?;
    }
    Ok(())
}

unsafe fn fetch_attrs(w: &mut CSiftSegmentWriter, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    let Some(fetch_cb) = w.attr.fetch else {
        return Ok(());
    };
    let mut offs = [0u16; SIFT_MAX_OFFSET];
    let mut vals = [0i64; SIFT_ATTR_MAXCOLS * SIFT_MAX_OFFSET];
    let mut states = [0u8; SIFT_ATTR_MAXCOLS * SIFT_MAX_OFFSET];
    // SAFETY: `w.offmask` holds `SIFT_SB_PAGES * SIFT_OFFMASK_WORDS` u64s.
    unsafe {
        for p in 0..SIFT_SB_PAGES {
            if ((w.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                continue;
            }
            let mut n = 0usize;
            for k in 0..SIFT_OFFMASK_WORDS {
                let mut m = *w.offmask.add(p * SIFT_OFFMASK_WORDS + k);
                while m != 0 {
                    offs[n] = (k * 64 + m.trailing_zeros() as usize + 1) as u16;
                    n += 1;
                    m &= m - 1;
                }
            }
            status_ok(r3_seg_call_attr_fetch(
                fetch_cb,
                w.attr.arg,
                (w.sb << SIFT_SB_SHIFT) + (p as u32),
                offs.as_ptr(),
                n as c_int,
                vals.as_mut_ptr(),
                states.as_mut_ptr(),
                err,
            ))?;
            let ncols = w.attr.ncols as usize;
            for c in 0..ncols {
                if !w.attr.intlike[c] {
                    continue;
                }
                for i in 0..n {
                    take_attr(w, c, vals[c * n + i], states[c * n + i], err)?;
                }
            }
        }
    }
    Ok(())
}

fn attr_header(inp: &CSiftAttrInput) -> CSiftAttrColHdr {
    let any = inp.lo <= inp.hi;
    let span = (inp.hi as u64).wrapping_sub(inp.lo as u64);
    let mut hdr = CSiftAttrColHdr {
        base: if any { inp.lo } else { 0 },
        unk: 0,
        reserved: 0,
        width: 0,
        flags: if inp.unknown { 0 } else { SIFT_ATTR_NOUNK },
        pad: 0,
    };
    if any && span >= (1u64 << SIFT_ATTR_MAXWIDTH) - 2 {
        hdr.width = SIFT_ATTR_RAW;
        hdr.unk = inp.hi as u64;
    } else {
        hdr.unk = if any { span + 2 } else { 1 };
        hdr.width = if hdr.unk == 0 {
            1
        } else {
            (64 - hdr.unk.leading_zeros()) as u8
        };
    }
    hdr
}

unsafe fn write_attr_page(
    out: *mut c_void,
    inp: *mut c_void,
    hdr: &CSiftAttrColHdr,
    mask: *const u64,
    maxoff: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let len = attr_row_bytes(maxoff, hdr.width) as usize;
    let mut row = [0u8; SIFT_MAX_OFFSET * 9 + 8];
    // SAFETY: `mask` holds `SIFT_OFFMASK_WORDS` u64s; `len + 8 <= row.len()`.
    unsafe {
        for s in 0..maxoff {
            if ((*mask.add(s / 64) >> (s % 64)) & 1) == 0 {
                continue;
            }
            let mut raw = [0u8; 9];
            status_ok(r3_host_spool_read(
                inp,
                raw.as_mut_ptr().cast(),
                raw.len(),
                err,
            ))?;
            let v = i64::from_ne_bytes(raw[..8].try_into().unwrap_or([0; 8]));
            let state = raw[8];
            if hdr.width == SIFT_ATTR_RAW {
                if state == SIFT_AV_VALUE {
                    row[s * 8..(s + 1) * 8].copy_from_slice(&raw[..8]);
                }
                row[maxoff * 8 + s] = state;
                continue;
            }
            let bit = (s as u64) * u64::from(hdr.width);
            let mut code = if state == SIFT_AV_NULL {
                0
            } else if state == SIFT_AV_UNKNOWN {
                hdr.unk
            } else {
                (v as u64).wrapping_sub(hdr.base as u64).wrapping_add(1)
            };
            code <<= bit & 7;
            let byte_off = (bit >> 3) as usize;
            let mut k = 0usize;
            while k < 8 && (code >> (8 * k)) != 0 {
                row[byte_off + k] |= (code >> (8 * k)) as u8;
                k += 1;
            }
        }
        status_ok(r3_host_spool_write(out, row.as_ptr().cast(), len, err))?;
    }
    Ok(())
}

pub(super) unsafe fn flush_attr(
    w: &mut CSiftSegmentWriter,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `w.attr` and spools are valid.
    unsafe {
        if w.attr.fetch.is_some() {
            fetch_attrs(w, err)?;
        }
        for c in 0..(w.attr.ncols as usize) {
            let out = w.arecs[c];
            let hdr = if w.attr.intlike[c] {
                attr_header(&w.ain[c])
            } else {
                CSiftAttrColHdr {
                    flags: SIFT_ATTR_NOROWS,
                    ..CSiftAttrColHdr::default()
                }
            };
            let start = r3_host_spool_len(out);
            status_ok(r3_host_spool_write(
                out,
                (&raw const hdr).cast(),
                size_of::<CSiftAttrColHdr>(),
                err,
            ))?;
            if w.attr.intlike[c] {
                let rows = w.ain[c].rows;
                status_ok(r3_host_spool_rewind(rows, err))?;
                for p in 0..SIFT_SB_PAGES {
                    if w.maxoff[p] != 0 {
                        write_attr_page(
                            out,
                            rows,
                            &hdr,
                            w.offmask.add(p * SIFT_OFFMASK_WORDS),
                            w.maxoff[p] as usize,
                            err,
                        )?;
                    }
                }
                r3_host_spool_close(rows);
                w.ain[c].rows = ptr::null_mut();
            }
            let total = r3_host_spool_len(out) - start;
            let entry = CSiftAttrDirEntry {
                rf: CSiftAttrRef {
                    off: start,
                    len: total as u32,
                    reserved: 0,
                },
                zone: hdr,
            };
            status_ok(r3_host_spool_write(
                w.adir,
                (&raw const entry).cast(),
                size_of::<CSiftAttrDirEntry>(),
                err,
            ))?;
            let pad = (align4(total) - total) as usize;
            if pad > 0 {
                let zeros = [0u8; 4];
                status_ok(r3_host_spool_write(out, zeros.as_ptr().cast(), pad, err))?;
            }
        }
    }
    Ok(())
}
