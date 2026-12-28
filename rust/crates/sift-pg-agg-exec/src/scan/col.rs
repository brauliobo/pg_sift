use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::pg_leaves::c_try;
use crate::abi::vec::CSiftBatchSel;
use crate::c::sift_host_free;
use crate::common::{pg_alloc_in, pg_bms_next, pg_list_len, pg_list_nth, pg_run_void};
use crate::host::sift_rs_col_scan_opfamily_clause;
use crate::host::{sift_agg_input_holds, sift_agg_source_usable};
use crate::scan::direct::{
    alloc_column_sources, bind_column_state, check_column_clauses, column_state, column_type,
    explain_column_scan, filter_column_batch, next_column_batch, open_column_run,
    pull_qual_columns,
};
use crate::scan::open::CSiftAggInCol;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan::bridge_ast::PgAstBridge;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::win::partsort::CSiftAggBatch;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_C_DATUM, SVEC_DATUM};
use sift_abi::pg::NUMERICOID;
use sift_agg_vexpr::ast::PgAstHost;
use sift_agg_vexpr::col_scan::{
    ColScanPathCostsArgs, ColScanRelEligibleArgs, col_scan_fetch_cost, col_scan_path_costs,
    col_scan_rel_eligible,
};
use sift_agg_vexpr::stream::fill_stream_batch_sel;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_AGG_MAX_COLS, SIFT_AGG_SCALE_DATUM};
use sift_pg_base::abi::consts_shared::FIRST_LOW_INVALID_HEAP_ATT;
unsafe extern "C" {
    fn sift_scan_pg_relation(
        root: *mut c_void,
        rel: *mut c_void,
        rte: *mut c_void,
        id: *mut u32,
        quals: *mut *mut sift_abi::PgList,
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
    fn sift_scan_pg_value(
        input: *mut CSiftAggInput,
        relid: u32,
        att: i16,
        typid: u32,
        typmod: c_int,
        collid: u32,
    ) -> c_int;
    fn sift_scan_pg_attrs(rel: *mut c_void, heapoid: u32, count: *mut c_int) -> *mut i16;
    fn sift_scan_pg_price(
        root: *mut sift_abi::HostPlannerInfo,
        rel: *mut c_void,
        src: *const CSiftAggRelSource,
        quals: *mut sift_abi::PgList,
        pushed: *mut c_void,
        cover: bool,
        c: *mut f64,
    ) -> ();
    fn sift_scan_pg_add(
        rel: *mut c_void,
        oid: u32,
        id: u32,
        cover: bool,
        vector: *mut c_void,
        batch: *mut c_void,
        startup: f64,
        total: f64,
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
    fn sift_scan_pg_release(
        src: *mut *mut c_void,
        ctx: *mut *mut c_void,
        node: *mut c_void,
        rescan: bool,
    ) -> ();
}
pub use crate::shared::ile_keys_src::CSiftAggRelSource;
#[repr(C)]
struct ColScanStateRs {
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
    held: [CSiftVec; SIFT_AGG_MAX_COLS],
    bq: *mut c_void,
    sel: *mut CSiftBatchSel,
    b: CSiftAggBatch,
    pos: u16,
    in_batch: bool,
    ran: bool,
}
fn col_scan_add_attr_rs(
    in_data: &mut CSiftAggInput,
    relid: u32,
    heapoid: u32,
    att: i16,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut a = SiftCoreBArgs {
            u0: u64::from(heapoid),
            i0: i64::from(att),
            b0: false,
            ..SiftCoreBArgs::default()
        };
        column_type(&mut a)?;
        let typid = a.u0 as u32;
        let typmod = a.i0 as i32;
        let collid = a.u1 as u32;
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
                || !sift_agg_input_holds(
                    core::ptr::from_mut(in_data).cast(),
                    c_int::from(target_att),
                    SAGG_C_DATUM,
                )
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
        c_try(|| sift_scan_pg_value(in_data, relid, att, typid, typmod, collid))
    }
}
unsafe fn col_scan_add_bq_cols_rs(
    in_data: &mut CSiftAggInput,
    relid: u32,
    heapoid: u32,
    bq_clauses: *const u8,
) -> Result<bool, SiftError> {
    let mut pa = SiftCoreBArgs {
        p0: bq_clauses.cast_mut().cast(),
        ..SiftCoreBArgs::default()
    };
    pull_qual_columns(&mut pa)?;
    let attrs = pa.p0;
    let mut x = pg_bms_next(attrs.cast(), -1)?;
    while x >= 0 {
        let att = (x + FIRST_LOW_INVALID_HEAP_ATT) as i16;
        if att <= 0 || col_scan_add_attr_rs(in_data, relid, heapoid, att)? < 0 {
            return Ok(false);
        }
        x = pg_bms_next(attrs.cast(), x)?;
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
unsafe extern "C" fn col_scan_held_col_rs(
    arg: *mut c_void,
    col: *const CSiftAggInCol,
) -> *const CSiftVec {
    unsafe {
        let st = &*arg.cast::<ColScanStateRs>();
        let attno = (*col).attno;
        for i in 0..(st.in_data.ncols.max(0) as usize) {
            if st.in_data.col[i].attno == attno {
                return &raw const st.held[i];
            }
        }
        ptr::null()
    }
}
pub unsafe extern "C" fn sift_agg_col_scan_rel_paths(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    _rti: u32,
    rte: *mut c_void,
) {
    pg_run_void(|| unsafe {
        let mut relid = 0;
        let mut rinfos = ptr::null_mut();
        let f = c_try(|| sift_scan_pg_relation(root.cast(), rel, rte, &mut relid, &mut rinfos))?;
        let eligible = col_scan_rel_eligible(ColScanRelEligibleArgs {
            enable_agg: (f & (1 << 0)) != 0,
            enable_col_scan: (f & (1 << 1)) != 0,
            enable_indexscan: (f & (1 << 2)) != 0,
            planning_without: (f & (1 << 3)) != 0,
            is_rte_rel: (f & (1 << 4)) != 0,
            is_baserel: (f & (1 << 5)) != 0,
            has_quals: (f & (1 << 6)) != 0,
            has_rowmarks: (f & (1 << 7)) != 0,
            is_result_rel: (f & (1 << 8)) != 0,
            has_upper_ops: (f & (1 << 9)) != 0,
            base_rel_ok: (f & (1 << 10)) != 0,
            reads_sys_col: (f & (1 << 11)) != 0,
        });
        if !eligible {
            return Ok(());
        }
        let n_rinfos = pg_list_len(rinfos)?;
        let mut sa = SiftCoreBArgs {
            p0: root.cast(),
            p1: rel,
            ..SiftCoreBArgs::default()
        };
        alloc_column_sources(&mut sa)?;
        let srcs = sa.p0.cast::<CSiftAggRelSource>();
        let nsrc = sa.i0.max(0) as usize;
        for s_idx in 0..nsrc {
            let src = &*srcs.add(s_idx);
            if src.is_table || !sift_agg_source_usable(core::ptr::from_ref(src)) {
                continue;
            }
            let mut test_in = src.input;
            let mut vexpr_clauses = ptr::null_mut();
            let mut bq_clauses = ptr::null_mut();
            let mut pushed_rinfos = ptr::null_mut();
            let mut has_opfamily = false;
            let mut has_non_opfamily = false;
            for c_idx in 0..n_rinfos {
                let ri = pg_list_nth(rinfos, c_idx)?;
                let mut clause = ptr::null_mut();
                let mut batch = ptr::null_mut();
                if !c_try(|| {
                    sift_scan_pg_clause(
                        root.cast(),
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
                    vexpr_clauses = b
                        .list_append(vexpr_clauses as usize as u64, clause as usize as u64)?
                        as usize as *mut u8;
                } else {
                    bq_clauses = b.list_append(bq_clauses as usize as u64, batch as usize as u64)?
                        as usize as *mut u8;
                }
                let mut opfam = false;
                { sift_rs_col_scan_opfamily_clause(root, src.ix, clause, relid, &mut opfam) }?;
                pushed_rinfos = b.list_append(pushed_rinfos as usize as u64, ri as usize as u64)?
                    as usize as *mut u8;
                has_opfamily |= opfam;
                has_non_opfamily |= !opfam;
            }
            if !has_non_opfamily || has_opfamily {
                continue;
            }
            if !vexpr_clauses.is_null() {
                test_in = src.input;
                let mut vc = SiftCoreBArgs {
                    p0: vexpr_clauses.cast(),
                    p1: (&raw mut test_in).cast::<c_void>(),
                    u0: u64::from(relid),
                    b0: true,
                    ..SiftCoreBArgs::default()
                };
                check_column_clauses(&mut vc)?;
                if !vc.b0 {
                    continue;
                }
            }
            if !bq_clauses.is_null()
                && !col_scan_add_bq_cols_rs(
                    &mut *(&raw mut test_in).cast(),
                    relid,
                    src.heapoid,
                    bq_clauses,
                )?
            {
                continue;
            }
            let mut count = 0;
            let atts_ptr = c_try(|| sift_scan_pg_attrs(rel, src.heapoid, &mut count))?;
            let nread = count as usize;
            let atts = crate::guard::opt_slice(atts_ptr, nread);
            let mut slots = vec![0i32; nread.max(1)];
            let cover = col_scan_covered_rs(
                &mut *(&raw mut test_in).cast(),
                relid,
                src.heapoid,
                atts,
                &mut slots,
            )?;
            sift_host_free(atts_ptr);
            let mut costs = [0.0f64; 15];
            c_try(|| {
                sift_scan_pg_price(
                    root,
                    rel,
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
                col_scan_fetch_cost(
                    costs[10], costs[9], costs[11], costs[12], costs[13], costs[7],
                )
            };
            let (startup, total) = col_scan_path_costs(ColScanPathCostsArgs {
                cover,
                open: costs[0],
                scan: costs[1],
                target_startup: costs[2],
                target_per_tuple: costs[3],
                qual_startup: costs[4],
                qual_per_tuple: costs[5],
                cpu_tuple_cost: costs[6],
                rows: costs[8],
                pushed_rows: costs[10],
                fetch_cost: fetch,
            });
            c_try(|| {
                sift_scan_pg_add(
                    rel,
                    src.reloid,
                    relid,
                    cover,
                    vexpr_clauses.cast(),
                    bq_clauses.cast(),
                    startup,
                    total,
                )
            })?;
        }
        Ok(())
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_scan_plan_path_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    _custom_plans: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        out = unsafe { c_try(|| sift_scan_pg_plan(root, rel, best, tlist, clauses))? };
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_col_scan_begin_rs(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    _eflags: c_int,
) {
    let node = node.cast::<c_void>();
    pg_run_void(|| unsafe {
        let (mut private, mut atts, mut values, mut nulls) = (
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let mut count = 0;
        let ctx = c_try(|| {
            sift_scan_pg_begin(
                node,
                estate,
                &mut private,
                &mut atts,
                &mut count,
                &mut values,
                &mut nulls,
            )
        })?;
        let st = pg_alloc_in::<ColScanStateRs>(ctx.cast(), 1, 0, true)?;
        (*st).priv_list = private;
        (*st).attnos = atts;
        (*st).nattrs = count;
        (*st).fvals = values;
        (*st).fnull = nulls;
        let mut set = SiftCoreBArgs {
            p0: node,
            p1: st.cast::<c_void>(),
            b0: true,
            ..SiftCoreBArgs::default()
        };
        bind_column_state(&mut set)
    });
}
unsafe fn col_scan_run_rs(ss: *mut u8, st: &mut ColScanStateRs) -> Result<(), SiftError> {
    unsafe {
        let mut b = PgAstBridge;
        let priv_p = st.priv_list as usize as u64;
        let ints = b.list_nth(priv_p, 0)?;
        let indexoid = b.list_nth_int(ints, 0)? as u32;
        let scanrelid = b.list_nth_int(ints, 1)? as u32;
        let cover = b.list_nth_int(ints, 2)? != 0;
        let vexpr_clauses = b.list_nth(priv_p, 1)? as usize as *mut u8;
        let raw_bq = b.list_nth(priv_p, 2)? as usize as *mut u8;
        let mut in_data: CSiftAggInput = core::mem::zeroed();
        let mut bq_clauses = ptr::null_mut();
        let mut vexpr_ptr = ptr::null_mut();
        let mut heapoid = 0;
        st.cx = c_try(|| {
            sift_scan_pg_open(
                ss.cast(),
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
        if !bq_clauses.is_null()
            && !col_scan_add_bq_cols_rs(
                &mut in_data,
                scanrelid,
                heapoid,
                bq_clauses.cast_const().cast(),
            )?
        {
            return Err(SiftError::invariant(format!(
                "columnar scan batch qual columns of index {indexoid} missing"
            )));
        }
        if cover {
            let nattrs = st.nattrs.max(0) as usize;
            st.slots = pg_alloc_in::<c_int>(st.cx.cast(), nattrs.max(1), 0, false)?;
            st.cols = pg_alloc_in::<CSiftAggInCol>(st.cx.cast(), nattrs.max(1), 0, false)?;
            let atts = crate::guard::opt_slice(st.attnos, nattrs);
            let slots = crate::guard::opt_slice_mut(st.slots, nattrs);
            if !col_scan_covered_rs(&mut in_data, scanrelid, heapoid, atts, slots)? {
                return Err(SiftError::invariant(format!(
                    "index {indexoid} does not cover columnar scan outputs"
                )));
            }
            for (i, &sl) in slots.iter().enumerate() {
                let ic = in_data.col[sl as usize];
                *st.cols.add(i) = CSiftAggInCol {
                    attno: ic.attno,
                    typid: ic.typid,
                    r#type: ic.r#type,
                    scale: ic.scale,
                    prec: ic.prec,
                    path: ic.path,
                    numeric_match: ic.numeric_match,
                    jsonb_cast: ic.jsonb_cast,
                    jint: ic.jint,
                };
            }
        }
        st.in_data = in_data;
        let mut oa2 = SiftCoreBArgs {
            p0: ss.cast(),
            p1: (&raw mut st.in_data).cast::<c_void>(),
            p2: vexpr_ptr,
            p3: bq_clauses,
            p4: core::ptr::from_mut(st).cast::<c_void>(),
            u0: col_scan_held_col_rs as *const () as usize as u64,
            u1: st.cx as usize as u64,
            b0: true,
            ..SiftCoreBArgs::default()
        };
        open_column_run(&mut oa2)?;
        st.src = oa2.p0;
        st.sel = oa2.p1.cast::<CSiftBatchSel>();
        st.bq = oa2.p2;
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
pub unsafe extern "C" fn sift_col_scan_next_rs(
    ss: *mut sift_abi::handles::ScanState,
) -> *mut sift_abi::HostSlot {
    let ss = ss.cast::<c_void>();
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let mut g = SiftCoreBArgs {
            p0: ss,
            u0: 0,
            ..SiftCoreBArgs::default()
        };
        column_state(&mut g)?;
        let st = &mut *g.p1.cast::<ColScanStateRs>();
        if !st.ran {
            col_scan_run_rs(ss.cast(), st)?;
        }
        while !st.src.is_null() {
            if !st.in_batch {
                let mut pulled = false;
                while !st.src.is_null() {
                    let mut na = SiftCoreBArgs {
                        p0: st.src,
                        p1: (&raw mut st.b).cast::<c_void>(),
                        u0: 1,
                        ..SiftCoreBArgs::default()
                    };
                    next_column_batch(&mut na)?;
                    if !na.b0 {
                        break;
                    }
                    if !st.bq.is_null() {
                        let ncols = st.in_data.ncols.max(0) as usize;
                        for i in 0..ncols {
                            st.held[i] = *st.b.col.add(i);
                        }
                        let sel = &mut *st.sel;
                        sel.n_raw = st.b.n;
                        let src_mask = if st.b.mask.is_null() {
                            None
                        } else {
                            Some(crate::guard::opt_slice(st.b.mask, sift_vec::VEC_WORDS))
                        };
                        let (act, all) = fill_stream_batch_sel(&mut sel.mask, src_mask, st.b.n);
                        sel.n_active = act;
                        sel.all_active = all;
                        sel.has_sel = false;
                        let mut fa = SiftCoreBArgs {
                            p0: st.bq,
                            p1: st.sel.cast::<c_void>(),
                            u0: 2,
                            ..SiftCoreBArgs::default()
                        };
                        filter_column_batch(&mut fa)?;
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
                sift_scan_pg_emit(ss, (&raw mut req).cast(), st.src, &mut st.b, &mut st.pos)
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
unsafe fn col_scan_release_rs(node: *mut u8, rescan: bool) {
    pg_run_void(|| unsafe {
        let mut g = SiftCoreBArgs {
            p0: node.cast(),
            u0: 0,
            ..SiftCoreBArgs::default()
        };
        column_state(&mut g)?;
        if !g.p1.is_null() {
            let st = &mut *g.p1.cast::<ColScanStateRs>();
            c_try(|| sift_scan_pg_release(&mut st.src, &mut st.cx, node.cast(), rescan))?;
            st.bq = ptr::null_mut();
            st.sel = ptr::null_mut();
            st.slots = ptr::null_mut();
            st.cols = ptr::null_mut();
            st.in_batch = false;
            st.ran = false;
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_col_scan_end_rs(node: *mut sift_abi::PgCustomScanState) {
    let node = node.cast::<c_void>();
    unsafe { col_scan_release_rs(node.cast(), false) };
}
pub unsafe extern "C" fn sift_col_scan_rescan_rs(node: *mut sift_abi::PgCustomScanState) {
    let node = node.cast::<c_void>();
    unsafe { col_scan_release_rs(node.cast(), true) };
}
pub unsafe extern "C" fn sift_col_scan_explain_rs(
    node: *mut sift_abi::PgCustomScanState,
    _ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    let node = node.cast::<c_void>();
    pg_run_void(|| unsafe {
        let mut g = SiftCoreBArgs {
            p0: node,
            u0: 0,
            ..SiftCoreBArgs::default()
        };
        column_state(&mut g)?;
        let st = &*g.p1.cast::<ColScanStateRs>();
        let mut b = PgAstBridge;
        let ints = b.list_nth(st.priv_list as usize as u64, 0)?;
        let oid = b.list_nth_int(ints, 0)? as u32;
        let cover = b.list_nth_int(ints, 2)? != 0;
        let mut ex = SiftCoreBArgs {
            p0: es.cast(),
            u0: 2,
            u1: u64::from(oid),
            u2: st.fetches,
            b0: st.ran && !cover,
            ..SiftCoreBArgs::default()
        };
        explain_column_scan(&mut ex)
    });
}
