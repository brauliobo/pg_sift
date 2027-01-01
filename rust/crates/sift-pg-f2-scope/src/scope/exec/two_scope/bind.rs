//! Finds in the layout of a scope what a two-level aggregate asks for.
use super::emit::{AskedKey, OuterKey, Source};
use super::groups::CellType;
use super::plan::Measures;
use super::query::{ColumnTest, Inner, Quals, Query, Refusal, is_plain, is_text, needs};
use super::spine::KeyType;
use crate::abi::consts::{SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL, SAGG_J_SEMI_EQUI, SAGG_SRC_ATTR};
use crate::f2::consts::{
    SIFT_DATEBIN_MONTH, SIFT_MUNIT_MONTH, SIFT_PREAGG_VQUAL_MAX_SPANS, STWO_KEY_CONST, STWO_KEY_RDIM_PAY,
    STWO_KEY_SPINE,
};
use crate::f2::scope::common::{DATEVAL_NOBEGIN, DATEVAL_NOEND};
use crate::f2::scope::exec::cube::OpenKey;
use crate::f2::scope::exec::run::pg::{sift_f2e_pg_collation_deterministic, tz_is_utc};
use crate::host::agg_class_of_oid;
use crate::scope::leaf::call_host_init;
use crate::scope::store::open::{ScopeLayout, ScopeSource};
use crate::shared::{CSiftAggCol, CSiftStarDim, CSiftTwoKeyPlan, SiftMeasMaskC};
use sift_abi::SiftStatus;
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_f2_agg::two_scope::{
    COL_CMP_EQ, COL_CMP_GE, COL_CMP_GT, COL_CMP_IN, COL_CMP_ISNULL, COL_CMP_LE, COL_CMP_LT, COL_CMP_NOTNULL, DaySpan,
    DimSetSpec, DimTest, STWO_AGG_FACT_AVG, TwoScopeAccPlanC, TwoScopeDimFilter, compute_bin_mask, intersect_day_spans,
    parse_date_pred_spans,
};
use sift_host::SiftError;
use sift_pg_agg_exec::unnest::cells::sift_agg_two_fact_probe;
use sift_pg_agg_plan::plan::abi::unnest::{
    STWO_AGG_BIN_COUNT, STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_STAR, STWO_AGG_FACT_COUNT, STWO_AGG_FACT_NONNULL,
    STWO_AGG_GROUPING, STWO_KEY_ATTR, STWO_KEY_MONTH,
};
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::abi::consts_shared::{SSC_F64, SSC_STR};
use sift_pg_base::pg::McxtRef;

const MAX_FILTERS: usize = 16;

/// The bins that hold a value.
const VALUE_BINS: u8 = 31;

/// The dimensions of the inner query that a scope answers: its members and the periods its dates fall in.
pub(super) struct ScopeJoins {
    members: usize,
    periods: Option<usize>,
}

/// The rows of [`ScopeJoins`].
pub(super) struct JoinRows<'p> {
    /// The members that the scope has to have, all of them and no other.
    pub(super) members: Option<&'p CSiftStarDim>,
    pub(super) periods: Option<StarDimView<'p>>,
}

impl ScopeJoins {
    /// The joins when each of them reads the members or the dates of the scope.
    pub(super) fn of(inner: &Inner<'_>, source: &ScopeSource<'_>, layout: &ScopeLayout) -> Option<Self> {
        let (mut members, mut periods) = (None, None);
        for (d, dim) in inner.dims().iter().enumerate() {
            let routed = d as i32 == inner.route.dim;
            let leaf = source.leaf(dim.fatt[0].into())?;
            if dim.first_row || dim.probed || !sift_agg_two_fact_probe(dim, routed && inner.route.joined) {
                return None;
            }
            let by_member = dim.mode == SAGG_J_INNER_EQUI || (dim.mode == SAGG_J_SEMI_EQUI && inner.route.once);
            if routed && by_member && dim.kres[0] == 0 && leaf == layout.member_leaf {
                members = Some(d);
            } else if dim.mode == SAGG_J_RANGE_SMALL && periods.is_none() && layout.date_leaf() == Some(leaf) {
                periods = Some(d);
            } else {
                return None;
            }
        }
        members.map(|members| Self { members, periods })
    }
    /// The rows of the joins when no row of the scope can meet two that count twice.
    pub(super) fn rows<'p>(&self, query: &Query<'p>) -> Result<JoinRows<'p>, Refusal> {
        let (route, members) = (query.inner.route, query.dim(self.members));
        let once = query.inner.dims()[self.members].mode != SAGG_J_INNER_EQUI;
        let exact = route.joined || (route.once && !once);
        needs(once || members.is_some_and(|dim| dim.unique_keys))?;
        needs(!exact || members.is_some_and(|dim| dim.nexact == dim.ndistinct))?;
        let periods =
            self.periods.map(|d| query.dim(d).ok_or(Refusal::Unserved)).transpose()?.map(|dim| StarDimView::new(dim));
        needs(periods.as_ref().is_none_or(|periods| periods_stay_apart(periods, period_columns(query))))?;
        Ok(JoinRows { members: members.filter(|_| exact), periods })
    }
}

