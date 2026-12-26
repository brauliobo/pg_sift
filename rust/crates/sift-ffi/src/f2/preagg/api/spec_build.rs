//! Pure-Rust preagg index spec builder replacing non-PG-AST logic previously
//! in `src/host_pg/f2_preagg_pg_spec.c`.

use crate::f2::preagg::inline_compat::preagg_inputs_att_bloom as sift_preagg_inputs_att_bloom;
use crate::f2::preagg::path::sift_preagg_dimension_kind;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_JSONB, SIFT_COLT_NUMERIC,
    SIFT_COLT_TEXT,
};
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST,
    SIFT_PCUBE_PER_FACT, SIFT_PDIM_DICT32, SIFT_PDIM_IMAGE32, SIFT_PDIM_NULLFLAG,
};
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_CUBES;

use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::range_finish_api::sift_preagg_spec_mark_inputs;
use super::super::spec::{
    sift_rs_preagg_build_grouping_set_cubes, sift_rs_preagg_per_fact_rollups,
};
use super::abi::{CColDef, CColSchema, CDerivedBase, CListLookupSource, CPreaggIndexSpec};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_PSTREAM_ADDITIVE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PSTREAM_EXTREMA;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PSTREAM_MERGE_ONLY;
use crate::f2::preagg::common::SIFT_PMEAS_F4;
use crate::f2::preagg::common::SIFT_PMEAS_F8;
use crate::f2::preagg::common::SIFT_PMEAS_INT64;
use crate::f2::preagg::common::SIFT_PMEAS_NUM64;
use crate::f2::preagg::common::SIFT_PREAGG_MAX_DIMS;
use crate::f2::preagg::common::SIFT_PREAGG_MAX_DIST;
use crate::f2::preagg::common::SIFT_PREAGG_MAX_MEAS;
use crate::f2::preagg::common::SIFT_PREAGG_MAX_SKETCHES;
use crate::f2::preagg::common::SPM_COUNT;
use crate::f2::preagg::common::SPM_COUNT_DISTINCT;
use crate::f2::preagg::common::SPM_COUNT_STAR;
use crate::f2::preagg::common::SPM_MAX;
use crate::f2::preagg::common::SPM_MIN;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CPreaggPathMeasure {
    pub name: *const c_char,
    pub fn_kind: c_int,
    pub fact: bool,
    pub _pad: [u8; 3],
}
const _: () = assert!(size_of::<CPreaggPathMeasure>() == 16);

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CPreaggPathSpec {
    pub unnest: *const c_char,
    pub dims: *const *const c_char,
    pub ndims: c_int,
    pub _pad0: u32,
    pub measures: *const CPreaggPathMeasure,
    pub nmeasures: c_int,
    pub _pad1: u32,
    pub bucket: *const c_char,
    pub element_enum: *const c_char,
    pub cuts: [f64; 2],
    pub per_fact: bool,
    pub _pad2: [u8; 7],
    pub list_lookup: *const c_void,
}
const _: () = assert!(size_of::<CPreaggPathSpec>() == 88);
const _: () = assert!(offset_of!(CPreaggPathSpec, list_lookup) == 80);

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CPreaggPaths {
    pub group: c_int,
    pub dim: [c_int; SIFT_PREAGG_MAX_DIMS],
    pub _pad0: u32,
    pub measure: *mut c_int,
    pub bucket: c_int,
    pub enum_leaf: c_int,
    pub fk: c_int,
    pub raw: [c_int; 2],
    pub bypass: c_int,
}
const _: () = assert!(size_of::<CPreaggPaths>() == 104);
const _: () = assert!(offset_of!(CPreaggPaths, measure) == 72);
const _: () = assert!(offset_of!(CPreaggPaths, bypass) == 100);

unsafe extern "C" {

    pub(crate) fn bms_del_member(a: *mut c_void, x: c_int) -> *mut c_void;
}

use crate::f2::preagg::common::bms_add_member;

#[inline]
unsafe fn sift_f2d_col_def_is_wide(d: *const CColDef) -> bool {
    // SAFETY: forwards to canonical `f2d_rust_hooks_c::sift_f2d_col_def_is_wide`.
    unsafe { crate::r3_f2_gp_ffi::f2d_rust_hooks_c::sift_f2d_col_def_is_wide(d.cast()) }
}

