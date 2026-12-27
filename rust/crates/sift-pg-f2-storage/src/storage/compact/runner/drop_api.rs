//! Direct C-ABI entrypoints replacing `src/col/f2/drop/parts.c` (366 C LOC).

pub(crate) use crate::host::sift_wal_snapshot_conflict;
use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::format::{SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE};
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::f2::storage::abi::base::{
    CExtent, CVariantExcSummary, pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete,
    sift_f2d_mcxt_reset, sift_f2d_mcxt_switch,
};
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::compact::core::{
    SiftDropResult, sift_drop_partition_skippable, sift_drop_plan, sift_drop_time_dirty,
};
use crate::f2::storage::l0::delvec::api::sift_dv_refresh_desc;
use crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref;
use crate::f2::storage::l0::ops::stage::api::sift_stage_flush;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::meta::ttl::{sift_ttl_classify, sift_ttl_plan_free};
use crate::f2::storage::part::base::api::sift_part_read_section;
use crate::f2::storage::tier::build_anchor::{
    sift_tier_lock_compaction, sift_tier_lock_part, sift_tier_release_extents,
    sift_tier_unlock_compaction, sift_tier_unlock_part,
};
use crate::host::{
    sift_drop_add_tally, sift_drop_flag_parts, sift_drop_newest_xid, sift_drop_unique_granules,
    sift_drop_vm_ranges,
};
use sift_pg_core::sys::root::extent::SiftExtVec;

use crate::f2::consts::{SEC_VARIANT_EXC, SIFT_TTL_EXPIRED};
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::storage::root::pg_prims::sift_f2_pg_vac_delay_point_try;
use crate::storage::compact::runner::pg_try::part_has_col_delta;
use crate::storage::compact::runner::rust_deps::sift_f2_pin_open;
use crate::storage::compact::runner::rust_deps::sift_fsm_reclaim;
use crate::storage::compact::runner::rust_deps::sift_manifest_find_entry;

use crate::f2::storage::root::stor::{sift_f2_gbuf_load, sift_f2_pin_hold, sift_f2_pin_unhold};
unsafe extern "C" {
    #[link_name = "sift_manifest_read_range"]
    fn sift_manifest_read_range_raw(
        rel: *mut sift_abi::HostRel,
        lo: *const c_void,
        hi: *const c_void,
    ) -> CSiftManifestRead;

}
use crate::pg::externs::sift_tbl_is_table;

use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2v_drop_dsm_wide_fail, sift_f2v_drop_finish_stats, sift_f2v_drop_vm_note_eligible,
};
pub use crate::host::sift_f2_scope_refresh;

use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_drop_commit_manifest;
use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_drop_read_anchor;
use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_drop_reclaim_granule;
use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_drop_store_has_reclaim;

