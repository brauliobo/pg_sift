use crate::abi::pg_req::{
    F1A_TAG_CONST as TAG_CONST, F1A_TAG_OPER_EXPR as TAG_OPER_EXPR, F1A_TAG_RELABEL as TAG_RELABEL,
    F1A_TAG_VAR as TAG_VAR,
};
use crate::abi::pg_req::{ParallelJson, ParallelPlanner};
use crate::abi::ws::{SIFT_SRC_CAL, SiftF1ScanC};
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::engine::cube_abi::{CUBE_KEYS, with_f1_rel};
use crate::engine::cube_orch::sift_rs_f1_cube_begin;
use crate::engine::cube_sinks::{rollup_coverage, sift_rs_f1_dict_count_begin, sift_rs_f1_ktab_begin};
use crate::engine::pg::cal_key::{CalendarKey, FoldArgs, SiftSrcFoldArgsC, leaf_int, leaf_plain};
use crate::engine::pg::preagg_pred::{count_clauses, count_only_reader, heap_att_leaf_impl, preds_of};
use crate::engine::preagg_orch::CubeAggregate;
use crate::engine::pred::Pred;
use crate::engine::sink;
use crate::engine::stored::{GroupTable, ScanStats};
use crate::engine::{
    F1_LIKE_PREFIX, F1P_NOTNULL, F1P_NULL, SAGG_AVG, SAGG_C_BOOL, SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_MAX, SAGG_MIN, SAGG_SUM, SCV_CODE, SCV_F64, SCV_I32,
    SCV_I64, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ, SIFT_COL_CMP_PREFIX, SIFT_LIKE_CONTAINS, SIFT_LIKE_EQUAL,
};
use crate::execution_kernels::agg_abi::{CSiftAggCall, CSiftAggScanStats, CSiftAggSpec};
use crate::host::sift_agg_class;
use crate::leaf::pg;
use crate::pagg::reader_preagg::SiftSrcPreaggC;
use crate::root::pg_callbacks::list_pair;
use crate::root::scan_sample_exports::sift_rs_eng_dc_cmp_op;
use crate::shred::sift_like_parse;
use crate::store_run::{sift_f1_att_leaf, sift_f1_reader_of};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::ptr::NonNull;
use sift_abi::HostMemCtx;
use sift_abi::handles::SiftF1UnitSink;
use sift_abi::pg::{NUMERICOID, TEXTOID};
use sift_f1_col::engine::preagg_eval::dict_count_implies;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::agg_pwt_ffi::inline_helpers::sift_collate_is_c;
use sift_pg_agg_exec::cube_approx::{sift_agg_key_cubeable, sift_agg_spec_cube_aggs};
use sift_pg_agg_exec::host::sift_agg_agg_linear;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::Node;
/// What stored groups need to know to answer a query.
pub(crate) struct CubeBinding {
    pub(crate) group: GroupTable,
    pub(crate) stats: ScanStats,
    pub(crate) cal_key: Option<CalendarKey>,
    /// The leaf of each key, -1 past the last one.
    pub(crate) key_leaf: [c_int; CUBE_KEYS],
    pub(crate) key_text: [bool; CUBE_KEYS],
    pub(crate) distinct: Option<GlobalDistinct>,
    pub(crate) aggs: Vec<CubeAggregate>,
    /// The tests that prune units, then those that have to hold for all rows of a unit.
    pub(crate) preds: Vec<Pred>,
    pub(crate) nprune: usize,
}
/// The first distinct aggregate of a query without keys.
pub(crate) struct GlobalDistinct {
    pub(crate) leaf: c_int,
    pub(crate) aggregate: usize,
    /// All distinct aggregates count this leaf.
    pub(crate) only_leaf: bool,
}
fn cube_leaf_measure(l: &SiftSrcLeafC, a: &CSiftAggCall) -> bool {
    !l.wide
        && !l.lossy
        && (l.typid != NUMERICOID || (a.kind != SAGG_COUNT_DISTINCT && l.vtype == SCV_I64 && l.scale == a.arg.scale))
}
const fn rows_as_stored(scan: &SiftF1ScanC) -> bool {
    scan.keep.is_null() && scan.bridge.is_null() && scan.ntypes <= 0 && !scan.tid_range
}
pub(super) fn layout_of<'a>(a: FoldArgs<'a>) -> Result<&'a SiftSrcLayoutC, SiftError> {
    let request = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: a.host().as_ptr(), b0: a.is_table());
    unsafe { request.try_run()?.p3.cast::<SiftSrcLayoutC>().as_ref() }
        .ok_or_else(|| SiftError::invariant("sift_f1: missing source layout"))
}
/// Binds a query to stored groups, or none when it needs the rows.
pub(crate) fn bind_cube(
    a: FoldArgs<'_>,
    scan: Option<&SiftF1ScanC>,
    cx: McxtRef<'_>,
) -> Result<Option<CubeBinding>, SiftError> {
    unsafe {
        let raw = a.raw();
        let spec = a.spec();
        if raw.emit.is_some()
            || raw.star.is_some()
            || raw.gate.is_some()
            || raw.stats.is_none()
            || spec.keys.len() > CUBE_KEYS
            || !sift_agg_spec_cube_aggs(spec, true)
            || !scan.is_none_or(rows_as_stored)
        {
            return Ok(None);
        }
        let lay = layout_of(a)?;
        let rd = sift_f1_reader_of(a.is_table());
        let caps = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: rd.cast::<c_void>().cast_mut())
            .try_run()?;
        let stored = if caps.b4 { preagg_info(a.host(), a.is_table())? } else { FromZeros::new_zeroed() };
        let (mut key_leaf, mut key_text, mut cal_key) = ([-1; CUBE_KEYS], [false; CUBE_KEYS], None);
        if spec.keys.len() == 1 && !sift_agg_key_cubeable(spec, 0) {
            let Some((key, leaf)) = CalendarKey::open(cx, spec, lay)? else { return Ok(None) };
            (key_leaf[0], cal_key) = (leaf, Some(key));
        } else {
            for (i, k) in spec.keys.iter().enumerate() {
                let Some(l) = sift_f1_att_leaf(lay, k.attno) else { return Ok(None) };
                let cls = sift_agg_class(k.typid) as u32;
                if !sift_agg_key_cubeable(spec, i as i32) || !leaf_plain(l) || cls == SAGG_C_BOOL {
                    return Ok(None);
                }
                let (text, vt) = (cls == SAGG_C_TEXT, l.vtype);
                if (text && vt != SCV_CODE) || (!text && vt != SCV_I32 && vt != SCV_I64) {
                    return Ok(None);
                }
                (key_leaf[i], key_text[i]) = (l.id, text);
            }
        }
        let _in_cx = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        let binder =
            AggregateBinder { a: raw, spec, lay, stored: &stored, key_leaf: key_leaf[0], calendar: cal_key.is_some() };
        let (mut aggs, mut distinct) = (Vec::with_capacity(spec.calls.len()), None::<GlobalDistinct>);
        for (j, call) in spec.calls.iter().enumerate() {
            let Some(aggregate) = binder.bind(call)? else { return Ok(None) };
            if spec.keys.is_empty() && aggregate.is(SAGG_COUNT_DISTINCT) {
                let leaf = aggregate.leaf;
                match &mut distinct {
                    Some(first) => first.only_leaf &= first.leaf == leaf,
                    None => distinct = Some(GlobalDistinct { leaf, aggregate: j, only_leaf: true }),
                }
            }
            aggs.push(aggregate);
        }
        let host_ref = a.host();

        let Some(mut preds) = preds_of(host_ref, lay, a.quals())? else {
            return Ok(None);
        };
        let nprune = preds.len() + spec.vqual_prune_n.max(0) as usize;
        let Some(tests) = preds_of(host_ref, lay, PgListRef::from_raw(spec.vqual.cast()))? else {
            return Ok(None);
        };
        preds.extend(tests);
        if preds.iter().skip(nprune).any(|p| p.kind != F1P_NULL && p.kind != F1P_NOTNULL) {
            return Ok(None);
        }
        let (group, stats) = (
            GroupTable::new(a.group()),
            ScanStats::new(raw.stats.ok_or_else(|| SiftError::invariant("missing aggregate scan counters"))?.as_mut()),
        );
        Ok(Some(CubeBinding { group, stats, cal_key, key_leaf, key_text, distinct, aggs, preds, nprune }))
    }
}
struct AggregateBinder<'s> {
    a: &'s SiftSrcFoldArgsC,
    spec: &'s CSiftAggSpec,
    lay: &'s SiftSrcLayoutC,
    stored: &'s SiftSrcPreaggC,
    key_leaf: c_int,
    calendar: bool,
}
impl AggregateBinder<'_> {
    /// The tests of the FILTER clause `clause`, or none when stored groups cannot answer it.
    fn filter(&self, clause: PgRef<'_, Node>) -> Result<Option<Vec<Pred>>, SiftError> {
        unsafe {
            let host = self.a.host.as_ptr();
            let clause = clause.as_ptr();
            let refused =
                pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 2, p0: clause, p1: host).try_run()?.b0;
            if refused {
                return Ok(None);
            }
            let quals =
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: host, p1: clause, b1: true).try_run()?.p2;
            preds_of(&*host.cast(), self.lay, PgListRef::from_raw(quals.cast()))
        }
    }
    /// The aggregate `call` on stored groups, or none when it needs the rows.
    fn bind(&self, call: &CSiftAggCall) -> Result<Option<CubeAggregate>, SiftError> {
        unsafe {
            let (spec, keyed) = (self.spec, !self.spec.keys.is_empty());
            let l = if call.kind == SAGG_COUNT_STAR { None } else { sift_f1_att_leaf(self.lay, call.arg.attno) };
            let cls = sift_agg_class(call.arg.typid) as u32;
            let mut aggregate = CubeAggregate {
                kind: call.kind as c_int,
                slot: -1,
                leaf: l.map_or(-1, |l| l.id),
                is_float: cls == SAGG_C_F64,
                is_text: false,
                sketch: call.kind == SAGG_GEN_PG,
                linear: None,
                filter: Vec::new(),
            };
            if aggregate.sketch {
                let stored = !keyed && l.is_some_and(|l| leaf_plain(l) && self.stored.hll[l.id as usize]);
                return Ok(stored.then_some(aggregate));
            }
            aggregate.linear = sift_agg_agg_linear(&*self.a.spec.as_ptr().cast(), call);
            if call.fclause > 0 {
                if call.kind == SAGG_COUNT_DISTINCT {
                    return Ok(None);
                }
                let Some(clause) = PgListRef::from_raw(spec.filter.cast()).get((call.fclause - 1) as usize) else {
                    return Ok(None);
                };
                let Some(filter) = self.filter(clause)? else { return Ok(None) };
                aggregate.filter = filter;
            }
            if call.kind == SAGG_COUNT_STAR {
                return Ok(Some(aggregate));
            }
            let Some(lref) = l.filter(|l| cube_leaf_measure(l, call)) else { return Ok(None) };
            if (cls == SAGG_C_F64) != (lref.vtype == SCV_F64) || (cls == SAGG_C_TEXT && lref.vtype != SCV_CODE) {
                return Ok(None);
            }
            if call.kind == SAGG_COUNT_DISTINCT {
                let counted = matches!(lref.vtype, SCV_CODE | SCV_I32 | SCV_I64);
                let of_key = lref.id == self.key_leaf && !self.calendar;
                aggregate.is_text = lref.vtype == SCV_CODE;
                return Ok((counted && (!keyed || of_key)).then_some(aggregate));
            }
            let sum = call.kind == SAGG_SUM || call.kind == SAGG_AVG;
            let extreme = call.kind == SAGG_MIN || call.kind == SAGG_MAX;
            let refused = (aggregate.linear.is_some() && !leaf_int(lref))
                || (sum && cls == SAGG_C_F64)
                || (keyed && lref.id == self.key_leaf && call.kind != SAGG_COUNT)
                || ((sum || extreme) && cls == SAGG_C_TEXT);
            Ok((!refused).then_some(aggregate))
        }
    }
}
/// The type of a leaf, 0 for a calendar leaf, and whether it is stored as texts.
pub(crate) fn leaf_type(a: FoldArgs<'_>, leaf: c_int) -> Result<(u32, bool), SiftError> {
    let lay = layout_of(a)?;
    let leaves = unsafe { opt_slice(lay.leaf, lay.nleaves.max(0) as usize) };
    let l = usize::try_from(leaf)
        .ok()
        .and_then(|i| leaves.get(i))
        .ok_or_else(|| SiftError::invariant("sift_f1: leaf index out of layout bounds"))?;
    Ok((if leaf < SIFT_SRC_CAL { l.typid } else { 0 }, l.vtype == SCV_CODE))
}
/// A comparison of a text column with a constant.
#[derive(Debug)]
pub(crate) struct TextTest {
    pub(crate) leaf: c_int,
    pub(crate) op: c_int,
    pub(crate) text: Vec<u8>,
}
pub(crate) struct DictCountBinding {
    pub(crate) group: GroupTable,
    pub(crate) stats: ScanStats,
    pub(crate) test: TextTest,
}
fn text_test_of(
    host: &sift_abi::HostRel,
    lay: &SiftSrcLayoutC,
    clause: PgRef<'_, Node>,
) -> Result<Option<TextTest>, SiftError> {
    unsafe {
        let ni = pg::inspect_node(Some(clause)).unwrap_or_default();
        if ni.0 != TAG_OPER_EXPR || ni.args().len() != 2 {
            return Ok(None);
        }
        let (a0, a1) = list_pair(ni.args());
        let mut vi = pg::inspect_node(a0).unwrap_or_default();
        if vi.0 == TAG_RELABEL && vi.1 == TEXTOID {
            vi = pg::inspect_node(vi.3).unwrap_or_default();
        }
        let ki = pg::inspect_node(a1).unwrap_or_default();
        if vi.0 != TAG_VAR
            || vi.7 != 1
            || vi.9 != 0
            || vi.8 <= 0
            || vi.1 != TEXTOID
            || ki.0 != TAG_CONST
            || ki.4
            || ki.1 != TEXTOID
            || ni.2 == 0
            || !ni.5
        {
            return Ok(None);
        }
        let leaf = heap_att_leaf_impl(host, lay, vi.8)?;
        let Some(leaf) = leaf.filter(|l| !l.wide && !l.lossy && !l.astext && l.vtype == SCV_CODE) else {
            return Ok(None);
        };
        let (data, len) = pg::scan_datum_get_text_pp(ki.6)?;
        let constant = opt_slice(data.cast::<u8>(), len as usize);
        let ropc = sift_pg_base::pg::pg_try_call(|| sift_pg_agg_exec::abi::pg_sys::get_opname(ni.1))?;
        let is_like = !ropc.is_null() && core::ffi::CStr::from_ptr(ropc.cast()).to_bytes() == b"~~";
        let (op, text) = if is_like {
            let (mut literal, mut kept) = (vec![0u8; constant.len() + 1], 0);
            let shape = sift_like_parse(data.cast(), len, literal.as_mut_ptr(), &mut kept);
            literal.truncate(kept as usize);
            let op = match shape as u32 {
                F1_LIKE_PREFIX => SIFT_COL_CMP_PREFIX as c_int,
                SIFT_LIKE_EQUAL => SIFT_COL_CMP_EQ as c_int,
                SIFT_LIKE_CONTAINS => SIFT_COL_CMP_CONTAINS as c_int,
                _ => 0,
            };
            (op, literal)
        } else {
            (
                sift_rs_eng_dc_cmp_op(
                    (!ropc.is_null()).then(|| core::ffi::CStr::from_ptr(ropc.cast())),
                    sift_collate_is_c(ni.2),
                ),
                constant.to_vec(),
            )
        };
        Ok((op != 0).then(|| TextTest { leaf: leaf.id, op, text }))
    }
}
/// Binds a count of the rows that one text test lets through, or none when the query asks for more.
pub(crate) fn bind_dict_count(
    a: FoldArgs<'_>,
    scan: Option<&SiftF1ScanC>,
    cx: McxtRef<'_>,
) -> Result<Option<DictCountBinding>, SiftError> {
    unsafe {
        let Some(rd) = count_only_reader(a, scan) else { return Ok(None) };
        if !pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: ptr::from_ref(rd.ops()).cast_mut())
            .try_run()?
            .b2
        {
            return Ok(None);
        }
        let _in_cx = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        let mut clauses = count_clauses(a);
        let Some(Some(first)) = clauses.next() else { return Ok(None) };
        let lay = layout_of(a)?;
        let Some(test) = text_test_of(a.host(), lay, first)? else { return Ok(None) };
        for clause in clauses {
            let Some(clause) = clause else { return Ok(None) };
            let implied = text_test_of(a.host(), lay, clause)?
                .is_some_and(|o| dict_count_implies(test.leaf, test.op, &test.text, o.leaf, o.op, &o.text));
            if !implied {
                return Ok(None);
            }
        }
        let (group, stats) = (
            GroupTable::new(a.group()),
            ScanStats::new(
                a.raw().stats.ok_or_else(|| SiftError::invariant("missing aggregate scan counters"))?.as_mut(),
            ),
        );
        Ok(Some(DictCountBinding { group, stats, test }))
    }
}
/* ---- Public C sink constructors & `f1_preagg_ops` callbacks ---- */
pub unsafe extern "C" fn sift_f1_cube_begin(
    a: *const SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
    cx: *mut HostMemCtx,
) -> *mut SiftF1UnitSink {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::result(|| {
            out = sift_rs_f1_cube_begin(FoldArgs::from_raw(&*a), scan.as_ref(), cx.as_ref())?
                .map_or(ptr::null_mut(), ptr::from_mut);
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_f1_cube_set_group(sink: *mut SiftF1UnitSink, g: *mut sift_abi::handles::SiftAggGroup) {
    unsafe {
        if let Some(cube) = sink.as_mut().and_then(|sink| sink::from_handle(sink).cube()) {
            cube.set_group(GroupTable::new(g.as_ref()));
        }
    }
}
pub unsafe extern "C" fn sift_f1_sinks_begin(
    a: *const SiftSrcFoldArgsC,
    scan: *const SiftF1ScanC,
    cx: *mut HostMemCtx,
) -> *mut SiftF1UnitSink {
    unsafe {
        let (a_raw, scan, cx) = (&*a, scan.as_ref(), &*cx);
        let args = FoldArgs::from_raw(a_raw);
        pg_global::result_out(ptr::null_mut(), |out| {
            let mut next = sift_rs_f1_cube_begin(args, scan, Some(cx))?;
            if let Some(cube) = next {
                let rd = sift_f1_reader_of(a_raw.is_table);
                let caps =
                    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 14, p0: rd.cast::<c_void>().cast_mut())
                        .try_run()?;
                next = Some(sift_rs_f1_ktab_begin(
                    ScanStats::new(
                        a_raw.stats.ok_or_else(|| SiftError::invariant("missing aggregate scan counters"))?.as_mut(),
                    ),
                    cx,
                    cube,
                    caps.b1,
                )?);
            }
            let next = sift_rs_f1_dict_count_begin(args, scan, cx, next)?;
            *out = super::pagg_rc::range_count_begin(args, scan, cx, next)?.map_or(ptr::null_mut(), ptr::from_mut);
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_f1_pa_keeps_cubes(relid: u32, is_table: bool) -> bool {
    let mut out = false;
    unsafe {
        pg_global::result(|| {
            let pa = with_f1_rel(relid, is_table, |rel| preagg_info(rel, is_table))?;
            out = pa.aggs && pa.ndims > 0;
            Ok(())
        });
    }
    out
}
pub extern "C" fn sift_rs_f1_pa_answered(
    relid: u32,
    is_table: bool,
    spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
    quals: Option<PgRef<'_, sift_abi::PgList>>,
) -> f64 {
    if is_table {
        return 0.0;
    }
    let Some(spec) = spec else { return 0.0 };
    let mut out = 0.0;
    unsafe {
        pg_global::result(|| {
            let res = with_f1_rel(relid, is_table, |rel| -> Result<f64, SiftError> {
                let mut stats: CSiftAggScanStats = FromZeros::new_zeroed();
                let a = SiftSrcFoldArgsC {
                    spec: NonNull::from(&*spec.as_ptr().cast::<CSiftAggSpec>()),
                    group: None,
                    stats: Some(NonNull::from(&mut stats)),
                    star: None,
                    rows: None,
                    gate: None,
                    emit: None,
                    emit_arg: None,
                    host: NonNull::from(rel),
                    is_table,
                    quals: quals.and_then(|q| NonNull::new(q.as_ptr())),
                    estate: None,
                };
                let sink = sift_rs_f1_cube_begin(
                    FoldArgs::from_raw(&a),
                    None,
                    crate::pg::mcxt_current().cast::<sift_abi::HostMemCtx>().as_ref(),
                )?;
                let cov = match sink.and_then(|sink| sink::from_handle(sink).cube()) {
                    Some(cube) => rollup_coverage(cube, &preagg_info(rel, is_table)?, rel)?,
                    None => 0.0,
                };
                let mut st: SiftSrcStatsC = FromZeros::new_zeroed();
                if cov > 0.0 {
                    let _rst = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: rel.as_ptr(), p3: ptr::from_mut(&mut st), b0: is_table).try_run()?;
                }
                Ok((st.exact_frac + cov - 1.0).max(0.0))
            });
            out = res?;
            Ok(())
        });
    }
    out
}
pub extern "C" fn sift_rs_f1_pa_stored_share(spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>) -> f64 {
    let Some(spec) = spec else { return 0.0 };
    let s = unsafe { &*spec.as_ptr().cast::<CSiftAggSpec>() };
    sift_rs_f1_pa_answered(s.relid, s.is_table, Some(spec), None)
}
pub(crate) fn preagg_info(rel: &sift_abi::HostRel, is_table: bool) -> Result<SiftSrcPreaggC, SiftError> {
    let mut pa: SiftSrcPreaggC = FromZeros::new_zeroed();
    let _rpa = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 3, p0: rel.as_ptr(), p3: ptr::from_mut(&mut pa), b0: is_table)
            .try_run()?
    };
    Ok(pa)
}
