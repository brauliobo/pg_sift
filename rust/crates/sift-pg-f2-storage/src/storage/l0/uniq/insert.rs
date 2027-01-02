//! Adds a row to a unique index, unless another one has its key.

use crate::f2::storage::l0::ops::stage_exports::{sift_r3_stage_flush, sift_stage_has_pending};
use crate::f2::storage::l0::uniq::probe::{Conflict, Probed, spill};
use crate::f2::storage::l0::uniq::row::{KeyReader, RunningXact};
use crate::f2::storage::l0::uniq::shm::uniq_shm_reserve;
use crate::f2::storage::l0::uniq::violation::violation;
use crate::f2::storage::l0::uniq::{
    CItemPointerData, SIFT_UNIQUE_LOCK_BASE, SIFT_UNIQUE_LOCK_SLOTS, UNIQUE_CHECK_EXISTING, UNIQUE_CHECK_PARTIAL,
};
use crate::f2::storage::root::rel::rel::sift_f2_stage_row;
use crate::f2::storage::root::stor::sift_r3_retry_tries;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostRel, PgIndexInfo};
use sift_host::{SiftError, SiftErrorKind};
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::{HeavyLock, LockMode, McxtOps as _, McxtRef, PgMemCtx, PgOwned, RelFields as _, guard, xact};
use sift_pg_sys::pg::{self, Datum, IndexInfo, ItemPointerData};
use sift_pg_table::types::CStageBy;

/// The lock that writers of one key take. No page of the index has its number.
fn key_lock(index: &HostRel, hash: u32) -> HeavyLock {
    HeavyLock::page(index.lock_id(), SIFT_UNIQUE_LOCK_BASE + hash % SIFT_UNIQUE_LOCK_SLOTS)
}

/// A row that the executor adds. Its values and nulls have an entry for each column of the index.
struct NewRow<'a> {
    index: &'a HostRel,
    values: &'a [Datum],
    nulls: &'a [bool],
    tid: CItemPointerData,
}

impl NewRow<'_> {
    fn stage(&self) -> Result<(), SiftError> {
        let Self { index, values, nulls, ref tid } = *self;
        let xid = xact::current_xid()?;
        // SAFETY: the executor made the row for this index, which is open.
        Ok(guard(|| unsafe {
            let (cid, sub) = (pg::GetCurrentCommandId(true), pg::GetCurrentSubTransactionId());
            sift_f2_stage_row(
                index.as_ptr(),
                values.as_ptr().cast(),
                nulls.as_ptr(),
                tid,
                CStageBy { xid, cid, sub, ..Default::default() },
            );
        })?)
    }
}

/// How the keys of the index are read. The statement keeps it in `info`.
///
/// # Safety
/// `info` is what the executor uses for this index in the running statement, and nobody else borrows it.
fn reader_of<'a>(index: &HostRel, info: &'a mut PgIndexInfo) -> Result<&'a KeyReader, SiftError> {
    let kept = ptr::from_mut(info).cast::<IndexInfo>();
    // SAFETY: the caller vouches for the info. What it keeps for us lives in the context of the statement.
    unsafe {
        if (*kept).ii_AmCache.is_null() {
            let memory = McxtRef::from_raw((*kept).ii_Context.cast());
            (*kept).ii_AmCache = memory.own(KeyReader::new(index, info, memory)?)?.as_opaque();
        }
        let reader = PgOwned::<KeyReader>::from_opaque((*kept).ii_AmCache)?.into_mut();
        reader.map(|reader| &*reader).ok_or_else(|| SiftError::invariant("a statement lost the reader of its keys"))
    }
}