unsafe fn exception_granules(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    n: &mut c_int,
) -> *mut u32 {
    // SAFETY: reads `SEC_VARIANT_EXC` and deduplicates granule indices.
    unsafe {
        let mut len = 0u64;
        let ex = sift_part_read_section(rel, part, SEC_VARIANT_EXC, &mut len)
            .cast::<CVariantExcSummary>();
        let ne = if ex.is_null() {
            0
        } else {
            (len as usize / size_of::<CVariantExcSummary>()) as c_int
        };
        let g = pg_alloc(
            ptr::null_mut(),
            (ne.max(1) as usize) * size_of::<u32>(),
            false,
        )
        .cast::<u32>();
        for i in 0..ne.max(0) as usize {
            *g.add(i) = (*ex.add(i)).granule;
        }
        if !ex.is_null() {
            pg_free(ex);
        }
        *n = sift_drop_unique_granules(g, ne);
        g
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_part_wide_extents`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_wide_extents(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    v: *mut SiftExtVec,
) {
    // SAFETY: collects wide extents across all exception granules of `pin`.
    unsafe {
        let mut ng: c_int = 0;
        let g = exception_granules(rel, (*pin).part, &mut ng);
        sift_f2v_drop_dsm_wide_fail();
        for k in 0..ng.max(0) as usize {
            let gb = sift_f2_gbuf_load(rel, store, pin.cast(), *g.add(k));
            sift_f2v_drop_reclaim_granule(rel, store, gb, v);
            sift_f2_gbuf_unref(gb);
        }
        pg_free(g);
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_drop_wide_extents`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_drop_wide_extents(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    part_id: u32,
    parts: *const CSiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
    release: &mut *mut CExtent,
    nrelease: c_int,
) -> c_int {
    // SAFETY: opens each local dropped part and collects its wide extents into `release`.
    unsafe {
        let mut v = SiftExtVec {
            ext: (*release).cast(),
            n: nrelease,
            cap: nrelease,
        };
        if sift_f2v_drop_store_has_reclaim(store) {
            for &g in sift_pg_base::guard::opt_slice(gens, ngens.max(0) as usize) {
                let mut d: *const CSiftPartDesc = ptr::null();
                for j in 0..np.max(0) as usize {
                    let cand = parts.add(j);
                    if (*cand).part_gen == g {
                        d = cand;
                        break;
                    }
                }
                if d.is_null() || ((*d).ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
                    continue;
                }
                let pin = sift_f2_pin_hold(sift_f2_pin_open(rel, store, d, part_id).cast()).cast();
                sift_part_wide_extents(rel, store, pin, &mut v);
                sift_f2_pin_unhold(pin.cast());
            }
        }
        *release = v.ext.cast();
        v.n
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_drop_clear_vm`.
pub unsafe fn sift_drop_clear_vm(
    rel: *mut sift_abi::HostRel,
    parts: *const CSiftPartDesc,
    np: c_int,
    gens: *const u64,
    ngens: c_int,
) {
    // SAFETY: clears VM bits for vblocks covered by dropped parts.
    unsafe {
        if !sift_tbl_is_table(rel) {
            return;
        }
        let ranges = pg_alloc(ptr::null_mut(), (ngens.max(1) as usize) * 8, false);
        let nranges = sift_drop_vm_ranges(parts.cast(), np, gens, ngens, ranges.cast());
        crate::host::sift_tbl_vm_clear_ranges(rel, ranges.cast(), nranges);
        if nranges > 0 && sift_f2v_drop_vm_note_eligible(rel) {
            crate::host::sift_tbl_vm_note_orphans(rel);
        }
        pg_free(ranges);
    }
}

unsafe fn commit_partition(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    slot: c_int,
    cutoff: i64,
    horizon: u64,
    res: *mut SiftDropResult,
    e: &CSiftPartitionEntry,
) {
    // SAFETY: plans expired drops/marks, clears VM, commits manifest, tallies results.
    unsafe {
        let mut anchor = [0u8; 32];
        if ((*e).flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
            sift_f2v_drop_read_anchor(rel, e, anchor.as_mut_ptr());
        }
        let mut np: c_int = 0;
        let parts = sift_manifest_read_parts(rel, e, &mut np);
        for i in 0..np.max(0) as usize {
            if sift_ttl_classify(parts.add(i).cast(), slot, cutoff) == SIFT_TTL_EXPIRED {
                let _ = sift_dv_refresh_desc(rel, parts.add(i).cast());
            }
        }
        let mut tally: SiftDropResult = zeroed();
        let dirty = sift_drop_time_dirty(anchor.as_ptr().cast(), slot);
        let plan = sift_drop_plan(parts.cast(), np, slot, cutoff, horizon, dirty, &mut tally);
        let nupd = (*plan).nmark + (*plan).nunmark;
        let upd = pg_alloc(
            ptr::null_mut(),
            (nupd.max(1) as usize) * size_of::<CSiftPartDesc>(),
            false,
        )
        .cast::<CSiftPartDesc>();
        sift_drop_flag_parts(
            parts.cast(),
            np,
            (*plan).mark_gens,
            (*plan).nmark,
            true,
            upd.cast(),
        );
        sift_drop_flag_parts(
            parts.cast(),
            np,
            (*plan).unmark_gens,
            (*plan).nunmark,
            false,
            upd.add((*plan).nmark as usize).cast(),
        );
        if (*plan).ndrop + nupd > 0 {
            let mut rel_ext = ptr::null_mut();
            let mut nrel = sift_tier_release_extents(
                rel,
                (*e).part_id,
                parts.cast(),
                np,
                (*plan).drop_gens,
                (*plan).ndrop,
                true,
                &mut rel_ext,
            );
            nrel = sift_drop_wide_extents(
                rel,
                store,
                (*e).part_id as u32,
                parts,
                np,
                (*plan).drop_gens,
                (*plan).ndrop,
                &mut rel_ext,
                nrel,
            );
            if (*plan).ndrop > 0 {
                sift_drop_clear_vm(rel, parts, np, (*plan).drop_gens, (*plan).ndrop);
                let newest =
                    sift_drop_newest_xid(parts.cast(), np, (*plan).drop_gens, (*plan).ndrop);
                let _ = sift_wal_snapshot_conflict(rel, INVALID_BLOCK_NUMBER, newest);
            }
            sift_f2v_drop_commit_manifest(
                rel,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                (*plan).drop_gens,
                (*plan).ndrop,
                upd,
                nupd,
                rel_ext,
                nrel,
            );
            if !rel_ext.is_null() {
                pg_free(rel_ext);
            }
        }
        sift_drop_add_tally(res, (&raw const tally));
        sift_ttl_plan_free(plan.cast());
        pg_free(upd);
        pg_free(parts);
    }
}

/// Core partition-drop orchestration called from `PG_FUNCTION_INFO_V1(sift_drop_parts_before)`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants.
pub(crate) unsafe fn sift_f2_drop_parts_before_rs(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    slot: c_int,
    cutoff: i64,
    horizon: u64,
) -> SiftDropResult {
    // SAFETY: zero live `Drop` locals across throwing PG/manifest calls.
    unsafe {
        let mut res: SiftDropResult = zeroed();
        if sift_stage_has_pending(rel) {
            sift_stage_flush(rel);
        }
        let all = sift_manifest_read_range(rel, ptr::null(), ptr::null());
        let old_cx = sift_f2d_current_mcxt();
        let part_cx = sift_mem_allocset_create(old_cx, c"sift drop partition".as_ptr());
        for i in 0..all.n.max(0) as usize {
            sift_f2d_mcxt_switch(part_cx);
            let listed = all.entries.add(i);
            let skippable = sift_drop_partition_skippable(
                listed.cast(),
                part_has_col_delta(rel, listed),
                slot,
                cutoff,
            );
            let mut flagged = false;
            if skippable {
                let mut np: c_int = 0;
                let ps = sift_manifest_read_parts(rel, listed, &mut np);
                for j in 0..np.max(0) as usize {
                    flagged |= ((*ps.add(j)).ext_flags & SIFT_PART_EXT_EXPIRED) != 0;
                }
                pg_free(ps);
            }
            if !skippable || flagged {
                if !sift_tier_lock_compaction(rel, (*listed).part_id) {
                    let mut np: c_int = 0;
                    let ps = sift_manifest_read_parts(rel, listed, &mut np);
                    let mut exp = 0;
                    for j in 0..np.max(0) as usize {
                        if sift_ttl_classify(ps.add(j).cast(), slot, cutoff) == SIFT_TTL_EXPIRED {
                            exp += 1;
                        }
                    }
                    pg_free(ps);
                    res.parts_unsettled += exp;
                } else {
                    sift_tier_lock_part(rel, (*listed).part_id);
                    let mut entry: CSiftPartitionEntry = zeroed();
                    if sift_manifest_find_entry(
                        rel,
                        (*listed).part_id,
                        (*listed).key_lo.as_ptr(),
                        &mut entry,
                    ) {
                        commit_partition(rel, store, slot, cutoff, horizon, &mut res, &entry);
                    }
                    sift_tier_unlock_part(rel, (*listed).part_id);
                    sift_tier_unlock_compaction(rel, (*listed).part_id);
                }
            }
            sift_f2d_mcxt_switch(old_cx);
            sift_f2d_mcxt_reset(part_cx);
            let mut eb = sift_abi::SiftErrBuf::default();
            let _ = sift_f2_pg_vac_delay_point_try(&mut eb);
        }
        sift_f2d_mcxt_delete(part_cx);
        pg_free(all.entries);
        if res.parts_dropped == 0 {
            return res;
        }
        if (*store).nscopes > 0 {
            let _ = sift_f2_scope_refresh(rel);
        }
        let _ = sift_fsm_reclaim(rel);
        sift_f2v_drop_finish_stats(rel, store);
        res
    }
}

pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;

#[inline]
pub unsafe fn sift_manifest_read_parts(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftPartitionEntry,
    np_out: *mut c_int,
) -> *mut CSiftPartDesc {
    unsafe { crate::host::sift_manifest_read_parts(rel.cast(), e.cast(), np_out).cast() }
}

#[inline]
pub(crate) unsafe fn sift_manifest_read_range(
    rel: *mut sift_abi::HostRel,
    lo: *const u8,
    hi: *const u8,
) -> CSiftManifestRead {
    unsafe { sift_manifest_read_range_raw(rel, lo.cast(), hi.cast()) }
}
