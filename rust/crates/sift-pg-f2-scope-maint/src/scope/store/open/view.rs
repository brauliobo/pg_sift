//! What a reader asks of an open scope.
use super::super::delta::api::sift_f2s_slot_dirty;
use super::super::ent_cb_rt::{ent_dead_count, ent_dead_rows};
use super::super::ent_rt::sift_f2s_owns;
use super::super::members_scan_rt::sift_f2s_members_cubes;
use super::super::over::core::{CSiftF2sSink, sift_rs_f2b_rowset_sink};
use super::super::over::dv::{SIFT_GONE_ABORT, prepare_gone, sift_rs_f2b_gone_sink};
use super::super::over::rt::{sift_f2s_added_cube, sift_f2s_key_runs, sift_f2s_rowset_member_sink};
use super::super::pg::pg_try_copy;
use super::super::slot_abi::CScopeRowsFull;
use super::super::slot_rt::sift_f2s_slot_of_gen;
use super::super::structs::CScopeRowSet;
use super::super::twohop_rt::live_members;
use super::{CScopeCfgFull, CScopeParts, CSiftScopeSpan, KeyCodes, ScopeHandle};
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeMetaC, SiftScopePartMapEntryC, SiftScopeRowsC, SiftScopeRowsFullC, SiftScopeShapeC,
};
use crate::scope::store::hot_cache::CSiftScopeNeedMask;
use crate::scope::store::io_api::sift_f2s_key_members;
use core::ops::Range;
use core::ptr;
use sift_abi::pg::INT8OID;
use sift_abi::{HostRel, HostScopeEntity, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::host::CScopeMemberArrays;
impl ScopeHandle {
    pub(crate) fn parts(&self) -> &CScopeParts {
        // SAFETY: the opener stored the parts, which live as long as the handle and change only through cells.
        unsafe { &*self.entity.arg }
    }
    pub fn meta(&self) -> &SiftScopeMetaC {
        &self.meta
    }
    pub fn entity(&self) -> *const HostScopeEntity {
        (&raw const self.entity).cast()
    }
    pub(crate) fn cfg(&self) -> &CScopeCfgFull {
        // SAFETY: the opener stored the configuration, which it no longer changes and which lives as long as the handle.
        unsafe { &*self.parts().sc }
    }
    pub fn rel(&self) -> *mut HostRel {
        self.rel
    }
    /// The relation the summary was read from when that is not the base.
    pub fn summary(&self) -> Option<ptr::NonNull<HostRel>> {
        ptr::NonNull::new(self.summary.cast())
    }
    pub fn snap(&self) -> *mut HostSnap {
        self.snap
    }
    pub fn patched_leaves(&self) -> *const bool {
        self.patched_leaves
    }
    pub fn member_leaf(&self) -> i32 {
        self.member_leaf
    }
    pub fn dset_filter_meas(&self) -> i32 {
        self.dset_filter_meas
    }
    /// The members whose keys changed since the summary.
    pub fn changed(&self) -> &[i64] {
        // SAFETY: the opener stored `nchanged` members, which live as long as the handle.
        unsafe { opt_slice(self.changed, self.nchanged as usize) }
    }
    /// The parts the summary was built from.
    pub fn part_map(&self) -> &[SiftScopePartMapEntryC] {
        // SAFETY: the summary holds `nparts` entries, which live as long as the handle.
        unsafe { opt_slice(self.meta.parts, self.meta.hdr.nparts as usize) }
    }
    pub fn bin_cut(&self) -> &[[f64; 2]] {
        &self.cfg().bin_cut
    }
    pub fn shape(&self) -> SiftScopeShapeC {
        self.cfg().shape
    }
    pub fn need(&self) -> CSiftScopeNeedMask {
        let need = self.parts().need;
        CSiftScopeNeedMask {
            meas_mask: need.meas_mask.w,
            dim_mask: need.dim_mask,
            map_mask: need.map_mask.w,
            rollup_mask: need.rollup_mask,
            dset_mask: need.dset_mask,
            distinct: need.distinct,
            dim_bins: need.dim_bins,
            ..CSiftScopeNeedMask::default()
        }
    }
    pub fn any_dirty(&self) -> bool {
        self.parts().any_dirty
    }
    pub fn need_summary_excl(&self) -> bool {
        self.parts().need_summary_excl
    }
    pub fn has_added(&self) -> bool {
        !self.parts().added.get().is_null()
    }
    pub fn has_gone(&self) -> bool {
        !self.parts().gone.get().is_null()
    }
    /// Whether the summary alone does not hold what the statement sees.
    pub fn is_delta(&self) -> bool {
        !self.changed().is_empty() || self.has_added() || self.any_dirty()
    }
    fn added(&self) -> Option<&CScopeRowSet> {
        // SAFETY: the rows added since the summary are read once and live as long as the handle.
        unsafe { self.parts().added.get().as_ref() }
    }
    pub fn added_rows(&self) -> Option<SiftScopeRowsC> {
        self.added().map(|added| *added.rows.as_rows())
    }
    /// The added runs that hold rows of `key`.
    pub fn added_runs(&self, key: i64) -> Result<Vec<u32>, SiftError> {
        let added = self.parts().added.get();
        if added.is_null() {
            return Ok(Vec::new());
        }
        let mut n = 0;
        // SAFETY: the parts are those of an open scope, and the runs are a palloc'd array of `n`.
        unsafe {
            let runs = pg_try_copy(|| sift_f2s_key_runs(self.parts(), added, key, &mut n))?;
            let found = opt_slice(runs, n as usize).to_vec();
            sift_pg_base::guard::free_opt(runs);
            Ok(found)
        }
    }
    /// The member of an added run and its rows.
    pub fn added_run(&self, run: u32) -> Option<(i64, Range<usize>)> {
        let added = self.added()?;
        // SAFETY: the set has `n` members and one more bound than runs.
        let (members, first) = unsafe {
            (opt_slice(added.member, added.n as usize), opt_slice(added.run_first, added.nruns as usize + 1))
        };
        let rows = *first.get(run as usize)? as usize..*first.get(run as usize + 1)? as usize;
        Some((*members.get(rows.start)?, rows))
    }
    /// Whether an added row of `key` has no time.
    pub fn added_null_time(&self, key: i64) -> Result<bool, SiftError> {
        let Some(added) = self.added() else { return Ok(false) };
        // SAFETY: the set holds one null flag per row, or none at all.
        let nulls = unsafe { opt_slice(added.time_null, added.n as usize) };
        let runs = self.added_runs(key)?;
        Ok(runs.into_iter().filter_map(|run| self.added_run(run)).any(|(_, rows)| nulls[rows].contains(&1)))
    }
    /// Reads the cube of each member; `has` tells which have rows, and the caller frees those.
    pub fn members_cubes(
        &self,
        members: &[i64],
        span: CSiftScopeSpan,
        out: &mut [SiftScopeCubeAccC],
        has: &mut [bool],
    ) -> Result<(), SiftError> {
        let n = members.len();
        let (out, has) = (&mut out[..n], &mut has[..n]);
        has.fill(false);
        let (out, has) = (out.as_mut_ptr().cast(), has.as_mut_ptr());
        // SAFETY: the parts are those of an open scope, and each array has `n` entries.
        unsafe { pg_try_copy(|| sift_f2s_members_cubes(self.entity.arg, members.as_ptr(), n as u32, span, out, has)) }
    }
    /// Reads the cube of the rows added to `key`; false when there are none.
    pub fn added_cube(&self, key: i64, span: CSiftScopeSpan, out: &mut SiftScopeCubeAccC) -> Result<bool, SiftError> {
        if !self.has_added() {
            return Ok(false);
        }
        // SAFETY: the parts are those of an open scope with added rows.
        unsafe { pg_try_copy(|| sift_f2s_added_cube(self.entity.arg, key, span, out)) }
    }
    pub fn part_dirty(&self, part_gen: u64) -> Result<bool, SiftError> {
        // SAFETY: the parts are those of an open scope.
        unsafe {
            pg_try_copy(|| {
                let slot = sift_f2s_slot_of_gen(self.parts(), part_gen);
                !slot.is_null() && sift_f2s_slot_dirty(self.parts(), slot.cast())
            })
        }
    }
    /// How many rows of granule `gidx` were deleted since the summary.
    pub fn dead_count(&self, gidx: u32) -> Result<u32, SiftError> {
        let mut nrows = 0;
        // SAFETY: the parts are those of an open scope.
        unsafe { pg_try_copy(|| ent_dead_count(self.entity.arg.cast(), gidx, &mut nrows)) }
    }
    /// The rows of granule `gidx` deleted since the summary; they live as long as the handle.
    pub fn dead_rows(&self, gidx: u32) -> Result<SiftScopeRowsC, SiftError> {
        let mut rows = SiftScopeRowsFullC::default();
        let out = (&raw mut rows).cast::<CScopeRowsFull>();
        // SAFETY: the parts are those of an open scope, and both row types have the bytes of `SiftScopeRows`.
        unsafe { pg_try_copy(|| ent_dead_rows(self.entity.arg.cast(), gidx, out)) }?;
        Ok(*rows.as_rows())
    }
    /// Adds the deleted rows of `member` to `out`.
    pub fn add_gone(&self, member: i64, span: CSiftScopeSpan, out: &mut SiftScopeCubeAccC) -> Result<(), SiftError> {
        self.add_member(self.parts().gone.get(), member, span, out)
    }
    /// Adds the added rows of `member` to `out`.
    pub fn add_added(&self, member: i64, span: CSiftScopeSpan, out: &mut SiftScopeCubeAccC) -> Result<(), SiftError> {
        self.add_member(self.parts().added.get(), member, span, out)
    }
    fn add_member(
        &self,
        rows: *const CScopeRowSet,
        member: i64,
        span: CSiftScopeSpan,
        out: &mut SiftScopeCubeAccC,
    ) -> Result<(), SiftError> {
        let (shape, bin_cut) = (out.shape, self.cfg().bin_cut.as_ptr());
        let mut sink =
            CSiftF2sSink { shape, bin_cut, one: ptr::from_mut(out).cast(), day: ptr::null_mut(), d_lo: 0, nd: 0 };
        // SAFETY: `rows` is null or a row set of an open scope, and the sink writes into `out`.
        unsafe { pg_try_copy(|| sift_f2s_rowset_member_sink(rows, member, span, &mut sink)) }
    }
    /// A sink of the days `first..first + ndays`.
    pub fn day_sink(&self, first: i32, ndays: u32) -> Result<CSiftF2sSink, SiftError> {
        CSiftF2sSink::days(self.cfg(), first, ndays)
    }
    /// Feeds the added rows of `key` to `sink`.
    pub fn sink_added(&self, key: i64, span: CSiftScopeSpan, sink: &mut CSiftF2sSink) -> Result<(), SiftError> {
        let added = self.parts().added.get();
        if added.is_null() {
            return Ok(());
        }
        // SAFETY: the parts and the row set are those of an open scope.
        unsafe { sift_rs_f2b_rowset_sink(self.parts(), added.cast(), key, span, sink) }
    }
    /// Feeds the deleted rows of `key` to `sink`; false when they are too many.
    pub fn sink_gone(&self, key: i64, span: CSiftScopeSpan, sink: &mut CSiftF2sSink) -> Result<bool, SiftError> {
        // SAFETY: the parts are those of an open scope.
        Ok(unsafe { sift_rs_f2b_gone_sink(self.parts(), key, span, sink) }? != SIFT_GONE_ABORT as i32)
    }
    pub fn owns(&self, member: i64, key: i64) -> Result<bool, SiftError> {
        // SAFETY: the parts are those of an open scope.
        unsafe { pg_try_copy(|| sift_f2s_owns(self.parts(), member, key)) }
    }
    /// Reads the rows deleted in `span`; false when they are too many.
    pub fn prepare_gone(&self, span: CSiftScopeSpan) -> Result<bool, SiftError> {
        prepare_gone(self.parts(), span)
    }
    /// The members that `key` has now, sorted, none when they need more than their share of `work_mem`.
    pub fn live_members(&self, codes: Option<KeyCodes<'_>>, key: i64) -> Result<Option<Vec<i64>>, SiftError> {
        // SAFETY: the relations and the snapshot of an open scope stay open with it.
        let (heap, owner, snap) =
            unsafe { (&*self.heap, self.summary().map_or(&*self.rel, |at| at.as_ref()), &*self.snap) };
        live_members(heap, owner, self.ord, snap, codes, key)
    }
    /// The members of `key`, in palloc'd arrays.
    pub fn key_members(&self, key: i64) -> Result<CScopeMemberArrays, SiftError> {
        let mut out = CScopeMemberArrays { n: 0, member: ptr::null_mut(), nkeys: ptr::null_mut() };
        let summary = self.summary.cast();
        // SAFETY: the relations and the snapshot of an open scope stay open with it.
        unsafe {
            pg_try_copy(|| {
                let km = ptr::null_mut();
                sift_f2s_key_members(
                    self.heap, self.rel, summary, self.ord, self.snap, km, &key, 1, INT8OID, false, &mut out,
                );
            })?;
        }
        Ok(out)
    }
}
