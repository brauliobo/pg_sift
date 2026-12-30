use crate::types::CSiftRowBuf;
use core::ffi::c_char;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_core::sys::root::host_alloc_in;
use sift_table_f2::col_delta::group_payload::{
    CellKind, DecodedGroupPatch, c_kind_to_col_kind, decode_group_payload_with, empty_leaf,
};
use sift_table_f2::col_delta::{ElemChildCol, ElemGroup, LeafStorage, TypedCell};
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
fn decode_group_payload(rb: &CSiftRowBuf, payload: &[u8]) -> DecodedGroupPatch {
    if rb.ncols <= 0 || rb.kinds.is_null() {
        return DecodedGroupPatch::default();
    }
    decode_group_payload_with(rb.ncols as usize, payload, |leaf| elem_parent_of(rb, leaf))
}
#[inline]
fn elem_parent_of(rb: &CSiftRowBuf, leaf_idx: usize) -> Option<usize> {
    let ncols = usize::try_from(rb.ncols).unwrap_or(0);
    unsafe {
        let parents = sift_pg_base::guard::opt_slice(rb.parent, ncols);
        let estarts = sift_pg_base::guard::opt_slice(rb.estart, ncols);
        let &pcol = parents.get(leaf_idx)?;
        let pu = usize::try_from(pcol).ok()?;
        let &es = estarts.get(pu)?;
        (!es.is_null()).then_some(pu)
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
        let buf = sift_pg_base::guard::opt_slice_mut(dst, alloc_len);
        buf[..src.len()].copy_from_slice(src);
        if nul_terminate {
            buf[src.len()] = 0;
        }
        dst.cast()
    }
}
unsafe fn read_scalar_col<T: Copy + Default>(
    cols: *mut *mut T,
    ncols: usize,
    c: usize,
    total: usize,
) -> Vec<T> {
    unsafe {
        if let Some(&p) = sift_pg_base::guard::opt_slice(cols, ncols).get(c)
            && !p.is_null()
        {
            return sift_pg_base::guard::opt_slice(p, total).to_vec();
        }
        vec![T::default(); total]
    }
}
unsafe fn ensure_elem_buf<T>(
    cx: *mut HostMemCtx,
    slot: &mut *mut T,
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
    ncols: usize,
    c: usize,
    vals: &[T],
    old_cap: usize,
    new_cap: usize,
) {
    unsafe {
        let Some(slot) = sift_pg_base::guard::opt_slice_mut(cols, ncols).get_mut(c) else {
            return;
        };
        let had = !slot.is_null();
        if vals.is_empty() && !had {
            return;
        }
        let dst = ensure_elem_buf(cx, slot, old_cap, new_cap);
        if dst.is_null() {
            return;
        }
        sift_pg_base::guard::write_slice(dst, vals);
    }
}
unsafe fn write_scalar_cell<T: Copy>(
    cols: *mut *mut T,
    ncols: usize,
    leaf: usize,
    nrows: usize,
    r: usize,
    val: T,
) {
    unsafe {
        if let Some(&p) = sift_pg_base::guard::opt_slice(cols, ncols).get(leaf)
            && let Some(cell) = sift_pg_base::guard::opt_slice_mut(p, nrows).get_mut(r)
        {
            *cell = val;
        }
    }
}
fn read_child_leaf(rb: &CSiftRowBuf, c: usize, total: usize) -> LeafStorage {
    let ncols = usize::try_from(rb.ncols).unwrap_or(0);
    unsafe {
        let kind = c_kind_to_col_kind(sift_pg_base::guard::opt_slice(rb.kinds, ncols)[c]);
        let isnull_p = sift_pg_base::guard::opt_slice(rb.isnull, ncols)
            .get(c)
            .copied()
            .unwrap_or(ptr::null_mut());
        if total == 0 || isnull_p.is_null() {
            return empty_leaf(kind, total);
        }
        let nulls = sift_pg_base::guard::opt_slice(isnull_p, total).to_vec();
        let tags = sift_pg_base::guard::opt_slice(rb.tag, ncols)
            .get(c)
            .copied()
            .filter(|p| !p.is_null())
            .map(|tp| sift_pg_base::guard::opt_slice(tp, total).to_vec());
        let xpay = sift_pg_base::guard::opt_slice(rb.xpay, ncols)
            .get(c)
            .copied()
            .zip(
                sift_pg_base::guard::opt_slice(rb.xplen, ncols)
                    .get(c)
                    .copied(),
            )
            .filter(|(xp, xl)| !xp.is_null() && !xl.is_null())
            .map(|(xp_arr, xl_arr)| {
                let ptrs = sift_pg_base::guard::opt_slice(xp_arr, total);
                let lens = sift_pg_base::guard::opt_slice(xl_arr, total);
                ptrs.iter()
                    .zip(lens)
                    .map(|(&p, &len)| {
                        (!p.is_null()).then(|| {
                            Box::from(sift_pg_base::guard::opt_slice(p.cast::<u8>(), len as usize))
                        })
                    })
                    .collect()
            });
        match kind {
            CellKind::Int => {
                let vals = read_scalar_col(rb.i, ncols, c, total);
                LeafStorage::Int {
                    vals,
                    nulls,
                    tags,
                    xpay,
                }
            }
            CellKind::F8 => {
                let vals = read_scalar_col(rb.f, ncols, c, total);
                LeafStorage::Float {
                    vals,
                    nulls,
                    tags,
                    xpay,
                }
            }
            CellKind::Str => {
                let mut vals: Vec<Option<Box<[u8]>>> = Vec::with_capacity(total);
                let sp = sift_pg_base::guard::opt_slice(rb.s, ncols)
                    .get(c)
                    .copied()
                    .unwrap_or(ptr::null_mut());
                let lp = sift_pg_base::guard::opt_slice(rb.slen, ncols)
                    .get(c)
                    .copied()
                    .unwrap_or(ptr::null_mut());
                let s_slice = sift_pg_base::guard::opt_slice(sp, total);
                let l_slice = sift_pg_base::guard::opt_slice(lp, total);
                for (k, &is_null) in nulls.iter().enumerate() {
                    if is_null || s_slice.is_empty() || l_slice.is_empty() {
                        vals.push(None);
                    } else {
                        let ptr_k = s_slice[k];
                        let len_k = l_slice[k] as usize;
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
    ptr_col: &mut *mut *const c_char,
    len_col: &mut *mut u32,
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
    let ncols = usize::try_from(rb.ncols).unwrap_or(0);
    unsafe {
        let total = leaf.len();
        let old_cap = sift_pg_base::guard::opt_slice(rb.ecap, ncols)
            .get(c)
            .map_or(0, |&v| v as usize);
        let new_cap = if total <= old_cap && old_cap > 0 {
            old_cap
        } else {
            old_cap.max(8).next_power_of_two().max(total.max(1))
        };
        if let Some(slot) = sift_pg_base::guard::opt_slice_mut(rb.isnull, ncols).get_mut(c)
            && (total > 0 || !slot.is_null())
        {
            let dst = ensure_elem_buf(rb.cx, slot, old_cap, new_cap);
            let dst_slice = sift_pg_base::guard::opt_slice_mut(dst, total);
            if !dst_slice.is_empty() {
                match leaf {
                    LeafStorage::Int { nulls, .. } | LeafStorage::Float { nulls, .. } => {
                        dst_slice.copy_from_slice(nulls);
                    }
                    LeafStorage::Bytes { vals, .. } => {
                        for (d, v) in dst_slice.iter_mut().zip(vals) {
                            *d = v.is_none();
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
        if let Some(slot) = sift_pg_base::guard::opt_slice_mut(rb.tag, ncols).get_mut(c)
            && (total > 0 || tags_opt.is_some() || !slot.is_null())
        {
            let dst = ensure_elem_buf(rb.cx, slot, old_cap, new_cap);
            if !dst.is_null() {
                if let Some(t) = tags_opt {
                    sift_pg_base::guard::write_slice(dst, t);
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
                write_scalar_col(rb.cx, rb.i, ncols, c, vals, old_cap, new_cap);
            }
            LeafStorage::Float { vals, .. } => {
                write_scalar_col(rb.cx, rb.f, ncols, c, vals, old_cap, new_cap);
            }
            LeafStorage::Bytes { vals, .. } => {
                let s_slots = sift_pg_base::guard::opt_slice_mut(rb.s, ncols);
                let l_slots = sift_pg_base::guard::opt_slice_mut(rb.slen, ncols);
                if let (Some(s_slot), Some(l_slot)) = (s_slots.get_mut(c), l_slots.get_mut(c))
                    && (total > 0 || !s_slot.is_null())
                {
                    write_bytes_col(
                        rb.cx,
                        s_slot,
                        l_slot,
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
        let had_xpay = sift_pg_base::guard::opt_slice(rb.xpay, ncols)
            .get(c)
            .is_some_and(|p| !p.is_null());
        if (xpay_opt.is_some() || had_xpay) && ensure_xpay_root(rb) {
            let xp_slots = sift_pg_base::guard::opt_slice_mut(rb.xpay, ncols);
            let xl_slots = sift_pg_base::guard::opt_slice_mut(rb.xplen, ncols);
            if let (Some(xp_slot), Some(xl_slot)) = (xp_slots.get_mut(c), xl_slots.get_mut(c)) {
                write_bytes_col(
                    rb.cx,
                    xp_slot,
                    xl_slot,
                    old_total,
                    old_cap,
                    new_cap,
                    total,
                    xpay_opt.map(Vec::as_slice),
                    &reuse_old_idx,
                );
            }
        }
        if let Some(ne) = sift_pg_base::guard::opt_slice_mut(rb.nelem, ncols).get_mut(c) {
            *ne = total as u32;
        }
        if let Some(ec) = sift_pg_base::guard::opt_slice_mut(rb.ecap, ncols).get_mut(c) {
            *ec = new_cap as u32;
        }
    }
}
fn apply_non_elem_cell(rb: &mut CSiftRowBuf, leaf: usize, r: usize, cell: &TypedCell) {
    let ncols = usize::try_from(rb.ncols).unwrap_or(0);
    unsafe {
        let nrows = rb.n.max(1) as usize;
        let kind = c_kind_to_col_kind(sift_pg_base::guard::opt_slice(rb.kinds, ncols)[leaf]);
        if let Some(&tp) = sift_pg_base::guard::opt_slice(rb.tag, ncols).get(leaf)
            && let Some(t) = sift_pg_base::guard::opt_slice_mut(tp, nrows).get_mut(r)
        {
            *t = cell.tag();
        }
        if let Some(&np) = sift_pg_base::guard::opt_slice(rb.isnull, ncols).get(leaf)
            && let Some(n) = sift_pg_base::guard::opt_slice_mut(np, nrows).get_mut(r)
        {
            *n = cell.is_null();
        }
        match kind {
            CellKind::Int => {
                let v = match cell {
                    TypedCell::Int { val, .. } => *val,
                    _ => 0,
                };
                write_scalar_cell(rb.i, ncols, leaf, nrows, r, v);
            }
            CellKind::F8 => {
                let v = match cell {
                    TypedCell::Float { val, .. } => *val,
                    _ => 0.0,
                };
                write_scalar_cell(rb.f, ncols, leaf, nrows, r, v);
            }
            CellKind::Str => {
                if let (Some(&sp), Some(&lp)) = (
                    sift_pg_base::guard::opt_slice(rb.s, ncols).get(leaf),
                    sift_pg_base::guard::opt_slice(rb.slen, ncols).get(leaf),
                ) && let (Some(s_slot), Some(l_slot)) = (
                    sift_pg_base::guard::opt_slice_mut(sp, nrows).get_mut(r),
                    sift_pg_base::guard::opt_slice_mut(lp, nrows).get_mut(r),
                ) {
                    match cell {
                        TypedCell::Bytes { val, .. } => {
                            let cp = copy_bytes_in_cx(rb.cx, val, true);
                            *s_slot = cp;
                            *l_slot = val.len() as u32;
                        }
                        _ => {
                            *s_slot = ptr::null();
                            *l_slot = 0;
                        }
                    }
                }
            }
        }
        if let Some(xp) = cell.xpay() {
            if ensure_xpay_root(rb) {
                let xp_slots = sift_pg_base::guard::opt_slice_mut(rb.xpay, ncols);
                let xl_slots = sift_pg_base::guard::opt_slice_mut(rb.xplen, ncols);
                if let (Some(xp_slot), Some(xl_slot)) =
                    (xp_slots.get_mut(leaf), xl_slots.get_mut(leaf))
                {
                    if xp_slot.is_null() {
                        let xp_col =
                            host_alloc_in(rb.cx, nrows * size_of::<*const c_char>(), 8, true)
                                .cast::<*const c_char>();
                        let xl_col =
                            host_alloc_in(rb.cx, nrows * size_of::<u32>(), 8, true).cast::<u32>();
                        if !xp_col.is_null() && !xl_col.is_null() {
                            *xp_slot = xp_col;
                            *xl_slot = xl_col;
                        }
                    }
                    if let (Some(xc), Some(xl)) = (
                        sift_pg_base::guard::opt_slice_mut(*xp_slot, nrows).get_mut(r),
                        sift_pg_base::guard::opt_slice_mut(*xl_slot, nrows).get_mut(r),
                    ) {
                        *xc = copy_bytes_in_cx(rb.cx, xp, false);
                        *xl = xp.len() as u32;
                    }
                }
            }
        } else if let (Some(&xp_col), Some(&xl_col)) = (
            sift_pg_base::guard::opt_slice(rb.xpay, ncols).get(leaf),
            sift_pg_base::guard::opt_slice(rb.xplen, ncols).get(leaf),
        ) && let (Some(xc), Some(xl)) = (
            sift_pg_base::guard::opt_slice_mut(xp_col, nrows).get_mut(r),
            sift_pg_base::guard::opt_slice_mut(xl_col, nrows).get_mut(r),
        ) {
            *xc = ptr::null();
            *xl = 0;
        }
    }
}
pub unsafe fn sift_col_delta_fold_apply_group(rb: *mut CSiftRowBuf, p: *const CSiftColDeltaPatch) {
    unsafe {
        let (Some(rb_ref), Some(patch)) = (
            sift_pg_base::view::opt_mut(rb),
            sift_pg_base::view::opt_ref(p),
        ) else {
            return;
        };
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
            let Some(&es_ptr) = sift_pg_base::guard::opt_slice(rb_ref.estart, ncols).get(pcol)
            else {
                continue;
            };
            if es_ptr.is_null() || rb_ref.parent.is_null() {
                continue;
            }
            let estart = sift_pg_base::guard::opt_slice(es_ptr, nrows + 1).to_vec();
            let old_total = *estart.last().unwrap_or(&0) as usize;
            let old_start = estart[row] as usize;
            let old_cnt = (estart[row + 1] - estart[row]) as usize;
            let parents = sift_pg_base::guard::opt_slice(rb_ref.parent, ncols);
            let mut children = Vec::new();
            for (c, &parent_col) in parents.iter().enumerate() {
                if parent_col == pcol as i16 {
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
            if let Some(ne) = sift_pg_base::guard::opt_slice_mut(rb_ref.nelem, ncols).get_mut(pcol)
            {
                *ne = group.total_elems() as u32;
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