/// The payload columns of the periods that a key has.
fn period_columns(query: &Query<'_>) -> u32 {
    let keys = query.ext.keys.iter().take(query.keys().len()).chain(query.join_keys());
    keys.filter(|key| key.kind == STWO_KEY_RDIM_PAY).fold(0, |columns, key| columns | 1 << key.idx)
}

/// Whether periods that share a day are in different groups.
fn periods_stay_apart(periods: &StarDimView<'_>, columns: u32) -> bool {
    let rows = periods.rng_ord();
    let days = |r: &usize| periods.period(*r).map(|p| (p.lo, p.hi));
    let meet = |a: (i64, i64), b: (i64, i64)| a.0.max(b.0) <= a.1.min(b.1);
    let apart = |a: usize| {
        let Some(of_a) = days(&a) else { return true };
        let mut met = (a + 1..rows.len()).filter(|b| days(b).is_some_and(|of_b| meet(of_a, of_b)));
        !met.any(|b| periods.same_payload(columns, rows[a], rows[b]))
    };
    rows.len() < 2 || (columns != 0 && (0..rows.len()).all(apart))
}

/// The conditions on the rows of a scope.
pub(super) struct Filters<'p> {
    pub(super) days: Vec<DaySpan>,
    /// The column whose filled rows the scope leaves out.
    pub(super) excluded: Option<i32>,
    dims: Vec<(usize, bool, ColumnTest<'p>)>,
}

impl<'p> Filters<'p> {
    pub(super) fn bind(quals: Quals<'p>, source: &ScopeSource<'_>, layout: &ScopeLayout) -> Result<Self, Refusal> {
        let mut found = Self { days: vec![DaySpan { lo: i64::MIN, hi: i64::MAX }], excluded: None, dims: Vec::new() };
        for test in quals.tests {
            if test.op() == COL_CMP_ISNULL && found.excluded.is_none() {
                found.excluded = source.excludes(test.leaf())?;
                if found.excluded.is_some() {
                    continue;
                }
            }
            if layout.date_leaf() == Some(test.leaf()) {
                found.keep_days(&days_of(&test).ok_or(Refusal::Unserved)?)?;
                continue;
            }
            let (dim, text) = layout.dim(test.leaf()).ok_or(Refusal::Unserved)?;
            needs(found.dims.len() < MAX_FILTERS && text == test.is_text() && dim_answers(&test)?)?;
            found.dims.push((dim, text, test));
        }
        if let Some((leaf, days)) = quals.days {
            needs(layout.date_leaf() == Some(leaf))?;
            found.keep_days(&days)?;
        }
        Ok(found)
    }
    fn keep_days(&mut self, days: &[DaySpan]) -> Result<(), Refusal> {
        self.days = self.days_in(days)?;
        Ok(())
    }
    /// The days that are also in `days`.
    pub(super) fn days_in(&self, days: &[DaySpan]) -> Result<Vec<DaySpan>, Refusal> {
        intersect_day_spans(&self.days, days, SIFT_PREAGG_VQUAL_MAX_SPANS).ok_or(Refusal::Unserved)
    }
    pub(super) fn dims(&self) -> u32 {
        self.dims.iter().fold(0, |dims, (dim, ..)| dims | 1 << dim)
    }
    /// The conditions on dimensions, with texts as the codes that they have in the scope.
    pub(super) fn of_key(&self, key: &OpenKey<'_>) -> Result<Vec<TwoScopeDimFilter>, SiftError> {
        let filter = |(dim, text, test): &(usize, bool, ColumnTest<'_>)| {
            Ok(TwoScopeDimFilter { dim: *dim, is_str: *text, test: dim_test(test, key)? })
        };
        self.dims.iter().map(filter).collect()
    }
}

