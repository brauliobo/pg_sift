//! C-ABI FFI exports for Format 1 point directories (`src/col/f1/point.h`),
//! replacing `src/col/f1/point.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::hash::fmix64;
use sift_abi::varint::put_varint;

use crate::table::col::api::SiftColSchema;
use crate::table::col::runs::resolve_auto_leaf_list_c;
use crate::table::col::setsum::sift_cset_leaf_ok;
use crate::table::host_helpers::si_append;

pub(crate) const SIFT_CPOINT_TID_LIST: u64 = 0x8000;
pub(crate) const SIFT_CPOINT_EMPTY: u64 = u64::MAX;
pub(crate) const SIFT_CPOINT_LIST: u64 = 1u64 << 31;
pub(crate) const SIFT_CPOINT_DENSE: u64 = 0x7FFF_FFFF;
pub(crate) const SIFT_CPOINT_PK_BUCKET: u32 = 64;
pub(crate) const SIFT_CPOINT_PK_RBITS: u32 = 16;
const SIFT_CPOINT_PK_RUN: u32 = 1024;

/// C-ABI mirror of `SiftCPackPar` in `src/col/f1/point.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCPackParC {
    pub dense: u8,
    pub rbits: u8,
    pub pbits: u8,
    pub zero0: u8,
    pub nbuckets: u32,
    pub kmin: i64,
    pub pbase: u64,
    pub pmul: u32,
    pub zero1: u32,
}

#[inline]
const fn cpoint_tid_code(key: u64) -> u64 {
    ((key >> 16) << 9) | (key & 0xFFFF)
}

#[inline]
const fn cpoint_pos(hash: u64, nslots: u32, exact: bool) -> u32 {
    if exact {
        (((hash >> 32) * (nslots as u64)) >> 32) as u32
    } else {
        ((hash >> 32) as u32) & (nslots - 1)
    }
}

#[inline]
const fn cpoint_next(p: u32, nslots: u32) -> u32 {
    if p + 1 == nslots { 0 } else { p + 1 }
}

#[inline]
fn cpoint_slots(n: u32, exact: bool) -> u32 {
    let mut s = 16u64;
    if exact {
        let want = (u64::from(n) * 4).div_ceil(3);
        return if want > s { want as u32 } else { s as u32 };
    }
    while s * 3 < u64::from(n) * 4 {
        s *= 2;
    }
    s as u32
}

#[inline]
const fn log2_floor(x: u64) -> u32 {
    63 - x.leading_zeros()
}

#[inline]
fn pk_put(buf: &mut [u8], at: u64, v: u64) {
    let byte_off = (at / 8) as usize;
    let mut w = u64::from_le_bytes([
        buf[byte_off],
        buf[byte_off + 1],
        buf[byte_off + 2],
        buf[byte_off + 3],
        buf[byte_off + 4],
        buf[byte_off + 5],
        buf[byte_off + 6],
        buf[byte_off + 7],
    ]);
    w |= v << (at % 8);
    buf[byte_off..byte_off + 8].copy_from_slice(&w.to_le_bytes());
}

fn pk_maxrun(e: &[(i64, u64)], rbits: u32) -> u32 {
    let mut most = 0u32;
    let mut i = 0usize;
    while i < e.len() {
        let bk = (e[i].0 as u64) >> rbits;
        let mut j = i + 1;
        while j < e.len() && ((e[j].0 as u64) >> rbits) == bk {
            j += 1;
        }
        most = most.max((j - i) as u32);
        i = j;
    }
    most
}

/// # Safety
/// `opt`, `s`, `names`, `leaf` must be valid (with `s` optionally null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpoint_spec_parse(
    opt: *const c_char,
    s: *const SiftColSchema,
    names: *const *const c_char,
    leaf: *mut bool,
) -> *const c_char {
    // SAFETY: caller guarantees valid pointers.
    unsafe {
        resolve_auto_leaf_list_c(
            opt,
            s,
            names,
            leaf,
            None,
            |sc, def| {
                if def.is_null() {
                    return false;
                }
                (*def).parent < 0 && sift_cset_leaf_ok(sc, def)
            },
            c"not a plain integer, text or uuid column of the top level".as_ptr(),
        )
    }
}

/// # Safety
/// `opt` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpoint_syntax(opt: *const c_char) -> *const c_char {
    // SAFETY: null schema checks syntax only.
    unsafe { sift_cpoint_spec_parse(opt, ptr::null(), ptr::null(), ptr::null_mut()) }
}

