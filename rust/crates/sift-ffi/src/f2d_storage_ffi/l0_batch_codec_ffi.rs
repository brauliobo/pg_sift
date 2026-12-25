//! Live C-ABI cutover for `src/col/f2/l0/batch_codec.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_BOUND_BYTES;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_GRANULE_ROWS,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartSpec, CSiftRowBuf};
use crate::f2d_storage_ffi::corrupt_err;
use crate::ffi_guard;

const CELL_VALUE: u8 = 0;
const CELL_NULL: u8 = 1;
const CELL_TAGGED: u8 = 2;
const CELL_VALUE_TAGGED: u8 = 3;
const SIFT_L0_COMPACT_HDR: usize = 16;
const SIFT_L0_BATCH_HDR_SIZE: usize = 96;
const SIFT_L0_COMPACT_ROWS: c_int = 16;
const SIFT_L0_BATCH_ROW_COMPACT: u16 = 1;
const CELL_BYTES_MAX: u64 = 22;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCell {
    pub isnull: bool,
    pub tag: u8,
    pub _pad0: [u8; 6],
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub slen: u32,
    pub _pad1: u32,
    pub xp: *const c_char,
    pub xplen: u32,
    pub _pad2: u32,
}

const _: () = assert!(core::mem::size_of::<CCell>() == 56);

#[inline]
unsafe fn sift_f2d_row_key(spec: *const c_void, cells: *const CCell, tid: u64, key_out: *mut u8) {
    unsafe {
        crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_row_key(spec, cells.cast(), tid, key_out)
    };
}
#[allow(clippy::too_many_arguments)]
#[inline]
unsafe fn sift_f2d_rowbuf_add_try(
    rb: *mut c_void,
    tid: u64,
    xmin: u32,
    cmin: u32,
    key: *const u8,
    cells: *const CCell,
    elem: *const *const CCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_rowbuf_add_try(
            rb,
            tid,
            xmin,
            cmin,
            key,
            cells.cast(),
            elem.cast(),
            err,
        )
    }
}

use crate::r3_f2_gp_ffi::f2d_rust_hooks_d::{
    sift_f2d_encode_granule_batch_try, sift_f2d_l0_decode_granule_batch_try,
    sift_f2d_l0_granule_batch_tids_try,
};

use crate::f2d_storage_ffi::stor_pg::{
    sift_f2d_make_strinfo_bytes_try, sift_f2d_phase_stage_decode,
};

#[inline]
const fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
const fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ (-((v & 1) as i64))
}

#[inline]
fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push(((v as u8) & 0x7F) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

fn get_varint(data: &[u8], pos: &mut usize) -> Result<u64, sift_host::SiftError> {
    let mut v = 0u64;
    for (step, &b) in data[*pos..].iter().enumerate() {
        let shift = step * 7;
        if shift >= 64 {
            break;
        }
        v |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            *pos += step + 1;
            return Ok(v);
        }
    }
    Err(corrupt_err(
        "sift: a compact slab batch ends inside a number",
    ))
}

fn take_slice<'a>(
    data: &'a [u8],
    pos: &mut usize,
    n: usize,
) -> Result<&'a [u8], sift_host::SiftError> {
    if n > data.len() - *pos {
        return Err(corrupt_err(
            "sift: a compact slab batch ends inside a value",
        ));
    }
    let s = &data[*pos..*pos + n];
    *pos += n;
    Ok(s)
}

#[inline]
fn cell_state(c: &CCell) -> u8 {
    if c.isnull {
        if c.tag != 0 { CELL_TAGGED } else { CELL_NULL }
    } else if c.tag != 0 {
        CELL_VALUE_TAGGED
    } else {
        CELL_VALUE
    }
}

