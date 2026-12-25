//! Safe atomic `ElemGroup` column-delta group folding C-ABI cutover.
//!
//! Replaces `src/table/f2/col_delta/fold_group.c` (`sift_col_delta_fold_apply_group`)
//! using `sift_table_f2::col_delta::{ElemGroup, ElemChildCol, ElemRowWrite, LeafStorage, TypedCell}`,
//! eliminating the `fold_group.c:143` NULL-leaf dereference bug class by construction.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use std::collections::BTreeMap;

use sift_abi::HostMemCtx;
use sift_table_f2::col_delta::{ElemChildCol, ElemGroup, ElemRowWrite, LeafStorage, TypedCell};

use crate::c_host::sift_host_free;
use crate::f1_tbl_dml_ffi::host_alloc_in;

const C_CELL_INT: i32 = 1;
const C_CELL_F8: i32 = 3;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum CellKind {
    Int,
    F8,
    Str,
}

fn empty_leaf(kind: CellKind, len: usize) -> LeafStorage {
    match kind {
        CellKind::Int => LeafStorage::Int {
            vals: vec![0; len],
            nulls: vec![true; len],
            tags: None,
            xpay: None,
        },
        CellKind::F8 => LeafStorage::Float {
            vals: vec![0.0; len],
            nulls: vec![true; len],
            tags: None,
            xpay: None,
        },
        CellKind::Str => LeafStorage::Bytes {
            vals: vec![None; len],
            tags: None,
            xpay: None,
        },
    }
}

/// C-ABI `SiftRowBuf` matching `src/col/f2/rowbuf/rowbuf.h` (272 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftRowBuf {
    pub ncols: i32,
    pub _pad0: i32,
    pub kinds: *mut i32,
    pub n: i32,
    pub max: i32,
    pub _row_ptrs: [*mut c_void; 5], // tid, xmin, cmin, subxid, keys (offsets 24..64)
    pub i: *mut *mut i64,
    pub f: *mut *mut f64,
    pub s: *mut *mut *const u8,
    pub slen: *mut *mut u32,
    pub isnull: *mut *mut bool,
    pub tag: *mut *mut u8,
    pub xpay: *mut *mut *const u8,
    pub xplen: *mut *mut u32,
    pub parent: *mut i16,
    pub ngroups: i16,
    pub _pad1: [u8; 6],
    pub _group_meta: [*mut c_void; 3], // groups, child_off, children (offsets 144..168)
    pub estart: *mut *mut u32,
    pub nelem: *mut u32,
    pub ecap: *mut u32,
    pub _tail_meta: [u8; 24], // dropped_refs + pad + mem_bytes + row_slot_bytes + pad (192..216)
    pub cx: *mut HostMemCtx,
    pub _strs: [u8; 48], // SiftStrArena tail (224..272)
}

const _: () = assert!(size_of::<CSiftRowBuf>() == 272);
const _: () = assert!(offset_of!(CSiftRowBuf, ncols) == 0);
const _: () = assert!(offset_of!(CSiftRowBuf, kinds) == 8);
const _: () = assert!(offset_of!(CSiftRowBuf, n) == 16);
const _: () = assert!(offset_of!(CSiftRowBuf, i) == 64);
const _: () = assert!(offset_of!(CSiftRowBuf, f) == 72);
const _: () = assert!(offset_of!(CSiftRowBuf, s) == 80);
const _: () = assert!(offset_of!(CSiftRowBuf, slen) == 88);
const _: () = assert!(offset_of!(CSiftRowBuf, isnull) == 96);
const _: () = assert!(offset_of!(CSiftRowBuf, tag) == 104);
const _: () = assert!(offset_of!(CSiftRowBuf, xpay) == 112);
const _: () = assert!(offset_of!(CSiftRowBuf, xplen) == 120);
const _: () = assert!(offset_of!(CSiftRowBuf, parent) == 128);
const _: () = assert!(offset_of!(CSiftRowBuf, estart) == 168);
const _: () = assert!(offset_of!(CSiftRowBuf, nelem) == 176);
const _: () = assert!(offset_of!(CSiftRowBuf, ecap) == 184);
const _: () = assert!(offset_of!(CSiftRowBuf, cx) == 216);

/// C-ABI `SiftColDeltaPatch` matching `src/core/f2/col_delta/col_delta.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPatch {
    pub row_ordinal: u16,
    pub attnum: i16,
    pub flags: u8,
    pub tag: u8,
    pub vlen: u16,
    pub val_bits: u64,
}

const _: () = assert!(size_of::<CSiftColDeltaPatch>() == 16);
const _: () = assert!(offset_of!(CSiftColDeltaPatch, val_bits) == 8);

