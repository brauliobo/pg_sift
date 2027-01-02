use crate::f2::scope::common::{
    Datum, SIFT_SCOPE_LAYOUT_MEAS, ScopeAggAccC, ScopeAggDesc, ScopeSpecInfo, leaf_to_merge_view,
};
use crate::f2::scope::exec::lookup_prep::{
    LookupAccum, LookupBucket, LookupJoinSpec, LookupState, SCOPE_LOOKUP_MAX_KEYS, pg_lookup_dict_text,
    pg_scope_ext_lookup_ptr, pg_scope_ext_w_cur, table_tuple_eq, table_tuple_hash,
};
use crate::f2::scope::exec::map_each::{
    EM_DIST_MAX_MEMBERS, cube_leaf_at, mm_or, resolve_dist_member_ids, run_em_presence_dist,
};
use crate::f2::scope::exec::run::execution::pg_scope_ent_month_info;
use crate::scope::exec::run::abi::CSiftScopeDimExec;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeGroupMC};
use core::mem::size_of;
use sift_abi::PgCustomScanState;
use sift_abi::pg::BOOLOID;
use sift_f2_agg::scope::exec_ext::{map_dim_dist_days, map_dim_dist_months};
use sift_f2_agg::scope::merge_lookup::{
    LOOKUP_FILTER_COLL_TAG, SAGG_COUNT_DISTINCT, SCOPE_FCLAUSE_DIST_NOTNULL, SCOPE_LKEY_DIM_INT, SCOPE_LKEY_MAP_KEY,
    SCOPE_LKEY_MEMBER, SIFT_SCOPE_DIM_DICT_NULL, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL, ScopeAggAccState,
    ScopeAggregate, ScopeLeafMergeView, fmix64, mix_hash_component,
};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;
use sift_host::SiftError;
fn extract_lookup_keys(
    tbl: &crate::f2::scope::exec::lookup_prep::LookupTable,
    lk: &LookupJoinSpec,
    sc: &ScopeHandle,
    dim_keys: &[i64],
    dim_slot: &[i32],
    member_id: i64,
    map_key: Datum,
    inexact: &mut bool,
) -> Result<Option<([i64; SCOPE_LOOKUP_MAX_KEYS], [usize; SCOPE_LOOKUP_MAX_KEYS])>, SiftError> {
    let mut ik = [0i64; SCOPE_LOOKUP_MAX_KEYS];
    let mut tk = [0usize; SCOPE_LOOKUP_MAX_KEYS];
    for j in 0..tbl.nkeys {
        let kind = lk.key_kind[j];
        if kind == SCOPE_LKEY_MAP_KEY {
            tk[j] = map_key;
        } else if kind == SCOPE_LKEY_MEMBER {
            ik[j] = member_id;
        } else {
            let slot = dim_slot[lk.key_dim[j] as usize] as usize;
            let dv = dim_keys[slot];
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
                let Some(td) = pg_lookup_dict_text(sc, dv as u32)? else {
                    return Ok(None);
                };
                tk[j] = td;
            }
        }
    }
    Ok(Some((ik, tk)))
}
struct LookupProbe<'a> {
    ls: &'a LookupState,
    k: usize,
    lk: &'a LookupJoinSpec,
    sc: &'a ScopeHandle,
    dim_keys: &'a [i64],
    dim_slot: &'a [i32],
    member_id: i64,
    map_key: Datum,
}
impl LookupProbe<'_> {
    fn run(&self, inexact: &mut bool, mut on_match: impl FnMut(usize, bool) -> bool) -> Result<(), SiftError> {
        let tbl = &self.ls.tables[self.k];
        let Some((ik, tk)) = extract_lookup_keys(
            tbl,
            self.lk,
            self.sc,
            self.dim_keys,
            self.dim_slot,
            self.member_id,
            self.map_key,
            inexact,
        )?
        else {
            return Ok(());
        };
        let mask = tbl.cap - 1;
        let mut h = (table_tuple_hash(&self.ls.host, tbl, &ik, &tk)? as usize) & mask;
        while tbl.used[h] != 0 {
            if table_tuple_eq(&self.ls.host, tbl, h, &ik, &tk)? && !on_match(h, tbl.has_dups) {
                break;
            }
            h = (h + 1) & mask;
        }
        Ok(())
    }
}
fn probe_lookup_table(
    ls: &LookupState,
    k: usize,
    lk: &LookupJoinSpec,
    sc: &ScopeHandle,
    dim_keys: &[i64],
    dim_slot: &[i32],
    member_id: i64,
    map_key: Datum,
    inexact: &mut bool,
) -> Result<Option<usize>, SiftError> {
    let mut found = None;
    LookupProbe { ls, k, lk, sc, dim_keys, dim_slot, member_id, map_key }.run(inexact, |h, _| {
        found = Some(h);
        false
    })?;
    Ok(found)
}
fn probe_lookup_table_all(
    ls: &LookupState,
    k: usize,
    lk: &LookupJoinSpec,
    sc: &ScopeHandle,
    dim_keys: &[i64],
    dim_slot: &[i32],
    member_id: i64,
    map_key: Datum,
    out: &mut Vec<usize>,
    inexact: &mut bool,
) -> Result<(), SiftError> {
    LookupProbe { ls, k, lk, sc, dim_keys, dim_slot, member_id, map_key }.run(inexact, |h, has_dups| {
        out.push(h);
        has_dups
    })
}
fn fill_lookup_groups(
    ls: &LookupState,
    slots: &[Option<usize>; 16],
    map_slot: i32,
    lvals: &mut [Datum],
    lnulls: &mut [bool],
) -> bool {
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
        if lg.typid == BOOLOID && lg.coll == LOOKUP_FILTER_COLL_TAG && (lnulls[s] || lvals[s] == 0) {
            return false;
        }
    }
    true
}
pub(crate) fn resolve_all_lookups(
    ls: &LookupState,
    lookup_specs: &[LookupJoinSpec],
    sc: &ScopeHandle,
    dim_keys: &[i64],
    dim_slot: &[i32],
    member_id: i64,
    map_slot: i32,
    lvals: &mut [Datum],
    lnulls: &mut [bool],
    inexact: &mut bool,
) -> Result<bool, SiftError> {
    if lookup_specs.len() > 16 {
        *inexact = true;
        return Ok(false);
    }
    let map_key = if map_slot >= 0 { ls.map_key_datums[map_slot as usize] } else { 0 };
    let mut slots = [None::<usize>; 16];
    for (k, lk) in lookup_specs.iter().enumerate() {
        let hit = probe_lookup_table(ls, k, lk, sc, dim_keys, dim_slot, member_id, map_key, inexact)?;
        if *inexact || (hit.is_none() && !lk.left) {
            return Ok(false);
        }
        slots[k] = hit;
    }
    Ok(fill_lookup_groups(ls, &slots, map_slot, lvals, lnulls))
}
pub(crate) fn for_each_lookup_match<F>(
    ls: &LookupState,
    lookup_specs: &[LookupJoinSpec],
    sc: &ScopeHandle,
    dim_keys: &[i64],
    dim_slot: &[i32],
    member_id: i64,
    map_slot: i32,
    lvals: &mut [Datum],
    lnulls: &mut [bool],
    inexact: &mut bool,
    mut on_match: F,
) -> Result<(), SiftError>
where
    F: FnMut(&[Datum], &[bool], &mut bool) -> Result<(), SiftError>,
{
    if lookup_specs.len() > 16 {
        *inexact = true;
        return Ok(());
    }
    let any_dups = (0..lookup_specs.len()).any(|k| ls.tables[k].has_dups);
    if !any_dups {
        if resolve_all_lookups(ls, lookup_specs, sc, dim_keys, dim_slot, member_id, map_slot, lvals, lnulls, inexact)? {
            on_match(lvals, lnulls, inexact)?;
        }
        return Ok(());
    }
    let map_key = if map_slot >= 0 { ls.map_key_datums[map_slot as usize] } else { 0 };
    let n = lookup_specs.len();
    let mut matches: Vec<Vec<usize>> = Vec::with_capacity(n);
    for (k, lk) in lookup_specs.iter().enumerate() {
        let mut hits = Vec::new();
        probe_lookup_table_all(ls, k, lk, sc, dim_keys, dim_slot, member_id, map_key, &mut hits, inexact)?;
        if *inexact || (hits.is_empty() && !lk.left) {
            return Ok(());
        }
        matches.push(hits);
    }
    let mut cursor = [0usize; 16];
    let mut slots = [None::<usize>; 16];
    loop {
        for k in 0..n {
            slots[k] = matches[k].get(cursor[k]).copied();
        }
        if fill_lookup_groups(ls, &slots, map_slot, lvals, lnulls) {
            on_match(lvals, lnulls, inexact)?;
            if *inexact {
                return Ok(());
            }
        }
        let mut carry = true;
        for k in (0..n).rev() {
            let len = matches[k].len().max(1);
            if cursor[k] + 1 < len {
                cursor[k] += 1;
                carry = false;
                break;
            }
            cursor[k] = 0;
        }
        if carry {
            break;
        }
    }
    Ok(())
}
fn lookup_bucket_hash(
    info: &ScopeSpecInfo,
    ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
    ls: &LookupState,
    map_grp: i32,
    bucket: i32,
    member_id: i64,
    dvals: &[Datum],
    dnulls: &[bool],
    lvals: &[Datum],
    lnulls: &[bool],
) -> Result<u32, SiftError> {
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
    )?;
    for (i, lg) in ls.group_specs.iter().enumerate() {
        if !lg.is_key {
            continue;
        }
        let h = if lnulls[i] {
            0x517c_c1b7u32
        } else {
            // SAFETY: a bucket holds values of its groups.
            { ls.host.group_hash(i, lvals[i]) }?
        };
        hash = mix_hash_component(hash, h, ((i + 17) as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    }
    Ok(hash)
}
pub(crate) fn find_or_add_bucket(
    info: &ScopeSpecInfo,
    ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
    ls: &LookupState,
    acc: &mut LookupAccum,
    map_grp: i32,
    bucket: i32,
    member_id: i64,
    dvals: &[Datum],
    dnulls: &[bool],
    lvals: &[Datum],
    lnulls: &[bool],
    create: bool,
    inexact: &mut bool,
) -> Result<Option<usize>, SiftError> {
    let hash = lookup_bucket_hash(info, ext, ls, map_grp, bucket, member_id, dvals, dnulls, lvals, lnulls)?;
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
                // SAFETY: a bucket holds values of its groups.
                if !lnulls[i] && !{ ls.host.group_eq(i, b.lvals[i], lvals[i]) }? {
                    same = false;
                    break;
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
        if acc.ht_cap * (acc.entry_sz + 2 * size_of::<u32>() + size_of::<LookupBucket>() / 2) > acc.budget {
            *inexact = true;
            return Ok(None);
        }
        acc.ht_cap *= 2;
        acc.ht = vec![0u32; acc.ht_cap];
        mask = acc.ht_cap - 1;
        for (k, item) in acc.buckets.iter().enumerate() {
            let ih = lookup_bucket_hash(
                info,
                ext,
                ls,
                item.map_grp,
                item.bucket,
                item.member_id,
                &item.dvals,
                &item.dnulls,
                &item.lvals,
                &item.lnulls,
            )?;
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
pub(crate) fn lookup_dim_slots_ok(specs: &[LookupJoinSpec], dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP]) -> bool {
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
crate::scope::leaf::pg_safe_fns! {
pub(crate) fn accumulate_cube_slot(
    info: &ScopeSpecInfo,
    aggs_desc: &[ScopeAggDesc],
    cube: &SiftScopeCubeAccC,
    attno: i32,
    member_seq: i32,
    b: &mut LookupBucket,
    inexact: &mut bool,
) {
            b.has_rows = true;
        let slot_nnull = if info.map_each && attno >= 0 {
            crate::f2::scope::exec::map_each::cube_leaf_at(cube, attno as usize).map_or(0, |lf| lf.nnull)
        } else {
            0
        };
        for (j, a) in aggs_desc.iter().enumerate() {
            let use_att = if a.is_map { attno } else { a.attno };
            let no_leaf = (a.kind == 0 || (a.kind == SAGG_COUNT_DISTINCT && a.fclause == 0)) && !a.is_map;
            let leaf = if no_leaf {
                ScopeLeafMergeView::default()
            } else {
                crate::f2::scope::exec::map_each::cube_leaf_at(cube, use_att.max(0) as usize)
                    .map_or_else(ScopeLeafMergeView::default, leaf_to_merge_view)
            };
            let agg = ScopeAggregate { kind: a.kind, fclause: a.fclause, is_map: a.is_map, map_each: info.map_each };
            let mut st: ScopeAggAccState = b.aggs[j].to_state();
            if !st.accumulate_leaf_exact(&agg, &leaf, cube.row_count, slot_nnull, member_seq) {
                *inexact = true;
                return;
            }
            b.aggs[j] = ScopeAggAccC::from_state(st);
        }

}
}
pub(crate) fn accumulate_dim_member_dist(
    sp: &CScopeSpec,
    aggs_desc: &[ScopeAggDesc],
    sc: &ScopeHandle,
    dx: Option<&CSiftScopeDimExec>,
    ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
    keys: &[i64],
    dim_slot: &[i32],
    gm: &[SiftScopeGroupMC],
    attno: i32,
    member_seq: i32,
    b: &mut LookupBucket,
    inexact: &mut bool,
) {
    for (j, a) in aggs_desc.iter().enumerate() {
        if *inexact {
            break;
        }
        if a.kind != SAGG_COUNT_DISTINCT {
            continue;
        }
        if !a.is_map && a.fclause == SCOPE_FCLAUSE_DIST_NOTNULL && gm[a.attno.max(0) as usize].nn == 0 {
            continue;
        }
        if a.is_map && gm[attno.max(0) as usize].nn == 0 {
            continue;
        }
        crate::f2::scope::exec::map_dim::bump_filtered_dist_agg(
            sp,
            sc,
            dx,
            ext,
            j,
            a.fclause,
            keys,
            dim_slot,
            member_seq,
            &mut b.aggs[j],
            inexact,
        );
    }
}
impl LookupAccum {
    pub(crate) fn count_distinct(
        &mut self,
        sp: &CScopeSpec,
        info: &ScopeSpecInfo,
        sc: &ScopeHandle,
        dx: Option<&CSiftScopeDimExec>,
        ext: Option<&crate::scope::exec::run::abi::CSiftScopeDimExt>,
        cube: &SiftScopeCubeAccC,
        bucket: i32,
        grain: u32,
        arg: &mut PgCustomScanState,
        inexact: &mut bool,
    ) -> Result<bool, SiftError> {
        let Some(ls) = pg_scope_ext_lookup_ptr(ext) else {
            *inexact = true;
            return Ok(false);
        };
        let w_cur = pg_scope_ext_w_cur(ext);
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        if !info.has_dim_usage && info.map_each {
            let em = pg_scope_ent_month_info(sc);
            if !em.has_live_changes && em.has_em && !em.need_summary_excl {
                let mrange = map_dim_dist_months(info.by_month, w_cur, grain, bucket);
                let drange = if mrange.is_none() && em.has_em_days {
                    map_dim_dist_days(info.by_month, w_cur, grain, bucket)
                } else {
                    None
                };
                if (mrange.is_some() || drange.is_some())
                    && let Some(mids) = resolve_dist_member_ids(sp, sc, cube, Some(arg), EM_DIST_MAX_MEMBERS)?
                {
                    let rvals = vec![0usize; info.ngroup_dims.max(0) as usize];
                    let rnulls = vec![false; info.ngroup_dims.max(0) as usize];
                    let mut lvals = vec![0usize; info.nlookup_groups.max(0) as usize];
                    let mut lnulls = vec![false; info.nlookup_groups.max(0) as usize];
                    let mut bkt_masks = [SiftMeasMaskC::default(); SIFT_SCOPE_LAYOUT_MEAS];
                    let mut bkt_idxs = [0usize; SIFT_SCOPE_LAYOUT_MEAS];
                    let mut nbkts = 0usize;
                    let mut need_mask = SiftMeasMaskC::default();
                    for s in 0..nmap {
                        let attno = usize::from(info.map_slots[s]);
                        if !resolve_all_lookups(
                            ls,
                            &self.lookup_specs,
                            sc,
                            &[],
                            &[],
                            0,
                            s as i32,
                            &mut lvals,
                            &mut lnulls,
                            inexact,
                        )? {
                            if *inexact {
                                return Ok(false);
                            }
                            continue;
                        }
                        let map_grp = self.slot_grp[s];
                        let Some(b_idx) = find_or_add_bucket(
                            info, ext, ls, self, map_grp, bucket, 0, &rvals, &rnulls, &lvals, &lnulls, false, inexact,
                        )?
                        else {
                            continue;
                        };
                        let k = match bkt_idxs[..nbkts].iter().position(|&bi| bi == b_idx) {
                            Some(k) => k,
                            None => {
                                if nbkts >= SIFT_SCOPE_LAYOUT_MEAS {
                                    *inexact = true;
                                    return Ok(false);
                                }
                                let k = nbkts;
                                bkt_idxs[k] = b_idx;
                                nbkts += 1;
                                k
                            }
                        };
                        let mut sm = SiftMeasMaskC::default();
                        sm.w[attno / 64] |= 1u64 << (attno & 63);
                        bkt_masks[k] = mm_or(bkt_masks[k], sm);
                        need_mask = mm_or(need_mask, sm);
                    }
                    if nbkts == 0 {
                        return Ok(true);
                    }
                    let mut grp_dist = [0u64; SIFT_SCOPE_LAYOUT_MEAS];
                    let mut grp_ord = [0usize; SIFT_SCOPE_LAYOUT_MEAS];
                    for (k, slot) in grp_ord.iter_mut().enumerate().take(nbkts) {
                        *slot = k;
                    }
                    let ok = run_em_presence_dist(
                        sc,
                        mids.as_slice(),
                        mrange,
                        drange,
                        info.excl_col == 0,
                        need_mask,
                        &bkt_masks,
                        &grp_ord,
                        nbkts,
                        &mut grp_dist,
                        inexact,
                    )?;
                    if !ok {
                        return Ok(false);
                    }
                    for k in 0..nbkts {
                        let b = &mut self.buckets[bkt_idxs[k]];
                        for (j, ad) in self.aggs_desc.iter().enumerate() {
                            if ad.kind == SAGG_COUNT_DISTINCT {
                                b.aggs[j].cnt = b.aggs[j].cnt.wrapping_add(grp_dist[k]);
                            }
                        }
                    }
                    return Ok(true);
                }
            }
        }
        let Some(prep) =
            crate::f2::scope::exec::map_dim::query_ent_month_dist(sp, sc, w_cur, grain, bucket, cube, arg)?
        else {
            *inexact = true;
            return Ok(false);
        };
        let mut dim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
        if info.has_dim_usage {
            let Some((_, _, slots, _)) = crate::f2::scope::exec::map_dim::setup_dim_view(sp, ext, cube) else {
                *inexact = true;
                return Ok(false);
            };
            dim_slot = slots;
            if !lookup_dim_slots_ok(&self.lookup_specs, &dim_slot) {
                *inexact = true;
                return Ok(false);
            }
        }
        if prep.has_live_changes && !crate::f2::scope::exec::map_dim::prepare_gone_checked(sc, prep.span, inexact)? {
            return Ok(false);
        }
        let mut rvals = vec![0usize; info.ngroup_dims.max(0) as usize];
        let mut rnulls = vec![false; info.ngroup_dims.max(0) as usize];
        let mut lvals = vec![0usize; info.nlookup_groups.max(0) as usize];
        let mut lnulls = vec![false; info.nlookup_groups.max(0) as usize];
        crate::f2::scope::exec::map_dim::for_each_ent_month_cube(
            sc,
            sp,
            &prep,
            cube,
            c"sift lookup distinct entity",
            inexact,
            |ei, ec, inexact| {
                let seq = (ei + 1) as i32;
                if info.has_dim_usage {
                    let ns = if info.map_each { nmap } else { 1 };
                    crate::f2::scope::exec::map_dim::EntDimScan {
                        sp,
                        sc,
                        dx,
                        ext,
                        dim_slot: &dim_slot,
                        resolve_out: info.ngroup_dims > 0,
                    }
                    .for_each_cell(
                        ec,
                        &mut rvals,
                        &mut rnulls,
                        inexact,
                        |keys, gm, rvals, rnulls, inexact| {
                            for s in 0..ns {
                                if *inexact {
                                    break;
                                }
                                let ms = if info.map_each { s as i32 } else { -1 };
                                let attno = if info.map_each { i32::from(info.map_slots[s]) } else { 0 };
                                if info.map_each {
                                    if crate::f2::scope::exec::map_dim::leaf_is_skipped(ec, attno as usize) {
                                        *inexact = true;
                                        break;
                                    }
                                    if gm[attno as usize].nn == 0 {
                                        continue;
                                    }
                                }
                                if !resolve_all_lookups(
                                    ls,
                                    &self.lookup_specs,
                                    sc,
                                    keys,
                                    &dim_slot,
                                    0,
                                    ms,
                                    &mut lvals,
                                    &mut lnulls,
                                    inexact,
                                )? {
                                    continue;
                                }
                                let mgrp = if ms >= 0 { self.slot_grp[ms as usize] } else { 0 };
                                if let Some(b_idx) = find_or_add_bucket(
                                    info, ext, ls, self, mgrp, bucket, 0, rvals, rnulls, &lvals, &lnulls, false,
                                    inexact,
                                )? {
                                    accumulate_dim_member_dist(
                                        sp,
                                        &self.aggs_desc,
                                        sc,
                                        dx,
                                        ext,
                                        keys,
                                        &dim_slot,
                                        gm,
                                        attno,
                                        seq,
                                        &mut self.buckets[b_idx],
                                        inexact,
                                    );
                                }
                            }
                            Ok(())
                        },
                    )?;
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
                        if cube_leaf_at(ec, attno).is_none_or(|lf| ec.row_count <= lf.nnull) {
                            continue;
                        }
                        if !resolve_all_lookups(
                            ls,
                            &self.lookup_specs,
                            sc,
                            &[],
                            &[],
                            0,
                            s as i32,
                            &mut lvals,
                            &mut lnulls,
                            inexact,
                        )? {
                            continue;
                        }
                        let map_grp = self.slot_grp[s];
                        if let Some(b_idx) = find_or_add_bucket(
                            info, ext, ls, self, map_grp, bucket, 0, &rvals, &rnulls, &lvals, &lnulls, false, inexact,
                        )? {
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
