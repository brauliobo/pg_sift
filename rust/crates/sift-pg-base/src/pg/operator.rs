//! What the catalog says about operators, and the values of the constants that they compare with.
use core::ffi::c_int;
use core::ptr;

use sift_abi::HostRel;
use sift_pg_sys::pg::{self, Const, Datum, DatumGetPointer, VARDATA_ANY, VARSIZE_ANY_EXHDR};

use super::borrow::PgRef;
use super::{PgError, guard};

unsafe extern "C-unwind" {
    fn sift_f2e_pg_collate_is_c(collation: u32) -> bool;
}

/// The btree strategy of `>`, and `COMPARE_GT` from PostgreSQL 18 on.
const GREATER: u32 = 5;

/// The strategies in a btree `family` of an operator and of its negator; 0 where it has none.
pub fn strategies(operator: u32, family: u32) -> Result<[c_int; 2], PgError> {
    // SAFETY: the catalog takes any object id.
    guard(|| unsafe { [operator, pg::get_negator(operator)].map(|op| pg::get_op_opfamily_strategy(op, family)) })
}

/// Whether the order that `<` or `>` gives is descending; `None` for an operator that orders nothing.
pub fn descending(operator: u32) -> Result<Option<bool>, PgError> {
    // SAFETY: the catalog takes any object id and fills the three values when it returns true.
    guard(|| unsafe {
        let (mut family, mut input) = (pg::InvalidOid, pg::InvalidOid);
        #[cfg(feature = "pg17")]
        let mut order = 0;
        #[cfg(not(feature = "pg17"))]
        let mut order = pg::CompareType(0);
        let orders = pg::get_ordering_op_properties(operator, &raw mut family, &raw mut input, &raw mut order);
        #[cfg(feature = "pg17")]
        let order = order as u32;
        #[cfg(not(feature = "pg17"))]
        let order = order.0;
        orders.then_some(order == GREATER)
    })
}

/// Whether strings of this collation sort by their bytes.
pub fn sorts_by_bytes(collation: u32) -> Result<bool, PgError> {
    // SAFETY: C takes any collation and raises for one that does not exist.
    guard(|| unsafe { collation != pg::InvalidOid && sift_f2e_pg_collate_is_c(collation) })
}

/// Whether `sortop` orders descending (`>`).
pub fn ordering_op_desc(sortop: u32) -> Result<bool, PgError> {
    let (mut of, mut oi) = (0u32, 0u32);
    // SAFETY: `get_ordering_op_properties` writes to our stack locals.
    guard(|| unsafe {
        #[cfg(feature = "pg17")]
        {
            let mut cs = 0i16;
            pg::get_ordering_op_properties(sortop, &raw mut of, &raw mut oi, &raw mut cs);
            cs == 5
        }
        #[cfg(not(feature = "pg17"))]
        {
            let mut cs = pg::CompareType::COMPARE_EQ;
            pg::get_ordering_op_properties(sortop, &raw mut of, &raw mut oi, &raw mut cs);
            cs == pg::CompareType(5)
        }
    })
}

/// The operator family of a key column of an index, counted from 1.
pub fn index_family(index: &HostRel, column: usize) -> Option<u32> {
    // SAFETY: an open index has one family for each of its key columns.
    unsafe {
        let rel = index.as_ptr().cast::<pg::RelationData>();
        let keys = if (*rel).rd_index.is_null() { 0 } else { (*(*rel).rd_index).indnkeyatts as usize };
        (1..=keys).contains(&column).then(|| *(*rel).rd_opfamily.add(column - 1))
    }
}

impl PgRef<'_, Const> {
    /// The bytes of a `text` or `varchar`; `None` for NULL and for any other type.
    pub fn text(self) -> Result<Option<Vec<u8>>, PgError> {
        let Some(value) = self.value().filter(|_| matches!(self.consttype(), pg::TEXTOID | pg::VARCHAROID)) else {
            return Ok(None);
        };
        // SAFETY: a value of these types is a varlena, and its plain form stays in the current context.
        unsafe {
            let (ptr, len) = guard(|| {
                let text = pg::pg_detoast_datum_packed(DatumGetPointer(value));
                (VARDATA_ANY(text.cast()).cast::<u8>(), VARSIZE_ANY_EXHDR(text.cast()))
            })?;
            Ok(Some(crate::guard::opt_slice(ptr, len).to_vec()))
        }
    }

    /// The element type and the elements of an array of values passed by value; `None` for NULL and for any other type.
    pub fn elements(self) -> Result<Option<(u32, Vec<Option<Datum>>)>, PgError> {
        let Some(value) = self.value() else {
            return Ok(None);
        };
        // SAFETY: the catalog says that the value is an array of elements of this type and form.
        unsafe {
            let array = guard(|| {
                let element = pg::get_element_type(self.consttype());
                let (mut length, mut by_value, mut align) = (0, false, 0);
                if element == pg::InvalidOid {
                    return None;
                }
                pg::get_typlenbyvalalign(element, &raw mut length, &raw mut by_value, &raw mut align);
                if !by_value {
                    return None;
                }
                let array = pg::pg_detoast_datum(DatumGetPointer(value)).cast();
                let (mut values, mut nulls, mut count) = (ptr::null_mut(), ptr::null_mut(), 0);
                let length = c_int::from(length);
                pg::deconstruct_array(
                    array,
                    element,
                    length,
                    by_value,
                    align,
                    &raw mut values,
                    &raw mut nulls,
                    &raw mut count,
                );
                Some((element, values, nulls, count as usize))
            })?;
            Ok(array.map(|(element, values, nulls, count)| {
                let (values, nulls) = (crate::guard::opt_slice(values, count), crate::guard::opt_slice(nulls, count));
                (element, values.iter().zip(nulls).map(|(&value, &null)| (!null).then_some(value)).collect())
            }))
        }
    }
}
