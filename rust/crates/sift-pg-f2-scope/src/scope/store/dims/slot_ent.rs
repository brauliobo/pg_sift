use crate::f2::cube::abi::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, SiftScopeRowsFullC};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::scope::store::host_palloc;
use crate::scope::store::over::core::CSiftScopeNewest;
use crate::shared::SiftMeasMaskC;
use core::ffi::c_void;
use core::mem::size_of;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::dims_slot_ent_exec::{
    DecodeSelInput, DimColMeta, EntColumns, check_single_day_time_zone, dim_needs_zones,
    dim_reads_leaf, ent_owns_count_mem, invert_nulls_to_excluded, mark_project_want_base,
    plan_decode_sel, scan_ring_entries, scan_stride_entries, select_granule_cube_rows,
    validate_explicit_dim_list,
};
use sift_f2_scope_store::over_exec::scale_time;
use sift_host::SiftError;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct DimColMetaFfi {
    pub parent: i32,
    pub flags: u32,
    pub lanes: u16,
    pub lane: u16,
    pub parent_kind: u8,
    pub kind: u8,
    pub store: u8,
    pub col_type: u8,
    pub is_present: bool,
    pub is_map_key: bool,
    pub has_path: bool,
    pub is_jkey: bool,
    pub is_key_order: bool,
    pub kept: bool,
    pub plain_leaf: bool,
    pub inexact: bool,
    pub present: bool,
    pub absent: bool,
    pub pad0: [u8; 6],
}
pub(crate) fn to_dim_meta(c: &DimColMetaFfi) -> DimColMeta {
    DimColMeta {
        parent: c.parent,
        parent_kind: c.parent_kind,
        kind: c.kind,
        store: c.store,
        col_type: c.col_type,
        flags: c.flags,
        lanes: c.lanes,
        lane: c.lane,
        is_present: c.is_present,
        is_map_key: c.is_map_key,
        has_path: c.has_path,
        is_jkey: c.is_jkey,
        is_key_order: c.is_key_order,
        kept: c.kept,
        plain_leaf: c.plain_leaf,
        inexact: c.inexact,
        present: c.present,
        absent: c.absent,
    }
}
/// Mirrors `sift_f2s_dim_zones` (`dims.c`).
pub(crate) fn sift_rs_f2b_dim_zones(
    col: &DimColMetaFfi,
    leaf: i32,
    member_leaf: i32,
    time_leaf: i32,
    explicit_dims: bool,
    in_explicit: bool,
) -> bool {
    let m = to_dim_meta(&*col);
    dim_needs_zones(&m, leaf, member_leaf, time_leaf, explicit_dims, in_explicit)
}
/// Mirrors `sift_f2s_dim_reads` (`dims.c`).
pub(crate) fn sift_rs_f2b_dim_reads(col: &DimColMetaFfi, has_key_leaf_array: bool) -> bool {
    let m = to_dim_meta(&*col);
    dim_reads_leaf(&m, has_key_leaf_array)
}
pub(crate) unsafe fn sift_rs_f2b_dims_validate_explicit(
    cols: *const DimColMetaFfi,
    ncols: u32,
    explicit_leaves: *const i32,
    nexplicit: u32,
) -> bool {
    let (raw_cols, leaves) = unsafe {
        (
            opt_slice(cols, ncols as usize),
            opt_slice(explicit_leaves, nexplicit as usize),
        )
    };
    let metas: Vec<DimColMeta> = raw_cols.iter().map(to_dim_meta).collect();
    validate_explicit_dim_list(&metas, leaves)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_f2b_single_day_time(
    zflags: u32,
    nnull: u32,
    zmin: i64,
    zmax: i64,
    time_unit: i64,
    tmin_out: &mut i64,
    tmax_out: &mut i64,
    day_out: &mut i32,
    month_out: &mut i32,
) -> bool {
    let Some((tmin, tmax, day, month)) =
        check_single_day_time_zone(zflags, nnull, zmin, zmax, time_unit)
    else {
        return false;
    };
    *tmin_out = tmin;
    *tmax_out = tmax;
    *day_out = day;
    *month_out = month;
    true
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_project_want_base(
    want: *mut bool,
    ncols: u32,
    member_leaf: i32,
    time_leaf: i32,
    excl_phys: i32,
    need_member: bool,
    need_time: bool,
    need_meas: bool,
    meas_mask: SiftMeasMaskC,
    base_meas_leaves: *const i32,
    nbase_meas: u32,
    ring_leaves: *const i32,
    nextra_rings: u32,
    want_extra: u8,
) {
    let (w, bml, rl) = unsafe {
        (
            opt_slice_mut(want, ncols as usize),
            opt_slice(base_meas_leaves, nbase_meas as usize),
            opt_slice(ring_leaves, nextra_rings as usize),
        )
    };
    mark_project_want_base(
        w,
        member_leaf,
        time_leaf,
        excl_phys,
        need_member,
        need_time,
        need_meas,
        SiftMeasMask::new(meas_mask.w[0], meas_mask.w[1]),
        bml,
        rl,
        want_extra,
    );
}
pub type EntOwnsFn = unsafe extern "C" fn(
    arg: *mut c_void,
    member: i64,
    key: i64,
    owns_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus;
unsafe fn write_newest_entries(
    rows: &[(i64, u32, u32)],
    out: *mut CSiftScopeNewest,
    n_out: &mut u32,
) {
    unsafe {
        let dst = opt_slice_mut(out, rows.len());
        for (d, &(time, gidx, row_ord)) in dst.iter_mut().zip(rows.iter()) {
            *d = CSiftScopeNewest {
                time,
                gidx,
                row_ord,
            };
        }
        *n_out = rows.len() as u32;
    }
}
fn call_ent_owns(
    owns_cb: EntOwnsFn,
    owns_arg: *mut c_void,
    member: i64,
    key: i64,
) -> Result<bool, SiftError> {
    sift_pg_base::guard::host_out(false, |output, eb| unsafe {
        owns_cb(owns_arg, member, key, output, eb)
    })
}
#[allow(clippy::too_many_arguments)]
unsafe fn ent_columns<'a>(
    n: u32,
    vals: *const i64,
    val_null: *const u8,
    excluded: *const u8,
    dead: *const u16,
    ndead: u32,
    members: *const i64,
    member_null: *const u8,
) -> EntColumns<'a> {
    let nu = n as usize;
    unsafe {
        EntColumns {
            vals: opt_slice(vals, nu),
            val_null: opt_slice(val_null, nu),
            excluded: (!excluded.is_null()).then(|| opt_slice(excluded, nu)),
            dead: opt_slice(dead, ndead as usize),
            members: opt_slice(members, nu),
            member_null: opt_slice(member_null, nu),
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_ent_scan_stride(
    gidx: u32,
    stride: u32,
    impure: bool,
    key: i64,
    n: u32,
    times: *const i64,
    time_null: *const u8,
    excluded: *const u8,
    dead: *const u16,
    ndead: u32,
    members: *const i64,
    member_null: *const u8,
    owns_cb: EntOwnsFn,
    owns_arg: *mut c_void,
    out: *mut CSiftScopeNewest,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cols = ent_columns(
            n,
            times,
            time_null,
            excluded,
            dead,
            ndead,
            members,
            member_null,
        );
        let rows = scan_stride_entries::<SiftError>(gidx, stride, impure, &cols, |m| {
            call_ent_owns(owns_cb, owns_arg, m, key)
        })?;
        write_newest_entries(&rows, out, &mut *(n_out));
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_ent_scan_ring(
    gidx: u32,
    impure: bool,
    key: i64,
    lo: i64,
    hi: i64,
    n: u32,
    vals: *const i64,
    val_null: *const u8,
    excluded: *const u8,
    gone: *const u16,
    ngone: u32,
    members: *const i64,
    member_null: *const u8,
    owns_cb: EntOwnsFn,
    owns_arg: *mut c_void,
    out: *mut CSiftScopeNewest,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cols = ent_columns(
            n,
            vals,
            val_null,
            excluded,
            gone,
            ngone,
            members,
            member_null,
        );
        let rows = scan_ring_entries::<SiftError>(gidx, impure, lo, hi, &cols, |m| {
            call_ent_owns(owns_cb, owns_arg, m, key)
        })?;
        write_newest_entries(&rows, out, &mut *(n_out));
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2b_select_granule_cube_rows(
    n: u32,
    month: i32,
    excluded: *const u8,
    times: *const i64,
    time_null: *const u8,
    out_rows: *mut u32,
) -> u32 {
    let nu = n as usize;
    let (ex, ts, tn, out) = unsafe {
        (
            if excluded.is_null() {
                None
            } else {
                Some(opt_slice(excluded, nu))
            },
            opt_slice(times, nu),
            opt_slice(time_null, nu),
            opt_slice_mut(out_rows, nu),
        )
    };
    let sel = select_granule_cube_rows(nu, month, ex, ts, tn);
    out[..sel.len()].copy_from_slice(&sel);
    sel.len() as u32
}
pub(crate) unsafe fn sift_rs_f2b_scale_tstrides_inplace(
    base: *mut u8,
    n: u32,
    stride_bytes: usize,
    min_off: usize,
    max_off: usize,
    unit: i64,
) {
    if unit == 1 || base.is_null() || n == 0 {
        return;
    }
    for i in 0..(n as usize) {
        let row_off = i * stride_bytes;
        unsafe {
            let pmin = base.add(row_off + min_off).cast::<i64>();
            let pmax = base.add(row_off + max_off).cast::<i64>();
            *pmin = scale_time(*pmin, unit);
            *pmax = scale_time(*pmax, unit);
        }
    }
}
fn gather_col<T: Copy>(
    src: *const T,
    ords: &[u16],
    few: bool,
    nd: usize,
) -> Result<*const T, SiftError> {
    let raw = host_palloc(nd.max(1) * size_of::<T>(), false)?.cast::<T>();
    unsafe {
        let dst = opt_slice_mut(raw, nd);
        for (i, d) in dst.iter_mut().enumerate() {
            let idx = if few { i } else { usize::from(ords[i]) };
            *d = *src.add(idx);
        }
    }
    Ok(raw)
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_gather_dead_rows(
    all: *const SiftScopeRowsFullC,
    ords: *const u16,
    nd: u32,
    few: bool,
    ndims: u16,
    nmeas: u16,
    out_ptr: &mut *mut SiftScopeRowsFullC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nd_u = nd as usize;
        let (src, ord_sl) = (&*all, opt_slice(ords, nd_u));
        let r_ptr =
            host_palloc(size_of::<SiftScopeRowsFullC>(), true)?.cast::<SiftScopeRowsFullC>();
        let r = &mut *r_ptr;
        r.n = nd;
        r.dset_filter_meas_p1 = src.dset_filter_meas_p1;
        r.member = gather_col(src.member, ord_sl, few, nd_u)?;
        r.member_null = gather_col(src.member_null, ord_sl, few, nd_u)?;
        if !src.excluded.is_null() {
            r.excluded = gather_col(src.excluded, ord_sl, few, nd_u)?;
        }
        if !src.time.is_null() {
            r.time = gather_col(src.time, ord_sl, few, nd_u)?;
            r.time_null = gather_col(src.time_null, ord_sl, few, nd_u)?;
        }
        for d in 0..usize::from(ndims).min(SIFT_SCOPE_DIMS_CAP) {
            if !src.dim[d].is_null() {
                r.dim[d] = gather_col(src.dim[d], ord_sl, few, nd_u)?;
            }
        }
        for m in 0..usize::from(nmeas).min(SIFT_SCOPE_MEAS_CAP as usize) {
            if !src.meas[m].is_null() {
                r.meas[m] = gather_col(src.meas[m], ord_sl, few, nd_u)?;
                r.meas_null[m] = gather_col(src.meas_null[m], ord_sl, few, nd_u)?;
            }
        }
        *out_ptr = r_ptr;
        Ok(())
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bDecodeSelInC {
    pub need: u32,
    pub dflags: u32,
    pub excl_leaf: i32,
    pub g: u32,
    pub phys_first: u32,
    pub base: u32,
    pub mem_gidx: u32,
    pub dset_filter_meas: i16,
    pub ndsets: u8,
    pub has_at: bool,
    pub r_want_filter: bool,
    pub em_needed: bool,
    pub has_mem_gidx: bool,
    pub has_pm: bool,
    pub has_mem_codec: bool,
    pub pad: [u8; 3],
    pub meas_mask: SiftMeasMaskC,
    pub map_mask: SiftMeasMaskC,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2bDecodeSelPlanC {
    pub project_need: u32,
    pub want_filter: bool,
    pub batch: bool,
    pub reuse: bool,
    pub member_first: bool,
    pub dset_p1: u8,
    pub pad: [u8; 3],
}
pub(crate) fn sift_rs_f2b_plan_decode_sel(i: &F2bDecodeSelInC, out: &mut F2bDecodeSelPlanC) {
    let p = plan_decode_sel(&DecodeSelInput {
        need: i.need,
        dflags: i.dflags,
        has_at: i.has_at,
        r_want_filter: i.r_want_filter,
        excl_leaf: i.excl_leaf,
        em_needed: i.em_needed,
        has_mem_gidx: i.has_mem_gidx,
        g: i.g,
        phys_first: i.phys_first,
        base: i.base,
        mem_gidx: i.mem_gidx,
        has_pm: i.has_pm,
        has_mem_codec: i.has_mem_codec,
        ndsets: i.ndsets,
        dset_filter_meas: i.dset_filter_meas,
        meas_mask: SiftMeasMask::new(i.meas_mask.w[0], i.meas_mask.w[1]),
        map_mask: SiftMeasMask::new(i.map_mask.w[0], i.map_mask.w[1]),
    });
    *out = F2bDecodeSelPlanC {
        project_need: p.project_need,
        want_filter: p.want_filter,
        batch: p.batch,
        reuse: p.reuse,
        member_first: p.member_first,
        dset_p1: p.dset_p1,
        pad: [0; 3],
    };
}
pub(crate) unsafe fn sift_rs_f2b_invert_nulls(enl: *const u8, n: u32, out: *mut u8) {
    let nu = n as usize;
    let (s, d) = unsafe { (opt_slice(enl, nu), opt_slice_mut(out, nu)) };
    invert_nulls_to_excluded(s, d);
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_ent_owns_count_mem(
    member_ids: *const i64,
    nmembers: u32,
    offsets: *const u64,
    key_ordinals: *const u32,
    npairs: u64,
    scope_keys: *const i64,
    nscope_keys: u32,
    member: i64,
    keys: *const i64,
    nkeys: u32,
    semi: bool,
) -> u32 {
    if nmembers == 0 || nkeys == 0 {
        return 0;
    }
    let (mids, offs, ords, sks, ks) = unsafe {
        (
            opt_slice(member_ids, nmembers as usize),
            opt_slice(offsets, nmembers as usize + 1),
            opt_slice(key_ordinals, npairs as usize),
            opt_slice(scope_keys, nscope_keys as usize),
            opt_slice(keys, nkeys as usize),
        )
    };
    ent_owns_count_mem(mids, offs, ords, sks, member, ks, semi)
}