fn days_of(test: &ColumnTest<'_>) -> Option<Vec<DaySpan>> {
    let (values, max) = (test.ints().collect::<Vec<_>>(), SIFT_PREAGG_VQUAL_MAX_SPANS);
    (1..=max).contains(&values.len()).then_some(())?;
    parse_date_pred_spans(test.op(), &values, DATEVAL_NOBEGIN.into(), DATEVAL_NOEND.into(), max)
}

/// Whether the keys of a dimension tell the result of a comparison.
fn dim_answers(test: &ColumnTest<'_>) -> Result<bool, SiftError> {
    Ok(match test.op() {
        COL_CMP_ISNULL | COL_CMP_NOTNULL => true,
        COL_CMP_EQ | COL_CMP_IN if test.is_text() => test.collation() != 0 && equal_means_same(test.collation())?,
        COL_CMP_EQ | COL_CMP_IN | COL_CMP_LT | COL_CMP_LE | COL_CMP_GT | COL_CMP_GE => !test.is_text(),
        _ => false,
    })
}

/// Whether texts that are equal in a collation have the same bytes.
fn equal_means_same(collation: u32) -> Result<bool, SiftError> {
    call_host_init(false, |out, err| {
        // SAFETY: a catalog lookup by value that fills `err` when it fails.
        unsafe {
            *out = sift_f2e_pg_collation_deterministic(collation, err);
            SiftStatus::from_u32((*err).status)
        }
    })
}

fn dim_test(test: &ColumnTest<'_>, key: &OpenKey<'_>) -> Result<DimTest, SiftError> {
    let codes = if test.is_text() {
        test.texts().map(|text| key.code_of(text)).collect::<Result<Vec<_>, _>>()?
    } else {
        test.ints().map(Some).collect()
    };
    Ok(match (test.op(), codes.first()) {
        (COL_CMP_ISNULL, _) => DimTest::Null,
        (COL_CMP_NOTNULL, _) => DimTest::NotNull,
        (COL_CMP_IN, _) => {
            let mut held: Vec<i64> = codes.iter().flatten().copied().collect();
            held.sort_unstable();
            held.dedup();
            let missing = codes.contains(&None);
            DimTest::In(DimSetSpec { vals: held.into(), has_null: false, missing, empty: codes.is_empty() })
        }
        (COL_CMP_EQ, Some(code)) if test.is_text() => DimTest::Text(*code),
        (op, Some(Some(value))) => DimTest::Int(op, *value),
        _ => return Err(SiftError::invariant("a comparison without a value")),
    })
}

/// What the calls of the outer aggregate are made from.
pub(super) struct OuterCalls {
    pub(super) made: Vec<TwoScopeAccPlanC>,
    /// The calls that count the members of a group.
    pub(super) members: Vec<usize>,
    pub(super) measures: Measures,
    pub(super) requested: SiftMeasMaskC,
}

