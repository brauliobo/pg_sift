//! What the plan of a projection scan carries from the planner to the executor.

use core::ptr;
use sift_f2_agg::proj::limit_rows;
use sift_host::SiftError;
use sift_pg_base::pg::{PgError, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::leaf::pg_placeholder_datum;
use sift_pg_sys::pg::{self, Const, Datum, ExprContext, List, Node, Oid, ScanKeyData};

#[derive(Clone, Copy, Debug)]
pub(crate) struct OrderKey {
    pub att: i32,
    pub heap_att: i16,
    pub sortop: Oid,
    pub collation: Oid,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
}

/// A condition of the filter that the projection decides: a column compared with a value.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FilterKey {
    pub att: i32,
    pub strategy: i32,
    pub subtype: Oid,
    pub collation: Oid,
    pub flags: i32,
    pub function: Oid,
    /// Null for `IS [NOT] NULL`, and for a column that is the condition itself.
    pub value: *mut Node,
}

/// A column of the table that the projection stores.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StoredColumn {
    pub att: i16,
    pub leaf: i16,
}

#[derive(Clone, Debug)]
pub(crate) struct SortSpec {
    /// The index that owns the projection. Zero when the table owns it.
    pub index: Oid,
    pub derived: Oid,
    pub order: Vec<OrderKey>,
    pub keys: Vec<FilterKey>,
    /// The filter has conditions that the projection cannot decide.
    pub residual: bool,
    /// The columns of the result, when the projection stores all of them.
    pub stored: Option<Vec<StoredColumn>>,
    pub limit: *mut Node,
    pub offset: *mut Node,
}

impl FilterKey {
    fn placeholder(type_id: Oid) -> Result<Datum, SiftError> {
        let (mut known, mut value) = (false, 0);
        sift_pg_base::pg::pg_try(|eb| {
            // SAFETY: the outputs live for the call.
            let (status, datum) = unsafe { pg_placeholder_datum(type_id, false, &mut known, eb) };
            value = datum;
            status
        })?;
        Ok(value as Datum)
    }

    /// The value and whether it is null. While planning there is no `context`, and a parameter counts as any
    /// value of its type.
    ///
    /// # Safety
    /// The value and the context must be live.
    unsafe fn evaluate(&self, context: *mut ExprContext) -> Result<(Datum, bool), SiftError> {
        // SAFETY: the caller upholds it, and the guard catches an error.
        unsafe {
            if self.value.is_null() {
                return Ok(((self.flags == 0).into(), false));
            }
            if pg::IsA::<Const>(self.value.cast()) {
                return Ok(((*self.value.cast::<Const>()).constvalue, false));
            }
            if context.is_null() {
                return Ok((Self::placeholder(guard(|| pg::exprType(self.value))?)?, false));
            }
            Ok(guard(|| {
                let mut is_null = false;
                let state = pg::ExecInitExpr(self.value.cast(), ptr::null_mut());
                (pg::ExecEvalExprSwitchContext(state, context, &mut is_null), is_null)
            })?)
        }
    }

    /// The scan key and whether its value is null.
    ///
    /// # Safety
    /// As for the value and `context` of [`evaluate`](Self::evaluate).
    pub(crate) unsafe fn scan_key(&self, context: *mut ExprContext) -> Result<(ScanKeyData, bool), SiftError> {
        // SAFETY: the caller upholds it.
        let (value, is_null) = unsafe { self.evaluate(context)? };
        let mut key = ScanKeyData::new_zeroed();
        // SAFETY: the guard catches an error of the function lookup.
        guard(|| unsafe {
            pg::ScanKeyEntryInitialize(
                &mut key,
                self.flags,
                self.att as i16,
                self.strategy as u16,
                self.subtype,
                self.collation,
                self.function,
                value,
            );
        })?;
        Ok((key, is_null))
    }
}

impl SortSpec {
    pub(crate) const fn new(index: Oid, derived: Oid, limit: *mut Node, offset: *mut Node) -> Self {
        Self { index, derived, order: Vec::new(), keys: Vec::new(), residual: false, stored: None, limit, offset }
    }

    pub(crate) const fn on_table(&self) -> bool {
        self.index == 0
    }

    pub(crate) fn stored_columns(&self) -> &[StoredColumn] {
        self.stored.as_deref().unwrap_or_default()
    }

    /// The scan keys, and whether one of them compares with null, so that no row passes.
    ///
    /// # Safety
    /// As [`FilterKey::scan_key`].
    pub(crate) unsafe fn scan_keys(&self, context: *mut ExprContext) -> Result<(Vec<ScanKeyData>, bool), SiftError> {
        let mut never = false;
        let keys = self.keys.iter().map(|key| {
            // SAFETY: the caller upholds it.
            let (key, is_null) = unsafe { key.scan_key(context)? };
            never |= is_null;
            Ok::<_, SiftError>(key)
        });
        Ok((keys.collect::<Result<_, _>>()?, never))
    }

