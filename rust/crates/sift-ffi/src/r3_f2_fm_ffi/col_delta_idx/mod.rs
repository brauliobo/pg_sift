//! Live C-ABI cutover replacing `src/col/f2/col_delta/idx.c` and
//! `src/col/f2/col_delta/idx_exc.c`.
//!
//! Index column delta record preparation, group-replace encoding/walking,
//! TID remap index construction/lookup/cursors, granule view patching, and
//! pruned-leaf exception merging.

pub(crate) mod patch;
pub(crate) mod remap;

use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::sift_col_delta_decode_move;
use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::sift_col_delta_recs_init_hdrs;
use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::sift_col_delta_recs_next;
use crate::f2e_f2agg_ffi::pred::sift_f2_str_cmp;
use crate::r3_f2_pc_ffi::vacuum_vm::sift_vm_dirty_overlaps;
use crate::r3_f2_pc_ffi::vacuum_vm::sift_vm_dirty_overlaps_bloom;
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
pub(super) use sift_abi::col::SIFT_COLTAG_UNKNOWN;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_fsm_manifest_ffi::col_delta_types::{
    CSiftCell, CSiftColDeltaCol, CSiftColDeltaPatch, SIFT_CDENT_FLAG_HAS_TIME0,
    SIFT_CDENT_FLAG_HAS_TIME1, SIFT_CDENT_FLAG_LEAF_ADDR, SIFT_CDENT_FLAG_SUBXID, SIFT_CELL_F8,
    SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR,
};
use crate::ffi_guard;

use super::col_delta_overlay::CSiftColDeltaPatchIter;

