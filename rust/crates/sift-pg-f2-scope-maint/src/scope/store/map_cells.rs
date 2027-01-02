use super::map_rows::sift_scope_dict_code;
use crate::scope::store::over::core::{CSiftF2ScopeCell, CSiftMeasMask, CSiftScopeNewest, SIFT_SCOPE_MEAS_CAP};
use crate::scope::store::structs::ScopeHandle;
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::{HostMemCtx, HostRel};
#[repr(C)]
#[derive(Debug)]
pub struct CMapDispatch {
    bucket: [Cell<CSiftMeasMask>; 2 * SIFT_SCOPE_MEAS_CAP],
}
impl CMapDispatch {
    pub(super) const fn empty() -> Self {
        Self { bucket: [const { Cell::new(CSiftMeasMask::ZERO) }; 2 * SIFT_SCOPE_MEAS_CAP] }
    }
    pub(super) fn add(&self, bucket: usize, slot: u32) {
        let entry = &self.bucket[bucket];
        let mut mask = entry.get();
        mask.set(slot);
        entry.set(mask);
    }
    pub(super) fn candidates(&self, bucket: usize, slots: CSiftMeasMask) -> CSiftMeasMask {
        self.bucket[bucket].get().and(slots)
    }
}
pub use sift_pg_f2_storage::host::CSiftScopeMapMeasure;
#[derive(Clone, Copy, Default)]
pub(super) struct MapProjection<'a> {
    pub key: &'a [u8],
    pub val: i32,
    pub code: i32,
    pub column: usize,
}
pub use crate::abi::sift_types::CSiftStrCell;
pub use crate::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
const _: () = assert!(size_of::<CMapDispatch>() == 4096);
const _: () = assert!(size_of::<CSiftScopeMapMeasure>() == 88);

const _: () = assert!(size_of::<CSiftGranuleDict>() == 40);
const _: () = assert!(size_of::<CSiftStrCell>() == 16);