#[inline]
fn c_kind_to_col_kind(k: i32) -> CellKind {
    match k {
        C_CELL_INT => CellKind::Int,
        C_CELL_F8 => CellKind::F8,
        _ => CellKind::Str,
    }
}

fn decode_group_cell(buf: &[u8], pos: &mut usize, kind: CellKind) -> Option<TypedCell> {
    let cflags = *buf.get(*pos)?;
    *pos += 1;
    let isnull = (cflags & 1) != 0;
    let tag = if (cflags & 4) != 0 {
        let t = *buf.get(*pos)?;
        *pos += 1;
        t
    } else {
        0
    };
    if (cflags & 2) != 0 {
        let len_bytes = buf.get(*pos..*pos + 4)?;
        let xlen =
            u32::from_le_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        *pos += 4;
        let xp_slice = buf.get(*pos..*pos + xlen)?;
        *pos += xlen;
        let xpay = Some(xp_slice.to_vec().into_boxed_slice());
        return Some(if isnull {
            TypedCell::Null { tag, xpay }
        } else {
            match kind {
                CellKind::Int => TypedCell::Int { val: 0, tag, xpay },
                CellKind::F8 => TypedCell::Float {
                    val: 0.0,
                    tag,
                    xpay,
                },
                CellKind::Str => TypedCell::Bytes {
                    val: Box::<[u8]>::default(),
                    tag,
                    xpay,
                },
            }
        });
    }
    if isnull {
        return Some(TypedCell::Null { tag, xpay: None });
    }
    match kind {
        CellKind::Int => {
            let b = buf.get(*pos..*pos + 8)?;
            *pos += 8;
            let val = i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            Some(TypedCell::Int {
                val,
                tag,
                xpay: None,
            })
        }
        CellKind::F8 => {
            let b = buf.get(*pos..*pos + 8)?;
            *pos += 8;
            let val = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            Some(TypedCell::Float {
                val,
                tag,
                xpay: None,
            })
        }
        CellKind::Str => {
            let lb = buf.get(*pos..*pos + 4)?;
            let slen = u32::from_le_bytes([lb[0], lb[1], lb[2], lb[3]]) as usize;
            *pos += 4;
            let s = buf.get(*pos..*pos + slen)?;
            *pos += slen;
            Some(TypedCell::Bytes {
                val: s.to_vec().into_boxed_slice(),
                tag,
                xpay: None,
            })
        }
    }
}

struct DecodedGroupPatch {
    non_elem: Vec<(u16, TypedCell)>,
    elem_groups: BTreeMap<usize, (u32, Vec<ElemRowWrite>)>,
}

/// Decodes a `SIFT_CDCOL_GROUP_REPLACE` payload into non-element leaf writes and
/// per-parent-column atomic element-group writes.
///
/// # Safety
/// `rb` must point to a valid `CSiftRowBuf`; `payload` is a valid byte slice.
unsafe fn decode_group_payload(rb: &CSiftRowBuf, payload: &[u8]) -> DecodedGroupPatch {
    let mut out = DecodedGroupPatch {
        non_elem: Vec::new(),
        elem_groups: BTreeMap::new(),
    };
    if payload.len() < 2 || rb.ncols <= 0 || rb.kinds.is_null() {
        return out;
    }
    let ncols = rb.ncols as usize;
    let nleaves = u16::from_le_bytes([payload[0], payload[1]]);
    let mut pos = 2usize;

    for _ in 0..nleaves {
        let Some(hdr) = payload.get(pos..pos + 8) else {
            break;
        };
        let leaf_idx = u16::from_le_bytes([hdr[0], hdr[1]]);
        let kind = c_kind_to_col_kind(i32::from(hdr[2]));
        let is_elem = hdr[3] != 0;
        let count = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        pos += 8;

        let leaf_valid = (leaf_idx as usize) < ncols;
        let pcol_opt = if is_elem && leaf_valid {
            // SAFETY: `rb` is valid and `leaf_idx < ncols`.
            unsafe { elem_parent_of(rb, leaf_idx as usize) }
        } else {
            None
        };

        if is_elem && count == 0 {
            if let Some(pcol) = pcol_opt {
                out.elem_groups
                    .entry(pcol)
                    .and_modify(|(c, _)| *c = 0)
                    .or_insert_with(|| (0, Vec::new()));
            }
            continue;
        }
        for j in 0..count {
            let Some(cell) = decode_group_cell(payload, &mut pos, kind) else {
                return out;
            };
            if !leaf_valid {
                continue;
            }
            if is_elem {
                if let Some(pcol) = pcol_opt {
                    let entry = out
                        .elem_groups
                        .entry(pcol)
                        .or_insert_with(|| (count, Vec::new()));
                    entry.0 = count;
                    entry.1.push(ElemRowWrite {
                        leaf_idx,
                        elem_idx: j,
                        cell,
                    });
                }
            } else if j == 0 {
                out.non_elem.push((leaf_idx, cell));
            }
        }
    }
    out
}

