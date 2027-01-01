pub use crate::f2::storage::abi::{SIFT_TTL_EXPIRED, SIFT_TTL_PARTIAL};
#[cfg(feature = "host-pg")]
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};
pub use sift_f2_part::meta_ttl_abi_types::{SIFT_TTL_KEEP, SIFT_TTL_NO_BOUNDS};
use sift_f2_tier::policy::{PartMeta, TtlVerdict, classify_ttl, plan_ttl};
#[cfg(feature = "host-pg")]
use sift_f2_tier::policy::{ttl_cut_gens, ttl_due_deletes};
#[cfg(feature = "host-pg")]
use sift_f2_tier::wire::TierPartRef;
use sift_pg_base::abi::CSiftPartDesc;
fn desc_to_part_meta(d: &CSiftPartDesc, slot: i32) -> PartMeta {
    let slot_idx = if slot == 1 { 1usize } else { 0usize };
    let flag_bit = if slot_idx == 1 { SIFT_PART_FLAG_HAS_TIME1 } else { SIFT_PART_FLAG_HAS_TIME0 };
    let tmin = d.time_min[slot_idx];
    let tmax = d.time_max[slot_idx];
    let has_time = (d.flags & (flag_bit as u16)) != 0 && tmin <= tmax;
    PartMeta {
        part_gen: d.part_gen,
        part_id: 0,
        level: d.level,
        flags: u32::from(d.flags),
        ext_flags: d.ext_flags,
        has_dv: d.dv_blk != u32::MAX,
        has_local_header: d.header_blk != u32::MAX,
        has_time,
        time_min: tmin,
        time_max: tmax,
        max_xid: d.max_xid,
        byte_len: d.nbytes,
        recent_hits: 0,
    }
}
fn verdict_to_c(v: TtlVerdict) -> i32 {
    match v {
        TtlVerdict::Keep => SIFT_TTL_KEEP,
        TtlVerdict::Partial => SIFT_TTL_PARTIAL,
        TtlVerdict::Expired => SIFT_TTL_EXPIRED,
        TtlVerdict::NoBounds => SIFT_TTL_NO_BOUNDS,
    }
}
pub fn sift_ttl_classify(d: &CSiftPartDesc, slot: i32, cutoff: i64) -> i32 {
    verdict_to_c(classify_ttl(&desc_to_part_meta(d, slot), cutoff))
}
#[cfg(feature = "host-pg")]
pub fn sift_ttl_cut_gens(parts: &[CSiftPartDesc], slot: i32, cutoff: i64, horizon: u64) -> Vec<u64> {
    let metas: Vec<_> = parts.iter().map(|d| desc_to_part_meta(d, slot)).collect();
    ttl_cut_gens(&metas, cutoff, horizon)
}
pub fn sift_ttl_plan(parts: &[CSiftPartDesc], slot: i32, cutoff: i64, horizon: u64) -> sift_f2_tier::policy::TtlPlan {
    let metas: Vec<_> = parts.iter().map(|d| desc_to_part_meta(d, slot)).collect();
    plan_ttl(&metas, cutoff, horizon)
}
pub fn ttl_updates(parts: &[CSiftPartDesc], plan: &sift_f2_tier::policy::TtlPlan) -> Vec<CSiftPartDesc> {
    use sift_abi::format::SIFT_PART_EXT_EXPIRED;
    let by_gen: std::collections::HashMap<_, _> = parts.iter().map(|p| (p.part_gen, p)).collect();
    let mut updates = Vec::with_capacity(plan.mark_gens.len() + plan.unmark_gens.len());
    for (gens, expired) in [(&plan.mark_gens, true), (&plan.unmark_gens, false)] {
        for g in gens {
            let mut part = *by_gen[g];
            if expired {
                part.ext_flags |= SIFT_PART_EXT_EXPIRED;
            } else {
                part.ext_flags &= !SIFT_PART_EXT_EXPIRED;
            }
            updates.push(part);
        }
    }
    updates
}
#[cfg(feature = "host-pg")]
pub fn sift_ttl_due_deletes(refs: &[SiftTierPartRefC], now: i64) -> Vec<u64> {
    let wire_refs: Vec<TierPartRef> = refs.iter().copied().map(SiftTierPartRefC::to_wire).collect();
    ttl_due_deletes(&wire_refs, now)
}
