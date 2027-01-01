//! The callback of an index build scan: PostgreSQL calls one function with the address of the state.
use core::ffi::c_void;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_sys::pg::ItemPointerData;

use super::RelFields;

pub(super) const COLUMNS: usize = sift_pg_sys::pg::INDEX_MAX_KEYS as usize;

/// Takes the rows that an index build scan reads.
pub trait BuildRows {
    /// `values` and `nulls` have one entry for each column of the index.
    fn row(&mut self, tid: &ItemPointerData, values: &[usize], nulls: &[bool]) -> Result<(), SiftError>;
}

/// `IndexBuildCallback` of PostgreSQL.
pub type IndexBuildCallback =
    unsafe extern "C" fn(*mut c_void, *mut ItemPointerData, *mut usize, *mut bool, bool, *mut c_void);

/// The state that a scan hands back to its callback, borrowed until the scan returns.
#[derive(Debug)]
pub struct BuildScan<'a, T> {
    rows: &'a mut T,
    natts: usize,
}

impl<'a, T: BuildRows> BuildScan<'a, T> {
    pub fn new(rows: &'a mut T, index: &HostRel) -> Self {
        Self { rows, natts: index.column_count() }
    }

    /// The callback and its state, for the scan of the index given to [`new`](Self::new).
    pub fn callback(&mut self) -> (IndexBuildCallback, *mut c_void) {
        (row::<T>, core::ptr::from_mut(self).cast())
    }
}

unsafe extern "C" fn row<T: BuildRows>(
    _index: *mut c_void,
    tid: *mut ItemPointerData,
    values: *mut usize,
    nulls: *mut bool,
    _alive: bool,
    state: *mut c_void,
) {
    // SAFETY: `state` is the `BuildScan` of `callback`, and PostgreSQL passes a row of the index.
    unsafe {
        super::frame::global::result(|| {
            let scan = &mut *state.cast::<BuildScan<'_, T>>();
            let (mut row, mut null) = ([0; COLUMNS], [false; COLUMNS]);
            for (i, (value, is_null)) in row.iter_mut().zip(&mut null).enumerate().take(scan.natts) {
                (*value, *is_null) = (*values.add(i), *nulls.add(i));
            }
            scan.rows.row(&*tid, &row[..scan.natts], &null[..scan.natts])
        })
    }
}
