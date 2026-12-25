//! Final group emission, distinct result injection, and record collection helpers
//! for [`crate::group::AggGroup`].

use sift_host::{Host, SiftError};
use sift_ht::TwoLevelLoc;

use crate::dist_fold::DistFoldEngine;
use crate::ext_aggs::GroupAggState;
use crate::group::AggSetState;
use crate::pack::{PackSpec, decode_wide_key};
use crate::spec::{AggCallSpec, GroupRow, GroupSpec, GroupVal, KeySpec};
use crate::spill::{GroupKeyRepr, GroupStateRecord};

pub(crate) fn emit_all_sets<H: Host>(
    host: &H,
    spec: &GroupSpec,
    sets: &mut [AggSetState],
    agg_to_dist: &[Option<usize>],
) -> Result<Vec<GroupRow>, SiftError> {
    let mut out = Vec::new();
    let total_keys = spec.keys.len();
    let n_sets = sets.len();

    for s in sets.iter_mut() {
        s.dist.finish(host)?;

        if s.key_map.is_empty() {
            let emit_empty = n_sets == 1;
            if s.plain.is_none() && emit_empty {
                let _ = s.ensure_plain(&spec.aggs, agg_to_dist)?;
            }
            if let Some(mut plain) = s.plain.take() {
                let aggs =
                    finalize_row_states(&mut plain, &spec.aggs, agg_to_dist, &s.dist, 0, &[])?;
                out.push(GroupRow {
                    keys: vec![GroupVal::Null; total_keys],
                    aggs,
                    set_idx: s.set_idx,
                });
            }
            continue;
        }

        if let Some(cmp) = &s.compact {
            out.extend(cmp.emit_rows(s.set_idx, total_keys, &s.key_map));
            continue;
        }

        let key_specs: Vec<&KeySpec> = s.key_map.iter().map(|&ki| &spec.keys[ki]).collect();

        if s.spill.has_spilled() {
            if let Some(tlht) = s.tlht.as_mut() {
                let recs =
                    s.spill
                        .replay_and_merge(host, tlht, &mut s.states, spec.budget_bytes)?;
                for mut rec in recs {
                    let decoded = decode_group_key(&rec.key, s.pack.as_ref(), &key_specs)?;
                    let mut keys = vec![GroupVal::Null; total_keys];
                    for (local_i, &global_i) in s.key_map.iter().enumerate() {
                        keys[global_i] = decoded[local_i].clone();
                    }
                    let gbytes = rec.key.to_canonical_bytes();
                    let aggs = finalize_row_states(
                        &mut rec.states,
                        &spec.aggs,
                        agg_to_dist,
                        &s.dist,
                        0,
                        &gbytes,
                    )?;
                    out.push(GroupRow {
                        keys,
                        aggs,
                        set_idx: s.set_idx,
                    });
                }
            }
        } else if let Some(tlht) = s.tlht.as_ref() {
            let mut locs: Vec<(TwoLevelLoc, usize)> = Vec::with_capacity(tlht.len());
            tlht.for_each_slot(|loc, slot| {
                locs.push((loc, slot.agg.i64_at(0) as usize));
            });
            for (_loc, gid) in locs {
                let repr = &s.gid_keys[gid];
                let decoded = decode_group_key(repr, s.pack.as_ref(), &key_specs)?;
                let mut keys = vec![GroupVal::Null; total_keys];
                for (local_i, &global_i) in s.key_map.iter().enumerate() {
                    keys[global_i] = decoded[local_i].clone();
                }
                let gbytes = repr.to_canonical_bytes();
                let aggs = finalize_row_states(
                    &mut s.states[gid],
                    &spec.aggs,
                    agg_to_dist,
                    &s.dist,
                    gid as u32,
                    &gbytes,
                )?;
                out.push(GroupRow {
                    keys,
                    aggs,
                    set_idx: s.set_idx,
                });
            }
        }
    }
    Ok(out)
}

pub(crate) fn finalize_row_states(
    states: &mut [GroupAggState],
    agg_specs: &[AggCallSpec],
    agg_to_dist: &[Option<usize>],
    dist: &DistFoldEngine,
    gid: u32,
    group_key_bytes: &[u8],
) -> Result<Vec<GroupVal>, SiftError> {
    let mut aggs = Vec::with_capacity(agg_specs.len());
    for (i, (st, spec)) in states.iter_mut().zip(agg_specs.iter()).enumerate() {
        if let Some(dslot) = agg_to_dist[i]
            && let GroupAggState::Distinct {
                count,
                sum_i128,
                sum_f64,
                nan_count,
                populated,
                ..
            } = st
        {
            let res = dist.result_for(dslot, gid, group_key_bytes);
            *count = res.count;
            *sum_i128 = res.sum_i128;
            *sum_f64 = res.sum_f64;
            *nan_count = res.nan_count;
            *populated = true;
        }
        aggs.push(st.finalize(spec)?);
    }
    Ok(aggs)
}

pub(crate) fn decode_group_key(
    repr: &GroupKeyRepr,
    pack: Option<&PackSpec>,
    key_specs: &[&KeySpec],
) -> Result<Vec<GroupVal>, SiftError> {
    match repr {
        GroupKeyRepr::Packed(k) => {
            let ps = pack.ok_or_else(|| SiftError::Invariant {
                msg: "missing PackSpec for packed key".to_owned(),
            })?;
            Ok((0..key_specs.len())
                .map(|i| ps.unpack_val(*k, i, key_specs[i]))
                .collect())
        }
        GroupKeyRepr::Wide { bytes, nulls } => decode_wide_key(bytes, *nulls, key_specs),
    }
}

pub(crate) fn collect_set_records<H: Host>(
    host: &H,
    s: &mut AggSetState,
    budget_bytes: usize,
) -> Result<Vec<GroupStateRecord>, SiftError> {
    if s.spill.has_spilled()
        && let Some(tlht) = s.tlht.as_mut()
    {
        return s
            .spill
            .replay_and_merge(host, tlht, &mut s.states, budget_bytes);
    }
    let Some(tlht) = s.tlht.as_ref() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(tlht.len());
    tlht.for_each_slot(|_loc, slot| {
        let gid = slot.agg.i64_at(0) as usize;
        out.push(GroupStateRecord {
            hash: slot.hash64,
            key: s.gid_keys[gid].clone(),
            states: s.states[gid].clone(),
        });
    });
    Ok(out)
}

pub(crate) fn collect_set_records_cloned<H: Host>(
    host: &H,
    s: &mut AggSetState,
    budget_bytes: usize,
) -> Result<Vec<GroupStateRecord>, SiftError> {
    if s.spill.has_spilled() {
        let merged = collect_set_records(host, s, budget_bytes)?;
        if let Some(tlht) = s.tlht.as_mut() {
            for rec in &merged {
                let out = match &rec.key {
                    GroupKeyRepr::Packed(k) => tlht.upsert(rec.hash, *k)?,
                    GroupKeyRepr::Wide { bytes, nulls } => {
                        tlht.upsert_wide(rec.hash, bytes, *nulls)?
                    }
                };
                if let Some(loc) = out.loc() {
                    let gid = s.states.len();
                    s.states.push(rec.states.clone());
                    s.gid_keys.push(rec.key.clone());
                    if let Some(sl) = tlht.slot_mut(loc) {
                        sl.agg.set_i64_at(0, gid as i64);
                    }
                }
            }
        }
        return Ok(merged);
    }
    collect_set_records(host, s, budget_bytes)
}