pub(super) const SIFT_CD_ATT_TID_REMAP: i16 = 0;
const SIFT_CDENT_FLAG_TAG_BYTE: u8 = 1 << 5;
pub(super) const SIFT_CD_REMAP_HASH_MIN: c_int = 16;
pub(super) const SIFT_EXC_CLS_VALID: u16 = 1 << 15;
pub use sift_abi::ffi::CSiftColDef;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColSchema {
    pub ncols: c_int,
    pub ngroups: c_int,
    pub contain: bool,
    pub wide: bool,
    pub kinds: bool,
    pub connected: bool,
    pub coded: bool,
    pub scoped: bool,
    pub cols: *mut CSiftColDef,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub hash: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGranuleDict {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const u8,
    pub part: bool,
    pub gcx_gen: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColView {
    pub kind: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const u8,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub keyp: *const bool,
    pub xpay: *const *const u8,
    pub xplen: *const u32,
    pub dcode: *const u32,
    pub dict: *const CSiftGranuleDict,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCdRemap {
    pub part_gen: u64,
    pub granule_id: u32,
    pub row: u16,
    pub new_tid: u64,
    pub seq: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCdSummary {
    pub part_gen: u64,
    pub granule_id: u32,
    pub blk_min: u32,
    pub blk_max: u32,
    pub blk_bloom: u64,
    pub first: c_int,
    pub n: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCdRemapMap {
    pub n: c_int,
    pub slot: *mut CSiftCdRemap,
    pub by_new: *mut CSiftCdRemap,
    pub slot_ht: *mut u32,
    pub new_ht: *mut u32,
    pub ht_mask: u32,
    pub nparts: c_int,
    pub parts: *mut CSiftCdSummary,
    pub ngrans: c_int,
    pub grans: *mut CSiftCdSummary,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCdRemapCursor {
    pub rm: *const CSiftCdRemapMap,
    pub pos: c_int,
    pub end: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGroupLeafCollectCtx {
    pub parent: *const i16,
    pub ncols: c_int,
    pub seen: *mut bool,
    pub out: *mut c_int,
    pub n: c_int,
    pub max_out: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub class_flags: u16,
    pub n_entries: u32,
    pub pad2: u32,
}

pub type SiftCdGroupCellFn = unsafe extern "C" fn(
    leaf_idx: u16,
    kind: u32,
    is_elem: bool,
    elem_idx: u32,
    elem_count: u32,
    cell: *const CSiftCell,
    ctx: *mut c_void,
);

pub(super) use super::fm_leaf::{
    sift_r3_cd_ops_visible_try, sift_r3_cdi_group_cb_try, sift_r3_cdi_load_leaves_try,
};

#[inline]
fn patch_cell_cmp(a: &CSiftColDeltaPatch, b: &CSiftColDeltaPatch) -> Ordering {
    a.attnum
        .cmp(&b.attnum)
        .then_with(|| a.row_ordinal.cmp(&b.row_ordinal))
}

pub(crate) unsafe fn patch_next(it: &mut CSiftColDeltaPatchIter) -> *const CSiftColDeltaPatch {
    if it.n == 1 {
        if it.at[0] == it.end[0] {
            return ptr::null();
        }
        let p = it.at[0];
        // SAFETY: `at[0] < end[0]`.
        it.at[0] = unsafe { p.add(1) };
        return p;
    }
    let mut best: *const CSiftColDeltaPatch = ptr::null();
    for i in 0..it.n as usize {
        if it.at[i] != it.end[i]
            && (best.is_null()
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                || patch_cell_cmp(unsafe { &*it.at[i] }, unsafe { &*best }) == Ordering::Less)
        {
            best = it.at[i];
        }
    }
    if !best.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let best_ref = unsafe { &*best };
        for i in 0..it.n as usize {
            if it.at[i] != it.end[i]
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && patch_cell_cmp(unsafe { &*it.at[i] }, best_ref) == Ordering::Equal
            {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                it.at[i] = unsafe { it.at[i].add(1) };
            }
        }
    }
    best
}

/* ---- records ---- */

/// Direct C-ABI export replacing `sift_cdi_time_flags`.
///
/// # Safety
/// `time_cols` must have 2 `c_int` entries; `leaf` must have `nleaf` entries when `nleaf > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_time_flags(
    time_cols: *const c_int,
    leaf: *const i16,
    nleaf: c_int,
) -> u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let t0 = unsafe { *time_cols };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let t1 = unsafe { *time_cols.add(1) };
    let mut flags = 0u8;
    for i in 0..nleaf.max(0) as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let lf = c_int::from(unsafe { *leaf.add(i) }) + 1;
        if t0 == lf {
            flags |= SIFT_CDENT_FLAG_HAS_TIME0;
        }
        if t1 == lf {
            flags |= SIFT_CDENT_FLAG_HAS_TIME1;
        }
    }
    flags
}

/// Direct C-ABI export replacing `sift_cdi_prepare`.
///
/// # Safety
/// All array pointers must be valid for `nleaf` entries (`cols` for `nleaf + 1`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_prepare(
    cols: *mut CSiftColDeltaCol,
    flags_out: *mut u8,
    subxid: bool,
    time_flags: u8,
    new_tid: u64,
    kinds: *const u32,
    leaf: *const i16,
    cell: *const CSiftCell,
    key_absent: *const bool,
    group_replace: *const bool,
    nleaf: c_int,
) -> c_int {
    if nleaf < 0 || (nleaf as usize) + 1 > SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR {
        return 0;
    }
    let mut flags =
        SIFT_CDENT_FLAG_LEAF_ADDR | time_flags | if subxid { SIFT_CDENT_FLAG_SUBXID } else { 0 };
    let mut n = 0usize;
    let tid_cell = CSiftCell {
        i: new_tid as i64,
        ..CSiftCell::default()
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *cols.add(n) = CSiftColDeltaCol {
            attnum: SIFT_CD_ATT_TID_REMAP,
            kind: SIFT_CELL_INT,
            cell: tid_cell,
            key_absent: false,
            group_replace: false,
        };
    }
    n += 1;
    for i in 0..nleaf as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let gr = !group_replace.is_null() && unsafe { *group_replace.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let lf = unsafe { *leaf.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let c = unsafe { *cell.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ka = !gr && !key_absent.is_null() && unsafe { *key_absent.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *cols.add(n) = CSiftColDeltaCol {
                attnum: lf + 1,
                kind: if gr {
                    SIFT_CELL_STR
                } else {
                    *kinds.add(lf as usize)
                },
                cell: c,
                key_absent: ka,
                group_replace: gr,
            };
        }
        n += 1;
        if !gr && c.tag != 0 {
            flags |= SIFT_CDENT_FLAG_TAG_BYTE;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *flags_out = flags };
    n as c_int
}

unsafe fn put_group_cell(dst: *mut u8, mut pos: u32, cap: u32, kind: u32, c: &CSiftCell) -> u32 {
    let cflags =
        u8::from(c.isnull) | if !c.xp.is_null() { 2 } else { 0 } | if c.tag != 0 { 4 } else { 0 };
    let mut need = 1u32 + u32::from(c.tag != 0);
    if !c.xp.is_null() {
        need = need.saturating_add(4).saturating_add(c.xplen);
    } else if !c.isnull {
        need = need.saturating_add(if kind == SIFT_CELL_STR {
            4u32.saturating_add(c.slen)
        } else {
            8
        });
    }
    if pos > cap || cap - pos < need {
        return 0;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *dst.add(pos as usize) = cflags;
        pos += 1;
        if c.tag != 0 {
            *dst.add(pos as usize) = c.tag;
            pos += 1;
        }
        if !c.xp.is_null() {
            ptr::copy_nonoverlapping(c.xplen.to_ne_bytes().as_ptr(), dst.add(pos as usize), 4);
            pos += 4;
            if c.xplen > 0 {
                ptr::copy_nonoverlapping(c.xp, dst.add(pos as usize), c.xplen as usize);
            }
            pos += c.xplen;
        } else if !c.isnull {
            if kind == SIFT_CELL_INT {
                ptr::copy_nonoverlapping(c.i.to_ne_bytes().as_ptr(), dst.add(pos as usize), 8);
                pos += 8;
            } else if kind == SIFT_CELL_F8 {
                ptr::copy_nonoverlapping(c.f.to_ne_bytes().as_ptr(), dst.add(pos as usize), 8);
                pos += 8;
            } else {
                ptr::copy_nonoverlapping(c.slen.to_ne_bytes().as_ptr(), dst.add(pos as usize), 4);
                pos += 4;
                if c.slen > 0 {
                    ptr::copy_nonoverlapping(c.s, dst.add(pos as usize), c.slen as usize);
                }
                pos += c.slen;
            }
        }
    }
    pos
}

/// Direct C-ABI export replacing `sift_cdi_encode_group`.
///
/// # Safety
/// `dst` must have `cap` writable bytes; schema and arrays valid for `ncols`.
pub(crate) unsafe fn sift_cdi_encode_group(
    dst: *mut u8,
    cap: u32,
    schema: *const CSiftColSchema,
    kinds: *const u32,
    parent: *const i16,
    ncols: c_int,
    attno: c_int,
    newc: *const CSiftCell,
    newe: *const *mut CSiftCell,
) -> u32 {
    if cap < 2 {
        return 0;
    }
    let mut pos = 2u32;
    let mut nleaves = 0u16;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cols = unsafe { (*schema).cols };
    for c in 0..ncols.max(0) as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if c_int::from(unsafe { (*cols.add(c)).attno }) != attno {
            continue;
        }
        let leaf_idx = c as u16;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pcol = unsafe { *parent.add(c) };
        let is_elem = u8::from(pcol >= 0);
        let count = if is_elem != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let pc = unsafe { &*newc.add(pcol as usize) };
            if pc.isnull { 0 } else { pc.i as u32 }
        } else {
            1
        };
        if cap - pos < 8 {
            return 0;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let kind = unsafe { *kinds.add(c) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(leaf_idx.to_ne_bytes().as_ptr(), dst.add(pos as usize), 2);
            *dst.add(pos as usize + 2) = kind as u8;
            *dst.add(pos as usize + 3) = is_elem;
            ptr::copy_nonoverlapping(count.to_ne_bytes().as_ptr(), dst.add(pos as usize + 4), 4);
        }
        pos += 8;
        for j in 0..count as usize {
            let cell = if is_elem != 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { &*(*newe.add(c)).add(j) }
            } else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { &*newc.add(c) }
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            pos = unsafe { put_group_cell(dst, pos, cap, kind, cell) };
            if pos == 0 {
                return 0;
            }
        }
        nleaves += 1;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(nleaves.to_ne_bytes().as_ptr(), dst, 2);
    }
    pos
}

/// Direct C-ABI export replacing `sift_cdi_decode_group_cell`.
///
/// # Safety
/// `*p` and `end` must delimit a valid readable byte range; `out` writable.
pub(crate) unsafe fn sift_cdi_decode_group_cell(
    p: *mut *const u8,
    end: *const u8,
    kind: u32,
    out: *mut CSiftCell,
) -> bool {
    let mut cell = CSiftCell::default();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut cur = unsafe { *p };
    if cur >= end {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = cell };
        return false;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cflags = unsafe { *cur };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    cur = unsafe { cur.add(1) };
    cell.isnull = (cflags & 1) != 0;
    if (cflags & 4) != 0 {
        if cur >= end {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *p = cur;
                *out = cell;
            }
            return false;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        cell.tag = unsafe { *cur };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        cur = unsafe { cur.add(1) };
    }
    let take_bytes8 = |cur: &mut *const u8| -> Option<[u8; 8]> {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { end.offset_from(*cur) } < 8 {
            return None;
        }
        let mut b = [0u8; 8];
        // SAFETY: at least 8 bytes remain before `end`.
        unsafe {
            ptr::copy_nonoverlapping(*cur, b.as_mut_ptr(), 8);
            *cur = cur.add(8);
        }
        Some(b)
    };
    let take_bytes = |cur: &mut *const u8| -> Option<(*const u8, u32)> {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { end.offset_from(*cur) } < 4 {
            return None;
        }
        let mut b = [0u8; 4];
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(*cur, b.as_mut_ptr(), 4);
            *cur = (*cur).add(4);
        }
        let n = u32::from_ne_bytes(b);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if (unsafe { end.offset_from(*cur) } as u64) < u64::from(n) {
            return None;
        }
        let ptr_start = *cur;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        *cur = unsafe { (*cur).add(n as usize) };
        Some((ptr_start, n))
    };
    if (cflags & 2) != 0 {
        let Some((xp, xplen)) = take_bytes(&mut cur) else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *p = cur;
                *out = cell;
            }
            return false;
        };
        cell.xp = xp;
        cell.xplen = xplen;
    } else if !cell.isnull {
        if kind == SIFT_CELL_INT || kind == SIFT_CELL_F8 {
            let Some(b) = take_bytes8(&mut cur) else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *p = cur;
                    *out = cell;
                }
                return false;
            };
            if kind == SIFT_CELL_INT {
                cell.i = i64::from_ne_bytes(b);
            } else {
                cell.f = f64::from_ne_bytes(b);
            }
        } else {
            let Some((s, slen)) = take_bytes(&mut cur) else {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *p = cur;
                    *out = cell;
                }
                return false;
            };
            cell.s = s;
            cell.slen = slen;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *p = cur;
        *out = cell;
    }
    true
}

