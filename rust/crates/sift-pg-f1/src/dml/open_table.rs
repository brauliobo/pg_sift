//! An open table of Format 1 together with its state in this backend.
use crate::abi::consts::EXCLUSIVE_LOCK;
use crate::c::sift_host_limit_get;
use crate::dml::c_prims::{ptr_at, rd_at, rel_off};
use crate::dml::core::{append_rs, fetch_lazy_rs, fetch_tuple_rs, free_row_rs, rec_flag_rs, refresh_rs, st_opts};
use crate::dml::core_orch::tbl_rel_impl;
use crate::dml::leaf::key_tid;
use crate::dml::mvcc::CSiftTblRowVer;
use crate::dml::vac_exec::auto_defrag_tick_rs;
use crate::host::{sift_errctx_pop, sift_errctx_push};
use crate::pg::externs::sift_r3_host_rel_oid;
use crate::store::host::rel_name_string;
use crate::table::am::opts::f1_opt_bool_rs;
use crate::table::common::raise_pg_err;
use crate::table::f2::pg as host;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::runtime::sift_rs_f1_tomb_sync;
use crate::tomb::tomb::CSiftTomb;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::FROZEN_XID;
use sift_abi::{HostRel, HostTableState};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CErrCtx;
use sift_pg_base::pg::{OnRelation, PgError};
use sift_pg_base::zero::FromZeros;
use sift_table_f1::core_gscan_engine::{ChainEndAction, eval_chain_end_step};
const CHAIN_TRIES: i64 = 1_048_576;
/// The transaction, command and kind of a tombstone.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TombStamp {
    pub(crate) xid: u32,
    pub(crate) cid: u32,
    pub(crate) kind: i32,
}
/// Runs `f` with `rel` named in the context of its errors.
pub(crate) fn in_context<R>(rel: &HostRel, f: impl FnOnce() -> Result<R, SiftError>) -> Result<R, SiftError> {
    let mut context: CErrCtx = FromZeros::new_zeroed();
    // SAFETY: the context outlives its place on the stack of PostgreSQL, which the second call removes.
    unsafe { sift_errctx_push((&raw mut context).cast(), sift_r3_host_rel_oid(ptr::from_ref(rel).cast_mut())) };
    let result = f().on_relation(rel).map_err(|error| PgError::from(error).in_current_context().into());
    // SAFETY: as above.
    unsafe { sift_errctx_pop((&raw mut context).cast()) };
    result
}
/// An open table and its cached state.
#[derive(Debug)]
pub(crate) struct F1Table<'r> {
    rel: &'r HostRel,
    st: *mut HostTableState,
}
impl<'r> F1Table<'r> {
    /// # Safety
    /// `rel` stays open for the lifetime of the value, which ends before the transaction does. No other value of
    /// the same table is in use during a call of this one.
    pub(crate) unsafe fn open(rel: *mut HostRel) -> Result<Self, SiftError> {
        // SAFETY: the caller passes an open relation.
        Ok(unsafe { Self::with_state(rel, tbl_rel_impl(rel)?.cast()) })
    }
    /// # Safety
    /// As [`open`](Self::open), and `st` is the state of `rel`.
    pub(crate) const unsafe fn with_state(rel: *mut HostRel, st: *mut HostTableState) -> Self {
        // SAFETY: the caller keeps the promises.
        Self { rel: unsafe { &*rel }, st }
    }
    pub(crate) const fn rel(&self) -> *mut HostRel {
        ptr::from_ref(self.rel).cast_mut()
    }
    pub(crate) const fn host(&self) -> &'r HostRel {
        self.rel
    }
    pub(crate) const fn state(&self) -> *mut HostTableState {
        self.st
    }
    /// The identity of the file, and the generation of its tombstones.
    pub(crate) fn version(&self) -> (u32, u32, u64) {
        // SAFETY: the state holds both numbers and its log.
        unsafe { (rd_at(self.st, rel_off::RELID), rd_at(self.st, rel_off::RELNUMBER), (*self.tombs()).generation) }
    }
    /// Runs `f` with the table named in the context of its errors.
    pub(crate) fn in_context<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R, SiftError>) -> Result<R, SiftError> {
        in_context(self.rel, || f(self))
    }
    pub(crate) fn name(&self) -> String {
        rel_name_string(self.rel())
    }
    fn tombs(&self) -> *mut CSiftTombLog {
        // SAFETY: the state has its tombstone log at this offset.
        unsafe { ptr_at(self.st.cast(), rel_off::TOMB) }.cast()
    }
    pub(crate) fn log(&mut self) -> &mut CSiftTombLog {
        // SAFETY: the state owns its log, and only this value uses it while the borrow lives.
        unsafe { &mut *self.tombs() }
    }
    /// Reads the directory and the tombstones that others published.
    pub(crate) fn sync(&mut self) -> Result<(), SiftError> {
        refresh_rs(self.rel(), self.st)?;
        self.sync_tombs()
    }
    pub(crate) fn sync_tombs(&mut self) -> Result<(), SiftError> {
        // SAFETY: the table is open, and its log points to its directory.
        unsafe { sift_rs_f1_tomb_sync(self.rel(), self.tombs(), (*(*self.tombs()).dir).cast(), false) }
    }
    pub(crate) fn defrag_tick(&mut self) -> Result<(), SiftError> {
        auto_defrag_tick_rs(self.rel(), self.st)
    }
    pub(crate) fn option(&self, option: usize) -> bool {
        f1_opt_bool_rs(st_opts(self.st), option)
    }
    pub(crate) fn add_tomb(&mut self, key: u64, stamp: TombStamp, succ: u64) -> Result<(), SiftError> {
        host::tomb_append(self.rel(), self.tombs().cast(), key, stamp.xid, stamp.cid, 0, succ, stamp.kind)
    }
    /// The row without its tuple; `None` when it does not exist.
    pub(crate) fn find(&mut self, tid: CItemPointerData) -> Result<Option<CSiftTblRowVer>, SiftError> {
        let mut row = CSiftTblRowVer::default();
        Ok(fetch_lazy_rs(self.rel(), self.st, tid, &mut row)?.then_some(row))
    }
    pub(crate) fn exists(&mut self, key: u64) -> Result<bool, SiftError> {
        let mut row = self.find(key_tid(key))?;
        row.iter_mut().for_each(free_row_rs);
        Ok(row.is_some())
    }
    /// Reads the tuple of a row that `find` found.
    pub(crate) fn read_tuple(&mut self, tid: CItemPointerData, row: &mut CSiftTblRowVer) -> Result<(), SiftError> {
        fetch_tuple_rs(self.rel(), self.st, tid, row)
    }
    /// Appends a row, and the tombstone of the row it replaces.
    ///
    /// # Safety
    /// `tuple` is a minimal tuple.
    pub(crate) unsafe fn append(
        &mut self,
        tuple: *mut core::ffi::c_void,
        stamp: TombStamp,
        replaced: &mut CSiftTomb,
    ) -> Result<CItemPointerData, SiftError> {
        let mut tid = CItemPointerData::default();
        append_rs(self.rel(), self.st, tuple, stamp.xid, stamp.cid, 0, &mut tid, ptr::from_mut(replaced).cast())?;
        Ok(tid)
    }
    pub(crate) fn flag_record(&mut self, tid: CItemPointerData, set: u16, clear: u16) -> Result<(), SiftError> {
        rec_flag_rs(self.rel(), self.st.cast(), tid, set, clear)
    }
    pub(crate) fn lock_row(&mut self, mut tid: CItemPointerData) -> Result<(), SiftError> {
        host::lock_tuple(self.rel(), &raw mut tid, EXCLUSIVE_LOCK)
    }
    pub(crate) fn unlock_row(&mut self, mut tid: CItemPointerData) -> Result<(), SiftError> {
        host::unlock_tuple(self.rel(), &raw mut tid, EXCLUSIVE_LOCK)
    }
    /// The insert version of the first row of a chain of updates, and what ended its last row.
    pub(crate) fn chain_end(&mut self, first: u64) -> Result<Option<ChainEnds>, SiftError> {
        let (mut key, mut ends) = (first, None::<ChainEnds>);
        self.sync()?;
        // SAFETY: the name is a C string.
        let tries = unsafe { sift_host_limit_get(c"chain_tries".as_ptr(), CHAIN_TRIES) }.max(1);
        for _ in 0..tries {
            let Some(mut row) = self.find(key_tid(key))? else {
                return Ok(ends);
            };
            let inserted = if row.xmin == 0 { FROZEN_XID } else { row.xmin };
            let ends = ends.get_or_insert(ChainEnds { inserted: (inserted, row.cmin), ended: (0, 0) });
            free_row_rs(&mut row);
            let del = self.deletion(key)?;
            match eval_chain_end_step(del.state as i32, del.hot, del.xid, del.cid, del.succ) {
                ChainEndAction::Follow { next_key, xmax, cmax } => (key, ends.ended) = (next_key, (xmax, cmax)),
                ChainEndAction::Done { xmax, cmax } => {
                    ends.ended = (xmax, cmax);
                    return Ok(Some(*ends));
                }
            }
        }
        Err(raise_pg_err(0, "sift_tbl_f1_chain_end retry limit exceeded", None, None))
    }
}
/// The versions at both ends of a chain of updates.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ChainEnds {
    pub(crate) inserted: (u32, u32),
    pub(crate) ended: (u32, u32),
}
