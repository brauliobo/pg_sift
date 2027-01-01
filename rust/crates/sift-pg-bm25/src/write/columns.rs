use crate::index_access::doc::is_intlike;
use crate::index_access::safe_requests::{StoredColumns, read_attributes, stored_columns, visit_phase};
use crate::seg_abi::SIFT_ATTR_MAXCOLS;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_bm25::segment::attributes::{AttributeLayout, AttributeState};
use sift_host::SiftError;
use sift_pg_base::pg::build::OwnedTupleSlot;
use sift_pg_base::pg::{LockMode, McxtRef, OpenRel, RelFields, TableRel};

const PHASE_BM25_ATTR_SOURCE: c_int = 5;

/// Reads the columns that an index stores beside its documents from the table.
#[derive(Debug)]
pub(crate) struct TableColumns<'t> {
    /// For a table that is not a heap.
    slot: Option<OwnedTupleSlot<'t>>,
    table: OpenRel<TableRel>,
    columns: StoredColumns,
    integers: [bool; SIFT_ATTR_MAXCOLS],
    layout: AttributeLayout,
}

impl<'t> TableColumns<'t> {
    /// `None` when `index` stores no columns.
    pub(crate) fn open(index: &HostRel, cx: McxtRef<'t>) -> Result<Option<Self>, SiftError> {
        let columns = stored_columns(index)?;
        if columns.count == 0 {
            return Ok(None);
        }
        visit_phase(PHASE_BM25_ATTR_SOURCE)?;
        let integers = core::array::from_fn(|column| column < columns.count && is_intlike(columns.types[column]));
        let bits = (0..columns.count).fold(0, |bits, column| bits | u8::from(integers[column]) << column);
        let layout = AttributeLayout::new(columns.count, bits)?;
        let table = index.indexed_table().ok_or_else(|| SiftError::invariant("sift: an index without a table"))?;
        let table = OpenRel::<TableRel>::open(table, LockMode::ACCESS_SHARE)?;
        let slot = if table.is_heap() { None } else { Some(OwnedTupleSlot::for_table(cx, &table)?) };
        Ok(Some(Self { slot, table, columns, integers, layout }))
    }

    pub(crate) const fn layout(&self) -> AttributeLayout {
        self.layout
    }

    pub(crate) fn read(
        &self,
        block: u32,
        offsets: &[u16],
        values: &mut [i64],
        states: &mut [AttributeState],
    ) -> Result<(), SiftError> {
        read_attributes(
            &self.table,
            self.slot.as_deref(),
            &self.columns,
            &self.integers,
            block,
            offsets,
            values,
            states,
        )
    }
}
