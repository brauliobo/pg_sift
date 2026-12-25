//! Format 2.0 `SiftOrderOps`, `SiftPreaggOps`, `SiftDictOps`, and `SiftJsonbOps`
//! callbacks (replaces `f2_store_pg_ops_ext.c`).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_f2_part::store_cover::{PreaggPartRows, PreaggQuery, preagg_answered};
use sift_f2_part::store_ops::{
    RowAggCheckItem, cube_granule_coverage_ratio, cube_matches_row_spec,
    scale_preagg_stored_read_pages,
};
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2d_storage_ffi::abi_structs::{CSiftF2Store, CSiftPart, CSiftPartDesc};
use crate::f2e_f2agg_ffi::preagg_core_ffi::sift_agg_preagg_row_dim;
use crate::f2e_f2agg_ffi::preagg_dist::bind::sift_agg_preagg_find_cal_dim;
use crate::f2e_f2agg_ffi::preagg_dist::sift_agg_preagg_find_dim_kind;
use crate::f2e_f2agg_ffi::preagg_elem::dicts::{
    sift_agg_preagg_find_dim, sift_agg_preagg_find_dist, sift_agg_preagg_find_meas,
    sift_agg_preagg_fn_map,
};
use crate::r3_f2_gp_ffi::scan_ffi::types::CSiftF2GranOffer;

use super::jsonb::sift_f2_jsonb_path_leaf;
use super::pg_ops::{pg_close_rel, pg_open_rel, pg_part_open_desc};
use super::scan::store_part_phys_impl;
use super::store_from_oid_impl;
use super::types::{
    CPlanSnapshot, CQualInfo, CSiftPreaggPart, CSpecColInfo, CSpecPreaggInfo, CStorePgOp,
    PG_INVALID_BLOCK, PG_NUMERICOID, SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_F64,
    SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING,
    SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL, SAGG_J_SEMI_EQUI, SAGG_SRC_ATTR, SAGG_SRC_ELEM,
    SAGG_SUM, SIFT_COLS_INT, SIFT_COLT_TEXT, SIFT_PART_EXT_PREAGG, SIFT_PCUBE_ELEMENTS,
    SIFT_PCUBE_KIND, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_NULLFLAG, SIFT_PMEAS_F4,
    SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS, StoreMcxtGuard, run_store,
    store_op,
};

fn agg_class(typid: u32) -> Result<c_int, SiftError> {
    let mut op = CStorePgOp {
        n0: 4,
        u0: u64::from(typid),
        ..Default::default()
    };
    store_op(20, &mut op)?;
    Ok(op.n1)
}

fn phys_leaf(st: &CSiftF2Store, phys: *const i16, leaf: c_int) -> c_int {
    if leaf < 0 || leaf >= st.ncols {
        -1
    } else if !phys.is_null() {
        // SAFETY: `phys` holds `st.ncols` entries.
        c_int::from(unsafe { *phys.add(leaf as usize) })
    } else {
        leaf
    }
}

fn heap_att_leaf(rel: *mut c_void, st: &CSiftF2Store, att: i16) -> Result<c_int, SiftError> {
    if att <= 0 {
        return Ok(-1);
    }
    let mut op = CStorePgOp {
        n0: 3,
        p0: rel,
        n1: c_int::from(att),
        ..Default::default()
    };
    store_op(20, &mut op)?;
    let idx_att = op.n2;
    if idx_att < 1 || idx_att > st.natts {
        return Ok(-1);
    }
    // SAFETY: `st.att_first` holds `st.natts + 1` entries.
    Ok(unsafe { *st.att_first.add(idx_att as usize) })
}

fn is_sort_key_leaf(st: &CSiftF2Store, leaf: c_int) -> bool {
    for i in 0..st.nkey.max(0) as usize {
        if c_int::from(st.key_cols[i]) == leaf {
            return true;
        }
    }
    false
}

fn spec_col_leaf(st: &CSiftF2Store, c: &CSpecColInfo) -> c_int {
    if c.jleaf > 0 {
        return c_int::from(c.jleaf) - 1;
    }
    let att = c_int::from(c.attno);
    if att >= 1 && att <= st.natts {
        // SAFETY: `st.att_first` holds `st.natts + 1` entries.
        unsafe { *st.att_first.add(att as usize) }
    } else {
        -1
    }
}

