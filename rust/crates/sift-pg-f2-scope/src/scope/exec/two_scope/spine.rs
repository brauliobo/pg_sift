//! The rows of the outer side of a two-level join, found for each group of a scope.
use super::groups::{CellType, CellValue, DatumType, TypedDatum};
use crate::f2::scope::exec::run::pg::{
    child_context, cstring_to_text, datum_copy, drop_tuple_slot, eval_outer, free_expression_context, init_expr,
    make_expression_context, make_tuple_slot, reset_expression_context, slot_step, two_base_type, type_ops,
};
use crate::scope::leaf::unnest_pairs::t_pg_detoast_str;
use core::ffi::c_void;
use core::ptr::NonNull;
use sift_abi::pg::{BOOLOID, DATEOID, FLOAT4OID, INT2OID, INT4OID};
use sift_abi::{HostSlot, PgNode, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_agg_exec::two::hash::{CTwoHash, two_hash_next, two_hash_probe};
use sift_pg_agg_plan::plan::node::datum::sift_agg_vec_type_of;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::exec::slot_natts;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};

/// A type as the catalog has it.
pub(super) fn datum_type(typid: u32) -> Result<DatumType, SiftError> {
    // SAFETY: a catalog lookup by value.
    let (_, len, byval) = type_ops(typid)?;
    Ok(DatumType { typid, len, byval })
}

/// # Safety
/// `datum` is a text; it and the current context stay readable for `'a`.
unsafe fn detoasted<'a>(datum: usize) -> Result<&'a [u8], SiftError> {
    let (mut data, mut len) = (core::ptr::null(), 0);
    // SAFETY: the caller's promise; the call gives the bytes of the text and their count.
    unsafe {
        t_pg_detoast_str(datum, &mut data, &mut len)?;
        Ok(opt_slice(data.cast(), len as usize))
    }
}

/// The base type of a key and how a group column stores it.
#[derive(Clone, Copy, Debug)]
pub(super) struct KeyType {
    pub(super) cells: CellType,
    base: u32,
}

impl KeyType {
    pub(super) fn of(typid: u32) -> Result<Self, SiftError> {
        let base = two_base_type(typid)?;
        let cells =
            CellType::of_vec(sift_agg_vec_type_of(base)).map_or_else(|| datum_type(base).map(CellType::Datum), Ok)?;
        Ok(Self { cells, base })
    }
    /// # Safety
    /// `datum` is a value of this type; it and the current context stay readable for `'a`.
    pub(super) unsafe fn value<'a>(self, datum: usize) -> Result<CellValue<'a>, SiftError> {
        Ok(match (self.cells, self.base) {
            // SAFETY: the caller's promise.
            (CellType::Text, _) => CellValue::Text(unsafe { detoasted(datum)? }.into()),
            // SAFETY: the caller's promise, for the type looked up.
            (CellType::Datum(typ), _) => CellValue::Datum(unsafe { TypedDatum::new(typ, datum) }),
            (_, INT2OID) => CellValue::Bits(i64::from(datum as i16)),
            (_, INT4OID | DATEOID) => CellValue::Bits(i64::from(datum as i32)),
            (_, BOOLOID) => CellValue::Bits(i64::from(datum as u8 != 0)),
            (_, FLOAT4OID) => CellValue::Bits(f64::from(f32::from_bits(datum as u32)).to_bits() as i64),
            _ => CellValue::Bits(datum as i64),
        })
    }
}

struct AskedSlot(NonNull<HostSlot>);

impl Drop for AskedSlot {
    fn drop(&mut self) {
        // SAFETY: this owner is unique. An error while a slot is dropped leaves it to its context.
        let _ = unsafe { drop_tuple_slot(self.0.as_ptr().cast()) };
    }
}

struct ExprContext(NonNull<u8>);

impl Drop for ExprContext {
    fn drop(&mut self) {
        // SAFETY: this owner is unique.
        unsafe { free_expression_context(self.0.as_ptr()) };
    }
}

fn made<T>(ptr: *mut T) -> Result<NonNull<T>, SiftError> {
    NonNull::new(ptr).ok_or_else(|| SiftError::invariant("no state for the outer rows"))
}

/// The hash of the outer rows, the group it is asked for and the row it is at.
pub(super) struct Spine<'h> {
    hash: &'h mut CTwoHash,
    row: Option<NonNull<HostSlot>>,
    keys: Vec<(NonNull<c_void>, KeyType)>,
    asked: AskedSlot,
    exprs: ExprContext,
    asked_cx: PgMemCtx<'h>,
    row_cx: PgMemCtx<'h>,
}