impl OuterCalls {
    pub(super) fn bind(query: &Query<'_>, source: &ScopeSource<'_>, layout: &ScopeLayout) -> Result<Self, Refusal> {
        let (inner, ext) = (&query.inner, query.ext);
        let (column, leaf) = inner.value_column().ok_or(Refusal::Unserved)?;
        needs(ext.elem_where_cols == 0 && ext.elem_notnull_cols == 1 << column)?;
        let list = layout.lists.iter().find(|list| i32::from(list.val_leaf) == leaf).ok_or(Refusal::Unserved)?;
        let enums = &list.enums[..usize::from(list.nenums)];
        let (mut made, mut members) = (Vec::new(), Vec::new());
        let mut measures =
            Measures { value: list.avg_slot.into(), count: None, enums: Vec::new(), bins: false, minmax: false };
        for (j, (call, from)) in query.calls().iter().zip(&ext.base.agg).enumerate() {
            let mut plan = TwoScopeAccPlanC { agg_src: from.src, agg_kind: call.kind, bin_mask: 0, enum_idx: -1 };
            match from.src {
                STWO_AGG_GROUPING | STWO_AGG_FACT_COUNT => {}
                STWO_AGG_FACT_NONNULL | STWO_AGG_FACT_AVG => {
                    needs(from.ecol == column)?;
                    measures.minmax |= call.kind == SAGG_MIN || call.kind == SAGG_MAX;
                }
                STWO_AGG_ELEM_CNT_STAR if ext.agg_fclause[j] > 0 => {
                    let asked = inner.elem_leaf(ext.filter_ecol).ok_or(Refusal::Unserved)?;
                    let text = query.filter_text(ext.agg_fclause[j])?.ok_or(Refusal::Unserved)?;
                    let is_asked = |held: &[u8]| held.split(|byte| *byte == 0).next() == Some(&*text);
                    let at = enums.iter().position(|e| i32::from(e.leaf) == asked && is_asked(&e.val));
                    let at = at.ok_or(Refusal::Unserved)?;
                    plan.enum_idx = at as i8;
                    measures.enums.push((at, enums[at].slot.into()));
                }
                STWO_AGG_ELEM_CNT_STAR => measures.count = Some(list.cnt_slot.into()),
                STWO_AGG_BIN_COUNT => {
                    let (bin, n) = (&from.bin, from.bin.nclauses.clamp(0, from.bin.op.len() as i32) as usize);
                    let counts = [SAGG_SUM, SAGG_COUNT, SAGG_COUNT_STAR].contains(&call.kind);
                    needs(counts && !from.map_only_bin && bin.ecol == column && list.has_bins != 0)?;
                    let mask = compute_bin_mask(list.bin_cut, &bin.op[..n], &bin.val[..n], bin.is_or, VALUE_BINS);
                    plan.bin_mask = mask.ok_or(Refusal::Unserved)?;
                    measures.bins = true;
                }
                STWO_AGG_DIST_ATTR => {
                    let key = usize::try_from(from.inner_key).ok().and_then(|key| inner.keys().get(key));
                    let is_member = |key: &&CSiftAggCol| is_plain(key) && key.jleaf <= 0;
                    let leaf = key.filter(is_member).and_then(|key| source.leaf(key.attno.into()));
                    let class = agg_class_of_oid(call.arg.typid);
                    needs(!from.has_bin && (class == SAGG_C_I32 || class == SAGG_C_I64))?;
                    needs(leaf == Some(layout.member_leaf))?;
                    members.push(j);
                }
                _ => return Err(Refusal::Unserved),
            }
            made.push(plan);
        }
        measures.enums.sort_unstable();
        measures.enums.dedup();
        let requested = [measures.value].into_iter().chain(measures.count).chain(measures.enums.iter().map(|e| e.1));
        let requested = requested.fold(SiftMeasMaskC::default(), |mut mask, slot| {
            mask.w[slot / 64] |= 1 << (slot % 64);
            mask
        });
        Ok(Self { made, members, measures, requested })
    }
}

/// The keys of the outer aggregate and of its join.
pub(super) struct OuterKeys<'c> {
    pub(super) outer: Vec<OuterKey<'c>>,
    pub(super) cells: Vec<CellType>,
    /// The outer inputs that are keys, with their types.
    pub(super) of_row: Vec<(i32, u32)>,
    pub(super) join: Vec<AskedKey<'c>>,
}

