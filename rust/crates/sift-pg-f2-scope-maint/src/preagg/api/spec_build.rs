use super::super::range_finish_api::sift_preagg_spec_mark_inputs;
use super::super::spec::{
    sift_rs_preagg_build_grouping_set_cubes, sift_rs_preagg_per_fact_rollups,
};
use super::abi::{CColDef, CColSchema, CDerivedBase, CListLookupSource, CPreaggIndexSpec};
use crate::f2::consts::{SIFT_PSTREAM_ADDITIVE, SIFT_PSTREAM_EXTREMA, SIFT_PSTREAM_MERGE_ONLY};
use crate::f2::preagg::common::{
    SIFT_PMEAS_F4, SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS, SIFT_PREAGG_MAX_SKETCHES, SPM_COUNT,
    SPM_COUNT_DISTINCT, SPM_COUNT_STAR, SPM_MAX, SPM_MIN,
};
use crate::f2::preagg::part::preagg_inputs_att_bloom as sift_preagg_inputs_att_bloom;
use crate::f2::preagg::path::sift_preagg_dimension_kind;
use crate::shared::SiftPreaggCubeDesc;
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
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::externs::bms_del_member;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggPathMeasure {
    pub name: *const c_char,
    pub fn_kind: c_int,
    pub fact: bool,
    pub _pad: [u8; 3],
}
const _: () = assert!(size_of::<CPreaggPathMeasure>() == 16);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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
#[derive(Copy, Clone, Debug)]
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
use crate::f2::preagg::common::bms_add_member;
#[inline]
unsafe fn sift_f2d_col_def_is_wide(d: *const CColDef) -> bool {
    unsafe { crate::host::sift_f2d_col_def_is_wide(d.cast()) }
}
#[inline]
fn note_dict_leaf(s: &mut CPreaggIndexSpec, leaf: c_int, kind: u8) {
    unsafe {
        if kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32 {
            s.dict_leaves = bms_add_member(s.dict_leaves.cast(), leaf).cast();
        }
        if kind == SIFT_PDIM_IMAGE32 {
            s.image_leaves = bms_add_member(s.image_leaves.cast(), leaf).cast();
        }
    }
}
pub unsafe fn sift_rs_preagg_spec_add_dim(s: *mut CPreaggIndexSpec, leaf: c_int, kind: u8) -> bool {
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
pub unsafe fn sift_rs_preagg_spec_measure_kind(d: *const CColDef) -> u8 {
    unsafe {
        let d = &*d;
        if sift_f2d_col_def_is_wide(d) || (d.flags & SIFT_COLD_LOSSY) != 0 {
            return 0;
        }
        match d.store {
            SIFT_COLS_F4 => SIFT_PMEAS_F4,
            SIFT_COLS_F8 => SIFT_PMEAS_F8,
            SIFT_COLS_INT => {
                if d.r#type == SIFT_COLT_NUMERIC {
                    SIFT_PMEAS_NUM64
                } else {
                    SIFT_PMEAS_INT64
                }
            }
            _ => 0,
        }
    }
}
pub unsafe fn sift_rs_preagg_spec_add_measure(
    s: *mut CPreaggIndexSpec,
    leaf: c_int,
    kind: u8,
    extra_caps: u32,
) -> bool {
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
fn add_distinct(
    s: &mut CPreaggIndexSpec,
    schema_v: crate::f2::preagg::views::PreaggSchemaView<'_>,
    leaf: c_int,
) -> bool {
    unsafe {
        let kind = schema_v.col_i32(leaf).map_or(0, |col| {
            sift_preagg_dimension_kind(core::ptr::from_ref(col).cast()) as u8
        });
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
pub unsafe fn sift_rs_preagg_spec_finalize_body(
    s: *mut CPreaggIndexSpec,
    index: *mut sift_abi::HostRel,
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
    unsafe {
        let s = &mut *s;
        let (base, schema, dp, p) = (&*base, &*schema, &*d_paths, &*paths);
        let schema_v = crate::f2::preagg::views::PreaggSchemaView::new(schema);
        let dp_measures = opt_slice(dp.measures, dp.nmeasures.max(0) as usize);
        let p_measures = opt_slice(p.measure, dp.nmeasures.max(0) as usize);
        for (dm, &leaf) in dp_measures.iter().zip(p_measures.iter()) {
            let fn_kind = dm.fn_kind;
            if fn_kind == SPM_COUNT_STAR {
                continue;
            }
            if fn_kind == SPM_COUNT_DISTINCT {
                if !add_distinct(s, schema_v, leaf) {
                    return c"Unsupported distinct measure or too many distinct measures.".as_ptr();
                }
                s.stream_caps.distinct_flags |= SIFT_PSTREAM_MERGE_ONLY;
                s.stream_caps.summary_flags |= SIFT_PSTREAM_MERGE_ONLY;
                continue;
            }
            let kind = schema_v.col_i32(leaf).map_or(0, |col| {
                sift_rs_preagg_spec_measure_kind(core::ptr::from_ref(col))
            });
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
        if !has_measures_opt {
            for &leaf in opt_slice(include_leaves, ninclude.max(0) as usize) {
                let kind = schema_v.col_i32(leaf).map_or(0, |col| {
                    sift_rs_preagg_spec_measure_kind(core::ptr::from_ref(col))
                });
                if !sift_rs_preagg_spec_add_measure(s, leaf, kind, 0) {
                    return c"INCLUDE columns must be supported numeric measures.".as_ptr();
                }
            }
        }
        if p.bucket >= 0 {
            let kind = schema_v.col_i32(p.bucket).map_or(0, |col| {
                sift_rs_preagg_spec_measure_kind(core::ptr::from_ref(col))
            });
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
            s.dict_leaves = bms_add_member(s.dict_leaves.cast(), p.enum_leaf).cast();
        }
        s.group_leaf = p.group;
        let map_key = (*base.store).spec.map_key;
        let map_keys = opt_slice(map_key, schema_v.ncols());
        if p.group >= 0 {
            let npre_map = s.plan.cube[0].ndims;
            if !map_keys.is_empty() {
                for (leaf, col) in schema_v.cols().iter().enumerate() {
                    if c_int::from(col.parent) == p.group
                        && map_keys[leaf]
                        && !sift_rs_preagg_spec_add_dim(s, leaf as c_int, SIFT_PDIM_DICT32)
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
                || map_keys.is_empty()
                || c.ndims == 0
                || !map_keys[usize::from(c.dim_leaf[usize::from(c.ndims) - 1])]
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
                for (leaf, col) in schema_v.cols().iter().enumerate() {
                    if c_int::from(col.parent) == p.group
                        && col.r#type != SIFT_COLT_TEXT
                        && col.r#type != SIFT_COLT_JSONB
                    {
                        s.input_leaves = bms_add_member(s.input_leaves, leaf as c_int);
                    }
                }
            }
        }
        let elem_slice = opt_slice(elem_dims, nelem_dims.max(0) as usize);
        if !dp.list_lookup.is_null() {
            s.lookup = CListLookupSource {
                index,
                base: base.rel.cast(),
                schema: (*base.store).schema,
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
            s.dict_leaves = bms_del_member(s.dict_leaves.cast(), schema.ncols).cast();
            s.dict_leaves = bms_del_member(s.dict_leaves.cast(), schema.ncols + 1).cast();
            if dp.per_fact
                && elem_slice.len() == 2
                && elem_slice[0] == schema.ncols
                && elem_slice[1] == schema.ncols + 1
            {
                let c = &s.plan.cube[0];
                if c.nmeasures == 0
                    || schema_v
                        .col(usize::from(c.meas_leaf[0]))
                        .is_none_or(|col| c_int::from(col.parent) != p.group)
                {
                    return c"Mapped per_fact rollups require an element measure.".as_ptr();
                }
            }
        }
        let c0 = s.plan.cube[0];
        if (c0.flags & SIFT_PCUBE_PER_FACT) != 0
            && dp.per_fact
            && !elem_slice.is_empty()
            && c0.nmeasures > 0
            && schema_v
                .col(usize::from(c0.meas_leaf[0]))
                .is_some_and(|col| c_int::from(col.parent) == p.group)
        {
            let prev = s.plan.ncubes as usize;
            pg_global::result(|| {
                sift_rs_preagg_per_fact_rollups(
                    s.plan.cube.as_mut_ptr(),
                    &mut s.plan.ncubes,
                    elem_slice,
                )
            });
            for k in prev..(s.plan.ncubes as usize) {
                s.plan.sketches[k] = s.plan.sketches[0];
            }
        }
        ptr::null()
    }
}
pub unsafe fn sift_rs_preagg_spec_apply_grouping_sets(
    s: *mut CPreaggIndexSpec,
    schema: *const CColSchema,
    d_paths: *const CPreaggPathSpec,
    paths: *const CPreaggPaths,
    nbase_dims: c_int,
    set_ndims: *const c_int,
    set_idx: *const c_int,
    nsets: c_int,
) -> *const c_char {
    unsafe {
        let s = &mut *s;
        let (schema, dp, p) = (&*schema, &*d_paths, &*paths);
        let schema_v = crate::f2::preagg::views::PreaggSchemaView::new(schema);
        let tmpl: SiftPreaggCubeDesc = s.plan.cube[0];
        let tmpl_sketches = s.plan.sketches[0];
        let mut dist_leaves = [0u16; SIFT_PREAGG_MAX_MEAS];
        let mut dist_kinds = [0u8; SIFT_PREAGG_MAX_MEAS];
        let mut ndist: c_int = 0;
        let dp_measures = opt_slice(dp.measures, dp.nmeasures.max(0) as usize);
        let p_measures = opt_slice(p.measure, dp.nmeasures.max(0) as usize);
        for (dm, &lf) in dp_measures.iter().zip(p_measures.iter()) {
            if dm.fn_kind == SPM_COUNT_DISTINCT {
                dist_leaves[ndist as usize] = lf as u16;
                dist_kinds[ndist as usize] = schema_v.col_i32(lf).map_or(0, |col| {
                    sift_preagg_dimension_kind(core::ptr::from_ref(col).cast()) as u8
                });
                ndist += 1;
            }
        }
        let mut why = ptr::null();
        pg_global::result(|| {
            sift_rs_preagg_build_grouping_set_cubes(
                &tmpl,
                nbase_dims,
                opt_slice(set_ndims, nsets.max(0) as usize),
                set_idx,
                nsets,
                dist_leaves.as_ptr(),
                dist_kinds.as_ptr(),
                ndist,
                s.plan.cube.as_mut_ptr(),
                &mut why,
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
                let dk = schema_v.col_i32(lf).map_or(0, |col| {
                    sift_preagg_dimension_kind(core::ptr::from_ref(col).cast()) as u8
                });
                note_dict_leaf(s, lf, dk);
            }
        }
        let _ = SIFT_PREAGG_MAX_SKETCHES;
        ptr::null()
    }
}
pub unsafe fn sift_rs_preagg_spec_prepare_finish(
    s: *mut CPreaggIndexSpec,
    base: *const CDerivedBase,
    granularity: c_int,
    predicate: *mut c_void,
) {
    unsafe {
        let s = &mut *s;
        let base = &*base;
        s.granularity = granularity;
        s.predicate = predicate.cast();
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
            core::ptr::from_mut(s).cast(),
            core::ptr::from_ref(base).cast(),
        );
        s.att_bloom = sift_preagg_inputs_att_bloom(s.input_leaves, base.store);
    }
}
