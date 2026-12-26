//! Full `ScopeSpec` <-> `Vec<i32>` codec FFI replacing `src/agg/scope/spec.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_vec::scope_plan_ops::spec_codec`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_vec::scope_plan_ops::spec_codec::{
    ScopeSpecExtra, ScopeSpecHeader, SpecAggWire, SpecCodecError, SpecIntervalWire,
    SpecKeyGroupWire, SpecLcFilterWire, SpecLookupGroupWire, SpecLookupJoinWire, SpecLookupKeyWire,
    SpecTopkDimWire, pack_spec_extra, pack_spec_ints, unpack_spec_extra, unpack_spec_ints,
};

use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_aex_ffi::agg_abi::CSiftAggCall;

use crate::f2::scope::common::SIFT_SCOPE_LAYOUT_MEAS;
const SIFT_SCOPE_LAYOUT_LC_STR: usize = 3;
#[allow(unused_imports)]
use crate::abi::consts::SCOPE_MAX_BIN_BANDS;
const SCOPE_MAX_LC_FILTERS: usize = 16;
use crate::f2::scope::common::SCOPE_LOOKUP_MAX_KEYS;

/// C-ABI mirror of PostgreSQL `Interval` (`datatype/timestamp.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeInterval {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

/// C-ABI mirror of `ScopeKeyGroup` (`src/agg/scope/scope.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeKeyGroup {
    pub r#type: u32,
    pub coll: u32,
}

/// C-ABI mirror of `ScopeTopkDim` (`src/agg/scope/scope.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeTopkDim {
    pub left: bool,
    pub pk_index: u32,
    pub fk_col: c_int,
    pub fk_att: i16,
    pub fk_type: u32,
    pub quals: *mut c_void,
}

/// C-ABI mirror of `ScopeListCubeFilter` (`src/agg/scope/scope.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeListCubeFilter {
    pub str_idx: u8,
    pub op: u8,
    pub is_where: u8,
    pub val_idx: i16,
}

/// C-ABI mirror of `ScopeLookupKey` (`src/agg/scope/lookup.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupKey {
    pub kind: u8,
    pub dim: c_int,
    pub r#type: u32,
    pub coll: u32,
    pub pk_att: i16,
    pub fk_att: i16,
    pub opno: u32,
    pub ec: *const c_void,
}

/// C-ABI mirror of `ScopeLookupJoin` (`src/agg/scope/lookup.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupJoin {
    pub left: bool,
    pub nkeys: c_int,
    pub keys: [CScopeLookupKey; SCOPE_LOOKUP_MAX_KEYS],
    pub nout: c_int,
    pub out_exprs: *mut c_void,
}

/// C-ABI mirror of `ScopeLookupGroup` (`src/agg/scope/lookup.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeLookupGroup {
    pub expr: *mut c_void,
    pub r#type: u32,
    pub coll: u32,
    pub lookup: c_int,
    pub attr: c_int,
    pub is_key: bool,
    pub has_map_key: bool,
}

