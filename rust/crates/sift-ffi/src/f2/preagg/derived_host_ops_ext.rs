//! Rust orchestration moved out of `src/host_pg/f2_derived_pg_ops.c` and
//! `src/host_pg/f2_derived_pg_bind.c`: tail reclaim/relocate, meta-slab
//! rehoming, check/inspect/step/obs helpers, and derived identity/rekey.

use crate::f2::manifest::fsm_entry::sift_fsm_meta_short_below;
use crate::f2::manifest::fsm_entry::sift_fsm_meta_used_from;
use crate::f2::manifest::fsm_entry::sift_fsm_rehome_lists;
use crate::f2::manifest::fsm_entry::sift_fsm_reusable_blocks;
use crate::f2::manifest::fsm_entry::sift_fsm_shrink_block;
use crate::f2::manifest::fsm_entry::sift_fsm_slab_room_below;
use crate::f2::manifest::fsm_rt_reclaim::sift_fsm_reclaim_maintenance;
use crate::f2::manifest::fsm_rt_release::sift_fsm_reclaim_exclusive;
use crate::f2::preagg::pdl_pg::derived_am::sift_derived_ops;
use crate::f2::preagg::pdl_pg::derived_bind::sift_derived_base_close;
use crate::f2::preagg::pdl_pg::derived_bind::sift_derived_bind;
use crate::f2::preagg::pdl_pg::derived_bind::sift_derived_identity;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_check_kind;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_corrupt;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_index_has_lookup;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_index_heap_oid;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_log_io_debug;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_my_db_id;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_now_and_io;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_rel_is_index;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_rel_nblocks;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_rel_oid;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_rel_relnumber;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_run_with_try;
use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_wal_bytes;
use crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx;
use crate::f2::scope::store::bridge_rt::sift_f2s_bridge_build_end;
use crate::f2::scope::store::bridge_rt::sift_f2s_bridge_prune_shm;
use crate::f2::scope::store::bridge_rt::sift_f2s_lineage_consumer_begin;
use crate::f2::scope::store::bridge_rt::sift_f2s_lineage_consumer_set_version;
use crate::f2::scope::store::cur_rt::sift_derived_lock_inputs;
use crate::f2::scope::store::cur_rt::sift_f2s_scope_tables_unlock;
use crate::f2::scope::store::ops_api::sift_f2s_absorbed_verify;
use crate::f2::scope::store::storage_api::sift_f2s_snapshot;
use crate::maint_pg_ffi::runtime_loops::sift_maint_step_active;

#[inline]
unsafe fn sift_f2_scope_open_part(
    index: *mut c_void,
    part: *mut c_void,
    scope_out: *mut c_void,
    flags: u32,
) -> bool {
    unsafe {
        crate::f2::scope::store::cow_api::sift_f2_scope_open_part(
            index,
            part.cast(),
            scope_out,
            flags,
        )
    }
}
#[inline]
unsafe fn sift_plan_cache_get(rel: *mut c_void, mcxt: *mut c_void) -> *const CPlanSnapshotPrefix {
    unsafe { (crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get(rel, mcxt)).cast() }
}
use crate::f2::cube::route_api::object::sift_scope_meta_close;
use crate::f2::manifest::fsm_rehome_coalesce::sift_fsm_meta_move_set;
use crate::f2::manifest::fsm_release_guard::sift_uncommitted_guard_abort_quiet;
use crate::f2::manifest::fsm_release_guard::sift_uncommitted_guard_finish;
use crate::f2::manifest::fsm_release_guard::sift_uncommitted_guard_init;
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::inline_compat::sift_r3_rb_granule_rows as sift_f2_granule_rows;
use crate::f2::preagg::inline_compat::sift_r3_trk_index_ready as sift_index_ready;
use crate::f2::preagg::proj_build::sift_proj_columns_of_store;
use crate::f2::preagg::proj_build::sift_proj_part_spec;
use crate::r3_ajsp_ffi::maint_inspect::sift_maint_history_note_step;
use crate::r3_ajsp_ffi::maint_inspect::sift_maint_rel_obs_note_run;
use crate::r3_ajsp_ffi::maint_inspect::sift_maint_rel_obs_note_synced;
use crate::r3_ajsp_ffi::maint_inspect::sift_maint_rel_obs_synced_ver;
use crate::r3_core_ffi::horizon::sift_horizon_read_unguard;
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_reading;
use crate::r3_core_ffi::memtrack::sift_mem_used;
use crate::r3_f1_ct_ffi::core_space_ops::sift_maint_standby_streams;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;