pub extern "C" fn sift_cpoint_hash(key: i64) -> u64 {
    fmix64(key as u64)
}

/// # Safety
/// `par` must be a valid pointer to `SiftCPackParC`.
pub unsafe extern "C" fn sift_cpoint_pk_bytes(par: *const SiftCPackParC, n: u32) -> u64 {
    if par.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `par`.
    let p = unsafe { *par };
    let dir_bytes = ((u64::from(p.nbuckets) + 1) * 4 + 7) & !7u64;
    let body_bits = u64::from(n) * u64::from(p.rbits + p.pbits);
    let body_bytes = (body_bits.div_ceil(8) + 7) & !7u64;
    dir_bytes + body_bytes
}

fn pk_build(
    e: &mut [(i64, u64)],
    maxcode: u64,
    pbase: u64,
    pmul: u32,
    limit: u64,
) -> Option<(SiftCPackParC, Vec<u8>, u32)> {
    let n = e.len() as u32;
    let pbits = log2_floor(maxcode | 1) + 1;
    let mut par = SiftCPackParC {
        pbase,
        pmul,
        pbits: pbits as u8,
        ..SiftCPackParC::default()
    };
    if pbits > 48 {
        return None;
    }
    let span = (e[e.len() - 1].0 as u64).wrapping_sub(e[0].0 as u64);
    let range = span.wrapping_add(1);
    if span < (1u64 << 56) {
        let r = log2_floor((range * u64::from(SIFT_CPOINT_PK_BUCKET) / u64::from(n)).max(1));
        if r < SIFT_CPOINT_PK_RBITS {
            let kmin = e[0].0;
            for item in e.iter_mut() {
                item.0 = (item.0 as u64).wrapping_sub(kmin as u64) as i64;
            }
            if pk_maxrun(e, r) <= SIFT_CPOINT_PK_RUN {
                par.dense = 1;
                par.rbits = r as u8;
                par.kmin = kmin;
                par.nbuckets = (((range - 1) >> r) + 1) as u32;
            } else {
                for item in e.iter_mut() {
                    item.0 = (item.0 as u64).wrapping_add(kmin as u64) as i64;
                }
            }
        }
    }
    if par.dense == 0 {
        let lg = if n < 2 * SIFT_CPOINT_PK_BUCKET {
            0
        } else {
            log2_floor(u64::from(n / SIFT_CPOINT_PK_BUCKET))
        };
        par.rbits = SIFT_CPOINT_PK_RBITS as u8;
        par.nbuckets = 1u32 << lg;
        let shift = 64 - lg - u32::from(par.rbits);
        for item in e.iter_mut() {
            item.0 = (fmix64(item.0 as u64) >> shift) as i64;
        }
        e.sort_unstable();
        if pk_maxrun(e, u32::from(par.rbits)) > SIFT_CPOINT_PK_RUN {
            return None;
        }
    }
    // SAFETY: `&par` is a valid stack struct.
    let bytes = unsafe { sift_cpoint_pk_bytes(&par, n) };
    if limit > 0 && bytes >= limit {
        return None;
    }
    let dirbytes = (((u64::from(par.nbuckets) + 1) * 4 + 7) & !7u64) as usize;
    let mut buf = vec![0u8; (bytes as usize) + 16];
    let mut keys = 0u32;
    let mut b = 0u32;
    let mut at = 0u64;
    let rbits = u32::from(par.rbits);
    let rmask = (1u64 << rbits) - 1;

    for i in 0..e.len() {
        let bk = ((e[i].0 as u64) >> rbits) as u32;
        while b <= bk {
            let off = (b as usize) * 4;
            buf[off..off + 4].copy_from_slice(&(i as u32).to_le_bytes());
            b += 1;
        }
        if i == 0 || e[i].0 != e[i - 1].0 {
            keys += 1;
        }
        pk_put(&mut buf[dirbytes..], at, (e[i].0 as u64) & rmask);
        pk_put(&mut buf[dirbytes..], at + u64::from(rbits), e[i].1);
        at += u64::from(rbits) + u64::from(pbits);
    }
    while b <= par.nbuckets {
        let off = (b as usize) * 4;
        buf[off..off + 4].copy_from_slice(&n.to_le_bytes());
        b += 1;
    }
    buf.truncate(bytes as usize);
    Some((par, buf, keys))
}

