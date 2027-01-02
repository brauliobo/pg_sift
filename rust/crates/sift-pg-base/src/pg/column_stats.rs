//! What ANALYZE recorded about a column.

use core::ffi::c_int;
use sift_pg_sys::pg::{
    self, AttStatsSlot, Datum, FormData_pg_statistic, GETSTRUCT, Int16GetDatum, InvalidOid, ObjectIdGetDatum, Relation,
    RelationGetDescr, SysCacheIdentifier, TupleDescAttr,
};

use super::{PgError, guard};
use crate::zero::FromZeros;

crate::from_zeros!(AttStatsSlot, pg::HeapTupleData, crate::abi::engine::CStreamReader);

#[derive(Clone, Copy, Debug)]
pub struct ColumnStats {
    /// As in `pg_statistic`: a negative number is a fraction of the rows.
    pub distinct: f64,
    pub width: i32,
    pub null_fraction: f64,
    /// Without its sign.
    pub correlation: Option<f64>,
    /// The ends of the histogram of a column of integers or another type passed by value.
    pub range: Option<(i64, i64)>,
}

impl ColumnStats {
    /// Returns `None` for a column without statistics.
    ///
    /// # Safety
    /// The table must be open and have the column.
    pub unsafe fn read(table: Relation, attribute: i16) -> Result<Option<Self>, PgError> {
        // SAFETY: the caller holds the table open, and the row is read before it is released.
        guard(|| unsafe {
            let tuple = pg::SearchSysCache3(
                SysCacheIdentifier::STATRELATTINH,
                ObjectIdGetDatum((*table).rd_id),
                Int16GetDatum(attribute),
                Datum::from(false),
            );
            if tuple.is_null() {
                return None;
            }
            let tup = &*tuple;
            let row = &*GETSTRUCT::<FormData_pg_statistic>(tuple);
            let column = &*TupleDescAttr(RelationGetDescr(table), attribute as usize - 1);
            let correlation = read_slot(tup, pg::STATISTIC_KIND_CORRELATION, pg::ATTSTATSSLOT_NUMBERS, |slot| {
                (slot.nnumbers > 0).then(|| f64::from((*slot.numbers).abs()))
            });
            let value = |datum: usize| match column.attlen {
                2 => i64::from(datum as i16),
                4 => i64::from(datum as i32),
                _ => datum as i64,
            };
            let range = if column.attbyval {
                read_slot(tup, pg::STATISTIC_KIND_HISTOGRAM, pg::ATTSTATSSLOT_VALUES, |slot| {
                    let vals = crate::guard::opt_slice(slot.values, slot.nvalues.max(0) as usize);
                    (vals.len() > 1).then(|| (value(vals[0]), value(vals[vals.len() - 1])))
                })
            } else {
                None
            };
            let stats = Self {
                distinct: f64::from(row.stadistinct),
                width: row.stawidth,
                null_fraction: f64::from(row.stanullfrac),
                correlation,
                range,
            };
            pg::ReleaseSysCache(tuple);
            Some(stats)
        })
    }
}

fn read_slot<T>(
    tuple: &pg::HeapTupleData,
    kind: c_int,
    flags: c_int,
    read: impl FnOnce(&AttStatsSlot) -> Option<T>,
) -> Option<T> {
    let mut slot = AttStatsSlot::new_zeroed();
    // SAFETY: the caller has a guard and a live row of `pg_statistic`.
    unsafe {
        if !pg::get_attstatsslot(&raw mut slot, core::ptr::from_ref(tuple).cast_mut(), kind, InvalidOid, flags) {
            return None;
        }
        let value = read(&slot);
        pg::free_attstatsslot(&raw mut slot);
        value
    }
}