use super::api::abi::{CColMetaPageData, CDerivedBase};
use super::derived_abi::SiftDerivedLedger;
use super::derived_demand::sift_derived_same_base;
use super::derived_ledger_api::epochs::{
    sift_derived_ledger_read, sift_derived_ledger_write, sift_derived_previous,
};
use super::derived_maint_api::inspect::CInspectMetaInfo;
use super::derived_maint_api::step::CStepOpen;
use super::derived_maint_api::tail::sift_rs_derived_move_tail_attempts;

#[allow(unused_imports)]
use crate::abi::consts::ACCESS_EXCLUSIVE_LOCK;
#[allow(unused_imports)]
use crate::abi::consts::SHARE_UPDATE_EXCLUSIVE_LOCK;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::f2::preagg::common::ACCESS_SHARE_LOCK;
use crate::f2::preagg::common::NO_LOCK;
use crate::f2::preagg::common::SIFT_AM_SCOPE;
use crate::f2::preagg::common::SIFT_DERIVED_READY;
const SIFT_MK_DERIVED_REFRESH: c_int = 10;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_TIER_P2;
use crate::f2::preagg::common::SIFT_DTRIG_MANUAL;
const SIFT_DTRIG_NONE: c_int = 0;
const SIFT_MHIST_HAS_BLOCKS: u32 = 2;
use crate::f2::preagg::common::GUARD_ARMED_OFF;
use crate::f2::preagg::common::UNCOMMITTED_GUARD_BYTES;
const PROJ_SPEC_BYTES: usize = 268;
const PROJ_PART_SPEC_BYTES: usize = 2536;
#[allow(unused_imports)]
use crate::f2::consts::SCOPE_META_BYTES;
const SCOPE_META_ABSORBED_LEN_OFF: usize = 22224;
const MEM_TRACKER_BYTES: usize = 112;
const MEM_TRACKER_ROOT_CX_OFF: usize = 8;
const SCOPE_INPUT_ROWS_OFF: usize = 4016;
const DERIVED_BUILD_AM_STATE_OFF: usize = 320;
const DERIVED_BUILD_MEM_OFF: usize = 344;

#[repr(C)]
struct CPlanSnapshotPrefix {
    _pad0: [u8; 84],
    npartitions: c_int,
    partitions: *const CSiftPartitionEntry,
}
const _: () = assert!(core::mem::offset_of!(CPlanSnapshotPrefix, npartitions) == 84);
const _: () = assert!(core::mem::offset_of!(CPlanSnapshotPrefix, partitions) == 88);

use crate::f2d_storage_ffi::stor_pg::sift_derived_proj_spec;
unsafe extern "C" {

    fn ConditionalLockRelation(rel: *mut c_void, lockmode: c_int) -> bool;
    fn ConditionalLockRelationOid(relid: u32, lockmode: c_int) -> bool;
}
#[allow(unused_imports)]
use crate::pg::externs::UnlockRelation;
#[allow(unused_imports)]
use crate::pg::externs::sift_fsm_scanned_here;

use crate::f2::preagg::common::UnlockRelationOid;
use crate::f2::preagg::common::index_close;
use crate::pg::externs::{relation_close, table_close, try_relation_open};

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> CColMetaPageData {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::preagg::pod_cast(
            crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::sift_col_meta_read(rel),
        )
    }
}

#[inline]
unsafe fn sift_horizon_read_guard(rel: *mut c_void) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime::sift_horizon_read_guard(rel) }
}

#[inline]
unsafe fn sift_mem_init(
    m: *mut c_void,
    name: *const c_char,
    parent: *mut c_void,
    strict: bool,
    budget: c_int,
    num: c_int,
    den: c_int,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::r3_core_ffi::crt::runtime_ext::sift_mem_init(
            m.cast(),
            name,
            parent,
            strict,
            budget,
            num,
            den,
        )
    }
}

#[inline]
unsafe fn sift_f2_progress_parts(index: *mut c_void, total: u64, done: c_int) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::manifest::prog_vm_rt::sift_f2_progress_parts(index, total, done) }
}

use crate::core_runtime::spool_ffi::sift_spool_close;

