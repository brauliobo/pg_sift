//! Turns the outer query of a stream into plain data that every thread can use.

use super::codes::Codes;
use crate::f2::scope::leaf::unnest_pairs::{t_pg_coll_deterministic, t_pg_detoast_str};
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::two_plan::{StreamArm, StreamOutput, StreamPlan};
use crate::host::{
    sift_rs_two_fold_eval_spine, sift_two_fold_empty, sift_two_hash_collid, sift_two_hash_has_match,
    sift_two_hash_nkeys, sift_two_hash_nrows, sift_two_hash_null_safe, sift_two_hash_row_at, sift_two_hash_spilled,
    sift_two_hash_spine_typid, sift_two_hash_unique_keys,
};
use crate::shared::{CSiftAggSpec, TwoDirectInput, TwoFold};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_SUM, STWO_PRED_EQ, STWO_PRED_GE, STWO_PRED_GT,
    STWO_PRED_IS_NULL, STWO_PRED_LE, STWO_PRED_LT, STWO_PRED_NE, STWO_PRED_NOT_NULL,
};
use sift_f2_agg::unnest::stream::outer::{
    Argument, Condition, MAX_OUTER_AGGS, OuterAgg, OuterArm, OuterShape, Source, Spine,
};
use sift_f2_agg::unnest::two_stream_exec::{is_outer_fixed_type, is_outer_int_type};
use sift_host::SiftError;
use sift_pg_agg_exec::two::fold::TwoDirectTest;
use sift_pg_agg_exec::two::hash::CTwoHash;
use sift_pg_base::abi::agg_types::CSiftAggCall;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_simd::agg::CmpOp;
use std::sync::Arc;

/// What an arm delivers in one column.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ArmOutput {
    Constant { typid: u32, value: Option<usize> },
    Key(u8),
    Agg(u8),
}

crate::scope::leaf::pg_safe_impl! {
impl StreamArm {
    /// # Safety
    /// The state and the constants of the arm are alive.
    pub(crate) fn outputs(&self) -> Vec<ArmOutput> {
                    let nkeys = (*(*self.state).spec).keys.count();
            let output = |out: &StreamOutput| {
                if !out.constant.is_null() {
                    let mut node = CUNodeInfo::default();
                    u_pg_node_unpack(out.constant.cast::<sift_abi::PgNode>().as_ref(), false, &mut node);
                    ArmOutput::Constant { typid: node.oid, value: (!node.b1).then_some(node.val) }
                } else if out.slot < nkeys {
                    ArmOutput::Key(self.key[out.slot as usize] as u8)
                } else {
                    ArmOutput::Agg((out.slot - nkeys) as u8)
                }
            };
            self.out.iter().map(output).collect()

    }
}
}

#[inline]
pub(crate) fn datum_word(typid: u32, datum: usize) -> i64 {
    match typid {
        UN_OID_INT2 => i64::from(datum as i16),
        UN_OID_INT4 | UN_OID_DATE => i64::from(datum as i32),
        UN_OID_BOOL => i64::from(datum & 0xff != 0),
        _ => datum as i64,
    }
}

const fn is_text(typid: u32) -> bool {
    typid == UN_OID_TEXT || typid == UN_OID_VARCHAR
}

fn deterministic(collid: u32) -> bool {
    t_pg_coll_deterministic(collid)
}

/// Values of the outer keys that are not in the dictionaries of the arms. Their words are negative.
#[derive(Debug, Default)]
pub(crate) struct Literals {
    texts: Vec<Option<Box<[u8]>>>,
    datums: Vec<usize>,
}

