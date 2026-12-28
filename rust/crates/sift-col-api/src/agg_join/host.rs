//! Shared host callback contract, relation-id sets, and constants for `agg/join` planning.

use std::collections::BTreeSet;

pub const OID_INT4RANGE: u32 = 3904;
pub(crate) const OID_TSRANGE: u32 = 3908;
pub(crate) const OID_TSTZRANGE: u32 = 3910;
pub const OID_DATERANGE: u32 = 3912;
pub(crate) const OID_INT8RANGE: u32 = 3926;

pub(crate) const OID_RANGE_ELEM_CONTAINED_OP: u32 = 3891;
pub(crate) const OID_RANGE_CONTAINS_ELEM_OP: u32 = 3889;

/// PostgreSQL range constructor function OIDs (`fmgroids.h`).
pub const FN_INT4RANGE_3: u32 = 3841;
pub(crate) const FN_TSRANGE_3: u32 = 3934;
pub(crate) const FN_TSTZRANGE_3: u32 = 3938;
pub const FN_DATERANGE_3: u32 = 3942;
pub(crate) const FN_INT8RANGE_3: u32 = 3946;

/// PostgreSQL btree strategy numbers.
pub(crate) const BT_LT: i32 = 1;
pub(crate) const BT_LE: i32 = 2;
pub(crate) const BT_GE: i32 = 4;
pub(crate) const BT_GT: i32 = 5;

/// PostgreSQL `JoinType` discriminants.
pub const PG_JOIN_INNER: i32 = 0;
pub const PG_JOIN_LEFT: i32 = 1;
pub const PG_JOIN_FULL: i32 = 2;
pub const PG_JOIN_RIGHT: i32 = 3;
pub(crate) const PG_JOIN_SEMI: i32 = 4;
pub const PG_JOIN_ANTI: i32 = 5;
pub const PG_JOIN_RIGHT_ANTI: i32 = 7;

/// PostgreSQL `RTEKind` discriminants (matching `parsenodes.h`).
pub(crate) const RTE_KIND_RELATION: u32 = 0;
pub(crate) const RTE_KIND_SUBQUERY: u32 = 1;
pub(crate) const RTE_KIND_FUNCTION: u32 = 3;
pub(crate) const RTE_KIND_VALUES: u32 = 5;
pub(crate) const RTE_KIND_CTE: u32 = 6;

/// PostgreSQL `RelOptKind` discriminants.
pub(crate) const RELOPT_KIND_BASEREL: u32 = 0;
pub(crate) const RELOPT_KIND_JOINREL: u32 = 1;
pub(crate) const RELOPT_KIND_OTHER_MEMBER_REL: u32 = 2;

/// PostgreSQL `SiftAggJoinMode` values (`agg/star/star.h`).
pub const JM_INNER_EQUI: u32 = 1;
pub const JM_LEFT_EQUI: u32 = 2;
pub const JM_SEMI_EQUI: u32 = 3;
pub const JM_ANTI_EQUI: u32 = 4;
pub const JM_RANGE_SMALL: u32 = 5;
pub const JM_RIGHT_EQUI: u32 = 6;
pub const JM_FULL_EQUI: u32 = 7;
pub const JM_RANGE_SEMI: u32 = 8;
pub const JM_RANGE_ANTI: u32 = 9;
pub const JM_RANGE_RIGHT: u32 = 10;
pub(crate) const JM_RIGHT_ANTI: u32 = 11;
pub const JM_RANGE_LEFT: u32 = 12;

/// `SiftAggClass` values (`agg/vclass.h`).
pub const CLS_NONE: u32 = 0;
pub(crate) const CLS_I32: u32 = 1;
pub const CLS_I64: u32 = 2;
pub(crate) const CLS_F64: u32 = 3;
pub(crate) const CLS_BOOL: u32 = 4;
pub(crate) const CLS_TEXT: u32 = 5;

pub(crate) const SRC_DIM: u32 = 1;

/// `SiftAggEmptyReads` values (`agg/ext.h`).
pub(crate) const EMPTY_NONE: u32 = 0;
pub(crate) const EMPTY_FIRST: u32 = 1;
pub(crate) const EMPTY_ALL: u32 = 2;
pub(crate) const EMPTY_UNKNOWN: u32 = 4;

