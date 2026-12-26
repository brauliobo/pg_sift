//! Live C-ABI FFI cutover for `sift_f2_scope_map_dim_emit` (`scope/run_map_each.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::scope::r3_exec::{
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SCOPE_FCLAUSE_DIST_NOTNULL, fmix64, mix_hash_component,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SLA_SKIP};

use crate::f2::scope::common::{
    Datum, R3ScopeAggDesc, R3ScopeSpecInfo, ScopeAggAccC, check_interrupts, r3_pg_scope_agg_desc,
    r3_pg_scope_phase_visit_map_dim, r3_pg_scope_spec_info, scope_rec_size, scope_rec_view,
};
use crate::f2::scope::exec::dimension_filter::{
    sift_f2_scope_ext_cell_matches, sift_f2_scope_ext_filter_matches, sift_rs_scope_resolve_dim_out,
};
use crate::f2::scope::exec::dimensions::sift_f2_scope_ext_bin_cnt;
use crate::f2::scope::exec::map_each::{
    sift_f2_scope_build_slot_groups, sift_f2_scope_dim_setup, sift_f2_scope_ent_dim_view,
    sift_f2_scope_map_dim_acc, sift_rs_scope_can_ent_month_dist,
};
use crate::shared::SiftScopeCubeAccC;
use crate::shared::SiftScopeDimC;
use crate::shared::SiftScopeGroupBinsC;
use crate::shared::SiftScopeGroupExtC;
use crate::shared::SiftScopeGroupMC;
use crate::shared::SiftScopeShapeC;

use crate::f2::scope::common::SIFT_SCOPE_LAYOUT_MEAS;

pub(crate) use crate::f2::scope::exec::run::execution_host::*;

struct MapDimBucket {
    grp_idx: i32,
    out_vals: Vec<Datum>,
    out_nulls: Vec<bool>,
    has_rows: bool,
    aggs: Vec<ScopeAggAccC>,
}