/// Reclaims pending FSM blocks on `index` (`sift_host_derived_reclaim_pending`).
pub unsafe extern "C" fn sift_host_derived_reclaim_pending(index: *mut c_void) -> u64 {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if !sift_maint_standby_streams()
            && !sift_fsm_scanned_here(index)
            && ConditionalLockRelation(index, ACCESS_EXCLUSIVE_LOCK)
        {
            if !sift_horizon_vacuum_reading(index) && !sift_maint_standby_streams() {
                let _ = sift_fsm_reclaim_exclusive(index, true);
            }
            UnlockRelation(index, ACCESS_EXCLUSIVE_LOCK);
        } else {
            sift_fsm_reclaim_maintenance(index);
        }
        sift_fsm_reusable_blocks(index)
    }
}

#[repr(C)]
struct MoveTailCtx {
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    next: *mut SiftDerivedLedger,
    parts: *const *const c_void,
    nparts: c_int,
    cut: u32,
    span_cut: u32,
    hw: u32,
    max_dir: u32,
    reusable: u64,
    guard: *mut c_void,
    prev_meta: *mut c_void,
    moved: bool,
}

unsafe extern "C" fn move_tail_body(arg: *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let c = &mut *arg.cast::<MoveTailCtx>();
        c.moved = sift_rs_derived_move_tail_attempts(
            c.index,
            c.previous,
            c.next,
            c.parts.cast_mut(),
            c.nparts,
            c.cut,
            c.span_cut,
            c.hw,
            c.max_dir,
            c.reusable,
            c.guard,
        );
    }
}

unsafe extern "C" fn move_tail_catch(arg: *mut c_void) {
    // SAFETY: restores `fsm_meta_move` before rethrow.
    unsafe {
        let c = &*arg.cast::<MoveTailCtx>();
        let _ = sift_fsm_meta_move_set(c.prev_meta);
    }
}

/// Runs `sift_rs_derived_move_tail_attempts` with `sift_fsm_meta_move_set` guarded.
pub unsafe extern "C" fn sift_host_derived_try_move_tail_loop(
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    next: *mut SiftDerivedLedger,
    parts: *const *const c_void,
    nparts: c_int,
    cut: u32,
    span_cut: u32,
    hw: u32,
    max_dir: u32,
    reusable: u64,
    guard: *mut c_void,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let prev_meta = sift_fsm_meta_move_set(index);
        let mut ctx = MoveTailCtx {
            index,
            previous,
            next,
            parts,
            nparts,
            cut,
            span_cut,
            hw,
            max_dir,
            reusable,
            guard,
            prev_meta,
            moved: false,
        };
        sift_host_derived_run_with_try(move_tail_body, move_tail_catch, (&raw mut ctx).cast());
        let _ = sift_fsm_meta_move_set(prev_meta);
        ctx.moved
    }
}

#[repr(C)]
struct ReadyTailCtx {
    relocate: unsafe extern "C" fn(*mut c_void, *const SiftDerivedLedger, *mut c_void, u64) -> bool,
    index: *mut c_void,
    previous: *const SiftDerivedLedger,
    guard: *mut c_void,
    skip_gen_from: u64,
    moved: bool,
}

unsafe extern "C" fn ready_tail_body(arg: *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let c = &mut *arg.cast::<ReadyTailCtx>();
        c.moved = (c.relocate)(c.index, c.previous, c.guard, c.skip_gen_from);
    }
}

unsafe extern "C" fn ready_tail_catch(arg: *mut c_void) {
    // SAFETY: runs inside PG_CATCH before rethrow.
    unsafe {
        let c = &*arg.cast::<ReadyTailCtx>();
        let armed = *c.guard.cast::<u8>().add(GUARD_ARMED_OFF).cast::<bool>();
        sift_uncommitted_guard_finish(c.guard.cast(), !armed);
    }
}