/// # Safety
/// `rb` must be valid and `leaf_idx < rb.ncols as usize`.
#[inline]
unsafe fn elem_parent_of(rb: &CSiftRowBuf, leaf_idx: usize) -> Option<usize> {
    if rb.parent.is_null() || rb.estart.is_null() {
        return None;
    }
    // SAFETY: `rb.parent` has `rb.ncols` entries.
    let pcol = unsafe { *rb.parent.add(leaf_idx) };
    if pcol < 0 || (pcol as i32) >= rb.ncols {
        return None;
    }
    let pu = pcol as usize;
    // SAFETY: `rb.estart` has `rb.ncols` pointers.
    if unsafe { (*rb.estart.add(pu)).is_null() } {
        return None;
    }
    Some(pu)
}

/// Copies a byte slice into `cx` with a trailing NUL byte (at least 1 byte allocated).
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
unsafe fn copy_bytes_in_cx(cx: *mut HostMemCtx, src: &[u8], nul_terminate: bool) -> *const u8 {
    let alloc_len = if nul_terminate {
        src.len() + 1
    } else {
        src.len().max(1)
    };
    // SAFETY: `host_alloc_in` wraps host allocation in `SIFT_HOST_TRY`.
    let dst = unsafe { host_alloc_in(cx, alloc_len, false) }.cast::<u8>();
    if dst.is_null() {
        return ptr::null();
    }
    if !src.is_empty() {
        // SAFETY: `dst` has at least `src.len()` writable bytes.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
    }
    if nul_terminate {
        // SAFETY: `dst` has `src.len() + 1` bytes when `nul_terminate` is true.
        unsafe { *dst.add(src.len()) = 0 };
    }
    dst
}

/// # Safety
/// `cols` must be null or hold at least `c + 1` pointers; non-null `cols[c]` must hold `total` values.
unsafe fn read_scalar_col<T: Copy + Default>(cols: *mut *mut T, c: usize, total: usize) -> Vec<T> {
    if !cols.is_null() {
        // SAFETY: caller guarantees `cols` has at least `c + 1` entries.
        let p = unsafe { *cols.add(c) };
        if !p.is_null() {
            // SAFETY: non-null `p` holds `total` readable values.
            return unsafe { slice::from_raw_parts(p, total) }.to_vec();
        }
    }
    vec![T::default(); total]
}

/// # Safety
/// `cols` must be null or hold at least `c + 1` writable pointers; `cx` is a valid host MemoryContext.
unsafe fn ensure_elem_buf<T>(
    cx: *mut HostMemCtx,
    slot: *mut *mut T,
    old_cap: usize,
    new_cap: usize,
) -> *mut T {
    // SAFETY: caller guarantees `slot` is a valid column pointer slot.
    let old = unsafe { *slot };
    if !old.is_null() && new_cap <= old_cap {
        return old;
    }
    // SAFETY: allocates `new_cap` zeroed `T` elements in `cx`.
    let dst = unsafe { host_alloc_in(cx, new_cap * size_of::<T>(), true) }.cast::<T>();
    if dst.is_null() {
        return ptr::null_mut();
    }
    if !old.is_null() {
        // SAFETY: `old` was allocated in `cx` by rowbuf/fold.
        unsafe { sift_host_free(old.cast::<c_void>()) };
    }
    // SAFETY: caller guarantees `slot` is writable.
    unsafe { *slot = dst };
    dst
}

/// Writes scalar slice `vals` into column `c` of `cols`, reusing the buffer when capacity suffices.
///
/// # Safety
/// `cx` must be valid, `cols` null or valid for `c + 1` entries, and `new_cap >= vals.len()`.
unsafe fn write_scalar_col<T: Copy>(
    cx: *mut HostMemCtx,
    cols: *mut *mut T,
    c: usize,
    vals: &[T],
    old_cap: usize,
    new_cap: usize,
) {
    if cols.is_null() {
        return;
    }
    // SAFETY: caller guarantees `c < ncols`.
    let slot = unsafe { cols.add(c) };
    // SAFETY: `slot` is valid.
    let had = unsafe { !(*slot).is_null() };
    if vals.is_empty() && !had {
        return;
    }
    // SAFETY: allocates or reuses buffer of `new_cap` elements in `cx`.
    let dst = unsafe { ensure_elem_buf(cx, slot, old_cap, new_cap) };
    if dst.is_null() {
        return;
    }
    if !vals.is_empty() {
        // SAFETY: `vals.len() <= new_cap`.
        unsafe { ptr::copy_nonoverlapping(vals.as_ptr(), dst, vals.len()) };
    }
}

