use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_f2_part::store::cover::PreaggPartRows;
use sift_f2_part::store::cover::PreaggQuery;
use sift_f2_part::store::cover::preagg_answered;
use sift_f2_part::store::ops::RowAggCheckItem;
use sift_f2_part::store::ops::cube_granule_coverage_ratio;
use sift_f2_part::store::ops::cube_matches_row_spec;
use sift_f2_part::store::ops::scale_preagg_stored_read_pages;
use sift_host::SiftError;

use crate::f2::storage::abi::structs::{CSiftF2Store, CSiftPart, CSiftPartDesc};
use crate::f2::storage::build::scan::types::CSiftF2GranOffer;
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::host::sift_agg_preagg_find_cal_dim;
use crate::host::sift_agg_preagg_find_dim_kind;
use crate::host::sift_agg_preagg_row_dim;
use crate::host::{
    sift_agg_preagg_find_dim, sift_agg_preagg_find_dist, sift_agg_preagg_find_meas,
    sift_agg_preagg_fn_map,
};

use crate::storage::store::pg::pg_close_rel;
use crate::storage::store::pg::pg_open_rel;
use crate::storage::store::pg::pg_part_open_desc;
use crate::storage::store::scan::store_part_phys_impl;
use crate::storage::store::store_from_oid_impl;
use crate::storage::store::types::CPlanSnapshot;
use crate::storage::store::types::CQualInfo;
use crate::storage::store::types::CSiftPreaggPart;
use crate::storage::store::types::CSpecColInfo;
use crate::storage::store::types::CSpecPreaggInfo;
use crate::storage::store::types::JOIN_INNER_EQUI;
use crate::storage::store::types::JOIN_SEMI_EQUI;
use crate::storage::store::types::PG_INVALID_BLOCK;
use crate::storage::store::types::PG_NUMERICOID;
use crate::storage::store::types::SAGG_AVG;
use crate::storage::store::types::SAGG_BOOL_AND;
use crate::storage::store::types::SAGG_BOOL_OR;
use crate::storage::store::types::SAGG_C_F64;
use crate::storage::store::types::SAGG_C_TEXT;
use crate::storage::store::types::SAGG_COUNT;
use crate::storage::store::types::SAGG_COUNT_DISTINCT;
use crate::storage::store::types::SAGG_COUNT_ROWS;
use crate::storage::store::types::SAGG_COUNT_STAR;
use crate::storage::store::types::SAGG_GROUPING;
use crate::storage::store::types::SAGG_J_RANGE_SMALL;
use crate::storage::store::types::SAGG_SUM;
use crate::storage::store::types::SIFT_COLS_INT;
use crate::storage::store::types::SIFT_COLT_TEXT;
use crate::storage::store::types::SIFT_PART_EXT_PREAGG;
use crate::storage::store::types::SIFT_PCUBE_ELEMENTS;
use crate::storage::store::types::SIFT_PCUBE_KIND;
use crate::storage::store::types::SIFT_PDIM_DICT32;
use crate::storage::store::types::SIFT_PDIM_INT64;
use crate::storage::store::types::SIFT_PDIM_NULLFLAG;
use crate::storage::store::types::SIFT_PMEAS_F4;
use crate::storage::store::types::SIFT_PREAGG_MAX_CUBES;
use crate::storage::store::types::SIFT_PREAGG_MAX_DIMS;
use crate::storage::store::types::SIFT_PREAGG_MAX_MEAS;
use crate::storage::store::types::SOURCE_ATTRIBUTE;
use crate::storage::store::types::SOURCE_ELEMENT;
use crate::storage::store::types::StoreMcxtGuard;
use crate::storage::store::types::run_store;

