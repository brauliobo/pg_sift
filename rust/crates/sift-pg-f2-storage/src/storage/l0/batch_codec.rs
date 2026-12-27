//! Live C-ABI cutover for `src/col/f2/l0/batch_codec.c`.

use core::ffi::{c_char, c_int, c_void};
use core::{ptr, slice};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::pg_result;

use sift_abi::HostRel;

use crate::f2::storage::abi::base::{
    PG_MAX_ALLOC_SIZE, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_GRANULE_ROWS,
};
use crate::f2::storage::abi::structs::{CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::common::corrupt_err;

const CELL_VALUE: u8 = 0;
const CELL_NULL: u8 = 1;
const CELL_TAGGED: u8 = 2;
const CELL_VALUE_TAGGED: u8 = 3;
use crate::f2::storage::abi::consts::{SIFT_L0_BATCH_HDR_SIZE, SIFT_L0_COMPACT_HDR};
const SIFT_L0_COMPACT_ROWS: c_int = 16;
use crate::f2::storage::abi::consts::SIFT_L0_BATCH_ROW_COMPACT;
const CELL_BYTES_MAX: u64 = 22;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
unsafe fn sift_f2d_row_key(
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    cells: *const CCell,
    tid: u64,
    key_out: *mut u8,
) {
    unsafe { crate::f2::storage::build::hooks::sift_f2d_row_key(spec, cells.cast(), tid, key_out) };
}
use crate::f2::storage::build::granule_hooks::{
    sift_f2d_encode_granule_batch_try, sift_f2d_l0_decode_granule_batch_try,
    sift_f2d_l0_granule_batch_tids_try,
};
use crate::f2::storage::build::hooks::sift_f2d_rowbuf_add_try;

use crate::f2::storage::root::stor_pg::{
    sift_f2d_make_strinfo_bytes_try, sift_f2d_phase_stage_decode,
};

#[inline]
const fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
pub const fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ (-((v & 1) as i64))
}

#[inline]
pub(crate) fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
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

fn rowbuf_cell(rb: &CSiftRowBuf, c: usize, idx: usize) -> CCell {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (kind, nlc) = (*rb.kinds.add(c), *rb.isnull.add(c));
        let isnull = !nlc.is_null() && *nlc.add(idx);
        let tgc = *rb.tag.add(c);
        let tag = if !tgc.is_null() { *tgc.add(idx) } else { 0 };
        let xpc = *rb.xpay.add(c);
        let (xp, xplen) = if !xpc.is_null() {
            let p = *xpc.add(idx);
            let l = if !p.is_null() {
                *(*rb.xplen.add(c)).add(idx)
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
                cell.i = *(*rb.i.add(c)).add(idx);
            } else if kind == (SIFT_CELL_F8 as i32) {
                cell.f = *(*rb.f.add(c)).add(idx);
            } else {
                cell.s = *(*rb.s.add(c)).add(idx);
                cell.slen = *(*rb.slen.add(c)).add(idx);
            }
        }
        cell
    }
}