    /// How many rows the query reads at most, or -1 when that is unknown.
    ///
    /// # Safety
    /// The context must be live.
    pub(crate) unsafe fn row_limit(&self, context: *mut ExprContext) -> Result<i32, PgError> {
        // SAFETY: the caller upholds it, and the plan keeps the expressions.
        unsafe {
            Ok(match row_count(self.limit, context)? {
                Some(rows) => limit_rows(rows, row_count(self.offset, context)?.unwrap_or(0)),
                None => -1,
            })
        }
    }

    /// The form that a plan can hold.
    pub(crate) fn pack(&self) -> Result<*mut List, PgError> {
        let mut ints = vec![self.index as i32, self.derived as i32, self.residual.into(), self.stored.is_some().into()];
        ints.extend([self.order.len() as i32, self.keys.len() as i32]);
        for key in &self.order {
            ints.extend([key.att, key.heap_att.into(), key.sortop as i32, key.collation as i32]);
            ints.extend([key.desc, key.nulls_first, key.notnull].map(i32::from));
        }
        for key in &self.keys {
            ints.extend([key.att, key.strategy, key.subtype as i32, key.collation as i32, key.flags]);
            ints.push(key.function as i32);
        }
        ints.extend(self.stored_columns().iter().flat_map(|column| [column.att, column.leaf].map(i32::from)));
        // SAFETY: the nodes belong to the planner, and the guard catches an error of an allocation.
        guard(|| unsafe {
            let ints = ints.iter().fold(ptr::null_mut(), |list, &value| pg::lappend_int(list, value));
            let nodes = [ints.cast(), self.limit, self.offset].into_iter().chain(self.keys.iter().map(|key| key.value));
            nodes.fold(ptr::null_mut(), |list, node| pg::lappend(list, node.cast()))
        })
    }

    /// # Safety
    /// `plan` must be a list that [`pack`](Self::pack) made, and it must outlive the result.
    pub(crate) unsafe fn unpack(plan: *mut List) -> Result<Self, SiftError> {
        // SAFETY: the caller upholds it.
        let (ints, nodes) = unsafe {
            let nodes = pg::foreach::<Node>(plan).collect::<Vec<_>>();
            let ints = nodes.first().map_or(ptr::null_mut(), |list| list.cast::<List>());
            let ints = (0..pg::list_length(ints) as usize).map(|n| pg::lfirst_int(pg::list_nth_cell(ints, n)));
            (ints.collect::<Vec<i32>>(), nodes)
        };
        let damaged = || SiftError::invariant("the plan of a projection scan is damaged");
        let (&[index, derived, residual, only_stored, norder, nkeys], rest) =
            ints.split_first_chunk().ok_or_else(damaged)?;
        let (order, rest) = rest.split_at_checked(norder as usize * 7).ok_or_else(damaged)?;
        let (keys, stored) = rest.split_at_checked(nkeys as usize * 6).ok_or_else(damaged)?;
        let &[_, limit, offset, ref values @ ..] = nodes.as_slice() else {
            return Err(damaged());
        };
        let order =
            order.as_chunks::<7>().0.iter().map(|&[att, heap_att, sortop, collation, desc, first, notnull]| OrderKey {
                att,
                heap_att: heap_att as i16,
                sortop: sortop as Oid,
                collation: collation as Oid,
                desc: desc != 0,
                nulls_first: first != 0,
                notnull: notnull != 0,
            });
        let keys = keys.as_chunks::<6>().0.iter().zip(values);
        let keys = keys.map(|(&[att, strategy, subtype, collation, flags, function], &value)| FilterKey {
            att,
            strategy,
            subtype: subtype as Oid,
            collation: collation as Oid,
            flags,
            function: function as Oid,
            value,
        });
        let stored = stored.as_chunks::<2>().0.iter();
        let stored = stored.map(|&[att, leaf]| StoredColumn { att: att as i16, leaf: leaf as i16 });
        Ok(Self {
            index: index as Oid,
            derived: derived as Oid,
            order: order.collect(),
            keys: keys.collect(),
            residual: residual != 0,
            stored: (only_stored != 0).then(|| stored.collect()),
            limit,
            offset,
        })
    }
}

/// The value of a `LIMIT` or `OFFSET`, or nothing when it is absent or null.
///
/// # Safety
/// The expression and the context must be live.
unsafe fn row_count(count: *mut Node, context: *mut ExprContext) -> Result<Option<i64>, PgError> {
    if count.is_null() {
        return Ok(None);
    }
    // SAFETY: the caller upholds it, and the guard catches an error.
    guard(|| unsafe {
        let mut is_null = false;
        let state = pg::ExecInitExpr(count.cast(), ptr::null_mut());
        let value = pg::ExecEvalExprSwitchContext(state, context, &mut is_null);
        (!is_null).then_some(value as i64)
    })
}
