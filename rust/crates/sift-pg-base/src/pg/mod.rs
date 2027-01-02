#[cfg(feature = "host-pg")]
macro_rules! pg_guard {
    ($call:ident($($arg:expr),* $(,)?)) => {
        // SAFETY: inputs are live PostgreSQL handles/scalars and the call is guarded against PG errors.
        super::guard(|| unsafe { sift_pg_sys::pg::$call($($arg),*) })
    };
}

#[cfg(feature = "host-pg")]
macro_rules! pg_reads {
    ($($vis:vis fn $name:ident($($arg:ident: $ty:ty),*) -> $out:ty = $read:ident($($value:expr),*);)*) => {$(
        #[inline]
        $vis fn $name($($arg: $ty),*) -> Result<$out, sift_host::SiftError> {
            // SAFETY: these PostgreSQL calls take scalar values and borrowed nodes and retain no pointer.
            Ok(super::guard(|| unsafe { sift_pg_sys::pg::$read($($value),*) })?)
        }
    )*};
}

#[cfg(feature = "host-pg")]
macro_rules! pg_live {
    ($($vis:vis fn $name:ident $(<$lt:lifetime>)? ($($arg:ident: $ty:ty),*) -> $out:ty = $call:ident($($value:expr),*);)*) => {$(
        #[inline]
        $vis fn $name $(<$lt>)? ($($arg: $ty),*) -> Result<$out, sift_host::SiftError> {
            // SAFETY: inputs are live PostgreSQL values and the returned node lives in the current context.
            unsafe { super::planner::live(super::guard(|| sift_pg_sys::pg::$call($($value),*))?) }
        }
    )*};
}

