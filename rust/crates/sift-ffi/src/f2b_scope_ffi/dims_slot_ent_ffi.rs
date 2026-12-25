//! Thin C-ABI FFI adapter for dimension planning, slot header-batch/chunk-project/
//! single-day-preagg helpers, and entity stride/ring/dead-row operations
//! (`dims.c`, `slot.c`, `ent.c`).

use core::ffi::c_void;
use core::mem::size_of;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::SiftMeasMask;
use sift_f2_scope_store::dims_slot_ent_exec::{
    DecodeSelInput, DimColMeta, EntColumns, check_single_day_time_zone, dim_needs_zones,
    dim_reads_leaf, ent_owns_count_mem, invert_nulls_to_excluded, mark_project_want_base,
    plan_decode_sel, plan_header_batch, scan_ring_entries, scan_stride_entries,
    select_granule_cube_rows, validate_explicit_dim_list,
};
use sift_f2_scope_store::ent_slot_alg::plan_chunk_project;
use sift_f2_scope_store::over_exec::scale_time;
use sift_host::SiftError;

use super::host_palloc;
use super::over_core::CSiftScopeNewest;
use crate::f2_storage::cube::SiftMeasMaskC;
use crate::f2a_cube_ffi::abi::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_MEAS_CAP, SiftScopeRowsFullC};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// C ABI summary of one column schema entry for dimension decisions (`dims.c`).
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

/// Exact C ABI mirror of `SiftByteRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftByteRange {
    pub off: u64,
    pub len: u32,
    pub dst_off: u32,
}

pub(super) fn to_dim_meta(c: &DimColMetaFfi) -> DimColMeta {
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
///
/// # Safety
/// `col` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dim_zones(
    col: *const DimColMetaFfi,
    leaf: i32,
    member_leaf: i32,
    time_leaf: i32,
    explicit_dims: bool,
    in_explicit: bool,
) -> bool {
    // SAFETY: `col` is a valid pointer to `DimColMetaFfi`.
    let m = to_dim_meta(unsafe { &*col });
    dim_needs_zones(&m, leaf, member_leaf, time_leaf, explicit_dims, in_explicit)
}

/// Mirrors `sift_f2s_dim_reads` (`dims.c`).
///
/// # Safety
/// `col` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dim_reads(
    col: *const DimColMetaFfi,
    has_key_leaf_array: bool,
) -> bool {
    // SAFETY: `col` is a valid pointer to `DimColMetaFfi`.
    let m = to_dim_meta(unsafe { &*col });
    dim_reads_leaf(&m, has_key_leaf_array)
}

/// Validates an explicit `dims = '...'` column list (`sift_f2s_dims_infer`).
///
/// # Safety
/// `cols` covers `ncols`; `explicit_leaves` covers `nexplicit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dims_validate_explicit(
    cols: *const DimColMetaFfi,
    ncols: u32,
    explicit_leaves: *const i32,
    nexplicit: u32,
) -> bool {
    // SAFETY: slices bounded by caller-supplied lengths.
    let (raw_cols, leaves) = unsafe {
        (
            opt_slice(cols, ncols as usize),
            opt_slice(explicit_leaves, nexplicit as usize),
        )
    };
    let metas: Vec<DimColMeta> = raw_cols.iter().map(to_dim_meta).collect();
    validate_explicit_dim_list(&metas, leaves)
}

/// Validates and computes scaled time bounds + `(day_id, month_id)` for
/// `sift_f2s_preagg_single_day` (`slot.c`).
///
/// # Safety
/// Out pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_single_day_time(
    zflags: u32,
    nnull: u32,
    zmin: i64,
    zmax: i64,
    time_unit: i64,
    tmin_out: *mut i64,
    tmax_out: *mut i64,
    day_out: *mut i32,
    month_out: *mut i32,
) -> bool {
    let Some((tmin, tmax, day, month)) =
        check_single_day_time_zone(zflags, nnull, zmin, zmax, time_unit)
    else {
        return false;
    };
    // SAFETY: out pointers are writable.
    unsafe {
        *tmin_out = tmin;
        *tmax_out = tmax;
        *day_out = day;
        *month_out = month;
    }
    true
}