fn pk_try(e: &[(i64, u64)], nk: u32, tid: bool) -> Option<(SiftCPackParC, Vec<u8>, u32, u32, u32)> {
    let n = e.len() as u32;
    let mut old = u64::from(cpoint_slots(nk, true)) * 8;
    let mut i = 0usize;
    while i < e.len() {
        let mut j = i + 1;
        while j < e.len() && e[j].0 == e[i].0 {
            j += 1;
        }
        let run = (j - i) as u32;
        if run > 1 {
            old += 8 + (if tid { 2 } else { 4 }) * u64::from(run);
        }
        if run > SIFT_CPOINT_PK_RUN {
            return None;
        }
        i = j;
    }
    let (pbase, pmul) = if tid {
        let mut pb = u64::MAX;
        let mut maxoff = 0u32;
        for &(_, v) in e {
            pb = pb.min(v >> 16);
            maxoff = maxoff.max((v & 0xFFFF) as u32);
        }
        (pb, maxoff + 1)
    } else {
        (0u64, 1u32)
    };
    let mut q = Vec::with_capacity(e.len());
    let mut maxcode = 0u64;
    for &(k, v) in e {
        let code = if tid {
            ((v >> 16) - pbase) * u64::from(pmul) + (v & 0xFFFF)
        } else {
            v
        };
        maxcode = maxcode.max(code);
        q.push((k, code));
    }
    let (par, buf, nkeys) = pk_build(&mut q, maxcode, pbase, pmul, old)?;
    let words = (buf.len() / 4) as u32;
    Some((par, buf, n, nkeys, words))
}

fn row_list(lists: &mut Vec<u8>, slice: &[(i64, u64)]) -> u64 {
    let payload = SIFT_CPOINT_LIST | ((lists.len() / 4) as u64);
    lists.extend_from_slice(&(slice.len() as u32).to_le_bytes());
    for &(_, v) in slice {
        lists.extend_from_slice(&(v as u32).to_le_bytes());
    }
    payload
}