/// # Safety
/// `cols` must be null or hold `leaf + 1` pointers; non-null `cols[leaf]` must hold `r + 1` elements.
unsafe fn write_scalar_cell<T: Copy>(cols: *mut *mut T, leaf: usize, r: usize, val: T) {
    if !cols.is_null() {
        // SAFETY: `leaf < ncols`.
        let p = unsafe { *cols.add(leaf) };
        if !p.is_null() {
            // SAFETY: `r < nrows`.
            unsafe { *p.add(r) = val };
        }
    }
}

/// Safely snapshots an existing child leaf column `c` (`0..total`) from `CSiftRowBuf` into
/// an owned, invariant-checked [`LeafStorage`]. NULL C backing arrays are safely promoted to
/// all-NULL vectors instead of dereferenced.
///
/// # Safety
/// `rb` must be valid and `c < rb.ncols as usize`; non-null per-column arrays must have at
/// least `total` readable entries.
unsafe fn read_child_leaf(rb: &CSiftRowBuf, c: usize, total: usize) -> LeafStorage {
    // SAFETY: `rb.kinds` has `rb.ncols` entries.
    let kind = c_kind_to_col_kind(unsafe { *rb.kinds.add(c) });
    if total == 0 || rb.isnull.is_null() {
        return empty_leaf(kind, total);
    }
    // SAFETY: `rb.isnull` has `rb.ncols` pointers.
    let isnull_p = unsafe { *rb.isnull.add(c) };
    if isnull_p.is_null() {
        return empty_leaf(kind, total);
    }
    // SAFETY: non-null `isnull_p` has `total` readable `bool`s.
    let nulls = unsafe { slice::from_raw_parts(isnull_p, total) }.to_vec();

    let tags = if !rb.tag.is_null() {
        // SAFETY: `rb.tag` has `rb.ncols` pointers.
        let tp = unsafe { *rb.tag.add(c) };
        if !tp.is_null() {
            // SAFETY: non-null `tp` has `total` readable bytes.
            Some(unsafe { slice::from_raw_parts(tp, total) }.to_vec())
        } else {
            None
        }
    } else {
        None
    };

    let xpay = if !rb.xpay.is_null() && !rb.xplen.is_null() {
        // SAFETY: `rb.xpay` has `rb.ncols` pointers.
        let xp_arr = unsafe { *rb.xpay.add(c) };
        // SAFETY: `rb.xplen` has `rb.ncols` pointers.
        let xl_arr = unsafe { *rb.xplen.add(c) };
        if !xp_arr.is_null() && !xl_arr.is_null() {
            let mut v = Vec::with_capacity(total);
            for k in 0..total {
                // SAFETY: `xp_arr` and `xl_arr` have `total` entries.
                let p = unsafe { *xp_arr.add(k) };
                // SAFETY: `xl_arr` has `total` entries.
                let l = unsafe { *xl_arr.add(k) } as usize;
                if p.is_null() {
                    v.push(None);
                } else {
                    // SAFETY: non-null `p` is valid for `l` readable bytes.
                    let b = unsafe { slice::from_raw_parts(p, l) };
                    v.push(Some(b.to_vec().into_boxed_slice()));
                }
            }
            Some(v)
        } else {
            None
        }
    } else {
        None
    };

    match kind {
        CellKind::Int => {
            // SAFETY: `rb.i` has `rb.ncols` entries and non-null `rb.i[c]` has `total` values.
            let vals = unsafe { read_scalar_col(rb.i, c, total) };
            LeafStorage::Int {
                vals,
                nulls,
                tags,
                xpay,
            }
        }
        CellKind::F8 => {
            // SAFETY: `rb.f` has `rb.ncols` entries and non-null `rb.f[c]` has `total` values.
            let vals = unsafe { read_scalar_col(rb.f, c, total) };
            LeafStorage::Float {
                vals,
                nulls,
                tags,
                xpay,
            }
        }
        CellKind::Str => {
            let mut vals: Vec<Option<Box<[u8]>>> = Vec::with_capacity(total);
            let sp = if !rb.s.is_null() {
                // SAFETY: `rb.s` has `rb.ncols` pointers.
                unsafe { *rb.s.add(c) }
            } else {
                ptr::null_mut()
            };
            let lp = if !rb.slen.is_null() {
                // SAFETY: `rb.slen` has `rb.ncols` pointers.
                unsafe { *rb.slen.add(c) }
            } else {
                ptr::null_mut()
            };
            for (k, &is_null) in nulls.iter().enumerate() {
                if is_null || sp.is_null() || lp.is_null() {
                    vals.push(None);
                } else {
                    // SAFETY: `sp` and `lp` have `total` entries.
                    let ptr_k = unsafe { *sp.add(k) };
                    // SAFETY: `lp` has `total` entries.
                    let len_k = unsafe { *lp.add(k) } as usize;
                    if ptr_k.is_null() {
                        vals.push(Some(Box::<[u8]>::default()));
                    } else {
                        // SAFETY: non-null `ptr_k` is valid for `len_k` bytes.
                        let bytes = unsafe { slice::from_raw_parts(ptr_k, len_k) };
                        vals.push(Some(bytes.to_vec().into_boxed_slice()));
                    }
                }
            }
            LeafStorage::Bytes { vals, tags, xpay }
        }
    }
}