/// `SiftAggElemFn` values (`agg/ext.h`).
pub(crate) const ELEM_UNNEST: u32 = 0;
pub(crate) const ELEM_ELEMS_TEXT: u32 = 3;
pub(crate) const ELEM_OBJECT_KEYS: u32 = 4;
pub(crate) const ELEM_MEMBERS: u32 = 6;
pub(crate) const ELEM_EACH: u32 = 7;
pub(crate) const ELEM_EACH_TEXT: u32 = 8;

/// Role constants (`agg/join/shape.h`).
pub(crate) const ROLE_FACT: i32 = -2;

pub(crate) const MAX_STAR_DIMS: usize = 16;
pub(crate) const MAX_STAR_PAY: usize = 16;
pub(crate) const MAX_XTESTS: usize = 16;
pub(crate) const SERIES_DIM: i32 = MAX_STAR_DIMS as i32 + 1;
pub(crate) const PIPE_MAX_COLS: usize = 64;

/// `SiftJoinType` (`agg/join/ffi.h`).
pub(crate) const GJ_INNER: u32 = 0;
pub(crate) const GJ_LEFT: u32 = 1;
pub(crate) const GJ_SEMI: u32 = 2;
pub(crate) const GJ_ANTI: u32 = 3;

/// `SiftShapeJoinType` (`agg/plan/ffi.h`).
pub(crate) const SSJ_INNER: u32 = 0;
pub(crate) const SSJ_LEFT: u32 = 1;
pub(crate) const SSJ_RIGHT: u32 = 2;
pub(crate) const SSJ_FULL: u32 = 3;
pub(crate) const SSJ_SEMI: u32 = 4;
pub(crate) const SSJ_ANTI: u32 = 5;
pub(crate) const SSJ_OTHER: u32 = 6;

pub(crate) const PTAG_NEST: u32 = 2;
pub(crate) const PTAG_HASH: u32 = 3;
pub(crate) const PTAG_MERGE: u32 = 4;
pub(crate) const PTAG_APPEND: u32 = 5;
pub(crate) const PTAG_MERGE_APPEND: u32 = 6;
pub(crate) const PTAG_MEMOIZE: u32 = 7;
pub(crate) const PTAG_LIMIT: u32 = 8;
pub(crate) const PTAG_LOCK_ROWS: u32 = 9;
pub(crate) const PTAG_MODIFY_TABLE: u32 = 10;
pub(crate) const PTAG_SETOP: u32 = 11;
pub(crate) const PTAG_REC_UNION: u32 = 12;
pub(crate) const PTAG_CUSTOM: u32 = 13;
pub(crate) const PTAG_SUBQUERY: u32 = 14;
pub(crate) const PTAG_SORT: u32 = 15;
pub(crate) const PTAG_AGG: u32 = 16;
pub(crate) const PTAG_UNIQUE: u32 = 17;
pub(crate) const PTAG_PROJ: u32 = 18;
pub(crate) const PTAG_GATHER_MERGE: u32 = 19;
pub(crate) const PTAG_INDEX: u32 = 20;
pub(crate) const PTAG_BITMAP_HEAP: u32 = 21;
pub(crate) const PTAG_BITMAP_AND: u32 = 22;
pub(crate) const PTAG_BITMAP_OR: u32 = 23;
pub(crate) const PTAG_GATHER: u32 = 24;

