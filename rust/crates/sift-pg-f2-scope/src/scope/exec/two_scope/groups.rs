//! The groups of an aggregate for callers that bring finished cells: a value for each key and a state for each call.
use core::{marker::PhantomData, ptr::NonNull};
use std::borrow::Cow;

use crate::shared::CSiftAggSpec;
use sift_abi::acc::Acc;
use sift_abi::agg::{
    SAGG_C_I32, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW,
};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::entry::{sift_agg_group_merge_cells, sift_agg_group_merge_dist};
use sift_pg_agg_exec::abi::vec::{CSiftVec, make_strview};
use sift_pg_agg_exec::common::{agg_class_of_oid, agg_kind_distinct};
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::pg_try_call;

/// A PostgreSQL type without a vector type of its own, with its size and passing as in the catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DatumType {
    pub(super) typid: u32,
    pub(super) len: i16,
    pub(super) byval: bool,
}

/// How the keys of a column are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CellType {
    I32,
    I64,
    F64,
    Bool,
    Text,
    Datum(DatumType),
}

impl CellType {
    /// The storage of a native vector type.
    pub(super) const fn of_vec(vec: u32) -> Option<Self> {
        Some(match vec {
            SVEC_I32 => Self::I32,
            SVEC_I64 => Self::I64,
            SVEC_F64 => Self::F64,
            SVEC_BOOL => Self::Bool,
            SVEC_STRVIEW => Self::Text,
            _ => return None,
        })
    }
}

/// A PostgreSQL value that stays readable for `'a`.
#[derive(Clone, Copy, Debug)]
pub(super) struct TypedDatum<'a> {
    typ: DatumType,
    datum: usize,
    held: PhantomData<&'a [u8]>,
}

impl TypedDatum<'_> {
    /// # Safety
    /// `datum` is a value of `typ`, which is as in the catalog, and what it points to does not change for the lifetime.
    pub(super) const unsafe fn new(typ: DatumType, datum: usize) -> Self {
        Self { typ, datum, held: PhantomData }
    }
    pub(super) const fn typ(&self) -> DatumType {
        self.typ
    }
    pub(super) const fn datum(&self) -> usize {
        self.datum
    }
}

/// The value of a key. `Bits` is an integer, a truth value or the bits of a `float8`.
#[derive(Clone, Debug)]
pub(super) enum CellValue<'a> {
    Null,
    Bits(i64),
    Text(Cow<'a, [u8]>),
    Datum(TypedDatum<'a>),
}

impl CellValue<'_> {
    pub(super) fn by_ref(&self) -> CellValue<'_> {
        match self {
            Self::Null => CellValue::Null,
            Self::Bits(bits) => CellValue::Bits(*bits),
            Self::Text(text) => CellValue::Text(Cow::Borrowed(text)),
            Self::Datum(datum) => CellValue::Datum(*datum),
        }
    }
}

#[repr(C, align(64))]
#[derive(Clone, Copy, Debug)]
struct GroupVectorLine([u64; 8]);

/// The rows of a vector, with the alignment and the readable end that the kernels need.
#[derive(Debug)]
struct CellColumn {
    typ: CellType,
    data: Vec<GroupVectorLine>,
    valid: [u64; SIFT_VEC_WORDS],
}

impl CellColumn {
    fn new(typ: CellType) -> Self {
        let width = if typ == CellType::Text { 16 } else { 8 };
        Self {
            typ,
            data: vec![GroupVectorLine([0; 8]); SIFT_VEC_LEN * width / 64 + 1],
            valid: [u64::MAX; SIFT_VEC_WORDS],
        }
    }
    fn cells<T: Copy>(&mut self, n: usize) -> &mut [T] {
        assert!(n <= SIFT_VEC_LEN && n * size_of::<T>() <= size_of_val(&*self.data), "{n} rows of a vector");
        // SAFETY: the lines hold that many cells, are initialized, and every type stored allows any bits.
        unsafe { opt_slice_mut(self.data.as_mut_ptr().cast(), n) }
    }
    /// Puts `value` in the first `n` rows.
    fn repeat(&mut self, value: &CellValue<'_>, n: usize) -> Result<(), SiftError> {
        self.valid.fill(if matches!(value, CellValue::Null) { 0 } else { u64::MAX });
        match (self.typ, value) {
            (_, CellValue::Null) => {}
            (CellType::I32, CellValue::Bits(v)) => self.cells(n).fill(*v as i32),
            (CellType::I64 | CellType::F64, CellValue::Bits(v)) => self.cells(n).fill(*v),
            (CellType::Bool, CellValue::Bits(v)) => self.cells(n).fill(u8::from(*v != 0)),
            (CellType::Text, CellValue::Text(text)) => self.cells(n).fill(make_strview(text)),
            (CellType::Datum(typ), CellValue::Datum(v)) if v.typ == typ => self.cells(n).fill(v.datum),
            (typ, _) => return Err(SiftError::invariant(format!("a key that is not {typ:?} in a group column"))),
        }
        Ok(())
    }
    fn view(&mut self, n: usize) -> Result<CSiftVec, SiftError> {
        let mut vec = CSiftVec::empty_typed(match self.typ {
            CellType::I32 => SVEC_I32,
            CellType::I64 => SVEC_I64,
            CellType::F64 => SVEC_F64,
            CellType::Bool => SVEC_BOOL,
            CellType::Text => SVEC_STRVIEW,
            CellType::Datum(_) => SVEC_DATUM,
        })
        .parts();
        vec.typbyval = false;
        if let CellType::Datum(typ) = self.typ {
            (vec.typid, vec.typlen, vec.typbyval) = (typ.typid, typ.len, typ.byval);
        }
        (vec.data, vec.valid, vec.len) = (self.data.as_mut_ptr().cast(), self.valid.as_mut_ptr(), n as u16);
        unsafe { CSiftVec::from_parts(vec) }
    }
}