fn agg_class(typid: u32) -> Result<c_int, SiftError> {
    let op_class = crate::storage::store::op_dispatch::agg_class(typid);
    Ok(op_class)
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

fn heap_att_leaf(
    rel: *mut sift_abi::HostRel,
    st: &CSiftF2Store,
    att: i16,
) -> Result<c_int, SiftError> {
    if att <= 0 {
        return Ok(-1);
    }
    let op_att =
        unsafe { crate::storage::store::types::sift_store_index_att(rel, c_int::from(att)) };
    let idx_att = op_att;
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
    rel: *mut sift_abi::HostRel,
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
    let (op_valid, op_count) = crate::storage::store::op_dispatch_meta::quals(
        quals,
        qbuf.as_mut_ptr().cast(),
        qbuf.len() as c_int,
    )?;
    if !op_valid {
        return Ok(false);
    }
    let n = op_count.max(0) as usize;
    for q in &qbuf[..n] {
        let raw_leaf = heap_att_leaf(rel, st, q.attno)?;
        let leaf = phys_leaf(st, phys, raw_leaf);
        if leaf < 0 {
            return Ok(false);
        }
        // SAFETY: `st.schema.cols` covers `raw_leaf`.
        let d = unsafe { (*st.schema).cols.add(raw_leaf as usize) };
        let dref = unsafe { &*d };
        let has_path = !dref.path.is_null() && unsafe { *dref.path != 0 };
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
        let dim = unsafe { sift_agg_preagg_find_dim(cd as *const SiftPreaggCubeDesc, leaf) };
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
    rel: *mut sift_abi::HostRel,
    st: &CSiftF2Store,
    phys: *const i16,
    cd: &SiftPreaggCubeDesc,
    sp: &CSpecPreaggInfo,
    elem_dims: u64,
    fonly: u64,
    quals: *mut c_void,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let want_kind = if sift_agg_preagg_fn_map(u32::from(sp.elem_fn)) {
            SIFT_PCUBE_ELEMENTS
        } else {
            SIFT_PCUBE_KIND
        };
        if (cd.flags & SIFT_PCUBE_KIND) != want_kind || sp.has_resid {
            return Ok(false);
        }
        let cd_ptr = cd as *const SiftPreaggCubeDesc;
        for d in 0..sp.ndims.max(0) as usize {
            let mode = sp.dim_mode[d];
            if mode == SAGG_J_RANGE_SMALL as u8 {
                let raw_rleaf = if (sp.dim_ok[d] & 2) != 0 {
                    heap_att_leaf(rel, st, sp.dim_fatt[d])?
                } else {
                    -1
                };
                let rleaf = phys_leaf(st, phys, raw_rleaf);
                let dim = if rleaf >= 0 {
                    sift_agg_preagg_find_dim(cd_ptr, rleaf)
                } else {
                    -1
                };
                if rleaf < 0 || (dim < 0 && !is_sort_key_leaf(st, raw_rleaf)) {
                    return Ok(false);
                }
            } else if (mode != JOIN_INNER_EQUI && mode != JOIN_SEMI_EQUI) || (sp.dim_ok[d] & 1) == 0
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
            let dim = sift_agg_preagg_find_dim(cd_ptr, leaf);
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
                if cd.bin_meas == 0 || c_int::from(cd.meas_leaf[(cd.bin_meas - 1) as usize]) != leaf
                {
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
                let mut offer: CSiftF2GranOffer = core::mem::zeroed();
                offer.schema = st.schema.cast();
                let cal = if leaf >= 0 {
                    sift_agg_preagg_find_cal_dim(
                        (&raw const offer),
                        cd_ptr,
                        raw_leaf,
                        leaf,
                        kc.stride_us,
                        kc.origin,
                        kc.date_source,
                    )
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
                    sift_agg_preagg_find_dim(cd_ptr, leaf)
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
                let raw_leaf = if a.src == SOURCE_ELEMENT {
                    sp.elem_col_leaf[a.slot as usize]
                } else {
                    spec_col_leaf(st, a)
                };
                let leaf = phys_leaf(st, phys, raw_leaf);
                if leaf < 0 {
                    return Ok(false);
                }
                let dist = sift_agg_preagg_find_dist(cd_ptr, leaf);
                let want_dk = if is_text {
                    SIFT_PDIM_DICT32
                } else {
                    SIFT_PDIM_INT64
                };
                let dk = sift_agg_preagg_find_dim_kind(cd_ptr, leaf, u32::from(want_dk));
                if dist < 0
                    && (a.src != SOURCE_ATTRIBUTE
                        || (dk < 0 && (is_text || !is_sort_key_leaf(st, raw_leaf))))
                {
                    return Ok(false);
                }
                continue;
            }
            let leaf = phys_leaf(st, phys, sp.elem_col_leaf[a.slot as usize]);
            let dim = if leaf >= 0 {
                sift_agg_preagg_find_dim(cd_ptr, leaf)
            } else {
                -1
            };
            let meas = if leaf >= 0 {
                sift_agg_preagg_find_meas(cd_ptr, leaf)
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
    rel: *mut sift_abi::HostRel,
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
    let ef_exact = unsafe { crate::storage::store::op_dispatch::sift_agg_exact_float };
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
        ef_exact,
    );
    if !ok {
        return Ok(false);
    }
    quals_match_cube(rel, st, phys, cd, quals, false)
}

fn cube_matches_any(
    rel: *mut sift_abi::HostRel,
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
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    pp: &CSiftPreaggPart,
    cd: &SiftPreaggCubeDesc,
) -> Result<f64, SiftError> {
    if pp.ngranules == 0 {
        return Ok(0.0);
    }
    let mut dir = vec![0u32; pp.ngranules as usize + 1];
    let op_exists = crate::storage::store::op_dispatch_meta::read_preagg(
        rel,
        part.cast_mut(),
        dir.as_mut_ptr().cast(),
        u64::from(cd.gran_dir_off),
        (u64::from(pp.ngranules) + 1) * size_of::<u32>() as u64,
    )?;
    if !op_exists {
        return Ok(0.0);
    }
    Ok(cube_granule_coverage_ratio(&dir, pp.ngranules))
}

fn part_preagg_cov(
    rel: *mut sift_abi::HostRel,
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
    cx: *mut sift_abi::HostMemCtx,
) -> Result<f64, SiftError> {
    let (get_found, get_count, get_descs, get_physical, get_coverage, get_loaded) =
        crate::storage::store::op_dispatch_meta::cached_preagg(
            plan.cast_mut().cast(),
            core::ptr::from_ref(st).cast_mut(),
            d.cast_mut().cast(),
        )?;
    let mut cov = 0.0f64;
    if !get_found {
        let part = pg_part_open_desc(rel, d, part_id as u32)?;
        let pp = preagg_part_open(rel, part)?;
        let phys = if !part.is_null() && is_table {
            let cm_map = crate::storage::store::op_dispatch::build_map(
                core::ptr::from_ref(st).cast_mut(),
                rel,
                part,
                cx,
            )?;
            store_part_phys_impl(st, cm_map.cast(), cx)?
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
            let cd = unsafe { &*(&raw const pp_ref.cube[k]) };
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
            crate::storage::store::op_dispatch_meta::cache_preagg(
                plan.cast_mut().cast(),
                core::ptr::from_ref(st).cast_mut(),
                d.cast_mut().cast(),
                ncubes as c_int,
                cubes_p,
                phys.cast_mut().cast(),
                cov_buf.as_ptr().cast_mut().cast(),
                cov_loaded,
            )?;
        }
    } else {
        let ncubes = get_count.max(0) as usize;
        let cubes =
            unsafe { crate::guard::opt_slice(get_descs.cast::<SiftPreaggCubeDesc>(), ncubes) };
        let phys = get_physical.cast::<i16>();
        let cov_loaded = get_loaded;
        let cov_cached = unsafe { crate::guard::opt_slice(get_coverage.cast::<f64>(), ncubes) };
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
                    crate::storage::store::op_dispatch_meta::set_coverage(
                        plan.cast_mut().cast(),
                        core::ptr::from_ref(st).cast_mut(),
                        d.cast_mut().cast(),
                        k as c_int,
                        cv,
                    )?;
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
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
) -> Result<*const CSiftPreaggPart, SiftError> {
    if part.is_null() {
        return Ok(ptr::null());
    }
    let po_preagg = crate::storage::store::op_dispatch_meta::open_preagg(rel, part.cast_mut())?;
    Ok(po_preagg.cast())
}

fn synopsis_has_preagg(
    rel: *mut sift_abi::HostRel,
    plan: *const CPlanSnapshot,
) -> Result<bool, SiftError> {
    let (op_found, op_has_info) =
        crate::storage::store::op_dispatch_meta::has_preagg(rel, plan.cast_mut().cast())?;
    Ok(op_found || !op_has_info)
}

fn extract_spec(spec: *const c_void) -> Result<CSpecPreaggInfo, SiftError> {
    let mut info = MaybeUninit::<CSpecPreaggInfo>::zeroed();
    crate::storage::store::op_spec::extract_spec_info(spec.cast_mut(), info.as_mut_ptr().cast());
    // SAFETY: extract_spec_info fully initialized `info`.
    Ok(unsafe { info.assume_init() })
}

fn preagg_uses_scope_summary(spec: *const c_void, sp: &CSpecPreaggInfo) -> Result<bool, SiftError> {
    if !sp.has_route || !sp.route_has_keys || sp.route_summary_oid == 0 || !sp.has_ext || !sp.unnest
    {
        return Ok(false);
    }
    crate::storage::store::op_dispatch_meta::scope_eligible(spec.cast_mut())
}

fn preagg_answered_impl(
    relid: u32,
    is_table: bool,
    spec: *const c_void,
    quals: *mut c_void,
) -> Result<f64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let sp = extract_spec(spec)?;
        let st_ptr = store_from_oid_impl(relid)?;
        let st = &*st_ptr;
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
        cx.switch_to();
        let (el_cubeable, el_dims, el_filters) =
            crate::storage::store::op_spec::cubeable(spec.cast_mut())?;
        if !el_cubeable {
            return Ok(0.0);
        }
        let (elem_dims, fonly) = (el_dims, el_filters);
        let rel = pg_open_rel(relid)?;
        let res = (|| -> Result<f64, SiftError> {
            if !synopsis_has_preagg(rel.cast(), ptr::null())? {
                return Ok(0.0);
            }
            let po_plan = crate::storage::store::op_dispatch::cached_plan(rel.cast(), false)?;
            let plan = po_plan.cast::<CPlanSnapshot>();
            let pl = &*plan;
            if pl.total_rows <= pl.total_dead {
                return Ok(0.0);
            }
            if !synopsis_has_preagg(rel.cast(), plan)? {
                return Ok(0.0);
            }
            let vis = if is_table {
                1.0
            } else {
                let vo_share = crate::storage::store::op_dispatch_meta::visible(rel.cast())?;
                vo_share
            };
            if vis <= 0.0 {
                return Ok(0.0);
            }
            let co_op_only = crate::storage::store::op_dispatch_meta::count_only(spec.cast_mut())?;
            let count_only = sp.count_only_base && quals.is_null() && co_op_only;
            let gr_op_rows = crate::storage::store::op_dispatch::sift_pg_map_granule_rows();
            let gran_rows = u64::from(gr_op_rows);
            let mut cands: Vec<(*const CSiftPartDesc, u64)> = Vec::new();
            let mut rows_vec: Vec<PreaggPartRows> = Vec::new();
            let np = pl.npartitions.max(0) as usize;
            for plist in sift_pg_base::guard::opt_slice(pl.partlists, np) {
                let parts = crate::guard::opt_slice(plist.parts, plist.nparts.max(0) as usize);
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
                    rel.cast(),
                    st,
                    plan,
                    is_table,
                    d,
                    pid,
                    put,
                    &sp,
                    elem_dims,
                    fonly,
                    quals,
                    cx.cx,
                )
            })?;
            Ok(share * vis)
        })();
        pg_close_rel(rel.cast(), true);
        res
    }
}

// ---- Vtable callbacks exported to `f2_store_pg.c` ----

/// # Safety
/// `SiftOrderOps.lead_att`.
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
pub unsafe extern "C" fn sift_rs_preagg_keeps_cubes(relid: u32, _is_table: bool) -> bool {
    run_store(ptr::null_mut(), false, || {
        let st = store_from_oid_impl(relid)?;
        // SAFETY: `st` is valid.
        Ok(unsafe { (*st).spec.preagg })
    })
}

/// # Safety
/// `SiftPreaggOps.answered`.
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
pub unsafe extern "C" fn sift_rs_preagg_stored_share(spec: *const c_void) -> f64 {
    run_store(ptr::null_mut(), 0.0, || {
        let sp = extract_spec(spec)?;
        if preagg_uses_scope_summary(spec, &sp)? {
            let base = pg_open_rel(sp.relid)?;
            let res = match pg_open_rel(sp.route_summary_oid) {
                Ok(sum) => {
                    let out = crate::storage::store::op_dispatch_meta::stored_share(base, sum);
                    pg_close_rel(sum.cast(), true);
                    out
                }
                Err(e) => Err(e),
            };
            pg_close_rel(base.cast(), true);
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
        let base = pg_open_rel(sp.relid)?;
        let res = (|| -> Result<f64, SiftError> {
            let heap = if sp.is_table {
                base
            } else {
                let hi_oid =
                    unsafe { crate::storage::store::types::sift_store_heap_oid(base.cast()) };
                pg_open_rel(hi_oid as u32)?
            };
            let share_res = match pg_open_rel(derived) {
                Ok(index) => {
                    let out = crate::storage::store::op_dispatch_meta::derived_share(
                        heap.cast(),
                        index.cast(),
                        base,
                    );
                    pg_close_rel(index.cast(), true);
                    out
                }
                Err(e) => Err(e),
            };
            if heap != base {
                pg_close_rel(heap.cast(), true);
            }
            share_res
        })();
        pg_close_rel(base.cast(), true);
        res
    })
}

/// # Safety
/// `SiftPreaggOps.stored_read_cost`.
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
        let rel = pg_open_rel(summary_oid)?;
        let res = (|| -> Result<(f64, bool, f64), SiftError> {
            let nb_blocks = crate::storage::store::op_dispatch_meta::blocks(rel.cast())?;
            let rel_pages = nb_blocks as f64;
            let need_rp = !(sp.prune_share_ppm > 0 && sp.prune_share_ppm < 1_000_000)
                && !sp.is_table
                && sp.nparts == 0
                && sp.relid != 0
                && sp.has_vqual;
            let rp = if need_rp {
                let rpo_prune = crate::storage::store::op_spec::range_prune(spec.cast_mut())?;
                rpo_prune
            } else {
                1.0
            };
            Ok((rel_pages, need_rp, rp))
        })();
        pg_close_rel(rel.cast(), true);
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
        let wk_cost = (pages * crate::storage::store::op_dispatch::SIFT_PREAGG_PAGE_READ_WORK
            + decode_work)
            * crate::storage::store::op_dispatch::SIFT_PREAGG_STORED_WORK_COST;
        Ok(wk_cost)
    })
}