unsafe fn rowbuf_cell(rb: &CSiftRowBuf, c: usize, idx: usize) -> CCell {
    // SAFETY: `c < rb.ncols` and `idx` is within the column's valid range.
    let kind = unsafe { *rb.kinds.add(c) };
    // SAFETY: `rb.isnull` has `rb.ncols` entries.
    let nlc = unsafe { *rb.isnull.add(c) };
    // SAFETY: `idx` is in bounds for column `c`.
    let isnull = !nlc.is_null() && unsafe { *nlc.add(idx) };
    // SAFETY: `rb.tag` has `rb.ncols` entries.
    let tgc = unsafe { *rb.tag.add(c) };
    let tag = if !tgc.is_null() {
        // SAFETY: `idx` is in bounds for column `c`.
        unsafe { *tgc.add(idx) }
    } else {
        0
    };
    // SAFETY: `rb.xpay` has `rb.ncols` entries.
    let xpc = unsafe { *rb.xpay.add(c) };
    let (xp, xplen) = if !xpc.is_null() {
        // SAFETY: `xpc[idx]` and `xplen[c][idx]` are in bounds.
        let p = unsafe { *xpc.add(idx) };
        let l = if !p.is_null() {
            // SAFETY: `rb.xplen[c][idx]` is valid when `p` is non-null.
            unsafe { *(*rb.xplen.add(c)).add(idx) }
        } else {
            0
        };
        (p, l)
    } else {
        (ptr::null(), 0)
    };
    let mut cell = CCell {
        isnull,
        tag,
        xp,
        xplen,
        ..CCell::default()
    };
    if !isnull {
        if kind == (SIFT_CELL_INT as i32) {
            // SAFETY: `rb.i[c][idx]` is valid for an integer column.
            cell.i = unsafe { *(*rb.i.add(c)).add(idx) };
        } else if kind == (SIFT_CELL_F8 as i32) {
            // SAFETY: `rb.f[c][idx]` is valid for a float8 column.
            cell.f = unsafe { *(*rb.f.add(c)).add(idx) };
        } else {
            // SAFETY: `rb.s[c][idx]` and `rb.slen[c][idx]` are valid for a string column.
            cell.s = unsafe { *(*rb.s.add(c)).add(idx) };
            // SAFETY: `rb.slen[c][idx]` is valid for a string column.
            cell.slen = unsafe { *(*rb.slen.add(c)).add(idx) };
        }
    }
    cell
}

fn put_cell(buf: &mut Vec<u8>, kind: i32, c: &CCell) {
    if c.tag != 0 {
        buf.push(c.tag);
        if !c.xp.is_null() {
            put_varint(buf, u64::from(c.xplen) + 1);
            if c.xplen > 0 {
                // SAFETY: `c.xp` holds `c.xplen` bytes.
                buf.extend_from_slice(unsafe {
                    slice::from_raw_parts(c.xp.cast::<u8>(), c.xplen as usize)
                });
            }
        } else {
            put_varint(buf, 0);
        }
    }
    if c.isnull {
        return;
    }
    if kind == (SIFT_CELL_INT as i32) {
        put_varint(buf, zigzag(c.i));
    } else if kind == (SIFT_CELL_F8 as i32) {
        buf.extend_from_slice(&c.f.to_ne_bytes());
    } else {
        put_varint(buf, u64::from(c.slen));
        if c.slen > 0 && !c.s.is_null() {
            // SAFETY: `c.s` holds `c.slen` bytes.
            buf.extend_from_slice(unsafe {
                slice::from_raw_parts(c.s.cast::<u8>(), c.slen as usize)
            });
        }
    }
}

fn get_cell(
    data: &[u8],
    pos: &mut usize,
    kind: i32,
    state: u8,
) -> Result<CCell, sift_host::SiftError> {
    if state > CELL_VALUE_TAGGED {
        return Err(corrupt_err(format!(
            "sift: a compact slab batch holds a cell of state {state}"
        )));
    }
    let mut c = CCell {
        isnull: state == CELL_NULL || state == CELL_TAGGED,
        ..CCell::default()
    };
    if state == CELL_TAGGED || state == CELL_VALUE_TAGGED {
        c.tag = take_slice(data, pos, 1)?[0];
        let len = get_varint(data, pos)?;
        if len > 0 {
            let sl = take_slice(data, pos, (len - 1) as usize)?;
            c.xp = sl.as_ptr().cast::<c_char>();
            c.xplen = (len - 1) as u32;
        }
    }
    if c.isnull {
        return Ok(c);
    }
    if kind == (SIFT_CELL_INT as i32) {
        c.i = unzigzag(get_varint(data, pos)?);
    } else if kind == (SIFT_CELL_F8 as i32) {
        let b = take_slice(data, pos, 8)?;
        c.f = f64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    } else {
        let len = get_varint(data, pos)? as usize;
        let sl = take_slice(data, pos, len)?;
        c.s = sl.as_ptr().cast::<c_char>();
        c.slen = len as u32;
    }
    Ok(c)
}

