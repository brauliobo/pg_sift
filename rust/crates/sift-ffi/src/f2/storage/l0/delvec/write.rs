//! Live C-ABI cutover replacing `src/col/f2/del/delvec_write.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CExtent, CGranuleDesc, CPartDesc};
use crate::f2d_storage_ffi::granule_abi::sift_f2d_gran_part_desc_crc;
use crate::r3_f2_gp_ffi::delvec_ffi::{
    CDv, CDvCoverage, CDvGran, CDvGranuleEntry, CDvHeaderData, CDvOps, CDvQPage, CDvStream,
    CDvWriteFn, CDvXmaxEntry, DESC_DV_BLK_OFF, DESC_DV_GEN_OFF, DESC_DV_MAX_XID_OFF,
    DESC_DV_NBLOCKS_OFF, DESC_FLAGS_OFF, DESC_NDEAD_OFF, DESC_SEC_FLAGS_OFF,
    MAX_GENERIC_XLOG_PAGES, SIFT_DV_ALL_DEAD, SIFT_DV_ARRAY16, SIFT_DV_BITMAP,
    SIFT_DV_BITMAP_BYTES, SIFT_DV_FLAG_ALL_SETTLED, SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_FLAG_HAS_COV,
    SIFT_DV_FLAG_HAS_XMAX, SIFT_DV_FLAG_RLE_XMAX, SIFT_DV_FLAG_SINGLE_XMAX, SIFT_DV_MAGIC,
    SIFT_DV_MAX_EXTENTS, SIFT_DV_VERSION_V2, SIFT_DVG_KIND_MASK, SIFT_DVG_RLE_MAX_UNIQ,
    SIFT_DVG_RLE_XMAX, SIFT_DVG_SINGLE_XMAX, SIFT_FSM_MAX_EXTENT, SIFT_PAGE_PAYLOAD,
    SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_HAS_DELTA_TAIL, SIFT_PART_FLAG_DV_SETTLED,
    desc_u16_mut, desc_u32_mut, desc_u64_mut, payload_bytes, payload_pages, sift_r3_dv_fsm_alloc,
    sift_r3_dv_fsm_alloc_meta, sift_r3_dv_fsm_alloc_stream, sift_r3_dv_guard_track_blocks,
    sift_r3_dv_guard_track_extents, sift_r3_dv_meta_upgrade_v2, sift_r3_dv_ops_committed,
    sift_r3_dv_ops_fxid, sift_r3_dv_set_meta_try, sift_r3_dv_test_fail_replace,
    sift_r3_dv_write_fn_try,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::{err_from_buf, limit_err, maxalign, status_from_eb};

const PAY_LEAD: usize = 8;

#[inline]
unsafe fn make_dv_qpage(
    blk: u32,
    bytes: *const c_char,
    from: usize,
    chunk: u32,
    gen_id: u64,
    part_id: u32,
) -> CDvQPage {
    CDvQPage {
        blk,
        _pad0: 0,
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        bytes: unsafe { bytes.add(from) },
        n: chunk,
        _pad1: 0,
        gen_id,
        part_id,
        _pad2: 0,
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum XmaxForm {
    None,
    Single,
    Rle,
    Rows,
}

/// Rust-backed `SiftDvBuilder` (opaque to C).
#[derive(Debug)]
pub struct CDvBuilder {
    ops: *const CDvOps,
    ngranules: u32,
    part_gen: u64,
    dv_gen: u64,
    ndead: u64,
    ent: Vec<CDvGranuleEntry>,
    pay: Vec<u8>,
    xmin: u64,
    xmax: u64,
    flags: u16,
}

fn check_stream_limit(total: u64) -> Result<(), SiftError> {
    if total > u32::MAX as u64 {
        return Err(limit_err(
            format!(
                "sift: deletion vector size {total} exceeds maximum {} bytes",
                u32::MAX
            ),
            "Compact or vacuum the table to reduce the number of deleted rows in one part.",
        ));
    }
    Ok(())
}

fn kind_of(g: &CDvGran) -> u16 {
    if g.ndead == g.granule_rows as c_int {
        return SIFT_DV_ALL_DEAD;
    }
    // SAFETY: reads `dv_array_max` limit via `sift_host_limit_get`.
    let max_arr =
        unsafe { crate::c_host::sift_host_limit_get(c"dv_array_max".as_ptr(), 512) } as u32;
    if (g.ndead as u32) > max_arr {
        SIFT_DV_BITMAP
    } else {
        SIFT_DV_ARRAY16
    }
}

fn palette_of(g: &CDvGran, uniq: &mut [CDvXmaxEntry; SIFT_DVG_RLE_MAX_UNIQ + 2]) -> usize {
    let mut u = 0usize;
    for r in 0..g.ndead as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let xr = unsafe { *g.xmax.add(r) };
        let mut k = 0;
        while k < u && uniq[k] != xr {
            k += 1;
        }
        if k == u {
            if u > SIFT_DVG_RLE_MAX_UNIQ {
                return u;
            }
            uniq[u] = xr;
            u += 1;
        }
    }
    u
}

fn form_of(g: &CDvGran) -> (XmaxForm, usize) {
    let mut any = false;
    let mut all = true;
    for r in 0..g.ndead as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let valid = unsafe { (*g.xmax.add(r)).xmax } != 0;
        any |= valid;
        all &= valid;
    }
    if !any {
        return (XmaxForm::None, 0);
    }
    let mut uniq = [CDvXmaxEntry::default(); SIFT_DVG_RLE_MAX_UNIQ + 2];
    let u = palette_of(g, &mut uniq);
    if u == 1 && all {
        return (XmaxForm::Single, 0);
    }
    if (2..=SIFT_DVG_RLE_MAX_UNIQ).contains(&u)
        && 4 + u * 8 + (g.ndead as usize) < (g.ndead as usize) * 8
    {
        return (XmaxForm::Rle, u);
    }
    (XmaxForm::Rows, 0)
}

fn xmax_bytes(f: XmaxForm, ndead: usize, nuniq: usize) -> usize {
    match f {
        XmaxForm::Single => 8,
        XmaxForm::Rle => maxalign(4 + nuniq * 8 + ndead),
        XmaxForm::Rows => ndead * 8,
        XmaxForm::None => 0,
    }
}

fn pay_take(b: &mut CDvBuilder, n: usize) -> Result<u32, SiftError> {
    let at = b.pay.len() as u64;
    check_stream_limit(at + n as u64)?;
    b.pay.resize(at as usize + n, 0);
    Ok(at as u32)
}

fn ent_take(b: &mut CDvBuilder, gid: u32, kind: u16, ndead: u16) -> Result<usize, SiftError> {
    let hdr_sz = core::mem::size_of::<CDvHeaderData>() as u64;
    let ent_sz = core::mem::size_of::<CDvGranuleEntry>() as u64;
    check_stream_limit(hdr_sz + (b.ent.len() as u64 + 1) * ent_sz)?;
    b.ent.push(CDvGranuleEntry {
        granule_id: gid,
        kind,
        ndead,
        payload_off: 0,
        xmax_off: 0,
        xid_max: 0,
    });
    b.ndead += ndead as u64;
    Ok(b.ent.len() - 1)
}

fn note_deleters(
    b: &mut CDvBuilder,
    ent_idx: usize,
    recs: *const u8,
    n: usize,
) -> Result<(), SiftError> {
    let mut lo = 0u64;
    for i in 0..n {
        let mut x = CDvXmaxEntry::default();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                recs.add(i * 8),
                (&mut x as *mut CDvXmaxEntry).cast::<u8>(),
                8,
            );
        }
        if x.xmax == 0 {
            continue;
        }
        let mut fx = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_dv_ops_fxid(b.ops, x.xmax, &mut fx, eb) }
        })?;
        if lo == 0 || fx < lo {
            lo = fx;
        }
        if b.ent[ent_idx].xid_max == 0 || fx > b.ent[ent_idx].xid_max {
            b.ent[ent_idx].xid_max = fx;
        }
        let mut comm = false;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_dv_ops_committed(b.ops, x.xmax, &mut comm, eb) }
        })?;
        if !comm {
            b.flags &= !SIFT_DV_FLAG_ALL_SETTLED;
        }
    }
    let ek = b.ent[ent_idx].kind;
    b.flags |= SIFT_DV_FLAG_HAS_XMAX
        | if (ek & SIFT_DVG_SINGLE_XMAX) != 0 {
            SIFT_DV_FLAG_SINGLE_XMAX
        } else {
            0
        }
        | if (ek & SIFT_DVG_RLE_XMAX) != 0 {
            SIFT_DV_FLAG_RLE_XMAX
        } else {
            0
        };
    if lo != 0 && (b.xmin == 0 || lo < b.xmin) {
        b.xmin = lo;
    }
    let emx = b.ent[ent_idx].xid_max;
    if emx != 0 && (b.xmax == 0 || emx > b.xmax) {
        b.xmax = emx;
    }
    Ok(())
}

