//! The inner and the outer query of a two-level aggregate, checked once and then read by safe functions.
use super::groups::{CellGroups, CellType, CellValue, TypedDatum};
use super::spine::{KeyType, Spine, datum_type};
use crate::abi::consts::SAGG_SRC_ATTR;
use crate::f2::scope::exec::run::abi::to_f2b_span;
use crate::f2::scope::exec::run::core::int_key_of;
use crate::f2::scope::exec::run::pg::{
    constant_fields, init_and_eval_expr, list_len, list_nth, two_base_type_ex, with_array,
};
use crate::f2::scope::unnest::run::abi::{CScanKeyData, CUnLeaves, UN_QUALS_EXACT};
use crate::f2::scope::unnest::where_eval::{parse_quals_ctx, sift_f2_unnest_nn_elem};
use crate::host::{agg_class_of_oid, sift_agg_preagg_fn_map, sift_agg_preagg_fn_ok, vqual_compile_inner};
use crate::scope::leaf::call_host_init;
use crate::scope::store::open::{OpenRequest, OpenScope, ScopeLayout, ScopeRead, ScopeSource};
use crate::shared::{
    CSiftAggCall, CSiftAggCol, CSiftAggExt, CSiftAggScopeRoute, CSiftAggSpec, CSiftAggXDim, CSiftColSchema,
    CSiftF2GranOffer, CSiftStarDim, CSiftTwoExtPlan, CSiftTwoKeyPlan, SiftColPred,
};
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID};
use sift_abi::{HostRel, HostSnap, PgList, PgNode, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::DaySpan;
use sift_host::SiftError;
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
use sift_pg_agg_exec::two::hash::CTwoHash;
use sift_pg_agg_plan::plan::abi::unnest::SIFT_TWO_EXT_MAGIC;
use sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_dim_try;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::{McxtOps, McxtRef, OpenRel};
use sift_pg_base::sys::pg::PlanState;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SiftColValue;
use sift_pg_f2_storage::storage::leaf;

/// Why the summary does not answer a statement.
#[derive(Debug)]
pub(super) enum Refusal {
    Unserved,
    Failed(SiftError),
}

impl From<SiftError> for Refusal {
    fn from(error: SiftError) -> Self {
        Self::Failed(error)
    }
}

pub(super) const fn needs(met: bool) -> Result<(), Refusal> {
    if met { Ok(()) } else { Err(Refusal::Unserved) }
}

pub(super) fn served(result: Result<(), Refusal>) -> Result<bool, SiftError> {
    match result {
        Ok(()) => Ok(true),
        Err(Refusal::Unserved) => Ok(false),
        Err(Refusal::Failed(error)) => Err(error),
    }
}

/// The scope keys that an expression asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AskedKeys {
    NotInteger,
    None,
    One(i64),
    Many,
}

impl AskedKeys {
    /// # Safety
    /// `value` is a readable value of `typid`.
    unsafe fn of(typid: u32, value: Option<usize>) -> Result<Self, SiftError> {
        let elem = two_base_type_ex(typid, 1)?;
        if ![INT2OID, INT4OID, INT8OID].contains(if elem == 0 { &typid } else { &elem }) {
            return Ok(Self::NotInteger);
        }
        let Some(value) = value else { return Ok(Self::None) };
        if elem == 0 {
            return Ok(Self::One(int_key_of(typid, value)));
        }
        unsafe {
            with_array(value, |_, array| {
                let mut keys = array.flatten().map(|v| int_key_of(elem, v));
                Ok(match keys.next() {
                    None => Self::None,
                    Some(first) if keys.all(|key| key == first) => Self::One(first),
                    Some(_) => Self::Many,
                })
            })
        }
    }
}

/// The inner query: groups of rows with the elements of one array, reached by the key of a scope.
#[derive(Clone, Copy)]
pub(super) struct Inner<'p> {
    pub(super) spec: &'p CSiftAggSpec,
    pub(super) ext: &'p CSiftAggExt,
    pub(super) route: &'p CSiftAggScopeRoute,
    key_expr: &'p PgNode,
    condition: Option<&'p PgNode>,
}