impl<'h> Spine<'h> {
    /// # Safety
    /// `hash` is finished and nothing else reads it for `'h`; `arm` describes the rows it is asked for; each of
    /// `keys` is an expression over the outer rows with its type, and lives for `'h`.
    pub(super) unsafe fn new(
        hash: &'h mut CTwoHash,
        arm: &'h PgTupleDesc,
        keys: impl Iterator<Item = (Option<&'h PgNode>, u32)>,
        cx: McxtRef<'h>,
    ) -> Result<Self, SiftError> {
        // SAFETY: the caller's promise; every state made here goes to its owner before the next one is made.
        unsafe {
            let asked = AskedSlot(made(make_tuple_slot(arm.as_ptr().cast())?.cast())?);
            let exprs = ExprContext(made(make_expression_context()?)?);
            let key = |(expr, typid): (Option<&'h PgNode>, u32)| {
                let expr = expr.ok_or_else(|| SiftError::invariant("missing spine key expression"))?;
                Ok((made(init_expr(None, expr)?.0)?, KeyType::of(typid)?))
            };
            Ok(Self {
                hash,
                row: None,
                keys: keys.map(key).collect::<Result<_, SiftError>>()?,
                asked,
                exprs,
                asked_cx: child_context(cx, c"sift two scope probe")?,
                row_cx: child_context(cx, c"sift two scope emit")?,
            })
        }
    }
    /// Asks for the outer rows of a group, given as columns of the inner row: number, type and value.
    pub(super) fn ask<'v>(
        &mut self,
        columns: impl Iterator<Item = Result<(i32, u32, CellValue<'v>), SiftError>>,
    ) -> Result<(), SiftError> {
        self.row = None;
        self.asked_cx.reset()?;
        let slot = self.asked.0.as_ptr().cast();
        // SAFETY: the slot is owned, and every value put in it lives in `asked_cx` until it is filled again.
        unsafe {
            slot_step(slot, -1, 0, 0)?;
            let width = slot_natts(slot.cast());
            for column in columns {
                let (attno, typid, value) = column?;
                if !(1..=width).contains(&(attno as usize)) {
                    return Err(SiftError::invariant("a group is asked for by a column that its rows do not have"));
                }
                if let Some(datum) = self.asked_cx.mcxt().switch(|| slot_datum(typid, &value))? {
                    slot_step(slot, attno - 1, 0, datum as i64)?;
                }
            }
            slot_step(slot, 0, 1, 0)?;
            two_hash_probe(self.hash, slot.cast())
        }
    }
    /// Goes to the next outer row of the group.
    pub(super) fn next(&mut self) -> Result<bool, SiftError> {
        self.row = None;
        self.row_cx.reset()?;
        // SAFETY: the hash was asked, and no value of the row before is borrowed.
        unsafe {
            reset_expression_context(self.exprs.0.as_ptr());
            self.row = NonNull::new(two_hash_next(self.hash)?);
        }
        Ok(self.row.is_some())
    }
    /// The value of key `i` in the current row.
    pub(super) fn key(&self, i: usize) -> Result<CellValue<'_>, SiftError> {
        let (Some(row), Some(&(expr, typ))) = (self.row, self.keys.get(i)) else {
            return Err(SiftError::invariant("a key without an outer row"));
        };
        // SAFETY: the row and `row_cx` stay as they are while `self` is borrowed.
        self.row_cx.mcxt().switch(|| unsafe {
            match eval_outer(self.exprs.0.as_ptr(), row.as_ptr().cast(), expr.as_ptr().cast())? {
                Some(datum) => typ.value(datum),
                None => Ok(CellValue::Null),
            }
        })
    }
}

/// The value as a PostgreSQL value of `typid` in the current context.
fn slot_datum(typid: u32, value: &CellValue<'_>) -> Result<Option<usize>, SiftError> {
    Ok(match value {
        CellValue::Null => None,
        CellValue::Bits(bits) => Some(sift_abi::datum::from_int(typid, *bits)),
        // SAFETY: the text is borrowed for the call.
        CellValue::Text(text) => Some(cstring_to_text(text)?),
        // SAFETY: a value of the type it is held with.
        CellValue::Datum(v) => Some(unsafe { datum_copy(v.datum(), v.typ().byval, v.typ().len)?.0 }),
    })
}
