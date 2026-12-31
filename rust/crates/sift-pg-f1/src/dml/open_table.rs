//! An open table of Format 1 together with its state in this backend.
use crate::abi::consts::EXCLUSIVE_LOCK;
use crate::c::sift_host_limit_get;
use crate::dml::c_prims::{ptr_at, rel_off};
use crate::dml::core::{append_rs, fetch_lazy_rs, fetch_tuple_rs, free_row_rs, rec_flag_rs, refresh_rs, st_opts};
use crate::dml::core_orch::tbl_rel_impl;
use crate::dml::leaf::key_tid;
use crate::dml::mvcc::{CSiftTblDel, CSiftTblRowVer, del_of, sift_tbl_visible};
use crate::dml::vac_exec::auto_defrag_tick_rs;
use crate::store::host::rel_name_string;
use crate::table::am::opts::f1_opt_bool_rs;
use crate::table::common::raise_pg_err;
use crate::table::f2::pg as host;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::runtime::{sift_rs_f1_tomb_find, sift_rs_f1_tomb_sync};
use crate::tomb::tomb::CSiftTomb;
use core::marker::PhantomData;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::FROZEN_XID;
use sift_abi::{HostRel, HostSnap, HostTableState};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_table_f1::core_gscan_engine::{ChainEndAction, eval_chain_end_step};
const CHAIN_TRIES: i64 = 1_048_576;
/// The transaction, command and kind of a tombstone.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TombStamp {
    pub(crate) xid: u32,
    pub(crate) cid: u32,
    pub(crate) kind: i32,
}
/// An open table and its cached state.
#[derive(Debug)]
pub(crate) struct F1Table<'r> {
    rel: *mut HostRel,
    st: *mut HostTableState,
    open: PhantomData<&'r HostRel>,
}
impl F1Table<'_> {
    /// # Safety
    /// `rel` stays open for the lifetime of the value, which ends before the transaction does.
    pub(crate) unsafe fn open(rel: *mut HostRel) -> Result<Self, SiftError> {
        Ok(Self { rel, st: tbl_rel_impl(rel)?.cast(), open: PhantomData })
    }
    pub(crate) const fn rel(&self) -> *mut HostRel {
        self.rel
    }
    pub(crate) fn name(&self) -> String {
        rel_name_string(self.rel)
    }
    fn tombs(&self) -> *mut CSiftTombLog {
        // SAFETY: the state has its tombstone log at this offset.
        unsafe { ptr_at(self.st.cast(), rel_off::TOMB) }.cast()
    }
    /// Reads the directory and the tombstones that others published.
    pub(crate) fn sync(&mut self) -> Result<(), SiftError> {
        refresh_rs(self.rel, self.st)?;
        // SAFETY: the table is open, and its log points to its directory.
        unsafe { sift_rs_f1_tomb_sync(self.rel, self.tombs(), (*(*self.tombs()).dir).cast(), false) }
    }
    pub(crate) fn defrag_tick(&mut self) -> Result<(), SiftError> {
        auto_defrag_tick_rs(self.rel, self.st)
    }
    pub(crate) fn option(&self, option: usize) -> bool {
        f1_opt_bool_rs(st_opts(self.st), option)
    }
    /// What the tombstones say about the row.
    pub(crate) fn deletion(&self, key: u64) -> Result<CSiftTblDel, SiftError> {
        let (mut n, mut found) = (0, ptr::null::<CSiftTomb>());
        // SAFETY: the log belongs to the state, and nothing changes it while its entries are read.
        unsafe {
            sift_rs_f1_tomb_find(self.tombs(), key, &raw mut n, &raw mut found)?;
            Ok(del_of(opt_slice(found, n.max(0) as usize)))
        }
    }
    pub(crate) fn add_tomb(&mut self, key: u64, stamp: TombStamp, succ: u64) -> Result<(), SiftError> {
        host::tomb_append(self.rel, self.tombs().cast(), key, stamp.xid, stamp.cid, 0, succ, stamp.kind)
    }
    /// The row without its tuple; `None` when it does not exist.
    pub(crate) fn find(&mut self, tid: CItemPointerData) -> Result<Option<CSiftTblRowVer>, SiftError> {
        let mut row = CSiftTblRowVer::default();
        Ok(fetch_lazy_rs(self.rel, self.st, tid, &mut row)?.then_some(row))
    }
    /// Reads the tuple of a row that `find` found.
    pub(crate) fn read_tuple(&mut self, tid: CItemPointerData, row: &mut CSiftTblRowVer) -> Result<(), SiftError> {
        fetch_tuple_rs(self.rel, self.st, tid, row)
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
        append_rs(self.rel, self.st, tuple, stamp.xid, stamp.cid, 0, &mut tid, ptr::from_mut(replaced).cast())?;
        Ok(tid)
    }
    pub(crate) fn flag_record(&mut self, tid: CItemPointerData, set: u16, clear: u16) -> Result<(), SiftError> {
        rec_flag_rs(self.rel, self.st.cast(), tid, set, clear)
    }
    /// # Safety
    /// `snapshot` is null or a live snapshot.
    pub(crate) unsafe fn sees(&self, snapshot: *mut HostSnap, row: &CSiftTblRowVer) -> bool {
        // SAFETY: the table is open; the caller passes a live snapshot.
        snapshot.is_null() || unsafe { sift_tbl_visible(self.rel, self.st, snapshot, row) }
    }
    pub(crate) fn lock_row(&mut self, mut tid: CItemPointerData) -> Result<(), SiftError> {
        host::lock_tuple(self.rel, &raw mut tid, EXCLUSIVE_LOCK)
    }
    pub(crate) fn unlock_row(&mut self, mut tid: CItemPointerData) -> Result<(), SiftError> {
        host::unlock_tuple(self.rel, &raw mut tid, EXCLUSIVE_LOCK)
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
            match eval_chain_end_step(del.state, del.hot, del.xid, del.cid, del.succ) {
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
