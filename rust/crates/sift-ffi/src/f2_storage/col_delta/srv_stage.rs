//! Server-side index column delta per-transaction stage cache, published remap
//! locate, and UPDATE staging (second half of former `src/host_pg/f2_coldelta_pg_srv.c`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::sync::atomic::{AtomicI64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::col_delta::srv_validate::CdTxnStageCache;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::sift_col_delta_decode_move;
use crate::f2_fsm_manifest_ffi::col_delta_types::{
    CSiftColDeltaCol, CSiftColDeltaMove, CSiftColDeltaStage, CSiftColDeltaTarget,
    SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR, SIFT_COL_DELTA_MAX_REC_BYTES,
};
use crate::f2_storage::col_delta::remap::{remap_lookup_impl, remap_own_end};
use crate::f2_storage::col_delta::{
    CD_MAX_PAGES, CD_PAGE_ROOM, CD_STAGE_BYTES, CF2KeyRange, CPlanSnapshotPrefix,
    CSiftF2GranuleBufPrefix, CSiftF2Loc, cd_anchor_of, check_interrupts, run_pg, run_pg_out,
    sift_cd_pg_col_info, sift_cd_pg_diff_env_info, sift_cd_pg_horizon_pinned_try,
    sift_cd_pg_locate_ord_try, sift_cd_pg_locate_pub_if_try, sift_cd_pg_mcxt_op,
    sift_cd_pg_misc_hook, sift_cd_pg_rel_info, sift_cd_pg_stage_action_try,
    sift_cd_pg_stage_fields, sift_cd_pg_stage_upd_prep_try, sift_host_mcxt_register_cb,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2Store, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::prune_ffi::sift_f2_key_partitions;
use crate::r3_f2_fm_ffi::col_delta_core::sift_col_delta_encode;
use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_col_delta_stage_part_bytes;
use crate::r3_f2_fm_ffi::col_delta_diff::{CSiftF2DiffResult, sift_f2_col_delta_admit_index};
use crate::r3_f2_fm_ffi::col_delta_idx::{sift_cdi_prepare, sift_cdi_time_flags};
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref;
use crate::r3_f2_gp_ffi::l0_ffi::sift_r3_stage_cancel_tid;
use crate::r3_f2_pc_ffi::pg_alloc_in;

const SIFT_PRED_BOTH: c_int = 3;
const SIFT_STAGE_PRESSURE: u64 = 0;
const SIFT_STAGE_FLUSH: u64 = 1;
const SIFT_PARTENTRY_TAIL_BACKED: u32 = 256;
const INVALID_BLK: u32 = u32::MAX;

static REMAP_MISSES: AtomicI64 = AtomicI64::new(0);
static REMAP_BUILDS: AtomicI64 = AtomicI64::new(0);

/// # Safety
/// `misses_out` and `builds_out` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_remap_builds_take(misses_out: *mut i64, builds_out: *mut i64) {
    // SAFETY: out pointers are non-null from `f2_coldelta_pg.c`.
    unsafe {
        *misses_out = REMAP_MISSES.swap(0, Ordering::Relaxed);
        *builds_out = REMAP_BUILDS.swap(0, Ordering::Relaxed);
    }
}

#[repr(C)]
struct StageCacheBox {
    inner: *mut CdTxnStageCache,
}

unsafe extern "C" fn stage_cache_release_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to `StageCacheBox` allocated in `TopTransactionContext`.
    let b = unsafe { &mut *arg.cast::<StageCacheBox>() };
    if !b.inner.is_null() {
        // SAFETY: drops Rust `CdTxnStageCache`.
        unsafe { drop(Box::from_raw(b.inner)) };
        b.inner = ptr::null_mut();
    }
}