fn skip_cell(
    data: &[u8],
    pos: &mut usize,
    kind: i32,
    state: u8,
) -> Result<(), sift_host::SiftError> {
    if state > CELL_VALUE_TAGGED {
        return Err(corrupt_err(format!(
            "sift: a compact slab batch holds a cell of state {state}"
        )));
    }
    if state == CELL_TAGGED || state == CELL_VALUE_TAGGED {
        let _ = take_slice(data, pos, 1)?;
        let len = get_varint(data, pos)?;
        if len > 0 {
            let _ = take_slice(data, pos, (len - 1) as usize)?;
        }
    }
    if state == CELL_NULL || state == CELL_TAGGED {
        return Ok(());
    }
    if kind == (SIFT_CELL_INT as i32) {
        let _ = get_varint(data, pos)?;
    } else if kind == (SIFT_CELL_F8 as i32) {
        let _ = take_slice(data, pos, 8)?;
    } else {
        let len = get_varint(data, pos)? as usize;
        let _ = take_slice(data, pos, len)?;
    }
    Ok(())
}

#[inline]
unsafe fn rb_is_child(parent: *const i16, c: usize) -> bool {
    // SAFETY: C-ABI pointers and verified offsets.
    !parent.is_null() && unsafe { *parent.add(c) } >= 0
}

unsafe fn compact_bytes_bound(rb: &CSiftRowBuf, from: usize, to: usize) -> u64 {
    let ncols = rb.ncols as usize;
    let parent = rb.parent.cast_const();
    let estart = rb.estart;
    let mut bytes = (SIFT_L0_COMPACT_HDR + 7) as u64
        + ((to - from) as u64) * (10 + (2 * ncols).div_ceil(8) as u64);
    for c in 0..ncols {
        // SAFETY: C-ABI pointers and verified offsets.
        let (lo, hi) = if unsafe { rb_is_child(parent, c) } {
            // SAFETY: `parent[c]` is valid group index.
            let g = unsafe { *parent.add(c) } as usize;
            // SAFETY: `estart[g]` holds `n + 1` offsets.
            let eg = unsafe { *estart.add(g) };
            // SAFETY: C-ABI pointers and verified offsets.
            (unsafe { *eg.add(from) } as usize, unsafe { *eg.add(to) }
                as usize)
        } else {
            (from, to)
        };
        for j in lo..hi {
            // SAFETY: `j` in bounds.
            let cell = unsafe { rowbuf_cell(rb, c, j) };
            bytes += CELL_BYTES_MAX
                + if cell.isnull { 0 } else { u64::from(cell.slen) }
                + if !cell.xp.is_null() {
                    u64::from(cell.xplen)
                } else {
                    0
                };
        }
    }
    bytes
}

#[inline]
unsafe fn count_top_cols(parent: *const i16, ncols: usize) -> usize {
    let mut ntop = 0usize;
    for c in 0..ncols {
        // SAFETY: `c < ncols` and `parent` is null or holds `ncols` entries.
        if !unsafe { rb_is_child(parent, c) } {
            ntop += 1;
        }
    }
    ntop
}