/// Node tag codes returned by `AggJoinOp::NodeTag as u32`.
pub(crate) const NTAG_NULL: u32 = 0;
pub(crate) const NTAG_VAR: u32 = 1;
pub const NTAG_CONST: u32 = 2;
pub const NTAG_PARAM: u32 = 3;
pub const NTAG_OPEXPR: u32 = 4;
pub(crate) const NTAG_FUNCEXPR: u32 = 5;
pub const NTAG_RELABEL: u32 = 6;
pub(crate) const NTAG_LIST: u32 = 7;
pub(crate) const NTAG_SUBPLAN: u32 = 8;
pub(crate) const NTAG_ALT_SUBPLAN: u32 = 9;
pub(crate) const NTAG_PHV: u32 = 10;
pub(crate) const NTAG_SUBLINK: u32 = 11;
pub(crate) const NTAG_AGGREF: u32 = 12;
pub(crate) const NTAG_WINDOWFUNC: u32 = 13;
pub(crate) const NTAG_NULLTEST: u32 = 14;
pub(crate) const NTAG_NULLIF: u32 = 15;
pub(crate) const NTAG_CASE: u32 = 16;
pub(crate) const NTAG_COALESCE: u32 = 17;
pub(crate) const NTAG_MINMAX: u32 = 18;
pub(crate) const NTAG_ROWCOMPARE: u32 = 19;
pub(crate) const NTAG_JSONEXPR: u32 = 20;
pub(crate) const NTAG_AND: u32 = 21;
pub(crate) const NTAG_OR: u32 = 22;
pub(crate) const NTAG_NOT: u32 = 23;
pub(crate) const NTAG_SCALAR_ARRAY_OP: u32 = 24;
pub(crate) const NTAG_COERCE_IO: u32 = 25;
pub(crate) const NTAG_DISTINCT: u32 = 26;

// ---- Shared generic PG callback opcodes (`sift_agg_join_pg_cb`) ----
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum AggJoinOp {
    BmsChunk = 1,
    BmsBuild = 2,
    ListLen = 3,
    ListNthPtr = 4,
    ListNthOid = 5,
    Equal = 6,
    NodeTag = 7,
    VarInfo = 8,
    OpexprInfo = 9,
    ExprType = 10,
    PullVarnos = 11,
    PlainVar = 12,
    StripRelabel = 13,
    ContainVolatile = 14,
    ContainVar = 15,
    ContainSubplans = 16,
    PathInfo = 17,
    PathChildren = 18,
    PathJoinInfo = 19,
    PathRelids = 20,
    PathWholeInput = 21,
    PathHasCustom = 22,
    RootRel = 23,
    RootInfo = 24,
    RinfoInfo = 25,
    QualRaises = 26,
    ExprRaises = 27,
    RinfosRaise = 28,
    DimQualsRaise = 29,
    ShapeHdr = 30,
    ShapeDim = 31,
    ShapeDimKey = 32,
    ShapeRole = 33,
    ExprRaisesAfter = 34,
    ListMakePtr = 35,
    RelInfo = 36,
    ParamInfo = 37,
    BoolArgs = 38,
    WalkExprChildren = 40,
    SiftClass = 41,
    ImageKeyType = 42,
    TextBytesEqual = 43,
    OpJoinable = 44,
    OwnPaths = 45,
    GuardPaths = 46,
    DimNonEmpty = 47,
    EmptyReads = 49,
    FactProbeQuals = 50,
    DimRaises = 51,
    ComparePathCosts = 53,
    JoinSideWhole = 54,
    BtreeStrategy = 55,
    PgexprPlanOk = 56,
    RelsJoininfo = 57,
}