/// Attempts ready-state tail relocation (`sift_host_derived_move_ready_tail`).
pub unsafe extern "C" fn sift_host_derived_move_ready_tail(
    index: *mut c_void,
    skip_gen_from: u64,
    has_relocate_out: *mut bool,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let ops = sift_derived_ops(index);
        let relocate = (*ops).relocate_tail;
        *has_relocate_out = relocate.is_some();
        let Some(relocate_fn) = relocate else {
            return false;
        };
        let meta = sift_col_meta_read(index);
        let mut previous = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        sift_derived_previous(index, (&raw const meta).cast(), &mut previous);
        let mut moved = false;
        if previous.header.derived_state == SIFT_DERIVED_READY {
            let mut guard_buf = [0u64; UNCOMMITTED_GUARD_BYTES / 8];
            let guard = guard_buf.as_mut_ptr().cast::<c_void>();
            sift_uncommitted_guard_init(guard.cast(), index);
            let mut ctx = ReadyTailCtx {
                relocate: relocate_fn,
                index,
                previous: &previous,
                guard,
                skip_gen_from,
                moved: false,
            };
            sift_host_derived_run_with_try(
                ready_tail_body,
                ready_tail_catch,
                (&raw mut ctx).cast(),
            );
            moved = ctx.moved;
            if !moved {
                sift_uncommitted_guard_abort_quiet(guard.cast());
            }
        }
        if !previous.input.is_null() {
            sift_spool_close(previous.input);
        }
        moved
    }
}

#[repr(C)]
struct RehomeCtx {
    index: *mut c_void,
    cut: u32,
    prev_meta: *mut c_void,
    moved: u32,
}

unsafe extern "C" fn rehome_body(arg: *mut c_void) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let c = &mut *arg.cast::<RehomeCtx>();
        c.moved = sift_fsm_rehome_lists(c.index, c.cut);
    }
}

unsafe extern "C" fn rehome_catch(arg: *mut c_void) {
    // SAFETY: restores `fsm_meta_move` before rethrow.
    unsafe {
        let c = &*arg.cast::<RehomeCtx>();
        let _ = sift_fsm_meta_move_set(c.prev_meta);
    }
}

/// Rehomes FSM meta slabs below `cut` (`sift_host_derived_rehome_meta_slabs_pg`).
pub unsafe extern "C" fn sift_host_derived_rehome_meta_slabs_pg(
    index: *mut c_void,
    cut: u32,
    _hw: u32,
    pinned: bool,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let used = sift_fsm_meta_used_from(index, cut);
        let mut shortage = sift_fsm_meta_short_below(index, cut, true);
        let mut adopted = false;
        let mut moved = 0u32;
        if (shortage == 0 && used == 0) || pinned {
            return false;
        }
        while shortage > 0 {
            let _ = sift_fsm_slab_room_below(index, cut);
            let left = sift_fsm_meta_short_below(index, cut, true);
            if left >= shortage {
                if sift_fsm_meta_short_below(index, cut, false) > 0 {
                    return adopted;
                }
                break;
            }
            adopted = true;
            shortage = left;
        }
        if used > 0 {
            let prev_meta = sift_fsm_meta_move_set(index);
            let mut ctx = RehomeCtx {
                index,
                cut,
                prev_meta,
                moved: 0,
            };
            sift_host_derived_run_with_try(rehome_body, rehome_catch, (&raw mut ctx).cast());
            let _ = sift_fsm_meta_move_set(prev_meta);
            moved = ctx.moved;
        }
        adopted || moved > 0
    }
}

/// Prepares projection layout for check (`sift_host_derived_check_proj_begin`).
pub unsafe extern "C" fn sift_host_derived_check_proj_begin(
    heap: *mut c_void,
    index: *mut c_void,
    layout_out: *mut *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut base = sift_derived_bind(heap, index);
        if base.rel.is_null() {
            sift_host_derived_corrupt(
                index,
                c"The derived projection has no covering base relation.".as_ptr(),
            );
        }
        let cols = sift_proj_columns_of_store(base.rel, base.store.cast());
        let mut spec = [0u32; PROJ_SPEC_BYTES / 4];
        let layout = host_alloc_bytes(PROJ_PART_SPEC_BYTES, true).cast::<c_void>();
        if !sift_derived_proj_spec(
            index,
            (&raw const base).cast(),
            (&raw const cols).cast(),
            spec.as_mut_ptr().cast(),
            false,
        ) {
            sift_derived_base_close(&mut base, heap);
            sift_host_derived_corrupt(
                index,
                c"The derived projection definition does not match its base relation.".as_ptr(),
            );
        }
        sift_proj_part_spec(
            base.store.cast(),
            spec.as_ptr().cast(),
            (&raw const cols).cast(),
            layout,
        );
        sift_derived_base_close(&mut base, heap);
        *layout_out = layout;
    }
}

