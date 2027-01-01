use super::maintenance_hooks::*;
use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::init_srf;
use crate::col::pg_prim::sift_cpg_palloc;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_log_maint, sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mem_budget, sift_cpg_tuple_form_datum, sift_cpg_wt_begin, sift_cpg_wt_finish,
};
use crate::core::batch::sift_cbatch_create;
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::maintenance_callbacks::{seg_set_xstamp_entry, seg_xstamp_of_entry};
use crate::leaf::pg;

use crate::maint::inspect_orch::{
    ExtRowC, sift_rs_maint_extents_emit, sift_rs_maint_index_info_scan, sift_rs_maint_leaves_emit,
    sift_rs_maint_leaves_scan, sift_rs_maint_repair_scan, sift_rs_maint_segments_sql,
};
use crate::maint::merge::driver::sift_rs_maint_rewrite_due_idx;
use crate::maint::merge::step::sift_rs_maint_scope_merge_step;
use crate::maint::scope_refill::{
    scope_refill_ref, sift_rs_maint_scope_run_add, sift_rs_maint_scope_run_batch, sift_rs_maint_scope_run_begin,
    sift_rs_maint_scope_run_write_wrap,
};
use crate::maint::sql_worker::PromotePrepC;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::ScopeFillState;
use crate::scope::fill::sift_scope_fill_stamps;
use crate::scope::floor_sample::sift_rs_scope_floor_lower;
use crate::seg::core_exports::column_directory;
use crate::store::eng::{sift_xstamp_make, sift_xstamp_settle};
use crate::table::col::api::SiftColSchema;
use crate::track::drop::sift_rs_col_track_clean_orphans;
use crate::track::track::{sift_rs_col_track_rearm, sift_rs_col_track_rearmable, sift_rs_col_track_rebaseline};
use crate::wbuf::arena::sift_rs_cwbuf_arena_drop;
use crate::wbuf::lookup::{sift_rs_cwbuf_pages, sift_rs_cwbuf_summary};
use crate::wbuf::pending::sift_rs_cwbuf_flag_sealed;
use crate::wbuf::stream::{
    sift_cwbuf_stream_batches, sift_cwbuf_stream_rows, sift_rs_cwbuf_stream_close, sift_rs_cwbuf_stream_next,
    sift_rs_cwbuf_stream_open, sift_rs_cwbuf_stream_rewind,
};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::CallArgs;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::externs::GetCurrentTimestamp;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::externs::relation_close;
use sift_pg_base::pg::externs::table_close;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork;
use sift_pg_base::pg::server::relation_open;
use sift_pg_base::pg::server::table_open;
use sift_pg_core::sys::root::extent::SiftExtent;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
/// The call of an SQL function.
#[derive(Copy, Clone)]
pub(super) struct IndexCall<'a>(&'a HostCallInfo);
/// The rows that a set-returning function gives back.
#[derive(Copy, Clone)]
pub(super) struct SqlRows(*mut c_void);
impl<'a> IndexCall<'a> {
    /// The call of a function whose first argument is the OID of an index.
    pub(super) const fn new(call: &'a HostCallInfo) -> Self {
        Self(call)
    }
    pub(super) fn index_id(self) -> u32 {
        self.0.args().value(0)
    }
    pub(super) fn flag(self, argument: usize) -> bool {
        self.0.args().value(argument)
    }
    pub(super) fn null(self) -> usize {
        unsafe { sift_pg_base::sys::pg_set_fcinfo_isnull(self.0.as_ptr().cast(), true) };
        0
    }
    pub(super) fn record<const N: usize>(self, values: [usize; N], nulls: [bool; N]) -> Result<usize, SiftError> {
        host_out(0, |out, eb| unsafe { sift_cpg_tuple_form_datum(self.0, values.as_ptr(), nulls.as_ptr(), out, eb) })
    }
    pub(super) fn rows(self) -> Result<SqlRows, SiftError> {
        Ok(SqlRows(unsafe { init_srf(self.0) }?.as_ptr().cast()))
    }
}
/// An index that an SQL function has open. Dropping it closes it, and ends the maintenance lock of a repair.
pub(super) struct InspectedIndex {
    index: *mut HostRel,
    repair: bool,
}
impl Drop for InspectedIndex {
    fn drop(&mut self) {
        unsafe {
            if self.repair {
                let _ = host_result!(sift_cpg_maint_unlock(&*self.index));
            }
            index_close(self.index, if self.repair { ROW_EXCLUSIVE_LOCK } else { ACCESS_SHARE_LOCK });
        }
    }
}
/// What the status of an index says about its maintenance.
pub(super) struct IndexStatus<'a> {
    pub(super) rewrite: Option<&'a CStr>,
    pub(super) name: &'a CStr,
    pub(super) heap: u32,
    /// The last vacuum of the table, its changes since then, and how many bring the next one.
    pub(super) table: Option<[i64; 3]>,
    pub(super) requested_at: i64,
    pub(super) async_on: bool,
    pub(super) recovery: bool,
    pub(super) temporary: bool,
}
/// The size of an index and of what it stores.
pub(super) struct IndexSize<'a> {
    pub(super) simd: &'a CStr,
    pub(super) free_blocks: [i64; 3],
    pub(super) columns: i64,
    /// Whether maintenance runs on it now, none on a standby.
    pub(super) busy: Option<bool>,
    pub(super) rows: i64,
    pub(super) bytes: i64,
    pub(super) units: i64,
    pub(super) preagg: [i64; 2],
    pub(super) buffers: c_int,
}
/// # Safety
/// The name, if there is one, is a C string that stays readable for `'a`.
unsafe fn name_of<'a>(name: Option<PgRef<'a, c_char>>) -> Option<&'a CStr> {
    name.map(|name| unsafe { CStr::from_ptr(name.as_ptr()) })
}
impl InspectedIndex {
    /// Opens an index of Format 1. `usage` names the function in the error for another relation.
    pub(super) fn open(relid: u32, usage: Option<&'static CStr>) -> Result<Self, SiftError> {
        let usage = usage.map_or(ptr::null(), CStr::as_ptr);
        let index = pg::run(|eb| unsafe { pg::raw::inspect_expect(u64::from(relid), usage.cast(), eb) })?;
        Ok(Self { index: ptr::with_exposed_provenance_mut(index as usize), repair: false })
    }
    pub(super) fn open_for_repair(relid: u32) -> Result<Self, SiftError> {
        let command = c"sift.col_repair()".as_ptr().cast();
        let index = unsafe {
            pg::run(|eb| pg::raw::prevent_command_if_read_only(command, eb))?;
            let index = pg::run(|eb| pg::raw::mops_open_maintain(u64::from(relid), eb))?.cast();
            if let Err(err) = host_result!(sift_cpg_maint_lock(&*index, true, &mut false)) {
                index_close(index, ROW_EXCLUSIVE_LOCK);
                return Err(err);
            }
            index
        };
        Ok(Self { index, repair: true })
    }
    pub(super) fn directory(&self, col_dir: bool) -> Result<WorkerDirectory, SiftError> {
        unsafe { read_directory(&*self.index, col_dir) }
    }
    /// Why the index needs a rewrite, none when it does not.
    pub(super) fn rewrite_reason(&self) -> Result<Option<&CStr>, SiftError> {
        unsafe {
            let why = sift_rs_maint_rewrite_due_idx(&*self.index)?;
            Ok(name_of(PgRef::from_raw(why)))
        }
    }
    pub(super) fn status(&self) -> Result<IndexStatus<'_>, SiftError> {
        let rewrite = self.rewrite_reason()?;
        unsafe {
            let heapoid = (*self.index).indexed_table().unwrap_or_default();
            let heap = guard(|| relation_open(heapoid, ACCESS_SHARE_LOCK))?;
            let read = cpg_dir_read(&*self.index).map(|CpgDirRead { snap, meta, .. }| {
                let mut eb = SiftErrBuf::default();
                let (_, name) = sift_pg_base::pg::pg_try_eb_or(&mut eb, core::ptr::null(), || {
                    crate::build::pg::choices_par::sift_col_index_ref(self.index.cast())
                });
                let (_, table) = pg::raw::pgstat_fetch_stat_tabentry(heap.cast(), &mut eb);
                let status = IndexStatus {
                    rewrite,
                    name: name_of(PgRef::from_raw(name.cast())).unwrap_or_default(),
                    heap: heapoid,
                    table: (table.0 != 0).then_some([table.1, table.2, table.3]),
                    requested_at: pg::maint_requested_at(meta.cast()).4,
                    async_on: pg::worker_env().5,
                    recovery: pg::recovery_in_progress() != 0,
                    temporary: pg::relation_uses_local_buffers(&*self.index),
                };
                sift_cpg_dir_free(snap);
                status
            });
            relation_close(heap, ACCESS_SHARE_LOCK);
            read
        }
    }
    pub(super) fn size(&self, dir: &WorkerDirectory) -> Result<IndexSize<'_>, SiftError> {
        let (index, segments) = (self.index, dir.segments());
        unsafe {
            let plain = sift_pg_base::pg::pg_try_call(|| crate::store::directory_exports::sift_dir_alloc(dir.nsegs))?;
            let free = pg::run(|eb| pg::raw::store_free_stats(index.cast(), eb))?;
            let recovery = pg::recovery_in_progress() != 0;
            let busy = (!recovery).then(|| {
                sift_pg_base::pg::pg_try_call(|| {
                    u64::from(sift_pg_bm25::planner_maintenance::exports_plan::sift_maintenance_busy(index.cast()))
                })
                .is_ok_and(|busy| busy != 0)
            });
            let mut size = IndexSize {
                simd: name_of(PgRef::from_raw(ptr::with_exposed_provenance(free.0 as usize))).unwrap_or_default(),
                free_blocks: [free.1, free.2, free.3],
                columns: free.4,
                busy,
                rows: 0,
                bytes: 0,
                units: 0,
                preagg: [0; 2],
                buffers: 0,
            };
            let IndexSize { rows, bytes, units, preagg: [groups, group_units], buffers, .. } = &mut size;
            let plain_segments = plain.cast::<crate::store::ops::CSiftDirSnapshot>().add(1).cast();
            let count = &raw mut (*plain.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs;
            let cx = sift_cpg_mcxt_current();
            sift_rs_maint_index_info_scan(
                &*index,
                &*cx,
                segments,
                sift_pg_base::guard::opt_slice_mut(plain_segments, segments.len()),
                &mut *count,
                rows,
                bytes,
                units,
                groups,
                group_units,
                buffers,
            )?;
            size.units += crate::seg::core_exports::sift_cseg_dir_units(
                (*plain.cast::<crate::store::ops::CSiftDirSnapshot>()).segs_slice(),
            ) as i64;
            sift_cpg_dir_free(plain.cast());
            Ok(size)
        }
    }
    pub(super) fn space(&self) -> Result<(SpaceC, u64, i64), SiftError> {
        let mut space = SpaceC::default();
        let target = unsafe {
            pg::run(|eb| pg::raw::store_extent_map(self.index.cast(), true, (&raw mut space).cast(), eb))?;
            sift_pg_base::pg::pg_try_call(|| crate::store::entry::sift_maint_shrink_target(&*self.index))?
        };
        Ok((space, u64::from(target.0), target.1))
    }
    pub(super) fn repair(&self, dir: &WorkerDirectory, dry: bool, rows: SqlRows) -> Result<(), SiftError> {
        let rsi = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(rows.0.cast()) }
            .ok_or_else(|| SiftError::invariant("missing ReturnSetInfo"))?;
        unsafe { sift_rs_maint_repair_scan(&*self.index, &*sift_cpg_mcxt_current(), dir.segments(), dry, rsi) }
    }
    pub(super) fn list_extents(&self, rows: SqlRows) -> Result<(), SiftError> {
        let rsi = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(rows.0.cast()) }
            .ok_or_else(|| SiftError::invariant("missing ReturnSetInfo"))?;
        unsafe {
            let size = 256 * size_of::<ExtRowC>();
            let list = sift_cpg_palloc(None, size, false)?;
            let mut extents = ExtRowsC { row: list.cast(), n: 0, max: 256 };
            pg::run(|eb| pg::raw::store_extent_map(self.index.cast(), false, (&raw mut extents).cast(), eb))?;
            sift_rs_maint_extents_emit(rsi, sift_pg_base::guard::opt_slice_mut(extents.row, extents.n.max(0) as usize))
        }
    }
    pub(super) fn list_segments(&self, dir: &WorkerDirectory, rows: SqlRows) -> Result<(), SiftError> {
        let rsi = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(rows.0.cast()) }
            .ok_or_else(|| SiftError::invariant("missing ReturnSetInfo"))?;
        let (segments, tombs) = (dir.segments(), dir.tomb_segment);
        unsafe { sift_rs_maint_segments_sql(rsi, &*self.index, &*sift_cpg_mcxt_current(), segments, tombs) }
    }
    pub(super) fn list_leaves(&self, dir: &WorkerDirectory, rows: SqlRows) -> Result<(), SiftError> {
        let rsi = unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(rows.0.cast()) }
            .ok_or_else(|| SiftError::invariant("missing ReturnSetInfo"))?;
        let columns = dir.ncols.max(1);
        let (mut chunks, mut bytes) = (vec![0i64; columns * 5], vec![0i64; columns]);
        let (mut dicts, mut dict_bytes) = (vec![0i64; columns], vec![0i64; columns]);
        let (mut paths, mut types) = (vec![None; columns], vec![None; columns]);
        unsafe {
            let schema = &*dir.schema;
            sift_rs_maint_leaves_scan(
                &*self.index,
                &*sift_cpg_mcxt_current(),
                schema,
                dir.segments(),
                &mut chunks,
                &mut bytes,
                &mut dicts,
                &mut dict_bytes,
            )?;
            let leaves = schema.cols();
            for (leaf, (path, kind)) in leaves.iter().zip(paths.iter_mut().zip(&mut types)) {
                let leaf = ptr::from_ref(leaf).cast::<sift_abi::ffi::CSiftColDef>().cast_mut();
                let names = pg::run(|eb| pg::raw::col_leaf_path(self.index.cast(), leaf, eb))?;
                (*path, *kind) = (
                    name_of(PgRef::from_raw(names.0.cast_const().cast())),
                    name_of(PgRef::from_raw(names.1.cast_const().cast())),
                );
            }
            sift_rs_maint_leaves_emit(rsi, schema, &paths, &types, &chunks, &bytes, &dict_bytes)
        }
    }
}
pub(super) unsafe fn prepare_promotion(
    relation: &HostRel,
    snap: &sift_pg_base::abi::engine::CSiftDirSnapshot,
    pending: &[usize],
    sealed: Option<usize>,
    pp: &mut PromotePrepC,
) -> Result<(), SiftError> {
    let index = relation.as_ptr();
    let snap = ptr::from_ref(snap).cast_mut();
    unsafe {
        let segs_sl = crate::store::ops::column_entries(&*snap.cast());
        for &k in pending {
            let e = &segs_sl[k];
            let mut chg = StampChg { seg_gen: e.seg_gen, stamp: seg_xstamp_of_entry(e) };
            if !sift_xstamp_settle(&mut chg.stamp) || chg.stamp.open == 0 {
                let mut ma = DirMutArg { kind: 1, data: (&raw mut chg).cast() };
                host_result!(ma.apply(relation))?;
            }
        }
        let Some(idx) = sealed else {
            return Ok(());
        };
        let s_ref = &segs_sl[idx];
        let s = ptr::from_ref(s_ref);
        let cur = sift_cpg_mcxt_current();
        let cx = host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_mcxt_create(cur.as_ref(), c"sift_col promote".as_ptr(), false, out, eb)
        })?;
        core::mem::forget(sift_pg_base::pg::PgMcxtGuard::switch(cx));
        let old = ptr::null_mut();
        let rc = pg::run(|eb| pg::raw::private_relation(index.cast(), true, cx.cast(), eb))?;
        let schema = rc.2;
        let policy = rc.3;
        let pagg_ptr = rc.4.cast::<SiftCPaggSpecC>();
        let cut = rc.5.cast::<c_int>();
        let ncut = rc.7 as c_int;
        let key_cut = rc.10;
        let track = rc.11;
        let mut ps = Box::new(PromoteState {
            index,
            s,
            cx,
            track,
            neu: [SiftSegEntry::default(); 1 + SIFT_SCOPE_MAX],
            nneu: 1,
            nb: 0,
            records: 0,
            start: GetCurrentTimestamp(),
            rw: *pagg_ptr,
            xw: sift_pg_base::zero::FromZeros::new_zeroed(),
            stamps: SiftScopeStampsC::default(),
            st: ptr::null_mut(),
            ba: ptr::null_mut(),
            wt: ptr::null_mut(),
            fill: ptr::null_mut(),
            sf: ptr::null_mut(),
        });
        host_result!(sift_rs_cwbuf_flag_sealed(&*index, &*s.cast()))?;
        (ps.records, _) = sift_rs_cwbuf_summary(&*index, &*s.cast())?;
        let (stream, xw) = sift_rs_cwbuf_stream_open(&*index, &*s.cast(), &*schema)?;
        ps.xw = xw;
        ps.st = Box::into_raw(stream);
        ps.nb = sift_cwbuf_stream_batches(&*ps.st);
        ps.ba = sift_cbatch_create(cx, schema);
        if ps.nb > 0 {
            ps.wt = host_out(ptr::null_mut(), |out, eb| sift_cpg_wt_begin(&*index, 1, out, eb))?;
            let rows = sift_cwbuf_stream_rows(&*ps.st);
            let (fill, sf) = crate::maint::merge::hooks::maint_scope_fill_begin_rs(relation, &*cx, rows)?;
            ps.fill = fill;
            ps.sf = sf;
        }
        let ufloor = maint_floor_rows_rs(relation).unwrap_or(0);
        let ac = sift_pg_base::pg::pg_try_call(|| u64::from(crate::store::eng::sift_colk_aim_rows(&*index.cast())))
            .unwrap_or(0);
        let qc = crate::leaf::helpers::maintenance_index_info(relation);
        let ps_ptr = Box::into_raw(ps);
        let ps_r = &mut *ps_ptr;
        *pp = PromotePrepC {
            cx,
            old_cx: old,
            wt: ps_r.wt,
            st: ps_r.st,
            schema,
            policy: policy.cast(),
            pagg: &raw mut ps_r.rw,
            fill: ps_r.fill,
            s_flags: s_ref.flags,
            is_index: qc.8,
            key_cut,
            cut,
            ncut,
            unit_floor: ufloor,
            aim: ac as u32,
            budget: sift_cpg_mem_budget(2, 1, 2),
            ba: ps_r.ba,
            neu0: &raw mut ps_r.neu[0],
            nb: ps_r.nb,
            fmt: sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed),
            ctx_state: ps_ptr.cast(),
        };
        Ok(())
    }
}
pub(super) unsafe fn finish_write(ps: &mut PromoteState, fmt: c_int, index_rows: u64) -> Result<(), SiftError> {
    unsafe {
        if !ps.sf.is_null() {
            let sf_ref = sift_pg_base::pg::borrow::PgRef::from_raw(ps.sf)
                .ok_or_else(|| sift_host::SiftError::invariant("missing scope fill"))?;
            let mut run = sift_rs_maint_scope_run_begin(&*ps.index, sf_ref, &*ps.cx)?;
            sift_rs_cwbuf_stream_rewind(&mut *ps.st)?;
            loop {
                if !sift_rs_cwbuf_stream_next(&mut *ps.st, &mut *ps.ba)? {
                    break;
                }
                sift_rs_maint_scope_run_batch(&mut run, &*ps.ba)?;
                let nr = (&*ps.ba).nrows;
                sift_rs_maint_scope_run_add(&mut run, &*ps.ba, 0, nr)?;
            }
            let wt_ref = sift_pg_base::pg::borrow::PgRef::from_raw(ps.wt)
                .ok_or_else(|| sift_host::SiftError::invariant("missing write transaction"))?;
            let nw = sift_rs_maint_scope_run_write_wrap(
                &mut run,
                wt_ref,
                sift_pg_base::pg::borrow::PgRef::from_raw(ps.fill),
                index_rows,
                fmt,
                &mut ps.neu[1..],
            )?;
            ps.nneu += nw;
            drop(run);
            for i in 1..(ps.nneu as usize) {
                ps.neu[i].flags |= ps.neu[0].flags & B2_SEG_ROOTS;
            }
            sift_scope_fill_stamps(ScopeFillState::borrow(&*ps.sf.cast()), &mut ps.stamps);
        }
        crate::conn::pg::dispatch::sift_conn_fill_end(ps.fill.cast::<crate::abi::bm::SiftColFillC>().as_mut());
        if ps.track {
            seg_set_xstamp_entry(&mut ps.neu[0], sift_xstamp_make(&mut *(&raw mut ps.xw).cast()));
        }
        host_result!(sift_cpg_wt_finish(ps.wt))
    }
}
pub(super) unsafe fn commit_promotion(ps: Box<PromoteState>, rows: u64, success: bool) -> Result<(), SiftError> {
    if let Some(st) = unsafe { sift_pg_base::guard::take_raw_box(ps.st) } {
        sift_rs_cwbuf_stream_close(st)?;
    }
    if success {
        unsafe {
            let (npages, pages) = sift_rs_cwbuf_pages(&*ps.index, &*ps.s.cast())?;
            if ps.stamps.n > 0 {
                sift_rs_scope_floor_lower(&*ps.index.cast(), &ps.stamps)?;
            }
            let s_gen = (&*ps.s).seg_gen;
            pg::run(|eb| {
                pg::raw::maint_promote_n(
                    ps.index.cast(),
                    s_gen,
                    ps.records,
                    ps.neu.as_ptr().cast(),
                    if ps.nb > 0 { i64::from(ps.nneu) } else { 0 },
                    pages.cast(),
                    i64::from(npages),
                    ps.start,
                    rows,
                    eb,
                )
            })?;
            return sift_rs_cwbuf_arena_drop(&*ps.index, s_gen);
        }
    }
    Ok(())
}
pub(super) unsafe fn build_merge(index: &HostRel, gap: u32, gapn: u32, workers: c_int) -> Result<(), SiftError> {
    let index = index.as_ptr();
    if gapn > 0 {
        let mut ext = SiftExtent { start: gap, nblocks: gapn };
        unsafe {
            pg::run(|eb| {
                pg::raw::directory_change(index.cast(), core::ptr::null_mut(), (&raw mut ext).cast(), 1, 0, true, eb)
            })?;
        }
    }
    let mc = unsafe { pg::run(|eb| pg::raw::merge_transaction(i64::from(workers), index.cast(), eb))? };
    if mc != 0 || gapn > 0 {
        unsafe {
            host_result!(sift_cpg_maint_lock(&*index, true, &mut false))?;
            let _ = sift_pg_base::pg::pg_try_call(|| crate::store::entry::sift_recycle(index.cast()));
            let _ = sift_pg_base::pg::pg_try_call(|| crate::store::entry::sift_maint_orphan_sweep(index.cast()) as u64);
            let _ = pg::run(|eb| pg::raw::col_options(index.cast(), eb));
            return host_result!(sift_cpg_maint_unlock(&*index));
        }
    }
    Ok(())
}
pub(super) unsafe fn rebaseline_track(index: &HostRel, heap: &HostRel, start: i64, eb: &mut SiftErrBuf) -> bool {
    unsafe {
        let mut done = false;
        let _ = crate::guard::run_ffi(eb, || {
            done = sift_rs_col_track_rebaseline(index, heap)?;
            Ok(())
        });
        if done {
            let msg = c"column track re-baseline finished";
            let _ = sift_cpg_log_maint(index, msg.as_ptr(), start, -1, -1, eb);
        }
        done
    }
}
pub(super) unsafe fn track_step(index: &HostRel) -> Result<c_int, SiftError> {
    let index_ref = index;
    let index = index.as_ptr();
    unsafe {
        let start = GetCurrentTimestamp();
        let mut step = 0; // SIFT_MSTEP_DONE
        let in_rec = pg::recovery_in_progress() != 0;
        let q = pg::index_state(index.cast());
        let ready = q.1 && pg::index_ready(index.cast()) != 0 && pg::indisvalid(&*index);
        let heapoid = (*index).indexed_table().unwrap_or_default();
        if !in_rec && ready && heapoid != 0 {
            let heap = guard(|| table_open(heapoid, ACCESS_SHARE_LOCK))?;
            if !crate::track::sift_col_track_on(index) {
                let mut cl = false;
                let _ = sift_rs_col_track_clean_orphans(heapoid, &mut cl);
                step = if cl { 0 } else { 2 };
            } else {
                let mut rable = false;
                let _ = sift_rs_col_track_rearmable(
                    {
                        let _h: *const sift_abi::HostRel = index;
                        _h.as_ref()
                    },
                    {
                        let _h: *const sift_abi::HostRel = heap;
                        _h.as_ref()
                    },
                    &mut rable,
                );
                if rable {
                    let lkc = pg::run(|eb| {
                        pg::raw::conditional_lock_relation_oid(
                            u64::from(heapoid),
                            i64::from(SHARE_ROW_EXCLUSIVE_LOCK),
                            eb,
                        )
                    })
                    .unwrap_or(0);
                    let mut armed = false;
                    if lkc != 0 {
                        let _ = sift_rs_col_track_rearm(
                            {
                                let _h: *const sift_abi::HostRel = index;
                                _h.as_ref()
                            },
                            {
                                let _h: *const sift_abi::HostRel = heap;
                                _h.as_ref()
                            },
                            &mut armed,
                        );
                    }
                    if !armed {
                        step = 2;
                    } else {
                        let _ = host_result!(sift_cpg_log_maint(
                            &*index,
                            c"column track triggers enabled again".as_ptr(),
                            start,
                            -1,
                            -1
                        ));
                        let _ = pg::run(|eb| pg::raw::worker_ok(index.cast(), 3, start, eb));
                        step = 1; // SIFT_MSTEP_MORE
                    }
                } else {
                    let mut eb = SiftErrBuf::default();
                    if rebaseline_track(index_ref, &*heap, start, &mut eb) {
                        let _ = pg::run(|eb| pg::raw::worker_ok(index.cast(), 3, start, eb));
                    }
                    let mut cl = false;
                    let _ = sift_rs_col_track_clean_orphans(heapoid, &mut cl);
                    step = if cl { 0 } else { 2 };
                }
            }
            table_close(heap, 0);
        }
        Ok(step)
    }
}
pub(super) unsafe fn run_worker(main_arg: usize, kind: c_int) -> Result<(), SiftError> {
    unsafe {
        let start = GetCurrentTimestamp();
        let mut errctx = [0u64; 4];
        let cc = pg::run(|eb| pg::raw::maint_worker_connect(main_arg as u64, errctx.as_mut_ptr().cast(), eb))?;
        let indexoid = cc as u32;
        let cx = sift_cpg_mcxt_current();
        let oid_s = CString::new(format!("{indexoid}")).unwrap_or_default();
        let mut name: *const c_char = oid_s.as_ptr();
        if kind == 2 {
            pg::run(|eb| {
                pg::raw::worker_transaction(
                    u64::from(indexoid),
                    cx.cast(),
                    (&raw mut name).cast(),
                    core::ptr::null_mut(),
                    2,
                    eb,
                )
            })?;
            return Ok(());
        }
        let sc = pg::run(|eb| pg::raw::maint_stay_begin(u64::from(indexoid), if kind == 1 { 3 } else { 2 }, eb))?;
        if sc == 0 {
            return Ok(());
        }
        let wc = pg::run(|eb| {
            pg::raw::worker_transaction(
                u64::from(indexoid),
                cx.cast(),
                (&raw mut name).cast(),
                core::ptr::null_mut(),
                i64::from(kind),
                eb,
            )
        })?;
        if wc == 0 {
            pg::run(|eb| pg::raw::maint_worker_stay(u64::from(indexoid), start, eb))?;
        }
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct WorkerDirectory {
    pub(super) snapshot: *mut sift_abi::handles::SiftDirSnapshot,
    segments: *mut SiftSegEntry,
    blocked_name: *mut core::ffi::c_char,
    schema: *mut SiftColSchema,
    pub(super) nsegs: c_int,
    pub(super) nblocks: i64,
    pub(super) high_water: i64,
    pub(super) blocked_code: i64,
    pub(super) last_shrink: i64,
    pub(super) tomb_segment: i64,
    pub(super) ncols: usize,
    pub(super) recovery: bool,
}
impl WorkerDirectory {
    /// The segments, which stay in the memory context of the read.
    pub(super) fn segments(&self) -> &[SiftSegEntry] {
        unsafe { opt_slice(self.segments, self.nsegs.max(0) as usize) }
    }
    /// What keeps the index from giving back its free end.
    pub(super) fn blocked_by(&self) -> &CStr {
        unsafe { name_of(PgRef::from_raw(self.blocked_name)) }.unwrap_or_default()
    }
}
pub(super) unsafe fn directory_segments(relation: &HostRel, column: bool) -> Result<CpgDirRead, SiftError> {
    if !column {
        return unsafe { cpg_dir_read(relation) };
    }
    let snap = column_directory(relation, false, false)?;
    let mut dir = CpgDirRead::default();
    dir.nsegs = snap.header().nsegs;
    dir.segs = unsafe { snap.0.add(1).cast() };
    dir.snap = core::mem::ManuallyDrop::new(snap).0.cast();
    Ok(dir)
}
pub(super) unsafe fn read_directory(index: &HostRel, col_dir: bool) -> Result<WorkerDirectory, SiftError> {
    unsafe {
        let CpgDirRead { snap, segs, nsegs, .. } = directory_segments(index, col_dir)?;
        let q = crate::leaf::helpers::maintenance_index_info(index);
        let index = index.as_ptr();
        let mut sc_ptr = ptr::null_mut();
        let mut ncols = 0u64;
        if q.8 {
            sc_ptr = pg::run(|eb| pg::raw::private_relation(index.cast(), false, ptr::null_mut(), eb))?.2;
            if let Some(sc_r) = sc_ptr.as_ref() {
                ncols = sc_r.ncols_raw() as u64;
            }
        }
        let nblocks = guard(|| RelationGetNumberOfBlocksInFork(index, 0))?;
        let tc = sift_pg_base::pg::pg_try_call(|| {
            if crate::tomb::runtime::sift_tomb_find_seg(snap.cast()).is_null() {
                0
            } else {
                crate::tomb::page_access::sift_tomb_entries(index.cast(), snap.cast())
            }
        })?;
        let mq = pg::maint_requested_at(snap.cast());
        let (hw, sb_blk, last_sh) = (mq.1 as u32, mq.2 as u32, mq.3);
        let sbc = sift_pg_core::sys::crt::misc::sift_shrink_block_name(sb_blk);
        Ok(WorkerDirectory {
            snapshot: snap.cast(),
            segments: segs,
            blocked_name: sbc.cast_mut(),
            schema: sc_ptr,
            nsegs,
            nblocks: i64::from(nblocks),
            high_water: i64::from(hw),
            blocked_code: i64::from(sb_blk),
            last_shrink: last_sh,
            tomb_segment: tc as i64,
            ncols: ncols as usize,
            recovery: pg::recovery_in_progress() != 0,
        })
    }
}
pub(super) fn sql_maintain_run(relid: u32) -> Result<bool, sift_host::SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::prevent_command_if_read_only(c"sift.col_maintain()".as_ptr().cast(), eb))?;
        let idx = pg::run(|eb| pg::raw::mops_open_maintain(u64::from(relid), eb))?;
        let res = pg::run(|eb| pg::raw::mops_rewrite(idx, eb));
        index_close(idx.cast(), ROW_EXCLUSIVE_LOCK);
        Ok(res? != 0)
    }
}
pub(crate) unsafe fn scope_stamp_conc(index: &HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::run(|eb| pg::raw::fill_wait(eb))?;
        if !scope_refill_ref(index, true)? {
            return Ok(());
        }
        while sift_rs_maint_scope_merge_step(index, true)? {}
        Ok(())
    }
}
pub(crate) unsafe fn worker_step_tx(indexoid: u32, last: bool, worked: bool) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let cx = sift_cpg_mcxt_current();
        let oid_s = CString::new(format!("{indexoid}")).unwrap_or_default();
        let mut name: *const c_char = oid_s.as_ptr();
        let mut ws = WorkerStepArg { last, worked, res: 0 };
        let wc = pg::run(|eb| {
            pg::raw::worker_transaction(
                u64::from(indexoid),
                cx.cast(),
                (&raw mut name).cast(),
                (&raw mut ws).cast(),
                3,
                eb,
            )
        })?;
        Ok(if wc != 0 { 2 } else { ws.res })
    }
}
pub(crate) unsafe fn worker_fail_sweep(indexoid: u32, cut: bool) -> Result<i64, sift_host::SiftError> {
    unsafe {
        pg::run(|err| pg::raw::set_current_statement_start_timestamp(err))?;
        let idx = pg::run(|err| pg::raw::try_open_index(u64::from(indexoid), i64::from(ROW_EXCLUSIVE_LOCK), err))?;
        let mut freed = 0i64;
        sift_pg_base::guard::call_host(|eb| {
            if !idx.is_null() {
                let q = pg::index_state(idx.cast());
                if q.1 && pg::recovery_in_progress() == 0 {
                    if cut {
                        let _ = pg::raw::mops_cut_free_end(idx.cast(), eb);
                    } else {
                        let mut got = false;
                        if sift_cpg_maint_lock(&*idx.cast(), false, &mut got, eb) == SiftStatus::Ok && got {
                            let (_, swc) = sift_pg_base::pg::pg_try_eb_or(eb, 0, || {
                                crate::store::entry::sift_maint_orphan_sweep(idx.cast()) as u64
                            });
                            freed = swc as i64;
                            let _ = sift_cpg_maint_unlock(&*idx.cast(), eb);
                            if freed > 0 {
                                let rname = sift_pg_base::cstr::cstr_lossy(q.3.cast());
                                let msg =
                                    format!("sift: returned {freed} blocks that no segment lists to index \"{rname}\"");
                                let m = CString::new(msg).unwrap_or_default();
                                let _ = pg::raw::report(
                                    15,
                                    0,
                                    m.as_ptr().cast(),
                                    c"A rewrite or merge that was shut down or failed had written them."
                                        .as_ptr()
                                        .cast(),
                                    ptr::null_mut(),
                                    eb,
                                );
                            }
                        }
                    }
                }
                index_close(idx.cast(), ROW_EXCLUSIVE_LOCK);
            }
            pg::raw::commit_transaction_command(eb).0
        })?;
        Ok(freed)
    }
}