impl AggJoinOp {
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(Self::BmsChunk),
            2 => Some(Self::BmsBuild),
            3 => Some(Self::ListLen),
            4 => Some(Self::ListNthPtr),
            5 => Some(Self::ListNthOid),
            6 => Some(Self::Equal),
            7 => Some(Self::NodeTag),
            8 => Some(Self::VarInfo),
            9 => Some(Self::OpexprInfo),
            10 => Some(Self::ExprType),
            11 => Some(Self::PullVarnos),
            12 => Some(Self::PlainVar),
            13 => Some(Self::StripRelabel),
            14 => Some(Self::ContainVolatile),
            15 => Some(Self::ContainVar),
            16 => Some(Self::ContainSubplans),
            17 => Some(Self::PathInfo),
            18 => Some(Self::PathChildren),
            19 => Some(Self::PathJoinInfo),
            20 => Some(Self::PathRelids),
            21 => Some(Self::PathWholeInput),
            22 => Some(Self::PathHasCustom),
            23 => Some(Self::RootRel),
            24 => Some(Self::RootInfo),
            25 => Some(Self::RinfoInfo),
            26 => Some(Self::QualRaises),
            27 => Some(Self::ExprRaises),
            28 => Some(Self::RinfosRaise),
            29 => Some(Self::DimQualsRaise),
            30 => Some(Self::ShapeHdr),
            31 => Some(Self::ShapeDim),
            32 => Some(Self::ShapeDimKey),
            33 => Some(Self::ShapeRole),
            34 => Some(Self::ExprRaisesAfter),
            35 => Some(Self::ListMakePtr),
            36 => Some(Self::RelInfo),
            37 => Some(Self::ParamInfo),
            38 => Some(Self::BoolArgs),
            40 => Some(Self::WalkExprChildren),
            41 => Some(Self::SiftClass),
            42 => Some(Self::ImageKeyType),
            43 => Some(Self::TextBytesEqual),
            44 => Some(Self::OpJoinable),
            45 => Some(Self::OwnPaths),
            46 => Some(Self::GuardPaths),
            47 => Some(Self::DimNonEmpty),
            49 => Some(Self::EmptyReads),
            50 => Some(Self::FactProbeQuals),
            51 => Some(Self::DimRaises),
            53 => Some(Self::ComparePathCosts),
            54 => Some(Self::JoinSideWhole),
            55 => Some(Self::BtreeStrategy),
            56 => Some(Self::PgexprPlanOk),
            57 => Some(Self::RelsJoininfo),
            _ => None,
        }
    }
}

/// Mode helper predicates mirroring `src/agg/engine.h`.
#[inline]
pub const fn star_period(mode: u32) -> bool {
    matches!(
        mode,
        JM_RANGE_SMALL | JM_RANGE_SEMI | JM_RANGE_ANTI | JM_RANGE_RIGHT | JM_RANGE_LEFT
    )
}

#[inline]
pub const fn star_filters(mode: u32) -> bool {
    matches!(
        mode,
        JM_SEMI_EQUI | JM_ANTI_EQUI | JM_RANGE_SEMI | JM_RANGE_ANTI
    )
}

#[inline]
pub const fn star_preserves_dim(mode: u32) -> bool {
    matches!(
        mode,
        JM_RIGHT_EQUI | JM_FULL_EQUI | JM_RANGE_RIGHT | JM_RIGHT_ANTI
    )
}

#[inline]
pub const fn star_emptied_by_dim(mode: u32) -> bool {
    matches!(
        mode,
        JM_INNER_EQUI | JM_SEMI_EQUI | JM_RANGE_SMALL | JM_RANGE_SEMI
    )
}

#[inline]
pub const fn star_keeps_fact(mode: u32) -> bool {
    matches!(mode, JM_LEFT_EQUI | JM_FULL_EQUI | JM_RANGE_LEFT)
}

#[inline]
pub const fn star_preserves_only_dim(mode: u32) -> bool {
    star_preserves_dim(mode) && !star_keeps_fact(mode)
}

#[inline]
pub const fn star_chunks(mode: u32, on_pairs: bool) -> bool {
    mode != JM_RANGE_SEMI
        && mode != JM_RANGE_ANTI
        && mode != JM_RANGE_LEFT
        && !(on_pairs && (star_filters(mode) || star_keeps_fact(mode)))
}

#[inline]
pub const fn join_keeps_side(jt: i32, outer: bool) -> bool {
    if outer {
        jt == PG_JOIN_LEFT || jt == PG_JOIN_FULL || jt == PG_JOIN_ANTI
    } else {
        jt == PG_JOIN_RIGHT || jt == PG_JOIN_FULL || jt == PG_JOIN_RIGHT_ANTI
    }
}

/// Pure-Rust relation-id set mirroring PostgreSQL's `Relids` (`Bitmapset`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelSet {
    low: [u64; 4],
    high: BTreeSet<u32>,
}

impl RelSet {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn singleton(id: u32) -> Self {
        let mut s = Self::empty();
        s.insert(id);
        s
    }

    #[inline]
    pub fn insert(&mut self, id: u32) {
        if id < 256 {
            self.low[(id >> 6) as usize] |= 1u64 << (id & 63);
        } else {
            self.high.insert(id);
        }
    }

