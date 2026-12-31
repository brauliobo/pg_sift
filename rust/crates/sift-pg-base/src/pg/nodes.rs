//! Checked access to borrowed PostgreSQL nodes. A field is named after the C field in snake case.

use core::ffi::c_char;
use core::ptr;

use super::borrow::{PgIntList, PgListRef, PgOidList, PgRef};
use sift_pg_sys::pg::{
    Aggref, BoolExpr, BoolExprType, BoolTestType, BooleanTest, CaseExpr, CaseTestExpr, CaseWhen, CoalesceExpr,
    CoerceViaIO, CoercionForm, Const, Datum, EquivalenceClass, EquivalenceMember, FuncExpr, JoinType, NodeTag,
    NullTest, NullTestType, OpExpr, Param, ParamKind, PlaceHolderVar, PlannerGlobal, PlannerInfo, RelOptInfo,
    RelOptKind, RelabelType, RestrictInfo, RowCompareExpr, SortGroupClause, SpecialJoinInfo, TaggedNode, TargetEntry,
    Var,
};
use sift_pg_sys::{Node, pg_bitmap_words, pg_layout};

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
    #[inline(always)]
    pub fn node_tag(self) -> NodeTag {
        NodeTag(self.tag() as _)
    }

    /// `None` when the node has another tag.
    #[inline(always)]
    pub fn cast<T: TaggedNode>(self) -> Option<PgRef<'a, T>> {
        // SAFETY: the tag identifies a complete T.
        (self.node_tag() == T::TAG).then(|| unsafe { self.retype() })
    }

    tagged_list!(list, NodeList, t_list);
    tagged_list!(int_list, PgIntList, t_intlist);
    tagged_list!(oid_list, PgOidList, t_oidlist);

    /// An operator call and its meaning, which only the tag tells: the three kinds share one struct.
    #[inline]
    pub fn operator(self) -> Option<(OperatorKind, PgRef<'a, OpExpr>)> {
        let kind = match self.node_tag() {
            NodeTag::T_OpExpr => OperatorKind::Call,
            NodeTag::T_DistinctExpr => OperatorKind::Distinct,
            NodeTag::T_NullIfExpr => OperatorKind::NullIf,
            _ => return None,
        };
        // SAFETY: the three tags identify the same struct.
        Some((kind, unsafe { self.retype() }))
    }
}

impl<'a, T: TaggedNode + 'a> PgRef<'a, T> {
    #[inline(always)]
    pub fn node(self) -> PgRef<'a, Node> {
        // SAFETY: a tagged node starts with the header of every node.
        unsafe { self.retype() }
    }
}

impl<'a> NodeList<'a> {
    /// The items that are a `T`.
    pub fn of<T: TaggedNode + 'a>(self) -> impl Iterator<Item = PgRef<'a, T>> {
        self.iter().flatten().filter_map(PgRef::cast)
    }
}

impl<'a> PgRef<'a, PlannerInfo> {
    pub fn rel(self, rti: u32) -> Option<PgRef<'a, RelOptInfo>> {
        // SAFETY: the array has a cell for each range table index below its size.
        unsafe {
            let (cells, size) = ((*self.as_ptr()).simple_rel_array, (*self.as_ptr()).simple_rel_array_size);
            PgRef::from_raw(if (rti as usize) < size as usize { *cells.add(rti as usize) } else { ptr::null() })
        }
    }
}

impl<'a> PgRef<'a, Const> {
    /// `None` for NULL. A value passed by reference is a pointer that stays readable for `'a`.
    #[inline(always)]
    pub fn value(self) -> Option<Datum> {
        (!self.constisnull()).then(|| self.constvalue())
    }
}

macro_rules! node {
    ($ty:ident { $($kind:ident $(($t:ty))? $name:ident $(= $field:ident)?;)* }) => {
        impl<'a> PgRef<'a, $ty> {
            $(field!($kind $(($t))? $name $($field)?);)*
        }
    };
}

