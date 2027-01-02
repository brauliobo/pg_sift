use crate::common::pg_f8_cmp;
use crate::guard::opt_slice;
use core::cmp::Ordering;
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::heap::{sift_down, sift_up};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{
    CSiftCell, CSiftProjColumns, CSiftProjSpec, SIFT_CELL_F8, SIFT_CELL_STR, SIFT_PROJ_MAX_COLS,
};

/// A row of a sorted source: its address and its cells.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SortedRow {
    pub(crate) tid: u64,
    cells: *const [CSiftCell],
}

impl SortedRow {
    pub(crate) const fn new(tid: u64, cells: &[CSiftCell]) -> Self {
        Self { tid, cells: core::ptr::from_ref(cells) }
    }

    pub(crate) const fn cells(&self) -> &[CSiftCell] {
        // SAFETY: `new` requires it.
        unsafe { &*self.cells }
    }

    /// The text of a column of texts.
    fn text(&self, leaf: usize) -> &[u8] {
        let cell = &self.cells()[leaf];
        // SAFETY: `new` requires it.
        unsafe { opt_slice(cell.s.cast(), cell.slen as usize) }
    }
}

/// A sorted source of a merge.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Part(usize),
    Kept,
}

/// Gives the next row of each source.
pub(crate) trait Sources {
    fn next_of(&mut self, source: Source) -> Result<Option<SortedRow>, SiftError>;
}

#[derive(Copy, Clone, Debug)]
struct Head {
    src: Source,
    row: SortedRow,
}

/// The order of the rows of a scan. Rows that compare equal follow their address in the table.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Order {
    spec: *const CSiftProjSpec,
    cols: *const CSiftProjColumns,
}

/// Merges sorted sources: a heap of the next row of each one.
#[derive(Debug)]
pub(crate) struct Merge {
    order: Order,
    limit: i64,
    given: i64,
    heads: Vec<Head>,
    advance: bool,
}

/// The memory of a merge for each source.
pub(crate) const HEAD_BYTES: usize = size_of::<Head>();
#[cfg(feature = "testing")]
use sift_pg_base::pg::externs::sift_f2e_pg_totals_phase_visit;
#[cfg(feature = "testing")]
#[inline]
pub(crate) fn proj_phase_visit(which: c_int) {
    unsafe { sift_f2e_pg_totals_phase_visit(which) };
}
#[cfg(not(feature = "testing"))]
#[inline]
pub(crate) fn proj_phase_visit(_which: c_int) {}
impl Order {
    pub(crate) fn new(spec: &CSiftProjSpec, cols: &CSiftProjColumns) -> Self {
        Self { spec, cols }
    }

    pub(crate) fn compare(self, a: &SortedRow, b: &SortedRow) -> Ordering {
        // SAFETY: `new` requires `spec` and `cols` with valid column definitions.
        let (spec, col_defs) = unsafe {
            let cols = &*self.cols;
            (&*self.spec, sift_pg_base::guard::opt_slice(cols.col, cols.n.max(0) as usize))
        };
        let nkeys = spec.nkeys.clamp(0, SIFT_PROJ_MAX_COLS as i32) as usize;
        for key in &spec.key[..nkeys] {
            let leaf = key.leaf as usize;
            let (x, y) = (&a.cells()[leaf], &b.cells()[leaf]);
            let order = match (x.isnull, y.isnull) {
                (true, true) => continue,
                (false, false) => {
                    let order = match col_defs[leaf].kind {
                        SIFT_CELL_F8 => pg_f8_cmp(x.f, y.f).cmp(&0),
                        SIFT_CELL_STR => a.text(leaf).cmp(b.text(leaf)),
                        _ => x.i.cmp(&y.i),
                    };
                    if key.desc { order.reverse() } else { order }
                }
                (x_null, _) if x_null == key.nulls_first => Ordering::Less,
                _ => Ordering::Greater,
            };
            if order.is_ne() {
                return order;
            }
        }
        a.tid.cmp(&b.tid)
    }

    fn before(self, a: &Head, b: &Head) -> bool {
        self.compare(&a.row, &b.row).is_lt()
    }
}

impl Merge {
    pub(crate) fn new(order: Order, limit: i64, sources: usize) -> Self {
        proj_phase_visit(22);
        Self { order, limit, given: 0, heads: Vec::with_capacity(sources), advance: false }
    }

    /// Adds a source, unless it is empty.
    pub(crate) fn add(&mut self, src: Source, sources: &mut impl Sources) -> Result<(), SiftError> {
        let Some(row) = sources.next_of(src)? else {
            return Ok(());
        };
        proj_phase_visit(23);
        self.heads.push(Head { src, row });
        let order = self.order;
        sift_up(&mut self.heads, |a, b| order.before(a, b));
        Ok(())
    }

    /// The next row in order. The row is valid until the next call.
    pub(crate) fn next(&mut self, sources: &mut impl Sources) -> Result<Option<SortedRow>, SiftError> {
        if self.limit >= 0 && self.given >= self.limit {
            return Ok(None);
        }
        if core::mem::take(&mut self.advance)
            && let Some(src) = self.source()
        {
            match sources.next_of(src)? {
                Some(row) => self.heads[0] = Head { src, row },
                None => drop(self.heads.swap_remove(0)),
            }
            let order = self.order;
            sift_down(&mut self.heads, 0, |a, b| order.before(a, b));
        }
        let top = self.heads.first().map(|head| head.row);
        if top.is_some() {
            self.advance = true;
            self.given += 1;
        }
        Ok(top)
    }

    /// The source of the row that `next` returned last.
    pub(crate) fn source(&self) -> Option<Source> {
        self.heads.first().map(|head| head.src)
    }
}