fn put_cell(buf: &mut Vec<u8>, kind: i32, c: &CCell) {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if c.tag != 0 {
            buf.push(c.tag);
            if !c.xp.is_null() {
                put_varint(buf, u64::from(c.xplen) + 1);
                if c.xplen > 0 {
                    buf.extend_from_slice(slice::from_raw_parts(
                        c.xp.cast::<u8>(),
                        c.xplen as usize,
                    ));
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
                buf.extend_from_slice(slice::from_raw_parts(c.s.cast::<u8>(), c.slen as usize));
            }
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
fn rb_is_child(parent: &[i16], c: usize) -> bool {
    !parent.is_empty() && parent[c] >= 0
}

fn compact_bytes_bound(rb: &CSiftRowBuf, from: usize, to: usize) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ncols = rb.ncols as usize;
        let parent = crate::guard::opt_slice(rb.parent, ncols);
        let estart = rb.estart;
        let mut bytes = (SIFT_L0_COMPACT_HDR + 7) as u64
            + ((to - from) as u64) * (10 + (2 * ncols).div_ceil(8) as u64);
        for c in 0..ncols {
            let (lo, hi) = if rb_is_child(parent, c) {
                let g = parent[c] as usize;
                let eg = *estart.add(g);
                ((*eg.add(from)) as usize, (*eg.add(to)) as usize)
            } else {
                (from, to)
            };
            for j in lo..hi {
                let cell = rowbuf_cell(rb, c, j);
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
}

#[inline]
fn count_top_cols(parent: &[i16], ncols: usize) -> usize {
    ncols - parent.iter().filter(|&&g| g >= 0).count()
}

fn encode_compact_buf(rb: &CSiftRowBuf, from: usize, to: usize) -> Vec<u8> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ncols = rb.ncols as usize;
        let parent = crate::guard::opt_slice(rb.parent, ncols);
        let ngroups = usize::try_from(rb.ngroups).unwrap_or(0);
        let masklen = (2 * count_top_cols(parent, ncols)).div_ceil(8);
        let mut buf = vec![0u8; SIFT_L0_COMPACT_HDR];
        let mut mask = vec![0u8; masklen];
        let (tids, kinds) = (
            crate::guard::opt_slice(rb.tid, to),
            crate::guard::opt_slice(rb.kinds, ncols),
        );
        let mut prev = 0;
        for (r, &tid) in tids.iter().enumerate().skip(from) {
            if r == from {
                buf.extend_from_slice(&tid.to_ne_bytes());
            } else {
                put_varint(&mut buf, zigzag(tid.wrapping_sub(prev) as i64));
            }
            prev = tid;
            mask.fill(0);
            let mut k = 0usize;
            for c in 0..ncols {
                if !rb_is_child(parent, c) {
                    let cell = rowbuf_cell(rb, c, r);
                    mask[(2 * k) / 8] |= cell_state(&cell) << ((2 * k) % 8);
                    k += 1;
                }
            }
            buf.extend_from_slice(&mask);
            for c in 0..ncols {
                if !rb_is_child(parent, c) {
                    let cell = rowbuf_cell(rb, c, r);
                    put_cell(&mut buf, kinds[c], &cell);
                }
            }
            for gi in 0..ngroups {
                let g = (*rb.groups.add(gi)) as usize;
                let co0 = (*rb.child_off.add(gi)) as usize;
                let co1 = (*rb.child_off.add(gi + 1)) as usize;
                let eg = *rb.estart.add(g);
                let e0 = (*eg.add(r)) as usize;
                let e1 = (*eg.add(r + 1)) as usize;
                for ci in co0..co1 {
                    let c = (*rb.children.add(ci)) as usize;
                    let ck = kinds[c];
                    for j in e0..e1 {
                        let cell = rowbuf_cell(rb, c, j);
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
        buf[8..12].copy_from_slice(&(*rb.xmin.add(from)).to_ne_bytes());
        buf[12..16].copy_from_slice(&(*rb.cmin.add(from)).to_ne_bytes());
        buf
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_encode_batches`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_encode_batches`.
pub(crate) unsafe fn sift_l0_encode_batches(
    p_0: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    p_1: *mut *mut c_void,
    p_2: &mut c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(core::ptr::null_mut(), false, |out| {
            sift_rs_l0_encode_batches(p_0, p_1, p_2, out)
        })
    }
}

pub unsafe fn sift_rs_l0_encode_batches(
    rb: *const crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    recs: *mut *mut c_void,
    nrecs: *mut c_int,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *nrecs = 0;
        *ok_out = false;

        let rbr = &*rb.cast::<CSiftRowBuf>();
        let n = rbr.n as usize;
        let xmins = rbr.xmin;
        let cmins = rbr.cmin;
        let mut from = 0usize;
        let mut out_n: c_int = 0;
        while from < n {
            let (xm0, cm0) = (*xmins.add(from), *cmins.add(from));
            let mut to = from + 1;
            while to < n && *xmins.add(to) == xm0 && *cmins.add(to) == cm0 {
                to += 1;
            }
            if ((to - from) as c_int) < SIFT_L0_COMPACT_ROWS {
                if compact_bytes_bound(rbr, from, to) >= (PG_MAX_ALLOC_SIZE as u64) {
                    return Ok(());
                }
                let buf = encode_compact_buf(rbr, from, to);
                let si = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_f2d_make_strinfo_bytes_try(buf.as_ptr(), buf.len() as c_int, output, eb)
                })?;
                *recs.add(out_n as usize) = si;
                out_n += 1;
                *nrecs = out_n;
                from = to;
                continue;
            }
            let mut actual_to: c_int = to as c_int;
            let mut si = ptr::null_mut();
            let wide = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_f2d_encode_granule_batch_try(
                    rb,
                    from as c_int,
                    to as c_int,
                    &mut actual_to,
                    &mut si,
                    output,
                    eb,
                )
            })?;
            if wide {
                return Ok(());
            }
            *recs.add(out_n as usize) = si;
            out_n += 1;
            *nrecs = out_n;
            from = actual_to as usize;
        }
        *ok_out = true;
        Ok(())
    }
}

fn check_batch_compact(b: *const u8) -> Result<(bool, u16, u32, u32, u32), sift_host::SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (nrows, flags, bytes, xmin) = (
            ptr::read_unaligned(b.cast::<u16>()),
            ptr::read_unaligned(b.add(2).cast::<u16>()),
            ptr::read_unaligned(b.add(4).cast::<u32>()),
            ptr::read_unaligned(b.add(8).cast::<u32>()),
        );
        let cmin = ptr::read_unaligned(b.add(12).cast::<u32>());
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

pub unsafe fn sift_rs_l0_decode_batch_cols(
    rel: *mut HostRel,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    b: *const u8,
    want: u64,
    want_cols: *const bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (compact, nrows, bytes, xmin, cmin) = check_batch_compact(b)?;
        if !compact {
            sift_pg_base::host_result!(sift_f2d_l0_decode_granule_batch_try(
                rel, rb, spec, b, want, want_cols
            ))?;
            return Ok(());
        }
        let data = slice::from_raw_parts(
            b.add(SIFT_L0_COMPACT_HDR),
            (bytes as usize) - SIFT_L0_COMPACT_HDR,
        );
        if want != 0 && nrows == 1 && data.len() >= 8 {
            let t0 = u64::from_ne_bytes([
                data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
            ]);
            if t0 != want {
                return Ok(());
            }
        }
        let rbr = &*rb.cast::<CSiftRowBuf>();
        let ncols = rbr.ncols as usize;
        let parent = crate::guard::opt_slice(rbr.parent, ncols);
        let ngroups = usize::try_from(rbr.ngroups).unwrap_or(0);
        let (kinds, groups, child_off, children, estart) = (
            rbr.kinds,
            rbr.groups,
            rbr.child_off,
            rbr.children,
            rbr.estart,
        );
        let masklen = (2 * count_top_cols(parent, ncols)).div_ceil(8);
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
                if rb_is_child(parent, c) {
                    continue;
                }
                let st = (mask[(2 * k) / 8] >> ((2 * k) % 8)) & 3;
                let need = want_cols.is_null()
                    || *want_cols.add(c)
                    || (ngroups > 0 && !estart.is_null() && !(*estart.add(c)).is_null());
                let ck = *kinds.add(c);
                if need {
                    *cell_slot = get_cell(data, &mut pos, ck, st)?;
                } else {
                    skip_cell(data, &mut pos, ck, st)?;
                    cell_slot.isnull = true;
                }
                k += 1;
            }
            for gi in 0..ngroups {
                let g = (*groups.add(gi)) as usize;
                let need_grp = want_cols.is_null() || *want_cols.add(g);
                let cnt = if cells[g].isnull {
                    0
                } else {
                    cells[g].i as u32
                } as usize;
                let co0 = (*child_off.add(gi)) as usize;
                let co1 = (*child_off.add(gi + 1)) as usize;
                for ci in co0..co1 {
                    let c = (*children.add(ci)) as usize;
                    if cnt > data.len() - pos {
                        return Err(corrupt_err(format!(
                            "sift: a compact slab batch holds {cnt} elements in {} bytes",
                            data.len() - pos
                        )));
                    }
                    let ck = *kinds.add(c);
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
                    sift_f2d_row_key(spec, cells.as_ptr(), tid, key.as_mut_ptr());
                }

                sift_f2d_rowbuf_add_try(
                    rb,
                    tid,
                    xmin,
                    cmin,
                    key.as_ptr(),
                    cells.as_ptr().cast(),
                    elem_ptrs.as_ptr().cast(),
                )?;
            }
            if want != 0 && tid == want {
                break;
            }
        }
        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_l0_batch_tids`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_l0_batch_tids`.
pub unsafe fn sift_l0_batch_tids(
    p_0: *mut c_void,
    p_1: *const u8,
    p_2: *const c_void,
    p_3: *mut u64,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        pg_result(p_0.cast(), || {
            sift_rs_l0_batch_tids(p_0.cast(), p_1, p_2, p_3)
        })
    };
}

