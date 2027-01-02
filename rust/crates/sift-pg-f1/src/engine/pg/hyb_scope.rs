use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootDescriptor, RootFormat};
use crate::abi::src::{SiftAggInColC, SiftAggInputC, SiftVecC};
use crate::abi::ws::{SIFT_AGG_SCORE_ATTNO, SiftAggBatchC, SiftF1RelC};
use crate::conn::decl::sift_conn_integer_type;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::engine::HybridScan;
use crate::engine::cube_abi::with_f1_rel;
use crate::engine::misc_driver::{
    HybFoldState, SiftAggFoldColC, SiftScopePairC, sift_rs_f1_hyb_fold_begin, sift_rs_f1_hybrid_scan,
    sift_rs_f1_scope_key_members,
};
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::pg::gorder::SiftStoreQualsC;
use crate::engine::{SAGG_C_F64, SAGG_C_NONE, SAGG_C_TEXT, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use crate::host::{sift_agg_class, sift_scope_key_code, sift_scope_key_datum};
use crate::leaf::pg;
use crate::leaf::scope_pairs;
use crate::root::pg_callbacks::{palloc_cur, rel_meta_info};
use crate::store_run::{att_typid_impl, sift_f1_att_leaf};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::handles::SiftSrcFold;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::CSiftAggScanStats;
use sift_pg_base::abi::consts::RELKIND_INDEX;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg_leaf;
use sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_vec;
#[repr(C)]
struct SiftScopeSpecHeadC {
    key_name: core::ptr::NonNull<core::ffi::c_char>,
    fk: Option<core::ptr::NonNull<core::ffi::c_char>>,
}
#[repr(C)]
struct SiftScopeSpecsHeadC {
    n: c_int,
    s: [Option<core::ptr::NonNull<SiftScopeSpecHeadC>>; crate::abi::bm::SIFT_SCOPE_MAX],
}
fn hyb_vtype(cls: c_int) -> c_int {
    let cu = cls as u32;
    (if cu == SAGG_C_F64 {
        SVEC_F64
    } else if cu == SAGG_C_TEXT {
        SVEC_STRVIEW
    } else {
        SVEC_I64
    }) as c_int
}
/// A leaf that a hybrid scan returns, and its column in the batches of the source when that has one.
#[derive(Copy, Clone, Debug)]
pub(crate) struct HybridColumn {
    pub(crate) leaf: c_int,
    pub(crate) slot: Option<usize>,
}
/// The stored rows of a hybrid scan.
#[derive(Debug)]
pub(crate) struct HybridSource<'a> {
    source: Option<PgRef<'a, sift_abi::handles::SiftAggSource>>,
    relation: PgRef<'a, SiftF1RelC>,
    bridge: Option<PgRef<'a, sift_pg_base::abi::engine::SiftTidBridge>>,
    hot: Option<PgRef<'a, sift_abi::handles::SiftTombLog>>,
    /// The scan leaves tests to the heap row, so it may still refuse what the source returns.
    pub(crate) heap_decides: bool,
    pub(crate) columns: Vec<HybridColumn>,
}
/// Rows of a source; what it borrows is valid until the next one.
#[derive(Debug)]
pub(crate) struct HybridBatch<'a> {
    pub(crate) n: usize,
    pub(crate) mask: Option<&'a [u64]>,
    /// The address of each row in the heap, of the root of its update chain.
    pub(crate) rows: &'a [u64],
    pub(crate) columns: &'a [SiftVecC],
}
impl<'a> HybridSource<'a> {
    /// # Safety
    /// `s` is a live hybrid scan, and `cx`, the current context, outlives the source.
    pub(crate) fn open(s: &'a HybridScan, cx: McxtRef<'a>) -> Result<Self, SiftError> {
        unsafe {
            let is_table = s.index.is_null();
            let host = if is_table { s.heap } else { s.index };
            let hm = rel_meta_info(&*host)?;
            let relation = palloc_cur(size_of::<SiftF1RelC>(), true)?.as_mut_ptr().cast::<SiftF1RelC>();
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 2, p0: relation, u32s_0: hm.oid, b0: true, b1: is_table)
                .try_run()?;
            let rel = (*relation).rel;
            let lay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel, b0: is_table)
                .try_run()?
                .p3
                .cast::<SiftSrcLayoutC>();
            let input = palloc_cur(size_of::<SiftAggInputC>(), true)?.as_mut_ptr().cast::<SiftAggInputC>();
            let quals = palloc_cur(crate::consts::SIFT_AGG_VEXPR_BYTES, true)?.as_mut_ptr().cast::<u8>();
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: input, p1: host, b0: is_table, b1: !is_table)
                .try_run()?;
            let hot = if is_table {
                pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 22, p0: rel, b0: true).try_run()?.p2
            } else {
                ptr::null_mut()
            };
            let ops =
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 0, u32s_0: hm.oid, b0: is_table).try_run()?.p2;
            let mut columns = Vec::new();
            for &leaf in opt_slice(s.leaves, s.nleaves.max(0) as usize) {
                let att = (*(*lay).leaf.add(leaf as usize)).attno;
                let typid = att_typid_impl(&*lay, att)?;
                let cls = sift_agg_class(typid);
                let stored = cls as u32 != SAGG_C_NONE
                    && pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 23, p0: ops, u32s_0: hm.oid, b1: true, b2: is_table, i32s_3: att, i32s_4: cls).try_run()?.b0;
                let slot = stored.then(|| input_column(&mut *input, att, typid, hyb_vtype(cls)));
                columns.push(HybridColumn { leaf, slot });
            }
            let store = s.quals.cast::<SiftStoreQualsC>().as_ref();
            let clauses = if is_table {
                store.and_then(|q| q.clauses).map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr)
            } else {
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: s.index, p1: s.keys, i32s_3: s.nkeys, b0: true)
                    .try_run()?
                    .p2
                    .cast()
            };
            let estate = store.and_then(|q| q.estate).map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr);
            if !estate.is_null() {
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: input, p1: estate).try_run()?;
            }
            let in_source = !clauses.is_null()
                && pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 4, p0: cx.as_ptr(), p1: clauses, p2: estate, p3: input, p4: quals)
                    .try_run()?
                    .b0;
            let quals = if in_source { quals } else { ptr::null_mut() };
            let source =
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: cx.as_ptr(), p1: s.snap, p2: input, p3: quals)
                    .try_run()?
                    .p2
                    .cast();
            let heap_decides = s.n_ext_preds > 0 || (!clauses.is_null() && !in_source);
            Ok(Self {
                source: PgRef::from_raw(source),
                relation: PgRef::from_raw(relation).ok_or_else(|| SiftError::invariant("missing hybrid relation"))?,
                bridge: PgRef::from_raw(s.bridge),
                hot: PgRef::from_raw(hot.cast()),
                heap_decides,
                columns,
            })
        }
    }
    /// The next rows. `roots` takes their addresses, and lent to one batch it keeps the source from reading another.
    pub(crate) fn next<'b>(&'b self, roots: &'b mut [u64; SIFT_VEC_LEN]) -> Result<Option<HybridBatch<'b>>, SiftError> {
        let mut b: SiftAggBatchC = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut r = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: self.source.as_ptr(), p1: ptr::from_mut(&mut b), b0: true);
        unsafe {
            r.try_call()?;
            if !r.b1 {
                return Ok(None);
            }
            let n = usize::from(b.n);
            let mut tags = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 22, p0: self.hot.as_ptr(), p1: b.tag.cast_mut(), i32s_3: c_int::from(b.n), p3: roots.as_mut_ptr(), b1: true);
            tags.try_call()?;
            let columns = self.columns.iter().filter_map(|column| column.slot).max().map_or(0, |last| last + 1);
            let vectors: *const SiftVecC = b.col.cast();
            Ok(Some(HybridBatch {
                n,
                mask: (!b.mask.is_null()).then(|| opt_slice(b.mask, n.div_ceil(64))),
                rows: opt_slice(tags.p2.cast(), n),
                columns: opt_slice(vectors, columns),
            }))
        }
    }
    /// The number of live rows that the bridge keeps, with their bits and scores, or none without a bridge.
    pub(crate) fn bridge_probe(
        &self,
        batch: &HybridBatch<'_>,
        live: &[u64; SIFT_VEC_WORDS],
        kept: &mut [u64; SIFT_VEC_WORDS],
        score: &mut [f32; SIFT_VEC_LEN],
    ) -> Option<usize> {
        let bridge = self.bridge?;
        let (rows, n) = (batch.rows.as_ptr(), batch.n as c_int);
        let (live, kept, score) = (live.as_ptr(), kept.as_mut_ptr(), score.as_mut_ptr());
        Some(unsafe { sift_tidbridge_probe_vec(bridge.as_ptr().cast(), rows, live, n, kept, score) }.max(0) as usize)
    }
    pub(crate) fn close(self) -> Result<(), SiftError> {
        if self.source.is_some() {
            super::cube_rd::run_json(
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: self.source.as_ptr(), b1: true),
            )?;
        }
        super::cube_rd::run_planner(
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 2, p0: self.relation.as_ptr(), b0: false),
        )
        .map(drop)
    }
}
/// The column of `att` in an input, added when it is not there yet.
fn input_column(input: &mut SiftAggInputC, att: c_int, typid: u32, kind: c_int) -> usize {
    let used = input.ncols as usize;
    if let Some(at) = input.col[..used].iter().position(|column| c_int::from(column.attno) == att) {
        return at;
    }
    input.col[used] =
        SiftAggInColC { attno: att as i16, typid, r#type: kind, ..sift_pg_base::zero::FromZeros::new_zeroed() };
    input.ncols += 1;
    used
}
/// The fold of an aggregate that takes rows, not stored groups.
#[derive(Debug)]
pub(crate) struct RowFold {
    fold: core::ptr::NonNull<SiftSrcFold>,
    stats: crate::engine::stored::ScanStats,
}
impl RowFold {
    /// Adds the rows of `mask`: a vector for each input column, and the address of each row.
    pub(crate) fn add(
        &mut self,
        columns: &mut [SiftVecC],
        mask: &[u64],
        tags: &[u64],
        n: usize,
    ) -> Result<(), SiftError> {
        let mut b = SiftAggBatchC::default();
        (b.n, b.col) = (n as u16, columns.as_mut_ptr().cast());
        (b.mask, b.tag) = (mask.as_ptr(), tags.as_ptr());
        self.stats.add(|s| s.rows += n as u64);
        super::cube_rd::run_json(
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 2, p0: self.fold.as_ptr(), p1: ptr::from_mut(&mut b), b0: false),
        )
        .map(drop)
    }
}
/// An input column of a fold.
#[derive(Copy, Clone, Debug)]
pub(crate) struct FoldInput {
    pub(crate) attno: c_int,
    /// Its leaf, -1 for the score of a row.
    pub(crate) leaf: c_int,
    pub(crate) stored_scale: c_int,
    pub(crate) kind: c_int,
    pub(crate) typid: u32,
    /// What the scan has to bring for it.
    pub(crate) wanted: Option<SiftAggFoldColC>,
}
/// Opens the fold of `spec` with its input columns.
///
/// # Safety
/// The pointers are those of a live aggregate over `heap` or `index`, and outlive the fold; `cx` does too.
pub(crate) fn open_row_fold(
    spec: &sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    g: &mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    heap: &HostRel,
    index: Option<&HostRel>,
    stats: &mut CSiftAggScanStats,
    cx: McxtRef<'_>,
) -> Result<(RowFold, Vec<FoldInput>), SiftError> {
    unsafe {
        let is_table = index.is_none();
        let host = index.unwrap_or(heap);
        let hm = rel_meta_info(host)?;
        with_f1_rel(hm.oid, is_table, |rel| {
            let lay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.as_ptr(), b0: is_table)
                .try_run()?
                .p3
                .cast::<SiftSrcLayoutC>();
            let mut a = SiftSrcFoldArgsC {
                spec: NonNull::from(spec),
                group: Some(NonNull::from(g).cast()),
                stats: Some(NonNull::from(stats)),
                star: None,
                rows: None,
                gate: None,
                emit: None,
                emit_arg: None,
                host: NonNull::from(host),
                is_table,
                quals: None,
                estate: None,
            };
            let fold = core::ptr::NonNull::from(create_fold(cx, c"sift f1 fold", &mut a)?);
            let rin = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: fold.as_ptr()).try_run()?;
            let input = &*rin.p2.cast::<SiftAggInputC>();
            let mut inputs = Vec::with_capacity(input.ncols as usize);
            for c in &input.col[..input.ncols as usize] {
                let (attno, kind, typid) = (c_int::from(c.attno), c.r#type, c.typid);
                if attno == SIFT_AGG_SCORE_ATTNO {
                    inputs.push(FoldInput { attno, leaf: -1, stored_scale: 0, kind, typid, wanted: None });
                    continue;
                }
                let Some(leaf) = sift_f1_att_leaf(&*lay, attno) else {
                    return Err(SiftError::invariant(format!(
                        "the aggregate over the rows of relation {} reads attribute {attno}, which no leaf of its layout holds",
                        hm.oid
                    )));
                };
                let cls = sift_agg_class(typid) as u32;
                let wanted = Some(SiftAggFoldColC { attno, leaf: leaf.id, cls, scale: c_int::from(c.scale) });
                inputs.push(FoldInput { attno, leaf: leaf.id, stored_scale: leaf.scale, kind, typid, wanted });
            }
            Ok((
                RowFold {
                    fold,
                    stats: crate::engine::stored::ScanStats::new(
                        a.stats.ok_or_else(|| SiftError::invariant("missing aggregate scan counters"))?.as_mut(),
                    ),
                },
                inputs,
            ))
        })
    }
}
/// The numeric `x / 10^scale` in the current context.
pub(crate) fn scaled_numeric(x: i64, scale: c_int) -> Result<usize, SiftError> {
    Ok(super::cube_rd::run_json(pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 6, i64s_0: x, i32s_3: scale))?
        .u64s_0 as usize)
}
/* ---- `f1_hybrid_ops` vtable callbacks ---- */
pub extern "C" fn sift_rs_f1_hyb_scan_entry(
    s: &HybridScan,
    sink: sift_pg_agg_exec::abi::spec::SiftHybridSink,
    arg: Option<PgRef<'_, c_void>>,
) {
    let arg = arg.map_or(ptr::null_mut(), PgRef::as_ptr);
    crate::common::rel_result(None, || {
        sift_rs_f1_hybrid_scan(s, |batch| {
            let batch = ptr::from_ref(batch).cast_mut();
            super::cube_rd::run_json(
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 6, p0: sink as *mut (), p1: arg, p2: batch),
            )
            .map(drop)
        })
    });
}
pub extern "C" fn sift_rs_f1_hyb_survey_entry(s: Option<&HybridScan>) -> u64 {
    let Some(s) = s else { return 1 };
    let mut out = 1u64;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let is_t = s.index.is_null();
            let host = if is_t { s.heap } else { s.index };
            let hm = rel_meta_info(&*host)?;
            let st = with_f1_rel(hm.oid, is_t, |rel| {
                let mut st: SiftSrcStatsC = sift_pg_base::zero::FromZeros::new_zeroed();
                let _rst = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: rel.as_ptr(), p3: ptr::from_mut(&mut st), b0: is_t).try_run()?;
                Ok(st)
            })?;
            out = (st.nrows as u64 / SIFT_GRANULE_ROWS as u64).max(1);
            Ok(())
        });
    }
    out
}
pub extern "C" fn sift_rs_f1_hyb_table_has_preds(q: Option<PgRef<'_, sift_abi::handles::SiftStoreQuals>>) -> bool {
    q.is_some_and(|q| unsafe { (*q.as_ptr().cast::<SiftStoreQualsC>()).clauses.is_some() })
}
pub extern "C" fn sift_rs_f1_hyb_fold_begin_entry(
    spec: &sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    g: &mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    heap: &HostRel,
    index: Option<&HostRel>,
    _snap: Option<&sift_abi::HostSnap>,
    stats: &mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    recheck: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    recheck_arg: Option<PgRef<'_, c_void>>,
) -> *mut sift_abi::handles::SiftAggScan {
    let recheck_arg = recheck_arg.map_or(ptr::null_mut(), PgRef::as_ptr);
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |out| {
            let check = recheck.map(|f| Box::new(move |tag| f(recheck_arg, tag)) as Box<dyn FnMut(u64) -> bool>);
            let state = sift_rs_f1_hyb_fold_begin(
                sift_pg_base::pg::context(crate::pg::mcxt_current()),
                spec,
                g,
                heap,
                index,
                stats,
                check,
            )?;
            *out = Box::into_raw(state).cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_batch_entry(
    f: *mut sift_abi::handles::SiftAggScan,
    tid: *const u64,
    live: *const u64,
    maybe: *const u64,
    views: *const c_void,
    score: *const f32,
    total: c_int,
    _vm_trusted: sift_pg_agg_exec::abi::spec::HybridTrusted,
    _vm_arg: *mut c_void,
) {
    unsafe {
        let state = &mut *f.cast::<HybFoldState<'_>>();
        let n = total.max(0) as usize;
        let words = n.div_ceil(64);
        pg_result(ptr::null_mut(), || {
            state.batch(
                opt_slice(tid, n),
                opt_slice(live, words),
                (!maybe.is_null()).then(|| opt_slice(maybe, words)),
                opt_slice(views.cast(), state.leaves()),
                opt_slice(score, n),
            )
        });
    }
}
pub extern "C" fn sift_rs_f1_hyb_fold_end_entry(f: Option<PgRef<'_, sift_abi::handles::SiftAggScan>>) {
    if let Some(f) = f {
        unsafe {
            drop(sift_pg_base::guard::take_raw_box(f.as_ptr().cast::<HybFoldState<'_>>()));
        }
    }
}
/* ---- Scope helpers & `sift_f1_scope_ops` callbacks ---- */
pub(crate) fn scope_key_code(typid: u32, d: usize) -> i64 {
    unsafe { sift_scope_key_code(typid, d) }
}
pub(crate) fn scope_key_datum(typid: u32, code: i64) -> usize {
    unsafe { sift_scope_key_datum(typid, code) }
}
/// The pairs of the keys `codes` in the scope `ord`, sorted by member, in the current context.
///
/// # Safety
/// The relations are open, `rel` has the scope, and `snap` is a live snapshot.
pub(crate) fn scope_key_pairs<'a>(
    heap: &HostRel,
    rel: &'a HostRel,
    ord: c_int,
    snap: Option<&sift_abi::HostSnap>,
    codes: &[i64],
) -> Result<&'a [SiftScopePairC], SiftError> {
    unsafe {
        let specs = &*pg::scan_scope_specs(rel.as_ptr())?.cast::<SiftScopeSpecsHeadC>();
        let key =
            specs.s[ord as usize].ok_or_else(|| SiftError::invariant("missing scope key"))?.as_ref().key_name.as_ptr();
        let pairs =
            scope_pairs::scope_key_pairs(heap, rel, Some(core::ffi::CStr::from_ptr(key)), None, snap, Some(codes))?;
        Ok(sift_pg_base::pg::McxtOps::alloc_slice(sift_pg_base::pg::context(ptr::null_mut()), &pairs)?)
    }
}
pub extern "C" fn sift_rs_f1_scp_readable(rel: Option<&HostRel>) -> bool {
    let Some(rel) = rel else { return false };
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let rm = rel_meta_info(rel)?;
            if rm.relkind as u32 == RELKIND_INDEX {
                let rsp = pg::scan_scope_specs(rel.as_ptr())?;
                out = !rsp.is_null();
            }
            Ok(())
        });
    }
    out
}
pub extern "C" fn sift_rs_f1_scp_count(rel: Option<&HostRel>) -> c_int {
    let Some(rel) = rel else { return 0 };
    let mut out = 0;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let rsp = pg::scan_scope_specs(rel.as_ptr())?;
            out = (*rsp.cast::<SiftScopeSpecsHeadC>()).n;
            Ok(())
        });
    }
    out
}
unsafe extern "C" {
    fn sift_f1_scope_layout_init(out: *mut c_void, member_col: c_int);
}
pub extern "C" fn f1_scope_layout(rel: Option<&HostRel>, ord: c_int, out: Option<PgRef<'_, c_void>>) -> bool {
    let (Some(rel), Some(out)) = (rel, out) else { return false };
    let mut col = 0;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let rm = rel_meta_info(rel)?;
            let rsp = pg::scan_scope_specs(rel.as_ptr())?;
            let sp = &*rsp.cast::<SiftScopeSpecsHeadC>();
            let fk_nm =
                sp.s.get(ord as usize)
                    .copied()
                    .flatten()
                    .ok_or_else(|| SiftError::invariant("missing scope member"))?
                    .as_ref()
                    .fk
                    .map_or(ptr::null_mut(), core::ptr::NonNull::as_ptr);
            let mut ran = pg_leaf!(RootFormat; i32s_0: 10, u32s_0: rm.indrelid, p0: fk_nm);
            ran.try_call()?;
            let fk = ran.i32s_2 as i16;
            for (i, &att) in rm.indkey.iter().take(rm.natts as usize).enumerate() {
                if att == fk {
                    let rtd = pg_leaf!(RootDescriptor; i32s_0: (i + 1) as i32, p0: rel.as_ptr()).try_run()?;
                    col = if sift_conn_integer_type(rtd.u32s_0) { (i + 1) as c_int } else { 0 };
                    break;
                }
            }
            Ok(())
        });
        sift_f1_scope_layout_init(out.as_ptr(), col);
    }
    col > 0
}
pub extern "C" fn sift_rs_f1_scp_key_codes(kt: u32, t: u32) -> bool {
    sift_conn_integer_type(kt) && sift_conn_integer_type(t)
}
pub unsafe extern "C" fn sift_rs_f1_scp_key_members_entry(
    heap: *mut HostRel,
    rel: *mut HostRel,
    ord: c_int,
    snap: *mut sift_abi::HostSnap,
    kt: u32,
    ks: *const usize,
    nk: c_int,
    mt: u32,
    _q: *const sift_pg_base::sys::pg::ScanKeyData,
    _nq: c_int,
    _cx: *mut HostMemCtx,
    bk: bool,
    out: *mut sift_abi::handles::SiftScopeMembers,
    rt: *mut *const sift_abi::handles::SiftScopeRouter,
) {
    unsafe {
        pg_result(rel, || {
            let keys = opt_slice(ks, nk.max(0) as usize);
            let slots = if bk { keys.len() } else { 1 };
            opt_slice_mut(rt, slots).fill(ptr::null());
            sift_rs_f1_scope_key_members(
                &*heap,
                &*rel,
                ord,
                snap.cast::<sift_abi::HostSnap>().as_ref(),
                kt,
                keys,
                mt,
                bk,
                opt_slice_mut(out.cast(), slots),
            )
        });
    }
}
pub(super) fn create_fold<'a>(
    cx: McxtRef<'a>,
    name: &'static core::ffi::CStr,
    a: &mut SiftSrcFoldArgsC,
) -> Result<&'a SiftSrcFold, SiftError> {
    unsafe {
        let rfcx = crate::root::pg_callbacks::mcxt_create_mem(sift_pg_base::pg::context(cx.as_ptr()), name)?.into_raw();
        let mut rfn = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 0, p0: ptr::from_mut(a), p1: rfcx);
        rfn.try_call()?;
        Ok(&*rfn.p2.cast())
    }
}
