//! The row buffer of a relation: made from its part spec, and its cells as the hosts hand them over.

use std::rc::Rc;

use sift_alloc::{Budget, Full};
use sift_f2_l0::rows::{Cell, Kind, Layout, Limits, RowKey, RowSource, Rows, SortKey, Value, pack_key};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::{CSiftCell, CSiftPartSpec};
use sift_pg_base::c::sift_host_limit_get;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::budget::backend_budget;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};

pub const fn kind_of(code: i32) -> Kind {
    match code as u32 {
        k if k == SIFT_CELL_INT as u32 => Kind::Int,
        k if k == SIFT_CELL_F8 as u32 => Kind::Float,
        _ => Kind::Text,
    }
}

pub const fn kind_code(kind: Kind) -> i32 {
    match kind {
        Kind::Int => SIFT_CELL_INT as i32,
        Kind::Float => SIFT_CELL_F8 as i32,
        Kind::Text => SIFT_CELL_STR as i32,
    }
}

fn sort_keys(spec: &CSiftPartSpec) -> impl Iterator<Item = SortKey> {
    // SAFETY: a spec has a column for each of its sort columns.
    let cols = unsafe { opt_slice(spec.sort_cols, spec.nsort.max(0) as usize) };
    cols.iter().zip(spec.sort_flags).map(|(&col, flags)| SortKey { col: col.into(), flags })
}

fn kinds(spec: &CSiftPartSpec) -> &[i32] {
    // SAFETY: a spec has a kind for each of its columns.
    unsafe { opt_slice(spec.kinds, spec.ncols.max(0) as usize) }
}

pub fn layout_of(spec: &CSiftPartSpec) -> Layout {
    // SAFETY: a spec has a parent for each of its columns, or no array of them.
    let parents = unsafe { spec.parent.as_ref().map(|first| opt_slice(first, kinds(spec).len())) };
    Layout::new(
        kinds(spec).iter().map(|&kind| kind_of(kind)).collect(),
        parents.unwrap_or_default().iter().map(|&parent| usize::try_from(parent).ok()).collect(),
        sort_keys(spec).collect(),
    )
}

/// What the rows of a buffer are charged to. The writer empties a buffer that takes more than its share of `work_mem`,
/// after the row that filled it: one row may be wider than that, and only the limit of the server refuses it.
pub fn rows_budget() -> Result<Budget, Full> {
    backend_budget(usize::MAX, 0)
}

/// An empty row buffer for the parts of `spec`.
pub fn new_rows(spec: &CSiftPartSpec) -> Result<Rows, SiftError> {
    rows_of(Rc::new(layout_of(spec)))
}

/// An empty row buffer for rows of `layout`, with the limits of the server.
pub fn rows_of(layout: Rc<Layout>) -> Result<Rows, SiftError> {
    let most = Limits::default();
    // SAFETY: the limits are read on the backend thread.
    let limit =
        |name: &core::ffi::CStr, most: usize| unsafe { sift_host_limit_get(name.as_ptr(), most as i64) as usize };
    let limits = Limits { rows: limit(c"rowbuf_rows", most.rows), elems: limit(c"rowbuf_elems", most.elems) };
    Rows::new(layout, limits, rows_budget()?)
}

/// The rows that column deltas are folded into.
pub trait FoldRows: core::fmt::Debug {
    fn count(&self) -> usize;
    fn kind(&self, col: usize) -> Kind;
    fn cell(&self, col: usize, row: usize) -> Cell<'_>;
    fn set(&mut self, col: usize, row: usize, cell: &Cell<'_>) -> Result<(), SiftError>;
    fn set_tid(&mut self, row: usize, tid: u64);
    /// The rows as a buffer whose groups can change their number of elements.
    fn grouped(&mut self) -> Result<&mut Rows, SiftError>;
}

/// The value of a cell of a column of `kind`.
///
/// # Safety
/// The text and the payload of the cell must be readable for `'a`.
#[inline]
pub unsafe fn cell_of<'a>(from: &CSiftCell, kind: Kind) -> Cell<'a> {
    let value = match kind {
        Kind::Int => Value::Int(from.i),
        Kind::Float => Value::Float(from.f),
        // SAFETY: the caller promises it.
        Kind::Text => Value::Text(unsafe { opt_slice(from.s.cast(), from.slen as usize) }),
    };
    // SAFETY: the caller promises it.
    let payload = unsafe { opt_slice(from.xp.cast(), from.xplen as usize) };
    Cell { value: (!from.isnull).then_some(value), tag: from.tag, payload }
}

/// A row as the hosts hand it over: a cell per column, and per member of a group an array of a cell per element.
#[derive(Debug)]
pub struct HostRow<'a> {
    kinds: &'a [i32],
    cells: &'a [CSiftCell],
    elems: &'a [*const CSiftCell],
}

impl<'a> HostRow<'a> {
    /// # Safety
    /// The arrays, the texts and the payloads of the cells must be readable for `'a`.
    #[inline]
    pub unsafe fn new(spec: &'a CSiftPartSpec, cells: *const CSiftCell, elems: *const *const CSiftCell) -> Self {
        let kinds = kinds(spec);
        // SAFETY: the caller promises it.
        unsafe { Self { kinds, cells: opt_slice(cells, kinds.len()), elems: opt_slice(elems, kinds.len()) } }
    }
}

impl RowSource for HostRow<'_> {
    #[inline(always)]
    fn cell(&self, col: usize) -> Cell<'_> {
        // SAFETY: `new` was promised it.
        unsafe { cell_of(&self.cells[col], kind_of(self.kinds[col])) }
    }
    #[inline(always)]
    fn elem(&self, _group: usize, col: usize, at: usize) -> Cell<'_> {
        // SAFETY: as above, and a member has as many elements as the cell of its group counts.
        unsafe { cell_of(&*self.elems[col].add(at), kind_of(self.kinds[col])) }
    }
}

/// The cell as the hosts take it; it points into `cell`.
#[inline]
pub fn host_cell(cell: Cell<'_>) -> CSiftCell {
    let mut to = CSiftCell { isnull: cell.value.is_none(), tag: cell.tag, ..CSiftCell::default() };
    match cell.value {
        Some(Value::Int(value)) => to.i = value,
        Some(Value::Float(value)) => to.f = value,
        Some(Value::Text(text)) => (to.s, to.slen) = (text.as_ptr().cast(), text.len() as u32),
        None => {}
    }
    if !cell.payload.is_empty() {
        (to.xp, to.xplen) = (cell.payload.as_ptr().cast(), cell.payload.len() as u32);
    }
    to
}

/// The key of a row with these cells, of which only those of the sort columns are read; without an address, the prefix
/// that all rows of equal sort columns share.
pub fn row_key(spec: &CSiftPartSpec, cells: &[CSiftCell], tid: Option<u64>) -> Result<RowKey, SiftError> {
    let int_keys = sort_keys(spec).take_while(|key| kind_of(kinds(spec)[key.col]) == Kind::Int);
    let ints = int_keys.map(|key| ((!cells[key.col].isnull).then_some(cells[key.col].i), key.flags));
    pack_key(ints, spec.nsort.max(0) as usize, tid)
}