fn quals_match_cube(
    rel: *mut c_void,
    st: &CSiftF2Store,
    phys: *const i16,
    cd: &SiftPreaggCubeDesc,
    quals: *mut c_void,
    is_unnest: bool,
) -> Result<bool, SiftError> {
    if quals.is_null() {
        return Ok(true);
    }
    let mut qbuf = [CQualInfo::default(); 64];
    let mut op = CStorePgOp {
        n0: 1,
        p0: quals,
        p1: qbuf.as_mut_ptr().cast(),
        n1: qbuf.len() as c_int,
        ..Default::default()
    };
    store_op(20, &mut op)?;
    if !op.b0 {
        return Ok(false);
    }
    let n = op.n2.max(0) as usize;
    for q in &qbuf[..n] {
        let raw_leaf = heap_att_leaf(rel, st, q.attno)?;
        let leaf = phys_leaf(st, phys, raw_leaf);
        if leaf < 0 {
            return Ok(false);
        }
        // SAFETY: `st.schema.cols` covers `raw_leaf`.
        let d = unsafe { (*st.schema).cols.add(raw_leaf as usize) };
        let dref = unsafe { &*d };
        let has_path = !dref.path.is_null();
        let row_dim = unsafe { sift_agg_preagg_row_dim(d.cast()) };
        let cls = agg_class(q.vartype)?;
        let type_ok = if cls == SAGG_C_TEXT as c_int {
            dref.r#type == SIFT_COLT_TEXT
        } else {
            dref.store == SIFT_COLS_INT
        };
        if has_path || !row_dim || !type_ok {
            return Ok(false);
        }
        // SAFETY: `sift_agg_preagg_find_dim` is pure.
        let dim =
            unsafe { sift_agg_preagg_find_dim((cd as *const SiftPreaggCubeDesc).cast(), leaf) };
        if q.is_nulltest {
            if q.argisrow {
                return Ok(false);
            }
            let ok = if is_unnest {
                dim >= 0 && cd.dim_kind[dim as usize] == SIFT_PDIM_NULLFLAG
            } else {
                dim >= 0 || is_sort_key_leaf(st, raw_leaf)
            };
            if !ok {
                return Ok(false);
            }
            continue;
        }
        if (dim >= 0 && cd.dim_kind[dim as usize] != SIFT_PDIM_NULLFLAG)
            || is_sort_key_leaf(st, raw_leaf)
        {
            continue;
        }
        return Ok(false);
    }
    Ok(true)
}