#[cfg(feature = "host-pg")]
pub mod arg_extreme;
#[cfg(feature = "host-pg")]
pub mod ast;
#[cfg(feature = "host-pg")]
pub mod borrow;
#[cfg(feature = "host-pg")]
pub mod bounds;
#[cfg(feature = "host-pg")]
pub mod budget;
#[cfg(feature = "host-pg")]
pub mod buf;
#[cfg(feature = "host-pg")]
pub mod build;
#[cfg(feature = "host-pg")]
pub mod build_scan;
#[cfg(feature = "host-pg")]
mod bytes;
#[cfg(feature = "host-pg")]
pub mod catalog;
#[cfg(feature = "host-pg")]
mod caught;
#[cfg(feature = "host-pg")]
pub mod column_stats;
#[cfg(feature = "host-pg")]
pub mod custom_scan;
#[cfg(feature = "host-pg")]
pub mod dlist;
#[cfg(feature = "host-pg")]
pub mod entry;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod phase_test;
/// Without PostgreSQL there are no entries.
#[cfg(not(feature = "host-pg"))]
#[macro_export]
macro_rules! pg_plain {
    ($($t:tt)*) => {};
}
/// Without PostgreSQL there are no entries.
#[cfg(not(feature = "host-pg"))]
#[macro_export]
macro_rules! pg_by_address {
    ($($t:tt)*) => {};
}
pub mod error;
#[cfg(feature = "host-pg")]
pub mod exec;
#[cfg(feature = "host-pg")]
pub mod executor;
#[cfg(feature = "host-pg")]
pub mod explain;
#[cfg(feature = "host-pg")]
pub mod exprs;
#[cfg(feature = "host-pg")]
pub mod externs;
mod held;
pub use held::{Held, held};
pub mod float4;
#[cfg(feature = "host-pg")]
pub mod frame;
#[cfg(feature = "host-pg")]
pub mod gateway;
#[cfg(feature = "host-pg")]
mod guard;
#[cfg(feature = "host-pg")]
pub mod guarded;
#[cfg(feature = "host-pg")]
mod heavy_lock;
#[cfg(feature = "host-pg")]
pub mod index_am;
#[cfg(feature = "host-pg")]
pub mod index_entries;
#[cfg(feature = "host-pg")]
pub mod latch;
mod leaf;
#[cfg(feature = "host-pg")]
pub mod list;
#[cfg(feature = "host-pg")]
pub mod lwlock;
#[cfg(feature = "host-pg")]
pub mod mcxt;
pub mod mem;
#[cfg(feature = "host-pg")]
pub mod nodes;
#[cfg(feature = "host-pg")]
pub mod operator;
#[cfg(feature = "host-pg")]
pub mod owned;
#[cfg(feature = "host-pg")]
pub mod pages;
#[cfg(feature = "host-pg")]
pub mod planner;
#[cfg(feature = "host-pg")]
pub mod planning;
#[cfg(feature = "host-pg")]
pub mod rel;
#[cfg(feature = "host-pg")]
mod rel_kind;
#[cfg(feature = "host-pg")]
pub(crate) mod report;
#[cfg(feature = "host-pg")]
pub mod scan;
#[cfg(feature = "host-pg")]
pub mod scratch;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod selftest;
#[cfg(feature = "host-pg")]
pub mod server;
#[cfg(feature = "host-pg")]
pub mod setting;
#[cfg(feature = "host-pg")]
pub mod shmem;
#[cfg(feature = "host-pg")]
mod snapshot;
#[cfg(feature = "host-pg")]
mod sort;
mod spill;
#[cfg(not(feature = "host-pg"))]
mod spill_embed;
#[cfg(feature = "host-pg")]
mod spill_pg;
mod spill_pos;
#[cfg(feature = "host-pg")]
pub mod sql_call;
#[cfg(all(feature = "host-pg", feature = "testing"))]
mod step;
#[cfg(feature = "host-pg")]
mod subxact;
#[cfg(feature = "host-pg")]
pub mod table_scan;
#[cfg(feature = "host-pg")]
mod temp_file;
#[cfg(feature = "host-pg")]
pub mod tree;
#[cfg(feature = "host-pg")]
pub mod try_call;
#[cfg(feature = "host-pg")]
pub mod types;
#[cfg(feature = "host-pg")]
pub mod vacuum;
#[cfg(feature = "host-pg")]
pub mod vec;
#[cfg(feature = "host-pg")]
pub mod wal;
#[cfg(feature = "host-pg")]
pub mod worker;
#[cfg(feature = "host-pg")]
pub mod xact;
#[cfg(feature = "host-pg")]
pub use ast::{PgVarInfo, contain_volatile, expr_type, list_free, node_tag, strip_relabel, var_info};
#[cfg(feature = "host-pg")]
pub use bounds::fast_phase;
#[cfg(feature = "host-pg")]
pub use bytes::PgBytes;
#[cfg(feature = "host-pg")]
pub use caught::{OnRelation, PgError};
#[cfg(feature = "host-pg")]
pub use column_stats::ColumnStats;
pub use error::{check_interrupts, err_from_buf, pg_try};
#[cfg(feature = "host-pg")]
#[cfg(feature = "host-pg")]
pub use gateway::{
    palloc_aligned_checked, palloc_aligned_in_checked, palloc_checked, palloc_in_checked, palloc0_checked,
    palloc0_in_checked, pstrdup_bytes_in_checked, pstrdup_checked, pstrdup_in_checked, repalloc_checked,
};
#[cfg(feature = "host-pg")]
pub use guard::{Pg, guard, guard_with, while_library_starts};
#[cfg(feature = "host-pg")]
pub use heavy_lock::{HeavyLock, HeldHeavyLock, PartLock};
#[cfg(feature = "host-pg")]
pub use list::{list_iter, list_len, list_nth, list_nth_int, list_nth_oid, list_oids};
#[cfg(feature = "host-pg")]
pub use mcxt::{McxtRef, PgMcxtGuard, PgMemCtx, context, mcxt_current, mcxt_switch};
pub use mem::{PgBox, PgSlice};
#[cfg(feature = "host-pg")]
pub use mem::{alloc_typed, alloc_typed_in, grow_typed};
pub use mem::{checked_array_bytes, checked_grow_cap, zero_grown_tail};
#[cfg(feature = "host-pg")]
pub use owned::PgOwned;
#[cfg(feature = "host-pg")]
pub use rel::{OpenRel, RelFields};
#[cfg(feature = "host-pg")]
pub use rel_kind::{
    AccessMethod, Column, ColumnIndex, IndexRel, Ours, Preagg, PreaggIndex, Projection, ProjectionIndex, RelKind,
    Scope, ScopeIndex, SiftTable, Table, TableRel, Text, TextIndex,
};
#[cfg(feature = "host-pg")]
pub use scan::{IndexScan, NewKeys, StartedScan, TidBitmap};
#[cfg(feature = "host-pg")]
pub use scratch::McxtOps;
#[cfg(feature = "host-pg")]
pub use sift_host::{HostReport, SqlState};
pub use sift_pg_macros::pg_entry;
#[cfg(feature = "host-pg")]
pub use snapshot::{RegisteredSnap, SnapFields, active_snapshot};
#[cfg(feature = "host-pg")]
pub use sort::{RowSorter, tuplesort_end, tuplesort_performsort};
pub use spill::{FileSetRef, SharedSpill, SpillFile};
pub use spill_pos::SpillPos;
#[cfg(feature = "host-pg")]
pub use sql_call::{CallArgs, SqlCall};
#[cfg(feature = "host-pg")]
pub use subxact::{subxact, subxact_read};
#[cfg(feature = "host-pg")]
pub use table_scan::{ArrayValue, RowValue, TableRow, TableRows};
#[cfg(feature = "host-pg")]
pub use temp_file::TempFile;
#[cfg(feature = "host-pg")]
pub use try_call::{pg_try_call, pg_try_eb, pg_try_eb_or, pg_try_in_mcxt_or};
#[cfg(feature = "host-pg")]
pub use types::{BudgetKind, BufferLock, LockMode, SysCacheId};
#[cfg(feature = "host-pg")]
pub use vec::PgVec;
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_special_vars() -> (u32, u32, u32) {
    let pg = sift_pg_sys::pg_layout();
    (pg.inner_var as u32, pg.outer_var as u32, pg.index_var as u32)
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn path_disabled(path: &sift_pg_sys::pg::Path) -> bool {
    #[cfg(feature = "pg17")]
    // SAFETY: `disable_cost` is a PostgreSQL planner global.
    {
        path.startup_cost >= unsafe { sift_pg_sys::pg::disable_cost }
    }
    #[cfg(not(feature = "pg17"))]
    {
        path.disabled_nodes > 0
    }
}