pub(crate) fn dvb_gran_impl(b: &mut CDvBuilder, g: &CDvGran) -> Result<(), SiftError> {
    let kind = kind_of(g);
    let (form, nuniq) = form_of(g);
    let idx = ent_take(b, g.granule_id, kind, g.ndead as u16)?;
    let nd = g.ndead as usize;
    if kind == SIFT_DV_ARRAY16 {
        let off = pay_take(b, maxalign(nd * 2))? as usize;
        b.ent[idx].payload_off = off as u32;
        if nd > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(g.rows.cast::<u8>(), b.pay.as_mut_ptr().add(off), nd * 2);
            }
        }
    } else if kind == SIFT_DV_BITMAP {
        let off = pay_take(b, SIFT_DV_BITMAP_BYTES)? as usize;
        b.ent[idx].payload_off = off as u32;
        for r in 0..nd {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let row = unsafe { *g.rows.add(r) } as usize;
            b.pay[off + (row >> 3)] |= 1u8 << (row & 7);
        }
    }
    if form == XmaxForm::None {
        return Ok(());
    }
    let xbytes = xmax_bytes(form, nd, nuniq);
    let xoff = pay_take(b, xbytes)? as usize;
    b.ent[idx].xmax_off = xoff as u32;
    match form {
        XmaxForm::Single => {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(g.xmax.cast::<u8>(), b.pay.as_mut_ptr().add(xoff), 8);
            }
            b.ent[idx].kind |= SIFT_DVG_SINGLE_XMAX;
        }
        XmaxForm::Rows => {
            if nd > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(
                        g.xmax.cast::<u8>(),
                        b.pay.as_mut_ptr().add(xoff),
                        nd * 8,
                    );
                }
            }
        }
        XmaxForm::Rle => {
            let mut uniq = [CDvXmaxEntry::default(); SIFT_DVG_RLE_MAX_UNIQ + 2];
            let _ = palette_of(g, &mut uniq);
            let n16 = nuniq as u16;
            b.pay[xoff..xoff + 2].copy_from_slice(&n16.to_ne_bytes());
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    uniq.as_ptr().cast::<u8>(),
                    b.pay.as_mut_ptr().add(xoff + 4),
                    nuniq * 8,
                );
            }
            let idx_base = xoff + 4 + nuniq * 8;
            for r in 0..nd {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let xr = unsafe { *g.xmax.add(r) };
                let mut k = 0;
                while uniq[k] != xr {
                    k += 1;
                }
                b.pay[idx_base + r] = k as u8;
            }
            b.ent[idx].kind |= SIFT_DVG_RLE_XMAX;
        }
        XmaxForm::None => {}
    }
    note_deleters(b, idx, g.xmax.cast::<u8>(), nd)
}

