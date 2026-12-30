use super::op_dispatch::agg_class;
use super::op_spec::PreaggSpec;
use crate::f2::storage::abi::structs::{CSiftF2Store, CSiftPart, CSiftPartDesc};
use crate::f2::storage::build::scan::types::CSiftF2GranOffer;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::preagg::types::SiftPreaggCubeDesc;
use crate::host::{
    sift_agg_preagg_find_cal_dim, sift_agg_preagg_find_dim, sift_agg_preagg_find_dim_kind,
    sift_agg_preagg_find_dist, sift_agg_preagg_find_meas, sift_agg_preagg_fn_map,
    sift_agg_preagg_row_dim,
};
use crate::storage::store::pg::{pg_close_rel, pg_open_rel, pg_part_open_desc};
use crate::storage::store::scan::store_part_phys_impl;
use crate::storage::store::store_from_oid_impl;
use crate::storage::store::types::{
    CPlanSnapshot, CQualInfo, CSiftPreaggPart, CSpecColInfo, CSpecPreaggInfo, JOIN_INNER_EQUI,
    JOIN_SEMI_EQUI, PG_INVALID_BLOCK, PG_NUMERICOID, SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR,
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR,
    SAGG_GROUPING, SAGG_J_RANGE_SMALL, SAGG_SUM, SIFT_COLS_INT, SIFT_COLT_TEXT,
    SIFT_PART_EXT_PREAGG, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    SIFT_PDIM_NULLFLAG, SIFT_PMEAS_F4, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_MEAS, SOURCE_ATTRIBUTE, SOURCE_ELEMENT, StoreMcxtGuard, run_store,
};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_part::store::cover::CubeCoverage;
use sift_f2_part::store::cover::{PreaggPartRows, PreaggQuery, preagg_answered};
use sift_f2_part::store::ops::{
    RowAggCheckItem, cube_granule_coverage_ratio, cube_matches_row_spec,
    scale_preagg_stored_read_pages,
};
use sift_host::SiftError;
fn is_sort_key_leaf(st: &CSiftF2Store, leaf: c_int) -> bool {
    for i in 0..st.nkey.max(0) as usize {
        if c_int::from(st.key_cols[i]) == leaf {
            return true;
        }
    }
    false
}
struct CubeMatch<'a> {
    rel: *mut sift_abi::HostRel,
    store: &'a CSiftF2Store,
    att_first: &'a [c_int],
    physical: &'a [i16],
    quals: *mut sift_abi::PgList,
}
impl CubeMatch<'_> {
    fn phys_leaf(&self, leaf: c_int) -> c_int {
        if leaf < 0 || leaf >= self.store.ncols {
            -1
        } else if self.physical.is_empty() {
            leaf
        } else {
            c_int::from(self.physical[leaf as usize])
        }
    }
    fn att_leaf(&self, att: c_int) -> c_int {
        if att >= 1 && att <= self.store.natts {
            self.att_first[att as usize]
        } else {
            -1
        }
    }
    fn heap_att_leaf(&self, att: i16) -> c_int {
        if att <= 0 {
            return -1;
        }
        let index = unsafe { super::types::sift_store_index_att(self.rel, c_int::from(att)) };
        self.att_leaf(index)
    }
    fn spec_col_leaf(&self, c: &CSpecColInfo) -> c_int {
        if c.jleaf > 0 {
            c_int::from(c.jleaf) - 1
        } else {
            self.att_leaf(c_int::from(c.attno))
        }
    }
    fn quals_match_cube(
        &self,
        cd: &SiftPreaggCubeDesc,
        is_unnest: bool,
    ) -> Result<bool, SiftError> {
        let st = self.store;
        let quals = self.quals;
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
            let raw_leaf = self.heap_att_leaf(q.attno);
            let leaf = self.phys_leaf(raw_leaf);
            if leaf < 0 {
                return Ok(false);
            }
            let Some(dref) =
                (unsafe { crate::f2::storage::abi::ColSchemaRef::from_ptr(st.schema) })
                    .and_then(|sv| sv.col(raw_leaf as usize))
            else {
                return Ok(false);
            };
            let d = core::ptr::from_ref(dref);
            let has_path = !dref.path.is_null() && unsafe { *dref.path != 0 };
            let row_dim = unsafe { sift_agg_preagg_row_dim(d.cast()) };
            let cls = agg_class(q.vartype);
            let type_ok = if cls == SAGG_C_TEXT as c_int {
                dref.r#type == SIFT_COLT_TEXT
            } else {
                dref.store == SIFT_COLS_INT
            };
            if has_path || !row_dim || !type_ok {
                return Ok(false);
            }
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
        &self,
        cd: &SiftPreaggCubeDesc,
        sp: &CSpecPreaggInfo,
        elem_dims: u64,
        fonly: u64,
    ) -> Result<bool, SiftError> {
        let st = self.store;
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
                        self.heap_att_leaf(sp.dim_fatt[d])
                    } else {
                        -1
                    };
                    let rleaf = self.phys_leaf(raw_rleaf);
                    let dim = if rleaf >= 0 {
                        sift_agg_preagg_find_dim(cd_ptr, rleaf)
                    } else {
                        -1
                    };
                    if rleaf < 0 || (dim < 0 && !is_sort_key_leaf(st, raw_rleaf)) {
                        return Ok(false);
                    }
                } else if (mode != JOIN_INNER_EQUI && mode != JOIN_SEMI_EQUI)
                    || (sp.dim_ok[d] & 1) == 0
                {
                    return Ok(false);
                }
            }
            for c in 0..sp.elem_ncols.max(0) as usize {
                if ((elem_dims >> c) & 1) == 0 {
                    continue;
                }
                let leaf = self.phys_leaf(sp.elem_col_leaf[c]);
                if leaf < 0 {
                    return Ok(false);
                }
                let is_text = agg_class(sp.elem_col_type[c]) == SAGG_C_TEXT as c_int;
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
                    if cd.bin_meas == 0
                        || c_int::from(cd.meas_leaf[(cd.bin_meas - 1) as usize]) != leaf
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
                    let raw_leaf = self.spec_col_leaf(kc);
                    let leaf = self.phys_leaf(raw_leaf);
                    let mut offer = CSiftF2GranOffer::default();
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
                    let leaf = self.phys_leaf(sp.elem_col_leaf[0]);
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
                    let is_text = agg_class(a.typid) == SAGG_C_TEXT as c_int;
                    let raw_leaf = if a.src == SOURCE_ELEMENT {
                        sp.elem_col_leaf[a.slot as usize]
                    } else {
                        self.spec_col_leaf(a)
                    };
                    let leaf = self.phys_leaf(raw_leaf);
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
                let leaf = self.phys_leaf(sp.elem_col_leaf[a.slot as usize]);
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
                            != (agg_class(a.typid) == SAGG_C_F64 as c_int))
                {
                    return Ok(false);
                }
            }
            self.quals_match_cube(cd, true)
        }
    }
    fn collect_leaf_text(&self, cols: &[CSpecColInfo]) -> Vec<(c_int, bool)> {
        cols.iter()
            .map(|c| {
                (
                    self.phys_leaf(self.spec_col_leaf(c)),
                    agg_class(c.typid) == SAGG_C_TEXT as c_int,
                )
            })
            .collect()
    }
    fn cube_matches_row(
        &self,
        cd: &SiftPreaggCubeDesc,
        sp: &CSpecPreaggInfo,
    ) -> Result<bool, SiftError> {
        let nk = sp.nkeys.max(0) as usize;
        let nf = sp.nfcols.max(0) as usize;
        let na = sp.naggs.max(0) as usize;
        if nk > SIFT_PREAGG_MAX_DIMS || nf > SIFT_PREAGG_MAX_DIMS || na > SIFT_PREAGG_MAX_MEAS {
            return Ok(false);
        }
        let ks = self.collect_leaf_text(&sp.keys[..nk]);
        let fs = self.collect_leaf_text(&sp.fcols[..nf]);
        let mut items = Vec::with_capacity(na);
        for j in 0..na {
            let a = &sp.aggs[j];
            let cls = agg_class(a.typid);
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
                phys_leaf: self.phys_leaf(self.spec_col_leaf(a)),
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
        self.quals_match_cube(cd, false)
    }

    fn matches(
        &self,
        cd: &SiftPreaggCubeDesc,
        sp: &CSpecPreaggInfo,
        elem_dims: u64,
        fonly: u64,
    ) -> Result<bool, SiftError> {
        if sp.has_ext {
            self.cube_matches_unnest(cd, sp, elem_dims, fonly)
        } else {
            self.cube_matches_row(cd, sp)
        }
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

#[derive(Clone, Copy)]
struct CachedPreagg<'a> {
    cubes: &'a [SiftPreaggCubeDesc],
    physical: &'a [i16],
    coverage: CubeCoverage<SIFT_PREAGG_MAX_CUBES>,
}
struct PreaggPlan<'a> {
    plan: *const CPlanSnapshot,
    store: &'a CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    cx: *mut sift_abi::HostMemCtx,
    quals: *mut sift_abi::PgList,
    is_table: bool,
    sp: &'a CSpecPreaggInfo,
    elem_dims: u64,
    fonly: u64,
}
impl PreaggPlan<'_> {
    fn cached(&self, d: &CSiftPartDesc) -> Result<Option<CachedPreagg<'_>>, SiftError> {
        let nc = self.store.ncols;
        unsafe {
            pg_try(move || {
                let (mut loaded, mut count) = (0u64, 0 as c_int);
                let (mut cubes, mut phys, mut cov) = (ptr::null(), ptr::null(), ptr::null());
                let found = crate::f2::storage::root::cache::views::sift_plan_preagg_get(
                    self.plan.cast(),
                    d.part_gen,
                    d.header_blk,
                    self.store.schema_hash,
                    nc,
                    &mut count,
                    &mut cubes,
                    &mut phys,
                    &mut loaded,
                    &mut cov,
                );
                if !found {
                    return None;
                }
                Some(CachedPreagg {
                    cubes: crate::guard::opt_slice(cubes.cast(), count.max(0) as usize),
                    physical: crate::guard::opt_slice(phys, nc.max(0) as usize),
                    coverage: CubeCoverage {
                        values: *cov.cast::<[f64; SIFT_PREAGG_MAX_CUBES]>(),
                        loaded,
                    },
                })
            })
        }
    }

    fn put(&mut self, d: &CSiftPartDesc, data: CachedPreagg<'_>) -> Result<(), SiftError> {
        let plan = self.plan;
        let schema_hash = self.store.schema_hash;
        unsafe {
            pg_try(move || {
                crate::f2::storage::root::cache::views::sift_plan_preagg_put(
                    plan.cast(),
                    d.part_gen,
                    d.header_blk,
                    schema_hash,
                    data.cubes.len() as c_int,
                    data.cubes.as_ptr().cast(),
                    if data.physical.is_empty() {
                        ptr::null()
                    } else {
                        data.physical.as_ptr()
                    },
                    data.physical.len() as c_int,
                    data.coverage.loaded,
                    data.coverage.values.as_ptr(),
                );
            })
        }
    }
    fn set_coverage(&self, d: &CSiftPartDesc, pos: c_int, coverage: f64) -> Result<(), SiftError> {
        unsafe {
            pg_try(move || {
                crate::f2::storage::root::cache::views::sift_plan_preagg_set_cov(
                    self.plan.cast(),
                    d.part_gen,
                    d.header_blk,
                    self.store.schema_hash,
                    pos,
                    coverage,
                );
            })
        }
    }
    fn part_coverage(
        &mut self,
        d: &CSiftPartDesc,
        part_id: u64,
        allow_put: bool,
    ) -> Result<f64, SiftError> {
        unsafe {
            let (rel, st, cx) = (self.rel, self.store, self.cx);
            let measure = |data: &mut CachedPreagg<'_>,
                           mut part: *mut CSiftPart,
                           mut header: Option<&CSiftPreaggPart>,
                           hit: bool| {
                let query = CubeMatch {
                    rel,
                    store: st,
                    att_first: crate::guard::opt_slice(st.att_first, st.natts.max(0) as usize + 1),
                    physical: data.physical,
                    quals: self.quals,
                };
                data.coverage.best_match(
                    data.cubes,
                    |cd| query.matches(cd, self.sp, self.elem_dims, self.fonly),
                    |i, cd| {
                        if header.is_none() {
                            part = pg_part_open_desc(rel, d, part_id as u32)?;
                            header = preagg_part_open(rel, part)?.as_ref();
                        }
                        let value = match header {
                            Some(pp) => cube_granule_coverage(rel, part, pp, cd)?,
                            None => 0.0,
                        };
                        if hit {
                            self.set_coverage(d, i as c_int, value)?;
                        }
                        Ok(value)
                    },
                )
            };
            if let Some(mut cached) = self.cached(d)? {
                return measure(&mut cached, ptr::null_mut(), None, true);
            }
            let part = pg_part_open_desc(rel, d, part_id as u32)?;
            let header = preagg_part_open(rel, part)?.as_ref();
            let physical = if !part.is_null() && self.is_table {
                let map = crate::storage::store::op_dispatch::build_map(
                    ptr::from_ref(st).cast_mut(),
                    rel,
                    part,
                    cx,
                )?;
                let phys = store_part_phys_impl(st, map.cast(), cx)?;
                crate::guard::opt_slice(phys, st.ncols.max(0) as usize)
            } else {
                &[]
            };
            let mut fresh = CachedPreagg {
                cubes: header.map_or(&[], |p| &p.cube[..usize::from(p.ncubes)]),
                physical,
                coverage: CubeCoverage {
                    values: [0.0; SIFT_PREAGG_MAX_CUBES],
                    loaded: 0,
                },
            };
            let best = measure(&mut fresh, part, header, false)?;
            if allow_put {
                self.put(d, fresh)?;
            }
            Ok(best)
        }
    }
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
unsafe fn preagg_answered_impl(
    relid: u32,
    is_table: bool,
    spec: &PreaggSpec<'_>,
    quals: *mut sift_abi::PgList,
) -> Result<f64, SiftError> {
    unsafe {
        let sp = &spec.info;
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
        let (el_cubeable, el_dims, el_filters) = spec.cubeable()?;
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
            let co_op_only = spec.count_only()?;
            let count_only = sp.count_only_base && quals.is_null() && co_op_only;
            let gr_op_rows = crate::storage::store::op_dispatch::sift_pg_map_granule_rows();
            let gran_rows = u64::from(gr_op_rows);
            let mut cands: Vec<(&CSiftPartDesc, u64)> = Vec::new();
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
            let mut coverage = PreaggPlan {
                plan,
                store: st,
                rel,
                cx: cx.cx,
                quals,
                is_table,
                sp,
                elem_dims,
                fonly,
            };
            let share = preagg_answered(query, &rows_vec, |idx, put| {
                let (d, pid) = cands[idx];
                coverage.part_coverage(d, pid, put)
            })?;
            Ok(share * vis)
        })();
        pg_close_rel(rel, true);
        res
    }
}
pub unsafe extern "C" fn sift_rs_order_lead_att(relid: u32, _is_table: bool) -> c_int {
    run_store(ptr::null_mut(), 0, || {
        let st = store_from_oid_impl(relid)?;
        unsafe {
            if (*st).nkey >= 1 {
                Ok(
                    crate::f2::storage::abi::ColSchemaRef::from_ptr((*st).schema)
                        .and_then(|sv| sv.col(usize::from((*st).key_cols[0])))
                        .map_or(0, |c| c_int::from(c.attno)),
                )
            } else {
                Ok(0)
            }
        }
    })
}
pub unsafe extern "C" fn sift_rs_preagg_keeps_cubes(relid: u32, _is_table: bool) -> bool {
    run_store(ptr::null_mut(), false, || {
        let st = store_from_oid_impl(relid)?;
        Ok(unsafe { (*st).spec.preagg })
    })
}
pub unsafe extern "C" fn sift_rs_preagg_answered(
    relid: u32,
    is_table: bool,
    spec: *const sift_abi::handles::SiftAggSpec,
    quals: *mut sift_abi::PgList,
) -> f64 {
    run_store(ptr::null_mut(), 0.0, || unsafe {
        preagg_answered_impl(relid, is_table, &PreaggSpec::from_raw(spec), quals)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_stored_share(
    spec: *const sift_abi::handles::SiftAggSpec,
) -> f64 {
    run_store(ptr::null_mut(), 0.0, || {
        let spec = unsafe { PreaggSpec::from_raw(spec) };
        let sp = &spec.info;
        let scope_direct = sp.has_route
            && sp.route_has_keys
            && sp.route_summary_oid != 0
            && !sp.has_ext
            && sp.nparts < 0;
        if scope_direct || spec.uses_scope_summary()? {
            let base = pg_open_rel(sp.relid)?;
            let res = match pg_open_rel(sp.route_summary_oid) {
                Ok(sum) => {
                    let out = crate::storage::store::op_dispatch_meta::stored_share(base, sum);
                    pg_close_rel(sum, true);
                    out
                }
                Err(e) => Err(e),
            };
            pg_close_rel(base, true);
            return res;
        }
        let derived = if sp.derived_list_preagg != 0 {
            sp.derived_list_preagg
        } else {
            sp.derived_preagg
        };
        if derived == 0 {
            return unsafe { preagg_answered_impl(sp.relid, sp.is_table, &spec, ptr::null_mut()) };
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
                    let out =
                        crate::storage::store::op_dispatch_meta::derived_share(heap, index, base);
                    pg_close_rel(index, true);
                    out
                }
                Err(e) => Err(e),
            };
            if heap != base {
                pg_close_rel(heap, true);
            }
            share_res
        })();
        pg_close_rel(base, true);
        res
    })
}
pub unsafe extern "C" fn sift_rs_preagg_stored_read_cost(
    spec: *const sift_abi::handles::SiftAggSpec,
    rows: f64,
    stored: f64,
    summary_oid_out: *mut u32,
) -> f64 {
    run_store(ptr::null_mut(), 0.0, || {
        if !summary_oid_out.is_null() {
            unsafe { summary_oid_out.write(0) };
        }
        let spec = unsafe { PreaggSpec::from_raw(spec) };
        let sp = &spec.info;
        let summary_oid = if spec.uses_scope_summary()? {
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
            let rp = if need_rp { spec.range_prune()? } else { 1.0 };
            Ok((rel_pages, need_rp, rp))
        })();
        pg_close_rel(rel, true);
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
            unsafe { summary_oid_out.write(summary_oid) };
        }
        let wk_cost = (pages * crate::storage::store::op_dispatch::SIFT_PREAGG_PAGE_READ_WORK
            + decode_work)
            * crate::storage::store::op_dispatch::SIFT_PREAGG_STORED_WORK_COST;
        Ok(wk_cost)
    })
}
