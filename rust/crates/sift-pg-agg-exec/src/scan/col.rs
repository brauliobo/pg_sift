use crate::abi::pg_leaves::c_try;
use crate::abi::vec::CSiftBatchSel;
use crate::c::sift_host_free;
use crate::common::{pg_alloc_in, pg_run_void};
use crate::host::{sift_agg_input_holds, sift_agg_source_usable, sift_rs_col_scan_opfamily_clause};
use crate::scan::direct::{
    ScanVectors, alloc_column_sources, bind_column_state, check_column_clauses, column_state, column_type,
    explain_column_scan, load_scan_vectors, next_column_batch, open_column_run, open_scan_filter, pull_qual_columns,
};
use crate::scan::open::CSiftAggInCol;
use crate::shared::plan::bridge_ast::PgAstBridge;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::{SAGG_C_DATUM, SVEC_DATUM};
use sift_abi::pg::NUMERICOID;
use sift_abi::{HostPlannerInfo, PgCustomScanState};
use sift_agg_vexpr::ast::PgAstHost;
use sift_agg_vexpr::col_scan::{col_scan_fetch_cost, col_scan_path_costs, col_scan_rel_eligible};
use sift_agg_vexpr::stream::fill_stream_batch_sel;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_AGG_MAX_COLS, SIFT_AGG_SCALE_DATUM};
use sift_pg_base::abi::consts_shared::FIRST_LOW_INVALID_HEAP_ATT;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::sys::pg::{RangeTblEntry, RelOptInfo, ScanState};
unsafe extern "C" {
    static sift_agg_col_scan_path_methods: c_void;
    fn sift_scan_pg_relation(
        root: *mut c_void,
        rel: *mut RelOptInfo,
        rte: *mut RangeTblEntry,
        id: *mut u32,
        quals: *mut *mut PgList,
    ) -> u64;
    fn sift_scan_pg_clause(
        root: *mut c_void,
        ri: *mut c_void,
        input: *mut CSiftAggInput,
        source: *const CSiftAggInput,
        id: u32,
        clause: *mut *mut c_void,
        batch: *mut *mut c_void,
    ) -> bool;
    fn sift_scan_pg_attrs(rel: *mut RelOptInfo, heapoid: u32, count: *mut c_int) -> *mut i16;
    fn sift_scan_pg_price(
        root: *mut sift_abi::HostPlannerInfo,
        rel: *mut RelOptInfo,
        src: *const CSiftAggRelSource,
        quals: *mut PgList,
        pushed: *mut c_void,
        cover: bool,
        c: *mut f64,
    ) -> ();
    fn sift_scan_pg_plan(
        root: *mut sift_abi::HostPlannerInfo,
        rel: *mut c_void,
        best: *mut c_void,
        tlist: *mut c_void,
        clauses: *mut c_void,
    ) -> *mut c_void;
    fn sift_scan_pg_begin(
        cs: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        private: *mut *mut c_void,
        atts: *mut *mut i16,
        count: *mut c_int,
        values: *mut *mut u64,
        nulls: *mut *mut bool,
    ) -> *mut c_void;
    fn sift_scan_pg_open(
        cs: *mut c_void,
        input: *mut CSiftAggInput,
        vector: *mut c_void,
        raw: *mut c_void,
        indexoid: u32,
        relid: u32,
        batch: *mut *mut c_void,
        expr: *mut *mut c_void,
        heapoid: *mut u32,
    ) -> *mut c_void;
    fn sift_scan_pg_emit(
        cs: *mut c_void,
        req: *mut c_void,
        src: *mut c_void,
        batch: *mut CSiftAggBatch,
        pos: *mut u16,
    ) -> *mut c_void;
    fn sift_scan_pg_release(src: *mut *mut c_void, ctx: *mut *mut c_void, node: *mut c_void, rescan: bool) -> ();
}
pub use crate::shared::ile_keys_src::CSiftAggRelSource;
#[repr(C)]
pub(super) struct ColScanStateRs {
    run: ColScanRun,
    held: ScanVectors,
}
#[repr(C)]
struct ColScanRun {
    priv_list: *mut c_void,
    attnos: *mut i16,
    nattrs: c_int,
    slots: *mut c_int,
    cols: *mut CSiftAggInCol,
    fetches: u64,
    fvals: *mut u64,
    fnull: *mut bool,
    cx: *mut c_void,
    src: *mut c_void,
    in_data: CSiftAggInput,
    bq: *mut sift_abi::handles::SiftAggBq,
    sel: *mut CSiftBatchSel,
    b: CSiftAggBatch,
    pos: u16,
    in_batch: bool,
    ran: bool,
}
fn col_scan_add_attr_rs(in_data: &mut CSiftAggInput, relid: u32, heapoid: u32, att: i16) -> Result<c_int, SiftError> {
    let (typid, typmod, collid) = column_type(heapoid, att)?;
    unsafe {
        if typid == NUMERICOID {
            let mut pos: c_int = -1;
            for i in 0..(in_data.nkeys.max(0) as usize) {
                if in_data.keys[i] == att {
                    pos = i as c_int;
                    break;
                }
            }
            if pos < 0 {
                return Ok(-1);
            }
            let target_att = (pos + 1) as i16;
            let ncols = in_data.ncols.max(0) as usize;
            for k in 0..ncols {
                if in_data.col[k].attno == target_att {
                    return Ok(k as c_int);
                }
            }
            if ncols == SIFT_AGG_MAX_COLS
                || !sift_agg_input_holds(core::ptr::from_mut(in_data).cast(), c_int::from(target_att), SAGG_C_DATUM)
            {
                return Ok(-1);
            }
            in_data.col[ncols] = crate::shared::plan::abi_unnest::CSiftAggInCol {
                attno: target_att,
                typid,
                r#type: SVEC_DATUM,
                scale: SIFT_AGG_SCALE_DATUM as i16,
                prec: 0,
                path: ptr::null(),
                numeric_match: ptr::null(),
                jsonb_cast: false,
                jint: false,
            };
            in_data.ncols += 1;
            return Ok(ncols as c_int);
        }
        c_try(|| {
            let v = sift_pg_sys::pg::makeVar(relid as c_int, att, typid, typmod, collid, 0);
            crate::host::sift_agg_input_add_value(in_data, v)
        })
    }
}
fn col_scan_add_bq_cols_rs(
    in_data: &mut CSiftAggInput,
    relid: u32,
    heapoid: u32,
    bq_clauses: PgListRef<'_, c_void>,
) -> Result<bool, SiftError> {
    for x in pull_qual_columns(bq_clauses)? {
        let att = (x as i32 + FIRST_LOW_INVALID_HEAP_ATT) as i16;
        if att <= 0 || col_scan_add_attr_rs(in_data, relid, heapoid, att)? < 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn col_scan_covered_rs(
    in_data: &mut CSiftAggInput,
    relid: u32,
    heapoid: u32,
    atts: &[i16],
    slots: &mut [c_int],
) -> Result<bool, SiftError> {
    let mut with = *in_data;
    for (i, &att) in atts.iter().enumerate() {
        let sl = col_scan_add_attr_rs(&mut with, relid, heapoid, att)?;
        if sl < 0 {
            return Ok(false);
        }
        slots[i] = sl;
    }
    *in_data = with;
    Ok(true)
}
/// Adds the paths that read the columns of a relation through its index.
pub fn sift_agg_col_scan_rel_paths(
    root: PgRef<'_, HostPlannerInfo>,
    rel: PgRef<'_, RelOptInfo>,
    rte: PgRef<'_, RangeTblEntry>,
) -> Result<(), SiftError> {
    unsafe {
        let mut relid = 0;
        let mut rinfos = ptr::null_mut();
        let f =
            c_try(|| sift_scan_pg_relation(root.as_ptr().cast(), rel.as_ptr(), rte.as_ptr(), &mut relid, &mut rinfos))?;
        let eligible = col_scan_rel_eligible(
            (f & (1 << 0)) != 0,
            (f & (1 << 1)) != 0,
            (f & (1 << 2)) != 0,
            (f & (1 << 3)) != 0,
            (f & (1 << 4)) != 0,
            (f & (1 << 5)) != 0,
            (f & (1 << 6)) != 0,
            (f & (1 << 7)) != 0,
            (f & (1 << 8)) != 0,
            (f & (1 << 9)) != 0,
            (f & (1 << 10)) != 0,
            (f & (1 << 11)) != 0,
        );
        if !eligible {
            return Ok(());
        }
        let srcs = alloc_column_sources(root, rel)?;
        for src in srcs {
            if src.is_table || !sift_agg_source_usable(src)? {
                continue;
            }
            let mut test_in = src.input;
            let mut vexpr_clauses: *mut u8 = ptr::null_mut();
            let mut bq_clauses: *mut u8 = ptr::null_mut();
            let mut pushed_rinfos: *mut u8 = ptr::null_mut();
            let mut has_opfamily = false;
            let mut has_non_opfamily = false;
            for ri in crate::abi::pg_leaves::list_iter_ptr::<c_void>(rinfos.cast()) {
                let mut clause = ptr::null_mut();
                let mut batch = ptr::null_mut();
                if !c_try(|| {
                    sift_scan_pg_clause(
                        root.as_ptr().cast(),
                        ri,
                        (&raw mut test_in).cast(),
                        (&raw const src.input).cast(),
                        relid,
                        &mut clause,
                        &mut batch,
                    )
                })? {
                    continue;
                }
                let mut b = PgAstBridge;
                if batch.is_null() {
                    vexpr_clauses = crate::abi::pg_leaves::u64_p(
                        b.list_append(vexpr_clauses as usize as u64, clause as usize as u64)?,
                    );
                } else {
                    bq_clauses =
                        crate::abi::pg_leaves::u64_p(b.list_append(bq_clauses as usize as u64, batch as usize as u64)?);
                }
                let opfam = sift_rs_col_scan_opfamily_clause(
                    Some(root),
                    PgRef::from_raw(src.ix),
                    PgRef::from_raw(clause.cast()),
                    relid,
                )?;
                pushed_rinfos =
                    crate::abi::pg_leaves::u64_p(b.list_append(pushed_rinfos as usize as u64, ri as usize as u64)?);
                has_opfamily |= opfam;
                has_non_opfamily |= !opfam;
            }
            if !has_non_opfamily || has_opfamily {
                continue;
            }
            let vx_list: PgListRef<'_, c_void> = PgListRef::from_raw(vexpr_clauses.cast());
            if !vx_list.is_empty() {
                test_in = src.input;
                if !check_column_clauses(vx_list, relid, &mut *(&raw mut test_in).cast())? {
                    continue;
                }
            }
            let bq_list: PgListRef<'_, c_void> = PgListRef::from_raw(bq_clauses.cast());
            if !bq_list.is_empty()
                && !col_scan_add_bq_cols_rs(&mut *(&raw mut test_in).cast(), relid, src.heapoid, bq_list)?
            {
                continue;
            }
            let mut count = 0;
            let atts_ptr = c_try(|| sift_scan_pg_attrs(rel.as_ptr(), src.heapoid, &mut count))?;
            let nread = count as usize;
            let atts = crate::guard::opt_slice(atts_ptr, nread);
            let mut slots = vec![0i32; nread.max(1)];
            let cover = col_scan_covered_rs(&mut *(&raw mut test_in).cast(), relid, src.heapoid, atts, &mut slots)?;
            sift_host_free(atts_ptr);
            let mut costs = [0.0f64; 15];
            c_try(|| {
                sift_scan_pg_price(
                    root.as_ptr(),
                    rel.as_ptr(),
                    src,
                    bq_clauses.cast(),
                    pushed_rinfos.cast(),
                    cover,
                    costs.as_mut_ptr(),
                )
            })?;
            let fetch = if cover {
                0.0
            } else {
                col_scan_fetch_cost(costs[10], costs[9], costs[11], costs[12], costs[13], costs[7])
            };
            let (startup, total) = col_scan_path_costs(
                cover, costs[0], costs[1], costs[2], costs[3], costs[4], costs[5], costs[6], costs[8], costs[10], fetch,
            );
            c_try(|| {
                let mut hdr = sift_pg_sys::pg::lappend_int(ptr::null_mut(), src.reloid as c_int);
                hdr = sift_pg_sys::pg::lappend_int(hdr, relid as c_int);
                hdr = sift_pg_sys::pg::lappend_int(hdr, c_int::from(cover));
                let mut priv_list = sift_pg_sys::pg::lappend(ptr::null_mut(), hdr.cast());
                priv_list = sift_pg_sys::pg::lappend(priv_list, vexpr_clauses.cast());
                priv_list = sift_pg_sys::pg::lappend(priv_list, bq_clauses.cast());
                crate::host::sift_agg_add_path(
                    rel.as_ptr().cast(),
                    &raw const sift_agg_col_scan_path_methods,
                    startup,
                    total,
                    (*rel.as_ptr()).rows,
                    ptr::null_mut(),
                    priv_list.cast(),
                    ptr::null_mut(),
                );
            })?;
        }
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_col_scan_plan_path_rs(
    root: Option<PgRef<'_, sift_abi::HostPlannerInfo>>,
    rel: Option<PgRef<'_, c_void>>,
    best: Option<PgRef<'_, c_void>>,
    tlist: Option<PgRef<'_, c_void>>,
    clauses: Option<PgRef<'_, c_void>>,
    _custom_plans: Option<PgRef<'_, c_void>>,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        out = unsafe {
            c_try(|| sift_scan_pg_plan(root.as_ptr(), rel.as_ptr(), best.as_ptr(), tlist.as_ptr(), clauses.as_ptr()))?
        };
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_col_scan_begin_rs(
    node: *mut PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    _eflags: c_int,
) {
    pg_run_void(|| unsafe {
        let node_ref = PgRef::from_raw(node).ok_or_else(|| SiftError::invariant("missing col scan node"))?;
        let (mut private, mut atts, mut values, mut nulls) =
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let mut count = 0;
        let ctx = c_try(|| {
            sift_scan_pg_begin(node.cast(), estate, &mut private, &mut atts, &mut count, &mut values, &mut nulls)
        })?;
        let st = pg_alloc_in::<ColScanStateRs>(ctx.cast(), 1, 0, true)?;
        (*st).run.priv_list = private;
        (*st).run.attnos = atts;
        (*st).run.nattrs = count;
        (*st).run.fvals = values;
        (*st).run.fnull = nulls;
        let st_ref = PgRef::from_raw(st.cast()).ok_or_else(|| SiftError::invariant("missing col scan state"))?;
        bind_column_state(node_ref, st_ref);
        Ok(())
    });
}
fn col_scan_run_rs(ss: PgRef<'_, PgCustomScanState>, st: &mut ColScanRun, held: &ScanVectors) -> Result<(), SiftError> {
    unsafe {
        let mut b = PgAstBridge;
        let priv_p = st.priv_list as usize as u64;
        let ints = b.list_nth(priv_p, 0)?;
        let indexoid = b.list_nth_int(ints, 0)? as u32;
        let scanrelid = b.list_nth_int(ints, 1)? as u32;
        let cover = b.list_nth_int(ints, 2)? != 0;
        let vexpr_clauses = crate::abi::pg_leaves::u64_p::<u8>(b.list_nth(priv_p, 1)?);
        let raw_bq = crate::abi::pg_leaves::u64_p::<u8>(b.list_nth(priv_p, 2)?);
        let mut in_data: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut bq_clauses = ptr::null_mut();
        let mut vexpr_ptr = ptr::null_mut();
        let mut heapoid = 0;
        st.cx = c_try(|| {
            sift_scan_pg_open(
                ss.as_ptr().cast(),
                &mut in_data,
                vexpr_clauses.cast(),
                raw_bq.cast(),
                indexoid,
                scanrelid,
                &mut bq_clauses,
                &mut vexpr_ptr,
                &mut heapoid,
            )
        })?;
        let bq_list: PgListRef<'_, c_void> = PgListRef::from_raw(bq_clauses.cast());
        if !bq_list.is_empty() && !col_scan_add_bq_cols_rs(&mut in_data, scanrelid, heapoid, bq_list)? {
            return Err(SiftError::invariant(format!("columnar scan batch qual columns of index {indexoid} missing")));
        }
        if cover {
            let nattrs = st.nattrs.max(0) as usize;
            st.slots = pg_alloc_in::<c_int>(st.cx.cast(), nattrs.max(1), 0, false)?;
            st.cols = pg_alloc_in::<CSiftAggInCol>(st.cx.cast(), nattrs.max(1), 0, false)?;
            let atts = crate::guard::opt_slice(st.attnos, nattrs);
            let slots = crate::guard::opt_slice_mut(st.slots, nattrs);
            if !col_scan_covered_rs(&mut in_data, scanrelid, heapoid, atts, slots)? {
                return Err(SiftError::invariant(format!("index {indexoid} does not cover columnar scan outputs")));
            }
            let cols = crate::guard::opt_slice_mut(st.cols.cast::<core::mem::MaybeUninit<CSiftAggInCol>>(), nattrs);
            for (dst, &sl) in cols.iter_mut().zip(slots.iter()) {
                let ic = in_data.col[sl as usize];
                dst.write(CSiftAggInCol {
                    attno: ic.attno,
                    typid: ic.typid,
                    r#type: ic.r#type,
                    scale: ic.scale,
                    prec: ic.prec,
                    path: ic.path,
                    numeric_match: ic.numeric_match,
                    jsonb_cast: ic.jsonb_cast,
                    jint: ic.jint,
                });
            }
        }
        st.in_data = in_data;
        let cx_ref = McxtRef::from_raw(st.cx.cast());
        let (src, sel, bq) = open_column_run(ss, &mut st.in_data, PgRef::from_raw(vexpr_ptr), bq_list, held, cx_ref)?;
        st.src = src.map_or(ptr::null_mut(), |s| s.as_ptr().cast());
        st.sel = sel.map_or(ptr::null_mut(), ptr::from_mut);
        st.bq = bq.map_or(ptr::null_mut(), PgRef::as_ptr);
        st.ran = true;
        Ok(())
    }
}
#[repr(C)]
struct SipEmitReq {
    attnos: *mut i16,
    fvals: *mut u64,
    fnull: *mut bool,
    slots: *mut c_int,
    cols: *mut CSiftAggInCol,
    fetches: *mut u64,
    nattrs: c_int,
}
pub unsafe extern "C" fn sift_col_scan_next_rs(ss: *mut ScanState) -> *mut sift_abi::HostSlot {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let ss_ref = PgRef::from_raw(ss.cast()).ok_or_else(|| SiftError::invariant("missing scan state"))?;
        let state = column_state(ss_ref).ok_or_else(|| SiftError::invariant("missing column state"))?;
        let (st, held) = (&mut state.run, &state.held);
        if !st.ran {
            col_scan_run_rs(ss_ref, st, held)?;
        }
        while let Some(src_ref) = PgRef::from_raw(st.src.cast::<CSiftAggSource>()) {
            if !st.in_batch {
                let mut pulled = false;
                while let Some(cur_src) = PgRef::from_raw(st.src.cast::<CSiftAggSource>()) {
                    if !next_column_batch(cur_src, &mut st.b)? {
                        break;
                    }
                    if let Some(bq_ref) = PgRef::from_raw(st.bq) {
                        let ncols = st.in_data.ncols.max(0) as usize;
                        load_scan_vectors(&held[..ncols], crate::guard::opt_slice(st.b.col, ncols));
                        let sel = &mut *st.sel;
                        sel.n_raw = st.b.n;
                        let src_mask =
                            (!st.b.mask.is_null()).then(|| crate::guard::opt_slice(st.b.mask, sift_vec::VEC_WORDS));
                        let (act, all) = fill_stream_batch_sel(&mut sel.mask, src_mask, st.b.n);
                        sel.n_active = act;
                        sel.all_active = all;
                        sel.has_sel = false;
                        open_scan_filter(bq_ref, sel)?;
                        if sel.n_active == 0 {
                            continue;
                        }
                        st.b.mask = sel.mask.as_ptr();
                    }
                    st.in_batch = true;
                    st.pos = 0;
                    pulled = true;
                    break;
                }
                if !pulled {
                    return Ok(());
                }
            }
            let mut req = SipEmitReq {
                attnos: st.attnos,
                fvals: st.fvals,
                fnull: st.fnull,
                slots: st.slots,
                cols: st.cols,
                fetches: &raw mut st.fetches,
                nattrs: st.nattrs,
            };
            out = c_try(|| {
                sift_scan_pg_emit(ss.cast(), (&raw mut req).cast(), src_ref.as_ptr().cast(), &mut st.b, &mut st.pos)
            })?;
            if !out.is_null() {
                return Ok(());
            }
            st.in_batch = false;
        }
        Ok(())
    });
    out.cast()
}
fn col_scan_release_rs(node: PgRef<'_, PgCustomScanState>, st: &mut ColScanRun, rescan: bool) -> Result<(), SiftError> {
    unsafe {
        c_try(|| sift_scan_pg_release(&mut st.src, &mut st.cx, node.as_ptr().cast(), rescan))?;
    }
    st.bq = ptr::null_mut();
    st.sel = ptr::null_mut();
    st.slots = ptr::null_mut();
    st.cols = ptr::null_mut();
    st.in_batch = false;
    st.ran = false;
    Ok(())
}
fn col_scan_release_node(node: Option<PgRef<'_, PgCustomScanState>>, rescan: bool) {
    pg_run_void(|| {
        let Some(node_ref) = node else { return Ok(()) };
        let Some(st) = column_state(node_ref) else { return Ok(()) };
        col_scan_release_rs(node_ref, &mut st.run, rescan)
    });
}
pub unsafe extern "C" fn sift_col_scan_end_rs(node: *mut PgCustomScanState) {
    col_scan_release_node(unsafe { PgRef::from_raw(node) }, false);
}
pub unsafe extern "C" fn sift_col_scan_rescan_rs(node: *mut PgCustomScanState) {
    col_scan_release_node(unsafe { PgRef::from_raw(node) }, true);
}
pub unsafe extern "C" fn sift_col_scan_explain_rs(
    node: *mut PgCustomScanState,
    _ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    pg_run_void(|| unsafe {
        let node_ref = PgRef::from_raw(node).ok_or_else(|| SiftError::invariant("missing node"))?;
        let es_ref = PgRef::from_raw(es).ok_or_else(|| SiftError::invariant("missing explain state"))?;
        let st = &column_state(node_ref).ok_or_else(|| SiftError::invariant("missing column state"))?.run;
        let mut b = PgAstBridge;
        let ints = b.list_nth(st.priv_list as usize as u64, 0)?;
        let oid = b.list_nth_int(ints, 0)? as u32;
        let cover = b.list_nth_int(ints, 2)? != 0;
        explain_column_scan(es_ref, oid, st.ran && !cover, st.fetches)
    });
}