impl<'p> Inner<'p> {
    /// The query when a summary can answer its form.
    ///
    /// # Safety
    /// `s` is a planned aggregate that nothing changes for `'p`.
    pub(super) unsafe fn new(s: &'p CSiftAggSpec) -> Option<Self> {
        let route = unsafe { s.route.cast::<CSiftAggScopeRoute>().as_ref() }?;
        let x = unsafe { s.ext.as_ref() }?;
        let key_expr = unsafe { route.keys.cast::<PgNode>().as_ref() }?;
        let plain = x.unnest
            && s.par_strategy == 0
            && !s.rows
            && s.topk == 0
            && !s.tid_range
            && !s.affine
            && !s.constant_groups
            && s.lock_k == 0
            && s.sets.count() == 0
            && s.funcs.count() == 0
            && s.nbins <= 1
            && s.nderive == 0
            && s.genref.is_null()
            && s.text_queries.is_null()
            && s.jsonqual.is_null()
            && s.indexqual.is_null()
            && s.marker.is_null()
            && x.nstreams == 0
            && !x.quals_first
            && x.ntests == 0
            && x.nrcol == 0
            && x.jexpr.is_null()
            && x.kexpr.is_null()
            && x.resid.is_null()
            && x.late_probe.is_null()
            && x.elem.group_leaf >= 0
            && x.late_where.is_null()
            && x.test_quals.is_null()
            && x.first_quals.is_null()
            && x.series.lo == 0
            && !x.late_joined
            && !x.elem.left
            && !x.elem.semi
            && sift_agg_preagg_fn_ok(x.elem.r#fn)
            && !sift_agg_preagg_fn_map(x.elem.r#fn);
        if !plain {
            return None;
        }
        let conditions = x.elem_where.cast_const().cast();
        let condition = if unsafe { list_len(conditions) } == 1 {
            unsafe { list_nth(conditions, 0).cast::<PgNode>().as_ref() }
        } else {
            None
        };
        Some(Self { spec: s, ext: x, route, key_expr, condition })
    }
    pub(super) fn keys(&self) -> &'p [CSiftAggCol] {
        &self.spec.keys
    }
    pub(super) fn dims(&self) -> &'p [CSiftAggXDim] {
        &self.ext.dim[..self.ext.ndims.max(0) as usize]
    }
    /// The leaf of column `column` of the elements.
    pub(super) fn elem_leaf(&self, column: i32) -> Option<i32> {
        let elem = &self.ext.elem;
        (0..elem.ncols).contains(&column).then(|| elem.col_leaf[column as usize]).filter(|leaf| *leaf >= 0)
    }
    /// The elements' column that has to be present, the only condition on them, and its leaf.
    pub(super) fn value_column(&self) -> Option<(i32, i32)> {
        let condition = self.condition?;
        let column = (0..self.ext.elem.ncols).find(|column| unsafe { sift_f2_unnest_nn_elem(condition, *column) })?;
        self.elem_leaf(column).map(|leaf| (column, leaf))
    }
    /// The scope keys when the plan already has them.
    pub(super) fn planned_keys(&self) -> Result<Option<AskedKeys>, SiftError> {
        // SAFETY: the expression and its value belong to the plan.
        unsafe {
            let (is_const, typid, value, null) = constant_fields(ptr::from_ref(self.key_expr).cast_mut().cast());
            is_const.then(|| AskedKeys::of(typid, (!null).then_some(value))).transpose()
        }
    }
}

/// The conditions of the inner query on the columns of the index.
pub(super) struct Quals<'p> {
    pub(super) tests: Vec<ColumnTest<'p>>,
    /// The dates that a column has to be in.
    pub(super) days: Option<(i32, Vec<DaySpan>)>,
}

/// A comparison of a column with constants.
#[derive(Clone, Copy)]
pub(super) struct ColumnTest<'p> {
    leaf: i32,
    op: u32,
    collation: u32,
    values: &'p [SiftColValue],
    is_text: bool,
}

impl<'p> ColumnTest<'p> {
    pub(super) const fn leaf(&self) -> i32 {
        self.leaf
    }
    pub(super) const fn op(&self) -> u32 {
        self.op
    }
    pub(super) const fn collation(&self) -> u32 {
        self.collation
    }
    pub(super) const fn is_text(&self) -> bool {
        self.is_text
    }
    pub(super) fn ints(&self) -> impl Iterator<Item = i64> {
        // SAFETY: every field of the value fills its eight bytes.
        self.values.iter().map(|value| unsafe { value.v.i })
    }
    pub(super) fn texts(&self) -> impl Iterator<Item = &'p [u8]> {
        let values = if self.is_text { self.values } else { &[] };
        // SAFETY: the values of a text column are texts of `len` bytes.
        values.iter().map(|value| unsafe { opt_slice(value.v.s.cast(), value.len as usize) })
    }
}