    #[inline]
    pub fn remove(&mut self, id: u32) {
        if id < 256 {
            self.low[(id >> 6) as usize] &= !(1u64 << (id & 63));
        } else {
            self.high.remove(&id);
        }
    }

    #[inline]
    pub fn contains(&self, id: u32) -> bool {
        if id < 256 {
            ((self.low[(id >> 6) as usize] >> (id & 63)) & 1) != 0
        } else {
            self.high.contains(&id)
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.low == [0; 4] && self.high.is_empty()
    }

    pub fn len(&self) -> usize {
        let mut n = self.high.len();
        for w in self.low {
            n += w.count_ones() as usize;
        }
        n
    }

    pub fn is_singleton(&self) -> bool {
        self.len() == 1
    }

    pub fn singleton_member(&self) -> Option<u32> {
        if !self.is_singleton() {
            return None;
        }
        self.first_member()
    }

    pub(crate) fn first_member(&self) -> Option<u32> {
        for (i, &w) in self.low.iter().enumerate() {
            if w != 0 {
                return Some((i as u32) * 64 + w.trailing_zeros());
            }
        }
        self.high.iter().next().copied()
    }

    pub(crate) fn union_with(&mut self, other: &Self) {
        for i in 0..4 {
            self.low[i] |= other.low[i];
        }
        self.high.extend(other.high.iter().copied());
    }

    pub(crate) fn del_members(&mut self, other: &Self) {
        for i in 0..4 {
            self.low[i] &= !other.low[i];
        }
        for id in &other.high {
            self.high.remove(id);
        }
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let mut out = Self::empty();
        for i in 0..4 {
            out.low[i] = self.low[i] & other.low[i];
        }
        for &id in &self.high {
            if other.high.contains(&id) {
                out.high.insert(id);
            }
        }
        out
    }

    pub fn difference(&self, other: &Self) -> Self {
        let mut out = self.clone();
        out.del_members(other);
        out
    }

    #[inline]
    pub fn from_words(words: &[usize]) -> Self {
        let mut out = Self::empty();
        let n = words.len().min(4);
        let mut i = 0;
        while i < n {
            out.low[i] = words[i] as u64;
            i += 1;
        }
        if words.len() > 4 {
            for (wi, &word) in words[4..].iter().enumerate() {
                let mut w = word as u64;
                let base = ((wi + 4) as u32) * 64;
                while w != 0 {
                    let tz = w.trailing_zeros();
                    out.high.insert(base + tz);
                    w &= w - 1;
                }
            }
        }
        out
    }

    #[inline]
    pub fn overlaps(&self, other: &Self) -> bool {
        if ((self.low[0] & other.low[0])
            | (self.low[1] & other.low[1])
            | (self.low[2] & other.low[2])
            | (self.low[3] & other.low[3]))
            != 0
        {
            return true;
        }
        if self.high.is_empty() || other.high.is_empty() {
            return false;
        }
        self.high.iter().any(|id| other.high.contains(id))
    }

    #[inline]
    pub fn is_subset(&self, other: &Self) -> bool {
        if ((self.low[0] & !other.low[0])
            | (self.low[1] & !other.low[1])
            | (self.low[2] & !other.low[2])
            | (self.low[3] & !other.low[3]))
            != 0
        {
            return false;
        }
        if self.high.is_empty() {
            return true;
        }
        self.high.iter().all(|id| other.high.contains(id))
    }

    pub fn members(&self) -> sift_host::StackVec<u32, 16> {
        let mut out = sift_host::StackVec::with_capacity(self.len());
        for (i, &word) in self.low.iter().enumerate() {
            let mut w = word;
            while w != 0 {
                let tz = w.trailing_zeros();
                out.push((i as u32) * 64 + tz);
                w &= w - 1;
            }
        }
        for &id in &self.high {
            out.push(id);
        }
        out
    }
}

/// Safe host trait implemented by `sift-ffi` (`PgJoinCallbackHost`) and unit-test mocks.
pub trait JoinHost {
    type Error;

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error>;

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error>;