/// Waits until the transaction ends, or until it keeps or takes back the row.
fn wait_for(table: &HostRel, other: RunningXact, at: CItemPointerData) -> Result<(), SiftError> {
    let ip_blkid = pg::BlockIdData { bi_hi: at.bi_hi, bi_lo: at.bi_lo };
    let mut at = ItemPointerData { ip_blkid, ip_posid: at.ip_posid };
    // SAFETY: the table is open and `at` is one of its rows.
    Ok(guard(|| unsafe {
        if other.token != 0 {
            pg::SpeculativeInsertionWait(other.xid, other.token);
        } else {
            pg::XactLockTableWait(other.xid, table.as_ptr().cast(), &raw mut at, pg::XLTW_Oper::XLTW_InsertIndex);
        }
    })?)
}

/// Adds a row. Tells whether its key is unique, which a deferred check has to find out later otherwise.
fn insert(row: &NewRow<'_>, table: &HostRel, reader: &KeyReader, check: c_int) -> Result<bool, SiftError> {
    let (index, writes) = (row.index, check != UNIQUE_CHECK_EXISTING);
    // SAFETY: the executor made the row for this index.
    let key = { reader.key.values(row.values, row.nulls) };
    if key.is_free() {
        if writes {
            row.stage()?;
        }
        return Ok(true);
    }
    let probed = Probed::new(reader.rows(index, table)?, key)?;
    let (mut spilled, mut published) = (false, false);
    // SAFETY: the current context outlives this call.
    let mut memory = PgMemCtx::growing(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift unique probe")?;
    for _ in 0..sift_r3_retry_tries() {
        memory.reset()?;
        let cx = memory.mcxt();
        let found = cx.switch(|| probed.published(true, cx))?;
        let lock = key_lock(index, probed.registered.hash).hold(LockMode::EXCLUSIVE)?;
        let conflict = cx.switch(|| probed.conflict(row.tid, found, cx))?;
        let is_free = matches!(conflict, Conflict::None);
        let deferred =
            !is_free && check == UNIQUE_CHECK_PARTIAL && !matches!(conflict, Conflict::Running { staged: true, .. });
        if writes && !published && (is_free || deferred) {
            let reserved = uniq_shm_reserve(&probed.registered, xact::current_xid()?, row.tid)?;
            // SAFETY: the index is open.
            if !reserved && !spilled && unsafe { sift_stage_has_pending(index.as_ptr()) } {
                drop(lock);
                spill(index)?;
                spilled = true;
                continue;
            }
            row.stage()?;
            if !reserved {
                drop(lock);
                // SAFETY: the index is open.
                {
                    sift_r3_stage_flush(index)?
                };
                published = true;
                continue;
            }
        }
        drop(lock);
        match conflict {
            Conflict::None => return Ok(true),
            _ if deferred => return Ok(false),
            Conflict::Live if probed.rows.builds_concurrently() && !probed.rows.is_live(row.tid)? => return Ok(true),
            Conflict::Live => return Err(violation(index, table, &key, false)),
            Conflict::Running { xact, at, .. } => wait_for(table, xact, at)?,
        }
        spilled = false;
    }
    Err(SiftError::new(SiftErrorKind::Serialization { msg: "sift: retry budget exhausted".to_owned() }))
}

/// # Safety
/// Called from C as the insert function of an index access method.
pub unsafe extern "C" fn sift_f2_unique_insert(
    index: *mut HostRel,
    table: *mut HostRel,
    values: *mut usize,
    nulls: *mut bool,
    tid: *mut CItemPointerData,
    check: c_int,
    info: *mut PgIndexInfo,
) -> bool {
    // SAFETY: the caller upholds the contract: both relations are open, and the row is complete.
    unsafe {
        pg_result_out(index, false, |unique| {
            let reader = reader_of(&*index, &mut *info)?;
            let row = NewRow {
                index: &*index,
                values: sift_pg_base::guard::opt_slice(values, reader.key.len()),
                nulls: sift_pg_base::guard::opt_slice(nulls, reader.key.len()),
                tid: *tid,
            };
            *unique = insert(&row, &*table, reader, check)?;
            Ok(())
        })
    }
}