pub(super) fn hash_group_datums(
    ext: *const c_void,
    ngroup_key_dims: usize,
    vals: &[Datum],
    nulls: &[bool],
    idx_bias: u64,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut hash = 0u32;
    for i in 0..ngroup_key_dims {
        let h = if nulls[i] {
            0x9e37_79b9u32
        } else {
            let mut hv = 0u32;
            // SAFETY: hashes datum under `SIFT_HOST_TRY`.
            let st = unsafe { r3_pg_scope_ext_group_hash(ext, i as i32, vals[i], &mut hv, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            hv
        };
        hash = mix_hash_component(
            hash,
            h,
            (i as u64 + idx_bias).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        );
    }
    Ok(hash)
}

pub(super) fn group_datums_eq(
    ext: *const c_void,
    ngroup_key_dims: usize,
    a_vals: &[Datum],
    a_nulls: &[bool],
    b_vals: &[Datum],
    b_nulls: &[bool],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    for i in 0..ngroup_key_dims {
        if a_nulls[i] != b_nulls[i] {
            return Ok(false);
        }
        if !b_nulls[i] {
            let mut eq = false;
            // SAFETY: compares datums under `SIFT_HOST_TRY`.
            let st = unsafe {
                r3_pg_scope_ext_group_eq(ext, i as i32, a_vals[i], b_vals[i], &mut eq, err)
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if !eq {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn read_aggs_desc(sp: *const c_void, naggs: usize) -> Vec<R3ScopeAggDesc> {
    let mut aggs_desc = Vec::with_capacity(naggs);
    for j in 0..naggs {
        let mut ad = R3ScopeAggDesc::default();
        // SAFETY: `j < naggs`.
        unsafe { r3_pg_scope_agg_desc(sp, j as i32, &mut ad) };
        aggs_desc.push(ad);
    }
    aggs_desc
}

pub(super) fn setup_dim_view(
    sp: *const c_void,
    ext: *const c_void,
    cube: *const SiftScopeCubeAccC,
) -> Option<(*const SiftScopeDimC, u32, [i32; SIFT_SCOPE_DIMS_CAP], bool)> {
    let mut sd_ptr: *const SiftScopeDimC = ptr::null();
    let mut nk = 0u32;
    let mut dim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
    let mut has_dist = false;
    // SAFETY: pure Rust setup.
    let ok = unsafe {
        sift_f2_scope_dim_setup(
            sp,
            ext,
            cube,
            &mut sd_ptr,
            &mut nk,
            dim_slot.as_mut_ptr(),
            &mut has_dist,
        )
    };
    if ok && !sd_ptr.is_null() {
        Some((sd_ptr, nk, dim_slot, has_dist))
    } else {
        None
    }
}

pub(super) struct EntMonthDistPrep {
    pub(super) mo_lo: i32,
    pub(super) mo_hi: i32,
    pub(super) span: ScopeSpanC,
    pub(super) ids_ptr: *const i64,
    pub(super) nent: u32,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn query_ent_month_dist(
    sp: *const c_void,
    sc: *mut c_void,
    w: *const ScopeMonthWindowC,
    grain: u32,
    bucket: i32,
    cube: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<Option<EntMonthDistPrep>, SiftStatus> {
    let mut mo_lo = 0i32;
    let mut mo_hi = 0i32;
    let mut ids_ptr: *const i64 = ptr::null();
    let mut nent = 0u32;
    let mut can_em = false;
    // SAFETY: checks entity-month availability under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_rs_scope_can_ent_month_dist(
            sp,
            sc,
            w,
            grain,
            bucket,
            cube,
            &mut mo_lo,
            &mut mo_hi,
            &mut ids_ptr,
            &mut nent,
            &mut can_em,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !can_em {
        return Ok(None);
    }
    let span = if mo_lo == SIFT_SCOPE_NO_MONTH {
        ScopeSpanC::ALL
    } else {
        ScopeSpanC {
            all: false,
            hi_open: false,
            lo: sift_f2_cube::shape::scope_month_first(mo_lo),
            hi: sift_f2_cube::shape::scope_month_end(mo_hi),
        }
    };
    Ok(Some(EntMonthDistPrep {
        mo_lo,
        mo_hi,
        span,
        ids_ptr,
        nent,
    }))
}

pub(super) fn prepare_gone_checked(
    sc: *mut c_void,
    span: ScopeSpanC,
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut gone_ok = false;
    // SAFETY: prepares gone rowset under `SIFT_HOST_TRY`.
    let st = unsafe { r3_pg_scope_prepare_gone(sc, span, &mut gone_ok, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !gone_ok {
        *inexact = true;
    }
    Ok(gone_ok)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn for_each_ent_month_cube(
    sc: *mut c_void,
    sp: *const c_void,
    prep: &EntMonthDistPrep,
    cube: *const SiftScopeCubeAccC,
    scratch_name: &'static core::ffi::CStr,
    inexact: &mut bool,
    err: *mut SiftErrBuf,
    mut body: impl FnMut(usize, &SiftScopeCubeAccC, &mut bool) -> Result<(), SiftStatus>,
) -> Result<bool, SiftStatus> {
    let ids = if prep.nent > 0 && !prep.ids_ptr.is_null() {
        // SAFETY: `ids_ptr` holds `nent` valid `i64`s.
        unsafe { slice::from_raw_parts(prep.ids_ptr, prep.nent as usize) }
    } else {
        &[]
    };
    let mut scratch_cx: *mut c_void = ptr::null_mut();
    let mut old_cx: *mut c_void = ptr::null_mut();
    // SAFETY: creates scratch MemoryContext under `SIFT_HOST_TRY`.
    let st = unsafe {
        r3_pg_scope_scratch_enter(scratch_name.as_ptr(), &mut scratch_cx, &mut old_cx, err)
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut ret_st = SiftStatus::Ok;
    for (ei, &id) in ids.iter().enumerate() {
        if *inexact {
            break;
        }
        if let Err(st) = check_interrupts(err) {
            ret_st = st;
            break;
        }
        // SAFETY: resets scratch context.
        unsafe { r3_pg_scope_scratch_reset(scratch_cx) };
        // SAFETY: populated by `r3_pg_scope_read_ent_cube_impl`.
        let mut ec: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        // SAFETY: reads entity cube under `SIFT_HOST_TRY`.
        let st = unsafe {
            r3_pg_scope_read_ent_cube_impl(
                sc, sp, id, prep.mo_lo, prep.mo_hi, prep.span, cube, &mut ec, err,
            )
        };
        if st != SiftStatus::Ok {
            ret_st = st;
            break;
        }
        if ec.row_count > 0
            && let Err(st) = body(ei, &ec, inexact)
        {
            ret_st = st;
        }
        // SAFETY: frees `ec`.
        unsafe { crate::f2::scope::exec::merge::r3_pg_merge_scube_free(&mut ec) };
        if ret_st != SiftStatus::Ok {
            break;
        }
    }
    // SAFETY: switches back and deletes scratch context.
    unsafe { r3_pg_scope_scratch_leave(scratch_cx, old_cx) };
    if ret_st != SiftStatus::Ok {
        return Err(ret_st);
    }
    Ok(!*inexact)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn match_and_resolve_dim_cell(
    sp: *const c_void,
    sc: *mut c_void,
    dx: *const c_void,
    ext: *const c_void,
    keys: *const i64,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    resolve_out: bool,
    rvals: &mut [Datum],
    rnulls: &mut [bool],
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: non-throwing filter match.
    let matched =
        unsafe { sift_f2_scope_ext_cell_matches(sp, sc, dx, keys, dim_slot.as_ptr(), inexact) };
    if *inexact || !matched {
        return Ok(false);
    }
    if !resolve_out {
        return Ok(true);
    }
    let mut ok = false;
    // SAFETY: resolves dim output datums under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_rs_scope_resolve_dim_out(
            sp,
            sc,
            ext,
            keys,
            dim_slot.as_ptr(),
            rvals.as_mut_ptr(),
            rnulls.as_mut_ptr(),
            inexact,
            &mut ok,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(!*inexact && ok)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn bump_filtered_dist_agg(
    sp: *const c_void,
    sc: *const c_void,
    dx: *const c_void,
    ext: *const c_void,
    agg_idx: usize,
    fclause: i32,
    keys: *const i64,
    dim_slot: *const i32,
    seq: i32,
    acc: &mut ScopeAggAccC,
    inexact: &mut bool,
) {
    if fclause != 0 && (fclause & SCOPE_FCLAUSE_DIST_NOTNULL) == 0 {
        // SAFETY: non-throwing filter check.
        let ok = unsafe {
            sift_f2_scope_ext_filter_matches(
                sp,
                sc,
                dx,
                ext,
                agg_idx as i32,
                fclause,
                keys,
                dim_slot,
                inexact,
            )
        };
        if !ok {
            return;
        }
    }
    if acc.last_eid != seq {
        acc.last_eid = seq;
        acc.cnt = acc.cnt.wrapping_add(1);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_dim_group_meas(
    shape: SiftScopeShapeC,
    gm: *const SiftScopeGroupMC,
    ge: *const SiftScopeGroupExtC,
    gb: *const SiftScopeGroupBinsC,
    use_att: i32,
    cnt: u64,
    kind: u32,
    fclause: i32,
    incl_nulls_for_bins: bool,
) -> (u64, i128, f64, bool, Option<(i64, i64)>, u64) {
    if kind == SAGG_COUNT_STAR {
        return (0, 0, 0.0, false, None, 0);
    }
    let ua = use_att.max(0) as usize;
    // SAFETY: `gm[ua]` is valid.
    let m = unsafe { &*gm.add(ua) };
    let flt = ((shape.float_meas.w[ua / 64] >> (ua & 63)) & 1) != 0;
    let (msum, msum_f) = if flt {
        // SAFETY: `flt` selects `sum_f`.
        (0i128, unsafe { m.val.sum_f })
    } else {
        // SAFETY: integer sum arm is active.
        (
            crate::f2::scope::common::ci128_to_i128(unsafe { m.val.sum }),
            0.0,
        )
    };
    let mm = if !ge.is_null() {
        // SAFETY: `ge[ua]` is valid.
        let e = unsafe { &*ge.add(ua) };
        Some((e.min, e.max))
    } else {
        None
    };
    let bc = if (1..=63).contains(&fclause) {
        // SAFETY: pure Rust bin count.
        unsafe {
            sift_f2_scope_ext_bin_cnt(shape, gb, gm, use_att, cnt, fclause, incl_nulls_for_bins)
        }
    } else {
        0
    };
    (m.nn, msum, msum_f, flt, mm, bc)
}

#[inline]
pub(super) fn leaf_is_skipped(ec: &SiftScopeCubeAccC, attno: usize) -> bool {
    attno >= usize::from(ec.shape.nmeas) || ec.leaf.is_null() || {
        // SAFETY: `attno < ec.shape.nmeas` and `ec.leaf` is non-null.
        (unsafe { (*ec.leaf.add(attno)).zflags } & SIFT_SLA_SKIP) != 0
    }
}

fn map_dim_vals_hash(
    ext: *const c_void,
    ngroup_key_dims: usize,
    vals: &[Datum],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    hash_group_datums(ext, ngroup_key_dims, vals, nulls, 1, err)
}

#[allow(clippy::too_many_arguments)]
fn find_map_dim_bucket(
    ext: *const c_void,
    ngroup_key_dims: usize,
    buckets: &mut Vec<MapDimBucket>,
    ht: &mut [u32],
    grp_idx: i32,
    vhash: u32,
    vals: &[Datum],
    nulls: &[bool],
    naggs: usize,
    create: bool,
    err: *mut SiftErrBuf,
) -> Result<Option<usize>, SiftStatus> {
    let hash = (fmix64(grp_idx as u64) as u32) ^ vhash;
    let mask = (ht.len() - 1) as u32;
    let mut h = hash & mask;
    while ht[h as usize] != 0 {
        let idx = (ht[h as usize] - 1) as usize;
        let b = &buckets[idx];
        if b.grp_idx == grp_idx
            && group_datums_eq(
                ext,
                ngroup_key_dims,
                &b.out_vals,
                &b.out_nulls,
                vals,
                nulls,
                err,
            )?
        {
            return Ok(Some(idx));
        }
        h = (h + 1) & mask;
    }
    if !create {
        return Ok(None);
    }
    let idx = buckets.len();
    buckets.push(MapDimBucket {
        grp_idx,
        out_vals: vals.to_vec(),
        out_nulls: nulls.to_vec(),
        has_rows: false,
        aggs: vec![ScopeAggAccC::default(); naggs.max(1)],
    });
    ht[h as usize] = (idx + 1) as u32;
    Ok(Some(idx))
}

#[allow(clippy::too_many_arguments)]
fn count_dim_distinct(
    sp: *const c_void,
    info: &R3ScopeSpecInfo,
    aggs_desc: &[R3ScopeAggDesc],
    sc: *mut c_void,
    dx: *const c_void,
    ext: *const c_void,
    cube: *const SiftScopeCubeAccC,
    bucket: i32,
    grain: u32,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    slot_grp: &[i32],
    buckets: &mut Vec<MapDimBucket>,
    ht: &mut [u32],
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: `ext` is valid.
    let w_cur = unsafe { r3_pg_scope_ext_w_cur(ext) };
    let Some(prep) = query_ent_month_dist(sp, sc, w_cur, grain, bucket, cube, err)? else {
        *inexact = true;
        return Ok(false);
    };
    if !prepare_gone_checked(sc, prep.span, inexact, err)? {
        return Ok(false);
    }
    let ngd = info.ngroup_dims.max(0) as usize;
    let ngkd = info.ngroup_key_dims.max(0) as usize;
    let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
    let mut rvals = vec![0usize; ngd];
    let mut rnulls = vec![false; ngd];
    for_each_ent_month_cube(
        sc,
        sp,
        &prep,
        cube,
        c"sift map distinct entity",
        inexact,
        err,
        |ei, ec, inexact| {
            // SAFETY: selects entity dim view (non-throwing).
            let esd_ptr = unsafe { sift_f2_scope_ent_dim_view(sp, ec) };
            if esd_ptr.is_null() {
                *inexact = true;
                return Ok(());
            }
            // SAFETY: `esd_ptr` is valid.
            let esd = unsafe { &*esd_ptr };
            let enk = u32::from(esd.nk);
            let ersz = scope_rec_size(&ec.shape, enk);
            for i in 0..esd.ngroups {
                if *inexact {
                    break;
                }
                // SAFETY: `i < esd.ngroups`.
                let rv = unsafe {
                    scope_rec_view(
                        &ec.shape,
                        esd.groups.cast::<u8>().add(i as usize * ersz),
                        enk,
                    )
                };
                if rv.cnt == 0
                    || !match_and_resolve_dim_cell(
                        sp,
                        sc,
                        dx,
                        ext,
                        rv.keys,
                        dim_slot,
                        true,
                        &mut rvals,
                        &mut rnulls,
                        inexact,
                        err,
                    )?
                {
                    continue;
                }
                let vhash = map_dim_vals_hash(ext, ngkd, &rvals, &rnulls, err)?;
                for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
                    if *inexact {
                        break;
                    }
                    let attno = usize::from(info.map_slots[s]);
                    if leaf_is_skipped(ec, attno) {
                        *inexact = true;
                        break;
                    }
                    // SAFETY: `rv.gm[attno]` is valid.
                    if unsafe { (*rv.gm.add(attno)).nn } == 0 {
                        continue;
                    }
                    let Some(b_idx) = find_map_dim_bucket(
                        ext,
                        ngkd,
                        buckets,
                        ht,
                        sg,
                        vhash,
                        &rvals,
                        &rnulls,
                        aggs_desc.len(),
                        false,
                        err,
                    )?
                    else {
                        continue;
                    };
                    let b = &mut buckets[b_idx];
                    let seq = (ei + 1) as i32;
                    for (j, ad) in aggs_desc.iter().enumerate() {
                        if *inexact {
                            break;
                        }
                        if ad.kind != SAGG_COUNT_DISTINCT {
                            continue;
                        }
                        if !ad.is_map && ad.fclause == SCOPE_FCLAUSE_DIST_NOTNULL {
                            *inexact = true;
                            break;
                        }
                        bump_filtered_dist_agg(
                            sp,
                            sc,
                            dx,
                            ext,
                            j,
                            ad.fclause,
                            rv.keys,
                            dim_slot.as_ptr(),
                            seq,
                            &mut b.aggs[j],
                            inexact,
                        );
                    }
                }
            }
            Ok(())
        },
    )
}

/// Live C-ABI cutover of `sift_f2_scope_map_dim_emit`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_scope_map_dim_emit(
    sp: *const c_void,
    sc: *mut c_void,
    dx: *const c_void,
    ext: *const c_void,
    cube: *const SiftScopeCubeAccC,
    key: Datum,
    bucket: i32,
    grain: u32,
    emit_fn: *const c_void,
    arg: *mut c_void,
    inexact: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: phase visit counter does not throw.
    unsafe { r3_pg_scope_phase_visit_map_dim() };
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    // SAFETY: `cube` is valid.
    let c = unsafe { &*cube };
    if info.nmap_active == 0 || c.row_count == 0 {
        // SAFETY: `sp` is valid.
        if unsafe { r3_pg_scope_is_scalar(sp) } {
            // SAFETY: emits zero row under `SIFT_HOST_TRY`.
            return unsafe { r3_pg_scope_emit_zero_map(sp, key, emit_fn, arg, err) };
        }
        return SiftStatus::Ok;
    }
    let Some((sd_ptr, nk, dim_slot, has_dist)) = setup_dim_view(sp, ext, cube) else {
        // SAFETY: `inexact` is writable.
        unsafe {
            *inexact = true;
        }
        return SiftStatus::Ok;
    };
    let ngd = info.ngroup_dims.max(0) as usize;
    let ngkd = info.ngroup_key_dims.max(0) as usize;
    let naggs = info.naggs.max(0) as usize;
    let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
    // SAFETY: reads work_mem/2 budget.
    let budget = unsafe { r3_pg_scope_work_mem_half() };
    let entry_sz = size_of::<MapDimBucket>()
        + ngd * (size_of::<Datum>() + size_of::<bool>())
        + naggs.max(1) * size_of::<ScopeAggAccC>()
        + 24;
    let mut ht_cap = 16usize;
    if (ht_cap / 2) * (entry_sz + 2 * size_of::<u32>()) > budget {
        // SAFETY: `inexact` is writable.
        unsafe {
            *inexact = true;
        }
        return SiftStatus::Ok;
    }
    let mut slot_grp = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
    let mut grp_rep = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
    // SAFETY: builds slot groups.
    unsafe {
        sift_f2_scope_build_slot_groups(sp, slot_grp.as_mut_ptr(), grp_rep.as_mut_ptr());
    }
    let aggs_desc = read_aggs_desc(sp, naggs);
    let mut buckets: Vec<MapDimBucket> = Vec::with_capacity(ht_cap / 2);
    let mut ht = vec![0u32; ht_cap];
    let mut rvals = vec![0usize; ngd];
    let mut rnulls = vec![false; ngd];
    // SAFETY: `sd_ptr` is valid.
    let sd = unsafe { &*sd_ptr };
    let rsz = scope_rec_size(&c.shape, nk);
    let mut inex = false;

    let cell_at = |idx: u32,
                   rvals: &mut [Datum],
                   rnulls: &mut [bool],
                   inex: &mut bool|
     -> Result<Option<crate::f2::scope::common::ScopeRecView>, SiftStatus> {
        check_interrupts(err)?;
        // SAFETY: `idx < sd.ngroups`.
        let rv =
            unsafe { scope_rec_view(&c.shape, sd.groups.cast::<u8>().add(idx as usize * rsz), nk) };
        if rv.cnt == 0 {
            return Ok(None);
        }
        let ok = match_and_resolve_dim_cell(
            sp, sc, dx, ext, rv.keys, &dim_slot, true, rvals, rnulls, inex, err,
        )?;
        Ok(ok.then_some(rv))
    };

    for i in 0..sd.ngroups {
        let rv_opt = match cell_at(i, &mut rvals, &mut rnulls, &mut inex) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if inex {
            // SAFETY: `inexact` is writable.
            unsafe {
                *inexact = true;
            }
            return SiftStatus::Ok;
        }
        let Some(rv) = rv_opt else {
            continue;
        };
        let vhash = match map_dim_vals_hash(ext, ngkd, &rvals, &rnulls, err) {
            Ok(h) => h,
            Err(st) => return st,
        };
        for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
            let attno = i32::from(info.map_slots[s]);
            // SAFETY: `rv.gm[attno]` is valid.
            if unsafe { (*rv.gm.add(attno as usize)).nn } == 0 {
                continue;
            }
            let b_idx = match find_map_dim_bucket(
                ext,
                ngkd,
                &mut buckets,
                &mut ht,
                sg,
                vhash,
                &rvals,
                &rnulls,
                naggs,
                false,
                err,
            ) {
                Ok(Some(idx)) => idx,
                Ok(None) => {
                    if buckets.len() == ht_cap / 2 {
                        if ht_cap
                            * (entry_sz + 2 * size_of::<u32>() + size_of::<MapDimBucket>() / 2)
                            > budget
                        {
                            // SAFETY: `inexact` is writable.
                            unsafe {
                                *inexact = true;
                            }
                            return SiftStatus::Ok;
                        }
                        ht_cap *= 2;
                        ht = vec![0u32; ht_cap];
                        let mask = (ht_cap - 1) as u32;
                        for (k, item) in buckets.iter().enumerate() {
                            let ivh = match map_dim_vals_hash(
                                ext,
                                ngkd,
                                &item.out_vals,
                                &item.out_nulls,
                                err,
                            ) {
                                Ok(h) => h,
                                Err(st) => return st,
                            };
                            let mut h = ((fmix64(item.grp_idx as u64) as u32) ^ ivh) & mask;
                            while ht[h as usize] != 0 {
                                h = (h + 1) & mask;
                            }
                            ht[h as usize] = (k + 1) as u32;
                        }
                    }
                    match find_map_dim_bucket(
                        ext,
                        ngkd,
                        &mut buckets,
                        &mut ht,
                        sg,
                        vhash,
                        &rvals,
                        &rnulls,
                        naggs,
                        true,
                        err,
                    ) {
                        Ok(Some(idx)) => idx,
                        Ok(None) => continue,
                        Err(st) => return st,
                    }
                }
                Err(st) => return st,
            };
            let b = &mut buckets[b_idx];
            // SAFETY: non-throwing Rust accumulation.
            unsafe {
                sift_f2_scope_map_dim_acc(
                    sp,
                    sc,
                    dx,
                    ext,
                    c.shape,
                    rv.keys,
                    dim_slot.as_ptr(),
                    rv.cnt,
                    rv.gm,
                    rv.ge,
                    rv.gb,
                    attno,
                    b.aggs.as_mut_ptr(),
                    &mut b.has_rows,
                    &mut inex,
                );
            }
            if inex {
                // SAFETY: `inexact` is writable.
                unsafe {
                    *inexact = true;
                }
                return SiftStatus::Ok;
            }
        }
    }

    if has_dist && !buckets.is_empty() {
        match count_dim_distinct(
            sp,
            &info,
            &aggs_desc,
            sc,
            dx,
            ext,
            cube,
            bucket,
            grain,
            &dim_slot,
            &slot_grp,
            &mut buckets,
            &mut ht,
            &mut inex,
            err,
        ) {
            Ok(true) => {}
            Ok(false) => {
                // SAFETY: `inexact` is writable.
                unsafe {
                    *inexact = inex;
                }
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
    }
    if buckets.is_empty() {
        // SAFETY: `sp` is valid.
        if unsafe { r3_pg_scope_is_scalar(sp) } {
            // SAFETY: emits zero row under `SIFT_HOST_TRY`.
            return unsafe { r3_pg_scope_emit_zero_map(sp, key, emit_fn, arg, err) };
        }
        return SiftStatus::Ok;
    }
    for b in &buckets {
        if !b.has_rows {
            continue;
        }
        // SAFETY: emits bucket row under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            r3_pg_scope_emit_map_dim_bucket(
                sp,
                ext,
                c.shape,
                key,
                bucket,
                grain,
                grp_rep[b.grp_idx as usize],
                b.out_vals.as_ptr(),
                b.out_nulls.as_ptr(),
                b.aggs.as_ptr(),
                emit_fn,
                arg,
                err,
            )
        });
    }
    SiftStatus::Ok
}