    fn bms_read(&self, bms_ptr: u64) -> Result<RelSet, Self::Error> {
        let mut set = RelSet::empty();
        if bms_ptr == 0 {
            return Ok(set);
        }
        let mut base: i32 = 0;
        loop {
            let r = self.pg(AggJoinOp::BmsChunk as u32, bms_ptr, 0, base)?;
            for (wi, &word) in r[..3].iter().enumerate() {
                let mut w = word;
                while w != 0 {
                    let tz = w.trailing_zeros();
                    set.insert(base as u32 + (wi as u32) * 64 + tz);
                    w &= w - 1;
                }
            }
            if r[3] == 0 {
                break;
            }
            base = r[3] as i32;
        }
        Ok(set)
    }

    fn bms_build(&self, set: &RelSet) -> Result<u64, Self::Error> {
        if set.is_empty() {
            return Ok(0);
        }
        let mut mems = sift_host::StackVec::<i32, 16>::with_capacity(set.len());
        for v in set.members() {
            mems.push(v as i32);
        }
        let r = self.ext(AggJoinOp::BmsBuild as u32, 0, 0, 0, &[], &mems, &mut [])?;
        Ok(r[0])
    }

    fn list_len(&self, list_ptr: u64) -> Result<usize, Self::Error> {
        if list_ptr == 0 {
            return Ok(0);
        }
        Ok(self.pg(AggJoinOp::ListLen as u32, list_ptr, 0, 0)?[0] as usize)
    }

    fn list_ptrs(&self, list_ptr: u64) -> Result<sift_host::StackVec<u64, 16>, Self::Error> {
        let n = self.list_len(list_ptr)?;
        let mut out = sift_host::StackVec::with_capacity(n);
        for i in 0..n {
            out.push(self.pg(AggJoinOp::ListNthPtr as u32, list_ptr, 0, i as i32)?[0]);
        }
        Ok(out)
    }

    fn list_oids(&self, list_ptr: u64) -> Result<Vec<u32>, Self::Error> {
        let n = self.list_len(list_ptr)?;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(self.pg(AggJoinOp::ListNthOid as u32, list_ptr, 0, i as i32)?[0] as u32);
        }
        Ok(out)
    }

    fn list_make_ptrs(&self, ptrs: &[u64]) -> Result<u64, Self::Error> {
        if ptrs.is_empty() {
            return Ok(0);
        }
        Ok(self.ext(AggJoinOp::ListMakePtr as u32, 0, 0, 0, ptrs, &[], &mut [])?[0])
    }