pub(super) unsafe fn read_group_nleaves(cur: &mut *const u8, end: *const u8) -> Option<u16> {
    // SAFETY: caller guarantees `cur <= end` within the serialized group payload.
    if unsafe { end.offset_from(*cur) } < 2 {
        return None;
    }
    let mut nb = [0u8; 2];
    // SAFETY: at least 2 bytes remain before `end`.
    unsafe {
        ptr::copy_nonoverlapping(*cur, nb.as_mut_ptr(), 2);
        *cur = cur.add(2);
    }
    Some(u16::from_ne_bytes(nb))
}

pub(super) unsafe fn read_group_leaf_hdr(
    cur: &mut *const u8,
    end: *const u8,
) -> Option<(u16, u32, bool, u32)> {
    // SAFETY: caller guarantees `cur <= end` within the serialized group payload.
    if unsafe { end.offset_from(*cur) } < 8 {
        return None;
    }
    let mut lb = [0u8; 2];
    let mut cb = [0u8; 4];
    // SAFETY: at least 8 bytes remain before `end`.
    let (kind, is_elem) = unsafe {
        ptr::copy_nonoverlapping(*cur, lb.as_mut_ptr(), 2);
        let kind = u32::from(*cur.add(2));
        let is_elem = *cur.add(3) != 0;
        ptr::copy_nonoverlapping(cur.add(4), cb.as_mut_ptr(), 4);
        *cur = cur.add(8);
        (kind, is_elem)
    };
    Some((
        u16::from_ne_bytes(lb),
        kind,
        is_elem,
        u32::from_ne_bytes(cb),
    ))
}