fn cube_matches_unnest(
    rel: *mut c_void,
    st: &CSiftF2Store,
    phys: *const i16,
    cd: &SiftPreaggCubeDesc,
    sp: &CSpecPreaggInfo,
    elem_dims: u64,
    fonly: u64,
    quals: *mut c_void,
) -> Result<bool, SiftError> {
    let want_kind = if sift_agg_preagg_fn_map(u32::from(sp.elem_fn)) {
        SIFT_PCUBE_ELEMENTS
    } else {
        SIFT_PCUBE_KIND
    };
    if (cd.flags & SIFT_PCUBE_KIND) != want_kind || sp.has_resid {
        return Ok(false);
    }
    let cd_ptr = (cd as *const SiftPreaggCubeDesc).cast();
    for d in 0..sp.ndims.max(0) as usize {
        let mode = sp.dim_mode[d];
        if mode == SAGG_J_RANGE_SMALL {
            let raw_rleaf = if (sp.dim_ok[d] & 2) != 0 {
                heap_att_leaf(rel, st, sp.dim_fatt[d])?
            } else {
                -1
            };
            let rleaf = phys_leaf(st, phys, raw_rleaf);
            let dim = if rleaf >= 0 {
                // SAFETY: pure lookup.
                unsafe { sift_agg_preagg_find_dim(cd_ptr, rleaf) }
            } else {
                -1
            };
            if rleaf < 0 || (dim < 0 && !is_sort_key_leaf(st, raw_rleaf)) {
                return Ok(false);
            }
        } else if (mode != SAGG_J_INNER_EQUI && mode != SAGG_J_SEMI_EQUI) || (sp.dim_ok[d] & 1) == 0
        {
            return Ok(false);
        }
    }
    for c in 0..sp.elem_ncols.max(0) as usize {
        if ((elem_dims >> c) & 1) == 0 {
            continue;
        }
        let leaf = phys_leaf(st, phys, sp.elem_col_leaf[c]);
        if leaf < 0 {
            return Ok(false);
        }
        let is_text = agg_class(sp.elem_col_type[c])? == SAGG_C_TEXT as c_int;
        // SAFETY: pure lookup.
        let dim = unsafe { sift_agg_preagg_find_dim(cd_ptr, leaf) };
        if dim >= 0 {
            let want = if is_text {
                SIFT_PDIM_DICT32
            } else {
                SIFT_PDIM_INT64
            };
            if cd.dim_kind[dim as usize] != want {
                return Ok(false);
            }
        } else if ((fonly >> c) & 1) != 0 {
            if cd.bin_meas == 0 || c_int::from(cd.meas_leaf[(cd.bin_meas - 1) as usize]) != leaf {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
    }
    for i in 0..sp.nkeys.max(0) as usize {
        let kc = &sp.keys[i];
        if kc.has_bin {
            let raw_leaf = spec_col_leaf(st, kc);
            let leaf = phys_leaf(st, phys, raw_leaf);
            let mut offer: CSiftF2GranOffer = unsafe { core::mem::zeroed() };
            offer.schema = st.schema.cast();
            // SAFETY: pure lookup.
            let cal = if leaf >= 0 {
                unsafe {
                    sift_agg_preagg_find_cal_dim(
                        (&raw const offer).cast(),
                        cd_ptr,
                        raw_leaf,
                        leaf,
                        kc.stride_us,
                        kc.origin,
                        kc.date_source,
                    )
                }
            } else {
                -1
            };
            if leaf < 0 || (cal < 0 && !is_sort_key_leaf(st, raw_leaf)) {
                return Ok(false);
            }
        }
    }
    for j in 0..sp.naggs.max(0) as usize {
        let a = &sp.aggs[j];
        let ak = u32::from(a.kind);
        if ak == SAGG_COUNT_STAR {
            continue;
        }
        if ak == SAGG_COUNT_ROWS {
            let leaf = phys_leaf(st, phys, sp.elem_col_leaf[0]);
            let dim = if leaf >= 0 {
                unsafe { sift_agg_preagg_find_dim(cd_ptr, leaf) }
            } else {
                -1
            };
            if dim < 0 || cd.dim_kind[dim as usize] != SIFT_PDIM_DICT32 {
                return Ok(false);
            }
            continue;
        }
        if ak == SAGG_COUNT_DISTINCT {
            let is_text = agg_class(a.typid)? == SAGG_C_TEXT as c_int;
            let raw_leaf = if a.src == SAGG_SRC_ELEM {
                sp.elem_col_leaf[a.slot as usize]
            } else {
                spec_col_leaf(st, a)
            };
            let leaf = phys_leaf(st, phys, raw_leaf);
            if leaf < 0 {
                return Ok(false);
            }
            let dist = unsafe { sift_agg_preagg_find_dist(cd_ptr, leaf) };
            let want_dk = if is_text {
                SIFT_PDIM_DICT32
            } else {
                SIFT_PDIM_INT64
            };
            let dk = unsafe { sift_agg_preagg_find_dim_kind(cd_ptr, leaf, u32::from(want_dk)) };
            if dist < 0
                && (a.src != SAGG_SRC_ATTR
                    || (dk < 0 && (is_text || !is_sort_key_leaf(st, raw_leaf))))
            {
                return Ok(false);
            }
            continue;
        }
        let leaf = phys_leaf(st, phys, sp.elem_col_leaf[a.slot as usize]);
        let dim = if leaf >= 0 {
            unsafe { sift_agg_preagg_find_dim(cd_ptr, leaf) }
        } else {
            -1
        };
        let meas = if leaf >= 0 {
            unsafe { sift_agg_preagg_find_meas(cd_ptr, leaf) }
        } else {
            -1
        };
        if ak == SAGG_COUNT && dim >= 0 {
            continue;
        }
        if meas < 0
            || (ak != SAGG_COUNT
                && (cd.meas_kind[meas as usize] >= SIFT_PMEAS_F4)
                    != (agg_class(a.typid)? == SAGG_C_F64 as c_int))
        {
            return Ok(false);
        }
    }
    quals_match_cube(rel, st, phys, cd, quals, true)
}

fn collect_leaf_text(
    st: &CSiftF2Store,
    phys: *const i16,
    cols: &[CSpecColInfo],
) -> Result<Vec<(c_int, bool)>, SiftError> {
    let mut out = Vec::with_capacity(cols.len());
    for c in cols {
        out.push((
            phys_leaf(st, phys, spec_col_leaf(st, c)),
            agg_class(c.typid)? == SAGG_C_TEXT as c_int,
        ));
    }
    Ok(out)
}

fn cube_matches_row(
    rel: *mut c_void,
    st: &CSiftF2Store,
    phys: *const i16,
    cd: &SiftPreaggCubeDesc,
    sp: &CSpecPreaggInfo,
    quals: *mut c_void,
) -> Result<bool, SiftError> {
    let nk = sp.nkeys.max(0) as usize;
    let nf = sp.nfcols.max(0) as usize;
    let na = sp.naggs.max(0) as usize;
    if nk > SIFT_PREAGG_MAX_DIMS || nf > SIFT_PREAGG_MAX_DIMS || na > SIFT_PREAGG_MAX_MEAS {
        return Ok(false);
    }
    let ks = collect_leaf_text(st, phys, &sp.keys[..nk])?;
    let fs = collect_leaf_text(st, phys, &sp.fcols[..nf])?;
    let mut items = Vec::with_capacity(na);
    for j in 0..na {
        let a = &sp.aggs[j];
        let cls = agg_class(a.typid)?;
        let k = match u32::from(a.kind) {
            SAGG_COUNT_STAR => 0,
            SAGG_GROUPING => 1,
            SAGG_COUNT => 2,
            SAGG_COUNT_DISTINCT => 3,
            SAGG_SUM | SAGG_AVG => 4,
            SAGG_BOOL_OR | SAGG_BOOL_AND => 5,
            _ => 6,
        };
        items.push(RowAggCheckItem {
            kind: k,
            phys_leaf: phys_leaf(st, phys, spec_col_leaf(st, a)),
            is_text: cls == SAGG_C_TEXT as c_int,
            is_f64: cls == SAGG_C_F64 as c_int,
            is_numeric_non_jleaf: a.typid == PG_NUMERICOID && a.jleaf == 0,
        });
    }
    let mut ef = CStorePgOp {
        n0: 6,
        ..Default::default()
    };
    store_op(20, &mut ef)?;
    let ok = cube_matches_row_spec(
        cd.flags,
        &cd.dim_leaf[..usize::from(cd.ndims)],
        &cd.dim_kind[..usize::from(cd.ndims)],
        &cd.meas_leaf[..usize::from(cd.nmeasures)],
        &cd.meas_kind[..usize::from(cd.nmeasures)],
        &cd.dist_leaf[..usize::from(cd.ndistinct)],
        &ks,
        &fs,
        &items,
        ef.b0,
    );
    if !ok {
        return Ok(false);
    }
    quals_match_cube(rel, st, phys, cd, quals, false)
}

fn cube_matches_any(
    rel: *mut c_void,
    st: &CSiftF2Store,
    phys: *const i16,
    cd: &SiftPreaggCubeDesc,
    sp: &CSpecPreaggInfo,
    elem_dims: u64,
    fonly: u64,
    quals: *mut c_void,
) -> Result<bool, SiftError> {
    if sp.has_ext {
        cube_matches_unnest(rel, st, phys, cd, sp, elem_dims, fonly, quals)
    } else {
        cube_matches_row(rel, st, phys, cd, sp, quals)
    }
}

fn cube_granule_coverage(
    rel: *mut c_void,
    part: *const CSiftPart,
    pp: &CSiftPreaggPart,
    cd: &SiftPreaggCubeDesc,
) -> Result<f64, SiftError> {
    if pp.ngranules == 0 {
        return Ok(0.0);
    }
    let mut dir = vec![0u32; pp.ngranules as usize + 1];
    let mut op = CStorePgOp {
        n0: 4,
        p0: rel,
        p1: part.cast_mut().cast(),
        p2: dir.as_mut_ptr().cast(),
        u0: u64::from(cd.gran_dir_off),
        u1: ((u64::from(pp.ngranules) + 1) * size_of::<u32>() as u64),
        ..Default::default()
    };
    store_op(21, &mut op)?;
    if !op.b0 {
        return Ok(0.0);
    }
    Ok(cube_granule_coverage_ratio(&dir, pp.ngranules))
}

#[allow(clippy::too_many_arguments)]
fn plan_preagg_op(
    n0: c_int,
    plan: *const CPlanSnapshot,
    st: &CSiftF2Store,
    d: *const CSiftPartDesc,
) -> CStorePgOp {
    CStorePgOp {
        n0,
        p0: plan.cast_mut().cast(),
        p1: (st as *const CSiftF2Store).cast_mut().cast(),
        p2: d.cast_mut().cast(),
        ..Default::default()
    }
}

fn part_preagg_cov(
    rel: *mut c_void,
    st: &CSiftF2Store,
    plan: *const CPlanSnapshot,
    is_table: bool,
    d: *const CSiftPartDesc,
    part_id: u64,
    allow_put: bool,
    sp: &CSpecPreaggInfo,
    elem_dims: u64,
    fonly: u64,
    quals: *mut c_void,
    cx: *mut c_void,
) -> Result<f64, SiftError> {
    let mut get = plan_preagg_op(0, plan, st, d);
    store_op(21, &mut get)?;
    let mut cov = 0.0f64;
    if !get.b0 {
        let part = pg_part_open_desc(rel, d, part_id as u32)?;
        let pp = preagg_part_open(rel, part)?;
        let phys = if !part.is_null() && is_table {
            let mut cm = CStorePgOp {
                n0: 8,
                p0: (st as *const CSiftF2Store).cast_mut().cast(),
                p1: rel,
                p2: part.cast(),
                p4: cx,
                ..Default::default()
            };
            store_op(14, &mut cm)?;
            store_part_phys_impl(st, cm.p3.cast(), cx)?
        } else {
            ptr::null()
        };
        let ncubes = if pp.is_null() {
            0
        } else {
            usize::from(unsafe { (*pp).ncubes })
        };
        let mut cov_buf = [0.0f64; SIFT_PREAGG_MAX_CUBES];
        let mut cov_loaded = 0u64;
        for k in 0..ncubes {
            // SAFETY: `pp` is non-null and `k < ncubes`.
            let pp_ref = unsafe { &*pp };
            let cd = &pp_ref.cube[k];
            let ok = cube_matches_any(rel, st, phys, cd, sp, elem_dims, fonly, quals)?;
            if ok {
                let c = cube_granule_coverage(rel, part, pp_ref, cd)?;
                cov_buf[k] = c;
                cov_loaded |= 1u64 << k;
                if c > cov {
                    cov = c;
                }
            }
        }
        if allow_put {
            let cubes_p = if pp.is_null() {
                ptr::null_mut()
            } else {
                unsafe { (*pp).cube.as_ptr().cast_mut().cast() }
            };
            let mut put = plan_preagg_op(1, plan, st, d);
            put.p3 = cubes_p;
            put.p4 = phys.cast_mut().cast();
            put.p5 = cov_buf.as_ptr().cast_mut().cast();
            put.n1 = ncubes as c_int;
            put.u0 = cov_loaded;
            store_op(21, &mut put)?;
        }
    } else {
        let ncubes = get.n1.max(0) as usize;
        let cubes = unsafe { crate::guard::opt_slice(get.p3.cast::<SiftPreaggCubeDesc>(), ncubes) };
        let phys = get.p4.cast::<i16>();
        let cov_loaded = get.u0;
        let cov_cached = unsafe { crate::guard::opt_slice(get.p5.cast::<f64>(), ncubes) };
        let mut part: *const CSiftPart = ptr::null();
        let mut pp: *const CSiftPreaggPart = ptr::null();
        for (k, cd) in cubes.iter().enumerate() {
            let ok = cube_matches_any(rel, st, phys, cd, sp, elem_dims, fonly, quals)?;
            if ok {
                let c = if (cov_loaded & (1u64 << k)) != 0 {
                    cov_cached[k]
                } else {
                    if pp.is_null() {
                        part = pg_part_open_desc(rel, d, part_id as u32)?;
                        pp = preagg_part_open(rel, part)?;
                    }
                    let cv = if pp.is_null() {
                        0.0
                    } else {
                        cube_granule_coverage(rel, part, unsafe { &*pp }, cd)?
                    };
                    let mut sc = plan_preagg_op(2, plan, st, d);
                    sc.n1 = k as c_int;
                    sc.d0 = cv;
                    store_op(21, &mut sc)?;
                    cv
                };
                if c > cov {
                    cov = c;
                }
            }
        }
    }
    Ok(cov)
}

fn preagg_part_open(
    rel: *mut c_void,
    part: *const CSiftPart,
) -> Result<*const CSiftPreaggPart, SiftError> {
    if part.is_null() {
        return Ok(ptr::null());
    }
    let mut po = CStorePgOp {
        n0: 3,
        p0: rel,
        p1: part.cast_mut().cast(),
        ..Default::default()
    };
    store_op(21, &mut po)?;
    Ok(po.p2.cast())
}

fn synopsis_has_preagg(rel: *mut c_void, plan: *const CPlanSnapshot) -> Result<bool, SiftError> {
    let mut op = CStorePgOp {
        n0: 5,
        p0: rel,
        p1: plan.cast_mut().cast(),
        ..Default::default()
    };
    store_op(21, &mut op)?;
    Ok(op.b0 || !op.b1)
}

fn extract_spec(spec: *const c_void) -> Result<CSpecPreaggInfo, SiftError> {
    let mut info = MaybeUninit::<CSpecPreaggInfo>::zeroed();
    let mut op = CStorePgOp {
        n0: 0,
        p0: spec.cast_mut(),
        p1: info.as_mut_ptr().cast(),
        ..Default::default()
    };
    store_op(20, &mut op)?;
    // SAFETY: op 20/0 fully initialized `info`.
    Ok(unsafe { info.assume_init() })
}

fn preagg_uses_scope_summary(spec: *const c_void, sp: &CSpecPreaggInfo) -> Result<bool, SiftError> {
    if !sp.has_route || !sp.route_has_keys || sp.route_summary_oid == 0 || !sp.has_ext || !sp.unnest
    {
        return Ok(false);
    }
    let mut op = CStorePgOp {
        n0: 9,
        p0: spec.cast_mut(),
        ..Default::default()
    };
    store_op(21, &mut op)?;
    Ok(op.b0)
}

fn preagg_answered_impl(
    relid: u32,
    is_table: bool,
    spec: *const c_void,
    quals: *mut c_void,
) -> Result<f64, SiftError> {
    let sp = extract_spec(spec)?;
    let st_ptr = store_from_oid_impl(relid)?;
    // SAFETY: `st_ptr` is valid.
    let st = unsafe { &*st_ptr };
    if !st.spec.preagg
        || sp.tid_range
        || sp.has_scope_weights
        || sp.rows
        || sp.lock_k > 0
        || sp.affine
    {
        return Ok(0.0);
    }
    let mut cx = StoreMcxtGuard::new_allocset(ptr::null_mut(), c"sift f2 preagg answered")?;
    cx.switch_to()?;
    let mut el = CStorePgOp {
        n0: 2,
        p0: spec.cast_mut(),
        ..Default::default()
    };
    store_op(20, &mut el)?;
    if !el.b0 {
        return Ok(0.0);
    }
    let (elem_dims, fonly) = (el.u0, el.u1);
    let rel = pg_open_rel(relid, 0)?;
    let res = (|| -> Result<f64, SiftError> {
        if !synopsis_has_preagg(rel, ptr::null())? {
            return Ok(0.0);
        }
        let mut po = CStorePgOp {
            n0: 2,
            p0: rel,
            b0: false,
            ..Default::default()
        };
        store_op(13, &mut po)?;
        let plan = po.p1.cast::<CPlanSnapshot>();
        // SAFETY: `plan` is valid.
        let pl = unsafe { &*plan };
        if pl.total_rows <= pl.total_dead {
            return Ok(0.0);
        }
        if !synopsis_has_preagg(rel, plan)? {
            return Ok(0.0);
        }
        let vis = if is_table {
            1.0
        } else {
            let mut vo = CStorePgOp {
                n0: 6,
                p0: rel,
                ..Default::default()
            };
            store_op(21, &mut vo)?;
            vo.d0
        };
        if vis <= 0.0 {
            return Ok(0.0);
        }
        let mut co_op = CStorePgOp {
            n0: 5,
            p0: spec.cast_mut(),
            ..Default::default()
        };
        store_op(20, &mut co_op)?;
        let count_only = sp.count_only_base && quals.is_null() && co_op.b0;
        let mut gr_op = CStorePgOp {
            n0: 7,
            ..Default::default()
        };
        store_op(20, &mut gr_op)?;
        let gran_rows = gr_op.u0;
        let mut cands: Vec<(*const CSiftPartDesc, u64)> = Vec::new();
        let mut rows_vec: Vec<PreaggPartRows> = Vec::new();
        let np = pl.npartitions.max(0) as usize;
        for i in 0..np {
            // SAFETY: `pl.partlists` holds `np` entries.
            let plist = unsafe { &*pl.partlists.add(i) };
            let parts = unsafe {
                crate::guard::opt_slice(
                    plist.parts.cast::<CSiftPartDesc>(),
                    plist.nparts.max(0) as usize,
                )
            };
            for d in parts {
                if (d.ext_flags & SIFT_PART_EXT_PREAGG) == 0
                    || d.nrows == 0
                    || d.col_delta_blk != PG_INVALID_BLOCK
                {
                    continue;
                }
                cands.push((d, plist.part_id));
                rows_vec.push(PreaggPartRows {
                    nrows: d.nrows,
                    ndead: d.ndead,
                });
            }
        }
        let query = PreaggQuery {
            total_rows: pl.total_rows,
            gran_rows,
            unnest: sp.has_ext,
            count_only,
        };
        let share = preagg_answered(query, &rows_vec, |idx, put| {
            let (d, pid) = cands[idx];
            part_preagg_cov(
                rel, st, plan, is_table, d, pid, put, &sp, elem_dims, fonly, quals, cx.cx,
            )
        })?;
        Ok(share * vis)
    })();
    pg_close_rel(rel, 1);
    res
}

// ---- Vtable callbacks exported to `f2_store_pg.c` ----

/// # Safety
/// `SiftOrderOps.lead_att`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_order_lead_att(relid: u32, _is_table: bool) -> c_int {
    run_store(ptr::null_mut(), 0, || {
        let st = store_from_oid_impl(relid)?;
        // SAFETY: `st` and `st.schema.cols` are valid.
        unsafe {
            if (*st).nkey >= 1 {
                Ok(c_int::from(
                    (*(*(*st).schema).cols.add(usize::from((*st).key_cols[0]))).attno,
                ))
            } else {
                Ok(0)
            }
        }
    })
}

/// # Safety
/// `SiftPreaggOps.keeps_cubes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_keeps_cubes(relid: u32, _is_table: bool) -> bool {
    run_store(ptr::null_mut(), false, || {
        let st = store_from_oid_impl(relid)?;
        // SAFETY: `st` is valid.
        Ok(unsafe { (*st).spec.preagg })
    })
}