pub(crate) fn dvb_raw_impl(
    b: &mut CDvBuilder,
    src: &CDvGranuleEntry,
    bytes: *const c_char,
) -> Result<(), SiftError> {
    let idx = ent_take(b, src.granule_id, src.kind, src.ndead)?;
    let kind = src.kind & SIFT_DVG_KIND_MASK;
    let nd = src.ndead as usize;
    let npay = if kind == SIFT_DV_ARRAY16 {
        maxalign(nd * 2)
    } else if kind == SIFT_DV_BITMAP {
        SIFT_DV_BITMAP_BYTES
    } else {
        0
    };
    if npay > 0 {
        let off = pay_take(b, npay)? as usize;
        b.ent[idx].payload_off = off as u32;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                bytes.cast::<u8>().add(src.payload_off as usize),
                b.pay.as_mut_ptr().add(off),
                npay,
            );
        }
    }
    if src.xmax_off == 0 {
        return Ok(());
    }
    let form = if (src.kind & SIFT_DVG_SINGLE_XMAX) != 0 {
        XmaxForm::Single
    } else if (src.kind & SIFT_DVG_RLE_XMAX) != 0 {
        XmaxForm::Rle
    } else {
        XmaxForm::Rows
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut x = unsafe { bytes.cast::<u8>().add(src.xmax_off as usize) };
    let mut nu = 0usize;
    if form == XmaxForm::Rle {
        let mut nb = [0u8; 2];
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(x, nb.as_mut_ptr(), 2) };
        nu = u16::from_ne_bytes(nb) as usize;
    }
    let nbytes = xmax_bytes(form, nd, nu);
    let xoff = pay_take(b, nbytes)? as usize;
    b.ent[idx].xmax_off = xoff as u32;
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::copy_nonoverlapping(x, b.pay.as_mut_ptr().add(xoff), nbytes) };
    let nrec = match form {
        XmaxForm::Single => 1,
        XmaxForm::Rle => {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            x = unsafe { x.add(4) };
            nu
        }
        _ => nd,
    };
    note_deleters(b, idx, x, nrec)
}

