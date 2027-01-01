use crate::consts::INDEX_MAX_KEYS;
use crate::index_access::document::{BuildRow, Document, KeyColumns};
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};
use sift_pg_base::sys::pg::{self, Datum, EState, ExprContext, IndexInfo, TupleTableSlot};

/// Forms the key values of an index from a row in a slot of its table.
pub(crate) struct RowKeys<'a> {
    keys: KeyColumns<'a>,
    info: PgRef<'a, IndexInfo>,
    executor: PgRef<'a, EState>,
    expressions: PgRef<'a, ExprContext>,
    slot: PgRef<'a, TupleTableSlot>,
    values: [u64; INDEX_MAX_KEYS],
    nulls: [bool; INDEX_MAX_KEYS],
}

impl<'a> RowKeys<'a> {
    /// # Safety
    /// `index` must be an index and `slot` a slot of its table. Both must live for `'a`.
    pub(crate) unsafe fn open(
        index: &'a HostRel,
        slot: PgRef<'a, TupleTableSlot>,
        cx: McxtRef<'a>,
    ) -> Result<Self, PgError> {
        // SAFETY: the caller holds the index open for `'a`.
        let keys = KeyColumns::open(index, cx)?;
        let (info, executor, expressions) = cx.switch(|| {
            // SAFETY: as above.
            guard(|| unsafe {
                let info = pg::BuildIndexInfo(index.as_ptr().cast());
                let executor = pg::CreateExecutorState();
                let expressions = pg::MakePerTupleExprContext(executor);
                (*expressions).ecxt_scantuple = slot.as_ptr();
                (info, executor, expressions)
            })
        })?;
        let info = unsafe { PgRef::from_raw(info) }.ok_or_else(|| SiftError::invariant("missing info"))?;
        let executor = unsafe { PgRef::from_raw(executor) }.ok_or_else(|| SiftError::invariant("missing executor"))?;
        let expressions =
            unsafe { PgRef::from_raw(expressions) }.ok_or_else(|| SiftError::invariant("missing expressions"))?;
        let (values, nulls) = ([0; INDEX_MAX_KEYS], [true; INDEX_MAX_KEYS]);
        Ok(Self { keys, info, executor, expressions, slot, values, nulls })
    }

    /// Forms the values of the row that the slot holds.
    ///
    /// # Safety
    /// The slot must hold a row, which must stay in it while the values are used. Can raise an error.
    pub(crate) unsafe fn form(&mut self) {
        // SAFETY: the parts belong together, and the values live until the next row is formed.
        unsafe {
            pg::MemoryContextReset((*self.expressions.as_ptr()).ecxt_per_tuple_memory);
            let (values, nulls) = (self.values.as_mut_ptr().cast::<Datum>(), self.nulls.as_mut_ptr());
            pg::FormIndexDatum(self.info.as_ptr(), self.slot.as_ptr(), self.executor.as_ptr(), values, nulls);
        }
    }

    pub(crate) fn keys(&self) -> KeyColumns<'a> {
        self.keys
    }

    pub(crate) fn row(&self) -> BuildRow<'_> {
        // SAFETY: every value is null or was formed for its key column.
        unsafe { self.keys.row(&self.values, &self.nulls) }
    }

    /// The context of the values of one row.
    pub(crate) fn context(&self) -> McxtRef<'_> {
        // SAFETY: the context lives as long as the executor state, and only `form` resets it.
        unsafe { McxtRef::from_raw((*self.expressions.as_ptr()).ecxt_per_tuple_memory.cast()) }
    }

    pub(crate) fn document(&self) -> Result<Option<Document<'_>>, PgError> {
        self.row().document(self.context())
    }

    pub(crate) fn close(self) -> Result<(), PgError> {
        // SAFETY: nothing uses the executor state any more.
        guard(|| unsafe { pg::FreeExecutorState(self.executor.as_ptr()) })
    }
}