    fn pg_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        if a == b {
            return Ok(true);
        }
        if a == 0 || b == 0 {
            return Ok(false);
        }
        Ok(self.pg(AggJoinOp::Equal as u32, a, b, 0)?[0] != 0)
    }

    fn node_tag(&self, node: u64) -> Result<u32, Self::Error> {
        if node == 0 {
            return Ok(NTAG_NULL);
        }
        Ok(self.pg(AggJoinOp::NodeTag as u32, node, 0, 0)?[0] as u32)
    }

    fn pull_varnos(&self, root: u64, node: u64) -> Result<RelSet, Self::Error> {
        if node == 0 {
            return Ok(RelSet::empty());
        }
        let bms = self.pg(AggJoinOp::PullVarnos as u32, root, node, 0)?[0];
        let set = self.bms_read(bms)?;
        // Note: AggJoinOp::PullVarnos as u32 frees the temporary BMS or allocates in current cx;
        // C callback reads into a fresh BMS that PG's planner_cxt reclaims, or frees on OP_PULL_VARNOS_READ.
        Ok(set)
    }

    fn path_rels(&self, path: u64) -> Result<RelSet, Self::Error> {
        if path == 0 {
            return Ok(RelSet::empty());
        }
        let bms = self.pg(AggJoinOp::PathRelids as u32, path, 0, 0)?[0];
        self.bms_read(bms)
    }

    fn path_whole_input(&self, path: u64) -> Result<u64, Self::Error> {
        if path == 0 {
            return Ok(0);
        }
        Ok(self.pg(AggJoinOp::PathWholeInput as u32, path, 0, 0)?[0])
    }

    fn path_info(&self, path: u64) -> Result<PathInfo, Self::Error> {
        if path == 0 {
            return Ok(PathInfo::default());
        }
        let r = self.pg(AggJoinOp::PathInfo as u32, path, 0, 0)?;
        let packed = r[0];
        Ok(PathInfo {
            tag: (packed & 0xff) as u32,
            is_scan: ((packed >> 8) & 1) != 0,
            has_param_info: ((packed >> 9) & 1) != 0,
            is_upper_rel: ((packed >> 10) & 1) != 0,
            parallel_safe: ((packed >> 11) & 1) != 0,
            parallel_aware: ((packed >> 12) & 1) != 0,
            has_pathkeys: ((packed >> 13) & 1) != 0,
            parent_baserel: ((packed >> 14) & 1) != 0,
            parent_other_member: ((packed >> 15) & 1) != 0,
            subpath_or_list: r[1],
            parent: r[2],
            param_info: r[3],
        })
    }

    fn shape_hdr(&self, sh: u64) -> Result<ShapeHdr, Self::Error> {
        let r = self.pg(AggJoinOp::ShapeHdr as u32, sh, 0, 0)?;
        let flags = r[0];
        let packed_n = r[1];
        let r2 = self.pg(AggJoinOp::ShapeHdr as u32, sh, 1, 0)?;
        Ok(ShapeHdr {
            nd: (packed_n & 0xffff) as usize,
            nmain: ((packed_n >> 16) & 0xffff) as usize,
            fact_relid: ((packed_n >> 32) & 0xffff_ffff) as u32,
            elem_relid: (flags >> 32) as u32,
            semi: (flags & 1) != 0,
            elem_left: ((flags >> 1) & 1) != 0,
            split_semi: ((flags >> 2) & 1) != 0,
            td_split: ((flags >> 3) & 1) != 0,
            td_bad: ((flags >> 4) & 1) != 0,
            has_series: ((flags >> 5) & 1) != 0,
            has_splits: ((flags >> 6) & 1) != 0,
            has_test_dims: ((flags >> 7) & 1) != 0,
            preserved_exists: ((flags >> 8) & 1) != 0,
            fact_ptr: r[2],
            elem_ptr: r[3],
            resid_list: r2[0],
            splits_list: r2[1],
            test_dims_list: r2[2],
            sub_qual: r2[3],
        })
    }

    fn shape_dim(&self, sh: u64, d: usize) -> Result<ShapeDim, Self::Error> {
        let r = self.pg(AggJoinOp::ShapeDim as u32, sh, 0, d as i32)?;
        let r2 = self.pg(AggJoinOp::ShapeDim as u32, sh, 1, d as i32)?;
        let fl = r[0];
        Ok(ShapeDim {
            mode: (fl & 0xff) as u32,
            nkeys: ((fl >> 8) & 0xff) as usize,
            ojrelid: ((fl >> 16) & 0xffff) as u32,
            closing: ((fl >> 32) & 1) != 0,
            lateral: ((fl >> 33) & 1) != 0,
            probed: ((fl >> 34) & 1) != 0,
            ranked: ((fl >> 35) & 1) != 0,
            key_relid: (fl >> 40) as u32,
            rels_bms: r[1],
            under_bms: r[2],
            on_list: r[3],
            rel_ptr: r2[0],
            path_ptr: r2[1],
            range_ri: r2[2],
            bound0_ri: r2[3],
        })
    }

    fn shape_dim_key(&self, sh: u64, d: usize, k: usize) -> Result<ShapeDimKey, Self::Error> {
        let r = self.pg(AggJoinOp::ShapeDimKey as u32, sh, d as u64, k as i32)?;
        let r2 = self.pg(
            AggJoinOp::ShapeDimKey as u32,
            sh,
            (d as u64) | (1u64 << 32),
            k as i32,
        )?;
        Ok(ShapeDimKey {
            probe: r[0],
            key_var: r[1],
            kexpr: r[2],
            kpos: (r[3] & 0xffff_ffff) as i32,
            null_safe: (r[3] >> 32) != 0,
            kopno: r2[0] as u32,
            kcoll: r2[1] as u32,
            bound1_ri: r2[2],
        })
    }
}

