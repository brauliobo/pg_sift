//! C-ABI FFI cutover for `src/col/f2/agg/preagg_live_elem.c` (`col/f2/agg/preagg_live_int.h`):
//! Live col-delta element-cube replay (`sift_preagg_elem_patch_matches_group`,
//! `sift_preagg_elem_live_replay_row`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use crate::agg_core::exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2_source::{err_failed, finish_out};
use crate::f2e_f2agg_ffi::host_realloc_ptr;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH,
    SIFT_PREAGG_MAX_DIMS,
};
use crate::f2e_f2agg_ffi::preagg_live_ffi::sift_preagg_live_dim_transform;
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::f2e_f2agg_ffi::sink_ext_image::CSiftStrCell;
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_PDIM_NULLFLAG,
};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::agg::consts::SIFT_PDIM_DATE_YEAR;
use crate::f2::agg::consts::SIFT_PDIM_TS_DAY;
use crate::f2::agg::consts::SIFT_PMEAS_F8;
use crate::f2::agg::consts::SIFT_PMEAS_INT64;
use crate::f2::agg::consts::SIFT_PMEAS_NUM64;
use crate::f2::storage::abi::consts::SIFT_PMEAS_F4;

#[inline]
const fn preagg_trunc_stride(kind: u8) -> i64 {
    const STRIDES: [i64; 7] = [86_400_000_000, -1, 60_000_000, 3_600_000_000, -2, -3, -4];
    if kind >= SIFT_PDIM_TS_DAY && kind <= SIFT_PDIM_DATE_YEAR {
        STRIDES[(kind - SIFT_PDIM_TS_DAY) as usize % STRIDES.len()]
    } else {
        0
    }
}

/// C-ABI prefix of `SiftPreaggGran` (`col/f2/preagg/v2_read.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggGranPrefix {
    pub ncells: u32,
    pub cells: *mut c_void,
}

#[derive(Default)]
struct ElemPatchLeaf {
    cnt: u32,
    present: bool,
    kind: u32,
    isnull: Vec<bool>,
    i: Vec<i64>,
    f: Vec<f64>,
    s: Vec<*const c_char>,
    slen: Vec<u32>,
}

struct ElemPatchRowCtx {
    schema: *const SiftColSchema,
    parent: c_int,
    leaves: Vec<ElemPatchLeaf>,
    elem_count: u32,
    has_elem: bool,
}

struct MatchGroupCtx {
    schema: *const SiftColSchema,
    parent: c_int,
    matched: bool,
}

use crate::f2::agg::compat::f2_source::pg_bridge_b::{
    sift_r3_pg_live_elem_enum_add, sift_r3_pg_live_elem_finish_facts,
    sift_r3_pg_live_elem_is_group_replace, sift_r3_pg_live_elem_meas_add_f8,
    sift_r3_pg_live_elem_meas_add_i64, sift_r3_pg_live_elem_pag_cell_size,
    sift_r3_pg_live_elem_part_ncols, sift_r3_pg_live_elem_point_int,
    sift_r3_pg_live_elem_point_str, sift_r3_pg_live_elem_walk_group,
    sift_r3_pg_live_elem_walk_row_patches,
};

unsafe fn elem_cube_parent(o: &CSiftF2GranOffer, cd: &CSiftPreaggCubeDesc) -> c_int {
    if o.schema.is_null() {
        return -1;
    }
    // SAFETY: `o.schema` is valid.
    let sch = unsafe { &*o.schema.cast::<SiftColSchema>() };
    let cols = sch.cols.cast::<SiftColDef>();
    let mut parent = -1i32;
    for d in 0..usize::from(cd.ndims) {
        let leaf = i32::from(cd.dim_leaf[d]);
        if leaf >= 0 && leaf < sch.ncols {
            // SAFETY: `leaf < sch.ncols`.
            let p = unsafe { (*cols.add(leaf as usize)).parent };
            if p >= 0 {
                parent = i32::from(p);
            }
        }
    }
    for m in 0..usize::from(cd.nmeasures) {
        let leaf = i32::from(cd.meas_leaf[m]);
        if leaf >= 0 && leaf < sch.ncols {
            // SAFETY: `leaf < sch.ncols`.
            let p = unsafe { (*cols.add(leaf as usize)).parent };
            if p >= 0 {
                parent = i32::from(p);
            }
        }
    }
    parent
}