#[inline]
unsafe fn note_dict_leaf(s: &mut CPreaggIndexSpec, leaf: c_int, kind: u8) {
    // SAFETY: PG `bms_add_member` in caller's memory context.
    unsafe {
        if kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32 {
            s.dict_leaves = bms_add_member(s.dict_leaves, leaf);
        }
        if kind == SIFT_PDIM_IMAGE32 {
            s.image_leaves = bms_add_member(s.image_leaves, leaf);
        }
    }
}

/// Adds a dimension to `s.plan.cube[0]` (`sift_rs_preagg_spec_add_dim`).
pub unsafe extern "C" fn sift_rs_preagg_spec_add_dim(
    s: *mut CPreaggIndexSpec,
    leaf: c_int,
    kind: u8,
) -> bool {
    // SAFETY: `s` is valid.
    unsafe {
        let s = &mut *s;
        let c = &mut s.plan.cube[0];
        for d in 0..usize::from(c.ndims) {
            if c.dim_leaf[d] == leaf as u16 && c.dim_kind[d] == kind {
                return true;
            }
        }
        let idx = usize::from(c.ndims);
        if idx == SIFT_PREAGG_MAX_DIMS || kind == 0 {
            return false;
        }
        c.dim_leaf[idx] = leaf as u16;
        c.dim_kind[idx] = kind;
        c.ndims = (idx + 1) as u8;
        note_dict_leaf(s, leaf, kind);
        true
    }
}

/// Maps a column definition to `SiftPreaggMeasKind` (`sift_rs_preagg_spec_measure_kind`).
pub unsafe extern "C" fn sift_rs_preagg_spec_measure_kind(d: *const CColDef) -> u8 {
    // SAFETY: `d` is valid.
    unsafe {
        let d = &*d;
        if sift_f2d_col_def_is_wide(d) || (d.flags & SIFT_COLD_LOSSY) != 0 {
            return 0;
        }
        match d.store {
            SIFT_COLS_F4 => SIFT_PMEAS_F4,
            SIFT_COLS_F8 => SIFT_PMEAS_F8,
            SIFT_COLS_INT => {
                if d.col_type == SIFT_COLT_NUMERIC {
                    SIFT_PMEAS_NUM64
                } else {
                    SIFT_PMEAS_INT64
                }
            }
            _ => 0,
        }
    }
}

/// Adds a measure to `s.plan.cube[0]` (`sift_rs_preagg_spec_add_measure`).
pub unsafe extern "C" fn sift_rs_preagg_spec_add_measure(
    s: *mut CPreaggIndexSpec,
    leaf: c_int,
    kind: u8,
    extra_caps: u32,
) -> bool {
    // SAFETY: `s` is valid.
    unsafe {
        let s = &mut *s;
        let c = &mut s.plan.cube[0];
        let base_caps = if kind >= SIFT_PMEAS_F4 {
            SIFT_PSTREAM_MERGE_ONLY
        } else {
            SIFT_PSTREAM_ADDITIVE
        };
        for m in 0..usize::from(c.nmeasures) {
            if c.meas_leaf[m] == leaf as u16 {
                s.stream_caps.meas_flags[m] |= base_caps | extra_caps;
                s.stream_caps.summary_flags |= s.stream_caps.meas_flags[m];
                return true;
            }
        }
        let n = usize::from(c.nmeasures);
        if n == SIFT_PREAGG_MAX_MEAS || kind == 0 {
            return false;
        }
        c.meas_leaf[n] = leaf as u16;
        c.meas_kind[n] = kind;
        let mf = base_caps | extra_caps;
        s.stream_caps.meas_flags[n] = mf;
        s.stream_caps.summary_flags |= mf;
        c.nmeasures = (n + 1) as u8;
        true
    }
}