unsafe fn encode_compact_buf(rb: &CSiftRowBuf, from: usize, to: usize) -> Vec<u8> {
    let ncols = rb.ncols as usize;
    let parent = rb.parent.cast_const();
    let ngroups = usize::try_from(rb.ngroups).unwrap_or(0);
    // SAFETY: `parent` is null or holds `ncols` entries.
    let masklen = (2 * unsafe { count_top_cols(parent, ncols) }).div_ceil(8);
    let mut buf = vec![0u8; SIFT_L0_COMPACT_HDR];
    let mut mask = vec![0u8; masklen];
    for r in from..to {
        // SAFETY: `r < rb->n`.
        let tid = unsafe { *rb.tid.add(r) };
        if r == from {
            buf.extend_from_slice(&tid.to_ne_bytes());
        } else {
            // SAFETY: `r - 1 >= from`.
            let prev = unsafe { *rb.tid.add(r - 1) };
            put_varint(&mut buf, zigzag(tid.wrapping_sub(prev) as i64));
        }
        mask.fill(0);
        let mut k = 0usize;
        for c in 0..ncols {
            // SAFETY: C-ABI pointers and verified offsets.
            if !unsafe { rb_is_child(parent, c) } {
                // SAFETY: `r < rb->n`.
                let cell = unsafe { rowbuf_cell(rb, c, r) };
                mask[(2 * k) / 8] |= cell_state(&cell) << ((2 * k) % 8);
                k += 1;
            }
        }
        buf.extend_from_slice(&mask);
        for c in 0..ncols {
            // SAFETY: C-ABI pointers and verified offsets.
            if !unsafe { rb_is_child(parent, c) } {
                // SAFETY: `r < rb->n`.
                let cell = unsafe { rowbuf_cell(rb, c, r) };
                // SAFETY: `c < ncols`.
                put_cell(&mut buf, unsafe { *rb.kinds.add(c) }, &cell);
            }
        }
        for gi in 0..ngroups {
            // SAFETY: `gi < ngroups`.
            let g = unsafe { *rb.groups.add(gi) } as usize;
            // SAFETY: `child_off` holds `ngroups + 1` entries.
            let co0 = unsafe { *rb.child_off.add(gi) } as usize;
            // SAFETY: `gi + 1 <= ngroups`.
            let co1 = unsafe { *rb.child_off.add(gi + 1) } as usize;
            // SAFETY: `estart[g]` holds `n + 1` offsets.
            let eg = unsafe { *rb.estart.add(g) };
            // SAFETY: `r + 1 <= n`.
            let e0 = unsafe { *eg.add(r) } as usize;
            // SAFETY: `r + 1 <= n`.
            let e1 = unsafe { *eg.add(r + 1) } as usize;
            for ci in co0..co1 {
                // SAFETY: `ci < co1`.
                let c = unsafe { *rb.children.add(ci) } as usize;
                // SAFETY: `c < ncols`.
                let ck = unsafe { *rb.kinds.add(c) };
                for j in e0..e1 {
                    // SAFETY: `j < nelem[g]`.
                    let cell = unsafe { rowbuf_cell(rb, c, j) };
                    buf.push(cell_state(&cell));
                    put_cell(&mut buf, ck, &cell);
                }
            }
        }
    }
    while !buf.len().is_multiple_of(8) {
        buf.push(0);
    }
    // Header: `nrows: u16 @0, flags: u16 @2, bytes: u32 @4, xmin: u32 @8, cmin: u32 @12`.
    buf[0..2].copy_from_slice(&((to - from) as u16).to_ne_bytes());
    buf[2..4].copy_from_slice(&SIFT_L0_BATCH_ROW_COMPACT.to_ne_bytes());
    let blen = buf.len() as u32;
    buf[4..8].copy_from_slice(&blen.to_ne_bytes());
    // SAFETY: `from < rb->n`.
    buf[8..12].copy_from_slice(&(unsafe { *rb.xmin.add(from) }).to_ne_bytes());
    // SAFETY: `from < rb->n`.
    buf[12..16].copy_from_slice(&(unsafe { *rb.cmin.add(from) }).to_ne_bytes());
    buf
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_encode_batches`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_encode_batches`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_encode_batches(
    p_0: *const c_void,
    p_1: *mut *mut c_void,
    p_2: *mut c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), false, |out, eb| {
            sift_rs_l0_encode_batches(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_l0_encode_batches(
    rb: *const c_void,
    recs: *mut *mut c_void,
    nrecs: *mut c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `nrecs` and `ok_out` are writable.
        unsafe {
            *nrecs = 0;
            *ok_out = false;
        }
        // SAFETY: `rb` points to a valid `SiftRowBuf`.
        let rbr = unsafe { &*rb.cast::<CSiftRowBuf>() };
        let n = rbr.n as usize;
        let xmins = rbr.xmin;
        let cmins = rbr.cmin;
        let mut from = 0usize;
        let mut out_n: c_int = 0;
        while from < n {
            // SAFETY: `from < n`.
            let xm0 = unsafe { *xmins.add(from) };
            // SAFETY: `from < n`.
            let cm0 = unsafe { *cmins.add(from) };
            let mut to = from + 1;
            // SAFETY: C-ABI pointers and verified offsets.
            while to < n && unsafe { *xmins.add(to) } == xm0 && unsafe { *cmins.add(to) } == cm0 {
                to += 1;
            }
            if ((to - from) as c_int) < SIFT_L0_COMPACT_ROWS {
                // SAFETY: checks compact size bound.
                if unsafe { compact_bytes_bound(rbr, from, to) } >= (PG_MAX_ALLOC_SIZE as u64) {
                    return Ok(());
                }
                // SAFETY: encodes compact batch into Rust Vec then copies into PG StringInfo.
                let buf = unsafe { encode_compact_buf(rbr, from, to) };
                let mut si: *mut c_void = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: allocates PG StringInfo under SIFT_HOST_TRY.
                    unsafe {
                        sift_f2d_make_strinfo_bytes_try(
                            buf.as_ptr(),
                            buf.len() as c_int,
                            &mut si,
                            eb,
                        )
                    }
                })?;
                // SAFETY: writes `recs[out_n]`.
                unsafe { *recs.add(out_n as usize) = si };
                out_n += 1;
                // SAFETY: updates `*nrecs`.
                unsafe { *nrecs = out_n };
                from = to;
                continue;
            }
            let mut actual_to: c_int = to as c_int;
            let mut si: *mut c_void = ptr::null_mut();
            let mut wide = false;
            crate::guard::host_try(|eb| {
                // SAFETY: encodes granule batch under SIFT_HOST_TRY.
                unsafe {
                    sift_f2d_encode_granule_batch_try(
                        rb,
                        from as c_int,
                        to as c_int,
                        &mut actual_to,
                        &mut si,
                        &mut wide,
                        eb,
                    )
                }
            })?;
            if wide {
                return Ok(());
            }
            // SAFETY: writes `recs[out_n]`.
            unsafe { *recs.add(out_n as usize) = si };
            out_n += 1;
            // SAFETY: updates `*nrecs`.
            unsafe { *nrecs = out_n };
            from = actual_to as usize;
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = true };
        Ok(())
    })
}

