use super::map_rows::sift_scope_dict_code;
use crate::scope::store::over::core::{CSiftF2ScopeCell, CSiftMeasMask, CSiftScopeNewest, SIFT_SCOPE_MEAS_CAP};
use crate::scope::store::structs::ScopeHandle;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::{HostMemCtx, HostRel};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDispatch {
    pub bucket: [CSiftMeasMask; 2 * SIFT_SCOPE_MEAS_CAP],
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
pub(crate) use super::query_rt::sift_f2b_hook_allocset_create;
use super::query_rt::sift_pg_preagg_gran_step as sift_f2b_hook_preagg_gran_step;
use super::query_rt::sift_pg_preagg_ngranules as sift_f2b_hook_preagg_ngranules;
use super::query_rt::{
    sift_f2b_hook_copy_cstr_in, sift_f2b_hook_granule_decode_col, sift_f2b_hook_granule_open_for_cells,
    sift_f2b_hook_map_part_code_get, sift_f2b_hook_map_part_dict_code, sift_f2b_hook_scope_cells_run_group,
};
/* ---- 1. map_dispatch.c ---- */
pub(crate) unsafe fn sift_rs_f2b_map_part_code(
    p: &crate::scope::store::structs::CScopeParts,
    s: &crate::scope::store::structs::CScopeSlot,
    m: &CSiftScopeMapMeasure,
    key_leaf: i32,
) -> Result<i32, sift_host::SiftError> {
    unsafe {
        let slot = (*m).slot;
        let (mut known, mut code) = (false, -1i32);
        sift_f2b_hook_map_part_code_get(s, slot, &mut known, &mut code);
        if !known {
            code = sift_f2b_hook_map_part_dict_code(p, s, m, key_leaf)?;
        }
        Ok(code)
    }
}
pub(super) unsafe fn sift_f2s_map_local_codes(
    md: &mut CMapDispatch,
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
                md.bucket[bucket as usize].set(j);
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
                (sift_f2b_hook_preagg_gran_step(rel, pp, cube, g, dict_n, counts.as_mut_ptr(), inexact, output))
                    .map(|()| __ho_val)
            }?;
            covered |= has_cells;
        }
        Ok(covered)
    }
}
/* ---- 2. cells.c ---- */
pub(crate) unsafe fn sift_rs_f2b_granule_cells(
    p: &crate::scope::store::structs::CScopeParts,
    s: &crate::scope::store::structs::CScopeSlot,
    g: u32,
    rows: &[*const CSiftScopeNewest],
    nrows: i32,
    base: &[CSiftScopeNewest],
    leaves: &[i32],
    cells: &mut [CSiftF2ScopeCell],
    out_cx: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    let nleaves = leaves.len() as i32;
    unsafe {
        let mut v_buf = [0u64; 32]; // SiftGranuleView <= 256 bytes
        let gnrows = {
            let mut __ho_val = 0i32;
            let gnrows = &mut __ho_val;
            (sift_f2b_hook_granule_open_for_cells(p, s, g, leaves, gnrows, &mut *v_buf.as_mut_ptr().cast()))
                .map(|()| __ho_val)
        }?;
        let n = gnrows.max(0) as usize;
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
            } else if is_flt {
                fv.resize(n.max(1), 0.0);
            } else {
                sv.resize(n.max(1), CSiftStrCell::default());
            }
            sift_f2b_hook_granule_decode_col(
                v_buf.as_ptr() as *const c_void,
                leaf,
                kind,
                if is_int { iv.as_mut_ptr() } else { ptr::null_mut() },
                if is_flt { fv.as_mut_ptr() } else { ptr::null_mut() },
                if is_str { sv.as_mut_ptr() } else { ptr::null_mut() },
                &mut nl,
                &mut tag,
            )?;
            for &row_ptr in &rows[..nrows.max(0) as usize] {
                let r = (*row_ptr).row_ord as usize;
                let row_idx = row_ptr.offset_from(base.as_ptr()) as usize;
                let c = &mut cells[row_idx * (nleaves as usize) + j];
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
                    let copy = {
                        let mut __ho_val = ptr::null();
                        let output = &mut __ho_val;
                        (sift_f2b_hook_copy_cstr_in(out_cx, sv[r].p.cast(), sv[r].len, output)).map(|()| __ho_val)
                    }?;
                    c.s = copy;
                    c.len = sv[r].len;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2b_scope_cells(
    sc: &ScopeHandle,
    rows: &[CSiftScopeNewest],
    leaves: &[i32],
    cells: &mut [CSiftF2ScopeCell],
) -> Result<(), sift_host::SiftError> {
    assert_eq!(cells.len(), rows.len() * leaves.len());
    unsafe {
        let mut order: Vec<_> = rows.iter().map(ptr::from_ref).collect();
        sift_host::sort::sort_by_key(&mut order[..], |&ptr| (*ptr).gidx);
        let (cx, out_cx) = super::create_temp_allocset(c"sift scope row cells")?;
        let mut res = Ok(());
        for group in order.chunk_by(|a, b| (**a).gidx == (**b).gidx) {
            let r2 = sift_f2b_hook_scope_cells_run_group(
                sc,
                sift_pg_base::pg::context(cx),
                sift_pg_base::pg::context(out_cx),
                &group,
                rows,
                leaves,
                cells,
            );
            if r2.is_err() {
                res = r2;
                break;
            }
        }
        sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
        res
    }
}