/// Ensures `rb.xpay` / `rb.xplen` top-level pointer arrays exist in `rb.cx`.
///
/// # Safety
/// `rb` must be a valid writable `CSiftRowBuf`.
unsafe fn ensure_xpay_root(rb: &mut CSiftRowBuf) -> bool {
    if !rb.xpay.is_null() && !rb.xplen.is_null() {
        return true;
    }
    let ncols = rb.ncols.max(1) as usize;
    // SAFETY: allocates zeroed pointer tables in `rb.cx`.
    let xp = unsafe { host_alloc_in(rb.cx, ncols * size_of::<*mut *const u8>(), true) }
        .cast::<*mut *const u8>();
    // SAFETY: allocates zeroed pointer tables in `rb.cx`.
    let xl =
        unsafe { host_alloc_in(rb.cx, ncols * size_of::<*mut u32>(), true) }.cast::<*mut u32>();
    if xp.is_null() || xl.is_null() {
        return false;
    }
    rb.xpay = xp;
    rb.xplen = xl;
    true
}

/// Writes an element-level byte-slice column (`rb.s`/`rb.slen` or `rb.xpay`/`rb.xplen`),
/// reusing existing pointers for unchanged elements via `reuse_old_idx`.
///
/// # Safety
/// `cx`, `ptr_col`, and `len_col` must be valid pointers for column `c`, and `old_total <= old_cap`.
#[allow(clippy::too_many_arguments)]
unsafe fn write_bytes_col(
    cx: *mut HostMemCtx,
    ptr_col: *mut *mut *const u8,
    len_col: *mut *mut u32,
    old_total: usize,
    old_cap: usize,
    new_cap: usize,
    total: usize,
    vals_opt: Option<&[Option<Box<[u8]>>]>,
    reuse_old_idx: &impl Fn(usize) -> Option<usize>,
) {
    // SAFETY: caller guarantees `ptr_col` and `len_col` point to valid column slots.
    let old_ptrs: Vec<*const u8> = unsafe {
        let sp = *ptr_col;
        if !sp.is_null() && old_total > 0 {
            slice::from_raw_parts(sp, old_total).to_vec()
        } else {
            Vec::new()
        }
    };
    // SAFETY: caller guarantees `cx`, `ptr_col`, and `len_col` are valid.
    let dst_p = unsafe { ensure_elem_buf(cx, ptr_col, old_cap, new_cap) };
    // SAFETY: caller guarantees `cx`, `ptr_col`, and `len_col` are valid.
    let dst_l = unsafe { ensure_elem_buf(cx, len_col, old_cap, new_cap) };
    if dst_p.is_null() || dst_l.is_null() {
        return;
    }
    if let Some(vals) = vals_opt {
        for (k, slot) in vals.iter().enumerate() {
            if let Some(bytes) = slot {
                let cp = if let Some(ok) = reuse_old_idx(k)
                    && ok < old_ptrs.len()
                {
                    old_ptrs[ok]
                } else {
                    // SAFETY: copies updated row's bytes into `cx`.
                    unsafe { copy_bytes_in_cx(cx, bytes, false) }
                };
                // SAFETY: `k < total <= new_cap`.
                unsafe {
                    *dst_p.add(k) = cp;
                    *dst_l.add(k) = bytes.len() as u32;
                }
            } else {
                // SAFETY: `k < total <= new_cap`.
                unsafe {
                    *dst_p.add(k) = ptr::null();
                    *dst_l.add(k) = 0;
                }
            }
        }
    } else if total > 0 {
        // SAFETY: zeroes `total` slots when vector is absent.
        unsafe {
            ptr::write_bytes(dst_p, 0, total);
            ptr::write_bytes(dst_l, 0, total);
        }
    }
}