fn check_batch_compact(b: *const u8) -> Result<(bool, u16, u32, u32, u32), sift_host::SiftError> {
    // SAFETY: `SiftL0BatchHeader`: `nrows` @0 (u16), `flags` @2 (u16), `bytes` @4 (u32), `xmin` @8 (u32), `cmin` @12 (u32).
    let nrows = unsafe { ptr::read_unaligned(b.cast::<u16>()) };
    // SAFETY: `flags` @2.
    let flags = unsafe { ptr::read_unaligned(b.add(2).cast::<u16>()) };
    // SAFETY: `bytes` @4.
    let bytes = unsafe { ptr::read_unaligned(b.add(4).cast::<u32>()) };
    // SAFETY: `xmin` @8.
    let xmin = unsafe { ptr::read_unaligned(b.add(8).cast::<u32>()) };
    // SAFETY: `cmin` @12.
    let cmin = unsafe { ptr::read_unaligned(b.add(12).cast::<u32>()) };
    let compact = (flags & SIFT_L0_BATCH_ROW_COMPACT) != 0;
    let hdr_sz = if compact {
        SIFT_L0_COMPACT_HDR
    } else {
        SIFT_L0_BATCH_HDR_SIZE
    } as u32;
    if bytes <= hdr_sz {
        return Err(corrupt_err(format!(
            "sift: a slab batch of {bytes} bytes is shorter than its header"
        )));
    }
    Ok((compact, nrows, bytes, xmin, cmin))
}