unsafe fn add_distinct(s: &mut CPreaggIndexSpec, schema: &CColSchema, leaf: c_int) -> bool {
    // SAFETY: `schema.cols[leaf]` is valid.
    unsafe {
        let kind = sift_preagg_dimension_kind(schema.cols.add(leaf as usize).cast()) as u8;
        let c = &mut s.plan.cube[0];
        let mut present = false;
        for d in 0..usize::from(c.ndims) {
            if c.dim_leaf[d] == leaf as u16 && c.dim_kind[d] == kind {
                present = true;
                break;
            }
        }
        if !present {
            for d in 0..usize::from(c.ndistinct) {
                if c.dist_leaf[d] == leaf as u16 {
                    present = true;
                    break;
                }
            }
        }
        if !present {
            if usize::from(c.ndistinct) == SIFT_PREAGG_MAX_DIST || kind == 0 {
                return false;
            }
            let idx = usize::from(c.ndistinct);
            c.dist_leaf[idx] = leaf as u16;
            c.ndistinct += 1;
        }
        note_dict_leaf(s, leaf, kind);
        true
    }
}

/// Adds declared measures, include columns, buckets, enum, unnest/map/list flags,
/// lookup leaves, and per-fact rollups (`sift_rs_preagg_spec_finalize_body`).
pub unsafe extern "C" fn sift_rs_preagg_spec_finalize_body(
    s: *mut CPreaggIndexSpec,
    index: *mut c_void,
    base: *const CDerivedBase,
    schema: *const CColSchema,
    d_paths: *const CPreaggPathSpec,
    paths: *const CPreaggPaths,
    has_measures_opt: bool,
    include_leaves: *const c_int,
    ninclude: c_int,
    elem_dims: *const c_int,
    nelem_dims: c_int,
) -> *const c_char {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let s = &mut *s;
        let base = &*base;
        let schema = &*schema;
        let dp = &*d_paths;
        let p = &*paths;

        // 1. Declared measures
        for m in 0..(dp.nmeasures as usize) {
            let fn_kind = (*dp.measures.add(m)).fn_kind;
            let leaf = *p.measure.add(m);
            if fn_kind == SPM_COUNT_STAR {
                continue;
            }
            if fn_kind == SPM_COUNT_DISTINCT {
                if !add_distinct(s, schema, leaf) {
                    return c"Unsupported distinct measure or too many distinct measures.".as_ptr();
                }
                s.stream_caps.distinct_flags |= SIFT_PSTREAM_MERGE_ONLY;
                s.stream_caps.summary_flags |= SIFT_PSTREAM_MERGE_ONLY;
                continue;
            }
            let kind = sift_rs_preagg_spec_measure_kind(schema.cols.add(leaf as usize));
            if fn_kind == SPM_COUNT
                && kind == 0
                && sift_rs_preagg_spec_add_dim(s, leaf, SIFT_PDIM_NULLFLAG)
            {
                continue;
            }
            let extra = if fn_kind == SPM_MIN || fn_kind == SPM_MAX {
                SIFT_PSTREAM_EXTREMA
            } else {
                0
            };
            if !sift_rs_preagg_spec_add_measure(s, leaf, kind, extra) {
                return c"Unsupported measure or too many measures.".as_ptr();
            }
        }

        // 2. INCLUDE columns when `measures` option omitted
        if !has_measures_opt {
            for i in 0..(ninclude as usize) {
                let leaf = *include_leaves.add(i);
                let kind = sift_rs_preagg_spec_measure_kind(schema.cols.add(leaf as usize));
                if !sift_rs_preagg_spec_add_measure(s, leaf, kind, 0) {
                    return c"INCLUDE columns must be supported numeric measures.".as_ptr();
                }
            }
        }

        // 3. Bucketed measure
        if p.bucket >= 0 {
            let kind = sift_rs_preagg_spec_measure_kind(schema.cols.add(p.bucket as usize));
            if !sift_rs_preagg_spec_add_measure(s, p.bucket, kind, 0) {
                return c"Too many measures to add the bucketed measure.".as_ptr();
            }
            let c = &mut s.plan.cube[0];
            for m in 0..usize::from(c.nmeasures) {
                if c.meas_leaf[m] == p.bucket as u16 {
                    c.bin_meas = (m + 1) as u8;
                }
            }
            c.bin_cut = dp.cuts;
            s.stream_caps.bins_flags |= SIFT_PSTREAM_ADDITIVE;
            s.stream_caps.summary_flags |= SIFT_PSTREAM_ADDITIVE;
        }

        s.plan.ncubes = 1;
        if p.enum_leaf >= 0 {
            s.plan.cube[0].enum_leaf = p.enum_leaf as u16;
            s.input_leaves = bms_add_member(s.input_leaves, p.enum_leaf);
            s.dict_leaves = bms_add_member(s.dict_leaves, p.enum_leaf);
        }

        // 4. Unnest / element / list / map flags
        s.group_leaf = p.group;
        let map_key = (*base.store).spec.map_key;
        if p.group >= 0 {
            let npre_map = s.plan.cube[0].ndims;
            if !map_key.is_null() {
                for leaf in 0..schema.ncols {
                    let col = &*schema.cols.add(leaf as usize);
                    if c_int::from(col.parent) == p.group
                        && *map_key.add(leaf as usize)
                        && !sift_rs_preagg_spec_add_dim(s, leaf, SIFT_PDIM_DICT32)
                    {
                        return c"Too many dimensions to add the map key.".as_ptr();
                    }
                }
            }
            let c = &mut s.plan.cube[0];
            if nelem_dims == 0 && c.nmeasures == 0 && c.ndims == npre_map {
                return c"UNNEST requires an element dimension or measure.".as_ptr();
            }
            c.flags = SIFT_PCUBE_ELEMENTS;
            if !dp.list_lookup.is_null()
                || map_key.is_null()
                || c.ndims == 0
                || !*map_key.add(usize::from(c.dim_leaf[usize::from(c.ndims) - 1]))
            {
                c.flags |= SIFT_PCUBE_LIST;
            }
            if (c.flags & SIFT_PCUBE_LIST) != 0 && (dp.per_fact || !dp.list_lookup.is_null()) {
                c.flags |= SIFT_PCUBE_PER_FACT;
            }
            if p.enum_leaf >= 0 {
                c.flags |= SIFT_PCUBE_ELEM_ENUM
                    | if c.bin_meas > 0 {
                        SIFT_PCUBE_ELEM_ENUM_NN
                    } else {
                        0
                    };
            }
            s.input_leaves = bms_add_member(s.input_leaves, p.group);
            if (c.flags & SIFT_PCUBE_LIST) != 0 {
                for leaf in 0..schema.ncols {
                    let col = &*schema.cols.add(leaf as usize);
                    if c_int::from(col.parent) == p.group
                        && col.col_type != SIFT_COLT_TEXT
                        && col.col_type != SIFT_COLT_JSONB
                    {
                        s.input_leaves = bms_add_member(s.input_leaves, leaf);
                    }
                }
            }
        }

        // 5. List lookup leaves
        if !dp.list_lookup.is_null() {
            s.lookup = CListLookupSource {
                index,
                base: base.rel,
                schema: (*base.store).schema.cast(),
                decl: dp.list_lookup,
            };
            s.input_leaves = bms_add_member(s.input_leaves, p.fk);
            for raw_leaf in p.raw {
                if raw_leaf >= 0 {
                    s.input_leaves = bms_add_member(s.input_leaves, raw_leaf);
                }
            }
            if p.bypass >= 0 {
                s.input_leaves = bms_add_member(s.input_leaves, p.bypass);
            }
            s.dict_leaves = bms_del_member(s.dict_leaves, schema.ncols);
            s.dict_leaves = bms_del_member(s.dict_leaves, schema.ncols + 1);
            if dp.per_fact
                && nelem_dims == 2
                && *elem_dims == schema.ncols
                && *elem_dims.add(1) == schema.ncols + 1
            {
                let c = &s.plan.cube[0];
                if c.nmeasures == 0
                    || c_int::from((*schema.cols.add(usize::from(c.meas_leaf[0]))).parent)
                        != p.group
                {
                    return c"Mapped per_fact rollups require an element measure.".as_ptr();
                }
            }
        }

        // 6. Per-fact rollups
        let c0 = s.plan.cube[0];
        if (c0.flags & SIFT_PCUBE_PER_FACT) != 0
            && dp.per_fact
            && nelem_dims >= 1
            && c0.nmeasures > 0
            && c_int::from((*schema.cols.add(usize::from(c0.meas_leaf[0]))).parent) == p.group
        {
            let prev = s.plan.ncubes as usize;
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_preagg_per_fact_rollups(
                    s.plan.cube.as_mut_ptr(),
                    &mut s.plan.ncubes,
                    elem_dims,
                    nelem_dims,
                    eb,
                )
            });
            for k in prev..(s.plan.ncubes as usize) {
                s.plan.sketches[k] = s.plan.sketches[0];
            }
        }
        ptr::null()
    }
}