/// C-ABI mirror of `ScopeSpec` (`src/agg/scope/scope.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CScopeSpec {
    pub relid: u32,
    pub summary_oid: u32,
    pub summary_gen: u64,
    pub is_table: bool,
    pub ord: c_int,
    pub by_key: bool,
    pub key_type: u32,
    pub key_given: bool,
    pub key_array: bool,
    pub key_rel: bool,
    pub grouped_const: bool,
    pub once: bool,
    pub by_member: bool,
    pub member_rollup: bool,
    pub by_month: bool,
    pub month_utc: bool,
    pub month_zoned: bool,
    pub month_shifted: bool,
    pub shift_months: i32,
    pub shift_days: i32,
    pub shift_time: i64,
    pub has_period_shift: bool,
    pub period_shift: *mut CScopeInterval,
    pub month_type: u32,
    pub ranged: bool,
    pub nlo: c_int,
    pub nhi: c_int,
    pub bound_strat: *mut c_int,
    pub time_type: u32,
    pub excl_col: c_int,
    pub scan: bool,
    pub member_col: c_int,
    pub topk: bool,
    pub ring_col: c_int,
    pub nulls_first: bool,
    pub leaf_not_null: bool,
    pub limit: c_int,
    pub offset: c_int,
    pub tie_col: c_int,
    pub tie_desc: bool,
    pub ncols: c_int,
    pub col: *mut c_int,
    pub map_meas: *mut c_void,
    pub naggs: c_int,
    pub agg: *mut CSiftAggCall,
    pub group_dim: c_int,
    pub group_dim_type: u32,
    pub ngroup_dims: c_int,
    pub ngroup_key_dims: c_int,
    pub dim_groups: *mut c_void,
    pub use_rollup: c_int,
    pub ndim_filters: c_int,
    pub dim_filters: *mut c_void,
    pub ndim_joins: c_int,
    pub dim_joins: *mut c_void,
    pub join_filter_refs: *mut c_void,
    pub dim_mask: u32,
    pub has_dim_usage: bool,
    pub dim_strs: *mut c_void,
    pub nkey_rel_groups: c_int,
    pub nkey_rel_key_groups: c_int,
    pub key_rel_groups: *mut CScopeKeyGroup,
    pub ntopk_dims: c_int,
    pub topk_dims: *mut CScopeTopkDim,
    pub topk_dim_exprs: *mut c_void,
    pub nperiods: c_int,
    pub nlabels: c_int,
    pub period_labels: *mut c_void,
    pub fetch_index: u32,
    pub fetch_col: c_int,
    pub map_each: bool,
    pub map_distinct_id: bool,
    pub nmap_groups: c_int,
    pub nmap_active: c_int,
    pub map_slots: [u8; SIFT_SCOPE_LAYOUT_MEAS],
    pub map_agg_mask: u32,
    pub map_slot_vals: *mut c_void,
    pub has_member_cover: bool,
    pub has_member_rel: bool,
    pub has_member_subset: bool,
    pub has_cover_probe: bool,
    pub cover_scope_ix: u32,
    pub cover_scope_ord: i32,
    pub cover_key: i64,
    pub fallback_final: bool,
    pub nlookups: c_int,
    pub lookups: *mut CScopeLookupJoin,
    pub nlookup_groups: c_int,
    pub nlookup_key_groups: c_int,
    pub lookup_groups: *mut CScopeLookupGroup,
    pub nbin_bands: c_int,
    pub bin_band_meas: c_int,
    pub bin_band_masks: [u8; SCOPE_MAX_BIN_BANDS],
    pub bin_band_vals: *mut c_void,
    pub list_cube: bool,
    pub lc_group_idx: u8,
    pub lc_ngroup_strs: u8,
    pub lc_group_str: [u8; SIFT_SCOPE_LAYOUT_LC_STR],
    pub lc_nfilters: u8,
    pub lc_filters: [CScopeListCubeFilter; SCOPE_MAX_LC_FILTERS],
    pub lc_filter_vals: *mut c_void,
}

fn codec_err_cstr(e: SpecCodecError) -> *const c_char {
    match e {
        SpecCodecError::HeaderTooShort => c"corrupt packed scope spec header".as_ptr(),
        SpecCodecError::ExtraCorrupt => c"corrupt packed scope spec extra".as_ptr(),
        SpecCodecError::MapEachCorrupt => c"corrupt packed scope spec map_each".as_ptr(),
        SpecCodecError::PeriodShiftCorrupt => c"corrupt packed scope spec period_shift".as_ptr(),
        SpecCodecError::LookupsCorrupt => c"corrupt packed scope spec lookups".as_ptr(),
        SpecCodecError::LookupCorrupt => c"corrupt packed scope spec lookup".as_ptr(),
        SpecCodecError::LookupKeysCorrupt => c"corrupt packed scope spec lookup keys".as_ptr(),
        SpecCodecError::LookupGroupsCorrupt => c"corrupt packed scope spec lookup groups".as_ptr(),
        SpecCodecError::BinBandsCorrupt => c"corrupt packed scope spec bin_bands".as_ptr(),
        SpecCodecError::ListCubeCorrupt => c"corrupt packed scope spec list_cube".as_ptr(),
        SpecCodecError::BodyTooShort => c"corrupt packed scope spec".as_ptr(),
    }
}

