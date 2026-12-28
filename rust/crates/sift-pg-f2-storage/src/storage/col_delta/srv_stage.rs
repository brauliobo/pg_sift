use crate::f2::manifest::col_delta::sift_col_delta_encode;
use crate::f2::manifest::col_delta::stage::sift_col_delta_stage_part_bytes;
use crate::f2::manifest::col_delta_batch::sift_col_delta_decode_move;
use crate::f2::manifest::col_delta_diff::{CSiftF2DiffResult, sift_f2_col_delta_admit_index};
use crate::f2::manifest::col_delta_idx::{
    SiftCdiPrepareArgs, sift_cdi_prepare, sift_cdi_time_flags,
};
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaCol, CSiftColDeltaMove, CSiftColDeltaTarget, SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR,
    SIFT_COL_DELTA_MAX_REC_BYTES,
};
use crate::f2::storage::abi::consts::SIFT_PRED_BOTH;
use crate::f2::storage::abi::structs::{CSiftF2Store, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::col_delta::remap::{remap_lookup_impl, remap_own_end};
use crate::f2::storage::col_delta::{
    CD_MAX_PAGES, CD_PAGE_ROOM, CD_STAGE_BYTES, CF2KeyRange, CPlanSnapshotPrefix,
    CSiftF2GranuleBufPrefix, CSiftF2Loc, SiftCdPgLocateOrdTryArgs, SiftCdPgLocatePubIfTryArgs,
    SiftCdPgStageActionTryArgs, SiftCdPgStageUpdPrepTryArgs, cd_anchor_of, check_interrupts,
    run_pg, run_pg_out, sift_cd_pg_col_info, sift_cd_pg_diff_env_info,
    sift_cd_pg_horizon_pinned_try, sift_cd_pg_locate_ord_try, sift_cd_pg_locate_pub_if_try,
    sift_cd_pg_mcxt_op, sift_cd_pg_misc_hook, sift_cd_pg_rel_info, sift_cd_pg_stage_action_try,
    sift_cd_pg_stage_fields, sift_cd_pg_stage_upd_prep_try, sift_host_mcxt_register_cb,
};
use crate::f2::storage::common::{err_from_buf, pg_alloc_in};
use crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref;
use crate::f2::storage::l0::ops::sift_r3_stage_cancel_tid;
use crate::f2::storage::part::prune::sift_f2_key_partitions;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI64, Ordering};
use sift_abi::{HostRel, HostTransactionStage, SiftErrBuf, SiftStatus};
use sift_f2_agg::col_delta::srv_validate::CdTxnStageCache;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
const SIFT_STAGE_PRESSURE: u64 = 0;
use crate::f2::consts::SIFT_STAGE_FLUSH;
use crate::f2::storage::abi::{INVALID_BLOCK_NUMBER as INVALID_BLK, SIFT_PARTENTRY_TAIL_BACKED};
static REMAP_MISSES: AtomicI64 = AtomicI64::new(0);
static REMAP_BUILDS: AtomicI64 = AtomicI64::new(0);
pub unsafe extern "C" fn sift_rs_cd_remap_builds_take(misses_out: *mut i64, builds_out: *mut i64) {
    unsafe {
        *misses_out = REMAP_MISSES.swap(0, Ordering::Relaxed);
        *builds_out = REMAP_BUILDS.swap(0, Ordering::Relaxed);
    }
}
#[repr(C)]
struct StageCacheBox {
    inner: *mut CdTxnStageCache,
    visit_cx: *mut sift_abi::HostMemCtx,
}
unsafe extern "C" fn stage_cache_release_cb(arg: *mut c_void) {
    unsafe {
        let b = &mut *arg.cast::<StageCacheBox>();
        if !b.inner.is_null() {
            drop(Box::from_raw(b.inner));
            b.inner = ptr::null_mut();
        }
        b.visit_cx = ptr::null_mut();
    }
}
unsafe fn stage_cache_box_of(
    st: *mut HostTransactionStage,
) -> Result<*mut StageCacheBox, SiftError> {
    unsafe {
        let mut existing = ptr::null_mut();
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            &mut existing,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if !existing.is_null() {
            return Ok(existing.cast::<StageCacheBox>());
        }
        let top_cx = sift_cd_pg_mcxt_op(1, ptr::null_mut());
        let b = pg_alloc_in(top_cx, core::mem::size_of::<StageCacheBox>(), true)?
            .cast::<StageCacheBox>();
        let inner = Box::into_raw(Box::new(CdTxnStageCache::new()));
        (*b).inner = inner;
        let old_cx = sift_cd_pg_mcxt_op(2, top_cx);
        let mut vcx = ptr::null_mut();
        let mut veb = SiftErrBuf::default();
        let vst = crate::f2::storage::root::check::prims::sift_f2s3_chk_mcxt_create_try(
            c"sift f2 visit".as_ptr(),
            &mut vcx,
            &mut veb,
        );
        let _ = sift_cd_pg_mcxt_op(2, old_cx);
        if vst != SiftStatus::Ok {
            (*b).inner = ptr::null_mut();
            drop(Box::from_raw(inner));
            return Err(err_from_buf(vst, &veb));
        }
        (*b).visit_cx = vcx;
        let mut eb = SiftErrBuf::default();
        let cst = sift_host_mcxt_register_cb(top_cx, stage_cache_release_cb, b.cast(), &mut eb);
        if cst != SiftStatus::Ok {
            (*b).inner = ptr::null_mut();
            (*b).visit_cx = ptr::null_mut();
            drop(Box::from_raw(inner));
            return Err(err_from_buf(cst, &eb));
        }
        sift_cd_pg_stage_fields(
            st,
            true,
            b.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        Ok(b)
    }
}
unsafe fn stage_cache_of(st: *mut HostTransactionStage) -> Result<*mut CdTxnStageCache, SiftError> {
    unsafe { Ok((*stage_cache_box_of(st)?).inner) }
}
pub(crate) unsafe fn sift_cdi_cache_staged_changed(st: *mut HostTransactionStage) {
    unsafe {
        let mut existing = ptr::null_mut();
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            &mut existing,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if !existing.is_null() {
            let inner = (*existing.cast::<StageCacheBox>()).inner;
            if !inner.is_null() {
                (*inner).invalidate_staged();
            }
        }
    }
}
pub(crate) fn sift_cdi_cache_sub_aborted(_st: *mut c_void) {
    remap_own_end(false);
}
pub(crate) unsafe fn sift_cdi_cache_free(st: *mut HostTransactionStage) {
    unsafe {
        let mut existing = ptr::null_mut();
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            &mut existing,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if !existing.is_null() {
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
    st: *mut HostTransactionStage,
    tid: u64,
    anchor_out: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut cd = ptr::null();
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut cd,
            ptr::null_mut(),
        );
        if cd.is_null() || (*cd).n == 0 {
            return Ok(false);
        }
        let cache = &mut *stage_cache_of(st)?;
        if !cache.is_staged_built() {
            let n = (*cd).n as usize;
            for i in 0..n {
                let item = &*(*cd).items.add(i);
                if item.rec.is_null() {
                    continue;
                }
                let h = ptr::read_unaligned(item.rec.cast::<SiftColDeltaEntryHdr>());
                let mut mv = CSiftColDeltaMove::default();
                if !sift_col_delta_decode_move(ptr::null(), item.rec, &h, &mut mv) {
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
}
#[repr(C)]
struct LocateCurrent {
    index: *mut HostRel,
    store: *mut CSiftF2Store,
    tail: *mut CSiftPartTailView,
    range: *const CF2KeyRange,
}
unsafe fn not_moved_on_cb(
    gb_raw: *const c_void,
    entry: *const CSiftPartitionEntry,
    row: c_int,
    arg: *mut c_void,
) -> bool {
    unsafe {
        let cur = &*arg.cast::<LocateCurrent>();
        let gb = &*gb_raw.cast::<CSiftF2GranuleBufPrefix>();
        sift_cd_pg_misc_hook(1, 1, ptr::null());
        let mut rebuilt = false;
        let ok = {
            let pgen = (*gb.pin).part_gen;
            let tid = *gb.tids.add(row as usize);
            crate::f2::storage::col_delta::remap::sift_cdi_remap_is_current(
                crate::f2::storage::col_delta::remap::SiftCdiRemapIsCurrentArgs {
                    rel: cur.index,
                    entry,
                    part_gen: pgen,
                    granule_id: gb.granule_id,
                    row: row as u16,
                    raw_tid: tid,
                    tail_out: cur.tail,
                    rebuilt: &mut rebuilt,
                },
            )
        };
        if rebuilt {
            REMAP_BUILDS.fetch_add(1, Ordering::Relaxed);
        }
        ok
    }
}
unsafe fn locate_remapped_cb(
    view_raw: *const c_void,
    _read: *const c_void,
    tid: u64,
    loc: *mut CSiftF2Loc,
    arg: *mut c_void,
) -> bool {
    unsafe {
        REMAP_MISSES.fetch_add(1, Ordering::Relaxed);
        let cur = &*arg.cast::<LocateCurrent>();
        let view = &*view_raw.cast::<CPlanSnapshotPrefix>();
        run_pg_out(cur.index, false, || {
            let mut end = 0i32;
            let first = sift_f2_key_partitions(
                view.partitions.cast(),
                view.npartitions,
                cur.range,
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
                let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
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
                for d in sift_pg_base::guard::opt_slice(list.parts, list.nparts as usize) {
                    if d.part_gen == hit.part_gen {
                        let mut ok = false;
                        let mut oeb = SiftErrBuf::default();
                        let ost = sift_cd_pg_locate_ord_try(SiftCdPgLocateOrdTryArgs {
                            index: cur.index,
                            store: cur.store,
                            e: &entry,
                            d,
                            g: hit.granule_id,
                            row: hit.row,
                            loc,
                            ok_out: &mut ok,
                            err: &mut oeb,
                        });
                        sift_pg_base::pg::error::check_status(ost, &oeb)?;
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
        })
    }
}
pub(crate) unsafe fn locate_published_impl(
    index: *mut HostRel,
    store: *mut CSiftF2Store,
    tid: u64,
    loc: *mut CSiftF2Loc,
    tail: *mut CSiftPartTailView,
    range: *const CF2KeyRange,
    pins: *mut sift_abi::HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        let mut in_recovery = false;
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
        let mut eb = SiftErrBuf::default();
        let st = sift_cd_pg_locate_pub_if_try(SiftCdPgLocatePubIfTryArgs {
            index,
            store,
            tid,
            range,
            accept: not_moved_on_cb,
            remap: locate_remapped_cb,
            arg: (&raw mut current).cast(),
            loc,
            pins,
            ok_out: &mut ok,
            err: &mut eb,
        });
        sift_pg_base::pg::error::check_status(st, &eb)?;
        Ok(ok)
    }
}
pub unsafe fn sift_cdi_locate_published(
    index: *mut HostRel,
    store: *mut CSiftF2Store,
    st: *mut c_void,
    tid: u64,
    loc: *mut CSiftF2Loc,
    tail: *mut CSiftPartTailView,
    range: *const CF2KeyRange,
) -> bool {
    run_pg_out(index, false, || unsafe {
        let pins = if st.is_null() {
            ptr::null_mut()
        } else {
            (*stage_cache_box_of(st.cast())?).visit_cx.cast()
        };
        locate_published_impl(index, store, tid, loc, tail, range, pins)
    })
}
pub unsafe extern "C" fn sift_cdi_flush_remapped_delete(
    index: *mut HostRel,
    st: *mut HostTransactionStage,
    tid: u64,
) {
    run_pg(index, || unsafe {
        let mut anchor = 0u64;
        if !staged_move_find(st, tid, &mut anchor)? {
            return Ok(());
        }
        let mut eeb = SiftErrBuf::default();
        let a = SiftCdPgStageActionTryArgs {
            rec: ptr::null(),
            anchor_tid: 0,
            err: &mut eeb,
        };
        let est = sift_cd_pg_stage_action_try(index, st, 1, ptr::null(), SIFT_STAGE_FLUSH, 0, a);
        sift_pg_base::pg::error::check_status(est, &eeb)?;
        sift_cdi_cache_staged_changed(st);
        Ok(())
    });
}
use sift_table_f2::col_delta::chain::index_max_pages;
unsafe fn stage_update_impl(
    queued: bool,
    env: *const c_void,
    st: *mut HostTransactionStage,
    oldt: *mut c_void,
    newt: *mut c_void,
    old_tid: u64,
    index_unchanged: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut index, mut range) = (ptr::null_mut(), ptr::null());
        let f_ptr = sift_cd_pg_diff_env_info(env.cast(), &mut index, &mut range);
        let (mut new_tid, mut xid, mut cmax, mut is_sub, mut skip) =
            (0u64, 0u32, 0u32, false, false);
        let (mut res, mut store, mut peb): (CSiftF2DiffResult, *mut CSiftF2Store, SiftErrBuf) = (
            FromZeros::new_zeroed(),
            ptr::null_mut(),
            SiftErrBuf::default(),
        );
        let pst = {
            let (nt, xi, cm, sub, sk) = (&mut new_tid, &mut xid, &mut cmax, &mut is_sub, &mut skip);
            sift_cd_pg_stage_upd_prep_try(SiftCdPgStageUpdPrepTryArgs {
                env,
                oldt,
                newt,
                queued,
                index_unchanged,
                new_tid_out: nt,
                xid_out: xi,
                cmax_out: cm,
                is_sub_out: sub,
                skip_out: sk,
                res_out: &mut res,
                store_out: &mut store,
                err: &mut peb,
            })
        };
        sift_pg_base::pg::error::check_status(pst, &peb)?;
        if skip || res.pred != SIFT_PRED_BOTH || res.key_changed || res.leaves.rejected {
            return Ok(false);
        }
        let (mut is_unique, mut nkey_atts, mut schema) = (false, 0i32, ptr::null());
        sift_cd_pg_rel_info(
            index.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut is_unique,
            &mut nkey_atts,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        sift_cd_pg_col_info(
            index.cast(),
            ptr::null(),
            0,
            ptr::null_mut(),
            &mut schema,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let nchanged = res.leaves.nchanged.max(0) as usize;
        if is_unique {
            for i in 0..nchanged {
                let attno = (*(*schema).cols.add(res.leaves.leaf[i] as usize)).attno;
                if i32::from(attno) <= nkey_atts {
                    return Ok(false);
                }
            }
        }
        let f = &*f_ptr;
        let mut absent = [false; 9];
        for i in 0..nchanged {
            let leaf = res.leaves.leaf[i] as usize;
            let is_k = !f.key_leaf.is_null() && *f.key_leaf.add(leaf);
            let cell = &res.leaves.cell[i];
            let present = sift_granule::key_row_present(cell.isnull, cell.tag);
            absent[i] = is_k && !present;
        }
        let mut cols = [CSiftColDeltaCol::default(); SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR];
        let mut flags = 0u8;
        let tflags = sift_cdi_time_flags(
            f.spec.time_cols.as_ptr(),
            res.leaves.leaf.as_ptr(),
            res.leaves.nchanged,
        );
        let ncols = sift_cdi_prepare(SiftCdiPrepareArgs {
            cols: cols.as_mut_ptr(),
            flags_out: &mut flags,
            subxid: is_sub,
            time_flags: tflags,
            new_tid,
            kinds: f.kinds.cast(),
            leaf: res.leaves.leaf.as_ptr(),
            cell: res.leaves.cell.as_ptr(),
            key_absent: absent.as_ptr(),
            group_replace: res.leaves.group_replace.as_ptr(),
            nleaf: res.leaves.nchanged,
        });
        if ncols == 0 {
            return Ok(false);
        }
        let mut rec = [0u8; SIFT_COL_DELTA_MAX_REC_BYTES];
        let mut dummy_target = CSiftColDeltaTarget::default();
        let fit_len = sift_col_delta_encode(
            rec.as_mut_ptr(),
            rec.len() as u32,
            &mut dummy_target,
            0,
            0,
            flags,
            cols.as_ptr(),
            ncols,
        );
        if fit_len == 0 {
            return Ok(false);
        }
        let mut anchor_tid = old_tid;
        let _ = staged_move_find(st, old_tid, &mut anchor_tid)?;
        let cache_box = stage_cache_box_of(st)?;
        let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        if !locate_published_impl(
            index.cast(),
            store,
            anchor_tid,
            &mut loc,
            &mut tv,
            range,
            (*cache_box).visit_cx.cast(),
        )? {
            let mut rpid = 0u64;
            sift_cd_pg_stage_fields(
                st,
                false,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut rpid,
            );
            if rpid == 0 {
                let lo = if range.is_null() {
                    ptr::null()
                } else {
                    (*range).lo.as_ptr()
                };
                let mut reb = SiftErrBuf::default();
                let a = SiftCdPgStageActionTryArgs {
                    rec: ptr::null(),
                    anchor_tid: 0,
                    err: &mut reb,
                };
                let rst = sift_cd_pg_stage_action_try(index.cast(), st, 0, lo, 0, 0, a);
                sift_pg_base::pg::error::check_status(rst, &reb)?;
            }
            return Ok(false);
        }
        let cache = &mut *(*cache_box).inner;
        let gb = &*loc.gb.cast::<CSiftF2GranuleBufPrefix>();
        let target = CSiftColDeltaTarget {
            part_gen: (*gb.pin).part_gen,
            granule_id: gb.granule_id,
            row_ordinal: loc.row,
            tid: old_tid,
        };
        sift_f2_gbuf_unref(loc.gb);
        let len = sift_col_delta_encode(
            rec.as_mut_ptr(),
            rec.len() as u32,
            &target,
            xid,
            cmax,
            flags,
            cols.as_ptr(),
            ncols,
        );
        let anchor = cd_anchor_of(&tv);
        let chain_pages = if tv.has_col_delta {
            anchor.npages as u32
        } else {
            0
        };
        let mut host_stage = ptr::null();
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut host_stage,
            ptr::null_mut(),
        );
        let staged_bytes = if host_stage.is_null() {
            0u64
        } else {
            let ent = cache.part_entry_mut(loc.entry.part_id);
            if !ent.staged_valid {
                ent.staged_bytes = sift_col_delta_stage_part_bytes(host_stage, loc.entry.part_id);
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
                let mut heb = SiftErrBuf::default();
                let hst = sift_cd_pg_horizon_pinned_try(index.cast(), &mut p, &mut heb);
                sift_pg_base::pg::error::check_status(hst, &heb)?;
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
            sift_r3_stage_cancel_tid(st, new_tid, &mut cancelled)?;
            if !cancelled {
                return Ok(false);
            }
        }
        let mut web = SiftErrBuf::default();
        let a = SiftCdPgStageActionTryArgs {
            rec: rec.as_ptr(),
            anchor_tid,
            err: &mut web,
        };
        let wst = sift_cd_pg_stage_action_try(
            index.cast(),
            st,
            2,
            loc.entry.key_lo.as_ptr(),
            loc.entry.part_id,
            loc.entry.manifest_gen,
            a,
        );
        sift_pg_base::pg::error::check_status(wst, &web)?;
        if cache.is_staged_built() {
            cache.insert_staged_move(new_tid, anchor_tid);
        }
        let ent = cache.part_entry_mut(loc.entry.part_id);
        if ent.staged_valid {
            ent.staged_bytes = ent.staged_bytes.wrapping_add(len as u64);
        }
        sift_cd_pg_stage_fields(
            st,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut host_stage,
            ptr::null_mut(),
        );
        if !host_stage.is_null() && (*host_stage).bytes >= CD_STAGE_BYTES {
            let mut feb = SiftErrBuf::default();
            let a = SiftCdPgStageActionTryArgs {
                rec: ptr::null(),
                anchor_tid: 0,
                err: &mut feb,
            };
            let fst = sift_cd_pg_stage_action_try(
                index.cast(),
                st,
                1,
                ptr::null(),
                SIFT_STAGE_PRESSURE,
                0,
                a,
            );
            sift_pg_base::pg::error::check_status(fst, &feb)?;
            sift_cdi_cache_staged_changed(st);
        }
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_cdi_stage_update(
    queued: bool,
    env: *const sift_abi::handles::SiftF2DiffEnv,
    st: *mut HostTransactionStage,
    oldt: *mut sift_abi::handles::HeapTupleData,
    newt: *mut sift_abi::handles::HeapTupleData,
    old_tid: u64,
    index_unchanged: bool,
) -> bool {
    unsafe {
        let (mut index, mut range) = (ptr::null_mut(), ptr::null());
        sift_cd_pg_diff_env_info(env, &mut index, &mut range);
        run_pg_out(index.cast(), false, || {
            stage_update_impl(
                queued,
                env.cast(),
                st,
                oldt.cast(),
                newt.cast(),
                old_tid,
                index_unchanged,
            )
        })
    }
}