fn delta_list(lists: &mut Vec<u8>, slice: &[(i64, u64)], tid: bool) -> u64 {
    let word = (lists.len() / 4) as u64;
    let mut body = Vec::new();
    let mut prev = 0u64;
    for &(_, v) in slice {
        let code = if tid { cpoint_tid_code(v) } else { v };
        put_varint(&mut body, code.wrapping_sub(prev));
        prev = code;
    }
    lists.extend_from_slice(&(slice.len() as u32).to_le_bytes());
    lists.extend_from_slice(&(body.len() as u32).to_le_bytes());
    lists.extend_from_slice(&body);
    while !lists.len().is_multiple_of(4) {
        lists.push(0);
    }
    if tid {
        (word << 16) | SIFT_CPOINT_TID_LIST
    } else {
        SIFT_CPOINT_LIST | word
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn point_build(
    key: *const i64,
    row: *const u32,
    tid: *const u64,
    n: u32,
    dense: u32,
    exact: bool,
    packed: bool,
    par: *mut SiftCPackParC,
    out: *mut c_void,
    nslots_out: *mut u32,
    nkeys_out: *mut u32,
    words_out: *mut u32,
    nrows_out: *mut u32,
) {
    let is_tid = !tid.is_null();
    let mut e: Vec<(i64, u64)> = Vec::with_capacity(n as usize);
    for i in 0..(n as usize) {
        // SAFETY: `key` and `tid`/`row` have `n` readable elements.
        let k = unsafe { *key.add(i) };
        let v = if is_tid {
            // SAFETY: `tid` has `n` readable elements.
            unsafe { *tid.add(i) }
        } else {
            // SAFETY: `row` has `n` readable elements.
            u64::from(unsafe { *row.add(i) })
        };
        e.push((k, v));
    }
    e.sort_unstable();
    if dense > 0 {
        e.dedup();
    }
    let mut nk = 0u32;
    let mut nr = 0u32;
    let mut i = 0usize;
    while i < e.len() {
        let mut j = i + 1;
        while j < e.len() && e[j].0 == e[i].0 {
            j += 1;
        }
        nk += 1;
        let run = (j - i) as u32;
        nr += if dense > 0 && run > dense { 1 } else { run };
        i = j;
    }
    if !par.is_null() {
        // SAFETY: `par` is valid writable.
        unsafe { *par = SiftCPackParC::default() };
    }
    if packed
        && dense == 0
        && !e.is_empty()
        && let Some((pk_par, pk_buf, ns, nkeys, words)) = pk_try(&e, nk, is_tid)
    {
        if !par.is_null() {
            // SAFETY: `par` is valid writable.
            unsafe { *par = pk_par };
        }
        // SAFETY: `out` is a valid `StringInfo`.
        let _ = unsafe { si_append(out, &pk_buf) };
        // SAFETY: output pointers are valid writable.
        unsafe {
            *nslots_out = ns;
            *nkeys_out = nkeys;
            *words_out = words;
            *nrows_out = e.len() as u32;
        }
        return;
    }

    if dense > 0 {
        let mut fp = Vec::with_capacity(nk as usize);
        let mut idx = 0usize;
        while idx < e.len() {
            let mut j = idx + 1;
            while j < e.len() && e[j].0 == e[idx].0 {
                j += 1;
            }
            fp.push((fmix64(e[idx].0 as u64) & 0xFFFF_FFFF) as u32);
            idx = j;
        }
        fp.sort_unstable();
        if fp.windows(2).any(|w| w[0] == w[1]) {
            // SAFETY: output pointers are valid writable.
            unsafe {
                *nslots_out = 0;
                *nkeys_out = 0;
                *words_out = 0;
                *nrows_out = 0;
            }
            return;
        }
    }

    let nslots = cpoint_slots(nk, exact);
    let mut table = vec![SIFT_CPOINT_EMPTY; nslots as usize];
    let mut lists = Vec::new();
    let mut idx = 0usize;
    while idx < e.len() {
        let mut j = idx + 1;
        while j < e.len() && e[j].0 == e[idx].0 {
            j += 1;
        }
        let h = fmix64(e[idx].0 as u64);
        let mut p = cpoint_pos(h, nslots, exact);
        let run = (j - idx) as u32;
        let payload = if dense > 0 && run > dense {
            SIFT_CPOINT_DENSE
        } else if run > 1 {
            if is_tid || dense > 0 {
                delta_list(&mut lists, &e[idx..j], is_tid)
            } else {
                row_list(&mut lists, &e[idx..j])
            }
        } else {
            e[idx].1
        };
        while table[p as usize] != SIFT_CPOINT_EMPTY {
            p = cpoint_next(p, nslots);
        }
        table[p as usize] = if is_tid {
            ((h & 0xFFFF) << 48) | payload
        } else {
            ((h & 0xFFFF_FFFF) << 32) | payload
        };
        idx = j;
    }

    let words = (lists.len() / 4) as u32;
    let mut out_bytes = Vec::with_capacity((nslots as usize) * 8 + lists.len() + 4);
    for &slot in &table {
        out_bytes.extend_from_slice(&slot.to_le_bytes());
    }
    out_bytes.extend_from_slice(&lists);
    if !words.is_multiple_of(2) {
        out_bytes.extend_from_slice(&[0u8; 4]);
    }
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &out_bytes) };
    // SAFETY: output pointers are valid writable.
    unsafe {
        *nslots_out = nslots;
        *nkeys_out = nk;
        *words_out = words;
        *nrows_out = nr;
    }
}

/// # Safety
/// `key` and `row` must have `n` readable entries; `par`, `out`, and count pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cpoint_build(
    key: *const i64,
    row: *const u32,
    n: u32,
    dense: u32,
    exact: bool,
    packed: bool,
    par: *mut SiftCPackParC,
    out: *mut c_void,
    nslots: *mut u32,
    nkeys: *mut u32,
    words: *mut u32,
    nrows: *mut u32,
) {
    // SAFETY: caller upholds preconditions.
    unsafe {
        point_build(
            key,
            row,
            ptr::null(),
            n,
            dense,
            exact,
            packed,
            par,
            out,
            nslots,
            nkeys,
            words,
            nrows,
        );
    }
}

/// # Safety
/// `key` and `tid` must have `n` readable entries; `par`, `out`, and count pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_cpoint_build_tids(
    key: *const i64,
    tid: *const u64,
    n: u32,
    exact: bool,
    packed: bool,
    par: *mut SiftCPackParC,
    out: *mut c_void,
    nslots: *mut u32,
    nkeys: *mut u32,
    words: *mut u32,
) {
    let mut nrows = 0u32;
    // SAFETY: caller upholds preconditions.
    unsafe {
        point_build(
            key,
            ptr::null(),
            tid,
            n,
            0,
            exact,
            packed,
            par,
            out,
            nslots,
            nkeys,
            words,
            &mut nrows,
        );
    }
}