unsafe fn stage_cache_of(st: *mut c_void) -> Result<*mut CdTxnStageCache, SiftError> {
    let mut existing = ptr::null_mut();
    // SAFETY: reads `st->cd_cache`.
    unsafe {
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            &mut existing,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if !existing.is_null() {
        // SAFETY: `existing` points to a live `StageCacheBox`.
        return Ok(unsafe { (*existing.cast::<StageCacheBox>()).inner });
    }
    // SAFETY: gets `TopTransactionContext`.
    let top_cx = unsafe { sift_cd_pg_mcxt_op(1, ptr::null_mut()) };
    let b =
        pg_alloc_in(top_cx, core::mem::size_of::<StageCacheBox>(), true)?.cast::<StageCacheBox>();
    let inner = Box::into_raw(Box::new(CdTxnStageCache::new()));
    // SAFETY: writes pointer before registering reset callback.
    unsafe { (*b).inner = inner };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: registers cleanup callback on `TopTransactionContext`.
    let cst = unsafe {
        sift_host_mcxt_register_cb(top_cx.cast(), stage_cache_release_cb, b.cast(), &mut eb)
    };
    if cst != SiftStatus::Ok {
        // SAFETY: frees `inner` on failure.
        unsafe {
            (*b).inner = ptr::null_mut();
            drop(Box::from_raw(inner));
        }
        return Err(err_from_buf(cst, &eb));
    }
    // SAFETY: stores `b` in `st->cd_cache`.
    unsafe {
        sift_cd_pg_stage_fields(
            st,
            true,
            b.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    Ok(inner)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_cache_staged_changed`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_cache_staged_changed(st: *mut c_void) {
    let mut existing = ptr::null_mut();
    // SAFETY: reads `st->cd_cache`.
    unsafe {
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            &mut existing,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if !existing.is_null() {
        // SAFETY: invalidates cached staged state.
        let inner = unsafe { (*existing.cast::<StageCacheBox>()).inner };
        if !inner.is_null() {
            unsafe { (*inner).invalidate_staged() };
        }
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_cache_sub_aborted`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_cache_sub_aborted(_st: *mut c_void) {
    remap_own_end(false);
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_cache_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_cache_free(st: *mut c_void) {
    let mut existing = ptr::null_mut();
    // SAFETY: reads `st->cd_cache`.
    unsafe {
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            &mut existing,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if !existing.is_null() {
        // SAFETY: frees Rust cache and clears `st->cd_cache`.
        unsafe {
            stage_cache_release_cb(existing);
            sift_cd_pg_stage_fields(
                st,
                true,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
        }
    }
}

unsafe fn staged_move_find(
    st: *mut c_void,
    tid: u64,
    anchor_out: &mut u64,
) -> Result<bool, SiftError> {
    let mut cd: *const CSiftColDeltaStage = ptr::null();
    // SAFETY: reads `st->host_stage`.
    unsafe {
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut cd,
            ptr::null_mut(),
        )
    };
    if cd.is_null() || unsafe { (*cd).n } == 0 {
        return Ok(false);
    }
    let cache = unsafe { &mut *stage_cache_of(st)? };
    if !cache.is_staged_built() {
        // SAFETY: `cd` has `(*cd).n` items.
        let n = unsafe { (*cd).n } as usize;
        for i in 0..n {
            // SAFETY: reads `cd.items[i]`.
            let item = unsafe { &*(*cd).items.add(i) };
            if item.rec.is_null() {
                continue;
            }
            // SAFETY: decodes header and move.
            let h = unsafe { ptr::read_unaligned(item.rec.cast::<SiftColDeltaEntryHdr>()) };
            let mut mv = CSiftColDeltaMove::default();
            if !unsafe { sift_col_delta_decode_move(ptr::null(), item.rec, &h, &mut mv) } {
                return Err(SiftError::invariant(
                    "staged index column delta missing new TID",
                ));
            }
            cache.insert_staged_move(mv.new_tid, item.anchor_tid);
        }
        cache.mark_staged_built();
    }
    if let Some(a) = cache.find_staged_move(tid) {
        *anchor_out = a;
        return Ok(true);
    }
    Ok(false)
}

#[repr(C)]
struct LocateCurrent {
    index: *mut c_void,
    store: *mut CSiftF2Store,
    tail: *mut CSiftPartTailView,
    range: *const CF2KeyRange,
}

unsafe extern "C" fn not_moved_on_cb(
    gb_raw: *const c_void,
    entry: *const CSiftPartitionEntry,
    row: c_int,
    arg: *mut c_void,
) -> bool {
    // SAFETY: `arg` points to live `LocateCurrent`; `gb_raw` is valid `SiftF2GranuleBuf`.
    let cur = unsafe { &*arg.cast::<LocateCurrent>() };
    let gb = unsafe { &*gb_raw.cast::<CSiftF2GranuleBufPrefix>() };
    // SAFETY: test gate hook.
    unsafe { sift_cd_pg_misc_hook(1, 1, ptr::null()) };
    let mut rebuilt = false;
    // SAFETY: calls `sift_cdi_remap_is_current` inside `sift_f2_locate_published_if`.
    let ok = unsafe {
        let pgen = (*gb.pin).part_gen;
        let tid = *gb.tids.add(row as usize);
        crate::f2_storage::col_delta::remap::sift_cdi_remap_is_current(
            cur.index,
            entry,
            pgen,
            gb.granule_id,
            row as u16,
            tid,
            cur.tail,
            &mut rebuilt,
        )
    };
    if rebuilt {
        REMAP_BUILDS.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

unsafe extern "C" fn locate_remapped_cb(
    view_raw: *const c_void,
    _read: *const c_void,
    tid: u64,
    loc: *mut CSiftF2Loc,
    arg: *mut c_void,
) -> bool {
    REMAP_MISSES.fetch_add(1, Ordering::Relaxed);
    // SAFETY: `arg` and `view_raw` are valid pointers.
    let cur = unsafe { &*arg.cast::<LocateCurrent>() };
    let view = unsafe { &*view_raw.cast::<CPlanSnapshotPrefix>() };
    run_pg_out(cur.index, false, || {
        // SAFETY: iterates key-matching partitions and checks remap map.
        unsafe {
            let mut end = 0i32;
            let first = sift_f2_key_partitions(
                view.partitions.cast(),
                view.npartitions,
                cur.range.cast(),
                &mut end,
            );
            for i in first..end {
                check_interrupts()?;
                let entry = *view.partitions.add(i as usize);
                let list = &*view.partlists.add(i as usize);
                if list.nparts == 0
                    || ((entry.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0
                        && entry.pend_del_blk == INVALID_BLK)
                {
                    continue;
                }
                let mut tv: CSiftPartTailView = zeroed();
                let mut rebuilt = false;
                let tail_p = if cur.tail.is_null() {
                    ptr::null_mut()
                } else {
                    &mut tv
                };
                let hit = remap_lookup_impl(
                    cur.index,
                    &entry,
                    view.manifest_version,
                    tid,
                    tail_p,
                    &mut rebuilt,
                )?;
                if rebuilt {
                    REMAP_BUILDS.fetch_add(1, Ordering::Relaxed);
                }
                if hit.part_gen == 0 {
                    continue;
                }
                sift_cd_pg_misc_hook(1, 1, ptr::null());
                for p in 0..list.nparts as usize {
                    let d = &*list.parts.add(p);
                    if d.part_gen == hit.part_gen {
                        let mut ok = false;
                        let mut oeb = SiftErrBuf::zeroed();
                        let ost = sift_cd_pg_locate_ord_try(
                            cur.index,
                            cur.store,
                            &entry,
                            d,
                            hit.granule_id,
                            hit.row,
                            loc,
                            &mut ok,
                            &mut oeb,
                        );
                        if ost != SiftStatus::Ok {
                            return Err(err_from_buf(ost, &oeb));
                        }
                        if ok {
                            if !cur.tail.is_null() {
                                *cur.tail = tv;
                            }
                            return Ok(true);
                        }
                    }
                }
            }
            Ok(false)
        }
    })
}

pub(crate) unsafe fn locate_published_impl(
    index: *mut c_void,
    store: *mut CSiftF2Store,
    tid: u64,
    loc: *mut CSiftF2Loc,
    tail: *mut CSiftPartTailView,
    range: *const CF2KeyRange,
) -> Result<bool, SiftError> {
    let mut in_recovery = false;
    // SAFETY: checks `RecoveryInProgress()`.
    unsafe {
        sift_cd_pg_rel_info(
            index,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut in_recovery,
        );
    }
    if in_recovery {
        return Err(SiftError::invariant(
            "sift: only a writer locates a published row by its column delta remaps",
        ));
    }
    let mut current = LocateCurrent {
        index,
        store,
        tail,
        range,
    };
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: calls `sift_f2_locate_published_if` under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_cd_pg_locate_pub_if_try(
            index,
            store,
            tid,
            range,
            not_moved_on_cb,
            locate_remapped_cb,
            (&raw mut current).cast(),
            loc,
            &mut ok,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(ok)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_locate_published`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_locate_published(
    index: *mut c_void,
    store: *mut CSiftF2Store,
    _st: *mut c_void,
    tid: u64,
    loc: *mut CSiftF2Loc,
    tail: *mut CSiftPartTailView,
    range: *const CF2KeyRange,
) -> bool {
    run_pg_out(index, false, || {
        // SAFETY: caller upholds valid pointers.
        unsafe { locate_published_impl(index, store, tid, loc, tail, range) }
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_flush_remapped_delete`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_flush_remapped_delete(
    index: *mut c_void,
    st: *mut c_void,
    tid: u64,
) {
    run_pg(index, || {
        // SAFETY: flushes staged delta records if `tid` has a staged move.
        unsafe {
            let mut anchor = 0u64;
            if !staged_move_find(st, tid, &mut anchor)? {
                return Ok(());
            }
            let mut eeb = SiftErrBuf::zeroed();
            let est = sift_cd_pg_stage_action_try(
                index,
                st,
                1,
                ptr::null(),
                SIFT_STAGE_FLUSH,
                0,
                ptr::null(),
                0,
                &mut eeb,
            );
            if est != SiftStatus::Ok {
                return Err(err_from_buf(est, &eeb));
            }
            sift_cdi_cache_staged_changed(st);
            Ok(())
        }
    });
}

#[inline]
fn index_max_pages(total_bytes: u64, base_max: u32) -> u32 {
    let soft = (total_bytes / 8192).max(1) / 4;
    let soft = soft.clamp(16, base_max as u64) as u32;
    soft.min(base_max)
}

unsafe fn stage_update_impl(
    queued: bool,
    env: *const c_void,
    st: *mut c_void,
    oldt: *mut c_void,
    newt: *mut c_void,
    old_tid: u64,
    index_unchanged: bool,
) -> Result<bool, SiftError> {
    let mut index = ptr::null_mut();
    let mut range: *const CF2KeyRange = ptr::null();
    // SAFETY: reads `env->f`, `env->index`, `env->range`.
    let f_ptr = unsafe { sift_cd_pg_diff_env_info(env, &mut index, &mut range) };
    let (mut new_tid, mut xid, mut cmax, mut is_sub, mut skip) = (0u64, 0u32, 0u32, false, false);
    let (mut res, mut store, mut peb): (CSiftF2DiffResult, *mut CSiftF2Store, SiftErrBuf) =
        (unsafe { zeroed() }, ptr::null_mut(), SiftErrBuf::zeroed());
    let pst = unsafe {
        let (nt, xi, cm, sub, sk) = (&mut new_tid, &mut xid, &mut cmax, &mut is_sub, &mut skip);
        sift_cd_pg_stage_upd_prep_try(
            env,
            oldt,
            newt,
            queued,
            index_unchanged,
            nt,
            xi,
            cm,
            sub,
            sk,
            &mut res,
            &mut store,
            &mut peb,
        )
    };
    if pst != SiftStatus::Ok {
        return Err(err_from_buf(pst, &peb));
    }
    if skip || res.pred != SIFT_PRED_BOTH || res.key_changed || res.leaves.rejected {
        return Ok(false);
    }
    let mut is_unique = false;
    let mut nkey_atts = 0i32;
    let mut schema: *const CSiftColSchema = ptr::null();
    // SAFETY: checks unique key overlap.
    unsafe {
        sift_cd_pg_rel_info(
            index,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut is_unique,
            &mut nkey_atts,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        sift_cd_pg_col_info(
            index,
            ptr::null(),
            0,
            ptr::null_mut(),
            &mut schema,
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    let nchanged = res.leaves.nchanged.max(0) as usize;
    if is_unique {
        for i in 0..nchanged {
            // SAFETY: `res.leaves.leaf[i]` is valid column index.
            let attno = unsafe { (*(*schema).cols.add(res.leaves.leaf[i] as usize)).attno };
            if i32::from(attno) <= nkey_atts {
                return Ok(false);
            }
        }
    }
    // SAFETY: `f_ptr` is valid `CSiftF2Rel`.
    let f = unsafe { &*f_ptr };
    let mut absent = [false; 9];
    for i in 0..nchanged {
        let leaf = res.leaves.leaf[i] as usize;
        // SAFETY: `f.key_leaf` covers `f.ncols` when non-null.
        let is_k = !f.key_leaf.is_null() && unsafe { *f.key_leaf.add(leaf) };
        let present = !res.leaves.cell[i].isnull || res.leaves.cell[i].tag != 0;
        absent[i] = is_k && !present;
    }
    let mut cols = [CSiftColDeltaCol::default(); SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR];
    let mut flags = 0u8;
    // SAFETY: calls Rust `sift_cdi_time_flags` and `sift_cdi_prepare` directly.
    let tflags = unsafe {
        sift_cdi_time_flags(
            f.spec.time_cols.as_ptr(),
            res.leaves.leaf.as_ptr(),
            res.leaves.nchanged,
        )
    };
    let ncols = unsafe {
        sift_cdi_prepare(
            cols.as_mut_ptr(),
            &mut flags,
            is_sub,
            tflags,
            new_tid,
            f.kinds.cast(),
            res.leaves.leaf.as_ptr(),
            res.leaves.cell.as_ptr().cast(),
            absent.as_ptr(),
            res.leaves.group_replace.as_ptr(),
            res.leaves.nchanged,
        )
    };
    if ncols == 0 {
        return Ok(false);
    }
    let mut rec = [0u8; SIFT_COL_DELTA_MAX_REC_BYTES];
    let mut dummy_target = CSiftColDeltaTarget::default();
    // SAFETY: checks record fits within `SIFT_COL_DELTA_MAX_REC_BYTES`.
    let fit_len = unsafe {
        sift_col_delta_encode(
            rec.as_mut_ptr(),
            rec.len() as u32,
            &mut dummy_target,
            0,
            0,
            flags,
            cols.as_ptr(),
            ncols,
        )
    };
    if fit_len == 0 {
        return Ok(false);
    }
    let mut anchor_tid = old_tid;
    let _ = unsafe { staged_move_find(st, old_tid, &mut anchor_tid)? };
    // SAFETY: `CSiftF2Loc` and `CSiftPartTailView` are POD.
    let mut loc: CSiftF2Loc = unsafe { zeroed() };
    let mut tv: CSiftPartTailView = unsafe { zeroed() };
    if !unsafe { locate_published_impl(index, store, anchor_tid, &mut loc, &mut tv, range)? } {
        let mut rpid = 0u64;
        // SAFETY: reads `st->routing.entry.part_id`.
        unsafe {
            sift_cd_pg_stage_fields(
                st,
                false,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut rpid,
            )
        };
        if rpid == 0 {
            let lo = if range.is_null() {
                ptr::null()
            } else {
                unsafe { (*range).lo.as_ptr() }
            };
            let mut reb = SiftErrBuf::zeroed();
            // SAFETY: peeks route into `st->routing` under `SIFT_HOST_TRY`.
            let rst = unsafe {
                sift_cd_pg_stage_action_try(index, st, 0, lo, 0, 0, ptr::null(), 0, &mut reb)
            };
            if rst != SiftStatus::Ok {
                return Err(err_from_buf(rst, &reb));
            }
        }
        return Ok(false);
    }
    let cache = unsafe { &mut *stage_cache_of(st)? };
    // SAFETY: `loc.gb` is valid `SiftF2GranuleBuf` returned by `locate_published_impl`.
    let gb = unsafe { &*loc.gb.cast::<CSiftF2GranuleBufPrefix>() };
    let target = CSiftColDeltaTarget {
        part_gen: unsafe { (*gb.pin).part_gen },
        granule_id: gb.granule_id,
        row_ordinal: loc.row,
        tid: old_tid,
    };
    // SAFETY: unrefs granule buffer.
    unsafe { sift_f2_gbuf_unref(loc.gb) };
    // SAFETY: encodes final column delta record.
    let len = unsafe {
        sift_col_delta_encode(
            rec.as_mut_ptr(),
            rec.len() as u32,
            &target,
            xid,
            cmax,
            flags,
            cols.as_ptr(),
            ncols,
        )
    };
    let anchor = cd_anchor_of(&tv);
    let chain_pages = if tv.has_col_delta {
        anchor.npages as u32
    } else {
        0
    };
    let mut host_stage: *const CSiftColDeltaStage = ptr::null();
    // SAFETY: reads `st->host_stage`.
    unsafe {
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut host_stage,
            ptr::null_mut(),
        )
    };
    let staged_bytes = if host_stage.is_null() {
        0u64
    } else {
        let ent = cache.part_entry_mut(loc.entry.part_id);
        if !ent.staged_valid {
            // SAFETY: reads staged bytes for partition.
            ent.staged_bytes =
                unsafe { sift_col_delta_stage_part_bytes(host_stage, loc.entry.part_id) };
            ent.staged_valid = true;
        }
        ent.staged_bytes
    };
    let staged_pages = (staged_bytes.saturating_add(CD_PAGE_ROOM - 1) / CD_PAGE_ROOM) as u32;
    let pinned_cap = index_max_pages(loc.entry.total_bytes, CD_MAX_PAGES);
    let mut cap = CD_MAX_PAGES;
    if chain_pages.saturating_add(staged_pages) >= pinned_cap {
        let pinned = if cache.pinned_checked {
            cache.pinned
        } else {
            let mut p = false;
            let mut heb = SiftErrBuf::zeroed();
            // SAFETY: checks horizon pinning under `SIFT_HOST_TRY`.
            let hst = unsafe { sift_cd_pg_horizon_pinned_try(index, &mut p, &mut heb) };
            if hst != SiftStatus::Ok {
                return Err(err_from_buf(hst, &heb));
            }
            cache.pinned_checked = true;
            cache.pinned = p;
            p
        };
        if pinned {
            cap = pinned_cap;
        }
    }
    let hdr_sz = core::mem::size_of::<SiftColDeltaEntryHdr>() as u32;
    if len == 0
        || chain_pages.saturating_add(staged_pages) >= cap
        || !sift_f2_col_delta_admit_index(
            res.leaves.nchanged,
            f.ncols,
            len.saturating_sub(hdr_sz),
            chain_pages,
            staged_pages,
        )
    {
        return Ok(false);
    }
    if !queued {
        let mut cancelled = false;
        let mut ceb = SiftErrBuf::zeroed();
        // SAFETY: cancels staged new_tid in Rust stage.
        let cst = unsafe { sift_r3_stage_cancel_tid(st, new_tid, &mut cancelled, &mut ceb) };
        if cst != SiftStatus::Ok {
            return Err(err_from_buf(cst, &ceb));
        }
        if !cancelled {
            return Ok(false);
        }
    }
    let mut web = SiftErrBuf::zeroed();
    // SAFETY: stages record via `sift_f2_delta_ops.writer->stage` under `SIFT_HOST_TRY`.
    let wst = unsafe {
        sift_cd_pg_stage_action_try(
            index,
            st,
            2,
            loc.entry.key_lo.as_ptr(),
            loc.entry.part_id,
            loc.entry.manifest_gen,
            rec.as_ptr(),
            anchor_tid,
            &mut web,
        )
    };
    if wst != SiftStatus::Ok {
        return Err(err_from_buf(wst, &web));
    }
    if cache.is_staged_built() {
        cache.insert_staged_move(new_tid, anchor_tid);
    }
    let ent = cache.part_entry_mut(loc.entry.part_id);
    if ent.staged_valid {
        ent.staged_bytes = ent.staged_bytes.wrapping_add(len as u64);
    }
    // SAFETY: re-reads `st->host_stage` to check pressure threshold.
    unsafe {
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut host_stage,
            ptr::null_mut(),
        )
    };
    if !host_stage.is_null() && unsafe { (*host_stage).bytes } >= CD_STAGE_BYTES {
        let mut feb = SiftErrBuf::zeroed();
        // SAFETY: flushes staged delta records on pressure under `SIFT_HOST_TRY`.
        let fst = unsafe {
            sift_cd_pg_stage_action_try(
                index,
                st,
                1,
                ptr::null(),
                SIFT_STAGE_PRESSURE,
                0,
                ptr::null(),
                0,
                &mut feb,
            )
        };
        if fst != SiftStatus::Ok {
            return Err(err_from_buf(fst, &feb));
        }
        unsafe { sift_cdi_cache_staged_changed(st) };
    }
    Ok(true)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_stage_update`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_stage_update(
    queued: bool,
    env: *const c_void,
    st: *mut c_void,
    oldt: *mut c_void,
    newt: *mut c_void,
    old_tid: u64,
    index_unchanged: bool,
) -> bool {
    let mut index = ptr::null_mut();
    let mut range: *const CF2KeyRange = ptr::null();
    // SAFETY: reads `env->index`.
    unsafe { sift_cd_pg_diff_env_info(env, &mut index, &mut range) };
    run_pg_out(index, false, || {
        // SAFETY: caller upholds valid pointers.
        unsafe { stage_update_impl(queued, env, st, oldt, newt, old_tid, index_unchanged) }
    })
}