/// Verifies a scope part during check (`sift_host_derived_check_scope_part`).
pub unsafe extern "C" fn sift_host_derived_check_scope_part(
    heap: *mut c_void,
    index: *mut c_void,
    part: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let scope = host_alloc_bytes(SCOPE_META_BYTES, true).cast::<c_void>();
        if !sift_f2_scope_open_part(index, part, scope, 0) {
            sift_host_free(scope);
            sift_host_derived_corrupt(
                index,
                c"The scope summary of the derived index is damaged.".as_ptr(),
            );
        }
        let absorbed_len = *scope
            .cast::<u8>()
            .add(SCOPE_META_ABSORBED_LEN_OFF)
            .cast::<u64>();
        if absorbed_len > 0 {
            let mut base = sift_derived_bind(heap, index);
            if base.rel.is_null() {
                sift_host_free(scope);
                sift_host_derived_corrupt(
                    index,
                    c"The scope summary leaves out deleted rows of a base relation it has no more."
                        .as_ptr(),
                );
            }
            sift_f2s_absorbed_verify(index, base.rel, scope);
            sift_derived_base_close(&mut base, heap);
        }
        sift_scope_meta_close(scope.cast());
        sift_host_free(scope);
    }
}

/// Populates inspection metadata (`sift_host_derived_inspect_meta_info`).
pub unsafe extern "C" fn sift_host_derived_inspect_meta_info(
    index: *mut c_void,
    meta: *const c_void,
    base: *const c_void,
    ledger: *const SiftDerivedLedger,
    state: u8,
    out: *mut CInspectMetaInfo,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        ptr::write_bytes(out, 0, 1);
        let m = &*meta.cast::<CColMetaPageData>();
        let o = &mut *out;
        o.derived_links = m.nderived_links;
        o.is_scope = sift_host_derived_check_kind(index) == SIFT_AM_SCOPE;
        o.granule_rows = sift_f2_granule_rows().max(1) as u64;
        o.has_lookup_opt = sift_host_derived_index_has_lookup(index);
        if !base.is_null() {
            let b = &*base.cast::<CDerivedBase>();
            if !b.rel.is_null() {
                let bmeta = sift_col_meta_read(b.rel);
                let guarded = sift_horizon_read_guard(b.rel);
                let plan = sift_plan_cache_get(b.rel, sift_f2c_current_mem_ctx());
                o.base_npartitions = bmeta.npartitions;
                o.base_total_rows = bmeta.total_rows;
                o.base_manifest_ver = bmeta.manifest_version;
                if state == SIFT_DERIVED_READY
                    && !ledger.is_null()
                    && (*ledger).header.synced_base_manifest_version > 0
                    && (*ledger).resume.src_gen == 0
                {
                    o.obs_synced_ver = sift_maint_rel_obs_synced_ver(
                        sift_host_derived_my_db_id(),
                        sift_host_derived_rel_oid(index),
                        sift_host_derived_rel_relnumber(index),
                        sift_host_derived_rel_relnumber(b.rel),
                    );
                }
                for i in 0..((*plan).npartitions as usize) {
                    if ((*(*plan).partitions.add(i)).flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                        o.has_base_col_delta = true;
                        break;
                    }
                }
                sift_horizon_read_unguard(b.rel, guarded);
            }
        }
    }
}

/// Begins scope snapshot for a derived build (`sift_host_derived_scope_snapshot_begin`).
pub unsafe extern "C" fn sift_host_derived_scope_snapshot_begin(
    base_rel: *mut c_void,
    index: *mut c_void,
    info: *const c_void,
    build: *mut c_void,
    synced_ver_out: *mut u64,
    consumer_out: *mut c_int,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mem = host_alloc_bytes(MEM_TRACKER_BYTES, true).cast::<c_void>();
        *build
            .cast::<u8>()
            .add(DERIVED_BUILD_MEM_OFF)
            .cast::<*mut c_void>() = mem;
        sift_mem_init(
            mem,
            c"scope_manifest".as_ptr(),
            sift_f2c_current_mem_ctx(),
            true,
            SIFT_BUDGET_MAINT_MEM,
            1,
            1,
        );
        *consumer_out = sift_f2s_lineage_consumer_begin(base_rel, sift_host_derived_rel_oid(index));
        let root_cx = *mem
            .cast::<u8>()
            .add(MEM_TRACKER_ROOT_CX_OFF)
            .cast::<*mut c_void>();
        let old = MemoryContextSwitchTo(root_cx);
        let input = sift_f2s_snapshot(base_rel, synced_ver_out);
        sift_f2s_lineage_consumer_set_version(*consumer_out, *synced_ver_out);
        *build
            .cast::<u8>()
            .add(DERIVED_BUILD_AM_STATE_OFF)
            .cast::<*mut c_void>() = input;
        let _ = sift_mem_used(mem.cast());
        let _ = MemoryContextSwitchTo(old);
        if !info.is_null() {
            let rows = *input.cast::<u8>().add(SCOPE_INPUT_ROWS_OFF).cast::<i64>();
            if rows > 0 {
                sift_f2_progress_parts(index, rows as u64, 0);
            }
        }
    }
}