/// A two-level aggregate over a scope: its plans and the state of its execution.
pub(super) struct Query<'p> {
    pub(super) inner: Inner<'p>,
    pub(super) outer: &'p CSiftAggSpec,
    pub(super) ext: &'p CSiftTwoExtPlan,
    groups: NonNull<CSiftAggGroup>,
    state: *mut PlanState,
    heap: *mut HostRel,
    index: &'p HostRel,
    scan_keys: &'p [CScanKeyData],
    snap: &'p HostSnap,
    star: *const c_void,
    spine: Option<NonNull<CTwoHash>>,
    arm: *mut u8,
}

impl<'p> Query<'p> {
    /// # Safety
    /// The arguments are those of one execution of a two-level aggregate, which nothing else uses for `'p`; a null
    /// one is an object that this execution does not have.
    pub(super) unsafe fn new(
        outer: *const CSiftAggSpec,
        groups: *mut CSiftAggGroup,
        ext: *const CSiftTwoExtPlan,
        inner: *const CSiftAggSpec,
        state: *mut PlanState,
        (heap, index): (*mut HostRel, *mut HostRel),
        (keys, nkeys): (*const CScanKeyData, c_int),
        snap: *mut HostSnap,
        star: *const c_void,
        (spine, arm): (*mut CTwoHash, *mut u8),
    ) -> Option<Self> {
        // SAFETY: the caller's promise.
        unsafe {
            let ext = ext.as_ref().filter(|ext| ext.magic == SIFT_TWO_EXT_MAGIC && ext.base.inner_elem_dims == 0)?;
            let groups = NonNull::new(groups).filter(|_| crate::host::sift_agg_group_takes_cells(groups.cast()))?;
            let (inner, outer) = (Inner::new(inner.as_ref()?)?, outer.as_ref()?);
            let (scan_keys, spine) = (opt_slice(keys, nkeys.max(0) as usize), NonNull::new(spine));
            let index = index.as_ref()?;
            let snap = snap.as_ref()?;
            Some(Self { inner, outer, ext, groups, state, heap, index, scan_keys, snap, star, spine, arm })
        }
    }
    pub(super) const fn has_spine(&self) -> bool {
        self.spine.is_some()
    }
    pub(super) fn keys(&self) -> &'p [CSiftAggCol] {
        &self.outer.keys
    }
    /// The columns of the inner row that the join reads.
    pub(super) fn join_keys(&self) -> &'p [CSiftTwoKeyPlan] {
        &self.ext.spine_keys[..self.ext.n_spine_keys.max(0) as usize]
    }
    /// The scope that `summaries` stores, when it can answer for the snapshot of this execution.
    pub(super) fn scope<'r>(&'r self, summaries: Option<&'r HostRel>) -> Result<ScopeSource<'r>, Refusal> {
        let source = ScopeSource::of(self.index, summaries, self.inner.route.ord)?;
        needs(source.is_ready(self.snap)?)?;
        Ok(source)
    }
    pub(super) fn calls(&self) -> &'p [CSiftAggCall] {
        &self.outer.calls
    }
    /// The rows of dimension `d` of the inner query; `None` when they are not in memory.
    pub(super) fn dim(&self, d: usize) -> Option<&'p CSiftStarDim> {
        // SAFETY: the dimensions of an execution stay as they are for `'p`.
        unsafe { sift_agg_star_dim_try(self.star.cast(), d as c_int).as_ref() }
    }
    pub(super) fn asked_keys(&self) -> Result<AskedKeys, SiftError> {
        // SAFETY: the expression belongs to the plan of `state`.
        unsafe {
            let (value, null, typid) = init_and_eval_expr(self.state.as_mut(), self.inner.key_expr, None)?;
            AskedKeys::of(typid, (!null).then_some(value))
        }
    }
    /// The type of column `attno` of the rows that ask the outer side; zero without such rows.
    pub(super) fn asked_type(&self, attno: i32) -> Result<u32, SiftError> {
        if self.arm.is_null() || attno < 1 {
            return Ok(0);
        }
        let attr = leaf::primitives::TupleDescAttr::new(9, attno, self.arm.cast());
        // SAFETY: the description of the rows of this execution.
        call_host_init(attr, |r, err| unsafe { r.call(err) }).map(|attr| attr.oid0)
    }
    /// Constant `i` as a key of `typ`, or in the type it has when none is given, readable while `cx` lives.
    pub(super) fn constant<'c>(&self, i: i32, typ: Option<KeyType>, cx: McxtRef<'c>) -> Result<CellValue<'c>, SiftError>
    where
        'p: 'c,
    {
        // SAFETY: the constants of a plan are nodes that hold a value of their type.
        cx.switch(|| unsafe {
            let (_, typid, value, null) = constant_fields(self.ext.consts[i as usize].cast_mut().cast());
            match typ {
                _ if null => Ok(CellValue::Null),
                Some(typ) => typ.value(value),
                None => Ok(CellValue::Datum(TypedDatum::new(datum_type(typid)?, value))),
            }
        })
    }
    /// The outer rows, with the outer inputs of `keys` and their types as keys.
    pub(super) fn spine<'c>(&self, keys: &[(i32, u32)], cx: McxtRef<'c>) -> Result<Option<Spine<'c>>, SiftError>
    where
        'p: 'c,
    {
        // SAFETY: the hash and the inputs are of this execution, and `emit` is the only reader of the hash.
        let input = |(i, typid): &(i32, u32)| (unsafe { list_nth(self.ext.outer_inputs, *i) }.cast::<PgNode>(), *typid);
        self.spine.map(|hash| unsafe { Spine::new(hash, self.arm, keys.iter().map(input), cx) }).transpose()
    }
    /// The groups of the outer aggregate, for keys stored as `cells`.
    pub(super) fn groups(&self, cells: Vec<CellType>) -> Result<CellGroups<'p>, SiftError> {
        // SAFETY: the group belongs to this execution, which fills it only through what is returned.
        unsafe { CellGroups::new(self.groups.as_ptr(), cells) }
    }
    /// The text that filter `i` of the outer calls compares with; `None` when it is another condition.
    pub(super) fn filter_text(&self, i: c_int) -> Result<Option<Vec<u8>>, SiftError> {
        let spec = ptr::from_ref(self.inner.spec).cast_mut();
        // SAFETY: the clause is a node of the plan, and `bound` has the size that a bound clause asks for.
        unsafe {
            let filters =
                leaf::preaggregate::AggSpecNvec::new(9, ptr::null_mut(), ptr::null_mut(), spec.cast()).query();
            let mut bound = vec![0u64; (filters.value0 as usize).div_ceil(size_of::<u64>())];
            let bound = bound.as_mut_ptr().cast::<c_void>();
            let clause = list_nth(filters.arg1.cast_const(), i - 1);
            let bind = leaf::preaggregate::AggClauseBind::new(clause.cast(), spec.cast(), bound.cast());
            if !call_host_init(bind, |r, err| r.call(err))?.flag0 {
                return Ok(None);
            }
            let kind =
                leaf::preaggregate::Kind { oid0: 1, index0: 2, arg0: bound.cast(), ..Default::default() }.query();
            let is_equality = kind.index0 == 1 && kind.oid0 == 0 && kind.oid1 == 2;
            Ok(is_equality.then(|| opt_slice(kind.arg1.cast::<u8>(), kind.oid3 as usize).to_vec()))
        }
    }
    /// The conditions that rows with the scope's `predicate` still have to meet, all of them exact.
    pub(super) fn quals<'c>(&self, layout: &ScopeLayout, cx: McxtRef<'c>) -> Result<Quals<'c>, Refusal>
    where
        'p: 'c,
    {
        // SAFETY: the relations are open, and what is made here lives in `cx`.
        cx.switch(|| unsafe {
            let store = leaf::primitives::F2StoreOpen::new(self.index.as_ptr(), true);
            let store = call_host_init(store, |r, err| r.call(err))?;
            let schema = &*store.arg1.cast::<CSiftColSchema>();
            let leaves = CUnLeaves { schema, first: store.arg2.cast(), key_leaf: store.arg4.cast() };
            let conditions = self.remaining(layout.predicate.as_ref())?;
            let parsed = parse_quals_ctx(self.index.as_ptr(), None, &leaves, conditions, self.scan_keys)?;
            needs(parsed.state == UN_QUALS_EXACT)?;
            let columns = schema.cols();
            let is_text = |pred: &SiftColPred| columns.get(pred.col as usize).is_some_and(|c| c.store == SIFT_COLS_STR);
            let tests = opt_slice(parsed.preds, parsed.count.max(0) as usize).iter();
            Ok(Quals {
                tests: tests
                    .map(|pred| ColumnTest {
                        leaf: pred.col,
                        op: pred.op,
                        collation: pred.collid,
                        values: opt_slice(pred.vals, pred.nvals.max(0) as usize),
                        is_text: is_text(pred),
                    })
                    .collect(),
                days: self.vector_days(schema)?,
            })
        })
    }
    /// The conditions on rows without those that `predicate` implies.
    unsafe fn remaining(&self, predicate: Option<&PgList>) -> Result<*const PgList, SiftError> {
        let conditions = self.inner.ext.r#where.cast::<PgList>();
        let Some(predicate) = predicate else { return Ok(conditions) };
        // SAFETY: the lists hold expressions over the columns of the index and its table.
        unsafe {
            let map = leaf::custom_scan::MakeAttrmap::new(
                self.index.as_ptr().cast(),
                self.heap,
                ptr::from_ref(predicate).cast_mut().cast(),
            );
            let predicate = call_host_init(map, |r, err| r.call(err))?.arg0;
            let mut rest = ptr::null_mut();
            for condition in list_iter_ptr::<c_void>(conditions.cast()) {
                let implied = leaf::primitives::PredicateImpliedBy::new(true, condition.cast(), predicate.cast());
                if !call_host_init(implied, |r, err| r.call(err))?.flag0 {
                    rest = leaf::primitives::Lappend::new(rest, condition).query().arg0.cast();
                }
            }
            Ok(rest)
        }
    }
    /// The dates that the conditions on vectors allow; `None` when they allow all.
    unsafe fn vector_days(&self, schema: &CSiftColSchema) -> Result<Option<(i32, Vec<DaySpan>)>, Refusal> {
        let spec = self.inner.spec;
        if spec.vqual.is_null() {
            return Ok(None);
        }
        let mut offer: CSiftF2GranOffer = FromZeros::new_zeroed();
        offer.rel = self.index.as_ptr().cast();
        offer.schema = ptr::from_ref(schema).cast_mut().cast();
        // SAFETY: the plan and the offer are borrowed for the call.
        let compiled = call_host_init(ptr::null_mut(), |out, err| unsafe {
            *out = vqual_compile_inner(spec, &raw const offer, err);
            SiftStatus::from_u32((*err).status)
        })?;
        // SAFETY: what was compiled lives in the current context.
        let days = unsafe { compiled.as_ref() }.ok_or(Refusal::Unserved)?;
        needs(days.nexcl == 0 && days.ndpred == 0)?;
        if days.always_true {
            return Ok(None);
        }
        needs(days.vartype == DATEOID && days.leaf >= 0)?;
        let spans = days.lo.iter().zip(&days.hi).take(days.nspans.max(0) as usize);
        Ok(Some((days.leaf, spans.map(|(lo, hi)| DaySpan { lo: *lo, hi: *hi }).collect())))
    }
    /// Opens the scope for one key, from build `generation` of its summary.
    pub(super) fn open(
        &self,
        (summary, generation): (Option<OpenRel>, u64),
        excl_col: i32,
        key: i64,
        request: OpenRequest,
    ) -> Result<Option<OpenScope<'p>>, SiftError> {
        let read = ScopeRead {
            base: self.index,
            summary,
            summary_gen: generation,
            ord: self.inner.route.ord,
            snap: self.snap,
            excl_col,
            keys: &[key],
            key_map: None,
            maps: None,
            span: to_f2b_span(ScopeSpanC::ALL),
            request,
        };
        read.open_live()
    }
}

/// Whether a key is a column of the index as it is stored.
pub(super) fn is_plain(key: &CSiftAggCol) -> bool {
    key.src == SAGG_SRC_ATTR && key.derive == 0 && !key.jtype && !key.jsonb_cast && key.jmember == 0 && !key.jint
}

pub(super) fn is_text(typid: u32) -> bool {
    agg_class_of_oid(typid) == SAGG_C_TEXT
}
