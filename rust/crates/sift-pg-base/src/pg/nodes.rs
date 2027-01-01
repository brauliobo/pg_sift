//! Safe access to every node of the bindings: a checked cast by tag, and one method for each field, named after the C field in snake case.
//! What a field holds comes from the server headers (`scripts/build/pg-bindings.py`), so each PostgreSQL major has its own.
use super::borrow::{PgArray, PgIntList, PgListRef, PgOidList, PgRef, PgSet};
use super::{PgError, guard};
use core::ffi::CStr;
use core::mem::offset_of;
use sift_pg_sys::pg::{self, Node, NodeTag, OpExpr};

/// A struct that PostgreSQL tags, or the common beginning of several, such as `Path`.
///
/// # Safety
/// A live node with a tag that `holds` accepts must begin with a complete `Self`.
pub unsafe trait PgNodeType {
    fn holds(tag: NodeTag) -> bool;
}

// SAFETY: every node begins with a `Node`.
unsafe impl PgNodeType for Node {
    #[inline(always)]
    fn holds(_: NodeTag) -> bool {
        true
    }
}

macro_rules! tags {
    ($($node:ident: $first:literal $(| $more:literal)*;)*) => { $(
        // SAFETY: the headers give these tags to this struct and to those that begin with it.
        unsafe impl PgNodeType for pg::$node {
            #[inline(always)]
            fn holds(tag: NodeTag) -> bool {
                matches!(tag.0, $first $(| $more)*)
            }
        }
    )* };
}
sift_pg_sys::node_tags!(tags);

/// Kinds of [`PgRef::operator`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperatorKind {
    /// `OpExpr`: the result of the operator.
    Call,
    /// `DistinctExpr`: `IS DISTINCT FROM`, the negated result of an equality operator.
    Distinct,
    /// `NullIfExpr`: the first argument, or NULL when the operator returns true.
    NullIf,
}

impl<'a, T: PgNodeType> PgRef<'a, T> {
    #[inline(always)]
    pub fn tag(self) -> NodeTag {
        // SAFETY: a live node begins with its tag.
        unsafe { (*self.as_ptr().cast::<Node>()).type_ }
    }

    #[inline(always)]
    pub fn node(self) -> PgRef<'a, Node> {
        // SAFETY: every node begins with a `Node`.
        unsafe { self.retype() }
    }

    /// `None` when the node is of another type.
    #[inline(always)]
    pub fn cast<U: PgNodeType>(self) -> Option<PgRef<'a, U>> {
        // SAFETY: the tag says that the node begins with a complete `U`.
        U::holds(self.tag()).then(|| unsafe { self.retype() })
    }

    /// An operator call and its meaning, which only the tag tells: the three kinds share one struct.
    #[inline]
    pub fn operator(self) -> Option<(OperatorKind, PgRef<'a, OpExpr>)> {
        let kind = match self.tag() {
            NodeTag::T_OpExpr => OperatorKind::Call,
            NodeTag::T_DistinctExpr => OperatorKind::Distinct,
            NodeTag::T_NullIfExpr => OperatorKind::NullIf,
            _ => return None,
        };
        // SAFETY: the three tags identify the same struct.
        Some((kind, unsafe { self.retype() }))
    }
}