/// Records refresh telemetry and finishes bridge pin (`sift_host_derived_refresh_finish_obs`).
pub unsafe extern "C" fn sift_host_derived_refresh_finish_obs(
    index: *mut c_void,
    base_rel: *mut c_void,
    _info: *const c_void,
    populate: bool,
    changed: bool,
    is_scope: bool,
    step_done: bool,
    step_active_run: bool,
    derived_state: u8,
    synced_ver: u64,
    written_bytes: u64,
    reused_batches: u64,
    rebuilt_batches: u64,
    eff_trigger: c_int,
    start_ts: i64,
    bridge_pin: c_int,
    has_io: bool,
    io_snap: *const c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_host_derived_log_io_debug(has_io, io_snap);
        sift_f2s_bridge_build_end(bridge_pin, changed && !sift_index_ready(index));
        if changed && !base_rel.is_null() && is_scope {
            sift_f2s_bridge_prune_shm(base_rel);
        }
        let db = sift_host_derived_my_db_id();
        let idx_oid = sift_host_derived_rel_oid(index);
        if populate
            && !base_rel.is_null()
            && derived_state == SIFT_DERIVED_READY
            && synced_ver > 0
            && step_done
        {
            sift_maint_rel_obs_note_synced(
                db,
                idx_oid,
                sift_host_derived_rel_relnumber(index),
                sift_host_derived_rel_relnumber(base_rel),
                synced_ver,
            );
        }
        if step_active_run {
            let now = sift_host_derived_now_and_io(ptr::null_mut());
            let ms = ((now - start_ts) / 1000).max(0) as u64;
            sift_maint_rel_obs_note_run(
                db,
                idx_oid,
                written_bytes,
                ms,
                reused_batches,
                rebuilt_batches,
                eff_trigger as u32,
            );
        }
    }
}

/// Acquires locks for `wants_restart` (`sift_host_derived_wants_restart_open`).
pub unsafe extern "C" fn sift_host_derived_wants_restart_open(
    index: *mut c_void,
    heap_out: *mut *mut c_void,
    locks_out: *mut *mut c_void,
    heapoid_out: *mut u32,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let heapoid = sift_host_derived_index_heap_oid(index);
        let mut locks: *mut c_void = ptr::null_mut();
        *heapoid_out = heapoid;
        *heap_out = ptr::null_mut();
        *locks_out = ptr::null_mut();
        if !ConditionalLockRelationOid(heapoid, ACCESS_SHARE_LOCK) {
            return false;
        }
        let heap = try_relation_open(heapoid, NO_LOCK);
        if heap.is_null() {
            UnlockRelationOid(heapoid, ACCESS_SHARE_LOCK);
            return false;
        }
        if !sift_derived_lock_inputs(heap, index, &mut locks) {
            sift_f2s_scope_tables_unlock(locks);
            relation_close(heap, NO_LOCK);
            UnlockRelationOid(heapoid, ACCESS_SHARE_LOCK);
            return false;
        }
        *heap_out = heap;
        *locks_out = locks;
        true
    }
}

/// Releases locks from `wants_restart` (`sift_host_derived_wants_restart_close`).
pub unsafe extern "C" fn sift_host_derived_wants_restart_close(
    heap: *mut c_void,
    locks: *mut c_void,
    heapoid: u32,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_f2s_scope_tables_unlock(locks);
        relation_close(heap, NO_LOCK);
        UnlockRelationOid(heapoid, ACCESS_SHARE_LOCK);
    }
}