/// Scans `pathlist` skipping custom paths, returning `(cheapest_total, cheapest_startup, sorted)`.
pub(crate) fn scan_best_paths<H: JoinHost, F>(
    h: &H,
    pathlist: u64,
    opaque_only: bool,
    mut cmp_startup: F,
) -> Result<(u64, u64, Vec<u64>), H::Error>
where
    F: FnMut(&H, u64, u64) -> Result<i64, H::Error>,
{
    let mut total = 0u64;
    let mut startup = 0u64;
    let mut sorted = Vec::new();
    let custom_mode = u64::from(opaque_only);
    for p in h.list_ptrs(pathlist)? {
        if h.pg(AggJoinOp::PathHasCustom as u32, p, custom_mode, 0)?[0] != 0 {
            continue;
        }
        if total == 0 || (h.pg(AggJoinOp::ComparePathCosts as u32, p, total, 0)?[0] as i64) < 0 {
            total = p;
        }
        if startup == 0 || cmp_startup(h, p, startup)? < 0 {
            startup = p;
        }
        if h.path_info(p)?.has_pathkeys {
            sorted.push(p);
        }
    }
    Ok((total, startup, sorted))
}

/// Picks the cheapest fractional-cost non-custom path from `pathlist` and builds `[total, startup, part, sorted...]`.
pub(crate) fn finish_fractional_paths<H: JoinHost, F>(
    h: &H,
    pathlist: u64,
    opaque_only: bool,
    total: u64,
    startup: u64,
    sorted: Vec<u64>,
    mut cmp_frac: F,
) -> Result<u64, H::Error>
where
    F: FnMut(&H, u64, u64) -> Result<i64, H::Error>,
{
    let custom_mode = u64::from(opaque_only);
    let mut part = 0u64;
    for p in h.list_ptrs(pathlist)? {
        if h.pg(AggJoinOp::PathHasCustom as u32, p, custom_mode, 0)?[0] == 0
            && (part == 0 || cmp_frac(h, p, part)? < 0)
        {
            part = p;
        }
    }
    let mut res = Vec::with_capacity(3 + sorted.len());
    res.push(total);
    res.push(startup);
    res.push(part);
    res.extend(sorted);
    h.list_make_ptrs(&res)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PathInfo {
    pub tag: u32,
    pub is_scan: bool,
    pub has_param_info: bool,
    pub is_upper_rel: bool,
    pub parallel_safe: bool,
    pub parallel_aware: bool,
    pub has_pathkeys: bool,
    pub parent_baserel: bool,
    pub parent_other_member: bool,
    pub subpath_or_list: u64,
    pub parent: u64,
    pub param_info: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ShapeHdr {
    pub nd: usize,
    pub nmain: usize,
    pub fact_relid: u32,
    pub elem_relid: u32,
    pub semi: bool,
    pub elem_left: bool,
    pub split_semi: bool,
    pub td_split: bool,
    pub td_bad: bool,
    pub has_series: bool,
    pub has_splits: bool,
    pub has_test_dims: bool,
    pub preserved_exists: bool,
    pub fact_ptr: u64,
    pub elem_ptr: u64,
    pub resid_list: u64,
    pub splits_list: u64,
    pub test_dims_list: u64,
    pub sub_qual: u64,
}

impl ShapeHdr {
    #[inline]
    pub(crate) const fn eff_nmain(&self) -> usize {
        if self.semi || self.has_test_dims {
            self.nmain
        } else {
            self.nd
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ShapeDim {
    pub mode: u32,
    pub nkeys: usize,
    pub ojrelid: u32,
    pub closing: bool,
    pub lateral: bool,
    pub probed: bool,
    pub ranked: bool,
    pub key_relid: u32,
    pub rels_bms: u64,
    pub under_bms: u64,
    pub on_list: u64,
    pub rel_ptr: u64,
    pub path_ptr: u64,
    pub range_ri: u64,
    pub bound0_ri: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ShapeDimKey {
    pub probe: u64,
    pub key_var: u64,
    pub kexpr: u64,
    pub kpos: i32,
    pub null_safe: bool,
    pub kopno: u32,
    pub kcoll: u32,
    pub bound1_ri: u64,
}