pub(crate) fn dvb_finish_impl(
    b: &mut CDvBuilder,
    dir: *const CGranuleDesc,
) -> Result<(*mut c_char, u32), SiftError> {
    let nwords = (b.ngranules as u64).div_ceil(64) as u32;
    let hdr_sz = core::mem::size_of::<CDvHeaderData>() as u64;
    let cov_sz = core::mem::size_of::<CDvCoverage>() as u64;
    let cov_bytes = cov_sz + (nwords as u64) * 8;
    let entries_off = hdr_sz + cov_bytes;
    let base =
        entries_off + (b.ent.len() as u64) * (core::mem::size_of::<CDvGranuleEntry>() as u64);
    let pay_body = (b.pay.len() - PAY_LEAD) as u64;
    let total = base + pay_body;
    let size = total
        + if !dir.is_null() {
            (b.ngranules as u64) * 2
        } else {
            0
        };
    check_stream_limit(size)?;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cx = unsafe { sift_r3_mcxt_current() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let buf = unsafe { sift_r3_rb_alloc(cx, size as usize, false, true, &mut eb) }.cast::<u8>();
    if buf.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::write_bytes(buf, 0, total as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let dirty = unsafe { buf.add((hdr_sz + cov_sz) as usize).cast::<u64>() };
    let adj = (base - PAY_LEAD as u64) as u32;
    for e in &mut b.ent {
        if e.granule_id < b.ngranules {
            let w = (e.granule_id >> 6) as usize;
            let bit = e.granule_id & 63;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *dirty.add(w) |= 1u64 << bit };
        }
        if e.payload_off != 0 {
            e.payload_off += adj;
        }
        if e.xmax_off != 0 {
            e.xmax_off += adj;
        }
    }
    let bitmap_crc = if nwords > 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2d_gran_part_desc_crc(dirty.cast::<u8>(), (nwords as usize) * 8) }
    } else {
        0
    };
    let cov = CDvCoverage {
        nwords,
        bitmap_crc,
        entries_off: entries_off as u32,
        coverage_flags: 0,
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(
            (&cov as *const CDvCoverage).cast::<u8>(),
            buf.add(hdr_sz as usize),
            cov_sz as usize,
        );
    }
    let mut h = CDvHeaderData {
        magic: SIFT_DV_MAGIC,
        version: SIFT_DV_VERSION_V2,
        flags: b.flags | SIFT_DV_FLAG_HAS_COV,
        crc32c: 0,
        ngranules: b.ngranules,
        part_gen: b.part_gen,
        dv_gen: b.dv_gen,
        xid_min: b.xmin,
        xid_max: b.xmax,
        ndead_total: b.ndead,
        ndirty_granules: b.ent.len() as u32,
        stream_len: total as u32,
        nextents: 1,
        pad: 0,
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(
            (&h as *const CDvHeaderData).cast::<u8>(),
            buf,
            hdr_sz as usize,
        );
        if !b.ent.is_empty() {
            ptr::copy_nonoverlapping(
                b.ent.as_ptr().cast::<u8>(),
                buf.add(entries_off as usize),
                b.ent.len() * core::mem::size_of::<CDvGranuleEntry>(),
            );
        }
        if pay_body > 0 {
            ptr::copy_nonoverlapping(
                b.pay.as_ptr().add(PAY_LEAD),
                buf.add(base as usize),
                pay_body as usize,
            );
        }
        h.crc32c = sift_f2d_gran_part_desc_crc(buf.add(12), (total - 12) as usize);
        ptr::copy_nonoverlapping(h.crc32c.to_ne_bytes().as_ptr(), buf.add(8), 4);
        if !dir.is_null() {
            for g in 0..b.ngranules as usize {
                let nr = (*dir.add(g)).nrows;
                ptr::copy_nonoverlapping(
                    nr.to_ne_bytes().as_ptr(),
                    buf.add(total as usize + g * 2),
                    2,
                );
            }
        }
    }
    Ok((buf.cast::<c_char>(), size as u32))
}

