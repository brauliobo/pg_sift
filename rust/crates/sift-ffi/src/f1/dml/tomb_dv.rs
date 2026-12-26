//! C-ABI FFI cutover for `src/core/f1/tomb/dv.c` (`sift_dv_*`), backed by `sift-f1-store::tomb`.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_f1_store::tomb::{
    SIFT_DV_BITMAP, SIFT_DV_DATA_MAX, SIFT_DV_SLOT_BYTES, SiftDvDesc as RsDvDesc,
    SiftDvRec as RsDvRec, SiftTomb as RsTomb, dv_count_slots, dv_decode, dv_encode, dv_rekey_slots,
    dv_slots_of,
};

use crate::c_host::sift_host_free;
use crate::f1::dml::common::host_alloc_in;

/// C-ABI `SiftTomb` matching `src/core/f1/tomb/tomb.h` (32 bytes).
pub use sift_abi::ffi::CSiftTomb;

const _: () = assert!(size_of::<CSiftTomb>() == 32);
const _: () = assert!(offset_of!(CSiftTomb, key) == 0);
const _: () = assert!(offset_of!(CSiftTomb, xid) == 8);
const _: () = assert!(offset_of!(CSiftTomb, cid) == 12);
const _: () = assert!(offset_of!(CSiftTomb, succ) == 16);
const _: () = assert!(offset_of!(CSiftTomb, kind) == 24);
const _: () = assert!(offset_of!(CSiftTomb, flags) == 26);
const _: () = assert!(offset_of!(CSiftTomb, seq) == 28);

/// C-ABI `SiftDvDesc` matching `src/core/f1/tomb/dv.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftDvDesc {
    pub part: u32,
    pub row_lo: u32,
    pub count: u32,
    pub span: u32,
}

const _: () = assert!(size_of::<CSiftDvDesc>() == SIFT_DV_SLOT_BYTES);

/// C-ABI `SiftDvRec` matching `src/core/f1/tomb/dv.h` (4072 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDvRec {
    pub generation: u64,
    pub xid: u32,
    pub cid: u32,
    pub desc: CSiftDvDesc,
    pub bitmap: bool,
    pub data: [u8; SIFT_DV_DATA_MAX],
}

const _: () = assert!(size_of::<CSiftDvRec>() == 4072);
const _: () = assert!(offset_of!(CSiftDvRec, desc) == 16);
const _: () = assert!(offset_of!(CSiftDvRec, bitmap) == 32);
const _: () = assert!(offset_of!(CSiftDvRec, data) == 33);

#[inline]
fn to_rs_tomb(c: CSiftTomb) -> RsTomb {
    RsTomb {
        key: c.key,
        xid: c.xid,
        cid: c.cid,
        succ: c.succ,
        kind: c.kind,
        flags: c.flags,
        seq: c.seq,
    }
}

#[inline]
fn from_rs_tomb(r: RsTomb) -> CSiftTomb {
    CSiftTomb {
        key: r.key,
        xid: r.xid,
        cid: r.cid,
        succ: r.succ,
        kind: r.kind,
        flags: r.flags,
        seq: r.seq,
    }
}

#[inline]
fn to_rs_dv_rec(c: &CSiftDvRec) -> RsDvRec {
    let bytes = if c.bitmap {
        (c.desc.span as usize).div_ceil(8)
    } else {
        (c.desc.count as usize).saturating_mul(2)
    }
    .min(SIFT_DV_DATA_MAX);
    RsDvRec {
        generation: c.generation,
        xid: c.xid,
        cid: c.cid,
        desc: RsDvDesc {
            part: c.desc.part,
            row_lo: c.desc.row_lo,
            count: c.desc.count,
            span: c.desc.span,
        },
        bitmap: c.bitmap,
        data: c.data[..bytes].to_vec(),
    }
}

/// Counts `SiftTomb` slots required to encode `n` ascending row positions (`sift_dv_count`).
///
/// # Safety
/// When `n > 0`, `rows` must be valid for `n` readable `u32` elements in ascending order.
pub unsafe extern "C" fn sift_dv_count(rows: *const u32, n: u32) -> u32 {
    if n == 0 || rows.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `rows` points to `n` valid `u32` elements.
    let slice = unsafe { slice::from_raw_parts(rows, n as usize) };
    dv_count_slots(slice) as u32
}