crate::scope::leaf::pg_safe_impl! {
impl Literals {
    /// # Safety
    /// The datum is a value of the type.
    fn word(&mut self, typid: u32, datum: usize) -> Result<i64, SiftError> {
        if is_outer_fixed_type(typid) {
            return Ok(datum_word(typid, datum));
        }
        let mut text = None;
        if is_text(typid) {
            let (mut bytes, mut len) = (ptr::null(), 0);
            t_pg_detoast_str(datum, &mut bytes, &mut len)?;
            let bytes = { opt_slice(bytes.cast::<u8>(), len as usize) };
            if let Some(at) = self.texts.iter().position(|known| known.as_deref() == Some(bytes)) {
                return Ok(!(at as i64));
            }
            text = Some(bytes.into());
        }
        let mut copy = 0;
        u_pg_datum_copy(None, datum, false, -1, &mut copy)?;
        self.texts.push(text);
        self.datums.push(copy);
        Ok(!(self.datums.len() as i64 - 1))
    }

    pub(crate) fn text(&self, word: i64) -> Option<&[u8]> {
        self.texts.get(usize::try_from(!word).ok()?)?.as_deref()
    }

    pub(crate) fn datum(&self, word: i64) -> Option<usize> {
        self.datums.get(usize::try_from(!word).ok()?).copied()
    }
}
}

/// The table that the groups of the arms are joined with.
#[derive(Clone, Debug)]
pub(crate) struct SpineTable {
    pub(crate) hash: *mut CTwoHash,
    /// The columns of the arms that are joined, with their types.
    pub(crate) keys: Vec<(usize, u32)>,
}

crate::scope::leaf::pg_safe_impl! {
impl SpineTable {
    /// # Safety
    /// The keys are columns of the arms, and the table is alive.
    pub(crate) fn new(hash: *mut CTwoHash, keys: Option<&PgList>) -> Self {
        let keys_p = keys.map_or(ptr::null(), |k| k.as_ptr().cast_const());
        {
            let key = |column: *mut c_void| {
                let mut node = CUNodeInfo::default();
                u_pg_node_unpack(column.cast::<sift_abi::PgNode>().as_ref(), false, &mut node);
                (node.i2 as usize - 1, node.oid)
            };
            Self { hash, keys: list_iter_ptr(keys_p.cast()).map(key).collect() }
        }
    }
}
}

pub(crate) struct OuterPlan {
    pub(crate) shape: Arc<OuterShape>,
    pub(crate) literals: Literals,
    /// By outer key, the coded key of the arms that its words come from.
    pub(crate) sources: Vec<Option<u8>>,
}

/// Collects the parts of the outer shape. Every step returns `None` when the outer query needs its own plan.
pub(crate) struct OuterBuilder<'a> {
    pub(crate) plan: &'a StreamPlan,
    pub(crate) spec: &'a CSiftAggSpec,
    pub(crate) outputs: &'a [Vec<ArmOutput>],
    pub(crate) inputs: &'a [TwoDirectInput],
    pub(crate) fold: *mut TwoFold,
    pub(crate) codes: Codes<'a>,
    pub(crate) literals: Literals,
    arms: Vec<OuterArm>,
    sources: Vec<Option<u8>>,
    /// The outer keys that are columns of the spine.
    columns: Vec<usize>,
    /// A key that is a literal in one arm and a code in another has two words for the same value.
    ambiguous: bool,
}