/// Materializes an updated [`LeafStorage`] back into `CSiftRowBuf` child column `c`.
///
/// # Safety
/// `rb` must be a valid writable `CSiftRowBuf` and `c < rb.ncols as usize`.
unsafe fn write_child_leaf(
    rb: &mut CSiftRowBuf,
    c: usize,
    leaf: &LeafStorage,
    old_total: usize,
    old_start: usize,
    old_cnt: usize,
    new_cnt: usize,
) {
    let total = leaf.len();
    let old_cap = if !rb.ecap.is_null() {
        // SAFETY: `c < rb.ncols`.
        unsafe { *rb.ecap.add(c) as usize }
    } else {
        0
    };
    let new_cap = if total <= old_cap && old_cap > 0 {
        old_cap
    } else {
        old_cap.max(8).next_power_of_two().max(total.max(1))
    };

    let had_isnull = !rb.isnull.is_null() && {
        // SAFETY: `c < rb.ncols`.
        unsafe { !(*rb.isnull.add(c)).is_null() }
    };
    if !rb.isnull.is_null() && (total > 0 || had_isnull) {
        // SAFETY: `c < rb.ncols`.
        let dst = unsafe { ensure_elem_buf(rb.cx, rb.isnull.add(c), old_cap, new_cap) };
        if !dst.is_null() {
            match leaf {
                LeafStorage::Int { nulls, .. } | LeafStorage::Float { nulls, .. } => {
                    for (k, &v) in nulls.iter().enumerate() {
                        // SAFETY: `k < total <= new_cap`.
                        unsafe { *dst.add(k) = v };
                    }
                }
                LeafStorage::Bytes { vals, .. } => {
                    for (k, v) in vals.iter().enumerate() {
                        // SAFETY: `k < total <= new_cap`.
                        unsafe { *dst.add(k) = v.is_none() };
                    }
                }
            }
        }
    }

    let (tags_opt, xpay_opt) = match leaf {
        LeafStorage::Int { tags, xpay, .. }
        | LeafStorage::Float { tags, xpay, .. }
        | LeafStorage::Bytes { tags, xpay, .. } => (tags.as_ref(), xpay.as_ref()),
    };

    let had_tag = !rb.tag.is_null() && {
        // SAFETY: `c < rb.ncols`.
        unsafe { !(*rb.tag.add(c)).is_null() }
    };
    if !rb.tag.is_null() && (total > 0 || tags_opt.is_some() || had_tag) {
        // SAFETY: `c < rb.ncols`.
        let dst = unsafe { ensure_elem_buf(rb.cx, rb.tag.add(c), old_cap, new_cap) };
        if !dst.is_null() {
            if let Some(t) = tags_opt {
                // SAFETY: `t.len() == total <= new_cap`.
                unsafe { ptr::copy_nonoverlapping(t.as_ptr(), dst, t.len()) };
            } else if total > 0 {
                // SAFETY: zeroes `total` tag bytes when tag vector absent.
                unsafe { ptr::write_bytes(dst, 0, total) };
            }
        }
    }

    let reuse_old_idx = |k: usize| -> Option<usize> {
        if k < old_start {
            Some(k)
        } else if k >= old_start + new_cnt {
            Some(k - new_cnt + old_cnt)
        } else {
            None
        }
    };

    match leaf {
        LeafStorage::Int { vals, .. } => {
            // SAFETY: `c < rb.ncols` and `rb.cx` is valid.
            unsafe { write_scalar_col(rb.cx, rb.i, c, vals, old_cap, new_cap) };
        }
        LeafStorage::Float { vals, .. } => {
            // SAFETY: `c < rb.ncols` and `rb.cx` is valid.
            unsafe { write_scalar_col(rb.cx, rb.f, c, vals, old_cap, new_cap) };
        }
        LeafStorage::Bytes { vals, .. } => {
            let had_s = !rb.s.is_null() && {
                // SAFETY: `c < rb.ncols`.
                unsafe { !(*rb.s.add(c)).is_null() }
            };
            if !rb.s.is_null() && !rb.slen.is_null() && (total > 0 || had_s) {
                // SAFETY: `c < rb.ncols` and `rb.cx` is valid.
                unsafe {
                    write_bytes_col(
                        rb.cx,
                        rb.s.add(c),
                        rb.slen.add(c),
                        old_total,
                        old_cap,
                        new_cap,
                        total,
                        Some(vals),
                        &reuse_old_idx,
                    );
                }
            }
        }
    }

    let had_xpay = !rb.xpay.is_null() && {
        // SAFETY: `c < rb.ncols`.
        unsafe { !(*rb.xpay.add(c)).is_null() }
    };
    if xpay_opt.is_some() || had_xpay {
        // SAFETY: ensures `rb.xpay` / `rb.xplen` root arrays exist.
        if unsafe { ensure_xpay_root(rb) } {
            // SAFETY: `c < rb.ncols`, `rb.cx`, `rb.xpay`, and `rb.xplen` are valid.
            unsafe {
                write_bytes_col(
                    rb.cx,
                    rb.xpay.add(c),
                    rb.xplen.add(c),
                    old_total,
                    old_cap,
                    new_cap,
                    total,
                    xpay_opt.map(Vec::as_slice),
                    &reuse_old_idx,
                );
            }
        }
    }

    if !rb.nelem.is_null() {
        // SAFETY: `c < rb.ncols`.
        unsafe { *rb.nelem.add(c) = total as u32 };
    }
    if !rb.ecap.is_null() {
        // SAFETY: `c < rb.ncols`.
        unsafe { *rb.ecap.add(c) = new_cap as u32 };
    }
}

