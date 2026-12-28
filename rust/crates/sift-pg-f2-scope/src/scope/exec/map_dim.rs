use crate::f2::scope::common::{
    Datum, SIFT_SCOPE_LAYOUT_MEAS, ScopeAggAccC, ScopeAggDesc, ScopeSpecInfo, check_interrupts,
    pg_scope_phase_visit_map_dim, read_agg_desc, read_spec_info, scope_rec_size, scope_rec_view,
};
use crate::f2::scope::exec::dimension_filter::{
    SiftRsScopeResolveDimOutArgs, sift_f2_scope_ext_cell_matches, sift_f2_scope_ext_filter_matches,
    sift_rs_scope_resolve_dim_out,
};
use crate::f2::scope::exec::dimensions::sift_f2_scope_ext_bin_cnt;
use crate::f2::scope::exec::map_each::{
    SiftF2ScopeMapDimAccArgs, SiftRsScopeCanEntMonthDistArgs, sift_f2_scope_build_slot_groups,
    sift_f2_scope_dim_setup, sift_f2_scope_ent_dim_view, sift_f2_scope_map_dim_acc,
    sift_rs_scope_can_ent_month_dist,
};
pub(crate) use crate::f2::scope::exec::run::execution::*;
use crate::scope::exec::dimension_filter::SiftF2ScopeExtFilterMatchesArgs;
use crate::shared::{
    SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC,
    SiftScopeShapeC,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostScope, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::scope::merge_lookup::{
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SCOPE_FCLAUSE_DIST_NOTNULL, fmix64, mix_hash_component,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SLA_SKIP};
struct MapDimBucket {
    grp_idx: i32,
    out_vals: Vec<Datum>,
    out_nulls: Vec<bool>,
    has_rows: bool,
    aggs: Vec<ScopeAggAccC>,
}
pub(super) fn hash_group_datums(
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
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
            let st = unsafe { pg_scope_ext_group_hash(ext, i as i32, vals[i], &mut hv, err) };
            st.into_result()?;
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
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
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
            crate::check_status(unsafe {
                pg_scope_ext_group_eq(ext, i as i32, a_vals[i], b_vals[i], &mut eq, err)
            })?;
            if !eq {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
pub(super) fn read_aggs_desc(
    sp: *const sift_abi::handles::SiftAggSpec,
    naggs: usize,
) -> Vec<ScopeAggDesc> {
    let mut aggs_desc = Vec::with_capacity(naggs);
    for j in 0..naggs {
        let mut ad = ScopeAggDesc::default();
        unsafe { read_agg_desc(sp.cast(), j as i32, &mut ad) };
        aggs_desc.push(ad);
    }
    aggs_desc
}
pub(super) fn setup_dim_view(
    sp: *const sift_abi::handles::SiftAggSpec,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
) -> Option<(*const SiftScopeDimC, u32, [i32; SIFT_SCOPE_DIMS_CAP], bool)> {
    let (mut sd_ptr, mut nk) = (ptr::null(), 0u32);
    let mut dim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
    let mut has_dist = false;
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
pub(super) fn query_ent_month_dist(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    w: *const ScopeMonthWindowC,
    grain: u32,
    bucket: i32,
    cube: *const SiftScopeCubeAccC,
    err: &mut SiftErrBuf,
) -> Result<Option<EntMonthDistPrep>, SiftStatus> {
    let (mut mo_lo, mut mo_hi, mut ids_ptr, mut nent) = (0i32, 0i32, ptr::null(), 0u32);
    let mut can_em = false;
    crate::check_status(unsafe {
        sift_rs_scope_can_ent_month_dist(SiftRsScopeCanEntMonthDistArgs {
            sp,
            sc,
            w,
            grain,
            bucket,
            cube,
            mo_lo: &mut mo_lo,
            mo_hi: &mut mo_hi,
            ids_out: &mut ids_ptr,
            nent_out: &mut nent,
            ok_out: &mut can_em,
            err,
        })
    })?;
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
    sc: *mut HostScope,
    span: ScopeSpanC,
    inexact: &mut bool,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut gone_ok = false;
    crate::check_status(unsafe { pg_scope_prepare_gone(sc, span, &mut gone_ok, err) })?;
    if !gone_ok {
        *inexact = true;
    }
    Ok(gone_ok)
}
pub(super) fn for_each_ent_month_cube(
    sc: *mut HostScope,
    sp: *const sift_abi::handles::SiftAggSpec,
    prep: &EntMonthDistPrep,
    cube: *const SiftScopeCubeAccC,
    scratch_name: &'static core::ffi::CStr,
    inexact: &mut bool,
    err: *mut SiftErrBuf,
    mut body: impl FnMut(usize, &SiftScopeCubeAccC, &mut bool) -> Result<(), SiftStatus>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let ids = if prep.nent > 0 && !prep.ids_ptr.is_null() {
            slice::from_raw_parts(prep.ids_ptr, prep.nent as usize)
        } else {
            &[]
        };
        let mut scratch_cx = ptr::null_mut();
        let mut old_cx = ptr::null_mut();
        let st = pg_scope_scratch_enter(
            scratch_name.as_ptr(),
            &mut scratch_cx,
            &mut old_cx,
            &mut *err,
        );
        st.into_result()?;
        let mut ret_st = SiftStatus::Ok;
        for (ei, &id) in ids.iter().enumerate() {
            if *inexact {
                break;
            }
            if let Err(st) = check_interrupts(err) {
                ret_st = st;
                break;
            }
            crate::f2::scope::exec::run::pg::pg_mcxt_reset(scratch_cx);
            let mut ec = SiftScopeCubeAccC::default();
            let st = pg_scope_read_ent_cube_impl(PgScopeReadEntCubeImplArgs {
                sc,
                sp: sp.cast(),
                id,
                mo_lo: prep.mo_lo,
                mo_hi: prep.mo_hi,
                span: prep.span,
                cube,
                ec: &mut ec,
                err: &mut *err,
            });
            if st != SiftStatus::Ok {
                ret_st = st;
                break;
            }
            if ec.row_count > 0
                && let Err(st) = body(ei, &ec, inexact)
            {
                ret_st = st;
            }
            crate::f2::scope::exec::run::pg::scube_free(&mut ec);
            if ret_st != SiftStatus::Ok {
                break;
            }
        }
        pg_scope_scratch_leave(scratch_cx, old_cx.cast());
        ret_st.into_result()?;
        Ok(!*inexact)
    }
}
pub(super) struct MatchAndResolveDimCellArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) sp: *const sift_abi::handles::SiftAggSpec,
    pub(super) sc: *mut HostScope,
    pub(super) dx: *const c_void,
    pub(super) ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub(super) keys: *const i64,
    pub(super) dim_slot: &'a0 [i32; SIFT_SCOPE_DIMS_CAP],
    pub(super) resolve_out: bool,
    pub(super) rvals: &'a1 mut [Datum],
    pub(super) rnulls: &'a2 mut [bool],
    pub(super) inexact: &'a3 mut bool,
    pub(super) err: &'a4 mut SiftErrBuf,
}
pub(super) fn match_and_resolve_dim_cell(
    MatchAndResolveDimCellArgs {
        sp,
        sc,
        dx,
        ext,
        keys,
        dim_slot,
        resolve_out,
        rvals,
        rnulls,
        inexact,
        err,
    }: MatchAndResolveDimCellArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let matched = sift_f2_scope_ext_cell_matches(sp, sc, dx, keys, dim_slot.as_ptr(), inexact);
        if *inexact || !matched {
            return Ok(false);
        }
        if !resolve_out {
            return Ok(true);
        }
        let mut ok = false;
        crate::check_status(sift_rs_scope_resolve_dim_out(
            SiftRsScopeResolveDimOutArgs {
                sp,
                sc,
                ext,
                keys,
                dim_slot: dim_slot.as_ptr(),
                rvals: rvals.as_mut_ptr(),
                rnulls: rnulls.as_mut_ptr(),
                inexact,
                ok_out: &mut ok,
                err,
            },
        ))?;
        Ok(!*inexact && ok)
    }
}
pub(super) struct BumpFilteredDistAggArgs<'a0, 'a1> {
    pub(super) sp: *const sift_abi::handles::SiftAggSpec,
    pub(super) sc: *const HostScope,
    pub(super) dx: *const c_void,
    pub(super) ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub(super) agg_idx: usize,
    pub(super) fclause: i32,
    pub(super) keys: *const i64,
    pub(super) dim_slot: *const i32,
    pub(super) seq: i32,
    pub(super) acc: &'a0 mut ScopeAggAccC,
    pub(super) inexact: &'a1 mut bool,
}
pub(super) fn bump_filtered_dist_agg(
    BumpFilteredDistAggArgs {
        sp,
        sc,
        dx,
        ext,
        agg_idx,
        fclause,
        keys,
        dim_slot,
        seq,
        acc,
        inexact,
    }: BumpFilteredDistAggArgs<'_, '_>,
) {
    if fclause != 0 && (fclause & SCOPE_FCLAUSE_DIST_NOTNULL) == 0 {
        let ok = unsafe {
            sift_f2_scope_ext_filter_matches(SiftF2ScopeExtFilterMatchesArgs {
                sp,
                sc,
                dx,
                ext,
                j: agg_idx as i32,
                fc: fclause,
                keys,
                dim_slot,
                inexact,
            })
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
pub(super) struct ExtractDimGroupMeasArgs {
    pub(super) shape: SiftScopeShapeC,
    pub(super) gm: *const SiftScopeGroupMC,
    pub(super) ge: *const SiftScopeGroupExtC,
    pub(super) gb: *const SiftScopeGroupBinsC,
    pub(super) use_att: i32,
    pub(super) cnt: u64,
    pub(super) kind: u32,
    pub(super) fclause: i32,
    pub(super) incl_nulls_for_bins: bool,
}
pub(super) fn extract_dim_group_meas(
    ExtractDimGroupMeasArgs {
        shape,
        gm,
        ge,
        gb,
        use_att,
        cnt,
        kind,
        fclause,
        incl_nulls_for_bins,
    }: ExtractDimGroupMeasArgs,
) -> (u64, i128, f64, bool, Option<(i64, i64)>, u64) {
    unsafe {
        if kind == SAGG_COUNT_STAR {
            return (0, 0, 0.0, false, None, 0);
        }
        let ua = use_att.max(0) as usize;
        let m = &*gm.add(ua);
        let flt = ((shape.float_meas.w[ua / 64] >> (ua & 63)) & 1) != 0;
        let (msum, msum_f) = if flt {
            (0i128, m.val.sum_f)
        } else {
            (crate::f2::scope::common::ci128_to_i128(m.val.sum), 0.0)
        };
        let mm = if !ge.is_null() {
            let e = &*ge.add(ua);
            Some((e.min, e.max))
        } else {
            None
        };
        let bc = if (1..=63).contains(&fclause) {
            sift_f2_scope_ext_bin_cnt(shape, gb, gm, use_att, cnt, fclause, incl_nulls_for_bins)
        } else {
            0
        };
        (m.nn, msum, msum_f, flt, mm, bc)
    }
}
#[inline]
pub(super) fn leaf_is_skipped(ec: &SiftScopeCubeAccC, attno: usize) -> bool {
    attno >= usize::from(ec.shape.nmeas) || ec.leaf.is_null() || {
        (unsafe { (*ec.leaf.add(attno)).zflags } & SIFT_SLA_SKIP) != 0
    }
}
fn map_dim_vals_hash(
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    ngroup_key_dims: usize,
    vals: &[Datum],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    hash_group_datums(ext, ngroup_key_dims, vals, nulls, 1, err)
}
struct FindMapDimBucketArgs<'a0, 'a1, 'a2, 'a3> {
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    ngroup_key_dims: usize,
    buckets: &'a0 mut Vec<MapDimBucket>,
    ht: &'a1 mut [u32],
    grp_idx: i32,
    vhash: u32,
    vals: &'a2 [Datum],
    nulls: &'a3 [bool],
    naggs: usize,
    create: bool,
    err: *mut SiftErrBuf,
}
fn find_map_dim_bucket(
    FindMapDimBucketArgs {
        ext,
        ngroup_key_dims,
        buckets,
        ht,
        grp_idx,
        vhash,
        vals,
        nulls,
        naggs,
        create,
        err,
    }: FindMapDimBucketArgs<'_, '_, '_, '_>,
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
struct CountDimDistinctArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    sp: *const sift_abi::handles::SiftAggSpec,
    info: &'a0 ScopeSpecInfo,
    aggs_desc: &'a1 [ScopeAggDesc],
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
    bucket: i32,
    grain: u32,
    dim_slot: &'a2 [i32; SIFT_SCOPE_DIMS_CAP],
    slot_grp: &'a3 [i32],
    buckets: &'a4 mut Vec<MapDimBucket>,
    ht: &'a5 mut [u32],
    inexact: &'a6 mut bool,
    err: *mut SiftErrBuf,
}
fn count_dim_distinct(
    CountDimDistinctArgs {
        sp,
        info,
        aggs_desc,
        sc,
        dx,
        ext,
        cube,
        bucket,
        grain,
        dim_slot,
        slot_grp,
        buckets,
        ht,
        inexact,
        err,
    }: CountDimDistinctArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let w_cur = pg_scope_ext_w_cur(ext);
        let Some(prep) = query_ent_month_dist(sp, sc, w_cur, grain, bucket, cube, &mut *err)?
        else {
            *inexact = true;
            return Ok(false);
        };
        if !prepare_gone_checked(sc, prep.span, inexact, &mut *err)? {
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
                let esd_ptr = sift_f2_scope_ent_dim_view(sp, ec);
                if esd_ptr.is_null() {
                    *inexact = true;
                    return Ok(());
                }
                let esd = &*esd_ptr;
                let enk = u32::from(esd.nk);
                let ersz = scope_rec_size(&ec.shape, enk);
                for i in 0..esd.ngroups {
                    if *inexact {
                        break;
                    }
                    let rv = scope_rec_view(
                        &ec.shape,
                        esd.groups.cast::<u8>().add(i as usize * ersz),
                        enk,
                    );
                    if rv.cnt == 0
                        || !match_and_resolve_dim_cell(MatchAndResolveDimCellArgs {
                            sp,
                            sc,
                            dx,
                            ext,
                            keys: rv.keys,
                            dim_slot,
                            resolve_out: true,
                            rvals: &mut rvals,
                            rnulls: &mut rnulls,
                            inexact,
                            err: &mut *err,
                        })?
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
                        if (*rv.gm.add(attno)).nn == 0 {
                            continue;
                        }
                        let Some(b_idx) = find_map_dim_bucket(FindMapDimBucketArgs {
                            ext,
                            ngroup_key_dims: ngkd,
                            buckets,
                            ht,
                            grp_idx: sg,
                            vhash,
                            vals: &rvals,
                            nulls: &rnulls,
                            naggs: aggs_desc.len(),
                            create: false,
                            err,
                        })?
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
                            bump_filtered_dist_agg(BumpFilteredDistAggArgs {
                                sp,
                                sc,
                                dx,
                                ext,
                                agg_idx: j,
                                fclause: ad.fclause,
                                keys: rv.keys,
                                dim_slot: dim_slot.as_ptr(),
                                seq,
                                acc: &mut b.aggs[j],
                                inexact,
                            });
                        }
                    }
                }
                Ok(())
            },
        )
    }
}
#[derive(Debug)]
pub struct SiftRsScopeMapDimEmitArgs {
    pub sp: *const sift_abi::handles::SiftAggSpec,
    pub sc: *mut HostScope,
    pub dx: *const c_void,
    pub ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub cube: *const SiftScopeCubeAccC,
    pub key: Datum,
    pub bucket: i32,
    pub grain: u32,
    pub emit_fn: *const c_void,
    pub arg: *mut sift_abi::PgCustomScanState,
    pub inexact: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_scope_map_dim_emit(
    SiftRsScopeMapDimEmitArgs {
        sp,
        sc,
        dx,
        ext,
        cube,
        key,
        bucket,
        grain,
        emit_fn,
        arg,
        inexact,
        err,
    }: SiftRsScopeMapDimEmitArgs,
) -> SiftStatus {
    unsafe {
        pg_scope_phase_visit_map_dim();
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        let c = &*cube;
        if info.nmap_active == 0 || c.row_count == 0 {
            return emit_empty_map(sp.cast(), key, emit_fn, arg, &mut *err);
        }
        let Some((sd_ptr, nk, dim_slot, has_dist)) = setup_dim_view(sp, ext, cube) else {
            *inexact = true;
            return SiftStatus::Ok;
        };
        let ngd = info.ngroup_dims.max(0) as usize;
        let ngkd = info.ngroup_key_dims.max(0) as usize;
        let naggs = info.naggs.max(0) as usize;
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        let budget = pg_scope_work_mem_half();
        let entry_sz = size_of::<MapDimBucket>()
            + ngd * (size_of::<Datum>() + size_of::<bool>())
            + naggs.max(1) * size_of::<ScopeAggAccC>()
            + 24;
        let mut ht_cap = 16usize;
        if (ht_cap / 2) * (entry_sz + 2 * size_of::<u32>()) > budget {
            *inexact = true;
            return SiftStatus::Ok;
        }
        let mut slot_grp = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
        let mut grp_rep = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
        sift_f2_scope_build_slot_groups(sp, slot_grp.as_mut_ptr(), grp_rep.as_mut_ptr());
        let aggs_desc = read_aggs_desc(sp, naggs);
        let mut buckets: Vec<MapDimBucket> = Vec::with_capacity(ht_cap / 2);
        let mut ht = vec![0u32; ht_cap];
        let mut rvals = vec![0usize; ngd];
        let mut rnulls = vec![false; ngd];
        let sd = &*sd_ptr;
        let rsz = scope_rec_size(&c.shape, nk);
        let mut inex = false;
        let cell_at =
            |idx: u32,
             rvals: &mut [Datum],
             rnulls: &mut [bool],
             inex: &mut bool|
             -> Result<Option<crate::f2::scope::common::ScopeRecView>, SiftStatus> {
                check_interrupts(err)?;
                let rv =
                    scope_rec_view(&c.shape, sd.groups.cast::<u8>().add(idx as usize * rsz), nk);
                if rv.cnt == 0 {
                    return Ok(None);
                }
                let ok = match_and_resolve_dim_cell(MatchAndResolveDimCellArgs {
                    sp,
                    sc,
                    dx,
                    ext,
                    keys: rv.keys,
                    dim_slot: &dim_slot,
                    resolve_out: true,
                    rvals,
                    rnulls,
                    inexact: inex,
                    err: &mut *err,
                })?;
                Ok(ok.then_some(rv))
            };
        for i in 0..sd.ngroups {
            let rv_opt =
                sift_pg_base::try_status!(value, cell_at(i, &mut rvals, &mut rnulls, &mut inex));
            if inex {
                *inexact = true;
                return SiftStatus::Ok;
            }
            let Some(rv) = rv_opt else {
                continue;
            };
            let vhash = sift_pg_base::try_status!(
                value,
                map_dim_vals_hash(ext, ngkd, &rvals, &rnulls, err)
            );
            for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
                let attno = i32::from(info.map_slots[s]);
                if (*rv.gm.add(attno as usize)).nn == 0 {
                    continue;
                }
                let b_idx = match find_map_dim_bucket(FindMapDimBucketArgs {
                    ext,
                    ngroup_key_dims: ngkd,
                    buckets: &mut buckets,
                    ht: &mut ht,
                    grp_idx: sg,
                    vhash,
                    vals: &rvals,
                    nulls: &rnulls,
                    naggs,
                    create: false,
                    err,
                }) {
                    Ok(Some(idx)) => idx,
                    Ok(None) => {
                        if buckets.len() == ht_cap / 2 {
                            if ht_cap
                                * (entry_sz + 2 * size_of::<u32>() + size_of::<MapDimBucket>() / 2)
                                > budget
                            {
                                *inexact = true;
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
                        match find_map_dim_bucket(FindMapDimBucketArgs {
                            ext,
                            ngroup_key_dims: ngkd,
                            buckets: &mut buckets,
                            ht: &mut ht,
                            grp_idx: sg,
                            vhash,
                            vals: &rvals,
                            nulls: &rnulls,
                            naggs,
                            create: true,
                            err,
                        }) {
                            Ok(Some(idx)) => idx,
                            Ok(None) => continue,
                            Err(st) => return st,
                        }
                    }
                    Err(st) => return st,
                };
                let b = &mut buckets[b_idx];
                sift_f2_scope_map_dim_acc(SiftF2ScopeMapDimAccArgs {
                    sp,
                    sc,
                    dx,
                    ext,
                    shape: c.shape,
                    keys: rv.keys,
                    dim_slot: dim_slot.as_ptr(),
                    cnt: rv.cnt,
                    gm: rv.gm,
                    ge: rv.ge,
                    gb: rv.gb,
                    attno,
                    aggs: b.aggs.as_mut_ptr(),
                    has_rows: &mut b.has_rows,
                    inexact: &mut inex,
                });
                if inex {
                    *inexact = true;
                    return SiftStatus::Ok;
                }
            }
        }
        if has_dist && !buckets.is_empty() {
            match count_dim_distinct(CountDimDistinctArgs {
                sp,
                info: &info,
                aggs_desc: &aggs_desc,
                sc,
                dx,
                ext,
                cube,
                bucket,
                grain,
                dim_slot: &dim_slot,
                slot_grp: &slot_grp,
                buckets: &mut buckets,
                ht: &mut ht,
                inexact: &mut inex,
                err,
            }) {
                Ok(true) => {}
                Ok(false) => {
                    *inexact = inex;
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        if buckets.is_empty() {
            return emit_empty_map(sp.cast(), key, emit_fn, arg, &mut *err);
        }
        for b in &buckets {
            if !b.has_rows {
                continue;
            }
            crate::try_status!(pg_scope_emit_map_dim_bucket(PgScopeEmitMapDimBucketArgs {
                sp_p: sp.cast(),
                ext_p: ext,
                shape: c.shape,
                key,
                bucket,
                grain,
                grp_rep: grp_rep[b.grp_idx as usize],
                ov: b.out_vals.as_ptr(),
                on: b.out_nulls.as_ptr(),
                aggs: b.aggs.as_ptr(),
                _emit_fn: emit_fn,
                arg,
                err: &mut *err
            }));
        }
        SiftStatus::Ok
    }
}