impl<'c> OuterKeys<'c> {
    pub(super) fn bind<'p: 'c>(
        query: &Query<'p>,
        source: &ScopeSource<'_>,
        layout: &ScopeLayout,
        periods: Option<&StarDimView<'_>>,
        cx: McxtRef<'c>,
    ) -> Result<Self, Refusal> {
        let from = KeySources { query, source, layout, has_periods: periods.is_some(), cx };
        let mut keys = Self { outer: Vec::new(), cells: Vec::new(), of_row: Vec::new(), join: Vec::new() };
        for (key, column) in query.ext.keys.iter().zip(query.keys()) {
            let typ = KeyType::of(column.typid)?;
            keys.outer.push(if key.kind == STWO_KEY_SPINE {
                needs(query.has_spine)?;
                keys.of_row.push((key.idx, column.typid));
                OuterKey::Row(keys.of_row.len() - 1)
            } else {
                OuterKey::Group(from.find(key, column.typid, Some(typ))?)
            });
            keys.cells.push(match (key.kind, periods) {
                (STWO_KEY_MONTH, _) => CellType::I32,
                (STWO_KEY_RDIM_PAY, Some(periods)) => period_cells(periods, key.idx as usize),
                _ => typ.cells,
            });
        }
        for key in query.join_keys() {
            let attno = i32::from(key.attno);
            let typid = query.asked_type(attno)?;
            keys.join.push(AskedKey { attno, typid, source: from.find(key, typid, None)? });
        }
        Ok(keys)
    }
    fn sources(&self) -> impl Iterator<Item = &Source<'c>> {
        let of_group = |key| match key {
            &OuterKey::Group(ref source) => Some(source),
            OuterKey::Row(_) => None,
        };
        self.outer.iter().filter_map(of_group).chain(self.join.iter().map(|key| &key.source))
    }
    pub(super) fn has_month(&self) -> bool {
        self.sources().any(|source| matches!(source, Source::Month))
    }
    /// The dimensions that are keys, all of them or those that hold text.
    pub(super) fn dims(&self, text_only: bool) -> u32 {
        self.sources().fold(0, |dims, source| match source {
            Source::Dim { dim, text } if *text || !text_only => dims | 1 << dim,
            _ => dims,
        })
    }
}

fn period_cells(periods: &StarDimView<'_>, column: usize) -> CellType {
    match periods.pay_class(column) {
        Some(SSC_STR) => CellType::Text,
        Some(SSC_F64) => CellType::F64,
        _ => CellType::I64,
    }
}

struct KeySources<'f, 'p, 'c> {
    query: &'f Query<'p>,
    source: &'f ScopeSource<'f>,
    layout: &'f ScopeLayout,
    has_periods: bool,
    cx: McxtRef<'c>,
}

impl<'p: 'c, 'c> KeySources<'_, 'p, 'c> {
    fn find(&self, key: &CSiftTwoKeyPlan, typid: u32, typ: Option<KeyType>) -> Result<Source<'c>, Refusal> {
        match key.kind {
            STWO_KEY_CONST => Ok(Source::Const(self.query.constant(key.idx, typ, self.cx)?)),
            STWO_KEY_RDIM_PAY if self.has_periods => Ok(Source::Period(key.idx as usize)),
            STWO_KEY_MONTH if self.keeps_months() => Ok(Source::Month),
            STWO_KEY_ATTR => self.dim(key.idx, typid).ok_or(Refusal::Unserved),
            _ => Err(Refusal::Unserved),
        }
    }
    fn keeps_months(&self) -> bool {
        let (ext, spec) = (self.query.ext, self.query.inner.spec);
        let (date, bins) = (&ext.month_date_col, spec.bin.iter().take(spec.nbins.max(0) as usize));
        let is_date = date.src == SAGG_SRC_ATTR && date.jleaf == 0;
        !ext.month_shifted
            && ext.month_unit == SIFT_MUNIT_MONTH as u32
            && is_date
            && self.source.leaf(date.attno.into()).is_some_and(|leaf| self.layout.date_leaf() == Some(leaf))
            && bins.clone().all(|bin| bin.stride_us == SIFT_DATEBIN_MONTH)
            // SAFETY: reads a setting.
            && unsafe { tz_is_utc() }
    }
    /// The dimension that keeps key `i` of the inner query for a key of type `typid`.
    fn dim(&self, i: i32, typid: u32) -> Option<Source<'c>> {
        let key = self.query.inner.keys().get(usize::try_from(i).ok()?)?;
        let leaf = if key.jleaf > 0 { key.jleaf - 1 } else { self.source.leaf(key.attno.into())? };
        let (dim, text) = self.layout.dim(leaf)?;
        let fits = if text {
            is_text(key.typid) && is_text(typid)
        } else {
            [SAGG_C_I32, SAGG_C_I64, SAGG_C_BOOL].contains(&agg_class_of_oid(key.typid))
        };
        (fits && is_plain(key) && key.scale == 0 && (key.jleaf <= 0 || is_text(key.typid)))
            .then_some(Source::Dim { dim, text })
    }
}