/// Appends encoded `DVEC` + `DVEC_BODY` slots for `rows[0..n]` into `*out` (`sift_dv_encode`).
///
/// # Safety
/// `out`, `nout`, and `cap` must be valid writable pointers; `cxt` must be a valid host
/// `MemoryContext` (or null); when `n > 0`, `rows` must point to `n` ascending `u32` values.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_encode(
    out: *mut *mut CSiftTomb,
    nout: *mut u32,
    cap: *mut u32,
    cxt: *mut HostMemCtx,
    generation: u64,
    part: u32,
    xid: u32,
    cid: u32,
    rows: *const u32,
    n: u32,
) -> u32 {
    if n == 0 || rows.is_null() || out.is_null() || nout.is_null() || cap.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `rows` points to `n` readable `u32` values.
    let row_slice = unsafe { slice::from_raw_parts(rows, n as usize) };
    let Ok(encoded) = dv_encode(generation, part, xid, cid, row_slice) else {
        return 0;
    };
    let added = encoded.len();
    if added == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `out`, `nout`, `cap` are valid writable pointers.
    let cur_n = unsafe { *nout } as usize;
    // SAFETY: caller guarantees `cap` is valid.
    let cur_cap = unsafe { *cap } as usize;
    let need = cur_n + added;
    // SAFETY: caller guarantees `out` is valid.
    let mut buf = unsafe { *out };
    if need > cur_cap {
        let new_cap = cur_cap.saturating_mul(2).max(64).max(need);
        let new_bytes = new_cap * size_of::<CSiftTomb>();
        // SAFETY: `cxt` is a valid host MemoryContext (or null); `host_alloc_in` never longjmps.
        let new_ptr = unsafe { host_alloc_in(cxt, new_bytes, false) }.cast::<CSiftTomb>();
        if new_ptr.is_null() {
            return 0;
        }
        if !buf.is_null() && cur_n > 0 {
            // SAFETY: old `buf` holds `cur_n` initialized `CSiftTomb` elements; `new_ptr` is disjoint.
            unsafe {
                ptr::copy_nonoverlapping(buf, new_ptr, cur_n);
                sift_host_free(buf.cast::<c_void>());
            }
        } else if !buf.is_null() {
            // SAFETY: `buf` was allocated in the host allocator.
            unsafe { sift_host_free(buf.cast::<c_void>()) };
        }
        buf = new_ptr;
        // SAFETY: `out` and `cap` are valid writable pointers.
        unsafe {
            *out = buf;
            *cap = new_cap as u32;
        }
    }
    for (i, tomb) in encoded.into_iter().enumerate() {
        // SAFETY: `buf` has capacity `>= cur_n + added`.
        unsafe { ptr::write(buf.add(cur_n + i), from_rs_tomb(tomb)) };
    }
    // SAFETY: `nout` is a valid writable pointer.
    unsafe { *nout = need as u32 };
    added as u32
}

/// Returns total slot count of the `DVEC` record at `e[0]`, or `0` if invalid (`sift_dv_slots_of`).
///
/// # Safety
/// When `avail > 0`, `e` must point to `avail` readable `CSiftTomb` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_slots_of(e: *const CSiftTomb, avail: u32) -> u32 {
    if avail < 2 || e.is_null() {
        return 0;
    }
    let inspect = (avail as usize).min(2);
    // SAFETY: `avail >= 2` and caller guarantees `e` has at least `avail` readable entries.
    let head = unsafe { slice::from_raw_parts(e, inspect) };
    let pair = [to_rs_tomb(head[0]), to_rs_tomb(head[1])];
    // `dv_slots_of` checks `total <= slots.len()`; compute exact total from descriptor safely.
    if pair[0].kind != sift_f1_store::tomb::SiftTombKind::Dvec as u16
        || pair[1].kind != sift_f1_store::tomb::SiftTombKind::DvecBody as u16
    {
        return 0;
    }
    let desc = RsDvDesc::from_bytes(&pair[1].body_payload());
    let bitmap = (pair[0].flags & SIFT_DV_BITMAP) != 0;
    let bytes = if bitmap {
        u64::from(desc.span).div_ceil(8)
    } else {
        u64::from(desc.count) * 2
    };
    if desc.count == 0 || desc.span == 0 || bytes > SIFT_DV_DATA_MAX as u64 {
        return 0;
    }
    let total = 2 + (bytes as usize).div_ceil(SIFT_DV_SLOT_BYTES);
    if total <= avail as usize {
        // Double-check against `dv_slots_of` over the exact full record slice.
        // SAFETY: `total <= avail` and `e` has `avail` readable entries.
        let full = unsafe { slice::from_raw_parts(e, total) };
        let rs_full: Vec<RsTomb> = full.iter().copied().map(to_rs_tomb).collect();
        dv_slots_of(&rs_full).unwrap_or(0) as u32
    } else {
        0
    }
}

/// Rekeys `n` slots of a `DVEC` record to `(gen, part)` (`sift_dv_rekey_slots`).
///
/// # Safety
/// `slots` must point to `n` writable `CSiftTomb` entries (`n >= 2`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_rekey_slots(
    slots: *mut CSiftTomb,
    n: u32,
    generation: u64,
    part: u32,
) {
    if n < 2 || slots.is_null() {
        return;
    }
    // SAFETY: caller guarantees `slots` points to `n` writable `CSiftTomb` entries.
    let raw = unsafe { slice::from_raw_parts_mut(slots, n as usize) };
    let mut rs: Vec<RsTomb> = raw.iter().copied().map(to_rs_tomb).collect();
    if dv_rekey_slots(&mut rs, generation, part).is_ok() {
        for (dst, src) in raw.iter_mut().zip(rs) {
            *dst = from_rs_tomb(src);
        }
    }
}

