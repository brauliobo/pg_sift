//! Live C-ABI cutover replacing `src/col/f2/col_delta/idx.c` and
//! `src/col/f2/col_delta/idx_exc.c`.
//!
//! Index column delta record preparation, group-replace encoding/walking,
//! TID remap index construction/lookup/cursors, granule view patching, and
//! pruned-leaf exception merging.

pub mod patch;
pub(crate) mod remap;

use crate::f2::manifest::col_delta_batch::{
    sift_col_delta_decode_move, sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next,
};
use crate::f2::storage::common::sift_f2_str_cmp;
use crate::f2::storage::compact::vacuum_vm::{
    sift_vm_dirty_overlaps, sift_vm_dirty_overlaps_bloom,
};
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
pub(super) use sift_abi::col::SIFT_COLTAG_UNKNOWN;

use crate::f2::manifest::col_delta_types::{
    CSiftCell, CSiftColDeltaCol, CSiftColDeltaPatch, SIFT_CDENT_FLAG_HAS_TIME0,
    SIFT_CDENT_FLAG_HAS_TIME1, SIFT_CDENT_FLAG_LEAF_ADDR, SIFT_CDENT_FLAG_SUBXID, SIFT_CELL_F8,
    SIFT_CELL_INT, SIFT_CELL_STR, SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR,
};

use super::col_delta_overlay::CSiftColDeltaPatchIter;

pub(super) use crate::f2::manifest::common::SIFT_CD_ATT_TID_REMAP;
use crate::f2::manifest::common::SIFT_CDENT_FLAG_TAG_BYTE;
pub(super) const SIFT_CD_REMAP_HASH_MIN: c_int = 16;
pub(super) use crate::f2::consts::SIFT_EXC_CLS_VALID;

pub use crate::f2::storage::abi::structs::CSiftColSchema;

pub use crate::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

pub use crate::f2::storage::abi::structs::CColView;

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
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub class_flags: u16,
    pub n_entries: u32,
    pub pad2: u32,
}

pub use sift_pg_table::types::SiftCdGroupCellFn;

pub(super) use super::fm_leaf::{
    sift_r3_cd_ops_visible_try, sift_r3_cdi_group_cb_try, sift_r3_cdi_load_leaves_try,
};

#[inline]
fn patch_cell_cmp(a: &CSiftColDeltaPatch, b: &CSiftColDeltaPatch) -> Ordering {
    a.attnum
        .cmp(&b.attnum)
        .then_with(|| a.row_ordinal.cmp(&b.row_ordinal))
}

