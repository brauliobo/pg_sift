use crate::abi::misc::sift_agg_exact_float;
use crate::abi::spec::{
    CSiftAggCall, CSiftAggExt, CSiftAggSpec, CSiftAggXDim, SIFT_AGG_XELEM_COLS, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS,
};
use crate::common::agg_class_of_oid;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use core::ffi::c_int;
use core::slice;
use sift_agg_exec::unnest::plan::{
    CellsAggOkArgs, CellsAttrColOkArgs, CellsDimMeta, SAGG_J_RANGE_SMALL, SAGG_SRC_ELEM,
    cells_agg_ok, cells_attr_col_ok, cells_filter_dims_f2_ok, cells_filter_dims_ok,
    leaf_stored_type, two_fact_probe_ok,
};
pub fn sift_rs_un_leaf_type(kind: u32, lane: c_int, flags: u32, store: u32, col_type: u32) -> u32 {
    leaf_stored_type(kind, lane, flags, store, col_type)
}
pub unsafe fn sift_agg_cells_agg_ok(
    spec: *const CSiftAggSpec,
    a: *const CSiftAggCall,
    allow_f2: bool,
) -> bool {
    unsafe {
        if spec.is_null() || a.is_null() {
            return false;
        }
        let (sp, call, exact_float) = (&*spec, &*a, &sift_agg_exact_float);
        let (has_ext, elem_fn) = if sp.ext.is_null() {
            (false, 0)
        } else {
            (true, { (*sp.ext).elem.r#fn })
        };
        let cls = agg_class_of_oid(call.arg.typid);
        cells_agg_ok(CellsAggOkArgs {
            kind: call.kind,
            nxcols: call.nxcols,
            arg_src: call.arg.src,
            arg_derive: call.arg.derive,
            arg_scale: call.arg.scale,
            arg_jleaf: call.arg.jleaf,
            arg_jtype: call.arg.jtype,
            arg_jsonb_cast: call.arg.jsonb_cast,
            arg_jmember: call.arg.jmember,
            arg_jint: call.arg.jint,
            cls,
            has_ext,
            elem_fn,
            allow_f2,
            exact_float: exact_float.load(core::sync::atomic::Ordering::Relaxed),
        })
    }
}
pub unsafe fn sift_rs_un_raw_elem_cols(spec: *const CSiftAggSpec, init_mask: u64) -> u64 {
    unsafe {
        if spec.is_null() {
            return init_mask;
        }
        let (sp, mut mask) = (&*spec, init_mask);
        if !sp.agg.is_null() && sp.naggs > 0 {
            let aggs = slice::from_raw_parts(sp.agg, sp.naggs as usize);
            for a in aggs {
                let c = &a.arg;
                if c.src == SAGG_SRC_ELEM && c.slot >= 0 && (c.slot as usize) < SIFT_AGG_XELEM_COLS
                {
                    mask |= 1u64 << (c.slot as u32);
                }
            }
        }
        if !sp.key.is_null() && sp.nkeys > 0 {
            let keys = slice::from_raw_parts(sp.key, sp.nkeys as usize);
            for k in keys {
                if k.derive == 0 && k.src == SAGG_SRC_ELEM && k.slot >= 0 && (k.slot as usize) < 64
                {
                    mask |= 1u64 << (k.slot as u32);
                }
            }
        }
        mask
    }
}
pub unsafe fn sift_agg_cells_range_dim(x: *const CSiftAggExt) -> c_int {
    if x.is_null() {
        return -1;
    }
    let ext = unsafe { &*x };
    let nd = (ext.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
    for d in 0..nd {
        if ext.dim[d].mode == SAGG_J_RANGE_SMALL {
            return d as i32;
        }
    }
    -1
}
#[inline]
fn dim_to_meta(
    ext: &CSiftAggExt,
    d: usize,
    ftype_base: [u32; SIFT_STAR_MAX_KEYS],
    ktype_base: [u32; SIFT_STAR_MAX_KEYS],
) -> CellsDimMeta {
    let xd = &ext.dim[d];
    CellsDimMeta {
        mode: xd.mode,
        first_row: xd.first_row,
        probed: xd.probed,
        has_on: !ext.on[d].is_null(),
        nkeys: (xd.nkeys.max(0) as usize).min(SIFT_STAR_MAX_KEYS),
        npay: xd.npay,
        null_safe: xd.null_safe,
        fsrc: xd.fsrc,
        fatt: xd.fatt,
        fslot: xd.fslot,
        kx: xd.kx,
        ftype_base,
        ktype_base,
    }
}
pub unsafe fn sift_agg_cells_filter_dims(x: *const CSiftAggExt) -> bool {
    if x.is_null() {
        return false;
    }
    let ext = unsafe { &*x };
    let nd = (ext.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
    let metas: Vec<CellsDimMeta> = (0..nd)
        .map(|d| dim_to_meta(ext, d, ext.dim[d].ftype, ext.dim[d].ktype))
        .collect();
    cells_filter_dims_ok(&metas)
}
pub unsafe fn sift_rs_un_filter_dims_f2(
    x: *const CSiftAggExt,
    ftype_base: *const u32,
    ktype_base: *const u32,
    ldim_out: &mut c_int,
    kdim_out: &mut c_int,
) -> bool {
    unsafe {
        *ldim_out = -1;
        *kdim_out = -1;
        if x.is_null() {
            return false;
        }
        let (ext, ft, kt) = {
            let ext = &*x;
            let nd = (ext.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
            (
                ext,
                slice::from_raw_parts(ftype_base, nd * SIFT_STAR_MAX_KEYS),
                slice::from_raw_parts(ktype_base, nd * SIFT_STAR_MAX_KEYS),
            )
        };
        let nd = (ext.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
        let mut metas = Vec::with_capacity(nd);
        for d in 0..nd {
            let mut fb = [0u32; SIFT_STAR_MAX_KEYS];
            let mut kb = [0u32; SIFT_STAR_MAX_KEYS];
            let base = d * SIFT_STAR_MAX_KEYS;
            fb.copy_from_slice(&ft[base..base + SIFT_STAR_MAX_KEYS]);
            kb.copy_from_slice(&kt[base..base + SIFT_STAR_MAX_KEYS]);
            metas.push(dim_to_meta(ext, d, fb, kb));
        }
        let Some((ld, kd)) = cells_filter_dims_f2_ok(&metas) else {
            return false;
        };
        *ldim_out = ld;
        *kdim_out = kd;
        true
    }
}
pub unsafe fn sift_rs_un_attr_col_ok(
    k: *const CSiftAggCol,
    is_native: bool,
    allow_bool: bool,
) -> bool {
    if k.is_null() {
        return false;
    }
    let c = unsafe { &*k };
    cells_attr_col_ok(CellsAttrColOkArgs {
        src: c.src,
        derive: c.derive,
        attno: c.attno,
        scale: c.scale,
        jleaf: c.jleaf,
        jtype: c.jtype,
        jsonb_cast: c.jsonb_cast,
        jmember: c.jmember,
        jint: c.jint,
        typid: c.typid,
        cls: agg_class_of_oid(c.typid),
        is_native,
        allow_bool,
    })
}
pub unsafe fn sift_agg_two_fact_probe(xd: *const CSiftAggXDim, repeated: bool) -> bool {
    if xd.is_null() {
        return false;
    }
    let d = unsafe { &*xd };
    let nk = (d.nkeys.max(0) as usize).min(SIFT_STAR_MAX_KEYS);
    two_fact_probe_ok(nk, &d.fsrc, &d.kx, &d.fatt, &d.ftype, repeated)
}
