//! C-ABI FFI exports for Format 1 packed `SiftColRow` serialization (`src/col/f1/rowpack.h`),
//! replacing `src/col/f1/rowpack.c`.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::ffi::CItemPointerData;
use sift_abi::varint::put_varint;
use sift_abi::varint::unzigzag;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::am_table_ffi::host_helpers::{host_alloc, si_append};
use crate::flip2_f1::batch::SiftColRowC;
use crate::flip2_f1::pagg_types::put_zz;

const PK_NULL: u8 = 1;
const PK_OVERFLOW: u8 = 2;
const PK_LO: u8 = 4;
const PK_TAG: u8 = 3;

#[inline]
fn is_bytes(def: &SiftColDef) -> bool {
    def.store == SIFT_COLS_STR || def.store == SIFT_COLS_VAR
}

#[inline]
fn is_plain(v: &SiftColValueC) -> bool {
    !v.isnull && !v.overflow && v.lo == 0 && v.tag == 0
}

#[inline]
fn control(v: &SiftColValueC) -> u8 {
    (if v.isnull { PK_NULL } else { 0 })
        | (if v.overflow { PK_OVERFLOW } else { 0 })
        | (if v.lo != 0 { PK_LO } else { 0 })
        | (v.tag << PK_TAG)
}

#[inline]
fn bit_get(bm: &[u8], bit: usize) -> bool {
    ((bm[bit / 8] >> (bit % 8)) & 1) != 0
}

#[inline]
fn bit_set(bm: &mut [u8], bit: usize) {
    bm[bit / 8] |= 1u8 << (bit % 8);
}

#[inline]
unsafe fn get_varint(mut p: *const u8) -> (*const u8, u64) {
    let mut v = 0u64;
    let mut sh = 0u32;
    loop {
        // SAFETY: packed row was produced by `sift_colrow_pack` with valid varint termination.
        let b = unsafe { *p };
        // SAFETY: advancing within packed row buffer.
        p = unsafe { p.add(1) };
        v |= u64::from(b & 0x7F) << sh;
        if (b & 0x80) == 0 {
            return (p, v);
        }
        sh += 7;
    }
}

fn put_val(buf: &mut Vec<u8>, def: &SiftColDef, v: &SiftColValueC, with_control: bool) {
    if with_control {
        buf.push(control(v));
    }
    if !v.isnull {
        if is_bytes(def) {
            put_varint(buf, u64::from(v.len));
            if v.len > 0 && !v.as_str_ptr().is_null() {
                // SAFETY: `v.v` points to `v.len` readable bytes.
                let s = unsafe { slice::from_raw_parts(v.as_str_ptr(), v.len as usize) };
                buf.extend_from_slice(s);
            }
        } else if def.store == SIFT_COLS_INT {
            put_zz(buf, v.v as i64);
        } else {
            buf.extend_from_slice(&(v.v as u64).to_le_bytes());
        }
    }
    if v.lo != 0 {
        put_zz(buf, v.lo);
    }
}

unsafe fn get_val(
    mut p: *const u8,
    def: &SiftColDef,
    v: &mut SiftColValueC,
    with_control: bool,
) -> *const u8 {
    let ctl = if with_control {
        // SAFETY: `p` points within packed row buffer.
        let b = unsafe { *p };
        // SAFETY: advancing within packed row buffer.
        p = unsafe { p.add(1) };
        b
    } else {
        0
    };
    *v = SiftColValueC {
        v: 0,
        len: 0,
        lo: 0,
        isnull: (ctl & PK_NULL) != 0,
        overflow: (ctl & PK_OVERFLOW) != 0,
        xp: ptr::null(),
        xplen: 0,
        tag: ctl >> PK_TAG,
    };
    if !v.isnull {
        if is_bytes(def) {
            // SAFETY: valid varint in packed row.
            let (np, x) = unsafe { get_varint(p) };
            p = np;
            v.len = x as u32;
            v.v = p as usize;
            // SAFETY: string payload of `v.len` bytes follows immediately.
            p = unsafe { p.add(v.len as usize) };
        } else if def.store == SIFT_COLS_INT {
            // SAFETY: valid varint in packed row.
            let (np, x) = unsafe { get_varint(p) };
            p = np;
            v.v = unzigzag(x) as usize;
        } else {
            // SAFETY: 8-byte float payload follows immediately.
            let b = unsafe { slice::from_raw_parts(p, 8) };
            v.v = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as usize;
            // SAFETY: advancing past 8-byte float.
            p = unsafe { p.add(8) };
        }
    }
    if (ctl & PK_LO) != 0 {
        // SAFETY: valid varint in packed row.
        let (np, x) = unsafe { get_varint(p) };
        p = np;
        v.lo = unzigzag(x);
    }
    p
}

fn count_top_child(cols: &[SiftColDef]) -> (usize, usize, usize) {
    let ntop = cols.iter().filter(|d| d.parent < 0).count();
    let nchild = cols.len() - ntop;
    (ntop, nchild, (ntop + 2 * nchild).div_ceil(8))
}