pub unsafe fn sift_rs_l0_batch_tids(
    rel: *mut HostRel,
    b: *const u8,
    spec: *const c_void,
    tids: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_f2d_phase_stage_decode(0);
        let (compact, nrows, bytes, _, _) = check_batch_compact(b)?;
        if usize::from(nrows) > SIFT_GRANULE_ROWS {
            return Err(corrupt_err(format!(
                "sift: invalid slab batch of {nrows} rows"
            )));
        }
        if !compact {
            host_result!(sift_f2d_l0_granule_batch_tids_try(rel, b, tids))?;
            return Ok(());
        }
        let data = slice::from_raw_parts(
            b.add(SIFT_L0_COMPACT_HDR),
            (bytes as usize) - SIFT_L0_COMPACT_HDR,
        );
        let sp = &*spec.cast::<CSiftPartSpec>();
        let ncols = sp.ncols as usize;
        let kinds = sp.kinds;
        let parent = crate::guard::opt_slice(sp.parent, if nrows > 1 { ncols } else { 0 });
        let ntop = count_top_cols(parent, ncols);
        let masklen = (2 * ntop).div_ceil(8);
        let mut pos = 0usize;
        let mut tid = 0u64;
        let mut nonempty = vec![false; ncols.max(1)];
        let mut child_pairs: Vec<u32> = Vec::new();
        for r in 0..usize::from(nrows) {
            read_compact_tid(data, &mut pos, &mut tid, r == 0)?;
            *tids.add(r) = tid;
            if r + 1 < usize::from(nrows) {
                sift_f2d_phase_stage_decode(1);
                let mask = take_slice(data, &mut pos, masklen)?;
                let mut len_pos = pos;
                nonempty[..ncols].fill(false);
                let mut k = 0usize;
                for (c, ne_slot) in nonempty.iter_mut().enumerate().take(ncols) {
                    if rb_is_child(parent, c) {
                        continue;
                    }
                    let st = (mask[k / 4] >> (2 * (k % 4))) & 3;
                    let cell = get_cell(data, &mut pos, *kinds.add(c), st)?;
                    if c <= usize::from(i16::MAX as u16) && cell.i != 0 {
                        *ne_slot = true;
                    }
                    k += 1;
                }
                if parent.is_empty() {
                    continue;
                }
                sift_f2d_phase_stage_decode(2);
                child_pairs.clear();
                for (c, &g) in parent.iter().enumerate() {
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
                    if rb_is_child(parent, c) {
                        continue;
                    }
                    let st = (mask[lk / 4] >> (2 * (lk % 4))) & 3;
                    let cell = get_cell(data, &mut len_pos, *kinds.add(c), st)?;
                    lk += 1;
                    while ci < child_pairs.len() && (child_pairs[ci] >> 16) == (c as u32) {
                        let col = (child_pairs[ci] & 0xFFFF) as usize;
                        ci += 1;
                        let ck = *kinds.add(col);
                        for _ in 0..(cell.i as u32) {
                            let state = take_slice(data, &mut pos, 1)?[0];
                            let _ = get_cell(data, &mut pos, ck, state)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

pub unsafe fn sift_rs_l0_batch_tid_bounds(
    rel: *mut HostRel,
    b: *const u8,
    spec: *const c_void,
    tid_min: &mut u64,
    tid_max: &mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_f2d_phase_stage_decode(3);
        let mut tids = [0u64; SIFT_GRANULE_ROWS];
        sift_rs_l0_batch_tids(rel, b, spec, tids.as_mut_ptr())?;
        let nrows = usize::from(ptr::read_unaligned(b.cast::<u16>()));
        let (mut lo, mut hi) = (*tid_min, *tid_max);
        for &t in &tids[..nrows] {
            lo = lo.min(t);
            hi = hi.max(t);
        }
        *tid_min = lo;
        *tid_max = hi;
        Ok(())
    }
}
