//! The routine an index access method hands to PostgreSQL.

use core::{ptr, ptr::NonNull};
use sift_pg_sys::pg::{IndexAmRoutine, NodeTag};

use super::{McxtOps, McxtRef, PgError, sql_call::IntoDatum};

/// An access method without callbacks and without abilities. A routine names what it has and takes the rest
/// from here: `IndexAmRoutine { ambuild: Some(build), ..NO_INDEX_AM }`.
pub const NO_INDEX_AM: IndexAmRoutine = IndexAmRoutine {
    type_: NodeTag::T_IndexAmRoutine,
    amstrategies: 0,
    amsupport: 0,
    amoptsprocnum: 0,
    amcanorder: false,
    amcanorderbyop: false,
    #[cfg(not(feature = "pg17"))]
    amcanhash: false,
    #[cfg(not(feature = "pg17"))]
    amconsistentequality: false,
    #[cfg(not(feature = "pg17"))]
    amconsistentordering: false,
    amcanbackward: false,
    amcanunique: false,
    amcanmulticol: false,
    amoptionalkey: false,
    amsearcharray: false,
    amsearchnulls: false,
    amstorage: false,
    amclusterable: false,
    ampredlocks: false,
    amcanparallel: false,
    amcanbuildparallel: false,
    amcaninclude: false,
    amusemaintenanceworkmem: false,
    amsummarizing: false,
    amparallelvacuumoptions: 0,
    amkeytype: 0,
    ambuild: None,
    ambuildempty: None,
    aminsert: None,
    aminsertcleanup: None,
    ambulkdelete: None,
    amvacuumcleanup: None,
    amcanreturn: None,
    amcostestimate: None,
    #[cfg(not(feature = "pg17"))]
    amgettreeheight: None,
    amoptions: None,
    amproperty: None,
    ambuildphasename: None,
    amvalidate: None,
    amadjustmembers: None,
    ambeginscan: None,
    amrescan: None,
    amgettuple: None,
    amgetbitmap: None,
    amendscan: None,
    ammarkpos: None,
    amrestrpos: None,
    amestimateparallelscan: None,
    aminitparallelscan: None,
    amparallelrescan: None,
    #[cfg(not(feature = "pg17"))]
    amtranslatestrategy: None,
    #[cfg(not(feature = "pg17"))]
    amtranslatecmptype: None,
};

/// What the handler function of an index access method returns.
#[derive(Debug)]
pub struct IndexAmHandle(NonNull<IndexAmRoutine>);

impl IndexAmHandle {
    /// Copies the routine into the current memory context: PostgreSQL 17 and 18 free the one they get.
    pub fn new(routine: &IndexAmRoutine) -> Result<Self, PgError> {
        // SAFETY: a handler runs on the backend thread, and PostgreSQL keeps its context while it uses the routine.
        let context = unsafe { McxtRef::from_raw(ptr::null_mut()) };
        Ok(Self(NonNull::from(context.alloc(*routine)?)))
    }
}

impl IntoDatum for IndexAmHandle {
    #[inline]
    fn into_datum(self) -> Option<u64> {
        Some(self.0.as_ptr().expose_provenance() as u64)
    }
}
