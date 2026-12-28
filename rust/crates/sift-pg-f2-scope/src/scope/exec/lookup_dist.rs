use crate::f2::scope::common::{
    Datum, ScopeAggAccC, ScopeAggDesc, ScopeSpecInfo, leaf_to_merge_view, scope_rec_size,
    scope_rec_view,
};
use crate::f2::scope::exec::lookup_prep::{
    LookupAccum, LookupBucket, LookupJoinSpec, LookupState, SCOPE_LOOKUP_MAX_KEYS,
    pg_lookup_dict_text, pg_lookup_group_eq, pg_lookup_group_hash, pg_scope_ext_lookup_ptr,
    pg_scope_ext_w_cur, table_tuple_eq, table_tuple_hash,
};
use crate::f2::scope::exec::map_each::sift_f2_scope_ent_dim_view;
use crate::shared::{SiftScopeCubeAccC, SiftScopeGroupMC};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostScope, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::{
    SAGG_COUNT_DISTINCT, SCOPE_FCLAUSE_DIST_NOTNULL, SCOPE_LKEY_DIM_INT, SCOPE_LKEY_MAP_KEY,
    SCOPE_LKEY_MEMBER, SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL,
    ScopeAggAccState, ScopeAggregate, ScopeLeafMergeView, fmix64, mix_hash_component,
};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
struct ProbeLookupTableArgs<'a0, 'a1, 'a2> {
    ls: &'a0 LookupState,
    k: usize,
    lk: &'a1 LookupJoinSpec,
    sc: *const HostScope,
    dim_keys: *const i64,
    dim_slot: *const i32,
    member_id: i64,
    map_key: Datum,
    inexact: &'a2 mut bool,
    err: *mut SiftErrBuf,
}
fn probe_lookup_table(
    ProbeLookupTableArgs {
        ls,
        k,
        lk,
        sc,
        dim_keys,
        dim_slot,
        member_id,
        map_key,
        inexact,
        err,
    }: ProbeLookupTableArgs<'_, '_, '_>,
) -> Result<Option<usize>, SiftStatus> {
    unsafe {
        let tbl = &ls.tables[k];
        let mut ik = [0i64; SCOPE_LOOKUP_MAX_KEYS];
        let mut tk = [0usize; SCOPE_LOOKUP_MAX_KEYS];
        for j in 0..tbl.nkeys {
            let kind = lk.key_kind[j];
            if kind == SCOPE_LKEY_MAP_KEY {
                tk[j] = map_key;
            } else if kind == SCOPE_LKEY_MEMBER {
                ik[j] = member_id;
            } else {
                let slot = (*dim_slot.add(lk.key_dim[j] as usize)) as usize;
                let dv = *dim_keys.add(slot);
                if kind == SCOPE_LKEY_DIM_INT {
                    if dv == SIFT_SCOPE_DIM_NULL {
                        return Ok(None);
                    }
                    ik[j] = dv;
                } else {
                    if dv == SIFT_SCOPE_DIM_DICT_NULL {
                        return Ok(None);
                    }
                    if dv == SIFT_SCOPE_DIM_DICT_UNSEEN {
                        *inexact = true;
                        return Ok(None);
                    }
                    let (mut td, mut found) = (0usize, false);
                    crate::check_status(pg_lookup_dict_text(
                        sc, dv as u32, &mut td, &mut found, err,
                    ))?;
                    if !found {
                        return Ok(None);
                    }
                    tk[j] = td;
                }
            }
        }
        let mask = tbl.cap - 1;
        let mut h = (table_tuple_hash(ls.pg_ctx, tbl, &ik, &tk, err)? as usize) & mask;
        while tbl.used[h] != 0 {
            if table_tuple_eq(ls.pg_ctx, tbl, h, &ik, &tk, err)? {
                return Ok(Some(h));
            }
            h = (h + 1) & mask;
        }
        Ok(None)
    }
}
pub(crate) struct ResolveAllLookupsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) ls: &'a0 LookupState,
    pub(crate) lookup_specs: &'a1 [LookupJoinSpec],
    pub(crate) sc: *const HostScope,
    pub(crate) dim_keys: *const i64,
    pub(crate) dim_slot: *const i32,
    pub(crate) member_id: i64,
    pub(crate) map_slot: i32,
    pub(crate) lvals: &'a2 mut [Datum],
    pub(crate) lnulls: &'a3 mut [bool],
    pub(crate) inexact: &'a4 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) fn resolve_all_lookups(
    ResolveAllLookupsArgs {
        ls,
        lookup_specs,
        sc,
        dim_keys,
        dim_slot,
        member_id,
        map_slot,
        lvals,
        lnulls,
        inexact,
        err,
    }: ResolveAllLookupsArgs<'_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    if lookup_specs.len() > 16 {
        *inexact = true;
        return Ok(false);
    }
    let map_key = if map_slot >= 0 {
        ls.map_key_datums[map_slot as usize]
    } else {
        0
    };
    let mut slots = [None::<usize>; 16];
    for (k, lk) in lookup_specs.iter().enumerate() {
        let hit = probe_lookup_table(ProbeLookupTableArgs {
            ls,
            k,
            lk,
            sc,
            dim_keys,
            dim_slot,
            member_id,
            map_key,
            inexact,
            err,
        })?;
        if *inexact || (hit.is_none() && !lk.left) {
            return Ok(false);
        }
        slots[k] = hit;
    }
    for (s, lg) in ls.group_specs.iter().enumerate() {
        let k = lg.lookup as usize;
        if let Some(slot) = slots[k] {
            let idx = slot * ls.tables[k].nout + (lg.attr as usize);
            lvals[s] = ls.tables[k].vals[idx];
            lnulls[s] = ls.tables[k].nulls[idx];
        } else if lg.has_map_key && map_slot >= 0 && !ls.map_null_vals[s].is_empty() {
            lvals[s] = ls.map_null_vals[s][map_slot as usize];
            lnulls[s] = ls.map_null_nulls[s][map_slot as usize];
        } else {
            lvals[s] = ls.group_null_val[s];
            lnulls[s] = ls.group_null_isnull[s];
        }
    }
    Ok(true)
}
struct LookupBucketHashArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    info: &'a0 ScopeSpecInfo,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    ls: &'a1 LookupState,
    map_grp: i32,
    bucket: i32,
    member_id: i64,
    dvals: &'a2 [Datum],
    dnulls: &'a3 [bool],
    lvals: &'a4 [Datum],
    lnulls: &'a5 [bool],
    err: *mut SiftErrBuf,
}
fn lookup_bucket_hash(
    LookupBucketHashArgs {
        info,
        ext,
        ls,
        map_grp,
        bucket,
        member_id,
        dvals,
        dnulls,
        lvals,
        lnulls,
        err,
    }: LookupBucketHashArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<u32, SiftStatus> {
    let mut hash = fmix64(map_grp as u64) as u32;
    if info.by_month {
        hash ^= fmix64((bucket as u32 as u64).wrapping_add(0x9e37_79b9_7f4a_7c15)) as u32;
    }
    if info.by_member {
        hash ^= fmix64((member_id as u64).wrapping_add(0xbf58_476d_1ce4_e5b9)) as u32;
    }
    hash ^= crate::f2::scope::exec::map_dim::hash_group_datums(
        ext,
        info.ngroup_key_dims.max(0) as usize,
        dvals,
        dnulls,
        1,
        err,
    )?;
    for (i, lg) in ls.group_specs.iter().enumerate() {
        if !lg.is_key {
            continue;
        }
        let h = if lnulls[i] {
            0x517c_c1b7u32
        } else {
            let mut hv = 0u32;
            crate::check_status(unsafe {
                pg_lookup_group_hash(ls.pg_ctx.cast(), i as i32, lvals[i], &mut hv, err)
            })?;
            hv
        };
        hash = mix_hash_component(
            hash,
            h,
            ((i + 17) as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9),
        );
    }
    Ok(hash)
}
pub(crate) struct FindOrAddBucketArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub(crate) info: &'a0 ScopeSpecInfo,
    pub(crate) ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub(crate) ls: &'a1 LookupState,
    pub(crate) acc: &'a2 mut LookupAccum,
    pub(crate) map_grp: i32,
    pub(crate) bucket: i32,
    pub(crate) member_id: i64,
    pub(crate) dvals: &'a3 [Datum],
    pub(crate) dnulls: &'a4 [bool],
    pub(crate) lvals: &'a5 [Datum],
    pub(crate) lnulls: &'a6 [bool],
    pub(crate) create: bool,
    pub(crate) inexact: &'a7 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) fn find_or_add_bucket(
    FindOrAddBucketArgs {
        info,
        ext,
        ls,
        acc,
        map_grp,
        bucket,
        member_id,
        dvals,
        dnulls,
        lvals,
        lnulls,
        create,
        inexact,
        err,
    }: FindOrAddBucketArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<Option<usize>, SiftStatus> {
    let hash = lookup_bucket_hash(LookupBucketHashArgs {
        info,
        ext,
        ls,
        map_grp,
        bucket,
        member_id,
        dvals,
        dnulls,
        lvals,
        lnulls,
        err,
    })?;
    let mut mask = acc.ht_cap - 1;
    let mut h = (hash as usize) & mask;
    while acc.ht[h] != 0 {
        let idx = (acc.ht[h] - 1) as usize;
        let b = &acc.buckets[idx];
        let mut same = b.map_grp == map_grp
            && (!info.by_month || b.bucket == bucket)
            && (!info.by_member || b.member_id == member_id);
        if same {
            same = crate::f2::scope::exec::map_dim::group_datums_eq(
                ext,
                info.ngroup_key_dims.max(0) as usize,
                &b.dvals,
                &b.dnulls,
                dvals,
                dnulls,
                err,
            )?;
        }
        if same {
            for (i, lg) in ls.group_specs.iter().enumerate() {
                if !lg.is_key {
                    continue;
                }
                if b.lnulls[i] != lnulls[i] {
                    same = false;
                    break;
                }
                if !lnulls[i] {
                    let mut eq = false;
                    crate::check_status(unsafe {
                        pg_lookup_group_eq(
                            ls.pg_ctx.cast(),
                            i as i32,
                            b.lvals[i],
                            lvals[i],
                            &mut eq,
                            err,
                        )
                    })?;
                    if !eq {
                        same = false;
                        break;
                    }
                }
            }
        }
        if same {
            return Ok(Some(idx));
        }
        h = (h + 1) & mask;
    }
    if !create {
        return Ok(None);
    }
    if acc.buckets.len() == acc.ht_cap / 2 {
        if acc.ht_cap * (acc.entry_sz + 2 * size_of::<u32>() + size_of::<LookupBucket>() / 2)
            > acc.budget
        {
            *inexact = true;
            return Ok(None);
        }
        acc.ht_cap *= 2;
        acc.ht = vec![0u32; acc.ht_cap];
        mask = acc.ht_cap - 1;
        for (k, item) in acc.buckets.iter().enumerate() {
            let ih = lookup_bucket_hash(LookupBucketHashArgs {
                info,
                ext,
                ls,
                map_grp: item.map_grp,
                bucket: item.bucket,
                member_id: item.member_id,
                dvals: &item.dvals,
                dnulls: &item.dnulls,
                lvals: &item.lvals,
                lnulls: &item.lnulls,
                err,
            })?;
            let mut nh = (ih as usize) & mask;
            while acc.ht[nh] != 0 {
                nh = (nh + 1) & mask;
            }
            acc.ht[nh] = (k + 1) as u32;
        }
        h = (hash as usize) & mask;
        while acc.ht[h] != 0 {
            h = (h + 1) & mask;
        }
    }
    let idx = acc.buckets.len();
    acc.buckets.push(LookupBucket {
        map_grp,
        bucket,
        member_id,
        dvals: dvals.to_vec(),
        dnulls: dnulls.to_vec(),
        lvals: lvals.to_vec(),
        lnulls: lnulls.to_vec(),
        has_rows: false,
        map_gen: 0,
        aggs: vec![ScopeAggAccC::default(); acc.aggs_desc.len().max(1)],
    });
    acc.ht[h] = (idx + 1) as u32;
    Ok(Some(idx))
}
pub(crate) fn lookup_dim_slots_ok(
    specs: &[LookupJoinSpec],
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
) -> bool {
    for lk in specs {
        for j in 0..(lk.nkeys.max(0) as usize) {
            let k = lk.key_kind[j];
            if k != SCOPE_LKEY_MAP_KEY && k != SCOPE_LKEY_MEMBER {
                let d = lk.key_dim[j];
                if d < 0 || (d as usize) >= SIFT_SCOPE_DIMS_CAP || dim_slot[d as usize] < 0 {
                    return false;
                }
            }
        }
    }
    true
}
pub(crate) fn accumulate_cube_slot(
    info: &ScopeSpecInfo,
    aggs_desc: &[ScopeAggDesc],
    cube: &SiftScopeCubeAccC,
    attno: i32,
    member_seq: i32,
    b: &mut LookupBucket,
    inexact: &mut bool,
) {
    unsafe {
        b.has_rows = true;
        let slot_nnull = if info.map_each && attno >= 0 && !cube.leaf.is_null() {
            (*cube.leaf.add(attno as usize)).nnull
        } else {
            0
        };
        for (j, a) in aggs_desc.iter().enumerate() {
            let use_att = if a.is_map { attno } else { a.attno };
            let no_leaf =
                (a.kind == 0 || (a.kind == SAGG_COUNT_DISTINCT && a.fclause == 0)) && !a.is_map;
            let leaf = if no_leaf || cube.leaf.is_null() {
                ScopeLeafMergeView::default()
            } else {
                leaf_to_merge_view(&*cube.leaf.add(use_att.max(0) as usize))
            };
            let agg = ScopeAggregate {
                kind: a.kind,
                fclause: a.fclause,
                is_map: a.is_map,
                map_each: info.map_each,
            };
            let mut st: ScopeAggAccState = b.aggs[j].to_state();
            if !st.accumulate_leaf_exact(&agg, &leaf, cube.row_count, slot_nnull, member_seq) {
                *inexact = true;
                return;
            }
            b.aggs[j] = ScopeAggAccC::from_state(st);
        }
    }
}
pub(crate) struct AccumulateDimMemberDistArgs<'a0, 'a1, 'a2> {
    pub(crate) sp: *const c_void,
    pub(crate) aggs_desc: &'a0 [ScopeAggDesc],
    pub(crate) sc: *const HostScope,
    pub(crate) dx: *const c_void,
    pub(crate) ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub(crate) keys: *const i64,
    pub(crate) dim_slot: *const i32,
    pub(crate) gm: *const SiftScopeGroupMC,
    pub(crate) attno: i32,
    pub(crate) member_seq: i32,
    pub(crate) b: &'a1 mut LookupBucket,
    pub(crate) inexact: &'a2 mut bool,
}
pub(crate) fn accumulate_dim_member_dist(
    AccumulateDimMemberDistArgs {
        sp,
        aggs_desc,
        sc,
        dx,
        ext,
        keys,
        dim_slot,
        gm,
        attno,
        member_seq,
        b,
        inexact,
    }: AccumulateDimMemberDistArgs<'_, '_, '_>,
) {
    unsafe {
        for (j, a) in aggs_desc.iter().enumerate() {
            if *inexact {
                break;
            }
            if a.kind != SAGG_COUNT_DISTINCT {
                continue;
            }
            if !a.is_map && a.fclause == SCOPE_FCLAUSE_DIST_NOTNULL {
                if (*gm.add(a.attno.max(0) as usize)).nn == 0 {
                    continue;
                }
            }
            if a.is_map {
                if (*gm.add(attno.max(0) as usize)).nn == 0 {
                    continue;
                }
            }
            crate::f2::scope::exec::map_dim::bump_filtered_dist_agg(
                crate::f2::scope::exec::map_dim::BumpFilteredDistAggArgs {
                    sp,
                    sc,
                    dx,
                    ext,
                    agg_idx: j,
                    fclause: a.fclause,
                    keys,
                    dim_slot,
                    seq: member_seq,
                    acc: &mut b.aggs[j],
                    inexact,
                },
            );
        }
    }
}
pub(crate) struct CountDistinctArgs<'a0, 'a1> {
    pub(crate) sp: *const c_void,
    pub(crate) info: &'a0 ScopeSpecInfo,
    pub(crate) sc: *mut HostScope,
    pub(crate) dx: *const c_void,
    pub(crate) ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    pub(crate) cube: *const SiftScopeCubeAccC,
    pub(crate) bucket: i32,
    pub(crate) grain: u32,
    pub(crate) inexact: &'a1 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
impl LookupAccum {
    pub(crate) fn count_distinct(
        &mut self,
        CountDistinctArgs {
            sp,
            info,
            sc,
            dx,
            ext,
            cube,
            bucket,
            grain,
            inexact,
            err,
        }: CountDistinctArgs<'_, '_>,
    ) -> Result<bool, SiftStatus> {
        unsafe {
            let ls = &*pg_scope_ext_lookup_ptr(ext).cast::<LookupState>();
            let w_cur = pg_scope_ext_w_cur(ext);
            let Some(prep) = crate::f2::scope::exec::map_dim::query_ent_month_dist(
                sp, sc, w_cur, grain, bucket, cube, &mut *err,
            )?
            else {
                *inexact = true;
                return Ok(false);
            };
            let mut dim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
            if info.has_dim_usage {
                let Some((_, _, slots, _)) =
                    crate::f2::scope::exec::map_dim::setup_dim_view(sp, ext, cube)
                else {
                    *inexact = true;
                    return Ok(false);
                };
                dim_slot = slots;
                if !lookup_dim_slots_ok(&self.lookup_specs, &dim_slot) {
                    *inexact = true;
                    return Ok(false);
                }
            }
            if !crate::f2::scope::exec::map_dim::prepare_gone_checked(
                sc, prep.span, inexact, &mut *err,
            )? {
                return Ok(false);
            }
            let mut rvals = vec![0usize; info.ngroup_dims.max(0) as usize];
            let mut rnulls = vec![false; info.ngroup_dims.max(0) as usize];
            let mut lvals = vec![0usize; info.nlookup_groups.max(0) as usize];
            let mut lnulls = vec![false; info.nlookup_groups.max(0) as usize];
            let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
            crate::f2::scope::exec::map_dim::for_each_ent_month_cube(
                sc,
                sp,
                &prep,
                cube,
                c"sift lookup distinct entity",
                inexact,
                err,
                |ei, ec, inexact| {
                    let seq = (ei + 1) as i32;
                    if info.has_dim_usage {
                        let esd_ptr = sift_f2_scope_ent_dim_view(sp, ec);
                        if esd_ptr.is_null() {
                            *inexact = true;
                            return Ok(());
                        }
                        let esd = &*esd_ptr;
                        let enk = u32::from(esd.nk);
                        let ersz = scope_rec_size(&ec.shape, enk);
                        let ns = if info.map_each { nmap } else { 1 };
                        for i in 0..esd.ngroups {
                            if *inexact {
                                break;
                            }
                            let rec_ptr = esd.groups.cast::<u8>().add(i as usize * ersz);
                            let rv = scope_rec_view(&ec.shape, rec_ptr, enk);
                            if rv.cnt == 0
                                || !crate::f2::scope::exec::map_dim::match_and_resolve_dim_cell(
                                    crate::f2::scope::exec::map_dim::MatchAndResolveDimCellArgs {
                                        sp,
                                        sc,
                                        dx,
                                        ext,
                                        keys: rv.keys,
                                        dim_slot: &dim_slot,
                                        resolve_out: info.ngroup_dims > 0,
                                        rvals: &mut rvals,
                                        rnulls: &mut rnulls,
                                        inexact,
                                        err: &mut *err,
                                    },
                                )?
                            {
                                continue;
                            }
                            for s in 0..ns {
                                if *inexact {
                                    break;
                                }
                                let ms = if info.map_each { s as i32 } else { -1 };
                                let attno = if info.map_each {
                                    i32::from(info.map_slots[s])
                                } else {
                                    0
                                };
                                if info.map_each {
                                    if crate::f2::scope::exec::map_dim::leaf_is_skipped(
                                        ec,
                                        attno as usize,
                                    ) {
                                        *inexact = true;
                                        break;
                                    }
                                    if (*rv.gm.add(attno as usize)).nn == 0 {
                                        continue;
                                    }
                                }
                                if !resolve_all_lookups(ResolveAllLookupsArgs {
                                    ls,
                                    lookup_specs: &self.lookup_specs,
                                    sc,
                                    dim_keys: rv.keys,
                                    dim_slot: dim_slot.as_ptr(),
                                    member_id: 0,
                                    map_slot: ms,
                                    lvals: &mut lvals,
                                    lnulls: &mut lnulls,
                                    inexact,
                                    err,
                                })? {
                                    continue;
                                }
                                let mgrp = if ms >= 0 {
                                    self.slot_grp[ms as usize]
                                } else {
                                    0
                                };
                                if let Some(b_idx) = find_or_add_bucket(FindOrAddBucketArgs {
                                    info,
                                    ext,
                                    ls,
                                    acc: self,
                                    map_grp: mgrp,
                                    bucket,
                                    member_id: 0,
                                    dvals: &rvals,
                                    dnulls: &rnulls,
                                    lvals: &lvals,
                                    lnulls: &lnulls,
                                    create: false,
                                    inexact,
                                    err,
                                })? {
                                    accumulate_dim_member_dist(AccumulateDimMemberDistArgs {
                                        sp,
                                        aggs_desc: &self.aggs_desc,
                                        sc,
                                        dx,
                                        ext,
                                        keys: rv.keys,
                                        dim_slot: dim_slot.as_ptr(),
                                        gm: rv.gm,
                                        attno,
                                        member_seq: seq,
                                        b: &mut self.buckets[b_idx],
                                        inexact,
                                    });
                                }
                            }
                        }
                    } else if info.map_each {
                        for s in 0..nmap {
                            if *inexact {
                                break;
                            }
                            let attno = usize::from(info.map_slots[s]);
                            if crate::f2::scope::exec::map_dim::leaf_is_skipped(ec, attno) {
                                *inexact = true;
                                break;
                            }
                            if ec.row_count <= (*ec.leaf.add(attno)).nnull {
                                continue;
                            }
                            if !resolve_all_lookups(ResolveAllLookupsArgs {
                                ls,
                                lookup_specs: &self.lookup_specs,
                                sc,
                                dim_keys: ptr::null(),
                                dim_slot: ptr::null(),
                                member_id: 0,
                                map_slot: s as i32,
                                lvals: &mut lvals,
                                lnulls: &mut lnulls,
                                inexact,
                                err,
                            })? {
                                continue;
                            }
                            let map_grp = self.slot_grp[s];
                            if let Some(b_idx) = find_or_add_bucket(FindOrAddBucketArgs {
                                info,
                                ext,
                                ls,
                                acc: self,
                                map_grp,
                                bucket,
                                member_id: 0,
                                dvals: &rvals,
                                dnulls: &rnulls,
                                lvals: &lvals,
                                lnulls: &lnulls,
                                create: false,
                                inexact,
                                err,
                            })? {
                                let b = &mut self.buckets[b_idx];
                                for (j, ad) in self.aggs_desc.iter().enumerate() {
                                    if ad.kind == SAGG_COUNT_DISTINCT && b.aggs[j].last_eid != seq {
                                        b.aggs[j].last_eid = seq;
                                        b.aggs[j].cnt = b.aggs[j].cnt.wrapping_add(1);
                                    }
                                }
                            }
                        }
                    }
                    Ok(())
                },
            )
        }
    }
}