/// # Safety
/// `SiftPreaggOps.answered`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_answered(
    relid: u32,
    is_table: bool,
    spec: *const c_void,
    quals: *mut c_void,
) -> f64 {
    run_store(ptr::null_mut(), 0.0, || {
        preagg_answered_impl(relid, is_table, spec, quals)
    })
}

/// # Safety
/// `SiftPreaggOps.stored_share`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_stored_share(spec: *const c_void) -> f64 {
    run_store(ptr::null_mut(), 0.0, || {
        let sp = extract_spec(spec)?;
        if preagg_uses_scope_summary(spec, &sp)? {
            let base = pg_open_rel(sp.relid, 0)?;
            let res = match pg_open_rel(sp.route_summary_oid, 0) {
                Ok(sum) => {
                    let mut sh = CStorePgOp {
                        n0: 7,
                        p0: base,
                        p1: sum,
                        ..Default::default()
                    };
                    let out = store_op(21, &mut sh).map(|()| sh.d0);
                    pg_close_rel(sum, 1);
                    out
                }
                Err(e) => Err(e),
            };
            pg_close_rel(base, 1);
            return res;
        }
        let derived = if sp.derived_list_preagg != 0 {
            sp.derived_list_preagg
        } else {
            sp.derived_preagg
        };
        if derived == 0 {
            return preagg_answered_impl(sp.relid, sp.is_table, spec, ptr::null_mut());
        }
        let base = pg_open_rel(sp.relid, 0)?;
        let res = (|| -> Result<f64, SiftError> {
            let heap = if sp.is_table {
                base
            } else {
                let mut hi = CStorePgOp {
                    n0: 15,
                    p0: base,
                    ..Default::default()
                };
                store_op(21, &mut hi)?;
                pg_open_rel(hi.u0 as u32, 0)?
            };
            let mut io = CStorePgOp {
                n0: 0,
                u0: u64::from(derived),
                ..Default::default()
            };
            let ir = store_op(0, &mut io);
            let share_res = match ir {
                Ok(()) => {
                    let mut sh = CStorePgOp {
                        n0: 8,
                        p0: heap,
                        p1: io.p0,
                        p2: base,
                        ..Default::default()
                    };
                    let out = store_op(21, &mut sh).map(|()| sh.d0);
                    pg_close_rel(io.p0, 1);
                    out
                }
                Err(e) => Err(e),
            };
            if heap != base {
                pg_close_rel(heap, 1);
            }
            share_res
        })();
        pg_close_rel(base, 1);
        res
    })
}

