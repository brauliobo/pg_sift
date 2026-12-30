use crate::types::CSiftRowBuf;
use core::ffi::c_char;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_core::sys::root::host_alloc_in;
use sift_table_f2::col_delta::{ElemChildCol, ElemGroup, ElemRowWrite, LeafStorage, TypedCell};
use std::collections::BTreeMap;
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
fn decode_group_payload(rb: &CSiftRowBuf, payload: &[u8]) -> DecodedGroupPatch {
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
            elem_parent_of(rb, leaf_idx as usize)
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
#[inline]
fn elem_parent_of(rb: &CSiftRowBuf, leaf_idx: usize) -> Option<usize> {
    unsafe {
        if rb.parent.is_null() || rb.estart.is_null() {
            return None;
        }
        let pcol = *rb.parent.add(leaf_idx);
        if pcol < 0 || (pcol as i32) >= rb.ncols {
            return None;
        }
        let pu = pcol as usize;
        if (*rb.estart.add(pu)).is_null() {
            return None;
        }
        Some(pu)
    }
}
unsafe fn copy_bytes_in_cx(cx: *mut HostMemCtx, src: &[u8], nul_terminate: bool) -> *const c_char {
    unsafe {
        let alloc_len = if nul_terminate {
            src.len() + 1
        } else {
            src.len().max(1)
        };
        let dst = host_alloc_in(cx, alloc_len, 8, false).cast::<u8>();
        if dst.is_null() {
            return ptr::null();
        }
        sift_pg_base::guard::write_slice(dst, src.as_ref());
        if nul_terminate {
            *dst.add(src.len()) = 0;
        }
        dst.cast()
    }
}
unsafe fn read_scalar_col<T: Copy + Default>(cols: *mut *mut T, c: usize, total: usize) -> Vec<T> {
    unsafe {
        if !cols.is_null() {
            let p = *cols.add(c);
            if !p.is_null() {
                return sift_pg_base::guard::opt_slice(p, total).to_vec();
            }
        }
        vec![T::default(); total]
    }
}
unsafe fn ensure_elem_buf<T>(
    cx: *mut HostMemCtx,
    slot: *mut *mut T,
    old_cap: usize,
    new_cap: usize,
) -> *mut T {
    unsafe {
        let old = *slot;
        if !old.is_null() && new_cap <= old_cap {
            return old;
        }
        let dst = host_alloc_in(cx, new_cap * size_of::<T>(), 8, true).cast::<T>();
        if dst.is_null() {
            return ptr::null_mut();
        }
        sift_pg_base::guard::free_opt(old);
        *slot = dst;
        dst
    }
}
unsafe fn write_scalar_col<T: Copy>(
    cx: *mut HostMemCtx,
    cols: *mut *mut T,
    c: usize,
    vals: &[T],
    old_cap: usize,
    new_cap: usize,
) {
    unsafe {
        if cols.is_null() {
            return;
        }
        let slot = cols.add(c);
        let had = !(*slot).is_null();
        if vals.is_empty() && !had {
            return;
        }
        let dst = ensure_elem_buf(cx, slot, old_cap, new_cap);
        if dst.is_null() {
            return;
        }
        sift_pg_base::guard::write_slice(dst, vals.as_ref());
    }
}
unsafe fn write_scalar_cell<T: Copy>(cols: *mut *mut T, leaf: usize, r: usize, val: T) {
    unsafe {
        if !cols.is_null() {
            let p = *cols.add(leaf);
            if !p.is_null() {
                *p.add(r) = val;
            }
        }
    }
}
fn read_child_leaf(rb: &CSiftRowBuf, c: usize, total: usize) -> LeafStorage {
    unsafe {
        let kind = c_kind_to_col_kind(*rb.kinds.add(c));
        if total == 0 || rb.isnull.is_null() {
            return empty_leaf(kind, total);
        }
        let isnull_p = *rb.isnull.add(c);
        if isnull_p.is_null() {
            return empty_leaf(kind, total);
        }
        let nulls = sift_pg_base::guard::opt_slice(isnull_p, total).to_vec();
        let tags = if !rb.tag.is_null() {
            let tp = *rb.tag.add(c);
            if !tp.is_null() {
                Some(sift_pg_base::guard::opt_slice(tp, total).to_vec())
            } else {
                None
            }
        } else {
            None
        };
        let xpay = if !rb.xpay.is_null() && !rb.xplen.is_null() {
            let (xp_arr, xl_arr) = (*rb.xpay.add(c), *rb.xplen.add(c));
            if !xp_arr.is_null() && !xl_arr.is_null() {
                let ptrs = sift_pg_base::guard::opt_slice(xp_arr, total);
                let lens = sift_pg_base::guard::opt_slice(xl_arr, total);
                let v = ptrs
                    .iter()
                    .zip(lens)
                    .map(|(&p, &len)| {
                        (!p.is_null()).then(|| {
                            Box::from(sift_pg_base::guard::opt_slice(p.cast::<u8>(), len as usize))
                        })
                    })
                    .collect();
                Some(v)
            } else {
                None
            }
        } else {
            None
        };
        match kind {
            CellKind::Int => {
                let vals = read_scalar_col(rb.i, c, total);
                LeafStorage::Int {
                    vals,
                    nulls,
                    tags,
                    xpay,
                }
            }
            CellKind::F8 => {
                let vals = read_scalar_col(rb.f, c, total);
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
                    *rb.s.add(c)
                } else {
                    ptr::null_mut()
                };
                let lp = if !rb.slen.is_null() {
                    *rb.slen.add(c)
                } else {
                    ptr::null_mut()
                };
                for (k, &is_null) in nulls.iter().enumerate() {
                    if is_null || sp.is_null() || lp.is_null() {
                        vals.push(None);
                    } else {
                        let ptr_k = *sp.add(k);
                        let len_k = (*lp.add(k)) as usize;
                        if ptr_k.is_null() {
                            vals.push(Some(Box::<[u8]>::default()));
                        } else {
                            let bytes = sift_pg_base::guard::opt_slice(ptr_k.cast::<u8>(), len_k);
                            vals.push(Some(bytes.to_vec().into_boxed_slice()));
                        }
                    }
                }
                LeafStorage::Bytes { vals, tags, xpay }
            }
        }
    }
}
fn ensure_xpay_root(rb: &mut CSiftRowBuf) -> bool {
    unsafe {
        if !rb.xpay.is_null() && !rb.xplen.is_null() {
            return true;
        }
        let ncols = rb.ncols.max(1) as usize;
        let xp = host_alloc_in(rb.cx, ncols * size_of::<*mut *const c_char>(), 8, true)
            .cast::<*mut *const c_char>();
        let xl = host_alloc_in(rb.cx, ncols * size_of::<*mut u32>(), 8, true).cast::<*mut u32>();
        if xp.is_null() || xl.is_null() {
            return false;
        }
        rb.xpay = xp;
        rb.xplen = xl;
        true
    }
}
unsafe fn write_bytes_col(
    cx: *mut HostMemCtx,
    ptr_col: *mut *mut *const c_char,
    len_col: *mut *mut u32,
    old_total: usize,
    old_cap: usize,
    new_cap: usize,
    total: usize,
    vals_opt: Option<&[Option<Box<[u8]>>]>,
    reuse_old_idx: &impl Fn(usize) -> Option<usize>,
) {
    unsafe {
        let old_ptrs: Vec<*const c_char> = {
            let sp = *ptr_col;
            if !sp.is_null() && old_total > 0 {
                sift_pg_base::guard::opt_slice(sp, old_total).to_vec()
            } else {
                Vec::new()
            }
        };
        let dst_p = ensure_elem_buf(cx, ptr_col, old_cap, new_cap);
        let dst_l = ensure_elem_buf(cx, len_col, old_cap, new_cap);
        if dst_p.is_null() || dst_l.is_null() {
            return;
        }
        let ptrs = sift_pg_base::guard::opt_slice_mut(dst_p, total);
        let lens = sift_pg_base::guard::opt_slice_mut(dst_l, total);
        let Some(vals) = vals_opt else {
            ptrs.fill(ptr::null());
            lens.fill(0);
            return;
        };
        for (k, ((p, len), slot)) in ptrs.iter_mut().zip(lens).zip(vals).enumerate() {
            if let Some(bytes) = slot {
                *p = match reuse_old_idx(k).and_then(|i| old_ptrs.get(i)) {
                    Some(&old) => old,
                    None => copy_bytes_in_cx(cx, bytes, false),
                };
                *len = bytes.len() as u32;
            } else {
                *p = ptr::null();
                *len = 0;
            }
        }
    }
}
fn write_child_leaf(
    rb: &mut CSiftRowBuf,
    c: usize,
    leaf: &LeafStorage,
    old_total: usize,
    old_start: usize,
    old_cnt: usize,
    new_cnt: usize,
) {
    unsafe {
        let total = leaf.len();
        let old_cap = if !rb.ecap.is_null() {
            *rb.ecap.add(c) as usize
        } else {
            0
        };
        let new_cap = if total <= old_cap && old_cap > 0 {
            old_cap
        } else {
            old_cap.max(8).next_power_of_two().max(total.max(1))
        };
        let had_isnull = !rb.isnull.is_null() && { !(*rb.isnull.add(c)).is_null() };
        if !rb.isnull.is_null() && (total > 0 || had_isnull) {
            let dst = ensure_elem_buf(rb.cx, rb.isnull.add(c), old_cap, new_cap);
            if !dst.is_null() {
                match leaf {
                    LeafStorage::Int { nulls, .. } | LeafStorage::Float { nulls, .. } => {
                        for (k, &v) in nulls.iter().enumerate() {
                            *dst.add(k) = v;
                        }
                    }
                    LeafStorage::Bytes { vals, .. } => {
                        for (k, v) in vals.iter().enumerate() {
                            *dst.add(k) = v.is_none();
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
        let had_tag = !rb.tag.is_null() && { !(*rb.tag.add(c)).is_null() };
        if !rb.tag.is_null() && (total > 0 || tags_opt.is_some() || had_tag) {
            let dst = ensure_elem_buf(rb.cx, rb.tag.add(c), old_cap, new_cap);
            if !dst.is_null() {
                if let Some(t) = tags_opt {
                    sift_pg_base::guard::write_slice(dst, t.as_ref());
                } else if total > 0 {
                    sift_pg_base::guard::opt_slice_mut(dst, total).fill(0);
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
                write_scalar_col(rb.cx, rb.i, c, vals, old_cap, new_cap);
            }
            LeafStorage::Float { vals, .. } => {
                write_scalar_col(rb.cx, rb.f, c, vals, old_cap, new_cap);
            }
            LeafStorage::Bytes { vals, .. } => {
                let had_s = !rb.s.is_null() && { !(*rb.s.add(c)).is_null() };
                if !rb.s.is_null() && !rb.slen.is_null() && (total > 0 || had_s) {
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
        let had_xpay = !rb.xpay.is_null() && { !(*rb.xpay.add(c)).is_null() };
        if xpay_opt.is_some() || had_xpay {
            if ensure_xpay_root(rb) {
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
        if !rb.nelem.is_null() {
            *rb.nelem.add(c) = total as u32;
        }
        if !rb.ecap.is_null() {
            *rb.ecap.add(c) = new_cap as u32;
        }
    }
}
fn apply_non_elem_cell(rb: &mut CSiftRowBuf, leaf: usize, r: usize, cell: &TypedCell) {
    unsafe {
        let nrows = rb.n.max(1) as usize;
        let kind = c_kind_to_col_kind(*rb.kinds.add(leaf));
        if !rb.tag.is_null() {
            let tp = *rb.tag.add(leaf);
            if !tp.is_null() {
                *tp.add(r) = cell.tag();
            }
        }
        if !rb.isnull.is_null() {
            let np = *rb.isnull.add(leaf);
            if !np.is_null() {
                *np.add(r) = cell.is_null();
            }
        }
        match kind {
            CellKind::Int => {
                let v = match cell {
                    TypedCell::Int { val, .. } => *val,
                    _ => 0,
                };
                write_scalar_cell(rb.i, leaf, r, v);
            }
            CellKind::F8 => {
                let v = match cell {
                    TypedCell::Float { val, .. } => *val,
                    _ => 0.0,
                };
                write_scalar_cell(rb.f, leaf, r, v);
            }
            CellKind::Str => {
                if !rb.s.is_null() && !rb.slen.is_null() {
                    let (sp, lp) = (*rb.s.add(leaf), *rb.slen.add(leaf));
                    if !sp.is_null() && !lp.is_null() {
                        match cell {
                            TypedCell::Bytes { val, .. } => {
                                let cp = copy_bytes_in_cx(rb.cx, val, true);
                                *sp.add(r) = cp;
                                *lp.add(r) = val.len() as u32;
                            }
                            _ => {
                                *sp.add(r) = ptr::null();
                                *lp.add(r) = 0;
                            }
                        }
                    }
                }
            }
        }
        if let Some(xp) = cell.xpay() {
            if ensure_xpay_root(rb) {
                if (*rb.xpay.add(leaf)).is_null() {
                    let xp_col = host_alloc_in(rb.cx, nrows * size_of::<*const c_char>(), 8, true)
                        .cast::<*const c_char>();
                    let xl_col =
                        host_alloc_in(rb.cx, nrows * size_of::<u32>(), 8, true).cast::<u32>();
                    if !xp_col.is_null() && !xl_col.is_null() {
                        *rb.xpay.add(leaf) = xp_col;
                        *rb.xplen.add(leaf) = xl_col;
                    }
                }
                let (xp_col, xl_col) = (*rb.xpay.add(leaf), *rb.xplen.add(leaf));
                if !xp_col.is_null() && !xl_col.is_null() {
                    let cp = copy_bytes_in_cx(rb.cx, xp, false);
                    *xp_col.add(r) = cp;
                    *xl_col.add(r) = xp.len() as u32;
                }
            }
        } else if !rb.xpay.is_null() && !rb.xplen.is_null() {
            let (xp_col, xl_col) = (*rb.xpay.add(leaf), *rb.xplen.add(leaf));
            if !xp_col.is_null() && !xl_col.is_null() {
                *xp_col.add(r) = ptr::null();
                *xl_col.add(r) = 0;
            }
        }
    }
}
pub unsafe fn sift_col_delta_fold_apply_group(rb: *mut CSiftRowBuf, p: *const CSiftColDeltaPatch) {
    unsafe {
        if rb.is_null() || p.is_null() {
            return;
        }
        let (rb_ref, patch) = (&mut *rb, &*p);
        if rb_ref.n <= 0 || rb_ref.ncols <= 0 || (patch.row_ordinal as i32) >= rb_ref.n {
            return;
        }
        let payload_ptr = patch.val_bits as *const u8;
        if payload_ptr.is_null() || patch.vlen == 0 {
            return;
        }
        let payload = sift_pg_base::guard::opt_slice(payload_ptr, usize::from(patch.vlen));
        let decoded = decode_group_payload(rb_ref, payload);
        let (row, nrows) = (usize::from(patch.row_ordinal), rb_ref.n as usize);
        let ncols = rb_ref.ncols as usize;
        for (pcol, (new_cnt, writes)) in decoded.elem_groups {
            if rb_ref.estart.is_null() || rb_ref.parent.is_null() {
                continue;
            }
            let es_ptr = *rb_ref.estart.add(pcol);
            if es_ptr.is_null() {
                continue;
            }
            let estart = sift_pg_base::guard::opt_slice(es_ptr, nrows + 1).to_vec();
            let old_total = *estart.last().unwrap_or(&0) as usize;
            let old_start = estart[row] as usize;
            let old_cnt = (estart[row + 1] - estart[row]) as usize;
            let mut children = Vec::new();
            for c in 0..ncols {
                if *rb_ref.parent.add(c) == pcol as i16 {
                    let storage = read_child_leaf(rb_ref, c, old_total);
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
            sift_pg_base::guard::copy_opt(group.estart.as_ptr(), es_ptr, nrows + 1);
            if !rb_ref.nelem.is_null() {
                *rb_ref.nelem.add(pcol) = group.total_elems() as u32;
            }
            for child in &group.children {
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
        for (leaf_idx, cell) in &decoded.non_elem {
            apply_non_elem_cell(rb_ref, usize::from(*leaf_idx), row, cell);
        }
    }
}
