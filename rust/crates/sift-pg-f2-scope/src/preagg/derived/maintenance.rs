use crate::f2::preagg::pdl::derived_am::sift_derived_ops;
use crate::f2::preagg::pdl::derived_bind::{
    sift_derived_base_close, sift_derived_bind, sift_derived_identity,
};
use crate::f2::preagg::pdl::derived_run::{
    sift_host_derived_check_kind, sift_host_derived_corrupt, sift_host_derived_index_has_lookup,
    sift_host_derived_index_heap_oid, sift_host_derived_log_io_debug, sift_host_derived_my_db_id,
    sift_host_derived_now_and_io, sift_host_derived_rel_is_index, sift_host_derived_rel_nblocks,
    sift_host_derived_rel_oid, sift_host_derived_rel_relnumber, sift_host_derived_run_with_try,
    sift_host_derived_wal_bytes,
};
use crate::f2::preagg::pdl::preagg::sift_f2c_current_mem_ctx;
use crate::f2::scope::store::bridge_rt::{
    sift_f2s_bridge_build_end, sift_f2s_bridge_prune_shm, sift_f2s_lineage_consumer_begin,
    sift_f2s_lineage_consumer_set_version,
};
use crate::f2::scope::store::cow::api::sift_f2_scope_open_part;
use crate::f2::scope::store::cur_rt::{sift_derived_lock_inputs, sift_f2s_scope_tables_unlock};
use crate::f2::scope::store::ops_api::sift_f2s_absorbed_verify;
use crate::f2::scope::store::storage_api::sift_f2s_snapshot;
use crate::host::{
    sift_fsm_meta_short_below, sift_fsm_meta_used_from, sift_fsm_reclaim_exclusive,
    sift_fsm_reclaim_maintenance, sift_fsm_rehome_lists, sift_fsm_reusable_blocks,
    sift_fsm_shrink_block, sift_fsm_slab_room_below, sift_maint_step_active,
};
#[inline]
unsafe fn sift_plan_cache_get(
    rel: *mut sift_abi::HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const CPlanSnapshotPrefix {
    unsafe { (crate::host::sift_plan_cache_get(rel, mcxt)).cast() }
}
use crate::abi::consts::{
    ACCESS_EXCLUSIVE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK, SIFT_BUDGET_MAINT_MEM,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_TIER_P2,
};
use crate::c::sift_host_free;
use crate::f2::consts::{DERIVED_REFRESH_KIND, NO_DERIVED_TRIGGER};
use crate::f2::cube::route_api::object::sift_scope_meta_close;
use crate::f2::preagg::common::{
    ACCESS_SHARE_LOCK, NO_LOCK, SIFT_AM_SCOPE, SIFT_DERIVED_READY, SIFT_DTRIG_MANUAL,
};
use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2::preagg::part::sift_r3_rb_granule_rows as sift_f2_granule_rows;
use crate::f2::preagg::part::sift_r3_trk_index_ready as sift_index_ready;
use crate::f2::preagg::proj_build::{sift_proj_columns_of_store, sift_proj_part_spec};
use crate::host::{
    SiftMaintHistoryNoteStepArgs, host_alloc_bytes, sift_fsm_meta_move_set,
    sift_horizon_read_unguard, sift_horizon_vacuum_reading, sift_maint_history_note_step,
    sift_maint_rel_obs_note_run, sift_maint_rel_obs_note_synced, sift_maint_rel_obs_synced_ver,
    sift_maint_standby_streams, sift_mem_used, sift_uncommitted_guard_abort_quiet,
    sift_uncommitted_guard_finish, sift_uncommitted_guard_init,
};
use crate::preagg::api::abi::{CColMetaPageData, CDerivedBase};
use crate::preagg::derived::abi::SiftDerivedLedger;
use crate::preagg::derived::demand::sift_derived_same_base;
use crate::preagg::derived_ledger_api::epochs::{
    sift_derived_ledger_read, sift_derived_ledger_write, sift_derived_previous,
};
use crate::preagg::derived_maint_api::inspect::CInspectMetaInfo;
use crate::preagg::derived_maint_api::step::CStepOpen;
use crate::preagg::derived_maint_api::tail::{
    SiftRsDerivedMoveTailAttemptsArgs, sift_rs_derived_move_tail_attempts,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
const HISTORY_HAS_BLOCKS: u32 = 2;
use crate::f2::preagg::common::{GUARD_ARMED_OFF, UNCOMMITTED_GUARD_BYTES};
const PROJ_SPEC_BYTES: usize = 268;
const PROJ_PART_SPEC_BYTES: usize = 2536;
use crate::f2::consts::SCOPE_META_BYTES;
const SCOPE_META_ABSORBED_LEN_OFF: usize = 22224;
const MEM_TRACKER_BYTES: usize = 112;
const MEM_TRACKER_ROOT_CX_OFF: usize = 8;
const SCOPE_INPUT_ROWS_OFF: usize = 4016;
const DERIVED_BUILD_AM_STATE_OFF: usize = 320;
const DERIVED_BUILD_MEM_OFF: usize = 344;
use sift_pg_f2_storage::storage::col_delta::CPlanSnapshotPrefix;
const _: () = assert!(core::mem::offset_of!(CPlanSnapshotPrefix, npartitions) == 84);
const _: () = assert!(core::mem::offset_of!(CPlanSnapshotPrefix, partitions) == 88);
use crate::host::sift_derived_proj_spec;
unsafe extern "C" {
    fn ConditionalLockRelation(rel: *mut sift_abi::HostRel, lockmode: c_int) -> bool;
    fn ConditionalLockRelationOid(relid: u32, lockmode: c_int) -> bool;
}
use crate::f2::preagg::api::synopsis_kll::sift_horizon_read_guard;
use crate::f2::preagg::common::{UnlockRelationOid, index_close};
use crate::f2::preagg::derived_run::sift_col_meta_read;
use crate::pg::externs::{
    UnlockRelation, relation_close, sift_fsm_scanned_here, table_close, try_relation_open,
};
#[inline]
unsafe fn sift_mem_init(
    m: *mut sift_abi::HostMemTracker,
    name: *const c_char,
    parent: *mut sift_abi::HostMemCtx,
    strict: bool,
    budget: c_int,
    num: c_int,
    den: c_int,
) {
    unsafe { crate::host::sift_mem_init(m.cast(), name, parent, strict, budget, num, den) }
}
use crate::host::sift_f2_progress_parts;
use sift_pg_core::sys::runtime::spool::sift_spool_close;
pub unsafe fn sift_host_derived_reclaim_pending(index: *mut sift_abi::HostRel) -> u64 {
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
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    next: *mut SiftDerivedLedger,
    parts: *const *const sift_pg_col::host::types::CSiftPart,
    nparts: c_int,
    cut: u32,
    span_cut: u32,
    hw: u32,
    max_dir: u32,
    reusable: u64,
    guard: *mut sift_abi::HostBuildGuard,
    prev_meta: *mut c_void,
    moved: bool,
}
unsafe fn move_tail_body(arg: *mut c_void) {
    unsafe {
        let c = &mut *arg.cast::<MoveTailCtx>();
        c.moved = sift_rs_derived_move_tail_attempts(SiftRsDerivedMoveTailAttemptsArgs {
            index: c.index,
            previous: c.previous,
            next: c.next,
            parts: c.parts.cast_mut(),
            nparts: c.nparts,
            cut: c.cut,
            span_cut: c.span_cut,
            hw: c.hw,
            max_dir: c.max_dir,
            reusable: c.reusable,
            guard: c.guard,
        });
    }
}
unsafe fn move_tail_catch(arg: *mut c_void) {
    unsafe {
        let c = &*arg.cast::<MoveTailCtx>();
        let _ = sift_fsm_meta_move_set(c.prev_meta.cast());
    }
}
#[derive(Debug)]
pub struct SiftHostDerivedTryMoveTailLoopArgs<'a0> {
    pub index: *mut sift_abi::HostRel,
    pub previous: *const SiftDerivedLedger,
    pub next: &'a0 mut SiftDerivedLedger,
    pub parts: *const *const sift_pg_col::host::types::CSiftPart,
    pub nparts: c_int,
    pub cut: u32,
    pub span_cut: u32,
    pub hw: u32,
    pub max_dir: u32,
    pub reusable: u64,
    pub guard: *mut sift_abi::HostBuildGuard,
}
pub unsafe fn sift_host_derived_try_move_tail_loop(
    SiftHostDerivedTryMoveTailLoopArgs {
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
    }: SiftHostDerivedTryMoveTailLoopArgs<'_>,
) -> bool {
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
            prev_meta: prev_meta.cast(),
            moved: false,
        };
        sift_host_derived_run_with_try(move_tail_body, move_tail_catch, (&raw mut ctx).cast());
        let _ = sift_fsm_meta_move_set(prev_meta.cast());
        ctx.moved
    }
}
#[repr(C)]
struct ReadyTailCtx {
    relocate: unsafe extern "C" fn(*mut c_void, *const SiftDerivedLedger, *mut c_void, u64) -> bool,
    index: *mut sift_abi::HostRel,
    previous: *const SiftDerivedLedger,
    guard: *mut c_void,
    skip_gen_from: u64,
    moved: bool,
}
unsafe fn ready_tail_body(arg: *mut c_void) {
    unsafe {
        let c = &mut *arg.cast::<ReadyTailCtx>();
        c.moved = (c.relocate)(c.index.cast(), c.previous, c.guard, c.skip_gen_from);
    }
}
unsafe fn ready_tail_catch(arg: *mut c_void) {
    unsafe {
        let c = &*arg.cast::<ReadyTailCtx>();
        let armed = *c.guard.byte_add(GUARD_ARMED_OFF).cast::<bool>();
        sift_uncommitted_guard_finish(c.guard.cast(), !armed);
    }
}
pub unsafe fn sift_host_derived_move_ready_tail(
    index: *mut sift_abi::HostRel,
    skip_gen_from: u64,
    has_relocate_out: &mut bool,
) -> bool {
    unsafe {
        let ops = sift_derived_ops(index);
        let relocate = (*ops).relocate_tail;
        *has_relocate_out = relocate.is_some();
        let Some(relocate_fn) = relocate else {
            return false;
        };
        let meta = sift_col_meta_read(index);
        let mut previous = SiftDerivedLedger::default();
        sift_derived_previous(index, (&raw const meta).cast(), &mut previous);
        let mut moved = false;
        if previous.header.derived_state == SIFT_DERIVED_READY {
            let mut guard_buf = [0u64; UNCOMMITTED_GUARD_BYTES / 8];
            let guard = guard_buf.as_mut_ptr().cast::<u8>();
            sift_uncommitted_guard_init(guard.cast(), index);
            let mut ctx = ReadyTailCtx {
                relocate: relocate_fn,
                index,
                previous: &previous,
                guard: guard.cast(),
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
            sift_spool_close(previous.input.cast());
        }
        moved
    }
}
#[repr(C)]
struct RehomeCtx {
    index: *mut sift_abi::HostRel,
    cut: u32,
    prev_meta: *mut c_void,
    moved: u32,
}
unsafe fn rehome_body(arg: *mut c_void) {
    unsafe {
        let c = &mut *arg.cast::<RehomeCtx>();
        c.moved = sift_fsm_rehome_lists(c.index, c.cut);
    }
}
unsafe fn rehome_catch(arg: *mut c_void) {
    unsafe {
        let c = &*arg.cast::<RehomeCtx>();
        let _ = sift_fsm_meta_move_set(c.prev_meta.cast());
    }
}
pub unsafe fn sift_host_derived_rehome_meta_slabs_pg(
    index: *mut sift_abi::HostRel,
    cut: u32,
    _hw: u32,
    pinned: bool,
) -> bool {
    unsafe {
        let used = sift_fsm_meta_used_from(index, cut);
        let mut shortage = sift_fsm_meta_short_below(index, cut, true);
        let (mut adopted, mut moved) = (false, 0u32);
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
                prev_meta: prev_meta.cast(),
                moved: 0,
            };
            sift_host_derived_run_with_try(rehome_body, rehome_catch, (&raw mut ctx).cast());
            let _ = sift_fsm_meta_move_set(prev_meta.cast());
            moved = ctx.moved;
        }
        adopted || moved > 0
    }
}
pub unsafe fn sift_host_derived_check_proj_begin(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    layout_out: &mut *mut c_void,
) {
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
        let layout = host_alloc_bytes(PROJ_PART_SPEC_BYTES, true).cast::<u8>();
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
            layout.cast(),
        );
        sift_derived_base_close(&mut base, heap);
        *layout_out = layout.cast();
    }
}
pub unsafe fn sift_host_derived_check_scope_part(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) {
    unsafe {
        let scope = host_alloc_bytes(SCOPE_META_BYTES, true).cast::<u8>();
        if !sift_f2_scope_open_part(index, part, scope.cast(), 0) {
            sift_host_free(scope);
            sift_host_derived_corrupt(
                index,
                c"The scope summary of the derived index is damaged.".as_ptr(),
            );
        }
        let absorbed_len = *scope.byte_add(SCOPE_META_ABSORBED_LEN_OFF).cast::<u64>();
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
            sift_f2s_absorbed_verify(index, base.rel.cast(), scope.cast());
            sift_derived_base_close(&mut base, heap);
        }
        sift_scope_meta_close(scope.cast());
        sift_host_free(scope);
    }
}
pub unsafe fn sift_host_derived_inspect_meta_info(
    index: *mut sift_abi::HostRel,
    meta: *const CColMetaPageData,
    base: *const CDerivedBase,
    ledger: *const SiftDerivedLedger,
    state: u8,
    out: &mut CInspectMetaInfo,
) {
    unsafe {
        ptr::write_bytes(out, 0, 1);
        let m = &*meta;
        let o = &mut *out;
        o.derived_links = m.nderived_links;
        o.is_scope = sift_host_derived_check_kind(index) == SIFT_AM_SCOPE;
        o.granule_rows = sift_f2_granule_rows().max(1) as u64;
        o.has_lookup_opt = sift_host_derived_index_has_lookup(index);
        if !base.is_null() {
            let b = &*base;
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
pub unsafe fn sift_host_derived_scope_snapshot_begin(
    base_rel: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    info: *const sift_abi::PgIndexInfo,
    build: *mut c_void,
    synced_ver_out: &mut u64,
    consumer_out: &mut c_int,
) {
    unsafe {
        let mem = host_alloc_bytes(MEM_TRACKER_BYTES, true).cast();
        *build.byte_add(DERIVED_BUILD_MEM_OFF).cast::<*mut c_void>() = mem;
        sift_mem_init(
            mem.cast(),
            c"scope_manifest".as_ptr(),
            sift_f2c_current_mem_ctx(),
            true,
            SIFT_BUDGET_MAINT_MEM,
            1,
            1,
        );
        *consumer_out = sift_f2s_lineage_consumer_begin(base_rel, sift_host_derived_rel_oid(index));
        let root_cx = *mem.byte_add(MEM_TRACKER_ROOT_CX_OFF).cast::<*mut c_void>();
        let old = MemoryContextSwitchTo(root_cx.cast());
        let input = sift_f2s_snapshot(base_rel, synced_ver_out);
        sift_f2s_lineage_consumer_set_version(*consumer_out, *synced_ver_out);
        *build
            .byte_add(DERIVED_BUILD_AM_STATE_OFF)
            .cast::<*mut c_void>() = input;
        let _ = sift_mem_used(mem.cast());
        let _ = MemoryContextSwitchTo(old);
        if !info.is_null() {
            let rows = *input.byte_add(SCOPE_INPUT_ROWS_OFF).cast::<i64>();
            if rows > 0 {
                sift_f2_progress_parts(index, rows as u64, 0);
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftHostDerivedRefreshFinishObsArgs {
    pub index: *mut sift_abi::HostRel,
    pub base_rel: *mut sift_abi::HostRel,
    pub _info: *const c_void,
    pub populate: bool,
    pub changed: bool,
    pub is_scope: bool,
    pub step_done: bool,
    pub step_active_run: bool,
    pub derived_state: u8,
    pub synced_ver: u64,
    pub written_bytes: u64,
    pub reused_batches: u64,
    pub rebuilt_batches: u64,
    pub eff_trigger: c_int,
    pub start_ts: i64,
    pub bridge_pin: c_int,
    pub has_io: bool,
    pub io_snap: *const c_void,
}
pub unsafe fn sift_host_derived_refresh_finish_obs(
    SiftHostDerivedRefreshFinishObsArgs {
        index,
        base_rel,
        _info,
        populate,
        changed,
        is_scope,
        step_done,
        step_active_run,
        derived_state,
        synced_ver,
        written_bytes,
        reused_batches,
        rebuilt_batches,
        eff_trigger,
        start_ts,
        bridge_pin,
        has_io,
        io_snap,
    }: SiftHostDerivedRefreshFinishObsArgs,
) {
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
pub unsafe fn sift_host_derived_wants_restart_open(
    index: *mut sift_abi::HostRel,
    heap_out: &mut *mut sift_abi::HostRel,
    locks_out: &mut *mut c_void,
    heapoid_out: &mut u32,
) -> bool {
    unsafe {
        let heapoid = sift_host_derived_index_heap_oid(index);
        let mut locks = ptr::null_mut();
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
            sift_f2s_scope_tables_unlock(locks.cast());
            relation_close(heap, NO_LOCK);
            UnlockRelationOid(heapoid, ACCESS_SHARE_LOCK);
            return false;
        }
        *heap_out = heap;
        *locks_out = locks;
        true
    }
}
pub unsafe fn sift_host_derived_wants_restart_close(
    heap: *mut sift_abi::HostRel,
    locks: *mut c_void,
    heapoid: u32,
) {
    unsafe {
        sift_f2s_scope_tables_unlock(locks.cast());
        relation_close(heap, NO_LOCK);
        UnlockRelationOid(heapoid, ACCESS_SHARE_LOCK);
    }
}
#[derive(Debug)]
pub struct SiftHostDerivedStepCloseArgs<'a0, 'a1> {
    pub open: &'a0 CStepOpen,
    pub base_buf: *mut c_void,
    pub step: c_int,
    pub start_ts: i64,
    pub wal_before: u64,
    pub fresh_tail: bool,
    pub have_meta_after: bool,
    pub meta_after_buf: *const CColMetaPageData,
    pub blocks_after_out: &'a1 mut u32,
}
pub unsafe fn sift_host_derived_step_close(
    SiftHostDerivedStepCloseArgs {
        open,
        base_buf,
        step,
        start_ts,
        wal_before,
        fresh_tail,
        have_meta_after,
        meta_after_buf,
        blocks_after_out,
    }: SiftHostDerivedStepCloseArgs<'_, '_>,
) {
    unsafe {
        let o = &*open;
        let blocks_after = sift_host_derived_rel_nblocks(o.index);
        let m_after = if have_meta_after {
            *meta_after_buf
        } else {
            sift_col_meta_read(o.index)
        };
        let shrink_blocked = if fresh_tail && m_after.shrink_blocked == 0 {
            0u16
        } else {
            sift_fsm_shrink_block(o.index, m_after.shrink_blocked) as u16
        };
        *blocks_after_out = blocks_after;
        let wal_now = sift_host_derived_wal_bytes();
        let wal_delta = wal_now.saturating_sub(wal_before) as i64;
        let trig = if !sift_maint_step_active() {
            SIFT_DTRIG_MANUAL
        } else {
            NO_DERIVED_TRIGGER
        };
        sift_maint_history_note_step(SiftMaintHistoryNoteStepArgs {
            db: sift_host_derived_my_db_id(),
            rel: sift_host_derived_rel_oid(o.index),
            kind: DERIVED_REFRESH_KIND as u32,
            tier: SIFT_TIER_P2 as u32,
            step: step as u32,
            trigger: trig as u32,
            flags: HISTORY_HAS_BLOCKS as u8,
            started_at: start_ts,
            bytes_written: 0,
            wal_bytes: wal_delta,
            blocks_before: i64::from(o.blocks_before),
            blocks_after: i64::from(blocks_after),
            shrink_blocked,
            sqlstate: 0,
        });
        index_close(o.index, SHARE_UPDATE_EXCLUSIVE_LOCK);
        sift_derived_base_close(base_buf.cast(), o.heap);
        sift_f2s_scope_tables_unlock(o.locks.cast());
        table_close(o.heap, ACCESS_SHARE_LOCK);
    }
}
pub unsafe extern "C" fn sift_derived_capture_identity(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base_schema_hash: *mut u32,
    spec_hash: *mut u32,
) -> bool {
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
pub unsafe extern "C" fn sift_derived_rekey(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    old_base_schema_hash: u32,
    old_spec_hash: u32,
) {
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
        let mut prev = SiftDerivedLedger::default();
        sift_derived_ledger_read(index, (&raw const meta).cast(), &mut prev, false);
        if prev.header.derived_state == SIFT_DERIVED_READY
            && sift_derived_same_base(&prev.header, &old_id)
        {
            let mut next = prev;
            next.header.base_schema_hash = new_id.base_schema_hash;
            next.header.spec_hash = new_id.spec_hash;
            let mut guard_buf = [0u64; UNCOMMITTED_GUARD_BYTES / 8];
            let guard = guard_buf.as_mut_ptr().cast::<u8>();
            sift_uncommitted_guard_init(guard.cast(), index);
            sift_derived_ledger_write(index, &next, &prev, guard.cast());
            sift_uncommitted_guard_finish(guard.cast(), false);
        }
        if !prev.records.is_null() {
            sift_host_free(prev.records);
            sift_host_free(prev.blocks);
        }
        if !prev.epochs.is_null() {
            sift_host_free(prev.epochs);
        }
        let _ = size_of::<CColMetaPageData>();
    }
}