/// Applies one non-element leaf update to row `r` of `CSiftRowBuf`.
///
/// # Safety
/// `rb` must be a valid writable `CSiftRowBuf`, `leaf < rb.ncols as usize`, and `r < rb.n as usize`.
unsafe fn apply_non_elem_cell(rb: &mut CSiftRowBuf, leaf: usize, r: usize, cell: &TypedCell) {
    let nrows = rb.n.max(1) as usize;
    // SAFETY: `rb.kinds` has `rb.ncols` entries.
    let kind = c_kind_to_col_kind(unsafe { *rb.kinds.add(leaf) });

    if !rb.tag.is_null() {
        // SAFETY: `rb.tag` has `rb.ncols` entries.
        let tp = unsafe { *rb.tag.add(leaf) };
        if !tp.is_null() {
            // SAFETY: `r < rb.n`.
            unsafe { *tp.add(r) = cell.tag() };
        }
    }
    if !rb.isnull.is_null() {
        // SAFETY: `rb.isnull` has `rb.ncols` entries.
        let np = unsafe { *rb.isnull.add(leaf) };
        if !np.is_null() {
            // SAFETY: `r < rb.n`.
            unsafe { *np.add(r) = cell.is_null() };
        }
    }
    match kind {
        CellKind::Int => {
            let v = match cell {
                TypedCell::Int { val, .. } => *val,
                _ => 0,
            };
            // SAFETY: `leaf < rb.ncols` and `r < rb.n`.
            unsafe { write_scalar_cell(rb.i, leaf, r, v) };
        }
        CellKind::F8 => {
            let v = match cell {
                TypedCell::Float { val, .. } => *val,
                _ => 0.0,
            };
            // SAFETY: `leaf < rb.ncols` and `r < rb.n`.
            unsafe { write_scalar_cell(rb.f, leaf, r, v) };
        }
        CellKind::Str => {
            if !rb.s.is_null() && !rb.slen.is_null() {
                // SAFETY: `rb.s` and `rb.slen` have `rb.ncols` entries.
                let sp = unsafe { *rb.s.add(leaf) };
                // SAFETY: `rb.slen` has `rb.ncols` entries.
                let lp = unsafe { *rb.slen.add(leaf) };
                if !sp.is_null() && !lp.is_null() {
                    match cell {
                        TypedCell::Bytes { val, .. } => {
                            // SAFETY: copies string with trailing NUL into `rb.cx`.
                            let cp = unsafe { copy_bytes_in_cx(rb.cx, val, true) };
                            // SAFETY: `r < rb.n`.
                            unsafe {
                                *sp.add(r) = cp;
                                *lp.add(r) = val.len() as u32;
                            }
                        }
                        _ => {
                            // SAFETY: `r < rb.n`.
                            unsafe {
                                *sp.add(r) = ptr::null();
                                *lp.add(r) = 0;
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(xp) = cell.xpay() {
        // SAFETY: ensures `rb.xpay` / `rb.xplen` exist.
        if unsafe { ensure_xpay_root(rb) } {
            // SAFETY: `leaf < rb.ncols`.
            if unsafe { (*rb.xpay.add(leaf)).is_null() } {
                // SAFETY: allocates per-row xpay arrays in `rb.cx`.
                let xp_col = unsafe { host_alloc_in(rb.cx, nrows * size_of::<*const u8>(), true) }
                    .cast::<*const u8>();
                // SAFETY: allocates per-row xplen arrays in `rb.cx`.
                let xl_col =
                    unsafe { host_alloc_in(rb.cx, nrows * size_of::<u32>(), true) }.cast::<u32>();
                if !xp_col.is_null() && !xl_col.is_null() {
                    // SAFETY: `leaf < rb.ncols`.
                    unsafe {
                        *rb.xpay.add(leaf) = xp_col;
                        *rb.xplen.add(leaf) = xl_col;
                    }
                }
            }
            // SAFETY: `leaf < rb.ncols`.
            let xp_col = unsafe { *rb.xpay.add(leaf) };
            // SAFETY: `leaf < rb.ncols`.
            let xl_col = unsafe { *rb.xplen.add(leaf) };
            if !xp_col.is_null() && !xl_col.is_null() {
                // SAFETY: copies xpay bytes into `rb.cx`.
                let cp = unsafe { copy_bytes_in_cx(rb.cx, xp, false) };
                // SAFETY: `r < rb.n`.
                unsafe {
                    *xp_col.add(r) = cp;
                    *xl_col.add(r) = xp.len() as u32;
                }
            }
        }
    } else if !rb.xpay.is_null() && !rb.xplen.is_null() {
        // SAFETY: `leaf < rb.ncols`.
        let xp_col = unsafe { *rb.xpay.add(leaf) };
        // SAFETY: `leaf < rb.ncols`.
        let xl_col = unsafe { *rb.xplen.add(leaf) };
        if !xp_col.is_null() && !xl_col.is_null() {
            // SAFETY: `r < rb.n`.
            unsafe {
                *xp_col.add(r) = ptr::null();
                *xl_col.add(r) = 0;
            }
        }
    }
}

/// Applies a whole-leaf shredded group replacement column-delta patch into `rb`
/// (`sift_col_delta_fold_apply_group`), using safe atomic `sift_table_f2::col_delta::ElemGroup`.
///
/// # Safety
/// `rb` must be a valid writable `CSiftRowBuf`; `p` must be a valid readable `CSiftColDeltaPatch`
/// whose `val_bits` points to `p.vlen` readable bytes when `p.vlen > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_fold_apply_group(
    rb: *mut CSiftRowBuf,
    p: *const CSiftColDeltaPatch,
) {
    if rb.is_null() || p.is_null() {
        return;
    }
    // SAFETY: caller guarantees `rb` and `p` are valid.
    let rb_ref = unsafe { &mut *rb };
    // SAFETY: caller guarantees `p` is valid.
    let patch = unsafe { &*p };
    if rb_ref.n <= 0 || rb_ref.ncols <= 0 || (patch.row_ordinal as i32) >= rb_ref.n {
        return;
    }
    let payload_ptr = patch.val_bits as *const u8;
    if payload_ptr.is_null() || patch.vlen == 0 {
        return;
    }
    // SAFETY: `payload_ptr` is valid for `patch.vlen` readable bytes.
    let payload = unsafe { slice::from_raw_parts(payload_ptr, usize::from(patch.vlen)) };
    // SAFETY: `rb_ref` is valid.
    let decoded = unsafe { decode_group_payload(rb_ref, payload) };
    let row = usize::from(patch.row_ordinal);
    let nrows = rb_ref.n as usize;
    let ncols = rb_ref.ncols as usize;

    // Apply every touched element group atomically via `sift-table-f2::col_delta::ElemGroup`.
    for (pcol, (new_cnt, writes)) in decoded.elem_groups {
        if rb_ref.estart.is_null() || rb_ref.parent.is_null() {
            continue;
        }
        // SAFETY: `pcol < ncols` verified during decode.
        let es_ptr = unsafe { *rb_ref.estart.add(pcol) };
        if es_ptr.is_null() {
            continue;
        }
        // SAFETY: `es_ptr` holds `nrows + 1` offsets.
        let estart = unsafe { slice::from_raw_parts(es_ptr, nrows + 1) }.to_vec();
        let old_total = *estart.last().unwrap_or(&0) as usize;
        let old_start = estart[row] as usize;
        let old_cnt = (estart[row + 1] - estart[row]) as usize;

        let mut children = Vec::new();
        for c in 0..ncols {
            // SAFETY: `rb_ref.parent` has `ncols` entries.
            if unsafe { *rb_ref.parent.add(c) } == pcol as i16 {
                // SAFETY: `read_child_leaf` safely handles NULL backing pointers.
                let storage = unsafe { read_child_leaf(rb_ref, c, old_total) };
                children.push(ElemChildCol {
                    leaf_idx: c as u16,
                    storage,
                });
            }
        }
        let Ok(mut group) = ElemGroup::from_parts(pcol, estart, children) else {
            continue;
        };
        if group.replace_row_elems(row, new_cnt, &writes).is_err() {
            continue;
        }
        // Materialize updated `estart`, `nelem[pcol]`, and every sibling child back into `rb`.
        // SAFETY: `es_ptr` has `nrows + 1` writable `u32` slots.
        unsafe {
            ptr::copy_nonoverlapping(group.estart.as_ptr(), es_ptr, nrows + 1);
        }
        if !rb_ref.nelem.is_null() {
            // SAFETY: `pcol < ncols`.
            unsafe { *rb_ref.nelem.add(pcol) = group.total_elems() as u32 };
        }
        for child in &group.children {
            // SAFETY: `child.leaf_idx < ncols`.
            unsafe {
                write_child_leaf(
                    rb_ref,
                    usize::from(child.leaf_idx),
                    &child.storage,
                    old_total,
                    old_start,
                    old_cnt,
                    new_cnt as usize,
                );
            }
        }
    }

    // Apply any non-element leaves carried by the same group patch.
    for (leaf_idx, cell) in &decoded.non_elem {
        // SAFETY: `leaf_idx < ncols` and `row < nrows`.
        unsafe { apply_non_elem_cell(rb_ref, usize::from(*leaf_idx), row, cell) };
    }
}