macro_rules! fields {
    ($($node:ident { $($kind:ident $(($($of:tt)*))? $name:ident = $field:ident;)* })*) => { $(
        impl<'a> PgRef<'a, pg::$node> { $(field! { $kind ($($($of)*)?) $name $field $node })* }
    )* };
}
macro_rules! field {
    (value ($ty:ty) $name:ident $field:ident $node:ident) => {
        field! { @read $name $field $ty, |value| value }
    };
    (node (Expr) $name:ident $field:ident $node:ident) => {
        field! { @read $name $field Option<PgRef<'a, Node>>, |node| PgRef::from_raw(node.cast()) }
    };
    (node ($ty:ident) $name:ident $field:ident $node:ident) => {
        field! { @read $name $field Option<PgRef<'a, pg::$ty>>, |node| PgRef::from_raw(node) }
    };
    (list () $name:ident $field:ident $node:ident) => {
        field! { @read $name $field PgListRef<'a, Node>, |list| PgListRef::from_raw(list) }
    };
    (ints () $name:ident $field:ident $node:ident) => {
        field! { @read $name $field PgIntList<'a>, |list| PgIntList::from_raw(list) }
    };
    (oids () $name:ident $field:ident $node:ident) => {
        field! { @read $name $field PgOidList<'a>, |list| PgOidList::from_raw(list) }
    };
    (cells () $name:ident $field:ident $node:ident) => {
        field! { @read $name $field Option<PgRef<'a, Node>>, |list| PgRef::from_raw(list.cast()) }
    };
    (set () $name:ident $field:ident $node:ident) => {
        field! { @read $name $field PgSet<'a>, |set| PgSet::from_raw(set) }
    };
    (text () $name:ident $field:ident $node:ident) => {
        field! { @read $name $field Option<&'a CStr>, |text| (!text.is_null()).then(|| CStr::from_ptr(text)) }
    };
    (base ($ty:ident) $name:ident $field:ident $node:ident) => {
        #[inline(always)]
        pub fn $name(self) -> PgRef<'a, pg::$ty> {
            // SAFETY: the field is inside this live node.
            unsafe { self.inside(offset_of!(pg::$node, $field)) }
        }
    };
    (@read $name:ident $field:ident $result:ty, |$raw:ident| $read:expr) => {
        #[inline(always)]
        pub fn $name(self) -> $result {
            // SAFETY: the node is live, and so is what its fields point to, declared with this type.
            unsafe {
                let $raw = (*self.as_ptr()).$field;
                $read
            }
        }
    };
}
sift_pg_sys::node_fields!(fields);

impl<'a> PgListRef<'a, Node> {
    /// The items that are a `T`.
    pub fn of<T: PgNodeType + 'a>(self) -> impl Iterator<Item = PgRef<'a, T>> {
        self.iter().flatten().filter_map(PgRef::cast)
    }

    /// Original cell positions, including slots occupied by NULL or other node types.
    pub fn indexed<T: PgNodeType + 'a>(self) -> impl Iterator<Item = (usize, PgRef<'a, T>)> {
        self.iter().enumerate().filter_map(|(slot, item)| Some((slot, item?.cast()?)))
    }

    /// The list as a node; `None` when it is NIL.
    pub fn node(self) -> Option<PgRef<'a, Node>> {
        // SAFETY: a list that is not NIL begins with a `Node`.
        unsafe { PgRef::from_raw(self.as_ptr().cast()) }
    }
}

impl PgRef<'_, Node> {
    /// The type that an expression gives. A node that is no expression is an error.
    pub fn expr_type(self) -> Result<pg::Oid, PgError> {
        // SAFETY: the node is live.
        guard(|| unsafe { pg::exprType(self.as_ptr()) })
    }
}

impl<'a> PgRef<'a, pg::Const> {
    /// `None` for NULL. A value passed by reference is a pointer that stays readable for `'a`.
    #[inline(always)]
    pub fn value(self) -> Option<pg::Datum> {
        (!self.constisnull()).then(|| self.constvalue())
    }
}

macro_rules! planner_arrays {
    ($($owner:ident { $($(#[$doc:meta])* $name:ident: $item:ident = $field:ident[$len:ident];)* })*) => {$(
        impl<'a> PgRef<'a, pg::$owner> { $(
            $(#[$doc])*
            #[inline]
            pub fn $name(self, index: u32) -> Option<PgRef<'a, pg::$item>> {
                // SAFETY: the array is NULL or has that many pointers, each NULL or a live node.
                unsafe {
                    PgArray::from_raw(self.$field(), self.$len()).get(index as usize).and_then(|n| PgRef::from_raw(n))
                }
            }
        )* }
    )*};
}
// Arrays of the planner, with the length that PostgreSQL keeps in another field.
planner_arrays! {
    PlannerInfo {
        /// The base relation of a range table index; `None` for index 0, past the end and for an entry without one.
        rel: RelOptInfo = simple_rel_array[simple_rel_array_size];
        /// How the child at a range table index maps to its parent; `None` for a relation that is no child.
        append_info: AppendRelInfo = append_rel_array[simple_rel_array_size];
    }
    RelOptInfo {
        /// The partition at an index of a partitioned relation; `None` for one that the planner pruned.
        partition: RelOptInfo = part_rels[nparts];
    }
}

impl<'a> PgRef<'a, pg::PlannerInfo> {
    /// `planner_rt_fetch`; `None` for index 0 and past the end.
    #[inline]
    pub fn rte(self, rti: u32) -> Option<PgRef<'a, pg::RangeTblEntry>> {
        let array = self.simple_rte_array();
        if array.is_null() {
            return self.parse()?.rtable().get(rti.checked_sub(1)? as usize)?.cast();
        }
        // SAFETY: the array has simple_rel_array_size pointers to live entries.
        unsafe {
            PgArray::from_raw(array, self.simple_rel_array_size())
                .get(rti as usize)
                .and_then(|rte| PgRef::from_raw(rte))
        }
    }
}

macro_rules! index_columns {
    ($($(#[$doc:meta])* $name:ident: $ty:ty = $field:ident[$len:ident];)*) => {
        impl<'a> PgRef<'a, pg::IndexOptInfo> { $(
            $(#[$doc])*
            #[inline]
            pub fn $name(self) -> PgArray<'a, $ty> {
                // SAFETY: the planner fills one element for each of these columns.
                unsafe { PgArray::from_raw(self.$field(), self.$len()) }
            }
        )* }
    };
}
index_columns! {
    /// Attribute numbers; 0 is an expression.
    key_columns: i32 = indexkeys[ncolumns];
    key_collations: pg::Oid = indexcollations[nkeycolumns];
    key_opfamilies: pg::Oid = opfamily[nkeycolumns];
    key_input_types: pg::Oid = opcintype[nkeycolumns];
}

#[cfg(feature = "pg17")]
impl PgRef<'_, pg::IndexOptInfo> {
    pub fn nullsnotdistinct(self) -> bool {
        false
    }
}

impl<'a> PgRef<'a, pg::SetOpPath> {
    pub fn inputs(self) -> [Option<PgRef<'a, pg::Path>>; 2] {
        #[cfg(feature = "pg17")]
        {
            [self.subpath(), None]
        }
        #[cfg(not(feature = "pg17"))]
        {
            [self.leftpath(), self.rightpath()]
        }
    }
}
impl PgRef<'_, pg::UniquePath> {
    pub fn uses_sort(self) -> bool {
        #[cfg(not(feature = "pg19"))]
        {
            self.umethod().0 == 1
        }
        #[cfg(feature = "pg19")]
        {
            false
        }
    }
}
impl<'a> PgRef<'a, pg::Path> {
    pub fn whole_input(self) -> Option<Self> {
        macro_rules! inputs {
            ($($kind:ident),*) => {
                $(if let Some(path) = self.cast::<pg::$kind>() { return path.subpath(); })*
            }
        }
        #[cfg(not(feature = "pg19"))]
        inputs!(UpperUniquePath);
        inputs!(
            AggPath,
            GroupPath,
            GroupingSetsPath,
            WindowAggPath,
            SortPath,
            ProjectionPath,
            ProjectSetPath,
            MaterialPath,
            UniquePath,
            GatherPath,
            GatherMergePath
        );
        self.cast::<pg::IncrementalSortPath>()?.spath().subpath()
    }
}