unsafe fn build_primary_vec(s: &CScopeSpec) -> Vec<i32> {
    let h = ScopeSpecHeader {
        relid: s.relid,
        ord: s.ord,
        by_key: s.by_key,
        key_type: s.key_type,
        key_given: s.key_given,
        ranged: s.ranged,
        nlo: s.nlo,
        nhi: s.nhi,
        time_type: s.time_type,
        grouped_const: s.grouped_const,
        by_month: s.by_month,
        month_type: s.month_type,
        excl_col: s.excl_col,
        ncols: s.ncols,
        naggs: s.naggs,
        is_table: s.is_table,
        scan: s.scan,
        member_col: s.member_col,
        topk: s.topk,
        ring_col: s.ring_col,
        nulls_first: s.nulls_first,
        leaf_not_null: s.leaf_not_null,
        limit: s.limit,
        key_array: s.key_array,
        tie_col: s.tie_col,
        tie_desc: s.tie_desc,
        once: s.once,
        month_utc: s.month_utc,
        month_zoned: s.month_zoned,
        key_rel: s.key_rel,
        nperiods: s.nperiods,
        nlabels: s.nlabels,
        fetch_index: s.fetch_index,
        fetch_col: s.fetch_col,
        summary_oid: s.summary_oid,
        summary_gen: s.summary_gen,
        offset: s.offset,
    };
    // SAFETY: `s.col`, `s.bound_strat`, `s.agg` cover their declared counts when non-null.
    let (cols, bounds, aggs_raw) = unsafe {
        (
            opt_slice(s.col, s.ncols.max(0) as usize),
            opt_slice(s.bound_strat, (s.nlo + s.nhi).max(0) as usize),
            opt_slice(s.agg, s.naggs.max(0) as usize),
        )
    };
    let aggs: Vec<SpecAggWire> = aggs_raw
        .iter()
        .map(|a| SpecAggWire {
            kind: a.kind as i32,
            attno: a.arg.attno,
            typid: a.arg.typid,
            restype: a.restype,
            scale: a.arg.scale,
            fclause: a.fclause,
        })
        .collect();
    pack_spec_ints(&h, cols, bounds, &aggs)
}

fn to_key_group_wire(g: CScopeKeyGroup) -> SpecKeyGroupWire {
    SpecKeyGroupWire {
        typid: g.r#type,
        coll: g.coll,
    }
}

fn to_topk_dim_wire(d: &CScopeTopkDim) -> SpecTopkDimWire {
    SpecTopkDimWire {
        left: d.left,
        pk_index: d.pk_index,
        fk_col: d.fk_col,
        fk_att: d.fk_att,
        fk_type: d.fk_type,
    }
}

fn to_interval_wire(iv: &CScopeInterval) -> SpecIntervalWire {
    SpecIntervalWire {
        month: iv.month,
        day: iv.day,
        time: iv.time,
    }
}

fn to_lookup_join_wire(j: &CScopeLookupJoin) -> SpecLookupJoinWire {
    let nk = (j.nkeys.max(0) as usize).min(SCOPE_LOOKUP_MAX_KEYS);
    let mut keys = Vec::with_capacity(nk);
    for k in &j.keys[..nk] {
        keys.push(SpecLookupKeyWire {
            kind: k.kind,
            dim: k.dim,
            typid: k.r#type,
            coll: k.coll,
        });
    }
    SpecLookupJoinWire {
        left: j.left,
        nout: j.nout,
        keys,
    }
}

fn to_lookup_group_wire(g: &CScopeLookupGroup) -> SpecLookupGroupWire {
    SpecLookupGroupWire {
        typid: g.r#type,
        coll: g.coll,
        lookup: g.lookup,
        attr: g.attr,
        is_key: g.is_key,
        has_map_key: g.has_map_key,
    }
}

