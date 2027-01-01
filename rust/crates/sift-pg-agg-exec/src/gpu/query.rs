//! What a scan computes, compiled for the device.
use crate::abi::spec::CSiftAggSpec;
use crate::abi::win_topn::{CSiftAggTopNSpec, CSiftStoreOps, CSiftStoreSchema};
use crate::consts::{
    SVX_ADD, SVX_AND, SVX_CAST, SVX_CMP, SVX_COL, SVX_CONST, SVX_DIV, SVX_IS_NOT_NULL, SVX_IS_NULL, SVX_MUL, SVX_SUB,
};
use crate::gpu::emit::{Program, emit};
use crate::gpu::settings;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::vexpr::compile::sift_vexpr_compile;
use crate::vexpr::types::{CSiftVexprNode, CSiftVexprProg};
use core::ffi::c_int;
use sift_abi::agg::{SAGG_C_TEXT, SAGG_COUNT_STAR, SAGG_STDDEV_POP, SCMP_EQ, SCMP_NE, SVEC_BOOL, SVEC_I64};
use sift_abi::pg::INT8OID;
use sift_abi::{HostRel, HostSnap};
use sift_agg_vexpr::gpu::{
    DeviceShapeOkArgs, TopkItemInput, bin_shift_base, build_device_topk, cmp_op_from_strategy, compare_vec_type,
    device_shape_ok, domain_of, in_list_domain_ok, is_text_oid, topn_shape_ok, vec_type_of, zone_domain,
};
use sift_agg_vexpr::vexpr_plan::{agg_class_of, decode_const_datum};
use sift_gpu::vk_consts::SiftVkTopk;
use sift_gpu::vk_types::SIFT_VK_MAXCOLS;
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::{CSiftAggCall, CSiftAggCol};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::pg::{RelFields, operator, pg_try_call};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::f2::gpu_plan::{GpuColumn, GpuColumns, GpuInList, GpuZoneTest};
use sift_pg_sys::pg::{Const, Node, NullTest, NullTestType, OpExpr, ScalarArrayOpExpr, Var};
const GPU_MAX_TEXT_TESTS: usize = 4;
const MAX_ZONE_TESTS: usize = 8;
/// An expression over the columns of the scan. Types are those of vectors, the operations those of `vexpr`.
#[derive(Clone, Debug)]
pub enum Expr {
    Column {
        slot: usize,
        typid: u32,
        as_type: u32,
    },
    Const {
        typid: u32,
        vec_type: u32,
        value: u64,
    },
    /// The number that the dictionary of a part gives to a text of [`DeviceQuery::texts`].
    TextCode(usize),
    Unary {
        kind: u32,
        arg: Box<Expr>,
    },
    Binary {
        kind: u32,
        vec_type: u32,
        cmp: c_int,
        args: [Box<Expr>; 2],
    },
}
impl Expr {
    fn int8(value: i64) -> Self {
        Self::Const { typid: INT8OID, vec_type: SVEC_I64, value: value as u64 }
    }
    fn binary(kind: u32, vec_type: u32, a: Self, b: Self) -> Self {
        Self::Binary { kind, vec_type, cmp: 0, args: [a, b].map(Box::new) }
    }
    fn compare(cmp: c_int, a: Self, b: Self) -> Self {
        Self::Binary { kind: SVX_CMP, vec_type: SVEC_BOOL, cmp, args: [a, b].map(Box::new) }
    }
    /// Calls `body` with this expression as the nodes that the compiler reads.
    fn with_node(&self, codes: &[i64], body: &mut dyn FnMut(&CSiftVexprNode) -> bool) -> bool {
        let mut node: CSiftVexprNode = FromZeros::new_zeroed();
        match self {
            Self::Column { slot, typid, as_type } => {
                (node.kind, node.r#type, node.aux) = (SVX_COL, vec_type_of(*typid), *slot as i32);
                if node.r#type == *as_type {
                    return body(&node);
                }
                let mut cast: CSiftVexprNode = FromZeros::new_zeroed();
                (cast.kind, cast.r#type, cast.nargs, cast.args[0]) = (SVX_CAST, *as_type, 1, &raw const node);
                body(&cast)
            }
            Self::Const { typid, vec_type, value } => {
                (node.kind, node.r#type) = (SVX_CONST, *vec_type);
                (_, node.i64_val, node.f64_val) = decode_const_datum(*typid, *value);
                body(&node)
            }
            Self::TextCode(text) => {
                (node.kind, node.r#type, node.i64_val) = (SVX_CONST, SVEC_I64, codes[*text]);
                body(&node)
            }
            Self::Unary { kind, arg } => arg.with_node(codes, &mut |arg| {
                (node.kind, node.r#type, node.nargs, node.args[0]) = (*kind, SVEC_BOOL, 1, arg);
                body(&node)
            }),
            Self::Binary { kind, vec_type, cmp, args: [a, b] } => a.with_node(codes, &mut |a| {
                b.with_node(codes, &mut |b| {
                    (node.kind, node.r#type, node.aux) = (*kind, *vec_type, *cmp);
                    (node.nargs, node.args[0], node.args[1]) = (2, a, b);
                    body(&node)
                })
            }),
        }
    }
    /// The program, where `codes` are the numbers of the texts; `None` when the compiler refuses it.
    pub fn compile(&self, codes: &[i64]) -> Option<Box<CSiftVexprProg>> {
        let mut prog = Box::new(CSiftVexprProg::new_zeroed());
        // SAFETY: the nodes live while the compiler runs.
        self.with_node(codes, &mut |root| unsafe { sift_vexpr_compile(root, &raw mut *prog) }).then_some(prog)
    }
}
/// `column = text` or `column <> text`.
#[derive(Debug)]
pub struct DeviceTextTest {
    pub slot: usize,
    pub negated: bool,
    pub text: Vec<u8>,
}
/// The rows of the scan that pass.
#[derive(Debug)]
pub struct DeviceFilter {
    pub test: Expr,
    pub program: Box<CSiftVexprProg>,
}
#[derive(Debug)]
pub struct DeviceKey {
    pub slot: usize,
    pub typid: u32,
    /// Instead of the plain column.
    pub program: Option<Box<CSiftVexprProg>>,
}
#[derive(Debug)]
pub struct DeviceCall {
    pub kind: u32,
    /// `None` for an aggregate without an argument.
    pub slot: Option<usize>,
    pub filter: Option<Box<CSiftVexprProg>>,
}
/// The bounds that a key column must stay in for its groups to be numbered.
#[derive(Copy, Clone, Debug)]
pub struct AffineKey {
    pub slot: usize,
    pub lo: i64,
    pub hi: i64,
}
#[derive(Copy, Clone, Debug)]
pub struct TopOrder {
    pub rows: u32,
    pub desc: bool,
    pub nulls_first: bool,
}
/// What the rows become.
#[derive(Debug)]
pub enum Output {
    Groups {
        keys: Vec<DeviceKey>,
        calls: Vec<DeviceCall>,
        has_sets: bool,
        /// The order of the node that keeps the best groups; `k` is 0 when all are wanted.
        topk: SiftVkTopk,
        /// Columns of the keys that are buckets of time.
        buckets: Vec<usize>,
        affine: Option<AffineKey>,
    },
    Top {
        sort: Box<CSiftVexprProg>,
        order: TopOrder,
    },
}
#[derive(Debug)]
pub struct DeviceQuery<'a> {
    pub reads: GpuColumns<'a>,
    pub filter: Option<DeviceFilter>,
    pub texts: Vec<DeviceTextTest>,
    pub output: Output,
    pub live_rows: f64,
    pub est_groups: f64,
}
impl DeviceQuery<'_> {
    /// The program for the device, where `filter` stands for the one of the query with the numbers of its texts.
    pub fn emit(&self, filter: Option<&CSiftVexprProg>) -> Result<Program, &'static str> {
        emit(&self.reads.columns, &self.reads.lists, filter, &self.output)
    }
}
/// How the format of a relation stores its columns.
struct Format {
    live_rows: f64,
    att_first: Vec<c_int>,
    att_opfamily: Vec<u32>,
    leaf_kinds: Vec<u32>,
    leaf_hints: Vec<u8>,
}
impl Format {
    /// `None` when the device cannot read the format.
    fn of(rel: &HostRel, is_table: bool) -> Result<Option<Self>, SiftError> {
        let relid = rel.oid();
        // SAFETY: the operations of a format take any relation of it, and fill what they return true for.
        unsafe {
            let mut schema: CSiftStoreSchema = FromZeros::new_zeroed();
            let mut stats = [0f64; 8];
            let found = pg_try_call(|| {
                let ops = crate::host::sift_store_ops_for_oid(relid, is_table).cast::<CSiftStoreOps>().as_ref()?;
                let (schema_of, stats_of) = (ops.schema?, ops.stats?);
                (ops.gpu
                    && schema_of(relid, is_table, &raw mut schema)
                    && stats_of(relid, is_table, stats.as_mut_ptr().cast()))
                .then_some(())
            })?;
            if found.is_none() {
                return Ok(None);
            }
            let atts = schema.natts.max(0) as usize + 1;
            let att_first = crate::guard::opt_slice(schema.att_first, atts).to_vec();
            let counts = crate::guard::opt_slice(schema.att_nleaves, atts);
            let ends = att_first.iter().zip(counts).skip(1).map(|(first, count)| first + count);
            let leaves = ends.max().unwrap_or(0).max(0) as usize;
            Ok(Some(Self {
                live_rows: stats[0],
                att_first,
                att_opfamily: crate::guard::opt_slice(schema.att_opfamily, atts).to_vec(),
                leaf_kinds: crate::guard::opt_slice(schema.leaf_kinds, leaves).to_vec(),
                leaf_hints: crate::guard::opt_slice(schema.leaf_hints, leaves).to_vec(),
            }))
        }
    }
    fn column(&self, attno: c_int) -> Option<GpuColumn> {
        let leaf = *self.att_first.get(usize::try_from(attno).ok().filter(|&attno| attno > 0)?)?;
        let at = usize::try_from(leaf).ok()?;
        Some(GpuColumn { leaf, kind: *self.leaf_kinds.get(at)?, hint: *self.leaf_hints.get(at)? })
    }
}
/// A column compared with constants.
struct Comparison {
    attno: c_int,
    typid: u32,
    operator: u32,
}
struct Builder<'a> {
    reads: GpuColumns<'a>,
    format: Format,
    texts: Vec<DeviceTextTest>,
    index: Option<&'a HostRel>,
    /// The columns of a top-N, which numbers those of its table.
    input: Option<&'a mut CSiftAggInput>,
}
impl<'a> Builder<'a> {
    fn new(
        heap: &'a HostRel,
        index: Option<&'a HostRel>,
        snap: &'a HostSnap,
        input: Option<&'a mut CSiftAggInput>,
    ) -> Result<Option<Self>, SiftError> {
        let rel = index.unwrap_or(heap);
        let Some(format) = Format::of(rel, index.is_none())? else {
            return Ok(None);
        };
        let heap = index.map(|_| heap);
        let reads = GpuColumns { rel, heap, snap, columns: Vec::new(), lists: Vec::new(), zones: Vec::new() };
        Ok(Some(Self { reads, format, texts: Vec::new(), index, input }))
    }
    /// The position of a column among those the device reads; `None` when it can read no more.
    fn slot(&mut self, attno: c_int) -> Option<usize> {
        let column = self.format.column(attno)?;
        let columns = &mut self.reads.columns;
        if let Some(slot) = columns.iter().position(|known| known.leaf == column.leaf) {
            return Some(slot);
        }
        if columns.len() == SIFT_VK_MAXCOLS {
            return None;
        }
        columns.push(column);
        Some(columns.len() - 1)
    }
    fn column(&mut self, attno: c_int, typid: u32, as_type: u32) -> Option<Expr> {
        Some(Expr::Column { slot: self.slot(attno)?, typid, as_type })
    }
    fn attno(&mut self, var: PgRef<'_, Var>) -> Option<c_int> {
        let attno = match &mut self.input {
            None => c_int::from(var.varattno()),
            Some(input) => {
                // SAFETY: both live while the call runs.
                let slot = unsafe { crate::host::sift_agg_input_add_var(&raw mut **input, var.as_ptr()) };
                c_int::from(input.col.get(usize::try_from(slot).ok()?)?.attno)
            }
        };
        (attno > 0).then_some(attno)
    }
    /// The two arguments of a comparison of a column with a constant that is not NULL.
    fn operands<'q>(&mut self, args: PgListRef<'q, Node>, operator: u32) -> Option<(Comparison, PgRef<'q, Const>)> {
        let (var, constant) = (args.get(0)?.cast::<Var>()?, args.get(1)?.cast::<Const>()?);
        if args.len() != 2 || constant.constisnull() {
            return None;
        }
        Some((Comparison { attno: self.attno(var)?, typid: var.vartype(), operator }, constant))
    }
    /// `SCMP_*`, or a negative number for an operator that compares otherwise.
    fn cmp_of(&self, test: &Comparison) -> Result<c_int, SiftError> {
        let column = test.attno as usize;
        let family = match self.index {
            Some(index) => operator::index_family(index, column),
            None => self.format.att_opfamily.get(column).copied(),
        };
        let [strategy, negated] = operator::strategies(test.operator, family.unwrap_or(0))?;
        Ok(cmp_op_from_strategy(strategy, negated))
    }
    fn compare(&mut self, op: PgRef<'_, OpExpr>, of_scan: bool) -> Result<Option<Expr>, SiftError> {
        let Some((test, constant)) = self.operands(op.args(), op.opno()) else {
            return Ok(None);
        };
        let cmp = self.cmp_of(&test)?;
        if is_text_oid(test.typid) {
            return if of_scan { self.compare_text(&test, cmp, op.inputcollid(), constant) } else { Ok(None) };
        }
        let typid = constant.consttype();
        let Some(as_type) = compare_vec_type(test.typid, typid, cmp) else {
            return Ok(None);
        };
        let Some(slot) = self.slot(test.attno) else {
            return Ok(None);
        };
        let value = constant.constvalue() as u64;
        let zones = &mut self.reads.zones;
        if of_scan && zone_domain(domain_of(test.typid)) && cmp != SCMP_NE && zones.len() < MAX_ZONE_TESTS {
            zones.push(GpuZoneTest { slot, op: cmp, value: decode_const_datum(typid, value).1 });
        }
        let column = Expr::Column { slot, typid: test.typid, as_type };
        Ok(Some(Expr::compare(cmp, column, Expr::Const { typid, vec_type: as_type, value })))
    }
    fn compare_text(
        &mut self,
        test: &Comparison,
        cmp: c_int,
        collation: u32,
        constant: PgRef<'_, Const>,
    ) -> Result<Option<Expr>, SiftError> {
        if (cmp != SCMP_EQ && cmp != SCMP_NE)
            || self.texts.len() == GPU_MAX_TEXT_TESTS
            || collation == 0
            || !crate::common::pg_coll_det(collation)?
        {
            return Ok(None);
        }
        let (Some(text), Some(slot)) = (constant.text()?, self.slot(test.attno)) else {
            return Ok(None);
        };
        self.texts.push(DeviceTextTest { slot, negated: cmp == SCMP_NE, text });
        let column = Expr::Column { slot, typid: test.typid, as_type: SVEC_I64 };
        Ok(Some(Expr::compare(cmp, column, Expr::TextCode(self.texts.len() - 1))))
    }
    /// Adds `column = ANY (constants)`; false when the device cannot test it.
    fn add_in_list(&mut self, any: PgRef<'_, ScalarArrayOpExpr>) -> Result<bool, SiftError> {
        let Some((test, constant)) = self.operands(any.args(), any.opno()).filter(|_| any.use_or()) else {
            return Ok(false);
        };
        if self.cmp_of(&test)? != SCMP_EQ {
            return Ok(false);
        }
        let Some((element, values)) = constant.elements()? else {
            return Ok(false);
        };
        let Some(values) = values.into_iter().collect::<Option<Vec<_>>>() else {
            return Ok(false);
        };
        if values.is_empty() || !in_list_domain_ok(test.typid, element, self.reads.lists.len()) {
            return Ok(false);
        }
        let Some(slot) = self.slot(test.attno) else {
            return Ok(false);
        };
        let values = values.into_iter().map(|value| decode_const_datum(element, value as u64).1).collect();
        self.reads.lists.push(GpuInList { slot, values });
        Ok(true)
    }
    fn null_test(&mut self, test: PgRef<'_, NullTest>) -> Option<Expr> {
        let var = test.arg()?.cast::<Var>()?;
        let (attno, typid) = (self.attno(var)?, var.vartype());
        let kind = if test.nulltesttype() == NullTestType::IS_NULL { SVX_IS_NULL } else { SVX_IS_NOT_NULL };
        Some(Expr::Unary { kind, arg: Box::new(self.column(attno, typid, vec_type_of(typid))?) })
    }
    /// All of `quals` in one test, without the lists that a scan adds to its columns; `None` when the device cannot test one.
    fn conjunction(&mut self, quals: PgListRef<'_, Node>, of_scan: bool) -> Result<Option<Vec<Expr>>, SiftError> {
        let mut tests = Vec::with_capacity(quals.len());
        for qual in quals {
            let Some(qual) = qual else {
                return Ok(None);
            };
            if let Some(any) = qual.cast::<ScalarArrayOpExpr>() {
                if !of_scan || !self.add_in_list(any)? {
                    return Ok(None);
                }
                continue;
            }
            let test = if let Some((OperatorKind::Call, op)) = qual.operator() {
                self.compare(op, of_scan)?
            } else {
                qual.cast::<NullTest>().and_then(|test| self.null_test(test))
            };
            let Some(test) = test else {
                return Ok(None);
            };
            tests.push(test);
        }
        Ok(Some(tests))
    }
    /// The filter of the scan; the outer `None` when the device cannot run it.
    fn scan_filter(&mut self, quals: PgListRef<'_, Node>) -> Result<Option<Option<DeviceFilter>>, SiftError> {
        let Some(tests) = self.conjunction(quals, true)? else {
            return Ok(None);
        };
        let Some(test) = all_of(tests) else {
            return Ok(Some(None));
        };
        let program = test.compile(&vec![0; self.texts.len()]);
        Ok(program.map(|program| Some(DeviceFilter { test, program })))
    }
    fn finish(self, filter: Option<DeviceFilter>, output: Output, est_groups: f64) -> DeviceQuery<'a> {
        let Self { reads, format, texts, .. } = self;
        DeviceQuery { reads, filter, texts, output, live_rows: format.live_rows, est_groups }
    }
}
fn all_of(tests: Vec<Expr>) -> Option<Expr> {
    tests.into_iter().reduce(|a, b| Expr::binary(SVX_AND, SVEC_BOOL, a, b))
}
/// The start of the bucket of `stride` microseconds that holds the value of a column.
fn bucket(column: Expr, base: i64, stride: i64) -> Expr {
    let ints = |kind, a, b| Expr::binary(kind, SVEC_I64, a, b);
    let number = ints(SVX_DIV, ints(SVX_SUB, column, Expr::int8(base)), Expr::int8(stride));
    ints(SVX_ADD, ints(SVX_MUL, number, Expr::int8(stride)), Expr::int8(base))
}
fn device_topk(
    spec: &CSiftAggSpec,
    keys: &[CSiftAggCol],
    calls: &[CSiftAggCall],
    having: bool,
) -> Result<SiftVkTopk, SiftError> {
    let mut items = Vec::with_capacity(2);
    for item in &spec.topk_item[..spec.ntopk.clamp(0, 2) as usize] {
        let call = usize::try_from(item.pos - spec.keys.count()).ok().and_then(|at| calls.get(at));
        let key = usize::try_from(item.pos).ok().and_then(|at| keys.get(at));
        items.push(TopkItemInput {
            pos: item.pos,
            agg_kind: call.map_or(0, |call| call.kind),
            key_is_text: key.is_some_and(|key| agg_class_of(key.typid) == SAGG_C_TEXT),
            sorts_by_bytes: operator::sorts_by_bytes(item.collid)?,
            descending: operator::descending(item.sortop)?,
            nulls_first: item.nulls_first,
        });
    }
    let topk = build_device_topk(having, spec.topk, spec.ntopk, spec.keys.count(), spec.calls.count(), &items);
    Ok(SiftVkTopk { k: topk.k, ncomp: topk.ncomp, comp: topk.comp, cover: topk.cover.into() })
}
/// The aggregates of a scan; `None` when their shape is not one for the device.
pub fn of_groups<'a>(
    spec: &'a CSiftAggSpec,
    heap: &'a HostRel,
    index: Option<&'a HostRel>,
    snap: &'a HostSnap,
    est_groups: f64,
    having: bool,
) -> Result<Option<DeviceQuery<'a>>, SiftError> {
    // SAFETY: the lists of a spec live as long as it.
    let (quals, filters) = unsafe {
        (PgListRef::<Node>::from_raw(spec.indexqual.cast()), PgListRef::<Node>::from_raw(spec.filter.cast()))
    };
    let (keys, calls): (&[CSiftAggCol], &[CSiftAggCall]) = (&spec.keys, &spec.calls);
    if !device_shape_ok(DeviceShapeOkArgs {
        gpu_mode: settings::mode(),
        nderive: spec.nderive,
        has_vqual: !spec.vqual.is_null(),
        nsets: spec.sets.count(),
        nfuncs: spec.funcs.count(),
        naggs: spec.calls.count(),
        has_jsonqual: !spec.jsonqual.is_null(),
        all_keys_plain: keys.iter().all(|key| key.derive == 0 && key.jleaf == 0),
        all_aggs_plain: calls.iter().all(|call| call.nxcols == 0 && call.arg.derive == 0 && call.arg.jleaf == 0),
    }) {
        return Ok(None);
    }
    let Some(mut build) = Builder::new(heap, index, snap, None)? else {
        return Ok(None);
    };
    let Some(filter) = build.scan_filter(quals)? else {
        return Ok(None);
    };
    let mut programs: Vec<Option<Box<CSiftVexprProg>>> = Vec::with_capacity(calls.len());
    for call in calls {
        let Some(at) = usize::try_from(call.fclause).ok().and_then(|clause| clause.checked_sub(1)) else {
            programs.push(None);
            continue;
        };
        let Some(quals) = filters.get(at).and_then(PgRef::list) else {
            return Ok(None);
        };
        let Some(program) = build.conjunction(quals, false)?.and_then(all_of).and_then(|test| test.compile(&[])) else {
            return Ok(None);
        };
        programs.push(Some(program));
    }
    let mut buckets = Vec::new();
    let mut key_programs: Vec<Option<Box<CSiftVexprProg>>> = keys.iter().map(|_| None).collect();
    for bin in &spec.bin[..spec.nbins.max(0) as usize] {
        let key = &keys[bin.key as usize];
        let program = bin_shift_base(bin.date_source, bin.stride_us, bin.origin).and_then(|base| {
            let column = build.column(key.attno, key.typid, SVEC_I64)?;
            bucket(column, base, bin.stride_us).compile(&[])
        });
        let (Some(program), Some(slot)) = (program, build.slot(key.attno)) else {
            return Ok(None);
        };
        key_programs[bin.key as usize] = Some(program);
        buckets.push(slot);
    }
    let mut key_list = Vec::with_capacity(keys.len());
    for (key, program) in keys.iter().zip(key_programs) {
        let Some(slot) = build.slot(key.attno) else {
            return Ok(None);
        };
        key_list.push(DeviceKey { slot, typid: key.typid, program });
    }
    let mut call_list = Vec::with_capacity(calls.len());
    for (call, filter) in calls.iter().zip(programs) {
        let slot = build.slot(call.arg.attno);
        if slot.is_none() && !matches!(call.kind, SAGG_COUNT_STAR | SAGG_STDDEV_POP) {
            return Ok(None);
        }
        call_list.push(DeviceCall { kind: call.kind, slot, filter });
    }
    let affine = key_list.first().filter(|_| spec.affine);
    let output = Output::Groups {
        affine: affine.map(|key| AffineKey { slot: key.slot, lo: spec.aff_lo, hi: spec.aff_hi }),
        keys: key_list,
        calls: call_list,
        has_sets: spec.sets.count() > 0,
        topk: device_topk(spec, keys, calls, having)?,
        buckets,
    };
    let est_groups = match spec.groups_est {
        _ if keys.is_empty() => 1.0,
        0 => est_groups,
        groups => f64::from(groups),
    };
    Ok(Some(build.finish(filter, output, est_groups)))
}
/// The first rows of an index scan in the order of one of its columns.
pub fn of_top<'a>(
    spec: &CSiftAggTopNSpec,
    input: &'a mut CSiftAggInput,
    quals: PgListRef<'_, Node>,
    heap: &'a HostRel,
    index: &'a HostRel,
    snap: &'a HostSnap,
) -> Result<Option<DeviceQuery<'a>>, SiftError> {
    let (key, order) = (&spec.key[0], &spec.order[0]);
    if settings::is_off() || !topn_shape_ok(spec.nkeys, spec.with_ties, key.typid) {
        return Ok(None);
    }
    let Some(mut build) = Builder::new(heap, Some(index), snap, Some(input))? else {
        return Ok(None);
    };
    let Some(filter) = build.scan_filter(quals)?.filter(|_| build.texts.is_empty()) else {
        return Ok(None);
    };
    let column = build.column(key.attno, key.typid, vec_type_of(key.typid));
    let Some(sort) = column.and_then(|column| column.compile(&[])) else {
        return Ok(None);
    };
    let order = TopOrder { rows: spec.rows as u32, desc: order.desc, nulls_first: order.nulls_first };
    Ok(Some(build.finish(filter, Output::Top { sort, order }, 0.0)))
}