/// FFI entrypoint for `sift_cdi_walk_group`.
///
/// # Safety
/// `p` must be a valid group-replace patch; `fn_ptr` valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_cdi_walk_group(
    p: *const CSiftColDeltaPatch,
    fn_ptr: SiftCdGroupCellFn,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let patch = unsafe { &*p };
        let mut cur = patch.val as usize as *const u8;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let end = unsafe { cur.add(patch.vlen as usize) };
        // SAFETY: `cur` and `end` bound the serialized group payload.
        let Some(nleaves) = (unsafe { read_group_nleaves(&mut cur, end) }) else {
            return Ok(());
        };
        for _ in 0..nleaves {
            // SAFETY: `cur` and `end` bound the serialized group payload.
            let Some((leaf_idx, kind_b, is_elem, count)) =
                (unsafe { read_group_leaf_hdr(&mut cur, end) })
            else {
                return Ok(());
            };
            if is_elem && count == 0 {
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_cdi_group_cb_try(
                            fn_ptr,
                            leaf_idx,
                            kind_b,
                            true,
                            0,
                            0,
                            ptr::null(),
                            ctx,
                            eb,
                        )
                    }
                })?;
                continue;
            }
            for j in 0..count {
                let mut cell = CSiftCell::default();
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if !unsafe { sift_cdi_decode_group_cell(&mut cur, end, kind_b, &mut cell) } {
                    return Ok(());
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_cdi_group_cb_try(
                            fn_ptr, leaf_idx, kind_b, is_elem, j, count, &cell, ctx, eb,
                        )
                    }
                })?;
            }
        }
        Ok(())
    })
}