/// Completes grouping-set cube construction after PG `get_attnum` resolution
/// (`sift_rs_preagg_spec_apply_grouping_sets`).
pub unsafe extern "C" fn sift_rs_preagg_spec_apply_grouping_sets(
    s: *mut CPreaggIndexSpec,
    schema: *const CColSchema,
    d_paths: *const CPreaggPathSpec,
    paths: *const CPreaggPaths,
    nbase_dims: c_int,
    set_ndims: *const c_int,
    set_idx: *const c_int,
    nsets: c_int,
) -> *const c_char {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let s = &mut *s;
        let schema = &*schema;
        let dp = &*d_paths;
        let p = &*paths;
        let tmpl: SiftPreaggCubeDesc = s.plan.cube[0];
        let tmpl_sketches = s.plan.sketches[0];
        let mut dist_leaves = [0u16; SIFT_PREAGG_MAX_MEAS];
        let mut dist_kinds = [0u8; SIFT_PREAGG_MAX_MEAS];
        let mut ndist: c_int = 0;
        for m in 0..(dp.nmeasures as usize) {
            if (*dp.measures.add(m)).fn_kind == SPM_COUNT_DISTINCT {
                let lf = *p.measure.add(m);
                dist_leaves[ndist as usize] = lf as u16;
                dist_kinds[ndist as usize] =
                    sift_preagg_dimension_kind(schema.cols.add(lf as usize).cast()) as u8;
                ndist += 1;
            }
        }
        let mut why: *const c_char = ptr::null();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_preagg_build_grouping_set_cubes(
                &tmpl,
                nbase_dims,
                set_ndims,
                set_idx,
                nsets,
                dist_leaves.as_ptr(),
                dist_kinds.as_ptr(),
                ndist,
                s.plan.cube.as_mut_ptr(),
                &mut why,
                eb,
            )
        });
        if !why.is_null() {
            return why;
        }
        s.plan.ncubes = nsets;
        s.dict_leaves = ptr::null_mut();
        s.image_leaves = ptr::null_mut();
        for k in 0..(nsets as usize).min(SIFT_PREAGG_MAX_CUBES) {
            s.plan.sketches[k] = tmpl_sketches;
            let ck = s.plan.cube[k];
            for j in 0..usize::from(ck.ndims) {
                note_dict_leaf(s, c_int::from(ck.dim_leaf[j]), ck.dim_kind[j]);
            }
            for j in 0..usize::from(ck.ndistinct) {
                let lf = c_int::from(ck.dist_leaf[j]);
                let dk = sift_preagg_dimension_kind(schema.cols.add(lf as usize).cast()) as u8;
                note_dict_leaf(s, lf, dk);
            }
        }
        let _ = SIFT_PREAGG_MAX_SKETCHES;
        ptr::null()
    }
}

/// Finishes `SiftPreaggIndexSpec` preparation (`sift_rs_preagg_spec_prepare_finish`).
pub unsafe extern "C" fn sift_rs_preagg_spec_prepare_finish(
    s: *mut CPreaggIndexSpec,
    base: *const CDerivedBase,
    granularity: c_int,
    predicate: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let s = &mut *s;
        let base = &*base;
        s.granularity = granularity;
        s.predicate = predicate;
        s.plan.ncols = (*base.store).ncols;
        let mask = (1u64 << (s.plan.ncubes as u32)) - 1;
        s.plan.exempt = mask;
        if !s.lookup.decl.is_null() {
            s.plan.keep_rollups = mask;
        }
        s.plan.packed_distinct = true;
        s.plan.extrema_counts = true;
        for k in 0..(s.plan.ncubes as usize) {
            s.plan.cube[k].max_groups_per_gran = u32::MAX;
        }
        sift_preagg_spec_mark_inputs(
            (s as *mut CPreaggIndexSpec).cast(),
            (base as *const CDerivedBase).cast(),
        );
        s.att_bloom = sift_preagg_inputs_att_bloom(s.input_leaves, base.store.cast());
    }
}