fn to_lc_filter_wire(f: CScopeListCubeFilter) -> SpecLcFilterWire {
    SpecLcFilterWire {
        str_idx: f.str_idx,
        op: f.op,
        is_where: f.is_where,
        val_idx: f.val_idx,
    }
}

fn fill_extra_scalars(extra: &mut ScopeSpecExtra, s: &CScopeSpec) {
    extra.nkey_rel_key_groups = s.nkey_rel_key_groups;
    extra.month_shifted = s.month_shifted;
    extra.shift_months = s.shift_months;
    extra.shift_days = s.shift_days;
    extra.shift_time = s.shift_time;
    extra.by_member = s.by_member;
    extra.member_rollup = s.member_rollup;
    extra.map_each = s.map_each;
    extra.map_distinct_id = s.map_distinct_id;
    extra.nmap_groups = s.nmap_groups;
    extra.nmap_active = s.nmap_active;
    extra.map_agg_mask = s.map_agg_mask;
    extra.has_period_shift = s.has_period_shift;
    extra.has_member_cover = s.has_member_cover;
    extra.has_member_rel = s.has_member_rel;
    extra.has_member_subset = s.has_member_subset;
    extra.fallback_final = s.fallback_final;
    extra.has_cover_probe = s.has_cover_probe;
    extra.nlookup_key_groups = s.nlookup_key_groups;
    extra.nbin_bands = s.nbin_bands;
    extra.bin_band_meas = s.bin_band_meas;
    extra.list_cube = s.list_cube;
    extra.lc_group_idx = s.lc_group_idx;
    extra.cover_scope_ix = s.cover_scope_ix;
    extra.cover_scope_ord = s.cover_scope_ord;
    extra.cover_key = s.cover_key;
}

unsafe fn build_extra_vec(s: &CScopeSpec) -> Vec<i32> {
    // SAFETY: slice pointers match their counts on `s`.
    let (kr, td, ps, lk, lg) = unsafe {
        (
            opt_slice(s.key_rel_groups, s.nkey_rel_groups.max(0) as usize),
            opt_slice(s.topk_dims, s.ntopk_dims.max(0) as usize),
            opt_slice(
                s.period_shift,
                if s.has_period_shift {
                    s.nperiods.max(0) as usize
                } else {
                    0
                },
            ),
            opt_slice(s.lookups, s.nlookups.max(0) as usize),
            opt_slice(s.lookup_groups, s.nlookup_groups.max(0) as usize),
        )
    };
    let ns = if s.map_each {
        s.nmap_active.max(1) as usize
    } else {
        0
    };
    let mut extra = ScopeSpecExtra {
        key_rel_groups: kr.iter().copied().map(to_key_group_wire).collect(),
        topk_dims: td.iter().map(to_topk_dim_wire).collect(),
        map_slots: s.map_slots[..ns.min(SIFT_SCOPE_LAYOUT_MEAS)].to_vec(),
        period_shifts: ps.iter().map(to_interval_wire).collect(),
        lookups: lk.iter().map(to_lookup_join_wire).collect(),
        lookup_groups: lg.iter().map(to_lookup_group_wire).collect(),
        bin_band_masks: s.bin_band_masks[..(s.nbin_bands.max(0) as usize).min(SCOPE_MAX_BIN_BANDS)]
            .to_vec(),
        lc_group_str: s.lc_group_str[..(s.lc_ngroup_strs as usize).min(SIFT_SCOPE_LAYOUT_LC_STR)]
            .to_vec(),
        lc_filters: s.lc_filters[..(s.lc_nfilters as usize).min(SCOPE_MAX_LC_FILTERS)]
            .iter()
            .copied()
            .map(to_lc_filter_wire)
            .collect(),
        ..ScopeSpecExtra::default()
    };
    fill_extra_scalars(&mut extra, s);
    pack_spec_extra(&extra, s.nperiods)
}

#[inline]
unsafe fn write_i32_vec(v: &[i32], dst: *mut i32, cap: c_int) -> c_int {
    if !dst.is_null() && cap > 0 {
        // SAFETY: caller provides `cap` writable `i32` slots.
        let out = unsafe { opt_slice_mut(dst, cap as usize) };
        let n = v.len().min(out.len());
        out[..n].copy_from_slice(&v[..n]);
    }
    v.len() as c_int
}