/// Packs `row` into `out` (`StringInfo`) (`sift_colrow_pack`).
///
/// # Safety
/// `out`, `sc`, and `row` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colrow_pack(
    out: *mut c_void,
    sc: *const SiftColSchema,
    row: *const SiftColRowC,
) {
    if out.is_null() || sc.is_null() || row.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `sc` and `row`.
    let (sr, rr) = unsafe { (&*sc, &*row) };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    let (ntop, nchild, nb) = count_top_child(cols);
    let mut buf = Vec::with_capacity(6 + nb + ncols * 8);
    buf.extend_from_slice(&rr.tid.bi_hi.to_ne_bytes());
    buf.extend_from_slice(&rr.tid.bi_lo.to_ne_bytes());
    buf.extend_from_slice(&rr.tid.ip_posid.to_ne_bytes());
    let bm_at = buf.len();
    buf.resize(bm_at + nb, 0);

    let mut top = 0usize;
    for (c, d) in cols.iter().enumerate() {
        if d.parent < 0 {
            // SAFETY: `rr.val` holds `ncols` entries.
            let v = unsafe { &*rr.val.add(c) };
            let irregular = !is_plain(v);
            if irregular {
                bit_set(&mut buf[bm_at..bm_at + nb], top);
            }
            put_val(&mut buf, d, v, irregular);
            top += 1;
        }
    }
    let mut child = 0usize;
    for (c, d) in cols.iter().enumerate() {
        if d.parent < 0 {
            continue;
        }
        // SAFETY: `rr.elem` holds `ncols` pointers.
        let el_ptr = unsafe { *rr.elem.add(c) };
        if !el_ptr.is_null() {
            // SAFETY: `d.parent` is a valid top-level leaf index.
            let pv = unsafe { &*rr.val.add(d.parent as usize) };
            let n = if pv.isnull { 0usize } else { pv.v };
            // SAFETY: `el_ptr` holds `n` entries.
            let elems = unsafe { slice::from_raw_parts(el_ptr, n) };
            let irregular = elems.iter().any(|ev| !is_plain(ev));
            bit_set(&mut buf[bm_at..bm_at + nb], ntop + child);
            if irregular {
                bit_set(&mut buf[bm_at..bm_at + nb], ntop + nchild + child);
            }
            for ev in elems {
                put_val(&mut buf, d, ev, irregular);
            }
        }
        child += 1;
    }
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &buf) };
}

/// Unpacks a packed row at `p` into `row`, returning the end pointer (`sift_colrow_unpack`).
///
/// # Safety
/// `p`, `sc`, and `row` (with `row.val` and `row.elem` pre-allocated) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colrow_unpack(
    p: *const c_char,
    sc: *const SiftColSchema,
    row: *mut SiftColRowC,
) -> *const c_char {
    if p.is_null() || sc.is_null() || row.is_null() {
        return p;
    }
    // SAFETY: caller guarantees valid `sc` and `row`.
    let (sr, rr) = unsafe { (&*sc, &mut *row) };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: `sr.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    let (ntop, nchild, nb) = count_top_child(cols);
    let mut cur = p.cast::<u8>();
    // SAFETY: `cur` holds 6-byte `CItemPointerData`.
    unsafe {
        ptr::copy_nonoverlapping(
            cur,
            (&raw mut rr.tid).cast::<u8>(),
            size_of::<CItemPointerData>(),
        );
        cur = cur.add(size_of::<CItemPointerData>());
    }
    // SAFETY: `cur` holds `nb` bitmap bytes.
    let bm = unsafe { slice::from_raw_parts(cur, nb) };
    // SAFETY: advancing past bitmap.
    cur = unsafe { cur.add(nb) };
    rr.ncols = sr.ncols;
    // SAFETY: `rr.val` and `rr.elem` hold `ncols` writable entries.
    unsafe {
        ptr::write_bytes(rr.val, 0, ncols);
        ptr::write_bytes(rr.elem, 0, ncols);
    }
    let mut top = 0usize;
    for (c, d) in cols.iter().enumerate() {
        if d.parent < 0 {
            let irregular = bit_get(bm, top);
            top += 1;
            // SAFETY: `rr.val[c]` is valid and `cur` is within packed row.
            cur = unsafe { get_val(cur, d, &mut *rr.val.add(c), irregular) };
        }
    }
    let mut child = 0usize;
    for (c, d) in cols.iter().enumerate() {
        if d.parent < 0 {
            continue;
        }
        if bit_get(bm, ntop + child) {
            // SAFETY: `d.parent` is a valid top-level leaf index.
            let pv = unsafe { &*rr.val.add(d.parent as usize) };
            let n = if pv.isnull { 0usize } else { pv.v };
            let irregular = bit_get(bm, ntop + nchild + child);
            // SAFETY: allocates element array in `CurrentMemoryContext`.
            let arr = unsafe {
                host_alloc(
                    ptr::null_mut(),
                    n.max(1) * size_of::<SiftColValueC>(),
                    8,
                    false,
                )
            }
            .cast::<SiftColValueC>();
            // SAFETY: `c < ncols`.
            unsafe { *rr.elem.add(c) = arr };
            for i in 0..n {
                // SAFETY: `i < n` within `arr`, `cur` within packed row.
                cur = unsafe { get_val(cur, d, &mut *arr.add(i), irregular) };
            }
        }
        child += 1;
    }
    cur.cast::<c_char>()
}
