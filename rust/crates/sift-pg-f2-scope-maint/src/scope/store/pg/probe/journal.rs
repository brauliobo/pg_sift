//! The pairs of given keys, found through a journal of connections.
use super::key_probe::PairSink;
use super::pair_scan::PairColumn;
use crate::scope::store::pg::storage;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostSlot, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::frame::global as pg_global;

struct JournalRows<'r, 's, 'm> {
    predicate: [*mut c_void; 2],
    columns: (&'r PairColumn<'r>, &'r PairColumn<'r>),
    out: &'r mut PairSink<'s, 'm>,
    visits: u64,
}
impl JournalRows<'_, '_, '_> {
    /// # Safety
    /// The slot has a row of the relation of the probe.
    unsafe fn put(&mut self, slot: *mut HostSlot) -> Result<(), SiftError> {
        unsafe {
            let (code, key) = self.columns;
            let mut kept = 0;
            // SAFETY: the predicate has started, and the caller answers for the slot.
            call_host(|err| {
                storage::sift_f2s_pg_conn_pred_test((&raw mut self.predicate).cast(), slot, &raw mut kept, err)
            })?;
            if kept == 0 {
                return Ok(());
            }
            let (mut a, mut b, mut nulls, mut a_type, mut b_type) = (0, 0, 0, 0, 0);
            let (a_att, b_att) = (i64::from(code.attnum()), i64::from(key.attnum()));
            // SAFETY: as above.
            call_host(|err| {
                storage::sift_f2s_pg_slot_getattr(
                    a_att,
                    b_att,
                    slot,
                    &raw mut a,
                    &raw mut b,
                    &raw mut nulls,
                    &raw mut a_type,
                    &raw mut b_type,
                    err,
                )
            })?;
            if nulls != 0 {
                return Ok(());
            }
            // SAFETY: the values are those of the two columns.
            let (a, b) = { (code.code(a)?, key.code(b)?) };
            self.visits += 1;
            self.out.put(a, b)
        }
    }
}
/// A callback of `sift_conn_probe_keys`.
///
/// # Safety
/// `arg` is the [`JournalRows`] of the running probe, and the slot has a row of its relation.
pub extern "C" fn sift_rs_f2b_journal_row_cb(arg: Option<&mut c_void>, slot: Option<&mut HostSlot>) -> bool {
    let (Some(arg), Some(slot)) = (arg, slot) else {
        return false;
    };
    unsafe { pg_global::result(|| (*core::ptr::from_mut(arg).cast::<JournalRows<'_, '_, '_>>()).put(slot)) };
    true
}

/// A journal of a relation, and the index of its pairs.
pub(crate) struct Journal<'a> {
    pub(crate) rel: &'a HostRel,
    pub(crate) oid: u32,
    pub(crate) btree: u32,
}
impl Journal<'_> {
    /// Puts the pairs of the rows whose `searched` column is one of `keys`, and returns how many it read.
    pub(crate) fn put_pairs(
        &self,
        snap: &HostSnap,
        code: &PairColumn<'_>,
        key: &PairColumn<'_>,
        searched: &PairColumn<'_>,
        keys: &[i64],
        out: &mut PairSink<'_, '_>,
    ) -> Result<u64, SiftError> {
        let mut rows = JournalRows { predicate: [ptr::null_mut(); 2], columns: (code, key), out, visits: 0 };
        let context = &raw mut rows;
        // SAFETY: the relation, the snapshot and the maps are live, and `rows` is what the callback reads.
        call_host(|err| unsafe {
            storage::sift_f2s_pg_conn_probe_begin_on(
                i64::from(searched.attnum()),
                self.rel.as_ptr(),
                snap.as_ptr(),
                searched.map().as_ptr().cast(),
                (&raw mut (*context).predicate).cast(),
                keys.as_ptr().cast_mut(),
                context.cast(),
                u64::from(self.oid),
                u64::from(self.btree),
                keys.len() as u64,
                err,
            )
        })?;
        Ok(rows.visits)
    }
}