/// Packs primary `ScopeSpec` ints into `dst[..cap]` (or returns needed length when `dst` is null).
///
/// # Safety
/// `s` must be valid; `dst` must cover `cap` elements when non-null.
pub unsafe extern "C" fn sift_rs_scope_spec_pack_prim(
    s: *const CScopeSpec,
    dst: *mut i32,
    cap: c_int,
) -> c_int {
    // SAFETY: `s` is checked non-null; `dst` covers `cap`.
    unsafe {
        s.as_ref()
            .map_or(0, |r| write_i32_vec(&build_primary_vec(r), dst, cap))
    }
}

/// Packs extra `ScopeSpec` ints into `dst[..cap]` (returns `0` if extra is empty).
///
/// # Safety
/// `s` must be valid; `dst` must cover `cap` elements when non-null.
pub unsafe extern "C" fn sift_rs_scope_spec_pack_extra(
    s: *const CScopeSpec,
    dst: *mut i32,
    cap: c_int,
) -> c_int {
    // SAFETY: `s` is checked non-null; `dst` covers `cap`.
    unsafe {
        s.as_ref()
            .map_or(0, |r| write_i32_vec(&build_extra_vec(r), dst, cap))
    }
}

/// Validates and unpacks primary `ScopeSpec` header fields; writes `[ncols, nlo+nhi, naggs]`
/// to `counts_out[0..3]`. Returns NULL on success or static error diagnostic.
///
/// # Safety
/// `ints`, `s`, and `counts_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_scope_spec_unpack_prim_hdr(
    ints: *const i32,
    n_ints: c_int,
    s: *mut CScopeSpec,
    counts_out: *mut c_int,
) -> *const c_char {
    // SAFETY: caller provides valid slices and writable `s`/`counts_out`.
    unsafe {
        let sl = opt_slice(ints, n_ints.max(0) as usize);
        let (h, _, _, _) = match unpack_spec_ints(sl) {
            Ok(v) => v,
            Err(e) => return codec_err_cstr(e),
        };
        let sp = &mut *s;
        sp.relid = h.relid;
        sp.ord = h.ord;
        sp.by_key = h.by_key;
        sp.key_type = h.key_type;
        sp.key_given = h.key_given;
        sp.ranged = h.ranged;
        sp.nlo = h.nlo;
        sp.nhi = h.nhi;
        sp.time_type = h.time_type;
        sp.grouped_const = h.grouped_const;
        sp.by_month = h.by_month;
        sp.month_type = h.month_type;
        sp.excl_col = h.excl_col;
        sp.ncols = h.ncols;
        sp.naggs = h.naggs;
        sp.is_table = h.is_table;
        sp.scan = h.scan;
        sp.member_col = h.member_col;
        sp.topk = h.topk;
        sp.ring_col = h.ring_col;
        sp.nulls_first = h.nulls_first;
        sp.leaf_not_null = h.leaf_not_null;
        sp.limit = h.limit;
        sp.key_array = h.key_array;
        sp.tie_col = h.tie_col;
        sp.tie_desc = h.tie_desc;
        sp.once = h.once;
        sp.month_utc = h.month_utc;
        sp.month_zoned = h.month_zoned;
        sp.key_rel = h.key_rel;
        sp.nperiods = h.nperiods;
        sp.nlabels = h.nlabels;
        sp.fetch_index = h.fetch_index;
        sp.fetch_col = h.fetch_col;
        sp.summary_oid = h.summary_oid;
        sp.summary_gen = h.summary_gen;
        sp.offset = h.offset;
        if !counts_out.is_null() {
            *counts_out = h.ncols;
            *counts_out.add(1) = h.nlo + h.nhi;
            *counts_out.add(2) = h.naggs;
        }
        ptr::null()
    }
}