/// The groups of an aggregate, borrowed for `'g`.
#[derive(Debug)]
pub(super) struct CellGroups<'g> {
    group: NonNull<CSiftAggGroup>,
    keys: Vec<CellColumn>,
    members: CellColumn,
    views: Vec<CSiftVec>,
    held: PhantomData<&'g mut CSiftAggGroup>,
}

impl CellGroups<'_> {
    /// # Safety
    /// `group` is an open aggregate that nothing else uses for the lifetime.
    pub(super) unsafe fn new(
        group: *mut CSiftAggGroup,
        keys: impl IntoIterator<Item = CellType>,
    ) -> Result<Self, SiftError> {
        let group = NonNull::new(group).ok_or_else(|| SiftError::invariant("no groups for the cells"))?;
        let keys: Vec<_> = keys.into_iter().map(CellColumn::new).collect();
        let groups =
            Self { group, keys, members: CellColumn::new(CellType::I64), views: Vec::new(), held: PhantomData };
        if groups.spec().keys.len() != groups.keys.len() {
            return Err(SiftError::invariant("the cells have other keys than their groups"));
        }
        Ok(groups)
    }
    fn spec(&self) -> &CSiftAggSpec {
        // SAFETY: an open aggregate has a spec, which does not change.
        unsafe { &*self.group.as_ref().spec }
    }
    fn put_keys(&mut self, keys: &[CellValue<'_>], n: usize) -> Result<Vec<*mut CSiftVec>, SiftError> {
        if keys.len() != self.keys.len() {
            return Err(SiftError::invariant("a cell has other keys than its groups"));
        }
        self.views.clear();
        for (column, key) in self.keys.iter_mut().zip(keys) {
            column.repeat(key, n)?;
            self.views.push(column.view(n)?);
        }
        Ok(self.views.iter_mut().map(core::ptr::from_mut).collect())
    }
    /// Adds a cell with the state of every call.
    pub(super) fn add(&mut self, keys: &[CellValue<'_>], states: &[Acc]) -> Result<(), SiftError> {
        let vecs = self.put_keys(keys, 1)?;
        if self.spec().calls.len() != states.len() {
            return Err(SiftError::invariant("a cell has other states than its groups"));
        }
        // SAFETY: there is a column for each key and a state for each call, and the borrowed texts outlive the call.
        unsafe { pg_try_call(|| sift_agg_group_merge_cells(self.group.as_ptr(), vecs.as_ptr(), states.as_ptr(), 1)) }
    }
    /// Adds the distinct values of call `agg` in a cell.
    pub(super) fn add_members(&mut self, keys: &[CellValue<'_>], agg: usize, members: &[i64]) -> Result<(), SiftError> {
        let call = self.spec().calls.get(agg).filter(|call| agg_kind_distinct(call.kind) && call.nxcols == 0);
        let call = call.ok_or_else(|| SiftError::invariant("a cell has members for a call without distinct values"))?;
        let n = members.len();
        if agg_class_of_oid(call.arg.typid) == SAGG_C_I32 {
            self.members.typ = CellType::I32;
            self.members.cells(n).iter_mut().zip(members).for_each(|(cell, member)| *cell = *member as i32);
        } else {
            self.members.typ = CellType::I64;
            self.members.cells(n).copy_from_slice(members);
        }
        let mut arg = self.members.view(n)?;
        let vecs = self.put_keys(keys, n)?;
        // SAFETY: the columns hold `n` rows each, and the borrowed texts outlive the call.
        unsafe {
            pg_try_call(|| {
                sift_agg_group_merge_dist(self.group.as_ptr(), agg as i32, vecs.as_ptr(), &raw mut arg, n as u16);
            })
        }
    }
}