fn read_compact_tid(
    data: &[u8],
    pos: &mut usize,
    tid: &mut u64,
    first: bool,
) -> Result<(), sift_host::SiftError> {
    if first {
        if data.len() - *pos < 8 {
            return Err(corrupt_err(
                "sift: a compact slab batch ends inside an address",
            ));
        }
        let b = &data[*pos..*pos + 8];
        *tid = u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        *pos += 8;
    } else {
        *tid = tid.wrapping_add(unzigzag(get_varint(data, pos)?) as u64);
    }
    Ok(())
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_decode_batch_cols`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_decode_batch_cols`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_decode_batch_cols(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *const c_void,
    p_3: *const u8,
    p_4: u64,
    p_5: *const bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_l0_decode_batch_cols(p_0, p_1, p_2, p_3, p_4, p_5, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_l0_decode_batch_cols(
    rel: *mut c_void,
    rb: *mut c_void,
    spec: *const c_void,
    b: *const u8,
    want: u64,
    want_cols: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (compact, nrows, bytes, xmin, cmin) = check_batch_compact(b)?;
        if !compact {
            crate::guard::host_try(|eb| {
                // SAFETY: decodes granule-backed batch under SIFT_HOST_TRY.
                unsafe {
                    sift_f2d_l0_decode_granule_batch_try(rel, rb, spec, b, want, want_cols, eb)
                }
            })?;
            return Ok(());
        }
        // SAFETY: `b` holds `bytes` readable bytes.
        let data = unsafe {
            slice::from_raw_parts(
                b.add(SIFT_L0_COMPACT_HDR),
                (bytes as usize) - SIFT_L0_COMPACT_HDR,
            )
        };
        if want != 0 && nrows == 1 && data.len() >= 8 {
            let t0 = u64::from_ne_bytes([
                data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
            ]);
            if t0 != want {
                return Ok(());
            }
        }
        // SAFETY: `rb` points to a valid `SiftRowBuf`.
        let rbr = unsafe { &*rb.cast::<CSiftRowBuf>() };
        let ncols = rbr.ncols as usize;
        let parent = rbr.parent.cast_const();
        let ngroups = usize::try_from(rbr.ngroups).unwrap_or(0);
        let (kinds, groups, child_off, children, estart) = (
            rbr.kinds,
            rbr.groups,
            rbr.child_off,
            rbr.children,
            rbr.estart,
        );
        // SAFETY: `parent` is null or holds `ncols` entries.
        let masklen = (2 * unsafe { count_top_cols(parent, ncols) }).div_ceil(8);
        let mut pos = 0usize;
        let mut tid = 0u64;
        let mut cells = vec![CCell::default(); ncols.max(1)];
        let mut elem_vecs: Vec<Vec<CCell>> = (0..ncols.max(1)).map(|_| Vec::new()).collect();
        let mut elem_ptrs: Vec<*const CCell> = vec![ptr::null(); ncols.max(1)];
        let mut key = [0u8; SIFT_BOUND_BYTES];

        for r in 0..usize::from(nrows) {
            read_compact_tid(data, &mut pos, &mut tid, r == 0)?;
            if data.len() - pos < masklen {
                return Err(corrupt_err(
                    "sift: a compact slab batch ends inside its null bits",
                ));
            }
            let mask = &data[pos..pos + masklen];
            pos += masklen;
            cells.fill(CCell::default());
            elem_ptrs.fill(ptr::null());
            let mut k = 0usize;
            for (c, cell_slot) in cells.iter_mut().enumerate().take(ncols) {
                // SAFETY: C-ABI pointers and verified offsets.
                if unsafe { rb_is_child(parent, c) } {
                    continue;
                }
                let st = (mask[(2 * k) / 8] >> ((2 * k) % 8)) & 3;
                let need = want_cols.is_null()
                    // SAFETY: C-ABI pointers and verified offsets.
                    || unsafe { *want_cols.add(c) }
                    // SAFETY: C-ABI pointers and verified offsets.
                    || (ngroups > 0 && !estart.is_null() && !unsafe { *estart.add(c) }.is_null());
                // SAFETY: `c < ncols`.
                let ck = unsafe { *kinds.add(c) };
                if need {
                    *cell_slot = get_cell(data, &mut pos, ck, st)?;
                } else {
                    skip_cell(data, &mut pos, ck, st)?;
                    cell_slot.isnull = true;
                }
                k += 1;
            }
            for gi in 0..ngroups {
                // SAFETY: `gi < ngroups`.
                let g = unsafe { *groups.add(gi) } as usize;
                // SAFETY: C-ABI pointers and verified offsets.
                let need_grp = want_cols.is_null() || unsafe { *want_cols.add(g) };
                let cnt = if cells[g].isnull {
                    0
                } else {
                    cells[g].i as u32
                } as usize;
                // SAFETY: `child_off` holds `ngroups + 1` entries.
                let co0 = unsafe { *child_off.add(gi) } as usize;
                // SAFETY: `gi + 1 <= ngroups`.
                let co1 = unsafe { *child_off.add(gi + 1) } as usize;
                for ci in co0..co1 {
                    // SAFETY: `ci < co1`.
                    let c = unsafe { *children.add(ci) } as usize;
                    if cnt > data.len() - pos {
                        return Err(corrupt_err(format!(
                            "sift: a compact slab batch holds {cnt} elements in {} bytes",
                            data.len() - pos
                        )));
                    }
                    // SAFETY: `c < ncols`.
                    let ck = unsafe { *kinds.add(c) };
                    if !need_grp {
                        for _ in 0..cnt {
                            let state = take_slice(data, &mut pos, 1)?[0];
                            skip_cell(data, &mut pos, ck, state)?;
                        }
                        continue;
                    }
                    elem_vecs[c].clear();
                    elem_vecs[c].reserve(cnt);
                    for _ in 0..cnt {
                        let state = take_slice(data, &mut pos, 1)?[0];
                        elem_vecs[c].push(get_cell(data, &mut pos, ck, state)?);
                    }
                    elem_ptrs[c] = elem_vecs[c].as_ptr();
                }
                if !need_grp {
                    cells[g] = CCell {
                        isnull: true,
                        ..CCell::default()
                    };
                }
            }
            if want == 0 || tid == want {
                key.fill(0);
                if want_cols.is_null() {
                    // SAFETY: encodes row key.
                    unsafe { sift_f2d_row_key(spec, cells.as_ptr(), tid, key.as_mut_ptr()) };
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: appends decoded row to `rb` under SIFT_HOST_TRY.
                    unsafe {
                        sift_f2d_rowbuf_add_try(
                            rb,
                            tid,
                            xmin,
                            cmin,
                            key.as_ptr(),
                            cells.as_ptr(),
                            elem_ptrs.as_ptr(),
                            eb,
                        )
                    }
                })?;
            }
            if want != 0 && tid == want {
                break;
            }
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_batch_tids`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_batch_tids`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_batch_tids(
    p_0: *mut c_void,
    p_1: *const u8,
    p_2: *const c_void,
    p_3: *mut u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| sift_rs_l0_batch_tids(p_0, p_1, p_2, p_3, eb))
    };
}

pub unsafe extern "C" fn sift_rs_l0_batch_tids(
    rel: *mut c_void,
    b: *const u8,
    spec: *const c_void,
    tids: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: records phase visit.
        unsafe { sift_f2d_phase_stage_decode(0) };
        let (compact, nrows, bytes, _, _) = check_batch_compact(b)?;
        if usize::from(nrows) > SIFT_GRANULE_ROWS {
            return Err(corrupt_err(format!(
                "sift: invalid slab batch of {nrows} rows"
            )));
        }
        if !compact {
            crate::guard::host_try(|eb| {
                // SAFETY: decodes granule-backed batch TIDs under SIFT_HOST_TRY.
                unsafe { sift_f2d_l0_granule_batch_tids_try(rel, b, tids, eb) }
            })?;
            return Ok(());
        }
        // SAFETY: `b` holds `bytes` readable bytes.
        let data = unsafe {
            slice::from_raw_parts(
                b.add(SIFT_L0_COMPACT_HDR),
                (bytes as usize) - SIFT_L0_COMPACT_HDR,
            )
        };
        // SAFETY: `spec` points to a valid `SiftPartSpec`.
        let sp = unsafe { &*spec.cast::<CSiftPartSpec>() };
        let ncols = sp.ncols as usize;
        let kinds = sp.kinds;
        let parent = sp.parent;
        let mut ntop = 0usize;
        if nrows > 1 {
            for c in 0..ncols {
                // SAFETY: C-ABI pointers and verified offsets.
                if !unsafe { rb_is_child(parent, c) } {
                    ntop += 1;
                }
            }
        }
        let masklen = (2 * ntop).div_ceil(8);
        let mut pos = 0usize;
        let mut tid = 0u64;
        let mut nonempty = vec![false; ncols.max(1)];
        let mut child_pairs: Vec<u32> = Vec::new();
        for r in 0..usize::from(nrows) {
            read_compact_tid(data, &mut pos, &mut tid, r == 0)?;
            // SAFETY: `r < nrows`.
            unsafe { *tids.add(r) = tid };
            if r + 1 < usize::from(nrows) {
                // SAFETY: records phase visit.
                unsafe { sift_f2d_phase_stage_decode(1) };
                let mask = take_slice(data, &mut pos, masklen)?;
                let mut len_pos = pos;
                nonempty[..ncols].fill(false);
                let mut k = 0usize;
                for (c, ne_slot) in nonempty.iter_mut().enumerate().take(ncols) {
                    // SAFETY: C-ABI pointers and verified offsets.
                    if unsafe { rb_is_child(parent, c) } {
                        continue;
                    }
                    let st = (mask[k / 4] >> (2 * (k % 4))) & 3;
                    // SAFETY: `c < ncols`.
                    let cell = get_cell(data, &mut pos, unsafe { *kinds.add(c) }, st)?;
                    if c <= usize::from(i16::MAX as u16) && cell.i != 0 {
                        *ne_slot = true;
                    }
                    k += 1;
                }
                if parent.is_null() {
                    continue;
                }
                // SAFETY: records phase visit.
                unsafe { sift_f2d_phase_stage_decode(2) };
                child_pairs.clear();
                for c in 0..ncols {
                    // SAFETY: `c < ncols`.
                    let g = unsafe { *parent.add(c) };
                    if g < 0 || !nonempty[g as usize] {
                        continue;
                    }
                    child_pairs.push(((g as u32) << 16) | (c as u32));
                }
                child_pairs.sort_unstable();
                let mut ci = 0usize;
                let mut lk = 0usize;
                for c in 0..ncols {
                    if ci >= child_pairs.len() {
                        break;
                    }
                    // SAFETY: C-ABI pointers and verified offsets.
                    if unsafe { rb_is_child(parent, c) } {
                        continue;
                    }
                    let st = (mask[lk / 4] >> (2 * (lk % 4))) & 3;
                    // SAFETY: `c < ncols`.
                    let cell = get_cell(data, &mut len_pos, unsafe { *kinds.add(c) }, st)?;
                    lk += 1;
                    while ci < child_pairs.len() && (child_pairs[ci] >> 16) == (c as u32) {
                        let col = (child_pairs[ci] & 0xFFFF) as usize;
                        ci += 1;
                        // SAFETY: `col < ncols`.
                        let ck = unsafe { *kinds.add(col) };
                        for _ in 0..(cell.i as u32) {
                            let state = take_slice(data, &mut pos, 1)?[0];
                            let _ = get_cell(data, &mut pos, ck, state)?;
                        }
                    }
                }
            }
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_batch_tid_bounds`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_batch_tid_bounds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_batch_tid_bounds(
    p_0: *mut c_void,
    p_1: *const u8,
    p_2: *const c_void,
    p_3: *mut u64,
    p_4: *mut u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(p_0, |eb| {
            sift_rs_l0_batch_tid_bounds(p_0, p_1, p_2, p_3, p_4, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_l0_batch_tid_bounds(
    rel: *mut c_void,
    b: *const u8,
    spec: *const c_void,
    tid_min: *mut u64,
    tid_max: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: records phase visit.
        unsafe { sift_f2d_phase_stage_decode(3) };
        let mut tids = [0u64; SIFT_GRANULE_ROWS];
        crate::guard::host_try(|eb| {
            // SAFETY: extracts all batch TIDs.
            unsafe { sift_rs_l0_batch_tids(rel, b, spec, tids.as_mut_ptr(), eb) }
        })?;
        // SAFETY: `b->nrows` @0 (u16).
        let nrows = usize::from(unsafe { ptr::read_unaligned(b.cast::<u16>()) });
        // SAFETY: `tid_min` and `tid_max` are writable.
        let (mut lo, mut hi) = unsafe { (*tid_min, *tid_max) };
        for &t in &tids[..nrows] {
            lo = lo.min(t);
            hi = hi.max(t);
        }
        // SAFETY: writes outputs.
        unsafe {
            *tid_min = lo;
            *tid_max = hi;
        }
        Ok(())
    })
}