use super::pg::{
    sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_open_cols, sift_pg_granule_strs, sift_pg_w4_granule_tags,
};
use super::query_rt::sift_pg_preagg_gran_step as sift_f2b_hook_preagg_gran_step;
use super::query_rt::sift_pg_preagg_ngranules as sift_f2b_hook_preagg_ngranules;
pub(crate) use super::query_rt::sift_rs_f2b_map_part_code;
use super::structs::{CScopeParts, CScopeSlot};
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
pub(super) fn sift_f2s_map_local_codes(
    md: &CMapDispatch,
    gd: &CSiftGranuleDict,
    proj: &mut [MapProjection<'_>],
    slots: CSiftMeasMask,
) {
    unsafe {
        for j in slots.iter() {
            let pr = &mut proj[j as usize];
            let key = pr.key;
            let code = sift_scope_dict_code(gd.n, gd.off, gd.bytes, key);
            pr.code = code;
            if code >= 0 {
                let bucket = (code as u32) % (2 * SIFT_SCOPE_MEAS_CAP as u32);
                md.add(bucket as usize, j);
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f2b_map_accum_cells(
    rel: &HostRel,
    pp: *const c_void,
    cube: i32,
    dict_n: u32,
    counts: &mut [u64],
    inexact: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let ngran = sift_f2b_hook_preagg_ngranules(pp);
        let mut covered = false;
        for g in 0..ngran {
            crate::pg::check_interrupts()?;
            let has_cells = {
                let mut __ho_val = false;
                let output = &mut __ho_val;
                (sift_f2b_hook_preagg_gran_step(
                    rel,
                    &*pp,
                    cube,
                    g,
                    &mut counts[..dict_n as usize],
                    inexact,
                    &mut *output,
                ))
                .map(|()| __ho_val)
            }?;
            covered |= has_cells;
        }
        Ok(covered)
    }
}
pub(crate) struct CellBatch<'a> {
    pub rows: &'a [(usize, u32)],
    pub leaves: &'a [i32],
    pub cells: &'a mut [CSiftF2ScopeCell],
    pub out: &'a HostMemCtx,
}
pub(crate) fn read_cells<K: Ord + Copy>(
    name: &core::ffi::CStr,
    rows: impl Iterator<Item = (K, u32)>,
    leaves: &[i32],
    cells: &mut [CSiftF2ScopeCell],
    mut read: impl FnMut(K, CellBatch<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let mut order: Vec<_> = rows.enumerate().map(|(idx, (key, row))| (key, (idx, row))).collect();
    assert_eq!(cells.len(), order.len() * leaves.len());
    sift_host::sort::sort_by_key(&mut order, |r| r.0);
    let (cx, out) = super::create_temp_allocset(name)?;
    let mut selected = Vec::new();
    unsafe {
        let result = order.chunk_by(|a, b| a.0 == b.0).try_for_each(|group| {
            selected.clear();
            selected.extend(group.iter().map(|r| r.1));
            let _guard = PgMcxtGuard::switch(cx);
            read(group[0].0, CellBatch { rows: &selected, leaves, cells, out: sift_pg_base::pg::context(out) })?;
            drop(_guard);
            sift_pg_base::pg::mcxt::host_mcxt_reset(cx)
        });
        sift_pg_base::pg::mcxt::pg_mcxt_delete(cx.cast());
        result
    }
}
impl CellBatch<'_> {
    pub(crate) fn granule(self, p: &CScopeParts, s: &CScopeSlot, g: u32) -> Result<(), SiftError> {
        let Self { rows, leaves, cells, out } = self;
        unsafe {
            let part = s.open_part(p)?.as_ptr();
            let (view, n) = sift_pg_granule_open_cols(p.relation(), &mut *part, g, leaves)?;
            let schema = &*p.f2_store().schema;
            let mut iv: Vec<i64> = Vec::new();
            let mut fv: Vec<f64> = Vec::new();
            let mut sv: Vec<CSiftStrCell> = Vec::new();
            let mut nl: Vec<bool> = vec![false; n.max(1)];
            let mut tag: Vec<u8> = vec![0u8; n.max(1)];
            for (j, &leaf) in leaves.iter().enumerate() {
                let kind = i32::from((*schema.cols.add(leaf as usize)).store);
                let is_int = kind == i32::from(SIFT_COLS_INT);
                let is_flt = kind == i32::from(SIFT_COLS_F4) || kind == i32::from(SIFT_COLS_F8);
                let is_str = kind == i32::from(SIFT_COLS_STR);
                if is_int {
                    iv.resize(n.max(1), 0);
                    sift_pg_granule_ints(&view, leaf, iv.as_mut_ptr(), nl.as_mut_ptr())?;
                } else if is_flt {
                    fv.resize(n.max(1), 0.0);
                    sift_pg_granule_f8(&view, leaf, fv.as_mut_ptr(), nl.as_mut_ptr())?;
                } else {
                    sv.resize(n.max(1), CSiftStrCell::default());
                    sift_pg_granule_strs(&view, leaf, sv.as_mut_ptr())?;
                }
                sift_pg_w4_granule_tags(&view, leaf, tag.as_mut_ptr())?;
                for &(row_idx, row) in rows {
                    let r = row as usize;
                    let c = &mut cells[row_idx * leaves.len() + j];
                    let isnull = if is_str { sv[r].isnull } else { nl[r] };
                    *c = CSiftF2ScopeCell { i: 0, f: 0.0, s: ptr::null(), len: 0, isnull, tag: tag[r], pad: [0; 2] };
                    if isnull {
                        continue;
                    }
                    if is_int {
                        c.i = iv[r];
                    } else if is_flt {
                        c.f = fv[r];
                    } else {
                        let _guard = PgMcxtGuard::switch(out.as_ptr());
                        let copy = super::host_palloc(sv[r].len as usize + 1, true)?;
                        sift_pg_base::guard::copy_opt(sv[r].p.cast(), copy, sv[r].len as usize);
                        c.s = copy.cast();
                        c.len = sv[r].len;
                    }
                }
            }
            Ok(())
        }
    }
}
pub fn sift_rs_f2b_scope_cells(
    sc: &ScopeHandle,
    rows: &[CSiftScopeNewest],
    leaves: &[i32],
    cells: &mut [CSiftF2ScopeCell],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = &*sc.parts;
        read_cells(c"sift scope row cells", rows.iter().map(|r| (r.gidx, r.row_ord)), leaves, cells, |gidx, batch| {
            let (slot, g) = p.granule(gidx)?;
            batch.granule(p, slot, g)
        })
    }
}