unsafe extern "C" fn match_group_cb(
    leaf_idx: u16,
    _kind: u32,
    is_elem: bool,
    _elem_idx: u32,
    _elem_count: u32,
    _cell: *const CSiftCell,
    ctx: *mut c_void,
) {
    // SAFETY: `ctx` points to a live `MatchGroupCtx`.
    let mc = unsafe { &mut *ctx.cast::<MatchGroupCtx>() };
    if !is_elem || mc.matched || mc.schema.is_null() {
        return;
    }
    // SAFETY: `mc.schema` is valid.
    let sch = unsafe { &*mc.schema };
    if i32::from(leaf_idx) < sch.ncols {
        // SAFETY: `leaf_idx < sch.ncols`.
        let par = unsafe { (*sch.cols.cast::<SiftColDef>().add(usize::from(leaf_idx))).parent };
        if i32::from(par) == mc.parent {
            mc.matched = true;
        }
    }
}

/// Rust worker behind `sift_preagg_elem_patch_matches_group` (`preagg_live_elem.c`).
///
/// # Safety
/// Pointers must be valid.
pub(crate) unsafe extern "C" fn sift_r3_rs_preagg_elem_patch_matches_group(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    p: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = (|| -> bool {
        if o.is_null() || cd.is_null() || p.is_null() {
            return false;
        }
        // SAFETY: checks `SIFT_CDCOL_GROUP_REPLACE` flag.
        if unsafe { !sift_r3_pg_live_elem_is_group_replace(p) } {
            return false;
        }
        // SAFETY: `o` and `cd` are valid.
        let parent = unsafe { elem_cube_parent(&*o, &*cd) };
        if parent < 0 {
            return false;
        }
        let mut mc = MatchGroupCtx {
            // SAFETY: `o` is valid.
            schema: unsafe { (*o).schema.cast::<SiftColSchema>() },
            parent,
            matched: false,
        };
        // SAFETY: walks group patch cells via guarded hook.
        unsafe {
            sift_r3_pg_live_elem_walk_group(
                p,
                match_group_cb,
                ptr::addr_of_mut!(mc).cast::<c_void>(),
                err,
            );
        }
        !err_failed(err) && mc.matched
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

unsafe extern "C" fn collect_row_cb(
    leaf_idx: u16,
    kind: u32,
    is_elem: bool,
    elem_idx: u32,
    elem_count: u32,
    cell: *const CSiftCell,
    ctx: *mut c_void,
) {
    // SAFETY: `ctx` points to a live `ElemPatchRowCtx`.
    let pc = unsafe { &mut *ctx.cast::<ElemPatchRowCtx>() };
    let lidx = usize::from(leaf_idx);
    if lidx >= pc.leaves.len() || cell.is_null() {
        return;
    }
    let slot: usize;
    if is_elem {
        if pc.schema.is_null() {
            return;
        }
        // SAFETY: `pc.schema` is valid.
        let sch = unsafe { &*pc.schema };
        if i32::from(leaf_idx) >= sch.ncols {
            return;
        }
        // SAFETY: `leaf_idx < sch.ncols`.
        let par = unsafe { (*sch.cols.cast::<SiftColDef>().add(lidx)).parent };
        if i32::from(par) != pc.parent {
            return;
        }
        pc.has_elem = true;
        pc.elem_count = elem_count;
        let lf = &mut pc.leaves[lidx];
        let need = elem_count as usize;
        if lf.isnull.len() < need {
            lf.kind = kind;
            lf.isnull.resize(need, false);
            if kind == SIFT_CELL_INT {
                lf.i.resize(need, 0);
            } else if kind == SIFT_CELL_F8 {
                lf.f.resize(need, 0.0);
            } else {
                lf.s.resize(need, ptr::null());
                lf.slen.resize(need, 0);
            }
        }
        if elem_idx >= elem_count {
            return;
        }
        lf.cnt = elem_count;
        slot = elem_idx as usize;
    } else {
        let lf = &mut pc.leaves[lidx];
        if lf.isnull.is_empty() {
            lf.kind = kind;
            lf.isnull.resize(1, false);
            if kind == SIFT_CELL_INT {
                lf.i.resize(1, 0);
            } else if kind == SIFT_CELL_F8 {
                lf.f.resize(1, 0.0);
            } else {
                lf.s.resize(1, ptr::null());
                lf.slen.resize(1, 0);
            }
        }
        lf.cnt = 1;
        slot = 0;
    }
    let lf = &mut pc.leaves[lidx];
    // SAFETY: `cell` is valid.
    let c = unsafe { &*cell };
    lf.present = true;
    lf.isnull[slot] = c.isnull;
    if !c.isnull {
        if kind == SIFT_CELL_INT {
            lf.i[slot] = c.i;
        } else if kind == SIFT_CELL_F8 {
            lf.f[slot] = c.f;
        } else {
            lf.s[slot] = c.s;
            lf.slen[slot] = c.slen;
        }
    }
}

unsafe fn dict_code(kd: *const CSiftKeyDict, bytes: *const c_char, len: u32) -> Option<i64> {
    if kd.is_null() {
        return None;
    }
    // SAFETY: `kd` is valid.
    let d = unsafe { &(*kd).d };
    if d.off.is_null() || d.bytes.is_null() {
        return None;
    }
    let needle = if len == 0 || bytes.is_null() {
        &[][..]
    } else {
        // SAFETY: `bytes` has `len` bytes.
        unsafe { slice::from_raw_parts(bytes.cast::<u8>(), len as usize) }
    };
    for c in 0..d.n as usize {
        // SAFETY: `c + 1 <= d.n`.
        let off = unsafe { *d.off.add(c) };
        // SAFETY: `c + 1 <= d.n`.
        let next = unsafe { *d.off.add(c + 1) };
        if next - off == len {
            let entry = if len == 0 {
                &[][..]
            } else {
                // SAFETY: `off..next` within `d.bytes`.
                unsafe {
                    slice::from_raw_parts(d.bytes.add(off as usize).cast::<u8>(), len as usize)
                }
            };
            if entry == needle {
                return Some(c as i64);
            }
        }
    }
    None
}

unsafe fn find_or_add_group(
    cd: &CSiftPreaggCubeDesc,
    csize: usize,
    gran: &mut CSiftPreaggGranPrefix,
    cap: &mut u32,
    nullmask: u16,
    key: &[i64; SIFT_PREAGG_MAX_DIMS],
) -> (*mut CSiftPreaggGroupHdr, u32) {
    let nd = usize::from(cd.ndims);
    for c in 0..gran.ncells as usize {
        // SAFETY: `c < gran.ncells`.
        let grp = unsafe {
            gran.cells
                .cast::<u8>()
                .add(c * csize)
                .cast::<CSiftPreaggGroupHdr>()
        };
        // SAFETY: `grp` is valid.
        let gr = unsafe { &*grp };
        if gr.dim_null_mask == nullmask && gr.keys[..nd] == key[..nd] {
            return (grp, c as u32);
        }
    }
    if gran.ncells >= *cap {
        let new_cap = (gran.ncells + 1).max(if *cap != 0 { *cap * 2 } else { 16 });
        // SAFETY: grows `gran.cells` via non-throwing host realloc.
        let new_ptr = unsafe { host_realloc_ptr(gran.cells, (new_cap as usize) * csize) };
        if new_ptr.is_null() {
            return (ptr::null_mut(), 0);
        }
        gran.cells = new_ptr;
        *cap = new_cap;
    }
    let idx = gran.ncells;
    gran.ncells += 1;
    // SAFETY: `idx < *cap`.
    let grp = unsafe {
        gran.cells
            .cast::<u8>()
            .add((idx as usize) * csize)
            .cast::<CSiftPreaggGroupHdr>()
    };
    // SAFETY: zeroes new group slot and initializes keys.
    unsafe {
        ptr::write_bytes(grp.cast::<u8>(), 0, csize);
        (*grp).dim_null_mask = nullmask;
        ptr::copy_nonoverlapping(key.as_ptr(), (*grp).keys.as_mut_ptr(), nd);
    }
    (grp, idx)
}

/// Rust worker behind `sift_preagg_elem_live_replay_row` (`preagg_live_elem.c`).
///
/// # Safety
/// Pointers must be valid.
pub(crate) unsafe extern "C" fn sift_r3_rs_preagg_elem_live_replay_row(
    o: *const CSiftF2GranOffer,
    v: *const c_void,
    cd_ptr: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    gran_ptr: *mut CSiftPreaggGranPrefix,
    cell_cap: *mut u32,
    row: u16,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = (|| -> bool {
        // SAFETY: `o`, `cd_ptr`, `gran_ptr`, `cell_cap` are valid.
        let offer = unsafe { &*o };
        // SAFETY: `cd_ptr` is valid.
        let cd = unsafe { &*cd_ptr };
        // SAFETY: `gran_ptr` is valid.
        let gran = unsafe { &mut *gran_ptr };
        // SAFETY: `cell_cap` is valid.
        let cap = unsafe { &mut *cell_cap };
        // SAFETY: reads `o->part->hdr.ncols`.
        let ncols = unsafe { sift_r3_pg_live_elem_part_ncols(o) }.max(0) as usize;
        let per_fact = (cd.flags & SIFT_PCUBE_PER_FACT) != 0;
        // SAFETY: determines target array parent leaf.
        let target_parent = unsafe { elem_cube_parent(offer, cd) };
        let mut leaves: Vec<ElemPatchLeaf> = Vec::with_capacity(ncols);
        for _ in 0..ncols {
            leaves.push(ElemPatchLeaf::default());
        }
        let mut pctx = ElemPatchRowCtx {
            schema: offer.schema.cast::<SiftColSchema>(),
            parent: target_parent,
            leaves,
            elem_count: 0,
            has_elem: false,
        };
        // SAFETY: walks matching row patches via guarded hook.
        unsafe {
            sift_r3_pg_live_elem_walk_row_patches(
                o,
                cd_ptr,
                row,
                collect_row_cb,
                ptr::addr_of_mut!(pctx).cast::<c_void>(),
                err,
            );
        }
        if err_failed(err) {
            return false;
        }
        if !pctx.has_elem {
            return true;
        }
        // SAFETY: reads cell stride in `gran.cells`.
        let csize = unsafe { sift_r3_pg_live_elem_pag_cell_size(cd_ptr) } as usize;
        let sch_opt = if offer.schema.is_null() {
            None
        } else {
            // SAFETY: `offer.schema` is valid.
            Some(unsafe { &*offer.schema.cast::<SiftColSchema>() })
        };
        let is_elem_leaf = |leaf: usize| -> bool {
            if let Some(sch) = sch_opt
                && (leaf as c_int) < sch.ncols
            {
                // SAFETY: `leaf < sch.ncols`.
                return i32::from(unsafe { (*sch.cols.cast::<SiftColDef>().add(leaf)).parent })
                    == target_parent;
            }
            false
        };

        let mut rfa: Vec<(u32, [u64; 80])> = Vec::new();
        let nelem = pctx.elem_count as usize;
        for e in 0..nelem {
            let mut key = [0i64; SIFT_PREAGG_MAX_DIMS];
            let mut nullmask = 0u16;
            for (d, key_d) in key.iter_mut().enumerate().take(usize::from(cd.ndims)) {
                let leaf = cd.dim_leaf[d] as usize;
                let lf = &pctx.leaves[leaf];
                let dk = cd.dim_kind[d];
                let mut isnull = false;
                let mut val = 0i64;
                if lf.present {
                    let idx = if is_elem_leaf(leaf) { e } else { 0 };
                    isnull = lf.isnull[idx];
                    if !isnull {
                        if dk == SIFT_PDIM_DICT32 {
                            let kd = if dicts.is_null() {
                                ptr::null()
                            } else {
                                // SAFETY: `d < cd.ndims`.
                                unsafe { dicts.add(d) }
                            };
                            if lf.kind != SIFT_CELL_STR {
                                return false;
                            }
                            // SAFETY: looks up string in dictionary.
                            let Some(code) = (unsafe { dict_code(kd, lf.s[idx], lf.slen[idx]) })
                            else {
                                return false;
                            };
                            val = code;
                        } else if lf.kind == SIFT_CELL_INT {
                            val = lf.i[idx];
                        } else {
                            return false;
                        }
                    }
                } else if dk == SIFT_PDIM_DICT32 {
                    let mut sc = CSiftStrCell {
                        p: ptr::null(),
                        len: 0,
                        isnull: true,
                    };
                    // SAFETY: guarded point string decode.
                    unsafe { sift_r3_pg_live_elem_point_str(v, leaf as c_int, row, &mut sc, err) };
                    if err_failed(err) {
                        return false;
                    }
                    isnull = sc.isnull;
                    if !isnull {
                        let kd = if dicts.is_null() {
                            ptr::null()
                        } else {
                            // SAFETY: `d < cd.ndims`.
                            unsafe { dicts.add(d) }
                        };
                        // SAFETY: looks up string in dictionary.
                        let Some(code) = (unsafe { dict_code(kd, sc.p, sc.len) }) else {
                            return false;
                        };
                        val = code;
                    }
                } else if dk == SIFT_PDIM_INT64
                    || dk == SIFT_PDIM_NULLFLAG
                    || dk == SIFT_PDIM_MONTH
                    || preagg_trunc_stride(dk) != 0
                {
                    // SAFETY: guarded point integer decode.
                    unsafe {
                        sift_r3_pg_live_elem_point_int(
                            v,
                            leaf as c_int,
                            row,
                            &mut val,
                            &mut isnull,
                            err,
                        );
                    }
                    if err_failed(err) {
                        return false;
                    }
                } else {
                    return false;
                }
                // SAFETY: applies calendar/nullflag dim transform.
                if unsafe { !sift_preagg_live_dim_transform(u32::from(dk), &mut val, &mut isnull) }
                {
                    return false;
                }
                if isnull {
                    nullmask |= 1u16 << d;
                } else {
                    *key_d = val;
                }
            }

            // SAFETY: finds or creates group cell in `gran.cells`.
            let (grp, cell_idx) =
                unsafe { find_or_add_group(cd, csize, gran, cap, nullmask, &key) };
            if grp.is_null() {
                return false;
            }
            // SAFETY: increments `grp->row_count`.
            unsafe { (*grp).row_count += 1 };

            let mut eslot = -1i32;
            if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
                let leaf = cd.enum_leaf as usize;
                let lf = &pctx.leaves[leaf];
                let mut ep: *const c_char = ptr::null();
                let mut elen = 0u32;
                let mut have = false;
                if lf.present {
                    let idx = if is_elem_leaf(leaf) { e } else { 0 };
                    if !lf.isnull[idx] {
                        if lf.kind != SIFT_CELL_STR {
                            return false;
                        }
                        ep = lf.s[idx];
                        elen = lf.slen[idx];
                        have = true;
                    }
                } else {
                    let mut sc = CSiftStrCell {
                        p: ptr::null(),
                        len: 0,
                        isnull: true,
                    };
                    // SAFETY: guarded point string decode.
                    unsafe { sift_r3_pg_live_elem_point_str(v, leaf as c_int, row, &mut sc, err) };
                    if err_failed(err) {
                        return false;
                    }
                    if !sc.isnull {
                        ep = sc.p;
                        elen = sc.len;
                        have = true;
                    }
                }
                if have {
                    // SAFETY: updates enum hash/count slot in `grp`.
                    if unsafe { !sift_r3_pg_live_elem_enum_add(cd_ptr, grp, ep, elen, &mut eslot) }
                    {
                        return false;
                    }
                }
            }

            let fa_idx = if per_fact {
                if let Some(pos) = rfa.iter().position(|(ci, _)| *ci == cell_idx) {
                    Some(pos)
                } else {
                    rfa.push((cell_idx, [0u64; 80]));
                    Some(rfa.len() - 1)
                }
            } else {
                None
            };
            let facts_ptr = match fa_idx {
                Some(pos) => rfa[pos].1.as_mut_ptr().cast::<c_void>(),
                None => ptr::null_mut(),
            };

            for m in 0..usize::from(cd.nmeasures) {
                let leaf = cd.meas_leaf[m] as usize;
                let lf = &pctx.leaves[leaf];
                let mk = cd.meas_kind[m];
                if !lf.present {
                    return false;
                }
                if mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8 {
                    if lf.kind != SIFT_CELL_F8 {
                        return false;
                    }
                    if lf.isnull[e] {
                        continue;
                    }
                    // SAFETY: accumulates float measure + bins + optional per-fact sum.
                    unsafe {
                        sift_r3_pg_live_elem_meas_add_f8(
                            cd_ptr,
                            grp,
                            m as c_int,
                            lf.f[e],
                            mk == SIFT_PMEAS_F4,
                            eslot,
                            facts_ptr,
                        );
                    }
                } else if mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64 {
                    if lf.kind != SIFT_CELL_INT {
                        return false;
                    }
                    if lf.isnull[e] {
                        continue;
                    }
                    let scale = if mk == SIFT_PMEAS_NUM64 {
                        if let Some(sch) = sch_opt {
                            // SAFETY: `leaf < sch.ncols`.
                            i16::from(unsafe { (*sch.cols.cast::<SiftColDef>().add(leaf)).scale })
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    // SAFETY: accumulates int/num64 measure + bins + optional per-fact sum.
                    unsafe {
                        sift_r3_pg_live_elem_meas_add_i64(
                            cd_ptr,
                            grp,
                            m as c_int,
                            lf.i[e],
                            mk == SIFT_PMEAS_NUM64,
                            scale,
                            eslot,
                            facts_ptr,
                        );
                    }
                } else {
                    return false;
                }
            }
        }

        if per_fact {
            for (cell_idx, facts) in &rfa {
                // SAFETY: `*cell_idx < gran.ncells`.
                let grp = unsafe {
                    gran.cells
                        .cast::<u8>()
                        .add((*cell_idx as usize) * csize)
                        .cast::<CSiftPreaggGroupHdr>()
                };
                // SAFETY: folds per-fact mean into group cell.
                unsafe {
                    sift_r3_pg_live_elem_finish_facts(cd_ptr, grp, facts.as_ptr().cast::<c_void>())
                };
            }
        }
        let _ = (size_of::<CSiftPreaggGranPrefix>(), SIFT_PCUBE_ELEM_ENUM_NN);
        true
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}
