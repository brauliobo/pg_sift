pub mod patch;
pub(crate) mod remap;
use super::col_delta_overlay::CSiftColDeltaPatchIter;
use crate::f2::manifest::col_delta_batch::{
    sift_col_delta_decode_move, sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next,
};
use crate::f2::manifest::col_delta_types::{
    CSiftCell, CSiftColDeltaCol, CSiftColDeltaPatch, SIFT_CDENT_FLAG_HAS_TIME0, SIFT_CDENT_FLAG_HAS_TIME1,
    SIFT_CDENT_FLAG_LEAF_ADDR, SIFT_CDENT_FLAG_SUBXID, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR,
};
pub(super) use crate::f2::manifest::common::SIFT_CD_ATT_TID_REMAP;
use crate::f2::manifest::common::SIFT_CDENT_FLAG_TAG_BYTE;

use crate::f2::storage::compact::vacuum_vm::{sift_vm_dirty_overlaps, sift_vm_dirty_overlaps_bloom};
use core::cmp::Ordering;
use core::ffi::c_int;

pub(super) use sift_abi::col::SIFT_COLTAG_UNKNOWN;
pub(super) const SIFT_CD_REMAP_HASH_MIN: c_int = 16;
pub use crate::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
pub(super) use crate::f2::consts::SIFT_EXC_CLS_VALID;
pub use crate::f2::storage::abi::structs::{CColView, CSiftColSchema};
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
    pub(super) n: c_int,
    pub(super) slot: *mut CSiftCdRemap,
    pub(super) by_new: *mut CSiftCdRemap,
    pub(super) slot_ht: *mut u32,
    pub(super) new_ht: *mut u32,
    pub(super) ht_mask: u32,
    pub(super) nparts: c_int,
    pub(super) parts: *mut CSiftCdSummary,
    pub(super) ngrans: c_int,
    pub(super) grans: *mut CSiftCdSummary,
}
impl CSiftCdRemapMap {
    #[inline]
    pub fn slots(&self) -> &[CSiftCdRemap] {
        // SAFETY: `CSiftCdRemapMap` fields are private and initialized by `sift_rs_cd_remap_build`.
        unsafe { sift_pg_base::guard::opt_slice(self.slot, self.n.max(0) as usize) }
    }
    #[inline]
    pub fn by_new(&self) -> &[CSiftCdRemap] {
        // SAFETY: `CSiftCdRemapMap` fields are private and initialized by `sift_rs_cd_remap_build`.
        unsafe { sift_pg_base::guard::opt_slice(self.by_new, self.n.max(0) as usize) }
    }
}
pub use sift_pg_table::types::CVariantExcSummary as CSiftVariantExcSummary;
sift_pg_base::from_zeros!(CSiftCdSummary, CSiftCdRemapMap);
pub use sift_pg_table::types::SiftCdGroupCellFn;
#[inline]
fn patch_cell_cmp(a: &CSiftColDeltaPatch, b: &CSiftColDeltaPatch) -> Ordering {
    a.attnum.cmp(&b.attnum).then_with(|| a.row_ordinal.cmp(&b.row_ordinal))
}
pub unsafe fn patch_next<'a>(it: &mut CSiftColDeltaPatchIter) -> Option<&'a CSiftColDeltaPatch> {
    next_run(it).first()
}
pub(super) fn next_run<'a>(it: &mut CSiftColDeltaPatchIter) -> &'a [CSiftColDeltaPatch] {
    unsafe {
        if it.n == 1 {
            let start = it.at[0];
            if start == it.end[0] {
                return &[];
            }
            it.at[0] = start.add(1);
            return sift_pg_base::guard::opt_slice(start, it.end[0].offset_from(start) as usize);
        }
        let Some(best) = (0..it.n as usize)
            .filter(|&i| it.at[i] != it.end[i])
            .map(|i| &*it.at[i])
            .min_by(|a, b| patch_cell_cmp(a, b))
        else {
            return &[];
        };
        for i in 0..it.n as usize {
            if it.at[i] != it.end[i] && patch_cell_cmp(&*it.at[i], best) == Ordering::Equal {
                it.at[i] = it.at[i].add(1);
            }
        }
        core::slice::from_ref(best)
    }
}
/* ---- records ---- */
use super::col_delta_diff::{CSiftF2LeafDiff, ShredCells};
pub(crate) fn sift_cdi_prepare(
    cols: &mut [CSiftColDeltaCol; SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR],
    flags_out: &mut u8,
    subxid: bool,
    time_cols: &[c_int],
    new_tid: u64,
    kinds: &[i32],
    leaves: &CSiftF2LeafDiff,
    key_absent: &[bool],
) -> c_int {
    let nleaf = leaves.nchanged;
    if nleaf < 0 || (nleaf as usize) + 1 > SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR {
        return 0;
    }
    let mut flags = SIFT_CDENT_FLAG_LEAF_ADDR | if subxid { SIFT_CDENT_FLAG_SUBXID } else { 0 };
    let mut n = 0usize;
    let tid_cell = CSiftCell { i: new_tid as i64, ..CSiftCell::default() };
    cols[n] = CSiftColDeltaCol {
        attnum: SIFT_CD_ATT_TID_REMAP,
        kind: SIFT_CELL_INT,
        cell: tid_cell,
        key_absent: false,
        group_replace: false,
    };
    n += 1;
    for i in 0..nleaf as usize {
        let gr = leaves.group_replace[i];
        let (lf, c) = (leaves.leaf[i], leaves.cell[i]);
        if time_cols[0] == i32::from(lf) + 1 {
            flags |= SIFT_CDENT_FLAG_HAS_TIME0;
        }
        if time_cols[1] == i32::from(lf) + 1 {
            flags |= SIFT_CDENT_FLAG_HAS_TIME1;
        }
        let ka = !gr && key_absent[i];
        cols[n] = CSiftColDeltaCol {
            attnum: lf + 1,
            kind: if gr { SIFT_CELL_STR } else { kinds[lf as usize] as u32 },
            cell: c,
            key_absent: ka,
            group_replace: gr,
        };
        n += 1;
        if !gr && c.tag != 0 {
            flags |= SIFT_CDENT_FLAG_TAG_BYTE;
        }
    }
    *flags_out = flags;
    n as i32
}
fn put_bytes(dst: &mut &mut [u8], bytes: &[u8]) -> Option<()> {
    dst.split_off_mut(..bytes.len())?.copy_from_slice(bytes);
    Some(())
}
fn put_group_cell(dst: &mut &mut [u8], kind: u32, c: &CSiftCell) -> Option<()> {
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
        slot.copy_from_slice(unsafe { sift_pg_base::guard::opt_slice(data.cast(), slot.len()) });
    }
    Some(())
}
pub(crate) fn sift_cdi_encode_group(
    dst: &mut [u8],
    cols: &[sift_pg_table::types::CColDef],
    kinds: &[u32],
    parent: &[i16],
    attno: c_int,
    row: &ShredCells<'_>,
) -> Option<usize> {
    unsafe {
        let cap = dst.len();
        let (header, mut tail) = dst.split_first_chunk_mut::<2>()?;
        let mut nleaves = 0u16;
        let fields = cols.iter().zip(kinds).zip(parent);
        for (c, (((col, &kind), &pcol), (cell, &elements))) in
            fields.zip(row.cells.iter().zip(row.elements)).enumerate()
        {
            if c_int::from(col.attno) != attno {
                continue;
            }
            let cells = if pcol >= 0 {
                let pc = row.cells.get(pcol as usize)?;
                let count = if pc.isnull { 0 } else { pc.i as u32 };
                sift_pg_base::guard::opt_slice(elements, count as usize)
            } else {
                core::slice::from_ref(cell)
            };
            let [a, b] = (c as u16).to_ne_bytes();
            let [w, x, y, z] = (cells.len() as u32).to_ne_bytes();
            put_bytes(&mut tail, &[a, b, kind as u8, u8::from(pcol >= 0), w, x, y, z])?;
            for cell in cells {
                put_group_cell(&mut tail, kind, cell)?;
            }
            nleaves += 1;
        }
        *header = nleaves.to_ne_bytes();
        Some(cap - tail.len())
    }
}
fn take_group_bytes<const N: usize>(src: &mut &[u8]) -> Option<[u8; N]> {
    let (bytes, tail) = src.split_first_chunk()?;
    *src = tail;
    Some(*bytes)
}
fn decode_group_cell(src: &mut &[u8], kind: u32) -> Option<CSiftCell> {
    let flags = *src.split_off_first()?;
    let mut cell = CSiftCell { isnull: flags & 1 != 0, ..CSiftCell::default() };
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
fn group_payload(patch: &CSiftColDeltaPatch) -> &[u8] {
    unsafe { sift_pg_base::guard::opt_slice(patch.val_bits as usize as *const u8, patch.vlen as usize) }
}
pub fn sift_rs_cdi_walk_group(
    patch: &CSiftColDeltaPatch,
    mut visit: impl FnMut(u16, u32, bool, u32, u32, Option<&CSiftCell>) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    let mut src = group_payload(patch);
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