/// Returns the number of rows named by the `DVEC` record at `e[0..2]` (`sift_dv_head_rows`).
///
/// # Safety
/// `e` must point to at least 2 readable `CSiftTomb` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_head_rows(e: *const CSiftTomb) -> u32 {
    if e.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `e` has at least 2 readable `CSiftTomb` entries.
    let desc_slot = to_rs_tomb(unsafe { *e.add(1) });
    RsDvDesc::from_bytes(&desc_slot.body_payload()).count
}

/// Decodes a `DVEC` record from `e[0..nslots]` into `*r` (`sift_dv_decode`).
///
/// # Safety
/// `e` must point to `nslots` readable `CSiftTomb` entries; `r` must be a valid writable `CSiftDvRec`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_decode(e: *const CSiftTomb, nslots: u32, r: *mut CSiftDvRec) {
    if nslots < 2 || e.is_null() || r.is_null() {
        return;
    }
    // SAFETY: caller guarantees `e` has `nslots` readable entries.
    let raw = unsafe { slice::from_raw_parts(e, nslots as usize) };
    let rs: Vec<RsTomb> = raw.iter().copied().map(to_rs_tomb).collect();
    // SAFETY: caller guarantees `r` is writable.
    let out = unsafe { &mut *r };
    if let Ok(dec) = dv_decode(&rs) {
        out.generation = dec.generation;
        out.xid = dec.xid;
        out.cid = dec.cid;
        out.desc = CSiftDvDesc {
            part: dec.desc.part,
            row_lo: dec.desc.row_lo,
            count: dec.desc.count,
            span: dec.desc.span,
        };
        out.bitmap = dec.bitmap;
        let copy_len = dec.data.len().min(SIFT_DV_DATA_MAX);
        out.data[..copy_len].copy_from_slice(&dec.data[..copy_len]);
    } else {
        // Fallback matching C `sift_dv_decode` when called on synthetic slots without checked body flags.
        out.generation = rs[0].succ;
        out.xid = rs[0].xid;
        out.cid = rs[0].cid;
        out.bitmap = (rs[0].flags & SIFT_DV_BITMAP) != 0;
        let desc = RsDvDesc::from_bytes(&rs[1].body_payload());
        out.desc = CSiftDvDesc {
            part: desc.part,
            row_lo: desc.row_lo,
            count: desc.count,
            span: desc.span,
        };
        for (idx, s) in rs[2..].iter().enumerate() {
            let off = idx * SIFT_DV_SLOT_BYTES;
            if off + SIFT_DV_SLOT_BYTES <= SIFT_DV_DATA_MAX {
                out.data[off..off + SIFT_DV_SLOT_BYTES].copy_from_slice(&s.body_payload());
            }
        }
    }
}

/// ORs every deleted row bit from `*r` into `bits` (`sift_dv_or_bits`).
///
/// # Safety
/// `r` must be a valid readable `CSiftDvRec`; `bits` must point to enough writable `u64` words
/// to cover `r.desc.row_lo + r.desc.span`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_or_bits(r: *const CSiftDvRec, bits: *mut u64) {
    if r.is_null() || bits.is_null() {
        return;
    }
    // SAFETY: caller guarantees `r` is readable.
    let rec = to_rs_dv_rec(unsafe { &*r });
    let max_row = rec
        .desc
        .row_lo
        .saturating_add(rec.desc.span)
        .saturating_add(1) as usize;
    let nwords = max_row.div_ceil(64).max(1);
    // SAFETY: caller guarantees `bits` covers all row positions in `r`.
    let dst = unsafe { slice::from_raw_parts_mut(bits, nwords) };
    let _ = rec.or_bits(dst);
}

/// Expands all deleted row positions from `*r` into `rows[0..r.desc.count]` (`sift_dv_rows`).
///
/// # Safety
/// `r` must be a valid readable `CSiftDvRec`; `rows` must have capacity for `r.desc.count` `u32`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_rows(r: *const CSiftDvRec, rows: *mut u32) {
    if r.is_null() || rows.is_null() {
        return;
    }
    // SAFETY: caller guarantees `r` is readable.
    let rec = to_rs_dv_rec(unsafe { &*r });
    if let Ok(expanded) = rec.rows() {
        // SAFETY: caller guarantees `rows` has capacity for `r.desc.count` elements.
        let dst = unsafe { slice::from_raw_parts_mut(rows, expanded.len()) };
        dst.copy_from_slice(&expanded);
    }
}
