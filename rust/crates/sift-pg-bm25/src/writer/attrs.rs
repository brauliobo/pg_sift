use super::{CSiftAttrInput, CSiftSegmentWriter, docs_finished, opened};
use crate::record::bytes_of;
use crate::runs::RunSpool;
use core::mem::offset_of;

use crate::seg_abi::{
    CSiftAttrColHdr, CSiftAttrDirEntry, CSiftAttrRef, CSiftFieldDlRef, CSiftLive2RegionData, CSiftLive2RegionRef,
    SIFT_ATTR_MAXWIDTH, SIFT_ATTR_NOROWS, SIFT_ATTR_NOUNK, SIFT_ATTR_RAW, SIFT_AV_NULL, SIFT_AV_UNKNOWN, SIFT_AV_VALUE,
    SIFT_MAX_OFFSET, SIFT_SB_PAGES, SIFT_SEGFMT_FMT11, SIFT_SEGFMT_PACKED, SIFT_WRITE_SEGFMT, attr_row_bytes,
    dl_row_bytes, seg_sw_tell, seg_sw_write, seg_test_segfmt,
};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::varint::align4;
use sift_host::SiftError;
#[inline]
pub(super) fn slot_bytes(w: &CSiftSegmentWriter<'_>, cap: u32) -> usize {
    (1 + w.nf.max(0) as usize) * (cap as usize) * size_of::<u16>()
}
#[inline]
pub(super) fn write_segfmt(f21: bool) -> u8 {
    let base = if f21 { SIFT_SEGFMT_FMT11 } else { SIFT_WRITE_SEGFMT };
    let knob = seg_test_segfmt();
    if knob > 0 { (knob as u8).min(base) } else { base }
}
pub(super) fn report_write(_writer: &CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    if let Some(progress) = _writer.progress {
        progress.report(_writer.ndocs)?;
    }
    Ok(())
}
pub(super) fn sw_pad4(sw: &mut sift_pg_base::abi::engine::CStreamWriter) -> Result<(), SiftError> {
    let pos = seg_sw_tell(sw);
    seg_sw_write(sw, &[0u8; 4][..(align4(pos) - pos) as usize])
}
#[inline]
pub(super) fn dl_code(w: &CSiftSegmentWriter<'_>, maxdl: u16) -> c_int {
    if w.fmt < SIFT_SEGFMT_PACKED || maxdl > 255 {
        0
    } else if maxdl > 15 {
        1
    } else {
        2
    }
}
pub(super) fn dl_row_bytes_pack<'a>(dl: &[u16], code: c_int, buf: &'a mut [u8; 2 * SIFT_MAX_OFFSET]) -> &'a [u8] {
    let row = &mut buf[..dl_row_bytes(code, dl.len())];
    sift_bm25::segment::encode_dl_row(dl, row, code);
    row
}
pub(super) fn write_region(w: &mut CSiftSegmentWriter<'_>, om: &[u64]) -> Result<(), SiftError> {
    let np = om.len() / SIFT_OFFMASK_WORDS;
    let mut r = CSiftLive2RegionData { w: 0, np: np as u32, pages: w.pagemask };
    let (idx, mut nw) = (w.sb - w.hdr.sb_lo, 1usize);
    for p in 0..SIFT_SB_PAGES {
        nw = nw.max((w.maxoff[p] as usize).div_ceil(64));
    }
    r.w = (nw * size_of::<u64>()) as u32;
    let liverows = opened(&w.liverows)?;
    liverows.write(bytes_of(&r))?;
    for k in 0..np {
        let mut words = [[0u8; 8]; SIFT_OFFMASK_WORDS];
        for (out, &word) in words.iter_mut().zip(&om[k * SIFT_OFFMASK_WORDS..]) {
            *out = word.to_ne_bytes();
        }
        liverows.write(&words.as_flattened()[..r.w as usize])?;
    }
    let mut rref = [0u8; size_of::<CSiftLive2RegionRef>()];
    rref[offset_of!(CSiftLive2RegionRef, after)..][..4].copy_from_slice(&(idx + 1).to_ne_bytes());
    rref[offset_of!(CSiftLive2RegionRef, end)..].copy_from_slice(&liverows.len().to_ne_bytes());
    opened(&w.reg)?.write(&rref)?;
    Ok(())
}
pub(super) fn flush_fields(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    let cap = w.slotcap as usize;
    let fdl = &w.slots.as_ref().ok_or_else(docs_finished)?.fdl;
    for f in 0..(w.nf as usize) {
        let mut fref = CSiftFieldDlRef { off: w.frec_len, len: 0, dlcode: 0, pad: [0; 3] };
        let mut maxdl = 0u16;
        for p in 0..SIFT_SB_PAGES {
            if ((w.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                continue;
            }
            let base = f * cap + (w.rowstart[p] as usize);
            for s in 0..(w.maxoff[p] as usize) {
                maxdl = maxdl.max(fdl[base + s]);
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
                let start = f * cap + w.rowstart[p] as usize;
                let row = &fdl[start..start + w.maxoff[p] as usize];
                let mut buf = [0u8; 2 * SIFT_MAX_OFFSET];
                let bytes = dl_row_bytes_pack(row, c_int::from(fref.dlcode), &mut buf);
                opened(&w.frecs)?.write(bytes)?;
                fref.len += bytes.len() as u32;
            }
        }
        w.frec_len += u64::from(fref.len);
        opened(&w.fdir)?.write(bytes_of(&fref))?;
    }
    Ok(())
}
pub(super) unsafe fn attr_spool(w: &mut CSiftSegmentWriter<'_>) -> Result<RunSpool, SiftError> {
    unsafe {
        match w.arena {
            Some(arena) => RunSpool::in_arena(arena),
            None => RunSpool::pooled(&mut w.pool),
        }
    }
}
pub(super) unsafe fn take_attr(
    w: &mut CSiftSegmentWriter<'_>,
    col: usize,
    value: i64,
    state: u8,
) -> Result<(), SiftError> {
    unsafe {
        if w.ain[col].rows.is_none() {
            let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(crate::host::context_ptr(w.mcxt));
            let sp = attr_spool(w);
            drop(_old_mcxt);
            w.ain[col].rows = Some(sp?);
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
        opened(&inp.rows)?.write(&row)?;
    }
    Ok(())
}
#[cfg(feature = "host-pg")]
unsafe fn fetch_attrs(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    use crate::seg_abi::{SIFT_ATTR_MAXCOLS, SIFT_SB_SHIFT};
    use sift_bm25::segment::attributes::AttributeState;
    if w.columns.is_none() {
        return Ok(());
    }
    let mut offs = [0u16; SIFT_MAX_OFFSET];
    let mut vals = [0i64; SIFT_ATTR_MAXCOLS * SIFT_MAX_OFFSET];
    let mut states = [AttributeState::Unknown; SIFT_ATTR_MAXCOLS * SIFT_MAX_OFFSET];
    unsafe {
        for p in 0..SIFT_SB_PAGES {
            if ((w.pagemask[p / 64] >> (p % 64)) & 1) == 0 {
                continue;
            }
            let mut n = 0usize;
            let offmask = &w.slots.as_ref().ok_or_else(docs_finished)?.offmask;
            for k in 0..SIFT_OFFMASK_WORDS {
                let mut m = offmask[p * SIFT_OFFMASK_WORDS + k];
                while m != 0 {
                    offs[n] = (k * 64 + m.trailing_zeros() as usize + 1) as u16;
                    n += 1;
                    m &= m - 1;
                }
            }
            let ncols = w.attr.columns();
            let cells = n * ncols;
            states[..cells].fill(AttributeState::Unknown);
            if let Some(columns) = &w.columns {
                columns.read(
                    (w.sb << SIFT_SB_SHIFT) + p as u32,
                    &offs[..n],
                    &mut vals[..cells],
                    &mut states[..cells],
                )?;
            }
            for c in 0..ncols {
                if !w.attr.is_integer(c) {
                    continue;
                }
                for i in 0..n {
                    take_attr(w, c, vals[c * n + i], states[c * n + i] as u8)?;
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
        hdr.width = if hdr.unk == 0 { 1 } else { (64 - hdr.unk.leading_zeros()) as u8 };
    }
    hdr
}
fn write_attr_page(
    out: &RunSpool,
    inp: &RunSpool,
    hdr: &CSiftAttrColHdr,
    mask: &[u64],
    maxoff: usize,
) -> Result<(), SiftError> {
    let len = attr_row_bytes(maxoff, hdr.width) as usize;
    let mut row = [0u8; SIFT_MAX_OFFSET * 9 + 8];
    for s in 0..maxoff {
        if ((mask[s / 64] >> (s % 64)) & 1) == 0 {
            continue;
        }
        let mut raw = [0u8; 9];
        inp.read(&mut raw)?;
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
        for k in 0..8usize {
            let shifted = code >> (8 * k);
            if shifted == 0 {
                break;
            }
            row[byte_off + k] |= shifted as u8;
        }
    }
    out.write(&row[..len])?;
    Ok(())
}
pub(super) unsafe fn flush_attr(w: &mut CSiftSegmentWriter<'_>) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    unsafe {
        fetch_attrs(w)?
    };
    for c in 0..w.attr.columns() {
        let out = opened(&w.arecs[c])?;
        let hdr = if w.attr.is_integer(c) {
            attr_header(&w.ain[c])
        } else {
            CSiftAttrColHdr { flags: SIFT_ATTR_NOROWS, ..CSiftAttrColHdr::default() }
        };
        let start = out.len();
        out.write(bytes_of(&hdr))?;
        if w.attr.is_integer(c) {
            let rows = w.ain[c].rows.take();
            let rows = opened(&rows)?;
            rows.rewind()?;
            let offmask = &w.slots.as_ref().ok_or_else(docs_finished)?.offmask;
            for p in 0..SIFT_SB_PAGES {
                if w.maxoff[p] != 0 {
                    write_attr_page(out, rows, &hdr, &offmask[p * SIFT_OFFMASK_WORDS..], w.maxoff[p] as usize)?;
                }
            }
        }
        let total = out.len() - start;
        let entry = CSiftAttrDirEntry { rf: CSiftAttrRef { off: start, len: total as u32, reserved: 0 }, zone: hdr };
        opened(&w.adir)?.write(bytes_of(&entry))?;
        let pad = (align4(total) - total) as usize;
        if pad > 0 {
            let zeros = [0u8; 4];
            out.write(&zeros[..pad])?;
        }
    }
    Ok(())
}
