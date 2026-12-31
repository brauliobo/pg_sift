//! What kind of relation a reference stands for. The kind is checked once, where the relation is opened or comes in
//! from PostgreSQL, and a function that takes a narrow reference does not have to ask its caller for it.

use core::marker::PhantomData;
use core::ops::Deref;
use sift_abi::HostRel;
use sift_host::sift_abi_types::CSiftCatalog;
use sift_pg_sys::pg::RelationData;

use super::externs::sift_catalog;
use super::{PgError, RelFields, SqlState, guard};

/// A reference type for relations of one kind.
///
/// # Safety
/// The type is `repr(transparent)` over [`HostRel`], and `holds` is true only for a relation that keeps what the
/// type promises as long as it stays open.
pub unsafe trait RelKind {
    /// Completes `relation "x"` in the error for a relation of another kind.
    const WRONG: &'static str;

    fn holds(rel: &HostRel) -> Result<bool, PgError>;
}

/// Any relation.
// SAFETY: the type itself, which promises nothing more.
unsafe impl RelKind for HostRel {
    const WRONG: &'static str = "is not open";

    fn holds(_: &HostRel) -> Result<bool, PgError> {
        Ok(true)
    }
}

/// An index of any access method. It has a row of `pg_index`.
#[repr(transparent)]
#[derive(Debug)]
pub struct IndexRel(HostRel);

// SAFETY: transparent, and an open relation does not stop to be an index.
unsafe impl RelKind for IndexRel {
    const WRONG: &'static str = "is not an index";

    fn holds(rel: &HostRel) -> Result<bool, PgError> {
        Ok(rel.indexed_table().is_some())
    }
}

/// A table, a materialized view or a TOAST table: a relation with a table access method.
#[repr(transparent)]
#[derive(Debug)]
pub struct TableRel(HostRel);

// SAFETY: transparent, and PostgreSQL replaces the access method of an open table only by another one.
unsafe impl RelKind for TableRel {
    const WRONG: &'static str = "is not a table";

    fn holds(rel: &HostRel) -> Result<bool, PgError> {
        // SAFETY: a `&HostRel` is an open relation, and the read ends here.
        Ok(unsafe { !(*rel.as_ptr().cast::<RelationData>()).rd_tableam.is_null() })
    }
}

/// One of our access methods. Its relations hold the pages and the options that only we write.
pub trait AccessMethod: 'static {
    /// The narrowest kind that every relation of this method has.
    type Kind: RelKind;
    const WRONG: &'static str;

    fn oid(catalog: &CSiftCatalog) -> u32;
}

/// A relation of our access method `A` that has storage. A partitioned table or index has none and is refused.
///
/// It does not say that the pages are written or valid: an index is open before its build writes them, and a page can
/// be damaged. What is read from a page has to be checked by its reader.
#[repr(transparent)]
pub struct Ours<A: AccessMethod> {
    rel: HostRel,
    method: PhantomData<A>,
}

// SAFETY: transparent, and PostgreSQL does not change the access method of a relation that is in use.
unsafe impl<A: AccessMethod> RelKind for Ours<A> {
    const WRONG: &'static str = A::WRONG;

    fn holds(rel: &HostRel) -> Result<bool, PgError> {
        let method = A::oid(&catalog()?);
        // SAFETY: a `&HostRel` is an open relation, which has its row of pg_class, and the read ends here.
        let own = unsafe { (*(*rel.as_ptr().cast::<RelationData>()).rd_rel).relam };
        Ok(method != 0 && own == method && rel.kind() != b'I' && A::Kind::holds(rel)?)
    }
}

impl<A: AccessMethod> core::fmt::Debug for Ours<A> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(core::any::type_name::<Self>())
    }
}

macro_rules! access_methods {
    ($($(#[$doc:meta])* $name:ident, $alias:ident: $kind:ty, $oid:ident, $wrong:literal;)*) => {$(
        $(#[$doc])*
        #[derive(Debug)]
        pub enum $name {}

        impl AccessMethod for $name {
            type Kind = $kind;
            const WRONG: &'static str = $wrong;

            fn oid(catalog: &CSiftCatalog) -> u32 {
                catalog.$oid
            }
        }

        $(#[$doc])*
        pub type $alias = Ours<$name>;
    )*};
}

access_methods! {
    /// `USING sift`.
    Text, TextIndex: IndexRel, am, "is not a sift index";
    /// `USING sift_col`.
    Column, ColumnIndex: IndexRel, col_am, "is not a sift_col index";
    /// `USING sift_proj`.
    Projection, ProjectionIndex: IndexRel, proj_am, "is not a sift_proj index";
    /// `USING sift_preagg`.
    Preagg, PreaggIndex: IndexRel, preagg_am, "is not a sift_preagg index";
    /// `USING sift_scope`.
    Scope, ScopeIndex: IndexRel, scope_am, "is not a sift_scope index";
    /// `USING sift_table`.
    Table, SiftTable: TableRel, tbl_am, "is not a sift_table table";
}

macro_rules! widens {
    ($([$($param:tt)*] $from:ty => $to:ty;)*) => {$(
        impl<$($param)*> Deref for $from {
            type Target = $to;

            #[inline]
            fn deref(&self) -> &$to {
                // SAFETY: both are transparent over `HostRel`, and the kind of the target was checked with this one.
                unsafe { &*core::ptr::from_ref(self).cast() }
            }
        }
    )*};
}

widens! {
    [] IndexRel => HostRel;
    [] TableRel => HostRel;
    [A: AccessMethod] Ours<A> => A::Kind;
}

/// `rel` as a relation of the kind `R`, or the error 42809 that names it.
pub(super) fn narrow<R: RelKind>(rel: &HostRel) -> Result<&R, PgError> {
    if R::holds(rel)? {
        // SAFETY: `R` is transparent over `HostRel`, and the relation is what `R` promises.
        return Ok(unsafe { &*core::ptr::from_ref(rel).cast() });
    }
    Err(PgError::new(SqlState::new(b"42809"), format!("relation \"{}\" {}", rel.name(), R::WRONG)))
}

fn catalog() -> Result<CSiftCatalog, PgError> {
    // SAFETY: the catalog of the backend is never null, and it is copied. The guard catches an error of its first read.
    guard(|| unsafe { *sift_catalog() })
}