pub unsafe fn patch_next(it: &mut CSiftColDeltaPatchIter) -> *const CSiftColDeltaPatch {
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
pub(crate) unsafe fn sift_cdi_time_flags(
    time_cols: *const c_int,
    leaf: *const i16,
    nleaf: c_int,
) -> u8 {
    let (t0, t1) = unsafe { (*time_cols, *time_cols.add(1)) };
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
pub(crate) unsafe fn sift_cdi_prepare(
    cols: *mut CSiftColDeltaCol,
    flags_out: &mut u8,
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
        let (lf, c) = unsafe { (*leaf.add(i), *cell.add(i)) };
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
    *flags_out = flags;
    n as c_int
}

fn put_bytes(dst: &mut &mut [u8], bytes: &[u8]) -> Option<()> {
    dst.split_off_mut(..bytes.len())?.copy_from_slice(bytes);
    Some(())
}

unsafe fn put_group_cell(dst: &mut &mut [u8], kind: u32, c: &CSiftCell) -> Option<()> {
    let flags = u8::from(c.isnull) | (u8::from(!c.xp.is_null()) << 1) | (u8::from(c.tag != 0) << 2);
    *dst.split_off_first_mut()? = flags;
    if c.tag != 0 {
        *dst.split_off_first_mut()? = c.tag;
    }
    let (data, len) = if !c.xp.is_null() {
        (c.xp, c.xplen)
    } else if c.isnull {
        return Some(());
    } else if kind == SIFT_CELL_INT {
        return put_bytes(dst, &c.i.to_ne_bytes());
    } else if kind == SIFT_CELL_F8 {
        return put_bytes(dst, &c.f.to_ne_bytes());
    } else {
        (c.s, c.slen)
    };
    put_bytes(dst, &len.to_ne_bytes())?;
    if len != 0 {
        let slot = dst.split_off_mut(..len as usize)?;
        slot.copy_from_slice(unsafe { core::slice::from_raw_parts(data.cast(), slot.len()) });
    }
    Some(())
}

pub(crate) unsafe fn sift_cdi_encode_group(
    dst: &mut [u8],
    cols: &[sift_pg_table::types::CColDef],
    kinds: &[u32],
    parent: &[i16],
    attno: c_int,
    newc: &[CSiftCell],
    newe: &[*mut CSiftCell],
) -> Option<usize> {
    let cap = dst.len();
    let (header, mut tail) = dst.split_first_chunk_mut::<2>()?;
    let mut nleaves = 0u16;
    let fields = cols.iter().zip(kinds).zip(parent);
    for (c, (((col, &kind), &pcol), (cell, &elements))) in
        fields.zip(newc.iter().zip(newe)).enumerate()
    {
        if c_int::from(col.attno) != attno {
            continue;
        }
        let cells = if pcol >= 0 {
            let pc = unsafe { newc.get_unchecked(pcol as usize) };
            let count = if pc.isnull { 0 } else { pc.i as u32 };
            unsafe { sift_pg_base::guard::opt_slice(elements, count as usize) }
        } else {
            core::slice::from_ref(cell)
        };
        let [a, b] = (c as u16).to_ne_bytes();
        let [w, x, y, z] = (cells.len() as u32).to_ne_bytes();
        put_bytes(
            &mut tail,
            &[a, b, kind as u8, u8::from(pcol >= 0), w, x, y, z],
        )?;
        for cell in cells {
            unsafe { put_group_cell(&mut tail, kind, cell)? };
        }
        nleaves += 1;
    }
    *header = nleaves.to_ne_bytes();
    Some(cap - tail.len())
}

fn take_group_bytes<const N: usize>(src: &mut &[u8]) -> Option<[u8; N]> {
    let (bytes, tail) = src.split_first_chunk()?;
    *src = tail;
    Some(*bytes)
}

fn decode_group_cell(src: &mut &[u8], kind: u32) -> Option<CSiftCell> {
    let flags = *src.split_off_first()?;
    let mut cell = CSiftCell {
        isnull: flags & 1 != 0,
        ..CSiftCell::default()
    };
    if flags & 4 != 0 {
        cell.tag = *src.split_off_first()?;
    }
    if flags & 2 != 0 {
        cell.xplen = u32::from_ne_bytes(take_group_bytes(src)?);
        cell.xp = src.split_off(..cell.xplen as usize)?.as_ptr().cast();
    } else if !cell.isnull {
        match kind {
            SIFT_CELL_INT => cell.i = i64::from_ne_bytes(take_group_bytes(src)?),
            SIFT_CELL_F8 => cell.f = f64::from_ne_bytes(take_group_bytes(src)?),
            _ => {
                cell.slen = u32::from_ne_bytes(take_group_bytes(src)?);
                cell.s = src.split_off(..cell.slen as usize)?.as_ptr().cast();
            }
        }
    }
    Some(cell)
}

unsafe fn group_payload(patch: &CSiftColDeltaPatch) -> &[u8] {
    unsafe {
        sift_pg_base::guard::opt_slice(patch.val_bits as usize as *const u8, patch.vlen as usize)
    }
}

fn walk_group(
    mut src: &[u8],
    mut visit: impl FnMut(
        u16,
        u32,
        bool,
        u32,
        u32,
        Option<&CSiftCell>,
    ) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    let Some(header) = take_group_bytes(&mut src) else {
        return Ok(());
    };
    for _ in 0..u16::from_ne_bytes(header) {
        let Some([a, b, k, e, w, x, y, z]) = take_group_bytes(&mut src) else {
            return Ok(());
        };
        let leaf = u16::from_ne_bytes([a, b]);
        let kind = u32::from(k);
        let count = u32::from_ne_bytes([w, x, y, z]);
        if e != 0 && count == 0 {
            visit(leaf, kind, true, 0, 0, None)?;
        }
        for j in 0..count {
            let Some(cell) = decode_group_cell(&mut src, kind) else {
                return Ok(());
            };
            visit(leaf, kind, e != 0, j, count, Some(&cell))?;
        }
    }
    Ok(())
}

/// FFI entrypoint for `sift_cdi_walk_group`.
///
/// # Safety
/// `p` must be a valid group-replace patch; `fn_ptr` valid; `err` valid or null.
pub unsafe fn sift_rs_cdi_walk_group(
    p: *const CSiftColDeltaPatch,
    fn_ptr: SiftCdGroupCellFn,
    ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let payload = unsafe { group_payload(&*p) };
    walk_group(payload, |leaf, kind, is_elem, j, count, cell| unsafe {
        sift_r3_cdi_group_cb_try(
            fn_ptr,
            leaf,
            kind,
            is_elem,
            j,
            count,
            cell.map_or(ptr::null(), ptr::from_ref),
            ctx,
        )
    })
}