crate::scope::leaf::pg_safe_impl! {
impl<'a> OuterBuilder<'a> {
    /// # Safety
    /// The plan, its nodes and the fold are alive for `'a`, and the memory context of the scan is the current one.
    pub(crate) fn new(
        plan: &'a StreamPlan,
        outputs: &'a [Vec<ArmOutput>],
        inputs: &'a [TwoDirectInput],
        fold: *mut TwoFold,
        codes: Codes<'a>,
    ) -> Self {
        let arm = |_: &Vec<ArmOutput>| OuterArm { keys: Vec::new(), join: Vec::new(), arguments: Vec::new() };
        Self {
            plan,
            spec: { &*plan.outer },
            outputs,
            inputs,
            fold,
            codes,
            literals: Literals::default(),
            arms: outputs.iter().map(arm).collect(),
            sources: Vec::new(),
            columns: Vec::new(),
            ambiguous: false,
        }
    }

    pub(crate) fn build(mut self, spine: Option<&SpineTable>, facts: bool) -> Result<Option<OuterPlan>, SiftError> {
        let spec = self.spec;
        if spec.keys.count() == 0
            || spec.sets.count() != 0
            || spec.calls.len() > MAX_OUTER_AGGS
            || spec.nfilters != 0
            || !{ sift_two_fold_empty(self.fold.as_ref()) }
        {
            return Ok(None);
        }
        for key in 0..spec.keys.len() {
            if self.key(key, spine.is_some())?.is_none() {
                return Ok(None);
            }
        }
        let spine = match spine {
            None => None,
            Some(table) => match self.spine(table)? {
                None => return Ok(None),
                spine => spine,
            },
        };
        let Some(aggs) = self.aggs(facts) else {
            return Ok(None);
        };
        let shape = Arc::new(OuterShape { nkeys: spec.keys.len(), aggs, arms: self.arms, spine });
        Ok(Some(OuterPlan { shape, literals: self.literals, sources: self.sources }))
    }

    fn base_key(&self, key: u8) -> &CSiftAggCol {
        let base = self.plan.base_spec();
        let keys = &*base.keys;
        &keys[usize::from(key)]
    }

    fn key(&mut self, key: usize, has_spine: bool) -> Result<Option<()>, SiftError> {
        let column = &self.spec.keys[key];
        let (typid, inputs) = (column.typid, self.inputs);
        let input = &inputs[(column.attno - 1) as usize];
        let fixed = is_outer_fixed_type(typid);
        if !deterministic(column.collid) || !(fixed || is_text(typid) || typid == UN_OID_JSONB) {
            return Ok(None);
        }
        self.sources.push(None);
        if input.is_spine() {
            let source = Source::Spine(self.columns.len() as u8);
            self.columns.push(key);
            self.arms.iter_mut().for_each(|arm| arm.keys.push(source));
            return Ok(has_spine.then_some(()));
        }
        if let Some(constant) = input.constant() {
            let word = constant.map(|datum| self.literals.word(typid, datum)).transpose()?;
            self.arms.iter_mut().for_each(|arm| arm.keys.push(Source::Constant(word)));
            return Ok(Some(()));
        }
        let Some(at) = input.column(true) else {
            return Ok(None);
        };
        let (mut from, mut literal) = (None, false);
        for (arm, outputs) in self.outputs.iter().enumerate() {
            let source = match outputs[at] {
                ArmOutput::Constant { value: None, .. } => Source::Constant(None),
                ArmOutput::Constant { typid: of, value: Some(datum) } => {
                    if of != typid && !(is_outer_int_type(of) && is_outer_int_type(typid)) {
                        return Ok(None);
                    }
                    literal = true;
                    Source::Constant(Some({ self.literals.word(of, datum) }?))
                }
                ArmOutput::Key(key) => {
                    if from.is_some_and(|from| from != key) || self.base_key(key).typid != typid {
                        return Ok(None);
                    }
                    from = Some(key);
                    Source::Key(key)
                }
                ArmOutput::Agg(_) => return Ok(None),
            };
            self.arms[arm].keys.push(source);
        }
        self.sources[key] = from;
        self.ambiguous |= literal && from.is_some() && !fixed;
        Ok(Some(()))
    }

    fn spine(&mut self, table: &SpineTable) -> Result<Option<Spine>, SiftError> {
        let hash = table.hash;
        let nkeys = table.keys.len();
        let (rows, invalid) = {
            let h = &*hash;
            (
                sift_two_hash_nrows(h),
                sift_two_hash_spilled(h)
                    || !sift_two_hash_unique_keys(h)
                    || sift_two_hash_has_match(h)
                    || nkeys as i32 != sift_two_hash_nkeys(h),
            )
        };
        if invalid || nkeys == 0 || nkeys > 32 || rows > i64::from(u32::MAX / 2) {
            return Ok(None);
        }
        let (mut null_safe, mut coded) = (0, Vec::with_capacity(nkeys));
        for (at, &(column, typid)) in table.keys.iter().enumerate() {
            let Some(key) = self.join_key(hash, at as c_int, column, typid)? else {
                return Ok(None);
            };
            null_safe |= u32::from({ sift_two_hash_null_safe(&*hash, at as c_int) }) << at;
            coded.push(key);
        }
        let mut spine = Spine::new(nkeys, null_safe, rows as usize);
        for row in 0..rows {
            let (slot, keys, nulls) = {
                let (mut keys, mut nulls) = (ptr::null(), ptr::null());
                let slot = sift_two_hash_row_at(&mut *hash, row, &mut keys, &mut nulls);
                (&*slot.cast::<sift_abi::HostSlot>(), opt_slice(keys, nkeys), opt_slice(nulls, nkeys))
            };
            let mut words = Vec::with_capacity(nkeys);
            for (at, (&datum, &null)) in keys.iter().zip(nulls).enumerate() {
                let typid = { sift_two_hash_spine_typid(&*hash, at as c_int) };
                let word = || self.join_word(coded[at], typid, datum as usize);
                words.push((!null).then(word).transpose()?);
            }
            let columns = (0..self.columns.len()).map(|at| self.spine_column(at, slot));
            let columns = columns.collect::<Result<_, _>>()?;
            spine.push(&words, columns);
        }
        Ok(Some(spine))
    }

    /// Adds the join column of every arm. Returns the coded key that gives the words of its values, if one does.
    fn join_key(
        &mut self,
        hash: *mut CTwoHash,
        at: c_int,
        column: usize,
        typid: u32,
    ) -> Result<Option<Option<u8>>, SiftError> {
        let (of_spine, collid) = { (sift_two_hash_spine_typid(&*hash, at), sift_two_hash_collid(&*hash, at)) };
        let fixed = is_outer_fixed_type(typid)
            && is_outer_fixed_type(of_spine)
            && (typid == of_spine || is_outer_int_type(typid) && is_outer_int_type(of_spine));
        if !fixed && !(is_text(typid) && of_spine == typid && deterministic(collid)) {
            return Ok(None);
        }
        let mut coded = None;
        for output in self.outputs.iter().map(|outputs| outputs[column]) {
            match output {
                ArmOutput::Constant { .. } => {}
                ArmOutput::Agg(_) => return Ok(None),
                ArmOutput::Key(key) if fixed => {
                    if !is_outer_fixed_type(self.base_key(key).typid) {
                        return Ok(None);
                    }
                }
                ArmOutput::Key(key) => {
                    let base = self.base_key(key);
                    if base.typid != typid
                        || !self.codes.has(usize::from(key))
                        || !deterministic(base.collid)
                        || coded.is_some_and(|coded| coded != key)
                    {
                        return Ok(None);
                    }
                    coded = Some(key);
                }
            }
        }
        for arm in 0..self.arms.len() {
            let source = match self.outputs[arm][column] {
                ArmOutput::Constant { value, .. } => {
                    Source::Constant(value.map(|datum| self.join_word(coded, typid, datum)).transpose()?)
                }
                ArmOutput::Key(key) => Source::Key(key),
                ArmOutput::Agg(agg) => Source::Agg(agg),
            };
            self.arms[arm].join.push(source);
        }
        Ok(Some(coded))
    }

    fn join_word(&mut self, coded: Option<u8>, typid: u32, datum: usize) -> Result<i64, SiftError> {
        match coded {
            Some(key) => self.codes.intern(usize::from(key), datum),
            None => self.literals.word(typid, datum),
        }
    }

    fn spine_column(&mut self, at: usize, slot: &sift_abi::HostSlot) -> Result<Option<i64>, SiftError> {
        let column = &self.spec.keys[self.columns[at]];
        let (mut datum, mut valid) = (0, false);
        sift_pg_base::guard::call_host(|err| {
            let inputs = self.inputs.as_ptr();
            sift_rs_two_fold_eval_spine(
                &mut *self.fold,
                inputs,
                column.attno - 1,
                slot.as_ptr().cast(),
                &mut datum,
                &mut valid,
                err,
            )
        })?;
        valid.then(|| self.literals.word(column.typid, datum)).transpose()
    }

    fn aggs(&mut self, facts: bool) -> Option<Vec<OuterAgg>> {
        let spec = self.spec;
        spec.calls.iter().map(|agg| self.agg(agg, facts)).collect()
    }

    fn agg(&mut self, agg: &CSiftAggCall, facts: bool) -> Option<OuterAgg> {
        if agg.kind == SAGG_COUNT_STAR {
            self.arms.iter_mut().for_each(|arm| arm.arguments.push(None));
            return Some(OuterAgg::Rows);
        }
        let (inputs, outputs, typid) = (self.inputs, self.outputs, agg.arg.typid);
        let input = &inputs[(agg.arg.attno - 1) as usize];
        let column = if input.has_var { Some(input.column(false)?) } else { None };
        for (arm, outputs) in self.arms.iter_mut().zip(outputs) {
            let source = match column {
                Some(at) => source_of(outputs[at], typid),
                None => Source::Constant(input.otherwise().map(|datum| datum_word(typid, datum))),
            };
            let test = |test: &TwoDirectTest| {
                Some((source_of(outputs[(test.varattno - 1) as usize], UN_OID_FLOAT8), condition(test)?))
            };
            let tests = input.tests().iter().map(test).collect::<Option<_>>()?;
            arm.arguments.push(Some(Argument { source, tests, any: input.any }));
        }
        let integer = is_outer_int_type(typid);
        match agg.kind {
            SAGG_COUNT => Some(OuterAgg::Values),
            SAGG_COUNT_DISTINCT if agg.nxcols == 0 && integer => {
                let id = |outputs: &Vec<ArmOutput>| {
                    matches!(outputs[column?], ArmOutput::Key(key) if i32::from(key) == self.plan.base().id)
                        .then_some(())
                };
                let counts_ids = facts && !self.ambiguous && outputs.iter().all(|outputs| id(outputs).is_some());
                Some(if counts_ids { OuterAgg::Facts } else { OuterAgg::Distinct })
            }
            SAGG_SUM | SAGG_AVG if typid == UN_OID_FLOAT8 => Some(OuterAgg::Floats),
            SAGG_SUM | SAGG_AVG if integer => Some(OuterAgg::Integers),
            _ => None,
        }
    }
}
}

fn source_of(output: ArmOutput, typid: u32) -> Source {
    match output {
        ArmOutput::Constant { value, .. } => Source::Constant(value.map(|datum| datum_word(typid, datum))),
        ArmOutput::Key(key) => Source::Key(key),
        ArmOutput::Agg(agg) => Source::Agg(agg),
    }
}

fn condition(test: &TwoDirectTest) -> Option<Condition> {
    let op = match test.op {
        STWO_PRED_IS_NULL => return Some(Condition::Null),
        STWO_PRED_NOT_NULL => return Some(Condition::NotNull),
        STWO_PRED_LT => CmpOp::Lt,
        STWO_PRED_LE => CmpOp::Le,
        STWO_PRED_EQ => CmpOp::Eq,
        STWO_PRED_GE => CmpOp::Ge,
        STWO_PRED_GT => CmpOp::Gt,
        STWO_PRED_NE => CmpOp::Ne,
        _ => return None,
    };
    Some(Condition::Compare(op, test.cutoff))
}
