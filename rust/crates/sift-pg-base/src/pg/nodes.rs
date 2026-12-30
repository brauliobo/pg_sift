//! Checked access to borrowed PostgreSQL nodes. A field is named after the C field in snake case.

use super::borrow::{PgIntList, PgListRef, PgOidList, PgRef};
use sift_pg_sys::{
    Const, FuncExpr, Node, OpExpr, RowCompareExpr, Var, pg_const_type, pg_func_args, pg_func_id, pg_layout, pg_op_args,
    pg_op_no, pg_rowcmp_opnos,
};

/// PostgreSQL node type identified by one `NodeTag`.
///
/// # Safety
/// A live node whose tag equals `tag()` must be a complete `Self`.
pub unsafe trait PgTagged {
    fn tag() -> i32;
}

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

type NodeList<'a> = PgListRef<'a, Node>;

macro_rules! tagged_list {
    ($name:ident, $list:ident, $tag:ident) => {
        #[inline(always)]
        pub fn $name(self) -> Option<$list<'a>> {
            // SAFETY: the tag gives the kind of the cells, and this borrow keeps them readable.
            (self.tag() == pg_layout().$tag).then(|| unsafe { $list::from_raw(self.as_ptr().cast()) })
        }
    };
}

impl<'a> PgRef<'a, Node> {
    /// `None` when the node has another tag.
    #[inline(always)]
    pub fn cast<T: PgTagged>(self) -> Option<PgRef<'a, T>> {
        // SAFETY: the tag identifies a complete T.
        (self.tag() == T::tag()).then(|| unsafe { self.retype() })
    }

    tagged_list!(list, NodeList, t_list);
    tagged_list!(int_list, PgIntList, t_intlist);
    tagged_list!(oid_list, PgOidList, t_oidlist);

    /// An operator call and its meaning, which only the tag tells: the three kinds share one struct.
    #[inline]
    pub fn operator(self) -> Option<(OperatorKind, PgRef<'a, OpExpr>)> {
        let layout = pg_layout();
        let kind = match self.tag() {
            tag if tag == layout.t_opexpr => OperatorKind::Call,
            tag if tag == layout.t_distinctexpr => OperatorKind::Distinct,
            tag if tag == layout.t_nullifexpr => OperatorKind::NullIf,
            _ => return None,
        };
        // SAFETY: the three tags identify the same struct.
        Some((kind, unsafe { self.retype() }))
    }
}

macro_rules! node {
    ($ty:ident($tag:ident) { $($kind:ident $(($t:ty))? $name:ident = $getter:ident;)* }) => {
        // SAFETY: PostgreSQL gives this tag only to this struct.
        unsafe impl PgTagged for $ty {
            #[inline(always)]
            fn tag() -> i32 {
                pg_layout().$tag
            }
        }

        impl<'a> PgRef<'a, $ty> {
            $(field!($kind $(($t))? $name $getter);)*
        }
    };
}

macro_rules! field {
    (value($t:ty) $name:ident $getter:ident) => {
        field!(@read $name $getter $t, |value| value);
    };
    (list $name:ident $getter:ident) => {
        field!(@read $name $getter NodeList<'a>, |list| PgListRef::from_raw(list));
    };
    (oids $name:ident $getter:ident) => {
        field!(@read $name $getter PgOidList<'a>, |list| PgOidList::from_raw(list));
    };
    (@read $name:ident $getter:ident $result:ty, |$raw:ident| $read:expr) => {
        #[inline(always)]
        pub fn $name(self) -> $result {
            // SAFETY: the borrow covers this field and what it points to, declared with this type.
            unsafe {
                let $raw = $getter(self.as_ptr());
                $read
            }
        }
    };
}

node! { Var(t_var) {} }
node! { Const(t_const) { value(u32) consttype = pg_const_type; } }
node! { FuncExpr(t_funcexpr) { value(u32) funcid = pg_func_id; list args = pg_func_args; } }
node! { OpExpr(t_opexpr) { value(u32) opno = pg_op_no; list args = pg_op_args; } }
node! { RowCompareExpr(t_rowcompareexpr) { oids opnos = pg_rowcmp_opnos; } }