/// Plans chunk projection byte ranges for `sift_f2s_project` (`slot.c`) using
/// `sift_f2_scope_store::ent_slot_alg::plan_chunk_project`.
///
/// # Safety
/// Slices must be valid for `nchunks` entries.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_slot_plan_project(
    base_off: u64,
    nchunks: u32,
    chunk_offs: *const u32,
    chunk_lens: *const u32,
    chunk_flags: *const u16,
    have_chunk: *const bool,
    want: *mut bool,
    ranges_out: *mut CSiftByteRange,
    n_out: *mut i32,
    bytes_out: *mut usize,
) {
    let nc = nchunks as usize;
    // SAFETY: caller provides valid arrays for `nchunks` (and `nchunks - 1` for `want`).
    let (offs, lens, flags, have, want_sl, ranges) = unsafe {
        (
            opt_slice(chunk_offs, nc),
            opt_slice(chunk_lens, nc),
            opt_slice(chunk_flags, nc),
            opt_slice(have_chunk, nc),
            opt_slice_mut(want, nc.saturating_sub(1)),
            opt_slice_mut(ranges_out, nc),
        )
    };
    let (planned, total_bytes) = plan_chunk_project(base_off, offs, lens, flags, have, want_sl);
    for (dst, r) in ranges.iter_mut().zip(planned.iter()) {
        *dst = CSiftByteRange {
            off: r.off,
            len: r.len,
            dst_off: r.dst_off as u32,
        };
    }
    // SAFETY: out pointers are writable.
    unsafe {
        *n_out = planned.len() as i32;
        *bytes_out = total_bytes;
    }
}

/// Plans batched granule-header read ranges (`read_headers` in `slot.c`).
/// Returns `-1` on success, or the offending relative granule index if a granule fails `fits`.
///
/// # Safety
/// Slices must be valid for `max_count` entries.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_plan_header_batch(
    sec_off: u64,
    hdrlen: u32,
    max_count: u32,
    room: usize,
    data_offs: *const u64,
    data_lens: *const u32,
    fits: *const bool,
    ranges_out: *mut CSiftByteRange,
    n_out: *mut u32,
) -> i32 {
    let mc = max_count as usize;
    // SAFETY: slices cover `max_count` entries.
    let (doffs, dlens, fsl, rout) = unsafe {
        (
            opt_slice(data_offs, mc),
            opt_slice(data_lens, mc),
            opt_slice(fits, mc),
            opt_slice_mut(ranges_out, mc),
        )
    };
    let mut pairs = Vec::with_capacity(mc);
    for i in 0..mc {
        pairs.push((doffs[i], dlens[i], fsl[i]));
    }
    match plan_header_batch(sec_off, hdrlen, mc, room, &pairs) {
        Ok(planned) => {
            for (dst, &(off, len, dst_off)) in rout.iter_mut().zip(planned.iter()) {
                *dst = CSiftByteRange { off, len, dst_off };
            }
            // SAFETY: `n_out` is writable.
            unsafe { *n_out = planned.len() as u32 };
            -1
        }
        Err(bad_idx) => bad_idx as i32,
    }
}

/// Marks `want[]` for base projection columns (`sift_f2s_project_want` in `ent.c`).
///
/// # Safety
/// Slices must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_project_want_base(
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
    // SAFETY: slices cover caller-specified lengths.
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
    n_out: *mut u32,
) {
    // SAFETY: caller provides writable `out` buffer and `n_out`.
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
    let mut ok = false;
    crate::guard::host_try(|eb| {
        // SAFETY: invokes SIFT_HOST_TRY-guarded C callback.
        unsafe { owns_cb(owns_arg, member, key, &mut ok, eb) }
    })?;
    Ok(ok)
}

/// # Safety
/// `dead` covers `ndead` entries; every other non-null pointer covers `n`.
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
    // SAFETY: lengths are the caller's contract.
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

/// Scans one time stride of a decoded granule (`ent_scan_stride` in `ent.c`).
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_ent_scan_stride(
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
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: slices cover `n` / `ndead` entries.
        let cols = unsafe {
            ent_columns(
                n,
                times,
                time_null,
                excluded,
                dead,
                ndead,
                members,
                member_null,
            )
        };
        let rows = scan_stride_entries::<SiftError>(gidx, stride, impure, &cols, |m| {
            call_ent_owns(owns_cb, owns_arg, m, key)
        })?;
        // SAFETY: `out` has capacity for at least one stride (256) entries; `n_out` is writable.
        unsafe { write_newest_entries(&rows, out, n_out) };
        Ok(())
    })
}