/// # Safety
/// `SiftPreaggOps.stored_read_cost`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_stored_read_cost(
    spec: *const c_void,
    rows: f64,
    stored: f64,
    summary_oid_out: *mut u32,
) -> f64 {
    run_store(ptr::null_mut(), 0.0, || {
        if !summary_oid_out.is_null() {
            // SAFETY: caller provides writable `summary_oid_out`.
            unsafe { summary_oid_out.write(0) };
        }
        let sp = extract_spec(spec)?;
        let summary_oid = if preagg_uses_scope_summary(spec, &sp)? {
            sp.route_summary_oid
        } else if sp.derived_list_preagg != 0 {
            sp.derived_list_preagg
        } else if sp.derived_preagg != 0 {
            sp.derived_preagg
        } else {
            0
        };
        if summary_oid == 0 || stored <= 0.0 {
            return Ok(0.0);
        }
        let rel = pg_open_rel(summary_oid, 0)?;
        let res = (|| -> Result<(f64, bool, f64), SiftError> {
            let mut nb = CStorePgOp {
                n0: 11,
                p0: rel,
                ..Default::default()
            };
            store_op(21, &mut nb)?;
            let rel_pages = nb.u0 as f64;
            let need_rp = !(sp.prune_share_ppm > 0 && sp.prune_share_ppm < 1_000_000)
                && !sp.is_table
                && sp.nparts == 0
                && sp.relid != 0
                && sp.has_vqual;
            let rp = if need_rp {
                let mut rpo = CStorePgOp {
                    n0: 10,
                    p0: spec.cast_mut(),
                    ..Default::default()
                };
                store_op(21, &mut rpo)?;
                rpo.d0
            } else {
                1.0
            };
            Ok((rel_pages, need_rp, rp))
        })();
        pg_close_rel(rel, 1);
        let (rel_pages, need_rp, rp) = res?;
        let (pages, decode_work) = scale_preagg_stored_read_pages(
            rel_pages,
            rows,
            stored,
            sp.has_route.then_some(sp.route_share),
            sp.prune_share_ppm,
            need_rp.then_some(rp),
            (sp.key_runs > 0).then_some(sp.key_share),
        );
        if !summary_oid_out.is_null() {
            // SAFETY: caller provides writable `summary_oid_out`.
            unsafe { summary_oid_out.write(summary_oid) };
        }
        let mut wk = CStorePgOp {
            n0: 12,
            d0: pages,
            d1: decode_work,
            ..Default::default()
        };
        store_op(21, &mut wk)?;
        Ok(wk.d0)
    })
}
