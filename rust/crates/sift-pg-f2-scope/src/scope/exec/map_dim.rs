use crate::f2::scope::common::{
    Datum, SIFT_SCOPE_LAYOUT_MEAS, ScopeAggAccC, ScopeAggDesc, ScopeSpecInfo, SpecView,
    check_interrupts_rs, pg_scope_phase_visit_map_dim, read_spec_info, scope_rec_size,
    scope_rec_view,
};
use crate::f2::scope::exec::dimension_filter::{
    sift_f2_scope_ext_cell_matches, sift_f2_scope_ext_filter_matches, sift_rs_scope_resolve_dim_out,
};
use crate::f2::scope::exec::dimensions::sift_f2_scope_ext_bin_cnt;
use crate::f2::scope::exec::map_each::{
    DistMemberIds, EM_DIST_MAX_MEMBERS, EntMonthInfo, fetch_edge_cubes, open_ent_dist_reader,
    resolve_dist_member_ids, resolve_ent_month_dist_ids, scope_has_members_cubes,
    sift_f2_scope_build_slot_groups, sift_f2_scope_dim_setup, sift_f2_scope_ent_dim_view,
    sift_f2_scope_map_dim_acc,
};
pub(crate) use crate::f2::scope::exec::run::execution::*;
use crate::scope::exec::run::abi::{SIFT_SCOPE_MEMBERS_BATCH, ScopeViewBorrowed};
use crate::scope::exec::run::member_read::read_ent_cube_with_reader;
use crate::shared::{
    SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC,
    SiftScopeShapeC,
};
use core::ffi::c_void;
use core::mem::size_of;
use sift_abi::{HostScope, PgCustomScanState};
use sift_f2_agg::scope::exec_ext::{DistWindowPartsC, ScopeSpanC, dist_window_split};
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
) -> Result<u32, sift_host::SiftError> {
    let mut hash = 0u32;
    for i in 0..ngroup_key_dims {
        let h = if nulls[i] {
            0x9e37_79b9u32
        } else {
            unsafe { pg_scope_ext_group_hash(ext, i as i32, vals[i]) }?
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
) -> Result<bool, sift_host::SiftError> {
    for i in 0..ngroup_key_dims {
        if a_nulls[i] != b_nulls[i] {
            return Ok(false);
        }
        if !b_nulls[i] && !unsafe { pg_scope_ext_group_eq(ext, i as i32, a_vals[i], b_vals[i]) }? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) fn read_aggs_desc(
    sp: *const sift_abi::handles::SiftAggSpec,
    _naggs: usize,
) -> Vec<ScopeAggDesc> {
    // SAFETY: Caller guarantees `sp` is valid when non-null.
    unsafe { SpecView::from_opaque(sp) }
        .map(|v| v.agg_descs())
        .unwrap_or_default()
}
pub(super) fn setup_dim_view(
    sp: *const sift_abi::handles::SiftAggSpec,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
) -> Option<(*const SiftScopeDimC, u32, [i32; SIFT_SCOPE_DIMS_CAP], bool)> {
    unsafe { sift_f2_scope_dim_setup(sp, ext, cube) }
}
pub(super) unsafe fn resolve_array_dist_members(
    sc: *mut HostScope,
    sp_ref: &crate::shared::CScopeSpec,
    arg: *mut PgCustomScanState,
    max_members: u32,
) -> Result<Option<DistMemberIds>, sift_host::SiftError> {
    let (st, cm) = unsafe {
        (
            crate::scope::exec::run::pg::state_tail(arg),
            crate::scope::exec::run::pg::css_meta(arg),
        )
    };
    let Some(kl) = (unsafe {
        crate::scope::exec::run::core::scope_key_list(
            st.key.cast(),
            st.key_type,
            true,
            core::ptr::null_mut(),
            st.km,
            cm.ec,
            0,
        )
    })?
    else {
        return Ok(None);
    };
    let mut merged: Vec<i64> = Vec::new();
    for &k in &kl.keys {
        let Some(live) = (unsafe {
            crate::f2::scope::exec::map_each::fetch_scope_live_members(
                sc,
                sp_ref,
                k,
                st.km.cast(),
            )
        })?
        else {
            return Ok(None);
        };
        merged.extend_from_slice(&live);
        let u = sift_f2_agg::scope::exec::sort_dedup_i64(&mut merged);
        merged.truncate(u);
        if merged.len() > max_members as usize {
            return Ok(None);
        }
    }
    Ok(Some(DistMemberIds::Owned(merged)))
}
pub(super) struct EntMonthDistPrep {
    pub(super) mo_lo: i32,
    pub(super) mo_hi: i32,
    pub(super) span: ScopeSpanC,
    pub(super) ids: DistMemberIds,
    pub(super) dp: DistWindowPartsC,
    pub(super) has_live_changes: bool,
}
pub(super) fn query_ent_month_dist(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    w: *const ScopeMonthWindowC,
    grain: u32,
    bucket: i32,
    cube: *const SiftScopeCubeAccC,
    arg: *mut PgCustomScanState,
) -> Result<Option<EntMonthDistPrep>, sift_host::SiftError> {
    let mut em = EntMonthInfo::default();
    unsafe { pg_scope_ent_month_info(sc, &mut em) };
    if let Some((mo_lo, mo_hi, ids)) =
        unsafe { resolve_ent_month_dist_ids(sp, sc, w, grain, bucket, cube, arg) }?
    {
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
        let dp = DistWindowPartsC {
            has_whole: true,
            whole_lo: mo_lo,
            whole_hi: mo_hi,
            nedges: 0,
            edges: [ScopeSpanC::default(); 2],
        };
        return Ok(Some(EntMonthDistPrep {
            mo_lo,
            mo_hi,
            span,
            ids,
            dp,
            has_live_changes: em.has_live_changes,
        }));
    }
    let mut info = ScopeSpecInfo::default();
    unsafe { read_spec_info(sp.cast(), sc, &mut info) };
    let Some(mut dp) = dist_window_split(info.by_month, unsafe { w.as_ref() }, grain, bucket)
    else {
        return Ok(None);
    };
    if dp.nedges == 0 && !dp.has_whole {
        return Ok(Some(EntMonthDistPrep {
            mo_lo: SIFT_SCOPE_NO_MONTH,
            mo_hi: SIFT_SCOPE_NO_MONTH,
            span: ScopeSpanC::ALL,
            ids: DistMemberIds::Owned(Vec::new()),
            dp,
            has_live_changes: false,
        }));
    }
    if dp.nedges == 0 && dp.has_whole {
        if em.has_entity && em.has_em && !em.need_summary_excl {
            let cap = if em.has_live_changes {
                crate::f2::scope::common::DIST_FALLBACK_MAX_MEMBERS
            } else {
                EM_DIST_MAX_MEMBERS
            };
            let Some(ids) = (unsafe { resolve_dist_member_ids(sp, sc, cube, arg, cap) })? else {
                return Ok(None);
            };
            let span = if dp.whole_lo == SIFT_SCOPE_NO_MONTH {
                ScopeSpanC::ALL
            } else {
                ScopeSpanC {
                    all: false,
                    hi_open: false,
                    lo: sift_f2_cube::shape::scope_month_first(dp.whole_lo),
                    hi: sift_f2_cube::shape::scope_month_end(dp.whole_hi),
                }
            };
            return Ok(Some(EntMonthDistPrep {
                mo_lo: dp.whole_lo,
                mo_hi: dp.whole_hi,
                span,
                ids,
                dp,
                has_live_changes: em.has_live_changes,
            }));
        }
        if !em.has_entity
            || em.need_summary_excl
            || em.has_live_changes
            || !unsafe { scope_has_members_cubes(sc) }
            || dp.whole_lo <= SIFT_SCOPE_NO_MONTH
            || dp.whole_hi >= i32::MAX
        {
            return Ok(None);
        }
        dp.edges[0] = ScopeSpanC {
            all: false,
            hi_open: false,
            lo: sift_f2_cube::shape::scope_month_first(dp.whole_lo),
            hi: sift_f2_cube::shape::scope_month_end(dp.whole_hi),
        };
        dp.nedges = 1;
        dp.has_whole = false;
    } else if dp.has_whole && !em.has_em {
        if !em.has_entity
            || em.need_summary_excl
            || em.has_live_changes
            || !unsafe { scope_has_members_cubes(sc) }
            || dp.whole_lo <= SIFT_SCOPE_NO_MONTH
            || dp.whole_hi >= i32::MAX
        {
            return Ok(None);
        }
        let mut lo = sift_f2_cube::shape::scope_month_first(dp.whole_lo);
        let mut hi = sift_f2_cube::shape::scope_month_end(dp.whole_hi);
        for e in 0..(dp.nedges as usize) {
            lo = lo.min(dp.edges[e].lo);
            hi = hi.max(dp.edges[e].hi);
        }
        dp.edges[0] = ScopeSpanC {
            all: false,
            hi_open: false,
            lo,
            hi,
        };
        dp.nedges = 1;
        dp.has_whole = false;
    } else if !em.has_entity
        || em.need_summary_excl
        || em.has_live_changes
        || !unsafe { scope_has_members_cubes(sc) }
    {
        return Ok(None);
    }
    let Some(ids) =
        (unsafe { resolve_dist_member_ids(sp, sc, cube, arg, EM_DIST_MAX_MEMBERS) })?
    else {
        return Ok(None);
    };
    Ok(Some(EntMonthDistPrep {
        mo_lo: dp.whole_lo,
        mo_hi: dp.whole_hi,
        span: ScopeSpanC::ALL,
        ids,
        dp,
        has_live_changes: false,
    }))
}
pub(super) fn prepare_gone_checked(
    sc: *mut HostScope,
    span: ScopeSpanC,
    inexact: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    let mut gone_ok = false;
    unsafe { pg_scope_prepare_gone(sc, span, &mut gone_ok) }?;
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
    mut body: impl FnMut(usize, &SiftScopeCubeAccC, &mut bool) -> Result<(), sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let ids = prep.ids.as_slice();
        let meta_ptr = ScopeViewBorrowed::from_scope(sc).meta_ptr();
        let mut reader = open_ent_dist_reader(sc)?;
        let sp_ref = &*sp.cast::<crate::shared::CScopeSpec>();
        let c_ref = &*cube;
        let scratch_cx = crate::f2::scope::exec::run::pg::pg_mcxt_create(
            core::ptr::null_mut(),
            scratch_name.as_ptr(),
        )?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch_cx);
        let mut ret_err: Option<sift_host::SiftError> = None;
        if prep.dp.nedges == 0 {
            for (ei, &id) in ids.iter().enumerate() {
                if *inexact {
                    break;
                }
                if let Err(e) = check_interrupts_rs() {
                    ret_err = Some(e);
                    break;
                }
                crate::f2::scope::exec::run::pg::pg_mcxt_reset(scratch_cx);
                let mut ec = SiftScopeCubeAccC::default();
                if let Err(e) = read_ent_cube_with_reader(
                    &mut reader,
                    sc,
                    sp_ref,
                    id,
                    prep.mo_lo,
                    prep.mo_hi,
                    prep.span,
                    c_ref,
                    &mut ec,
                    inexact,
                ) {
                    ret_err = Some(e);
                    break;
                }
                if !*inexact
                    && ec.row_count > 0
                    && let Err(e) = body(ei, &ec, inexact)
                {
                    ret_err = Some(e);
                }
                crate::f2::scope::exec::run::pg::scube_free(&mut ec);
                if ret_err.is_some() {
                    break;
                }
            }
        } else {
            for (chunk_idx, batch) in ids.chunks(SIFT_SCOPE_MEMBERS_BATCH).enumerate() {
                if *inexact || ret_err.is_some() {
                    break;
                }
                if let Err(e) = check_interrupts_rs() {
                    ret_err = Some(e);
                    break;
                }
                crate::f2::scope::exec::run::pg::pg_mcxt_reset(scratch_cx);
                let from = chunk_idx * SIFT_SCOPE_MEMBERS_BATCH;
                let nb = batch.len();
                let mut accs = vec![SiftScopeCubeAccC::default(); nb];
                let mut have = [false; SIFT_SCOPE_MEMBERS_BATCH];
                let mut edge_cubes = vec![SiftScopeCubeAccC::default(); nb];
                let mut edge_has = [false; SIFT_SCOPE_MEMBERS_BATCH];
                if prep.dp.has_whole {
                    for (i, &id) in batch.iter().enumerate() {
                        match reader.read_cube(
                            sc,
                            id,
                            prep.dp.whole_lo,
                            prep.dp.whole_hi,
                            sp_ref.excl_col == 0,
                            None,
                            &raw mut accs[i],
                            inexact,
                        ) {
                            Ok(got) => have[i] = got,
                            Err(e) => {
                                ret_err = Some(e);
                                break;
                            }
                        }
                        if *inexact {
                            break;
                        }
                    }
                }
                for e in 0..(prep.dp.nedges as usize) {
                    if ret_err.is_some() {
                        break;
                    }
                    if let Err(err) = fetch_edge_cubes(
                        sc,
                        batch,
                        prep.dp.edges[e],
                        &mut edge_cubes[..nb],
                        &mut edge_has[..nb],
                    ) {
                        ret_err = Some(err);
                        break;
                    }
                    for i in 0..nb {
                        if !edge_has[i] {
                            continue;
                        }
                        if ret_err.is_none() {
                            if have[i] {
                                if let Err(err) = crate::f2::scope::exec::run::pg::scube_merge(
                                    &mut accs[i],
                                    &edge_cubes[i],
                                ) {
                                    ret_err = Some(err);
                                }
                                crate::f2::scope::exec::run::pg::scube_free(&mut edge_cubes[i]);
                            } else {
                                accs[i] = edge_cubes[i];
                                edge_cubes[i] = SiftScopeCubeAccC::default();
                                have[i] = true;
                                if !meta_ptr.is_null()
                                    && let Err(err) = crate::f2::cube::abi::sift_f2a_scope_meta_fit(
                                        meta_ptr,
                                        &mut accs[i],
                                    )
                                {
                                    ret_err = Some(err);
                                }
                            }
                        } else {
                            crate::f2::scope::exec::run::pg::scube_free(&mut edge_cubes[i]);
                        }
                    }
                }
                for i in 0..nb {
                    if ret_err.is_none() && !*inexact && have[i] && accs[i].row_count > 0 {
                        if let Err(e) = body(from + i, &accs[i], inexact) {
                            ret_err = Some(e);
                        }
                    }
                    if have[i] {
                        crate::f2::scope::exec::run::pg::scube_free(&mut accs[i]);
                    }
                }
            }
        }
        drop(_mcxt);
        crate::f2::scope::exec::run::pg::pg_mcxt_delete(scratch_cx);
        if let Some(e) = ret_err {
            return Err(e);
        }
        Ok(!*inexact)
    }
}
pub(super) fn match_and_resolve_dim_cell(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    keys: *const i64,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    resolve_out: bool,
    rvals: &mut [Datum],
    rnulls: &mut [bool],
    inexact: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let matched = sift_f2_scope_ext_cell_matches(sp, sc, dx, keys, dim_slot.as_ptr(), inexact);
        if *inexact || !matched {
            return Ok(false);
        }
        if !resolve_out {
            return Ok(true);
        }
        let ok = sift_rs_scope_resolve_dim_out(
            sp,
            sc,
            ext,
            keys,
            dim_slot.as_ptr(),
            rvals.as_mut_ptr(),
            rnulls.as_mut_ptr(),
            inexact,
        )?;
        Ok(!*inexact && ok)
    }
}
pub(super) fn bump_filtered_dist_agg(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *const HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    agg_idx: usize,
    fclause: i32,
    keys: *const i64,
    dim_slot: *const i32,
    seq: i32,
    acc: &mut ScopeAggAccC,
    inexact: &mut bool,
) {
    if fclause != 0 && (fclause & SCOPE_FCLAUSE_DIST_NOTNULL) == 0 {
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
) -> Result<u32, sift_host::SiftError> {
    hash_group_datums(ext, ngroup_key_dims, vals, nulls, 1)
}
fn find_map_dim_bucket(
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    ngroup_key_dims: usize,
    buckets: &mut Vec<MapDimBucket>,
    ht: &mut [u32],
    grp_idx: i32,
    vhash: u32,
    vals: &[Datum],
    nulls: &[bool],
    naggs: usize,
    create: bool,
) -> Result<Option<usize>, sift_host::SiftError> {
    let hash = (fmix64(grp_idx as u64) as u32) ^ vhash;
    let mask = (ht.len() - 1) as u32;
    let mut h = hash & mask;
    while ht[h as usize] != 0 {
        let idx = (ht[h as usize] - 1) as usize;
        let b = &buckets[idx];
        if b.grp_idx == grp_idx
            && group_datums_eq(ext, ngroup_key_dims, &b.out_vals, &b.out_nulls, vals, nulls)?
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
fn count_dim_distinct(
    sp: *const sift_abi::handles::SiftAggSpec,
    info: &ScopeSpecInfo,
    aggs_desc: &[ScopeAggDesc],
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
    bucket: i32,
    grain: u32,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    slot_grp: &[i32],
    buckets: &mut Vec<MapDimBucket>,
    ht: &mut [u32],
    arg: *mut PgCustomScanState,
    inexact: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let w_cur = pg_scope_ext_w_cur(ext);
        let Some(prep) = query_ent_month_dist(sp, sc, w_cur, grain, bucket, cube, arg)? else {
            *inexact = true;
            return Ok(false);
        };
        if prep.has_live_changes && !prepare_gone_checked(sc, prep.span, inexact)? {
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
                        )?
                    {
                        continue;
                    }
                    let vhash = map_dim_vals_hash(ext, ngkd, &rvals, &rnulls)?;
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
}
pub unsafe fn sift_rs_scope_map_dim_emit(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
    key: Datum,
    bucket: i32,
    grain: u32,
    emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
    inexact: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg_scope_phase_visit_map_dim();
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        let c = &*cube;
        if info.nmap_active == 0 || c.row_count == 0 {
            return emit_empty_map(sp.cast(), key, emit_fn, arg);
        }
        let Some((sd_ptr, nk, dim_slot, has_dist)) = setup_dim_view(sp, ext, cube) else {
            *inexact = true;
            return Ok(());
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
            return Ok(());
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
        let cell_at = |idx: u32,
                       rvals: &mut [Datum],
                       rnulls: &mut [bool],
                       inex: &mut bool|
         -> Result<
            Option<crate::f2::scope::common::ScopeRecView>,
            sift_host::SiftError,
        > {
            check_interrupts_rs()?;
            let rv = scope_rec_view(&c.shape, sd.groups.cast::<u8>().add(idx as usize * rsz), nk);
            if rv.cnt == 0 {
                return Ok(None);
            }
            let ok = match_and_resolve_dim_cell(
                sp, sc, dx, ext, rv.keys, &dim_slot, true, rvals, rnulls, inex,
            )?;
            Ok(ok.then_some(rv))
        };
        for i in 0..sd.ngroups {
            let rv_opt = cell_at(i, &mut rvals, &mut rnulls, &mut inex)?;
            if inex {
                *inexact = true;
                return Ok(());
            }
            let Some(rv) = rv_opt else {
                continue;
            };
            let vhash = map_dim_vals_hash(ext, ngkd, &rvals, &rnulls)?;
            for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
                let attno = i32::from(info.map_slots[s]);
                if (*rv.gm.add(attno as usize)).nn == 0 {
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
                )? {
                    Some(idx) => idx,
                    None => {
                        if buckets.len() == ht_cap / 2 {
                            if ht_cap
                                * (entry_sz + 2 * size_of::<u32>() + size_of::<MapDimBucket>() / 2)
                                > budget
                            {
                                *inexact = true;
                                return Ok(());
                            }
                            ht_cap *= 2;
                            ht = vec![0u32; ht_cap];
                            let mask = (ht_cap - 1) as u32;
                            for (k, item) in buckets.iter().enumerate() {
                                let ivh =
                                    map_dim_vals_hash(ext, ngkd, &item.out_vals, &item.out_nulls)?;
                                let mut h = ((fmix64(item.grp_idx as u64) as u32) ^ ivh) & mask;
                                while ht[h as usize] != 0 {
                                    h = (h + 1) & mask;
                                }
                                ht[h as usize] = (k + 1) as u32;
                            }
                        }
                        let Some(idx) = find_map_dim_bucket(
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
                        )?
                        else {
                            continue;
                        };
                        idx
                    }
                };
                let b = &mut buckets[b_idx];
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
                if inex {
                    *inexact = true;
                    return Ok(());
                }
            }
        }
        if has_dist
            && !buckets.is_empty()
            && !count_dim_distinct(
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
                arg,
                &mut inex,
            )?
        {
            *inexact = inex;
            return Ok(());
        }
        if buckets.is_empty() {
            return emit_empty_map(sp.cast(), key, emit_fn, arg);
        }
        for b in &buckets {
            if !b.has_rows {
                continue;
            }
            pg_scope_emit_map_dim_bucket(
                sp.cast(),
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
            )?;
        }
        Ok(())
    }
}