/// Scans an extra ring of a decoded granule (`ent_scan_ring` in `ent.c`).
///
/// # Safety
/// All non-null pointers must be valid for their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_ent_scan_ring(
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
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: slices cover `n` / `ngone` entries.
        let cols = unsafe {
            ent_columns(
                n,
                vals,
                val_null,
                excluded,
                gone,
                ngone,
                members,
                member_null,
            )
        };
        let rows = scan_ring_entries::<SiftError>(gidx, impure, lo, hi, &cols, |m| {
            call_ent_owns(owns_cb, owns_arg, m, key)
        })?;
        // SAFETY: `out` holds up to `n` entries; `n_out` is writable.
        unsafe { write_newest_entries(&rows, out, n_out) };
        Ok(())
    })
}

/// Selects row indices for `ent_granule_cube` (`ent.c`).
///
/// # Safety
/// Slices cover `n` entries; `out_rows` holds at least `n` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_select_granule_cube_rows(
    n: u32,
    month: i32,
    excluded: *const u8,
    times: *const i64,
    time_null: *const u8,
    out_rows: *mut u32,
) -> u32 {
    let nu = n as usize;
    // SAFETY: slices cover `nu` entries.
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

/// Scales `time_min`/`time_max` of `n` `SiftTimeStride` records in place (`ent_strides` in `ent.c`).
///
/// # Safety
/// `tmins` and `tmaxs` are handled via stride pointer and stride byte size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_scale_tstrides_inplace(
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
        // SAFETY: `base` covers `n` records of `stride_bytes` with aligned i64 fields at `min_off`/`max_off`.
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
    // SAFETY: `raw` covers `nd` items; `src` covers indexed rows.
    unsafe {
        let dst = opt_slice_mut(raw, nd);
        for (i, d) in dst.iter_mut().enumerate() {
            let idx = if few { i } else { usize::from(ords[i]) };
            *d = *src.add(idx);
        }
    }
    Ok(raw)
}

/// Gathers dead rows from `all` into a freshly allocated `SiftScopeRows` in the
/// current PG memory context (`dead_rows_of` in `ent.c`).
///
/// # Safety
/// `all`, `ords`, `out_ptr`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_gather_dead_rows(
    all: *const SiftScopeRowsFullC,
    ords: *const u16,
    nd: u32,
    few: bool,
    ndims: u16,
    nmeas: u16,
    out_ptr: *mut *mut SiftScopeRowsFullC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nd_u = nd as usize;
        // SAFETY: `all` and `ords` are valid caller pointers.
        let (src, ord_sl) = unsafe { (&*all, opt_slice(ords, nd_u)) };
        let r_ptr =
            host_palloc(size_of::<SiftScopeRowsFullC>(), true)?.cast::<SiftScopeRowsFullC>();
        // SAFETY: `r_ptr` is newly zero-allocated `SiftScopeRowsFullC`.
        let r = unsafe { &mut *r_ptr };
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
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = r_ptr };
        Ok(())
    })
}

/// C-ABI input for `sift_rs_f2b_plan_decode_sel` (`decode_sel` in `ent.c`).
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

/// C-ABI output for `sift_rs_f2b_plan_decode_sel` (`decode_sel` in `ent.c`).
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

/// Computes `decode_sel` control flags in safe Rust (`ent.c`).
///
/// # Safety
/// `inp` and `out` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_plan_decode_sel(
    inp: *const F2bDecodeSelInC,
    out: *mut F2bDecodeSelPlanC,
) {
    // SAFETY: `inp` is readable.
    let i = unsafe { &*inp };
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
    // SAFETY: `out` is writable.
    unsafe {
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
}

/// Writes `out[i] = !enl[i]` for `n` rows (`decode_sel` in `ent.c`).
///
/// # Safety
/// `enl` and `out` cover `n` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_invert_nulls(enl: *const u8, n: u32, out: *mut u8) {
    let nu = n as usize;
    // SAFETY: slices cover `nu` bytes.
    let (s, d) = unsafe { (opt_slice(enl, nu), opt_slice_mut(out, nu)) };
    invert_nulls_to_excluded(s, d);
}

/// Counts queried keys owned by `member` in an in-memory CSR pair map (`ent_owns_count`).
///
/// # Safety
/// Slices cover declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_ent_owns_count_mem(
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
    // SAFETY: slices cover declared lengths.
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