pub(crate) fn serialize_dv(
    dv: &CDv,
    dir: *const CGranuleDesc,
    ops: *const CDvOps,
) -> Result<(*mut c_char, u32), SiftError> {
    let mut b = Box::new(CDvBuilder {
        ops,
        ngranules: dv.ngranules,
        part_gen: dv.part_gen,
        dv_gen: dv.dv_gen,
        ndead: 0,
        ent: Vec::new(),
        pay: vec![0u8; PAY_LEAD],
        xmin: 0,
        xmax: 0,
        flags: SIFT_DV_FLAG_ALL_SETTLED,
    });
    for i in 0..dv.ndirty as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        dvb_gran_impl(&mut b, unsafe { &*dv.gran.add(i) })?;
    }
    dvb_finish_impl(&mut b, dir)
}

fn dv_write_streams_body_impl(
    rel: *mut c_void,
    part_id: u32,
    streams: *const CDvStream,
    descs: *const *mut CPartDesc,
    n: c_int,
    g: *mut c_void,
    write_fn: CDvWriteFn,
) -> Result<(), SiftError> {
    if n > 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_dv_meta_upgrade_v2(rel, eb) }
        })?;
    }
    let mut q = [CDvQPage {
        blk: 0,
        _pad0: 0,
        bytes: ptr::null(),
        n: 0,
        _pad1: 0,
        gen_id: 0,
        part_id: 0,
        _pad2: 0,
    }; MAX_GENERIC_XLOG_PAGES];
    let mut nq = 0usize;
    let flush_q = |q: &[CDvQPage], nq: &mut usize| -> Result<(), SiftError> {
        if *nq > 0 {
            let mut eb2 = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_dv_write_fn_try(write_fn, rel, q.as_ptr(), *nq as c_int, &mut eb2)
            };
            *nq = 0;
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb2));
            }
        }
        Ok(())
    };
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*streams.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let desc = unsafe { *descs.add(i) };
        let bytes = s.bytes;
        let len = s.len;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let h = unsafe { &*bytes.cast::<CDvHeaderData>() };
        let npages = payload_pages(len as u64);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let old_dv_blk = unsafe { *desc_u32_mut(desc, DESC_DV_BLK_OFF) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let fail = unsafe { sift_r3_dv_test_fail_replace(old_dv_blk) };
        if npages > SIFT_FSM_MAX_EXTENT {
            let mut exts = vec![
                CExtent {
                    start: 0,
                    nblocks: 0
                };
                SIFT_DV_MAX_EXTENTS
            ];
            let mut dir_blk = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_dv_fsm_alloc_meta(rel, &mut dir_blk, eb) }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_dv_guard_track_blocks(g, &dir_blk, 1, eb) }
            })?;
            let mut next = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_dv_fsm_alloc_stream(
                        rel,
                        npages,
                        exts.as_mut_ptr(),
                        SIFT_DV_MAX_EXTENTS as c_int,
                        &mut next,
                        eb,
                    )
                }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_dv_guard_track_extents(g, exts.as_ptr(), next, eb) }
            })?;
            flush_q(&q, &mut nq)?;
            let mut hdir = *h;
            hdir.nextents = next as u32;
            hdir.flags &= !SIFT_DV_FLAG_DELTA_TAIL;
            let hsz = core::mem::size_of::<CDvHeaderData>();
            let esz = (next as usize) * core::mem::size_of::<CExtent>();
            let mut dir_pay = vec![0u8; hsz + esz];
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    (&hdir as *const CDvHeaderData).cast::<u8>(),
                    dir_pay.as_mut_ptr(),
                    hsz,
                );
                ptr::copy_nonoverlapping(
                    exts.as_ptr().cast::<u8>(),
                    dir_pay.as_mut_ptr().add(hsz),
                    esz,
                );
            }
            q[0] = CDvQPage {
                blk: dir_blk,
                _pad0: 0,
                bytes: dir_pay.as_ptr().cast::<c_char>(),
                n: dir_pay.len() as u32,
                _pad1: 0,
                gen_id: s.dv_gen,
                part_id,
                _pad2: 0,
            };
            nq = 1;
            flush_q(&q, &mut nq)?;
            let mut total_blocks = 1u32;
            let mut from = 0u64;
            for ext in exts.iter().take(next as usize) {
                total_blocks += ext.nblocks;
                for p in 0..ext.nblocks {
                    let chunk = if from < len as u64 {
                        (len as u64 - from).min(SIFT_PAGE_PAYLOAD as u64) as u32
                    } else {
                        0
                    };
                    if nq == MAX_GENERIC_XLOG_PAGES {
                        flush_q(&q, &mut nq)?;
                    }
                    // SAFETY: `from <= len` within `bytes`.
                    q[nq] = unsafe {
                        make_dv_qpage(
                            ext.start + p,
                            bytes,
                            from as usize,
                            chunk,
                            s.dv_gen,
                            part_id,
                        )
                    };
                    nq += 1;
                    from += chunk as u64;
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *desc_u32_mut(desc, DESC_DV_BLK_OFF) = dir_blk;
                *desc_u32_mut(desc, DESC_DV_NBLOCKS_OFF) = total_blocks;
            }
        } else {
            let capacity = npages + u32::from(npages > 1 && npages < SIFT_FSM_MAX_EXTENT);
            let mut ext = CExtent {
                start: 0,
                nblocks: 0,
            };
            if capacity == 1 {
                crate::guard::host_try(|eb| {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_dv_fsm_alloc_meta(rel, &mut ext.start, eb) }
                })?;
                ext.nblocks = 1;
            } else {
                crate::guard::host_try(|eb| {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_dv_fsm_alloc(rel, capacity, &mut ext, eb) }
                })?;
            }
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_dv_guard_track_extents(g, &ext, 1, eb) }
            })?;
            for p in 0..capacity {
                let from = (len as u64).min(payload_bytes(p as u64)) as u32;
                let chunk = ((len - from) as u64).min(SIFT_PAGE_PAYLOAD as u64) as u32;
                if nq == MAX_GENERIC_XLOG_PAGES {
                    flush_q(&q, &mut nq)?;
                }
                // SAFETY: `from <= len` within `bytes`.
                q[nq] = unsafe {
                    make_dv_qpage(
                        ext.start + p,
                        bytes,
                        from as usize,
                        chunk,
                        s.dv_gen,
                        part_id,
                    )
                };
                nq += 1;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *desc_u32_mut(desc, DESC_DV_BLK_OFF) = ext.start;
                *desc_u32_mut(desc, DESC_DV_NBLOCKS_OFF) = ext.nblocks;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *desc_u64_mut(desc, DESC_DV_GEN_OFF) = s.dv_gen;
            *desc_u64_mut(desc, DESC_DV_MAX_XID_OFF) = h.xid_max;
            *desc_u64_mut(desc, DESC_NDEAD_OFF) = h.ndead_total;
            let fl = desc_u16_mut(desc, DESC_FLAGS_OFF);
            *fl = (*fl & !(SIFT_PART_FLAG_DV_SETTLED as u16))
                | if (h.flags & SIFT_DV_FLAG_ALL_SETTLED) != 0 {
                    SIFT_PART_FLAG_DV_SETTLED as u16
                } else {
                    0
                };
            let sfl = desc_u32_mut(desc, DESC_SEC_FLAGS_OFF);
            *sfl = (*sfl & !SIFT_PART_DESC_HAS_DELTA_TAIL) | SIFT_PART_DESC_DV_TAIL_KNOWN;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_dv_set_meta_try(rel, part_id, h, desc, eb) }
        })?;
        if fail {
            use crate::f2d_storage_ffi::stor_pg::sift_r3_raise_disk_full_try;
            let mut feb = SiftErrBuf::zeroed();
            // SAFETY: captures PG ERRCODE_DISK_FULL inside SIFT_HOST_TRY without longjmp across Rust.
            let fst = unsafe {
                sift_r3_raise_disk_full_try(
                    c"sift test: replacement deletion vector write failed (dv_replace_write)"
                        .as_ptr(),
                    &mut feb,
                )
            };
            return Err(err_from_buf(fst, &feb));
        }
    }
    flush_q(&q, &mut nq)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_dvb_new(
    ops: *const CDvOps,
    ngranules: u32,
    part_gen: u64,
    dv_gen: u64,
) -> *mut CDvBuilder {
    Box::into_raw(Box::new(CDvBuilder {
        ops,
        ngranules,
        part_gen,
        dv_gen,
        ndead: 0,
        ent: Vec::new(),
        pay: vec![0u8; PAY_LEAD],
        xmin: 0,
        xmax: 0,
        flags: SIFT_DV_FLAG_ALL_SETTLED,
    }))
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvb_gran`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvb_gran(p_0: *mut CDvBuilder, p_1: *const CDvGran) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| sift_r3_dvb_gran(p_0, p_1, eb))
    };
}

pub unsafe extern "C" fn sift_r3_dvb_gran(
    b: *mut CDvBuilder,
    g: *const CDvGran,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::ffi_guard!(err, { dvb_gran_impl(unsafe { &mut *b }, unsafe { &*g }) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvb_raw`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvb_raw(
    p_0: *mut CDvBuilder,
    p_1: *const CDvGranuleEntry,
    p_2: *const c_char,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_dvb_raw(p_0, p_1, p_2, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_dvb_raw(
    b: *mut CDvBuilder,
    src: *const CDvGranuleEntry,
    bytes: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        dvb_raw_impl(unsafe { &mut *b }, unsafe { &*src }, bytes)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvb_finish`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvb_finish(p_0: *mut CDvBuilder, p_1: *mut u32) -> *mut c_char {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_r3_dvb_finish(p_0, p_1, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_r3_dvb_finish(
    b: *mut CDvBuilder,
    len_out: *mut u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: pointer was previously allocated via Box::into_raw and is uniquely owned.
        let mut bx = unsafe { Box::from_raw(b) };
        let (p, l) = dvb_finish_impl(&mut bx, ptr::null())?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *len_out = l;
            *out = p;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dvd_serialize_packed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvd_serialize_packed(
    p_0: *const CDv,
    p_1: *const CGranuleDesc,
    p_2: *const CDvOps,
    p_3: *mut u64,
) -> *mut c_char {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_r3_dvd_serialize(p_0, p_1, p_2, p_3, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_r3_dvd_serialize(
    dv: *const CDv,
    dir: *const CGranuleDesc,
    ops: *const CDvOps,
    len_out: *mut u64,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let (p, l) = serialize_dv(unsafe { &*dv }, dir, ops)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *len_out = l as u64;
            *out = p;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_dv_write_streams_body`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_write_streams_body(
    p_0: *mut c_void,
    p_1: u32,
    p_2: *const CDvStream,
    p_3: *const *mut CPartDesc,
    p_4: c_int,
    p_5: *mut c_void,
    p_6: CDvWriteFn,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_r3_dv_write_streams_body(p_0, p_1, p_2, p_3, p_4, p_5, p_6, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_dv_write_streams_body(
    rel: *mut c_void,
    part_id: u32,
    streams: *const CDvStream,
    descs: *const *mut CPartDesc,
    n: c_int,
    g: *mut c_void,
    write_fn: CDvWriteFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        dv_write_streams_body_impl(rel, part_id, streams, descs, n, g, write_fn)
    })
}