/// Closes a maintenance step and records history (`sift_host_derived_step_close`).
pub unsafe extern "C" fn sift_host_derived_step_close(
    open: *const CStepOpen,
    base_buf: *mut c_void,
    step: c_int,
    start_ts: i64,
    wal_before: u64,
    fresh_tail: bool,
    have_meta_after: bool,
    meta_after_buf: *const c_void,
    blocks_after_out: *mut u32,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let o = &*open;
        let blocks_after = sift_host_derived_rel_nblocks(o.index);
        let m_after = if have_meta_after {
            *meta_after_buf.cast::<CColMetaPageData>()
        } else {
            sift_col_meta_read(o.index)
        };
        let shrink_blocked = if fresh_tail && m_after.shrink_blocked == 0 {
            0u16
        } else {
            sift_fsm_shrink_block(o.index, m_after.shrink_blocked) as u16
        };
        if !blocks_after_out.is_null() {
            *blocks_after_out = blocks_after;
        }
        let wal_now = sift_host_derived_wal_bytes();
        let wal_delta = wal_now.saturating_sub(wal_before) as i64;
        let trig = if !sift_maint_step_active() {
            SIFT_DTRIG_MANUAL
        } else {
            SIFT_DTRIG_NONE
        };
        sift_maint_history_note_step(
            sift_host_derived_my_db_id(),
            sift_host_derived_rel_oid(o.index),
            SIFT_MK_DERIVED_REFRESH as u32,
            SIFT_TIER_P2 as u32,
            step as u32,
            trig as u32,
            SIFT_MHIST_HAS_BLOCKS as u8,
            start_ts,
            0,
            wal_delta,
            i64::from(o.blocks_before),
            i64::from(blocks_after),
            shrink_blocked,
            0,
        );
        index_close(o.index, SHARE_UPDATE_EXCLUSIVE_LOCK);
        sift_derived_base_close(base_buf.cast(), o.heap);
        sift_f2s_scope_tables_unlock(o.locks);
        table_close(o.heap, ACCESS_SHARE_LOCK);
    }
}

/// Captures derived identity hashes (`sift_derived_capture_identity`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_capture_identity(
    heap: *mut c_void,
    index: *mut c_void,
    base_schema_hash: *mut u32,
    spec_hash: *mut u32,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if !sift_host_derived_rel_is_index(index) {
            return false;
        }
        let mut base = sift_derived_bind(heap, index);
        if base.rel.is_null() {
            return false;
        }
        let id = sift_derived_identity(&base, index);
        sift_derived_base_close(&mut base, heap);
        *base_schema_hash = id.base_schema_hash;
        *spec_hash = id.spec_hash;
        true
    }
}

/// Advances a ready derived ledger header's identity hashes after rename (`sift_derived_rekey`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_rekey(
    heap: *mut c_void,
    index: *mut c_void,
    old_base_schema_hash: u32,
    old_spec_hash: u32,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if !sift_host_derived_rel_is_index(index) {
            return;
        }
        let mut base = sift_derived_bind(heap, index);
        if base.rel.is_null() {
            return;
        }
        let new_id = sift_derived_identity(&base, index);
        sift_derived_base_close(&mut base, heap);
        if new_id.base_schema_hash == old_base_schema_hash && new_id.spec_hash == old_spec_hash {
            return;
        }
        let mut old_id = new_id;
        old_id.base_schema_hash = old_base_schema_hash;
        old_id.spec_hash = old_spec_hash;
        let meta = sift_col_meta_read(index);
        if meta.derived_link_blk == INVALID_BLOCK_NUMBER {
            return;
        }
        let mut prev = MaybeUninit::<SiftDerivedLedger>::zeroed().assume_init();
        sift_derived_ledger_read(index, (&raw const meta).cast(), &mut prev, false);
        if prev.header.derived_state == SIFT_DERIVED_READY
            && sift_derived_same_base(&prev.header, &old_id)
        {
            let mut next = prev;
            next.header.base_schema_hash = new_id.base_schema_hash;
            next.header.spec_hash = new_id.spec_hash;
            let mut guard_buf = [0u64; UNCOMMITTED_GUARD_BYTES / 8];
            let guard = guard_buf.as_mut_ptr().cast::<c_void>();
            sift_uncommitted_guard_init(guard.cast(), index);
            sift_derived_ledger_write(index, &next, &prev, guard);
            sift_uncommitted_guard_finish(guard.cast(), false);
        }
        if !prev.records.is_null() {
            sift_host_free(prev.records.cast());
            sift_host_free(prev.blocks.cast());
        }
        if !prev.epochs.is_null() {
            sift_host_free(prev.epochs.cast());
        }
        let _ = size_of::<CColMetaPageData>();
    }
}
