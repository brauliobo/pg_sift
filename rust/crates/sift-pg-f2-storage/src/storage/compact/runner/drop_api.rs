use crate::f2::consts::SIFT_TTL_EXPIRED;
use crate::f2::storage::abi::base::{pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset};
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::compact::core::{
    SiftDropResult, sift_drop_partition_skippable, sift_drop_plan, sift_drop_time_dirty,
};
use crate::f2::storage::l0::delvec::api::sift_dv_refresh_desc;
use crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref;
use crate::f2::storage::l0::ops::stage::api::sift_stage_flush;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::meta::ttl::{sift_ttl_classify, ttl_updates};
use crate::f2::storage::root::pg_prims::vac_delay_point;
use crate::f2::storage::root::stor::{sift_f2_gbuf_load, sift_f2_pin_hold, sift_f2_pin_unhold};
use crate::f2::storage::tier::build_anchor::sift_tier_release_extents;
use crate::storage::compact::runner::pg_try::{part_has_col_delta, run_pg_call};
use crate::storage::compact::runner::rust_deps::{sift_fsm_reclaim, sift_manifest_find_entry};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::{SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::retention::{PartAge, newest_xid, positions, vblock_span};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::extent::SiftExtVec;
unsafe extern "C" {
    #[link_name = "sift_manifest_read_range"]
    fn sift_manifest_read_range_raw(
        rel: *mut sift_abi::HostRel,
        lo: *const c_void,
        hi: *const c_void,
    ) -> CSiftManifestRead;
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2v_drop_dsm_wide_fail, sift_f2v_drop_finish_stats, sift_f2v_drop_vm_note_eligible,
};
use crate::pg::externs::sift_tbl_is_table;
const fn age(p: &CSiftPartDesc) -> PartAge {
    PartAge {
        part_gen: p.part_gen,
        flags: p.flags,
        tid_min: p.tid_min,
        tid_max: p.tid_max,
        dv_max_xid: p.dv_max_xid,
        max_xid: p.max_xid,
    }
}
pub unsafe extern "C" fn sift_part_wide_extents(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    v: *mut SiftExtVec,
) {
    unsafe {
        run_pg_call(rel.as_ref(), || {
            let Some(reclaim) = (*(*store).host).reclaim_dead_blobs else { return Ok(()) };
            let exc = crate::storage::part::pin_scan::sift_rs_f2_pin_exc(&*rel, &mut *pin)?;
            let mut granules: Vec<_> = exc.iter().map(|e| e.granule).collect();
            granules.sort_unstable();
            granules.dedup();
            sift_pg_base::pg::pg_try_call(|| {
                sift_f2v_drop_dsm_wide_fail();
                for &g in &granules {
                    let gb = sift_f2_gbuf_load(&*rel, store, &*pin.cast(), g);
                    let buf = &*gb.cast::<crate::storage::store::types_scan::CSiftF2GranuleBuf>();
                    static ALL: [u64; 1024] = [u64::MAX; 1024];
                    let mask = &ALL[..usize::from(buf.nrows).div_ceil(512) * 8];
                    reclaim(rel, store, (&raw const buf.view).cast(), mask.as_ptr().cast(), v.cast());
                    sift_f2_gbuf_unref(&*gb.cast());
                }
            })
        });
    }
}
pub unsafe fn sift_drop_wide_extents(
    rel: &sift_abi::HostRel,
    store: &mut CSiftF2Store,
    part_id: u32,
    parts: &[CSiftPartDesc],
    gens: &[u64],
    release: &mut SiftExtVec,
) {
    unsafe {
        if (*store.host).reclaim_dead_blobs.is_none() {
            return;
        }
        for &g in gens {
            let Some(d) = parts.iter().find(|p| p.part_gen == g) else { continue };
            if d.ext_flags & SIFT_PART_EXT_REMOTE != 0 {
                continue;
            }
            let pin = sift_f2_pin_hold(
                &*crate::storage::l0::gbuf::pin_cache::sift_f2_pin_open(
                    rel.as_ptr(),
                    store,
                    ptr::from_ref(d).cast(),
                    part_id,
                )
                .cast(),
            );
            sift_part_wide_extents(rel.as_ptr(), store, pin.cast(), release);
            sift_f2_pin_unhold(pin);
        }
    }
}
fn selected_ages<'a>(parts: &'a [CSiftPartDesc], gens: &[u64]) -> impl Iterator<Item = PartAge> + 'a {
    positions(parts.iter().map(|d| d.part_gen), gens).into_iter().map(|i| age(&parts[i]))
}
pub fn sift_drop_clear_vm(rel: &sift_abi::HostRel, parts: &[CSiftPartDesc], gens: &[u64]) -> Result<(), SiftError> {
    if !unsafe { sift_tbl_is_table(rel.as_ptr()) } {
        return Ok(());
    }
    let mut ranges: Vec<_> = selected_ages(parts, gens)
        .filter_map(vblock_span)
        .map(|(lo, hi)| sift_pg_table::am::vm_recycle::CSiftVmClearRange { lo, hi })
        .collect();
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_tbl_vm_clear_ranges(rel, &mut ranges);
            if !ranges.is_empty() && sift_f2v_drop_vm_note_eligible(rel) {
                crate::host::sift_tbl_vm_note_orphans(rel);
            }
        })
    }
}
unsafe fn commit_partition(
    rel: &sift_abi::HostRel,
    store: &mut CSiftF2Store,
    slot: c_int,
    cutoff: i64,
    horizon: u64,
    res: &mut SiftDropResult,
    e: &CSiftPartitionEntry,
) -> Result<(), SiftError> {
    unsafe {
        let dirty = e.flags & SIFT_PARTENTRY_HAS_COL_DELTA != 0 && {
            let anchor =
                crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(rel, &*core::ptr::from_ref(e).cast());
            sift_drop_time_dirty(anchor.flags, slot)
        };
        let mut owned = sift_manifest_read_parts(rel, e);
        let parts = owned.as_deref_mut().unwrap_or_default();
        for d in parts.iter_mut() {
            if sift_ttl_classify(d, slot, cutoff) == SIFT_TTL_EXPIRED {
                sift_dv_refresh_desc(rel, &mut *(ptr::from_mut(d).cast()));
            }
        }
        let plan = sift_drop_plan(parts, slot, cutoff, horizon, dirty, res);
        let updates = ttl_updates(parts, &plan);
        let gens = &plan.drop_gens;
        if gens.is_empty() && updates.is_empty() {
            return Ok(());
        }
        sift_pg_base::pg::pg_try_call(|| -> Result<(), SiftError> {
            let mut release = sift_tier_release_extents(rel, e.part_id, parts, gens, true)?;
            if !gens.is_empty() {
                sift_drop_wide_extents(rel, store, e.part_id as u32, parts, gens, &mut release);
                sift_drop_clear_vm(rel, parts, gens)?;
                let newest = newest_xid(selected_ages(parts, gens));
                (crate::host::bindings().crt.sift_wal_snapshot_conflict)(rel.as_ptr(), INVALID_BLOCK_NUMBER, newest);
            }
            let edit = crate::manifest::mf::io::CSiftManifestEdit {
                part_id: e.part_id,
                key_lo: e.key_lo.as_ptr(),
                drop_gens: gens.as_ptr(),
                ndrop: gens.len() as c_int,
                update_parts: updates.as_ptr().cast(),
                nupdate: updates.len() as c_int,
                release: release.ext.cast(),
                nrelease: release.n,
                ..Default::default()
            };
            crate::manifest::mf::rt_write::sift_manifest_commit(rel.as_ptr(), &edit);
            pg_free(release.ext);
            Ok(())
        })?
    }
}
pub unsafe fn sift_f2_drop_parts_before_rs(
    rel: &sift_abi::HostRel,
    store: &mut CSiftF2Store,
    slot: c_int,
    cutoff: i64,
    horizon: u64,
) -> Result<SiftDropResult, SiftError> {
    unsafe {
        let mut res: SiftDropResult = FromZeros::new_zeroed();
        if sift_stage_has_pending(rel.as_ptr()) {
            sift_stage_flush(rel.as_ptr());
        }
        let all = sift_manifest_read_range(rel);
        let old_cx = sift_f2d_current_mcxt();
        let part_cx = sift_mem_allocset_create(sift_pg_base::pg::context(old_cx), c"sift drop partition").as_ptr();
        for i in 0..all.n.max(0) as usize {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx);
            let listed = all.entries.add(i);
            let skippable =
                sift_drop_partition_skippable(&*listed.cast(), part_has_col_delta(rel, &*listed), slot, cutoff);
            let mut flagged = false;
            if skippable {
                let parts = sift_manifest_read_parts(rel, &*listed);
                flagged =
                    parts.as_deref().unwrap_or_default().iter().any(|part| part.ext_flags & SIFT_PART_EXT_EXPIRED != 0);
            }
            if !skippable || flagged {
                let settled = PartLock::Compact.of(&*rel, (*listed).part_id).try_hold(LockMode::EXCLUSIVE)?;
                if settled.is_none() {
                    let parts = sift_manifest_read_parts(rel, &*listed);
                    for part in parts.as_deref().unwrap_or_default() {
                        res.parts_unsettled += i32::from(sift_ttl_classify(part, slot, cutoff) == SIFT_TTL_EXPIRED);
                    }
                } else {
                    let _change = PartLock::Change.of(&*rel, (*listed).part_id).hold(LockMode::EXCLUSIVE)?;
                    let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
                    if sift_manifest_find_entry(
                        rel,
                        (*listed).part_id,
                        (*listed).key_lo.as_ptr(),
                        (&raw mut entry).cast(),
                    ) {
                        commit_partition(rel, store, slot, cutoff, horizon, &mut res, &entry)?;
                    }
                }
            }
            drop(_mcxt);
            sift_f2d_mcxt_reset(part_cx);
            run_pg_call(Some(rel), vac_delay_point);
        }
        sift_f2d_mcxt_delete(part_cx);
        pg_free(all.entries);
        if res.parts_dropped == 0 {
            return Ok(res);
        }
        if store.nscopes > 0 {
            let _ = (crate::host::bindings().scope.sift_f2_scope_refresh)(rel);
        }
        let _ = sift_fsm_reclaim(rel);
        sift_f2v_drop_finish_stats(rel, store);
        Ok(res)
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
pub unsafe fn sift_manifest_read_parts<'a>(
    rel: &sift_abi::HostRel,
    entry: &CSiftPartitionEntry,
) -> Option<sift_pg_base::pg::PgSlice<'a, CSiftPartDesc>> {
    unsafe {
        let mut n = 0;
        let parts = (crate::host::bindings().preagg.sift_manifest_read_parts)(
            rel.as_ptr(),
            ptr::from_ref(entry).cast(),
            &mut n,
        );
        sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(parts.cast(), n.max(0) as usize))
    }
}
pub unsafe fn sift_manifest_read_range(rel: &sift_abi::HostRel) -> CSiftManifestRead {
    unsafe { sift_manifest_read_range_raw(rel.as_ptr(), ptr::null(), ptr::null()) }
}