/// Unpacks primary `ScopeSpec` variable-length arrays into pre-allocated buffers.
///
/// # Safety
/// `ints` must have passed `sift_rs_scope_spec_unpack_prim_hdr`; buffers must cover counts.
pub unsafe extern "C" fn sift_rs_scope_spec_unpack_prim_body(
    ints: *const i32,
    n_ints: c_int,
    col_buf: *mut c_int,
    bound_buf: *mut c_int,
    agg_buf: *mut CSiftAggCall,
) {
    // SAFETY: caller allocated buffers sized from `sift_rs_scope_spec_unpack_prim_hdr`.
    unsafe {
        let sl = opt_slice(ints, n_ints.max(0) as usize);
        let Ok((_, cols, bounds, aggs)) = unpack_spec_ints(sl) else {
            return;
        };
        if !col_buf.is_null() && !cols.is_empty() {
            opt_slice_mut(col_buf, cols.len()).copy_from_slice(&cols);
        }
        if !bound_buf.is_null() && !bounds.is_empty() {
            opt_slice_mut(bound_buf, bounds.len()).copy_from_slice(&bounds);
        }
        if !agg_buf.is_null() {
            for (j, a) in aggs.iter().enumerate() {
                let dst = &mut *agg_buf.add(j);
                *dst = core::mem::zeroed();
                dst.kind = a.kind as u32;
                dst.arg.attno = a.attno;
                dst.arg.typid = a.typid;
                dst.arg.scale = a.scale;
                dst.restype = a.restype;
                dst.fclause = a.fclause;
            }
        }
    }
}

/// Validates and reads extra section array counts `[nkr, ntd, nps, nlk, nlg]`.
///
/// # Safety
/// `ints` and `counts_out` (5 elements) must be valid.
pub unsafe extern "C" fn sift_rs_scope_spec_unpack_extra_counts(
    ints: *const i32,
    n_ints: c_int,
    quals_len: c_int,
    nperiods: c_int,
    counts_out: *mut c_int,
) -> *const c_char {
    // SAFETY: caller provides valid slice and 5-element `counts_out`.
    unsafe {
        let sl = opt_slice(ints, n_ints.max(0) as usize);
        let ex = match unpack_spec_extra(sl, quals_len.max(0) as usize, nperiods) {
            Ok(v) => v,
            Err(e) => return codec_err_cstr(e),
        };
        if !counts_out.is_null() {
            *counts_out = ex.key_rel_groups.len() as c_int;
            *counts_out.add(1) = ex.topk_dims.len() as c_int;
            *counts_out.add(2) = ex.period_shifts.len() as c_int;
            *counts_out.add(3) = ex.lookups.len() as c_int;
            *counts_out.add(4) = ex.lookup_groups.len() as c_int;
        }
        ptr::null()
    }
}

