use super::pg_leaves::stage_record;
use super::pg_op::{sift_cd_pg_stage_peek_route, sift_cd_pg_upd_tuple_info};
use crate::f2::manifest::col_delta::sift_col_delta_encode;
use crate::f2::manifest::col_delta::stage::sift_col_delta_stage_part_bytes;
use crate::f2::manifest::col_delta_batch::sift_col_delta_decode_move;
use crate::f2::manifest::col_delta_diff::{CSiftF2DiffResult, sift_f2_col_delta_admit_index};
use crate::f2::manifest::col_delta_idx::sift_cdi_prepare;
use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaCol, CSiftColDeltaMove, CSiftColDeltaStage, CSiftColDeltaTarget, SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR,
    SIFT_COL_DELTA_MAX_REC_BYTES,
};
use crate::f2::storage::abi::consts::SIFT_PRED_BOTH;
use crate::f2::storage::abi::structs::{CSiftF2Store, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::col_delta::remap::{remap_lookup_impl, remap_own_end};
use crate::f2::storage::col_delta::{
    CD_MAX_PAGES, CD_PAGE_ROOM, CD_STAGE_BYTES, CF2KeyRange, CPlanSnapshotPrefix, CSiftF2GranuleBufPrefix, CSiftF2Loc,
    cd_anchor_of, check_interrupts, horizon_pinned, run_pg, run_pg_out, sift_cd_pg_col_info, sift_cd_pg_diff_env_info,
};
use crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref;
use crate::f2::storage::part::prune::sift_f2_key_partitions;
use crate::storage::abi::structs::CSiftF2Rel;
use crate::storage::root::scan::locate_ops::{locate_published, sift_f2_locate_ordinal};
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::{AtomicI64, Ordering};
use sift_abi::HostRel;
use sift_f2_agg::col_delta::srv_validate::CdTxnStageCache;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_table::types::CTxnStage;
const SIFT_STAGE_PRESSURE: u64 = 0;
use crate::f2::consts::SIFT_STAGE_FLUSH;
use crate::f2::storage::abi::{INVALID_BLOCK_NUMBER as INVALID_BLK, SIFT_PARTENTRY_TAIL_BACKED};
static REMAP_MISSES: AtomicI64 = AtomicI64::new(0);
static REMAP_BUILDS: AtomicI64 = AtomicI64::new(0);
pub extern "C" fn sift_rs_cd_remap_builds_take(misses_out: Option<&mut i64>, builds_out: Option<&mut i64>) {
    let misses = REMAP_MISSES.swap(0, Ordering::Relaxed);
    let builds = REMAP_BUILDS.swap(0, Ordering::Relaxed);
    if let Some(m) = misses_out {
        *m = misses;
    }
    if let Some(b) = builds_out {
        *b = builds;
    }
}
#[cfg(feature = "testing")]
#[sift_pg_base::pg::pg_entry(sql)]
pub fn sift_test_col_delta_remap_builds(
    _call: sift_pg_base::pg::SqlCall<'_>,
) -> Result<u64, sift_pg_base::pg::PgError> {
    let mut m = 0i64;
    let mut b = 0i64;
    sift_rs_cd_remap_builds_take(Some(&mut m), Some(&mut b));
    let mut d = [m as usize, b as usize];
    const INT8OID: u32 = 20;
    Ok(unsafe { sift_pg_base::pg::externs::construct_array_builtin(d.as_mut_ptr(), 2, INT8OID) as u64 })
}
struct StageCache {
    moves: CdTxnStageCache,
    visit_cx: *mut sift_abi::HostMemCtx,
}

fn stage_cache(st: &mut CTxnStage) -> Result<&mut StageCache, SiftError> {
    unsafe {
        if let Some(cache) = st.cd_cache.cast::<StageCache>().as_mut() {
            return Ok(cache);
        }
        let cx = McxtRef::from_raw(st.cx);
        let visit_cx = cx.switch(|| {
            sift_pg_base::guard::host_out(ptr::null_mut(), |out, err| {
                crate::f2::storage::root::check::prims::sift_f2s3_chk_mcxt_create_try(
                    c"sift f2 visit".as_ptr(),
                    out,
                    err,
                )
            })
        })?;
        let owned = cx.own(StageCache { moves: CdTxnStageCache::new(), visit_cx })?;
        let cache = owned.into_mut().ok_or_else(|| SiftError::invariant("A new stage cache is gone."))?;
        st.cd_cache = ptr::from_mut(cache).cast();
        Ok(cache)
    }
}

pub(crate) fn sift_cdi_cache_staged_changed(st: &mut CTxnStage) {
    if let Some(cache) = unsafe { st.cd_cache.cast::<StageCache>().as_mut() } {
        cache.moves.invalidate_staged();
    }
}

pub(crate) fn sift_cdi_cache_sub_aborted() {
    remap_own_end(false);
}

fn host_stage_of(st: &CTxnStage) -> Option<&CSiftColDeltaStage> {
    unsafe { st.host_stage.cast::<CSiftColDeltaStage>().as_ref() }
}

fn staged_move_find(st: &mut CTxnStage, tid: u64) -> Result<Option<u64>, SiftError> {
    unsafe {
        let Some(cd) = host_stage_of(st).filter(|cd| cd.n != 0) else { return Ok(None) };
        let items = sift_pg_base::guard::opt_slice(cd.items, cd.n as usize);
        let cache = &mut stage_cache(st)?.moves;
        if !cache.is_staged_built() {
            for item in items {
                if item.rec.is_null() {
                    continue;
                }
                let h = ptr::read_unaligned(item.rec.cast::<SiftColDeltaEntryHdr>());
                let mut mv = CSiftColDeltaMove::default();
                if !sift_col_delta_decode_move(ptr::null(), item.rec, &h, &mut mv) {
                    return Err(SiftError::invariant("staged index column delta missing new TID"));
                }
                cache.insert_staged_move(mv.new_tid, item.anchor_tid);
            }
            cache.mark_staged_built();
        }
        Ok(cache.find_staged_move(tid))
    }
}
#[repr(C)]
pub(crate) struct LocateCurrent<'a> {
    index: &'a HostRel,
    store: &'a CSiftF2Store,
    tail: core::cell::RefCell<Option<&'a mut CSiftPartTailView>>,
    range: Option<&'a CF2KeyRange>,
}
impl LocateCurrent<'_> {
    pub(crate) fn accepts(
        &self,
        gb: &CSiftF2GranuleBufPrefix,
        entry: &CSiftPartitionEntry,
        row: c_int,
    ) -> Result<bool, SiftError> {
        unsafe {
            super::pg_op::cd_gate(super::pg_op::sift_cd_pg_locate_gate)?;
            let mut rebuilt = false;
            let ok = {
                let pgen = (*gb.pin).part_gen;
                let tid = *gb.tids.add(row as usize);
                crate::f2::storage::col_delta::remap::remap_is_current_impl(
                    self.index,
                    entry,
                    pgen,
                    gb.granule_id,
                    row as u16,
                    tid,
                    self.tail.borrow_mut().as_deref_mut(),
                    &mut rebuilt,
                )
            };
            if rebuilt {
                REMAP_BUILDS.fetch_add(1, Ordering::Relaxed);
            }
            ok
        }
    }
    pub(crate) fn remap(&self, view: &CPlanSnapshotPrefix, tid: u64, loc: &mut CSiftF2Loc) -> Result<bool, SiftError> {
        unsafe {
            REMAP_MISSES.fetch_add(1, Ordering::Relaxed);

            let mut end = 0i32;
            let first = sift_f2_key_partitions(
                sift_pg_base::guard::opt_slice(view.partitions().as_ptr().cast(), view.npartitions()),
                self.range,
                &mut end,
            );
            for i in first..end {
                check_interrupts()?;
                let iu = i as usize;
                let entry = view.partitions()[iu];
                if view.partition_nparts(iu) == 0
                    || ((entry.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 && entry.pend_del_blk == INVALID_BLK)
                {
                    continue;
                }
                let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
                let mut rebuilt = false;
                let tail_p = self.tail.borrow().is_some().then_some(&mut tv);
                let hit = remap_lookup_impl(self.index, &entry, view.manifest_version, tid, tail_p, &mut rebuilt)?;
                if rebuilt {
                    REMAP_BUILDS.fetch_add(1, Ordering::Relaxed);
                }
                if hit.part_gen == 0 {
                    continue;
                }
                super::pg_op::cd_gate(super::pg_op::sift_cd_pg_locate_gate)?;
                let mut matched = false;
                let _ = view.try_visit_parts(self.index, iu, |d| {
                    if d.part_gen == hit.part_gen {
                        if pg_try_call(|| {
                            sift_f2_locate_ordinal(self.index, self.store, &entry, d, hit.granule_id, hit.row, loc)
                        })? {
                            if let Some(tail) = self.tail.borrow_mut().as_deref_mut() {
                                *tail = tv;
                            }
                            matched = true;
                            return Ok(core::ops::ControlFlow::Break(()));
                        }
                    }
                    Ok(core::ops::ControlFlow::Continue(()))
                })?;
                if matched {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}
fn locate_published_impl(
    index: &HostRel,
    store: &CSiftF2Store,
    tid: u64,
    loc: &mut CSiftF2Loc,
    tail: Option<&mut CSiftPartTailView>,
    range: Option<&CF2KeyRange>,
    pins: Option<&sift_abi::HostMemCtx>,
) -> Result<bool, SiftError> {
    unsafe {
        if sift_pg_base::pg::externs::RecoveryInProgress() {
            return Err(SiftError::invariant("sift: only a writer locates a published row by its column delta remaps"));
        }
        let current = LocateCurrent { index, store, tail: core::cell::RefCell::new(tail), range };
        locate_published(pins, index, store, tid, range, Some(current), loc)
    }
}
pub fn sift_cdi_locate_published(
    index: &HostRel,
    store: &CSiftF2Store,
    st: Option<&mut CTxnStage>,
    tid: u64,
    loc: &mut CSiftF2Loc,
    tail: Option<&mut CSiftPartTailView>,
    range: Option<&CF2KeyRange>,
) -> bool {
    run_pg_out(Some(index), false, || unsafe {
        let pins = match st {
            Some(st) => stage_cache(st)?.visit_cx.as_ref(),
            None => None,
        };
        locate_published_impl(index, store, tid, loc, tail, range, pins)
    })
}
#[inline]
pub(crate) fn flush_remapped_delete_inner(open: &HostRel, st: &mut CTxnStage, tid: u64) -> Result<(), SiftError> {
    if staged_move_find(st, tid)?.is_none() {
        return Ok(());
    }
    stage_event(open, st, SIFT_STAGE_FLUSH)
}
pub extern "C" fn sift_cdi_flush_remapped_delete(index: Option<&HostRel>, st: Option<&mut CTxnStage>, tid: u64) {
    let (Some(open), Some(st)) = (index, st) else { return };
    run_pg(Some(open), || flush_remapped_delete_inner(open, st, tid));
}
use sift_table_f2::col_delta::chain::index_max_pages;
fn stage_event(index: &HostRel, st: &mut CTxnStage, event: u64) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| crate::host::sift_col_delta_stage_event(index.as_ptr(), st, event as c_int, 0, 0))?;
        sift_cdi_cache_staged_changed(st);
        Ok(())
    }
}
struct RowUpdate<'a> {
    index: &'a HostRel,
    range: Option<&'a CF2KeyRange>,
    relation: &'a CSiftF2Rel,
    store: &'a CSiftF2Store,
    diff: &'a CSiftF2DiffResult,
    old_tid: u64,
    new_tid: u64,
    xid: u32,
    cmax: u32,
    is_sub: bool,
    queued: bool,
}
fn stage_update_impl(st: &mut CTxnStage, update: RowUpdate<'_>) -> Result<bool, SiftError> {
    let RowUpdate { index, range, relation: f, store, diff: res, old_tid, new_tid, xid, cmax, is_sub, queued } = update;
    unsafe {
        let mut schema = ptr::null();
        sift_cd_pg_col_info(
            index.as_ptr(),
            ptr::null(),
            0,
            ptr::null_mut(),
            &mut schema,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let nchanged = res.leaves.nchanged.max(0) as usize;
        if let Some(shape) = index.index().filter(|shape| shape.unique) {
            for i in 0..nchanged {
                let attno = ((*schema).cols()[res.leaves.leaf[i] as usize]).attno;
                if i32::from(attno) <= shape.keys as i32 {
                    return Ok(false);
                }
            }
        }
        let mut absent = [false; 9];
        let key_leaf = f.key_leaf();
        for i in 0..nchanged {
            let leaf = res.leaves.leaf[i] as usize;
            let is_k = key_leaf.get(leaf).copied().unwrap_or(false);
            let cell = &res.leaves.cell[i];
            let present = sift_granule::key_row_present(cell.isnull, cell.tag);
            absent[i] = is_k && !present;
        }
        let mut cols = [CSiftColDeltaCol::default(); SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR];
        let mut flags = 0u8;
        let ncols = sift_cdi_prepare(
            &mut cols,
            &mut flags,
            is_sub,
            &f.spec.time_cols,
            new_tid,
            f.kinds(),
            &res.leaves,
            &absent,
        );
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
        let anchor_tid = staged_move_find(st, old_tid)?.unwrap_or(old_tid);
        let visit_cx = stage_cache(st)?.visit_cx;
        let mut loc: CSiftF2Loc = FromZeros::new_zeroed();
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        if !locate_published_impl(index, store, anchor_tid, &mut loc, Some(&mut tv), range, visit_cx.as_ref())? {
            if st.routing.entry.part_id == 0 {
                let lo = range.map_or(ptr::null(), |r| r.lo.as_ptr());
                sift_pg_base::host_result!(sift_cd_pg_stage_peek_route(
                    index.as_ptr(),
                    ptr::from_mut(&mut *st).cast(),
                    lo
                ))?;
            }
            return Ok(false);
        }

        let gb = &*loc.gb.cast::<CSiftF2GranuleBufPrefix>();
        let target = CSiftColDeltaTarget {
            part_gen: (*gb.pin).part_gen,
            granule_id: gb.granule_id,
            row_ordinal: loc.row,
            tid: old_tid,
        };
        sift_f2_gbuf_unref(&*loc.gb.cast());
        let len =
            sift_col_delta_encode(rec.as_mut_ptr(), rec.len() as u32, &target, xid, cmax, flags, cols.as_ptr(), ncols);
        let anchor = cd_anchor_of(&tv);
        let chain_pages = if tv.has_col_delta { anchor.npages as u32 } else { 0 };
        let host = st.host_stage.cast::<CSiftColDeltaStage>().as_ref();
        let cache = &mut stage_cache(st)?.moves;
        let staged_bytes = if let Some(host_stage) = host {
            let ent = cache.part_entry_mut(loc.entry.part_id);
            if !ent.staged_valid {
                ent.staged_bytes = sift_col_delta_stage_part_bytes(&*host_stage, loc.entry.part_id);
                ent.staged_valid = true;
            }
            ent.staged_bytes
        } else {
            0
        };
        let staged_pages = (staged_bytes.saturating_add(CD_PAGE_ROOM - 1) / CD_PAGE_ROOM) as u32;
        let pinned_cap = index_max_pages(loc.entry.total_bytes, CD_MAX_PAGES);
        let mut cap = CD_MAX_PAGES;
        if chain_pages.saturating_add(staged_pages) >= pinned_cap {
            let pinned = if cache.pinned_checked {
                cache.pinned
            } else {
                let p = horizon_pinned(index)?;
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
                f.ncols() as i32,
                len.saturating_sub(hdr_sz),
                chain_pages,
                staged_pages,
            )
        {
            return Ok(false);
        }
        if !queued && !st.rows.drop_at(new_tid)? {
            return Ok(false);
        }
        stage_record(st, &loc.entry, &rec[..len as usize], anchor_tid)?;
        let cache = &mut stage_cache(st)?.moves;
        if cache.is_staged_built() {
            cache.insert_staged_move(new_tid, anchor_tid);
        }
        let ent = cache.part_entry_mut(loc.entry.part_id);
        if ent.staged_valid {
            ent.staged_bytes = ent.staged_bytes.wrapping_add(len as u64);
        }
        if host_stage_of(st).is_some_and(|host| host.bytes >= CD_STAGE_BYTES) {
            stage_event(index, st, SIFT_STAGE_PRESSURE)?;
        }
        Ok(true)
    }
}
pub extern "C" fn sift_cdi_stage_update(
    queued: bool,
    env: Option<&sift_abi::handles::SiftF2DiffEnv>,
    st: Option<&mut CTxnStage>,
    oldt: Option<&mut sift_pg_sys::pg::HeapTupleData>,
    newt: Option<&mut sift_pg_sys::pg::HeapTupleData>,
    old_tid: u64,
    index_unchanged: bool,
) -> bool {
    let (Some(env), Some(st), Some(oldt), Some(newt)) = (env, st, oldt, newt) else { return false };
    let (env, st, oldt, newt) = (ptr::from_ref(env), ptr::from_mut(st), ptr::from_mut(oldt), ptr::from_mut(newt));
    unsafe {
        let (mut index, mut range) = (ptr::null_mut(), ptr::null());
        let f = sift_cd_pg_diff_env_info(env, &mut index, &mut range);
        run_pg_out(index.as_ref(), false, || {
            let index = &*index;
            let (mut new_tid, mut xid, mut cmax, mut is_sub) = (0u64, 0u32, 0u32, false);
            sift_pg_base::host_result!(sift_cd_pg_upd_tuple_info(
                oldt,
                newt,
                &mut new_tid,
                &mut xid,
                &mut cmax,
                &mut is_sub
            ))?;
            let mut diff: CSiftF2DiffResult = FromZeros::new_zeroed();
            let store = pg_try_call(|| -> Result<_, sift_host::SiftError> {
                let store = crate::storage::store::sift_f2_store_open(index.as_ptr());
                if !queued && !crate::storage::l0::ops::stage::api::sift_stage_holds_row(index, new_tid) {
                    return Ok(None);
                }
                if index_unchanged && index.index().is_some_and(|shape| shape.keys == shape.columns) {
                    diff.pred = SIFT_PRED_BOTH;
                } else {
                    diff = crate::storage::root::stor::sift_r3_diff_update_try(&*env.cast(), &*oldt, &*newt)?;
                }
                if diff.pred != SIFT_PRED_BOTH
                    || diff.key_changed
                    || diff.leaves.rejected
                    || (crate::host::bindings().scope.sift_f2_scope_reads_any)(
                        index.as_ptr(),
                        diff.leaves.leaf.as_ptr(),
                        diff.leaves.nchanged,
                    )
                {
                    return Ok(None);
                }
                Ok(Some(store))
            })??;
            let Some(store) = store else { return Ok(false) };
            stage_update_impl(
                &mut *st,
                RowUpdate {
                    index,
                    range: range.as_ref(),
                    relation: &*f,
                    store: &*store,
                    diff: &diff,
                    old_tid,
                    new_tid,
                    xid,
                    cmax,
                    is_sub,
                    queued,
                },
            )
        })
    }
}