macro_rules! field {
    ($kind:ident $(($t:ty))? $name:ident) => {
        field!($kind $(($t))? $name $name);
    };
    (value($t:ty) $name:ident $field:ident) => {
        field!(@read $name $field $t, |value| value);
    };
    (node $name:ident $field:ident) => {
        field!(@read $name $field Option<PgRef<'a, Node>>, |node| PgRef::from_raw(node.cast()));
    };
    (link($t:ty) $name:ident $field:ident) => {
        field!(@read $name $field Option<PgRef<'a, $t>>, |object| PgRef::from_raw(object));
    };
    (list $name:ident $field:ident) => {
        field!(@read $name $field NodeList<'a>, |list| PgListRef::from_raw(list.cast()));
    };
    (oids $name:ident $field:ident) => {
        field!(@read $name $field PgOidList<'a>, |list| PgOidList::from_raw(list.cast()));
    };
    (set $name:ident $field:ident) => {
        field!(@read $name $field PgSetRef<'a>, |set| PgSetRef(pg_bitmap_words(set.cast())));
    };
    (@read $name:ident $field:ident $result:ty, |$raw:ident| $read:expr) => {
        #[inline(always)]
        pub fn $name(self) -> $result {
            // SAFETY: the borrow covers this field and what it points to, declared with this type.
            unsafe {
                let $raw = (*self.as_ptr()).$field;
                $read
            }
        }
    };
}

/// Borrowed `Bitmapset`. NULL is empty.
#[derive(Clone, Copy, Debug)]
pub struct PgSetRef<'a>(&'a [usize]);

impl<'a> PgSetRef<'a> {
    pub fn is_empty(self) -> bool {
        self.0.iter().all(|&word| word == 0)
    }
    pub fn contains(self, member: u32) -> bool {
        self.0.get((member / usize::BITS) as usize).is_some_and(|word| word >> (member % usize::BITS) & 1 != 0)
    }
    pub fn overlaps(self, other: PgSetRef<'_>) -> bool {
        self.0.iter().zip(other.0).any(|(a, b)| a & b != 0)
    }
    pub fn iter(self) -> impl Iterator<Item = u32> + 'a {
        self.0.iter().enumerate().flat_map(|(at, &word)| {
            let mut rest = word;
            core::iter::from_fn(move || {
                let bit = rest.trailing_zeros();
                rest &= rest.checked_sub(1)?;
                Some(at as u32 * usize::BITS + bit)
            })
        })
    }
}

node! { Var {
    value(i32) varno; value(i16) varattno; value(u32) vartype; value(i32) vartypmod; value(u32) varcollid;
    set varnullingrels; value(u32) varlevelsup;
} }
node! { Const {
    value(u32) consttype; value(i32) consttypmod; value(u32) constcollid; value(i32) constlen; value(Datum) constvalue;
    value(bool) constisnull; value(bool) constbyval;
} }
node! { Param { value(ParamKind) paramkind; value(i32) paramid; value(u32) paramtype; value(i32) paramtypmod; value(u32) paramcollid; } }
node! { FuncExpr {
    value(u32) funcid; value(u32) funcresulttype; value(bool) funcretset; value(bool) funcvariadic;
    value(u32) funccollid; value(u32) inputcollid; list args;
} }
node! { OpExpr {
    value(u32) opno; value(u32) opfuncid; value(u32) opresulttype; value(bool) opretset; value(u32) opcollid;
    value(u32) inputcollid; list args;
} }
node! { BoolExpr { value(BoolExprType) boolop; list args; } }
node! { NullTest { node arg; value(NullTestType) nulltesttype; value(bool) argisrow; } }
node! { BooleanTest { node arg; value(BoolTestType) booltesttype; } }
node! { CaseExpr { value(u32) casetype; value(u32) casecollid; node arg; list args; node defresult; } }
node! { CaseWhen { node expr; node result; } }
node! { CaseTestExpr { value(u32) type_id = typeId; value(i32) type_mod = typeMod; value(u32) collation; } }
node! { CoalesceExpr { value(u32) coalescetype; value(u32) coalescecollid; list args; } }
node! { CoerceViaIO { node arg; value(u32) resulttype; value(u32) resultcollid; value(CoercionForm) coerceformat; } }
node! { RelabelType { node arg; value(u32) resulttype; value(i32) resulttypmod; value(u32) resultcollid; } }
node! { RowCompareExpr { oids opnos; } }
node! { Aggref {
    value(u32) aggfnoid; value(u32) aggtype; value(u32) aggcollid; value(u32) inputcollid; list aggdirectargs; list args;
    list aggorder; list aggdistinct; node aggfilter; value(bool) aggstar; value(bool) aggvariadic; value(c_char) aggkind;
    value(u32) agglevelsup;
} }
node! { TargetEntry { node expr; value(u32) ressortgroupref; value(bool) resjunk; } }
node! { SortGroupClause { value(u32) tle_sort_group_ref = tleSortGroupRef; value(u32) eqop; value(u32) sortop; value(bool) nulls_first; } }
node! { PlaceHolderVar { node phexpr; set phrels; set phnullingrels; value(u32) phlevelsup; } }
node! { PlannerGlobal { value(bool) parallel_mode_ok = parallelModeOK; } }
node! { PlannerInfo { link(PlannerGlobal) glob; set all_baserels; list eq_classes; list join_info_list; } }
node! { RelOptInfo {
    value(RelOptKind) reloptkind; value(u32) relid; value(u32) reltablespace; value(u32) pages; value(f64) tuples;
    value(f64) rows; value(bool) consider_parallel; list baserestrictinfo; list joininfo;
} }
node! { RestrictInfo {
    node clause; value(bool) is_pushed_down; value(bool) can_join; value(bool) pseudoconstant; set clause_relids; set required_relids;
    set outer_relids; set left_relids; set right_relids; oids mergeopfamilies;
} }
node! { EquivalenceClass {
    link(EquivalenceClass) ec_merged; value(u32) ec_collation; list ec_members; list ec_sources; set ec_relids;
    value(bool) ec_has_const; value(bool) ec_has_volatile;
} }
node! { EquivalenceMember { node em_expr; value(bool) em_is_child; } }
node! { SpecialJoinInfo { value(JoinType) jointype; set syn_lefthand; set syn_righthand; } }