/// Populates `ScopeSpec` extra fields and pre-allocated arrays from validated `ints`.
///
/// # Safety
/// `ints`, `s`, and pre-allocated buffers must match `sift_rs_scope_spec_unpack_extra_counts`.
pub unsafe extern "C" fn sift_rs_scope_spec_unpack_extra_body(
    ints: *const i32,
    n_ints: c_int,
    quals_len: c_int,
    s: *mut CScopeSpec,
    kr_buf: *mut CScopeKeyGroup,
    td_buf: *mut CScopeTopkDim,
    ps_buf: *mut CScopeInterval,
    lk_buf: *mut CScopeLookupJoin,
    lg_buf: *mut CScopeLookupGroup,
) {
    // SAFETY: caller validated `ints` and pre-allocated matching arrays.
    unsafe {
        let sp = &mut *s;
        let sl = opt_slice(ints, n_ints.max(0) as usize);
        let Ok(ex) = unpack_spec_extra(sl, quals_len.max(0) as usize, sp.nperiods) else {
            return;
        };
        sp.nkey_rel_groups = ex.key_rel_groups.len() as c_int;
        sp.nkey_rel_key_groups = ex.nkey_rel_key_groups;
        sp.ntopk_dims = ex.topk_dims.len() as c_int;
        for (i, g) in ex.key_rel_groups.iter().enumerate() {
            *kr_buf.add(i) = CScopeKeyGroup {
                r#type: g.typid,
                coll: g.coll,
            };
        }
        for (k, d) in ex.topk_dims.iter().enumerate() {
            *td_buf.add(k) = CScopeTopkDim {
                left: d.left,
                pk_index: d.pk_index,
                fk_col: d.fk_col,
                fk_att: d.fk_att,
                fk_type: d.fk_type,
                quals: ptr::null_mut(),
            };
        }
        sp.month_shifted = ex.month_shifted;
        sp.shift_months = ex.shift_months;
        sp.shift_days = ex.shift_days;
        sp.shift_time = ex.shift_time;
        sp.by_member = ex.by_member;
        sp.member_rollup = ex.member_rollup;
        sp.map_each = ex.map_each;
        sp.map_distinct_id = ex.map_distinct_id;
        sp.nmap_groups = ex.nmap_groups;
        sp.nmap_active = ex.nmap_active;
        sp.map_agg_mask = ex.map_agg_mask;
        for (i, &slot) in ex.map_slots.iter().enumerate().take(SIFT_SCOPE_LAYOUT_MEAS) {
            sp.map_slots[i] = slot;
        }
        sp.has_period_shift = ex.has_period_shift;
        for (i, iv) in ex.period_shifts.iter().enumerate() {
            *ps_buf.add(i) = CScopeInterval {
                time: iv.time,
                day: iv.day,
                month: iv.month,
            };
        }
        sp.has_member_cover = ex.has_member_cover;
        sp.has_member_rel = ex.has_member_rel;
        sp.has_member_subset = ex.has_member_subset;
        sp.fallback_final = ex.fallback_final;
        sp.has_cover_probe = ex.has_cover_probe;
        sp.nlookups = ex.lookups.len() as c_int;
        sp.nlookup_groups = ex.lookup_groups.len() as c_int;
        sp.nlookup_key_groups = ex.nlookup_key_groups;
        for (k, j) in ex.lookups.iter().enumerate() {
            let dst = &mut *lk_buf.add(k);
            *dst = core::mem::zeroed();
            dst.left = j.left;
            dst.nkeys = j.keys.len() as c_int;
            dst.nout = j.nout;
            for (ki, key) in j.keys.iter().enumerate().take(SCOPE_LOOKUP_MAX_KEYS) {
                dst.keys[ki].kind = key.kind;
                dst.keys[ki].dim = key.dim;
                dst.keys[ki].r#type = key.typid;
                dst.keys[ki].coll = key.coll;
            }
        }
        for (i, g) in ex.lookup_groups.iter().enumerate() {
            *lg_buf.add(i) = CScopeLookupGroup {
                expr: ptr::null_mut(),
                r#type: g.typid,
                coll: g.coll,
                lookup: g.lookup,
                attr: g.attr,
                is_key: g.is_key,
                has_map_key: g.has_map_key,
            };
        }
        sp.nbin_bands = ex.nbin_bands;
        sp.bin_band_meas = ex.bin_band_meas;
        let nbb = ex.bin_band_masks.len().min(SCOPE_MAX_BIN_BANDS);
        sp.bin_band_masks[..nbb].copy_from_slice(&ex.bin_band_masks[..nbb]);
        sp.list_cube = ex.list_cube;
        sp.lc_group_idx = ex.lc_group_idx;
        sp.lc_ngroup_strs = ex.lc_group_str.len() as u8;
        sp.lc_nfilters = ex.lc_filters.len() as u8;
        let nlgs = ex.lc_group_str.len().min(SIFT_SCOPE_LAYOUT_LC_STR);
        sp.lc_group_str[..nlgs].copy_from_slice(&ex.lc_group_str[..nlgs]);
        for (dst, f) in sp.lc_filters.iter_mut().zip(ex.lc_filters.iter()) {
            *dst = CScopeListCubeFilter {
                str_idx: f.str_idx,
                op: f.op,
                is_where: f.is_where,
                val_idx: f.val_idx,
            };
        }
        sp.cover_scope_ix = ex.cover_scope_ix;
        sp.cover_scope_ord = ex.cover_scope_ord;
        sp.cover_key = ex.cover_key;
    }
}
