use crate::f2::storage::abi::{INVALID_BLOCK_NUMBER, SiftPartDesc};
use crate::f2::storage::compact::plan::sift_part_has_time;
use crate::f2::storage::tier::core::{SIFT_TIER_E_NOT_FOUND, SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::io::{ListCursor, Listing};
use crate::f2::storage::tier::obj::{SiftTierPartRefC, sift_tier_object_key_ver};
use crate::f2::storage::tier::page::sift_tier_refs_find;
use crate::f2::storage::tier::store::Store;
use core::ffi::{c_char, c_int};
use sift_f2_tier::crypto::EMPTY_SHA256_HEX;
use sift_f2_tier::maint::{is_disposable_artifact, parse_orphan_marker};
use sift_f2_tier::policy::{PartMeta, part_eligible_for_tier};
pub use sift_f2_tier::tier_sweep_wire_types::{CTierSweepGate, CTierSweepTally};
use sift_f2_tier::wire::{SIFT_TIER_OBJ_V2, parse_object_key};
use sift_pg_base::guard::opt_cstr;
fn key_part_parse(scope_id: u64, key: &str) -> Option<(u32, u32, u64, bool)> {
    let parsed = parse_object_key(scope_id, key)?;
    let mut canon: [c_char; 160] = [0; 160];
    let n = unsafe {
        sift_tier_object_key_ver(
            canon.as_mut_ptr(),
            canon.len(),
            scope_id,
            parsed.rel_number,
            parsed.part_id,
            parsed.part_gen,
            parsed.is_v2,
        )
    };
    if n <= 0 {
        return None;
    }
    let cs = unsafe { opt_cstr(canon.as_ptr()) }?;
    if cs != key {
        return None;
    }
    Some((parsed.rel_number, parsed.part_id, parsed.part_gen, parsed.is_v2))
}
fn mark_due(g: &CTierSweepGate, seconds: i64, lsn: u64) -> bool {
    let gate = sift_f2_tier::maint::SweepGate {
        now_s: g.now_s,
        grace_s: g.grace_s,
        lsn: g.lsn,
        slots_lsn: g.slots_lsn,
        replay_lsn: g.replay_lsn,
        readers_active: g.readers_active,
    };
    sift_f2_tier::maint::mark_is_due(&gate, seconds, lsn)
}
pub(crate) unsafe fn sift_tier_part_eligible(d: *const SiftPartDesc, slot: c_int, cutoff: i64) -> bool {
    let Some(p) = (unsafe { d.as_ref() }) else {
        return false;
    };
    let su = slot as usize;
    if su >= p.time_max.len() {
        return false;
    }
    let meta = PartMeta {
        part_gen: p.part_gen,
        part_id: 0,
        level: p.level,
        flags: u32::from(p.flags),
        ext_flags: p.ext_flags,
        has_dv: p.dv_blk != INVALID_BLOCK_NUMBER,
        has_local_header: p.header_blk != INVALID_BLOCK_NUMBER,
        has_time: sift_part_has_time(p, su),
        time_min: p.time_min[su],
        time_max: p.time_max[su],
        max_xid: p.max_xid,
        byte_len: p.nbytes,
        recent_hits: 0,
    };
    part_eligible_for_tier(&meta, cutoff)
}
pub(crate) unsafe fn sift_tier_named(scope: u64, ks: &str, refs: *const SiftTierPartRefC, n: c_int) -> bool {
    unsafe {
        let Some((rel_number, part_id, part_gen, is_v2)) = key_part_parse(scope, ks) else {
            return false;
        };
        let found = sift_tier_refs_find(refs.cast(), n, part_gen).cast::<SiftTierPartRefC>();
        let Some(r) = found.as_ref() else {
            return false;
        };
        r.rel_number == rel_number && r.part_id == part_id && ((r.flags & SIFT_TIER_OBJ_V2) != 0) == is_v2
    }
}
/// Leaves in `probe` a marker of the object, or nothing when it has none.
pub(crate) fn sift_rs_tier_mark_exists(
    be: &mut Store<'_>,
    scope: u64,
    key: &str,
    probe: &mut Listing,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, sift_host::SiftError> {
    *probe = Listing::default();
    if key_part_parse(scope, key).is_none() {
        return Ok(SIFT_TIER_OK);
    }
    let prefix = format!("{key}.orphan-");
    let rc = loop {
        let rc = be.list(&prefix, probe, tier_err)?;
        while probe.keys.pop_if(|k| parse_orphan_marker(k).is_none()).is_some() {}
        if rc != SIFT_TIER_OK || !probe.keys.is_empty() || !probe.has_more() {
            break rc;
        }
    };
    probe.cursor = ListCursor::default();
    Ok(rc)
}

pub(crate) unsafe fn sift_rs_tier_sweep_key(
    be: &mut Store<'_>,
    scope: u64,
    ks: &str,
    refs: *const SiftTierPartRefC,
    n: c_int,
    g: &CTierSweepGate,
    t: &mut CTierSweepTally,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        if key_part_parse(scope, ks).is_some() {
            if sift_tier_named(scope, ks, refs, n) {
                return Ok(SIFT_TIER_OK);
            }
            let (mut st_tier, _) = be.head(ks, tier_err)?;
            if st_tier == SIFT_TIER_E_NOT_FOUND {
                return Ok(SIFT_TIER_OK);
            }
            if st_tier == SIFT_TIER_OK {
                let mkey = format!("{ks}.orphan-{:x}-{:x}", g.now_s as u64, g.lsn);
                st_tier = be.put_empty(&mkey, EMPTY_SHA256_HEX, tier_err)?;
                if st_tier == SIFT_TIER_OK {
                    t.marked += 1;
                }
            }
            return Ok(st_tier);
        }
        let Some(marker) = parse_orphan_marker(ks) else {
            if !is_disposable_artifact(ks) {
                return Ok(SIFT_TIER_OK);
            }
            let st_tier = be.del(ks, tier_err)?;
            if st_tier == SIFT_TIER_OK {
                t.deleted += 1;
            }
            return Ok(st_tier);
        };
        if marker.obj_key.len() >= 160 {
            return Ok(SIFT_TIER_OK);
        }
        let is_named = sift_tier_named(scope, &marker.obj_key, refs, n);
        if key_part_parse(scope, &marker.obj_key).is_none() || is_named {
            let rc = be.del(ks, tier_err)?;
            return Ok(rc);
        }
        let (st_tier, _) = be.head(&marker.obj_key, tier_err)?;
        if st_tier == SIFT_TIER_E_NOT_FOUND {
            let rc = be.del(ks, tier_err)?;
            return Ok(rc);
        }
        if st_tier != SIFT_TIER_OK {
            return Ok(st_tier);
        }
        if !mark_due(g, marker.marked_s, marker.marked_lsn) {
            t.waiting += 1;
            return Ok(SIFT_TIER_OK);
        }
        let rc_obj = be.del(&marker.obj_key, tier_err)?;
        if rc_obj != SIFT_TIER_OK {
            return Ok(rc_obj);
        }
        t.deleted += 1;
        let rc_mark = be.del(ks, tier_err)?;
        Ok(rc_mark)
    }
}
