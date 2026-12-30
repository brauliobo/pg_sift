use crate::common::{err_failed, finish_out, host_realloc_ptr};
use crate::consts::{
    SIFT_PDIM_DATE_YEAR, SIFT_PDIM_TS_DAY, SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64,
};
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH,
    SIFT_PREAGG_MAX_DIMS,
};
use crate::preagg::live::{
    CLiveDistRef, CLiveGran, CLivePatch, append_patched_i64_dist, extend_key_dict, patch_kind,
    sift_col_delta_find_row, sift_preagg_live_dim_transform,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::sink::image::CSiftStrCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_PDIM_NULLFLAG,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::preagg::live_engine::SIFT_CDCOL_IS_NULL;
use sift_pg_agg_exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::abi::consts::SIFT_PMEAS_F4;
use sift_pg_f2_storage::storage::granule::codes::sift_rs_granule_point_strs;
use sift_pg_f2_storage::storage::granule::core::{
    sift_rs_granule_point_f8, sift_rs_granule_point_ints,
};
use sift_pg_f2_storage::storage::granule::vec::layout::sift_r3_granule_array_layout_valid;
use sift_pg_table::col::api::SiftColSchema;
#[inline]
const fn preagg_trunc_stride(kind: u8) -> i64 {
    use sift_pg_f2_storage::consts::STRIDES;
    if kind >= SIFT_PDIM_TS_DAY && kind <= SIFT_PDIM_DATE_YEAR {
        STRIDES[(kind - SIFT_PDIM_TS_DAY) as usize % STRIDES.len()]
    } else {
        0
    }
}
/// C-ABI prefix of `SiftPreaggGran` (`col/f2/preagg/v2_read.h`).
pub use crate::preagg::elem::CSiftPreaggGranPrefix;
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
use crate::leaf::index_access::{
    LiveFacts, sift_r3_pg_live_elem_enum_add, sift_r3_pg_live_elem_finish_facts,
    sift_r3_pg_live_elem_is_group_replace, sift_r3_pg_live_elem_meas_add_f8,
    sift_r3_pg_live_elem_meas_add_i64, sift_r3_pg_live_elem_pag_cell_size,
    sift_r3_pg_live_elem_part_ncols, sift_r3_pg_live_elem_point_int,
    sift_r3_pg_live_elem_point_str, sift_r3_pg_live_elem_walk_group,
    sift_r3_pg_live_elem_walk_row_patches,
};
fn elem_cube_parent(o: &CSiftF2GranOffer, cd: &CSiftPreaggCubeDesc) -> c_int {
    unsafe {
        if o.schema.is_null() {
            return -1;
        }
        let sch = &*o.schema;
        let (cols, mut parent) = (sch.cols, -1i32);
        for d in 0..usize::from(cd.ndims) {
            let leaf = i32::from(cd.dim_leaf[d]);
            if leaf >= 0 && leaf < sch.ncols {
                let p = (*cols.add(leaf as usize)).parent;
                if p >= 0 {
                    parent = i32::from(p);
                }
            }
        }
        for m in 0..usize::from(cd.nmeasures) {
            let leaf = i32::from(cd.meas_leaf[m]);
            if leaf >= 0 && leaf < sch.ncols {
                let p = (*cols.add(leaf as usize)).parent;
                if p >= 0 {
                    parent = i32::from(p);
                }
            }
        }
        parent
    }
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
    unsafe {
        let mc = &mut *ctx.cast::<MatchGroupCtx>();
        if !is_elem || mc.matched || mc.schema.is_null() {
            return;
        }
        let sch = &*mc.schema;
        if i32::from(leaf_idx) < sch.ncols {
            let par = (*sch.cols.add(usize::from(leaf_idx))).parent;
            if i32::from(par) == mc.parent {
                mc.matched = true;
            }
        }
    }
}
pub(crate) unsafe fn sift_r3_rs_preagg_elem_patch_matches_group(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    p: *const c_void,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = (|| -> bool {
            if o.is_null() || cd.is_null() || p.is_null() {
                return false;
            }
            if !sift_r3_pg_live_elem_is_group_replace(p) {
                return false;
            }
            let parent = elem_cube_parent(&*o, &*cd);
            if parent < 0 {
                return false;
            }
            let mut mc = MatchGroupCtx {
                schema: (*o).schema,
                parent,
                matched: false,
            };
            sift_r3_pg_live_elem_walk_group(p, match_group_cb, ptr::addr_of_mut!(mc).cast(), err);
            !err_failed(err) && mc.matched
        })();
        finish_out(out, err, _res)
    }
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
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            let pc = &mut *ctx.cast::<ElemPatchRowCtx>();
            let lidx = usize::from(leaf_idx);
            if lidx >= pc.leaves.len() {
                return;
            }
            let slot: usize;
            if is_elem {
                if pc.schema.is_null() {
                    return;
                }
                let sch = &*pc.schema;
                if i32::from(leaf_idx) >= sch.ncols {
                    return;
                }
                let par = (*sch.cols.add(lidx)).parent;
                if i32::from(par) != pc.parent {
                    return;
                }
                // Empty/NULL group-replace emits count=0 with cell=NULL; record has_elem
                // so replay does not reload the old base elements from the granule view.
                pc.has_elem = true;
                pc.elem_count = elem_count;
                let lf = &mut pc.leaves[lidx];
                if elem_count == 0 || cell.is_null() {
                    lf.present = true;
                    lf.cnt = 0;
                    return;
                }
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
                if cell.is_null() {
                    return;
                }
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
            let c = &*cell;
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
    })
}
unsafe fn dict_code(
    kd: *const CSiftKeyDict,
    bytes: *const c_char,
    len: u32,
    dict_cx: *mut HostMemCtx,
) -> Option<i64> {
    unsafe {
        if kd.is_null() {
            return None;
        }
        let d = &(*kd).d;
        if d.off.is_null() || d.bytes.is_null() {
            return None;
        }
        let needle = opt_slice(bytes.cast::<u8>(), len as usize);
        for c in 0..d.n as usize {
            let off = *d.off.add(c);
            let next = *d.off.add(c + 1);
            if next - off == len {
                let entry = opt_slice(d.bytes.add(off as usize).cast::<u8>(), len as usize);
                if entry == needle {
                    return Some(c as i64);
                }
            }
        }
        extend_key_dict(&mut *kd.cast_mut(), needle, dict_cx)
    }
}
fn find_or_add_group(
    cd: &CSiftPreaggCubeDesc,
    csize: usize,
    gran: &mut CLiveGran,
    cap: &mut u32,
    search_start: usize,
    nullmask: u16,
    key: &[i64; SIFT_PREAGG_MAX_DIMS],
) -> (*mut CSiftPreaggGroupHdr, u32, bool) {
    unsafe {
        let nd = usize::from(cd.ndims);
        for c in search_start..gran.ncells as usize {
            let grp = gran.cells.byte_add(c * csize).cast::<CSiftPreaggGroupHdr>();
            let gr = &*grp;
            if gr.dim_null_mask == nullmask && gr.keys[..nd] == key[..nd] {
                return (grp, c as u32, false);
            }
        }
        if gran.ncells >= *cap {
            let new_cap = (gran.ncells + 1).max(if *cap != 0 { *cap * 2 } else { 16 });
            let new_ptr = host_realloc_ptr(gran.cells.cast(), (new_cap as usize) * csize);
            if new_ptr.is_null() {
                return (ptr::null_mut(), 0, false);
            }
            gran.cells = new_ptr.cast();
            *cap = new_cap;
        }
        let idx = gran.ncells;
        gran.ncells += 1;
        let grp = gran
            .cells
            .byte_add((idx as usize) * csize)
            .cast::<CSiftPreaggGroupHdr>();

        sift_pg_base::guard::opt_slice_mut(grp.cast::<u8>(), csize).fill(0);
        (*grp).dim_null_mask = nullmask;
        sift_pg_base::guard::copy_opt(key.as_ptr(), (*grp).keys.as_mut_ptr(), nd);

        (grp, idx, true)
    }
}
unsafe fn load_elem_leaf_from_view(
    v: *const u8,
    leaf: usize,
    kind: u32,
    erows: &[u16],
    lf: &mut ElemPatchLeaf,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let (nelem, col, rp, n) = (
            erows.len(),
            leaf as c_int,
            erows.as_ptr(),
            erows.len() as u16,
        );
        lf.present = true;
        lf.cnt = nelem as u32;
        lf.kind = kind;
        lf.isnull.resize(nelem, false);
        match kind {
            SIFT_CELL_INT => {
                lf.i.resize(nelem, 0);
                let (vp, np) = (lf.i.as_mut_ptr(), lf.isnull.as_mut_ptr());
                crate::guard::run_ffi(err, || {
                    sift_rs_granule_point_ints(v.cast(), col, rp, n, vp, np)
                });
            }
            SIFT_CELL_F8 => {
                lf.f.resize(nelem, 0.0);
                let (vp, np) = (lf.f.as_mut_ptr(), lf.isnull.as_mut_ptr());
                crate::guard::run_ffi(err, || {
                    sift_rs_granule_point_f8(v.cast(), col, rp, n, vp, np)
                });
            }
            SIFT_CELL_STR => {
                let mut sc = vec![
                    CSiftStrCell {
                        p: ptr::null(),
                        len: 0,
                        isnull: true,
                    };
                    nelem
                ];
                crate::guard::run_ffi(err, || {
                    sift_rs_granule_point_strs(v.cast(), col, rp, n, sc.as_mut_ptr().cast())
                });
                if crate::preagg::core::host::has_err(err) {
                    return false;
                }
                lf.s.resize(nelem, ptr::null());
                lf.slen.resize(nelem, 0);
                for (i, c) in sc.iter().enumerate() {
                    lf.isnull[i] = c.isnull;
                    lf.s[i] = c.p;
                    lf.slen[i] = c.len;
                }
            }
            _ => return false,
        }
        !crate::preagg::core::host::has_err(err)
    }
}
unsafe fn load_scalar_patch_leaf(
    offer: &CSiftF2GranOffer,
    leaf: usize,
    row: u16,
    lf: &mut ElemPatchLeaf,
) {
    if offer.patch.is_null() || lf.present {
        return;
    }
    unsafe {
        let p = sift_col_delta_find_row(offer.patch.cast(), (leaf + 1) as i16, row)
            .cast::<CLivePatch>();
        if p.is_null() {
            return;
        }
        let pr = &*p;
        let isnull = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
        let kind = u32::from(patch_kind(pr.flags));
        lf.present = true;
        lf.cnt = 1;
        lf.kind = kind;
        lf.isnull.clear();
        lf.isnull.push(isnull);
        if kind == SIFT_CELL_INT {
            lf.i.clear();
            lf.i.push(if isnull { 0 } else { pr.val.i });
        } else if kind == SIFT_CELL_F8 {
            lf.f.clear();
            lf.f.push(if isnull { 0.0 } else { pr.val.f });
        } else {
            lf.s.clear();
            lf.slen.clear();
            lf.s.push(if isnull { ptr::null() } else { pr.val.s.cast() });
            lf.slen.push(if isnull { 0 } else { u32::from(pr.vlen) });
        }
    }
}
unsafe fn load_base_elem_leaves(
    v: *const u8,
    cd: &CSiftPreaggCubeDesc,
    target_parent: c_int,
    row: u16,
    is_elem_leaf: impl Fn(usize) -> bool,
    pctx: &mut ElemPatchRowCtx,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if target_parent < 0 || v.is_null() {
            return false;
        }
        let mut layout = CSiftArrayLayout::default();
        let mut layout_ok = false;
        if sift_r3_granule_array_layout_valid(
            v.cast(),
            target_parent,
            ptr::addr_of_mut!(layout).cast(),
            ptr::null_mut(),
            &mut layout_ok,
        )
        .is_err()
            || !layout_ok
            || layout.offsets.is_null()
        {
            return false;
        }
        let r = usize::from(row);
        let start = *layout.offsets.add(r);
        let end = *layout.offsets.add(r + 1);
        if end <= start {
            return true;
        }
        if end > u32::from(u16::MAX) {
            return false;
        }
        let erows: Vec<u16> = (start..end).map(|x| x as u16).collect();
        pctx.has_elem = true;
        pctx.elem_count = end - start;
        for d in 0..usize::from(cd.ndims) {
            let leaf = usize::from(cd.dim_leaf[d]);
            if leaf < pctx.leaves.len() && is_elem_leaf(leaf) && !pctx.leaves[leaf].present {
                let kind = if cd.dim_kind[d] == SIFT_PDIM_DICT32 {
                    SIFT_CELL_STR
                } else {
                    SIFT_CELL_INT
                };
                if !load_elem_leaf_from_view(v, leaf, kind, &erows, &mut pctx.leaves[leaf], err) {
                    return false;
                }
            }
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
            let leaf = usize::from(cd.enum_leaf);
            if leaf < pctx.leaves.len()
                && is_elem_leaf(leaf)
                && !pctx.leaves[leaf].present
                && !load_elem_leaf_from_view(
                    v,
                    leaf,
                    SIFT_CELL_STR,
                    &erows,
                    &mut pctx.leaves[leaf],
                    err,
                )
            {
                return false;
            }
        }
        for m in 0..usize::from(cd.nmeasures) {
            let leaf = usize::from(cd.meas_leaf[m]);
            if leaf < pctx.leaves.len() && is_elem_leaf(leaf) && !pctx.leaves[leaf].present {
                let mk = cd.meas_kind[m];
                let kind = if mk == SIFT_PMEAS_F4 || mk == SIFT_PMEAS_F8 {
                    SIFT_CELL_F8
                } else if mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64 {
                    SIFT_CELL_INT
                } else {
                    return false;
                };
                if !load_elem_leaf_from_view(v, leaf, kind, &erows, &mut pctx.leaves[leaf], err) {
                    return false;
                }
            }
        }
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_rs_preagg_elem_live_replay_row(
    o: *const CSiftF2GranOffer,
    v: *const c_void,
    cd_ptr: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    dict_cx: *mut HostMemCtx,
    reads_dist: u32,
    gran_ptr: *mut CLiveGran,
    cell_cap: &mut u32,
    row: u16,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _res: bool = (|| -> bool {
            let (offer, cd, gran, cap) = (&*o, &*cd_ptr, &mut *gran_ptr, &mut *cell_cap);
            let ncols = sift_r3_pg_live_elem_part_ncols(&*o).max(0) as usize;
            let per_fact = (cd.flags & SIFT_PCUBE_PER_FACT) != 0;
            let target_parent = elem_cube_parent(offer, cd);
            let mut leaves: Vec<ElemPatchLeaf> = Vec::with_capacity(ncols);
            for _ in 0..ncols {
                leaves.push(ElemPatchLeaf::default());
            }
            let mut pctx = ElemPatchRowCtx {
                schema: offer.schema,
                parent: target_parent,
                leaves,
                elem_count: 0,
                has_elem: false,
            };
            sift_r3_pg_live_elem_walk_row_patches(
                o,
                cd_ptr,
                row,
                collect_row_cb,
                ptr::addr_of_mut!(pctx).cast(),
                err,
            );
            return_on_error!(err, false);
            let sch_opt = if offer.schema.is_null() {
                None
            } else {
                Some(&*offer.schema)
            };
            let is_elem_leaf = |leaf: usize| -> bool {
                if let Some(sch) = sch_opt
                    && (leaf as i32) < sch.ncols
                {
                    return i32::from((*sch.cols.add(leaf)).parent) == target_parent;
                }
                false
            };
            for d in 0..usize::from(cd.ndims) {
                let leaf = usize::from(cd.dim_leaf[d]);
                if leaf < pctx.leaves.len() && !is_elem_leaf(leaf) {
                    load_scalar_patch_leaf(offer, leaf, row, &mut pctx.leaves[leaf]);
                }
            }
            if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
                let leaf = usize::from(cd.enum_leaf);
                if leaf < pctx.leaves.len() && !is_elem_leaf(leaf) {
                    load_scalar_patch_leaf(offer, leaf, row, &mut pctx.leaves[leaf]);
                }
            }
            if !pctx.has_elem {
                if !load_base_elem_leaves(
                    v.cast(),
                    cd,
                    target_parent,
                    row,
                    is_elem_leaf,
                    &mut pctx,
                    err,
                ) {
                    return false;
                }
                if !pctx.has_elem {
                    return true;
                }
            }
            let mut dist_vals = [0i64; 8];
            let mut dist_nulls = [true; 8];
            if reads_dist != 0 {
                if cd.bin_meas != 0 || usize::from(cd.ndistinct) > dist_vals.len() {
                    return false;
                }
                for d in 0..usize::from(cd.ndistinct) {
                    if ((reads_dist >> d) & 1) == 0 {
                        continue;
                    }
                    let dleaf = usize::from(cd.dist_leaf[d]);
                    if dleaf >= pctx.leaves.len() || is_elem_leaf(dleaf) {
                        return false;
                    }
                    load_scalar_patch_leaf(offer, dleaf, row, &mut pctx.leaves[dleaf]);
                    let lf = &pctx.leaves[dleaf];
                    if lf.present {
                        dist_nulls[d] = lf.isnull.first().copied().unwrap_or(true);
                        if !dist_nulls[d] {
                            let Some(&iv) = lf.i.first() else {
                                return false;
                            };
                            if lf.kind != SIFT_CELL_INT {
                                return false;
                            }
                            dist_vals[d] = iv;
                        }
                    } else {
                        let (mut val, mut isnull) = (0i64, true);
                        sift_r3_pg_live_elem_point_int(
                            v,
                            dleaf as i32,
                            row,
                            &mut val,
                            &mut isnull,
                            err,
                        );
                        return_on_error!(err, false);
                        dist_nulls[d] = isnull;
                        dist_vals[d] = val;
                    }
                }
            }
            let csize = sift_r3_pg_live_elem_pag_cell_size(&*cd_ptr) as usize;
            let search_start = if reads_dist != 0 {
                gran.ncells as usize
            } else {
                0
            };
            let mut rfa: Vec<(u32, LiveFacts)> = Vec::new();
            let nelem = pctx.elem_count as usize;
            for e in 0..nelem {
                let mut key = [0i64; SIFT_PREAGG_MAX_DIMS];
                let mut nullmask = 0u16;
                for (d, key_d) in key.iter_mut().enumerate().take(usize::from(cd.ndims)) {
                    let leaf = cd.dim_leaf[d] as usize;
                    let lf = &pctx.leaves[leaf];
                    let dk = cd.dim_kind[d];
                    let (mut isnull, mut val) = (false, 0i64);
                    if lf.present {
                        let idx = if is_elem_leaf(leaf) { e } else { 0 };
                        isnull = lf.isnull[idx];
                        if !isnull {
                            if dk == SIFT_PDIM_DICT32 {
                                let kd = if dicts.is_null() {
                                    ptr::null()
                                } else {
                                    dicts.add(d)
                                };
                                if lf.kind != SIFT_CELL_STR {
                                    return false;
                                }
                                let Some(code) = dict_code(kd, lf.s[idx], lf.slen[idx], dict_cx)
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
                        sift_r3_pg_live_elem_point_str(v, leaf as i32, row, &mut sc, err);
                        return_on_error!(err, false);
                        isnull = sc.isnull;
                        if !isnull {
                            let kd = if dicts.is_null() {
                                ptr::null()
                            } else {
                                dicts.add(d)
                            };
                            let Some(code) = dict_code(kd, sc.p, sc.len, dict_cx) else {
                                return false;
                            };
                            val = code;
                        }
                    } else if dk == SIFT_PDIM_INT64
                        || dk == SIFT_PDIM_NULLFLAG
                        || dk == SIFT_PDIM_MONTH
                        || preagg_trunc_stride(dk) != 0
                    {
                        sift_r3_pg_live_elem_point_int(
                            v,
                            leaf as i32,
                            row,
                            &mut val,
                            &mut isnull,
                            err,
                        );
                        return_on_error!(err, false);
                    } else {
                        return false;
                    }
                    if !sift_preagg_live_dim_transform(u32::from(dk), &mut val, &mut isnull) {
                        return false;
                    }
                    if isnull {
                        nullmask |= 1u16 << d;
                    } else {
                        *key_d = val;
                    }
                }
                let (grp, cell_idx, created) =
                    find_or_add_group(cd, csize, gran, cap, search_start, nullmask, &key);
                if grp.is_null() {
                    return false;
                }
                if created && reads_dist != 0 {
                    for d in 0..usize::from(cd.ndistinct) {
                        if ((reads_dist >> d) & 1) == 0 || dist_nulls[d] {
                            continue;
                        }
                        let rref = &mut *grp
                            .cast::<u8>()
                            .add(cd.dist_offset(d))
                            .cast::<CLiveDistRef>();
                        append_patched_i64_dist(gran, rref, dist_vals[d], err);
                        return_on_error!(err, false);
                    }
                }
                (*grp).row_count += 1;
                let mut eslot = -1i32;
                if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
                    let leaf = cd.enum_leaf as usize;
                    let lf = &pctx.leaves[leaf];
                    let mut ep: *const c_char = ptr::null();
                    let (mut elen, mut have) = (0u32, false);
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
                        sift_r3_pg_live_elem_point_str(v, leaf as i32, row, &mut sc, err);
                        return_on_error!(err, false);
                        if !sc.isnull {
                            ep = sc.p;
                            elen = sc.len;
                            have = true;
                        }
                    }
                    if have {
                        if !sift_r3_pg_live_elem_enum_add(&*cd_ptr, grp, ep, elen, &mut eslot) {
                            return false;
                        }
                    }
                }
                let fa_idx = if per_fact {
                    if let Some(pos) = rfa.iter().position(|(ci, _)| *ci == cell_idx) {
                        Some(pos)
                    } else {
                        rfa.push((cell_idx, LiveFacts::default()));
                        Some(rfa.len() - 1)
                    }
                } else {
                    None
                };
                let mut facts = fa_idx.map(|i| &mut rfa[i].1);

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
                        sift_r3_pg_live_elem_meas_add_f8(
                            cd_ptr,
                            grp,
                            m as i32,
                            lf.f[e],
                            mk == SIFT_PMEAS_F4,
                            eslot,
                            facts.as_deref_mut(),
                        );
                    } else if mk == SIFT_PMEAS_INT64 || mk == SIFT_PMEAS_NUM64 {
                        if lf.kind != SIFT_CELL_INT {
                            return false;
                        }
                        if lf.isnull[e] {
                            continue;
                        }
                        let scale = if mk == SIFT_PMEAS_NUM64 {
                            if let Some(sch) = sch_opt {
                                i16::from((*sch.cols.add(leaf)).scale)
                            } else {
                                0
                            }
                        } else {
                            0
                        };
                        sift_r3_pg_live_elem_meas_add_i64(
                            cd_ptr,
                            grp,
                            m as i32,
                            lf.i[e],
                            mk == SIFT_PMEAS_NUM64,
                            scale,
                            eslot,
                            facts.as_deref_mut(),
                        );
                    } else {
                        return false;
                    }
                }
            }
            if per_fact {
                for (cell_idx, facts) in &rfa {
                    let grp = gran
                        .cells
                        .byte_add((*cell_idx as usize) * csize)
                        .cast::<CSiftPreaggGroupHdr>();
                    sift_r3_pg_live_elem_finish_facts(&*cd_ptr, grp, facts);
                }
            }
            let _ = (size_of::<CSiftPreaggGranPrefix>(), SIFT_PCUBE_ELEM_ENUM_NN);
            true
        })();
        finish_out(out, err, _res)
    }
}
