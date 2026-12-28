use super::map_rows::sift_scope_dict_code;
use crate::scope::store::over::core::{
    CSiftF2ScopeCell, CSiftMeasMask, CSiftScopeNewest, SIFT_SCOPE_MEAS_CAP,
};
use crate::scope::store::pg::abs::rowbuf::SiftPgPreaggGranStepArgs;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapDispatch {
    pub bucket: [CSiftMeasMask; 2 * SIFT_SCOPE_MEAS_CAP],
}
pub use sift_pg_f2_storage::host::CSiftScopeMapMeasure;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMapProjection {
    pub m: *const CSiftScopeMapMeasure,
    pub val: c_int,
    pub code: i32,
    pub key_len: u32,
    pub pad: u32,
    pub out: *mut i64,
    pub out_null: *mut u8,
    pub values: *const i64,
    pub nulls: *const bool,
}
pub use crate::abi::sift_types::CSiftStrCell;
pub use crate::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
const _: () = assert!(size_of::<CMapDispatch>() == 4096);
const _: () = assert!(size_of::<CSiftScopeMapMeasure>() == 88);
const _: () = assert!(size_of::<CSiftMapProjection>() == 56);
const _: () = assert!(size_of::<CSiftGranuleDict>() == 40);
const _: () = assert!(size_of::<CSiftStrCell>() == 16);
pub(crate) use super::query_rt::sift_f2b_hook_allocset_create;
use super::query_rt::sift_pg_preagg_gran_step as sift_f2b_hook_preagg_gran_step;
use super::query_rt::sift_pg_preagg_ngranules as sift_f2b_hook_preagg_ngranules;
use super::query_rt::{
    SiftF2bHookGranuleDecodeColArgs, SiftF2bHookGranuleOpenForCellsArgs,
    SiftF2bHookScopeCellsRunGroupArgs, sift_f2b_hook_copy_cstr_in,
    sift_f2b_hook_granule_decode_col, sift_f2b_hook_granule_open_for_cells,
    sift_f2b_hook_leaf_store_kind, sift_f2b_hook_map_part_code_get,
    sift_f2b_hook_map_part_dict_code, sift_f2b_hook_map_strings_get_or_init,
    sift_f2b_hook_scope_cells_run_group, sift_f2b_hook_string_bucket,
};
pub use crate::pg::externs::sift_host_pg_mcxt_delete;
/* ---- 1. map_dispatch.c ---- */
pub unsafe fn sift_rs_f2b_map_strings(
    p: *mut crate::scope::store::structs::CScopeParts,
    out: &mut *const CMapDispatch,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut existing, mut n, mut entries) = (ptr::null(), 0i32, ptr::null());
        let alloc = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_f2b_hook_map_strings_get_or_init(
                p,
                &mut existing,
                &mut n,
                &mut entries,
                output,
                eb,
            )
        })?;
        if !existing.is_null() {
            *out = existing;
            return Ok(());
        }
        let md = &mut *alloc;
        for m in sift_pg_base::guard::opt_slice(entries, n.max(0) as usize) {
            let key_len = m.key.iter().position(|&b| b == 0).unwrap_or(m.key.len());
            let b = sift_f2b_hook_string_bucket(m.key.as_ptr() as *const c_char, key_len as u32)
                as usize;
            md.bucket[b].set(u32::from(m.slot));
        }
        *out = alloc as *const CMapDispatch;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2b_map_part_code(
    p: *mut crate::scope::store::structs::CScopeParts,
    s: *mut c_void,
    m: *const CSiftScopeMapMeasure,
    key_leaf: i32,
    code_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let slot = (*m).slot;
        let (mut known, mut code) = (false, -1i32);
        sift_f2b_hook_map_part_code_get(s.cast(), slot, &mut known, &mut code);
        if !known {
            sift_pg_base::host_result!(sift_f2b_hook_map_part_dict_code(
                p,
                s.cast(),
                m,
                key_leaf,
                &mut code
            ))?;
        }
        *code_out = code;
        Ok(())
    }
}
pub unsafe fn sift_f2s_map_local_codes(
    md: &mut CMapDispatch,
    gd: &CSiftGranuleDict,
    proj: *mut CSiftMapProjection,
    slots: CSiftMeasMask,
) {
    unsafe {
        for j in slots.iter() {
            let pr = &mut *proj.add(j as usize);
            let key_ptr = { (*pr.m).key.as_ptr() as *const c_char };
            let code = sift_scope_dict_code(gd.n, gd.off, gd.bytes, key_ptr);
            pr.code = code;
            if code >= 0 {
                let bucket = (code as u32) % (2 * SIFT_SCOPE_MEAS_CAP as u32);
                md.bucket[bucket as usize].set(j);
            }
        }
    }
}
pub unsafe fn sift_rs_f2b_map_accum_cells(
    rel: *mut HostRel,
    pp: *const c_void,
    cube: i32,
    dict_n: u32,
    counts: *mut u64,
    inexact: &mut bool,
    covered_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ngran = sift_f2b_hook_preagg_ngranules(pp);
        let mut covered = false;
        for g in 0..ngran {
            crate::pg::check_interrupts()?;
            let has_cells = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_f2b_hook_preagg_gran_step(SiftPgPreaggGranStepArgs {
                    rel,
                    pp,
                    cube,
                    g,
                    dict_n,
                    counts,
                    inexact,
                    has_cells: output,
                    err: eb,
                })
            })?;
            covered |= has_cells;
        }
        *covered_out = covered;
        Ok(())
    }
}
/* ---- 2. cells.c ---- */
#[derive(Debug)]
pub struct SiftRsF2bGranuleCellsArgs {
    pub p: *mut crate::scope::store::structs::CScopeParts,
    pub s: *mut c_void,
    pub g: u32,
    pub rows: *const *const CSiftScopeNewest,
    pub nrows: i32,
    pub base: *const CSiftScopeNewest,
    pub leaves: *const i32,
    pub nleaves: i32,
    pub cells: *mut CSiftF2ScopeCell,
    pub out_cx: *mut HostMemCtx,
}
pub unsafe fn sift_rs_f2b_granule_cells(
    SiftRsF2bGranuleCellsArgs {
        p,
        s,
        g,
        rows,
        nrows,
        base,
        leaves,
        nleaves,
        cells,
        out_cx,
    }: SiftRsF2bGranuleCellsArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut v_buf = [0u64; 32]; // SiftGranuleView <= 256 bytes
        let gnrows = sift_pg_base::guard::host_out(0i32, |gnrows, eb| {
            sift_f2b_hook_granule_open_for_cells(SiftF2bHookGranuleOpenForCellsArgs {
                p_ptr: p,
                s_ptr: s,
                g,
                leaves,
                nleaves,
                nrows_out: gnrows,
                v_buf: v_buf.as_mut_ptr().cast(),
                err: eb,
            })
        })?;
        let n = gnrows.max(0) as usize;
        let mut iv: Vec<i64> = Vec::new();
        let mut fv: Vec<f64> = Vec::new();
        let mut sv: Vec<CSiftStrCell> = Vec::new();
        let mut nl: Vec<bool> = vec![false; n.max(1)];
        let mut tag: Vec<u8> = vec![0u8; n.max(1)];
        for (j, &leaf) in sift_pg_base::guard::opt_slice(leaves, nleaves.max(0) as usize)
            .iter()
            .enumerate()
        {
            let kind = sift_pg_base::guard::host_out(0i32, |output, eb| {
                sift_f2b_hook_leaf_store_kind(p, leaf, output, eb)
            })?;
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
            sift_pg_base::guard::call_host(|__err| {
                sift_f2b_hook_granule_decode_col(SiftF2bHookGranuleDecodeColArgs {
                    v_buf: v_buf.as_ptr() as *const c_void,
                    leaf,
                    _kind: kind,
                    iv: if is_int {
                        iv.as_mut_ptr()
                    } else {
                        ptr::null_mut()
                    },
                    fv: if is_flt {
                        fv.as_mut_ptr()
                    } else {
                        ptr::null_mut()
                    },
                    sv: if is_str {
                        sv.as_mut_ptr()
                    } else {
                        ptr::null_mut()
                    },
                    nl: nl.as_mut_ptr(),
                    tag: tag.as_mut_ptr(),
                    err: __err,
                })
            })?;
            for &row_ptr in sift_pg_base::guard::opt_slice(rows, nrows.max(0) as usize) {
                let r = (*row_ptr).row_ord as usize;
                let row_idx = row_ptr.offset_from(base) as usize;
                let c = &mut *cells.add(row_idx * (nleaves as usize) + j);
                let isnull = if is_str { sv[r].isnull } else { nl[r] };
                *c = CSiftF2ScopeCell {
                    i: 0,
                    f: 0.0,
                    s: ptr::null(),
                    len: 0,
                    isnull,
                    tag: tag[r],
                    pad: [0; 2],
                };
                if isnull {
                    continue;
                }
                if is_int {
                    c.i = iv[r];
                } else if is_flt {
                    c.f = fv[r];
                } else {
                    let copy = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                        sift_f2b_hook_copy_cstr_in(out_cx, sv[r].p.cast(), sv[r].len, output, eb)
                    })?;
                    c.s = copy;
                    c.len = sv[r].len;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2b_scope_cells(
    sc: *mut sift_abi::HostScope,
    rows: *const CSiftScopeNewest,
    nrows: i32,
    leaves: *const i32,
    nleaves: i32,
    cells: *mut CSiftF2ScopeCell,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = nrows.max(0) as usize;
        let mut order: Vec<*const CSiftScopeNewest> = Vec::with_capacity(n);
        for k in 0..n {
            order.push(rows.add(k));
        }
        sift_host::sort::sort_by_key(&mut order[..], |&ptr| (*ptr).gidx);
        let (cx, out_cx) = super::create_temp_allocset(c"sift scope row cells")?;
        let mut res = Ok(());
        let mut k = 0usize;
        while k < n {
            let gidx = (*order[k]).gidx;
            let mut e = k + 1;
            while e < n {
                if (*order[e]).gidx != gidx {
                    break;
                }
                e += 1;
            }
            let r2 = sift_pg_base::guard::call_host(|__err| {
                sift_f2b_hook_scope_cells_run_group(SiftF2bHookScopeCellsRunGroupArgs {
                    sc_ptr: sc.cast(),
                    cx,
                    out_cx,
                    ord: order.as_ptr().add(k),
                    cnt: (e - k) as i32,
                    rows,
                    leaves,
                    nl: nleaves,
                    cells,
                    err: __err,
                })
            });
            if r2.is_err() {
                res = r2;
                break;
            }
            k = e;
        }
        let mut eb = SiftErrBuf::uninit_header();
        let _ = sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr());
        res
    }
}
