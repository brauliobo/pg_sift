use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootDescriptor, RootFormat, RootMemory};
use crate::abi::src::{SiftAggInColC, SiftAggInputC, SiftVecC};
use crate::abi::ws::{SIFT_AGG_SCORE_ATTNO, SiftAggBatchC, SiftF1RelC};
use crate::amscan::pg::status_from_res;
use crate::conn::decl::sift_conn_integer_type;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::engine::HybridScan;
use crate::engine::cube_abi::with_f1_rel;
use crate::engine::misc_driver::{
    HybFoldSetupC, HybScanSetupC, SiftAggFoldColC, SiftHybridBatchC, SiftRsF1ScopeKeyMembersArgs,
    SiftScopePairC, sift_rs_f1_hyb_fold_batch, sift_rs_f1_hyb_fold_begin, sift_rs_f1_hyb_fold_end,
    sift_rs_f1_hybrid_scan, sift_rs_f1_scope_key_members,
};
use crate::engine::pg::cal_key::SiftSrcFoldArgsC;
use crate::engine::pg::gorder::SiftStoreQualsC;
use crate::engine::{SAGG_C_F64, SAGG_C_NONE, SAGG_C_TEXT, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use crate::host::{sift_agg_class, sift_scope_key_code, sift_scope_key_datum};
use crate::leaf::pg;
use crate::root::pg_callbacks::{palloc_cur, rel_meta_info};
use crate::scan::point_scope::{SiftRsScopeKeyPairsArgs, sift_rs_scope_key_pairs};
use crate::store_run::{sift_f1_att_leaf, sift_rs_f1_att_typid};
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::CSiftAggScanStats;
use sift_pg_base::abi::consts::RELKIND_INDEX;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg_leaf;
use sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_vec;
#[repr(C)]
struct SiftScopeSpecHeadC {
    key_name: *const core::ffi::c_char,
    fk: *const core::ffi::c_char,
}
#[repr(C)]
struct SiftScopeSpecsHeadC {
    n: c_int,
    s: [*const SiftScopeSpecHeadC; 4],
}
#[inline]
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
pub(crate) unsafe fn sift_cpg_hyb_setup(
    s_p: *const HybridScan,
    cx: *mut HostMemCtx,
    out: &mut HybScanSetupC,
) -> Result<(), SiftError> {
    let s = unsafe { &*s_p };
    let out = &mut *out;
    let is_table = s.index.is_null();
    let host = if is_table { s.heap } else { s.index };
    let hm = unsafe { rel_meta_info(host)? };
    let rp = unsafe { palloc_cur(size_of::<SiftF1RelC>(), true)? }.cast::<SiftF1RelC>();
    let _rop = unsafe {
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 2, p0: rp, u32s_0: hm.oid, b0: true, b1: is_table).try_run()?
    };
    let rel_ptr = unsafe { (*rp).rel };
    let mut rlay =
        pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel_ptr, b0: is_table);
    unsafe { rlay.try_call()? };
    let lay = rlay.p3.cast::<SiftSrcLayoutC>();
    let in_p = unsafe { palloc_cur(size_of::<SiftAggInputC>(), true)? }.cast::<SiftAggInputC>();
    let quals_p: *mut u8 = unsafe { palloc_cur(crate::consts::SIFT_AGG_VEXPR_BYTES, true)? }.cast();
    let _rini = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: in_p, p1: host, b0: is_table, b1: !is_table).try_run()?
    };
    out.rel_handle = rp.cast();
    out.bridge = s.bridge.cast();
    out.hot = if is_table {
        let mut rch =
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 22, p0: rel_ptr, b0: true);
        unsafe { rch.try_call()? };
        rch.p2
    } else {
        ptr::null()
    };
    out.heap_decides = s.n_ext_preds > 0;
    let mut rops =
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 0, u32s_0: hm.oid, b0: is_table);
    unsafe { rops.try_call()? };
    let ops = rops.p2;
    let inp = unsafe { &mut *in_p };
    for &leaf in unsafe { sift_pg_base::guard::opt_slice(s.leaves, s.nleaves as usize) } {
        let att = unsafe { (*(*lay).leaf.add(leaf as usize)).attno };
        let mut typid = 0u32;
        unsafe { sift_rs_f1_att_typid(&*lay, att, &mut typid) }?;
        let cls = unsafe { sift_agg_class(typid) };
        let mut slot = -1;
        out.col_leaf[out.ncols as usize] = leaf;
        out.nviews = out.nviews.max(leaf + 1);
        if cls as u32 != SAGG_C_NONE {
            let rlh = unsafe {
                pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 23, p0: ops, u32s_0: hm.oid, b1: true, b2: is_table, i32s_3: att, i32s_4: cls).try_run()?
            };
            if rlh.b0 {
                for k in 0..inp.ncols as usize {
                    if i32::from(inp.col[k].attno) == att {
                        slot = k as c_int;
                        break;
                    }
                }
                if slot < 0 {
                    slot = inp.ncols;
                    let nc = inp.ncols as usize;
                    inp.col[nc] = unsafe { MaybeUninit::zeroed().assume_init() };
                    inp.col[nc].attno = att as i16;
                    inp.col[nc].typid = typid;
                    inp.col[nc].r#type = hyb_vtype(cls);
                    inp.ncols += 1;
                }
            }
        }
        out.col_slot[out.ncols as usize] = slot;
        out.ncols += 1;
    }
    let clauses = if !is_table {
        let rsq = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: s.index, p1: s.keys, i32s_3: s.nkeys, b0: true).try_run()?
        };
        rsq.p2.cast()
    } else if !s.quals.is_null() {
        unsafe { (*s.quals.cast::<SiftStoreQualsC>()).clauses }
    } else {
        ptr::null_mut()
    };
    let estate = if !s.quals.is_null() {
        unsafe { (*s.quals.cast::<SiftStoreQualsC>()).estate }
    } else {
        ptr::null_mut()
    };
    if !estate.is_null() {
        let _rb = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: in_p, p1: estate)
                .try_run()?
        };
    }
    let mut source_quals = false;
    if !clauses.is_null() {
        let rvq = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 4, p0: cx, p1: clauses, p2: estate, p3: in_p, p4: quals_p).try_run()?
        };
        source_quals = rvq.b0;
        out.heap_decides |= !source_quals;
    }
    let rso = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: cx, p1: s.snap, p2: in_p, p3: if source_quals { quals_p } else { ptr::null_mut() }).try_run()?
    };
    out.src = rso.p2.cast();
    Ok(())
}
pub(crate) unsafe fn sift_cpg_hyb_teardown(
    src: *mut u8,
    rel_handle: *mut c_void,
) -> Result<(), SiftError> {
    if !src.is_null() {
        let mut r = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, b1: true);
        unsafe { r.try_call()? };
    }
    if !rel_handle.is_null() {
        let _r = unsafe {
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 2, p0: rel_handle, b0: false).try_run()?
        };
    }
    Ok(())
}
pub(crate) unsafe fn sift_cpg_hyb_next(
    src: *mut u8,
    n_out: &mut c_int,
    mask_out: &mut *const u64,
    tag_out: &mut *const u64,
    cols_out: &mut *const SiftVecC,
    has_next: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut b: SiftAggBatchC = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut r = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, p1: ptr::from_mut(&mut b), b0: true);
    let res = unsafe { r.try_call() };
    if res.is_ok() {
        unsafe {
            *has_next = r.b1;
            if r.b1 {
                *n_out = c_int::from(b.n);
                *mask_out = b.mask;
                *tag_out = b.tag;
                *cols_out = b.col.cast();
            }
        }
    }
    status_from_res(res, eb)
}
pub(crate) unsafe fn sift_cpg_hyb_hot_roots(
    hot: *const c_void,
    tag: *const u64,
    n: c_int,
    root: *mut u64,
) -> *const u64 {
    let mut r = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 22, p0: hot.cast_mut(), p1: tag.cast_mut(), i32s_3: n, p3: root, b1: true);
    let _ = unsafe { r.try_call() };
    r.p2.cast()
}
pub(crate) unsafe fn sift_cpg_hyb_bridge_probe(
    bridge: *const c_void,
    tid: *const u64,
    live: *const u64,
    n: c_int,
    kept: *mut u64,
    score: *mut f32,
) -> c_int {
    unsafe { sift_tidbridge_probe_vec(bridge.cast(), tid, live, n, kept, score) }
}
pub(crate) unsafe fn sift_cpg_hyb_call_sink(
    sink: sift_pg_agg_exec::abi::spec::SiftHybridSink,
    arg: *mut c_void,
    hb: *const SiftHybridBatchC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 6, p0: sink as *mut (), p1: arg, p2: hb.cast_mut());
    status_from_res(unsafe { r.try_call() }, eb)
}
pub(crate) unsafe fn sift_cpg_hyb_fold_setup(
    spec: *const sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    g: *mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    stats: *mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    cx: *mut HostMemCtx,
    out: &mut HybFoldSetupC,
) -> Result<(), SiftError> {
    unsafe {
        let is_table = index.is_null();
        let host = if is_table { heap } else { index };
        let hm = rel_meta_info(host)?;
        let body = with_f1_rel(hm.oid, is_table, |rel| -> Result<(), SiftError> {
            let rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.rel, b0: is_table).try_run()?;
            let lay = rlay.p3.cast::<SiftSrcLayoutC>();
            let mut a = SiftSrcFoldArgsC {
                spec: spec.cast(),
                group: g.cast(),
                stats: stats.cast(),
                star: ptr::null_mut(),
                rows: ptr::null_mut(),
                gate: ptr::null(),
                emit: None,
                emit_arg: ptr::null_mut(),
                host: host.cast(),
                is_table,
                quals: ptr::null_mut(),
                estate: ptr::null_mut(),
            };
            let fold = create_fold(cx.cast(), c"sift f1 fold", &mut a)?;
            let rin =
                pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: fold).try_run()?;
            let inp = &*rin.p2.cast::<SiftAggInputC>();
            let out = &mut *out;
            out.fold = fold;
            out.ncols = inp.ncols;
            out.npub = 0;
            for i in 0..inp.ncols as usize {
                let c: &SiftAggInColC = &inp.col[i];
                let catt = c_int::from(c.attno);
                let l = if catt == SIFT_AGG_SCORE_ATTNO {
                    ptr::null()
                } else {
                    sift_f1_att_leaf(lay, catt)
                };
                out.attno[i] = catt;
                out.leaf[i] = if !l.is_null() { (*l).id } else { -1 };
                out.scale[i] = if !l.is_null() { (*l).scale } else { 0 };
                out.vtype[i] = c.r#type;
                out.typid[i] = c.typid;
                if catt != SIFT_AGG_SCORE_ATTNO {
                    if l.is_null() {
                        return Err(SiftError::invariant(format!(
                            "the aggregate over the rows of relation {} reads attribute {}, which no leaf of its layout holds",
                            hm.oid, catt
                        )));
                    }
                    let np = out.npub as usize;
                    out.pub_cols[np] = SiftAggFoldColC {
                        attno: catt,
                        leaf: (*l).id,
                        cls: sift_agg_class(c.typid) as u32,
                        scale: c_int::from(c.scale),
                    };
                    out.npub += 1;
                }
            }
            Ok(())
        });
        body
    }
}
pub(crate) unsafe fn sift_cpg_hyb_scaled_numeric(
    x: i64,
    scale: c_int,
    out: &mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 6, i64s_0: x, i32s_3: scale);
    let res = unsafe { r.try_call() };
    if res.is_ok() {
        *out = r.u64s_0 as usize;
    }
    status_from_res(res, eb)
}
pub(crate) unsafe fn sift_cpg_hyb_fold_batch(
    fold: *mut c_void,
    stats: *mut CSiftAggScanStats,
    n: c_int,
    vecs: *mut SiftVecC,
    mask: *const u64,
    tags: *const u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut b = SiftAggBatchC::default();
        b.n = n as u16;
        b.col = vecs.cast();
        b.mask = mask;
        b.tag = tags;
        (*stats.cast::<crate::execution_kernels::agg_abi::CSiftAggScanStats>()).rows += n as u64;
        let mut r = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 2, p0: fold, p1: ptr::from_mut(&mut b), b0: false);
        status_from_res(r.try_call(), eb)
    }
}
/* ---- `f1_hybrid_ops` vtable callbacks ---- */
pub unsafe extern "C" fn sift_rs_f1_hyb_scan_entry(
    s: *const HybridScan,
    sink: sift_pg_agg_exec::abi::spec::SiftHybridSink,
    arg: *mut c_void,
) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_f1_hybrid_scan(s, sink, arg)) };
}
pub unsafe extern "C" fn sift_rs_f1_hyb_survey_entry(s_p: *const HybridScan) -> u64 {
    let mut out = 1u64;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let s = &*s_p;
            let is_t = s.index.is_null();
            let host = if is_t { s.heap } else { s.index };
            let hm = rel_meta_info(host)?;
            let st = with_f1_rel(hm.oid, is_t, |rel| {
                let mut st: SiftSrcStatsC = MaybeUninit::zeroed().assume_init();
                let _rst = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 2, p0: rel.rel, p3: ptr::from_mut(&mut st), b0: is_t).try_run()?;
                Ok(st)
            })?;
            out = (st.nrows as u64 / SIFT_GRANULE_ROWS as u64).max(1);
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_rs_f1_hyb_table_has_preds(
    q: *const sift_abi::handles::SiftStoreQuals,
) -> bool {
    !q.is_null() && !unsafe { (*q.cast::<SiftStoreQualsC>()).clauses.is_null() }
}
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_begin_entry(
    spec: *const sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    g: *mut sift_pg_agg_exec::group::abi::CSiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    _snap: *mut sift_abi::HostSnap,
    stats: *mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    recheck: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    recheck_arg: *mut c_void,
) -> *mut sift_abi::handles::SiftAggScan {
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null_mut(), |out| {
            sift_rs_f1_hyb_fold_begin(crate::engine::misc_driver::SiftRsF1HybFoldBeginArgs {
                spec,
                g,
                heap,
                index,
                stats,
                recheck,
                recheck_arg,
                out_state: out,
            })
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
        pg_result(ptr::null_mut(), || {
            sift_rs_f1_hyb_fold_batch(f, tid, live, maybe, views.cast(), score, total)
        });
    }
}
pub unsafe extern "C" fn sift_rs_f1_hyb_fold_end_entry(f: *mut sift_abi::handles::SiftAggScan) {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_f1_hyb_fold_end(f)) };
}
/* ---- Scope helpers & `sift_f1_scope_ops` callbacks ---- */
pub(crate) fn sift_cpg_scope_key_code(typid: u32, d: usize) -> i64 {
    unsafe { sift_scope_key_code(typid, ptr::null_mut(), d) }
}
pub(crate) fn sift_cpg_scope_key_datum(typid: u32, code: i64) -> usize {
    unsafe { sift_scope_key_datum(typid, ptr::null_mut(), code) }
}
pub(crate) struct SiftCpgScopeKeyPairsArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) rel: *mut HostRel,
    pub(crate) ord: c_int,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) codes: *const i64,
    pub(crate) ncodes: c_int,
    pub(crate) pairs_out: *mut *const SiftScopePairC,
    pub(crate) n_out: &'a0 mut u32,
}
pub(crate) unsafe fn sift_cpg_scope_key_pairs(
    SiftCpgScopeKeyPairsArgs {
        heap,
        rel,
        ord,
        snap,
        codes,
        ncodes,
        pairs_out,
        n_out,
    }: SiftCpgScopeKeyPairsArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let rsp = pg::scan_scope_specs(rel)?;
        let sp = &*rsp.cast::<SiftScopeSpecsHeadC>();
        let kname = (*sp.s[ord as usize]).key_name;
        sift_rs_scope_key_pairs(SiftRsScopeKeyPairsArgs {
            heap,
            index: rel,
            key_name: kname,
            km: ptr::null_mut(),
            snap,
            keys: codes,
            nkeys: ncodes,
            n: n_out,
            out: pairs_out.cast(),
        })
    }
}
pub(crate) unsafe fn sift_cpg_scope_alloc_members(
    n: u32,
    mem_out: &mut *mut usize,
    nk_out: &mut *mut u32,
) -> Result<(), SiftError> {
    let cnt = n.max(1) as usize;
    unsafe {
        *mem_out = palloc_cur(cnt * size_of::<usize>(), false)?.cast();
        *nk_out = palloc_cur(cnt * size_of::<u32>(), false)?.cast();
    }
    Ok(())
}
pub unsafe extern "C" fn sift_rs_f1_scp_readable(rel: *mut HostRel) -> bool {
    let mut out = false;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let rm = rel_meta_info(rel)?;
            if rm.relkind as u32 == RELKIND_INDEX {
                let rsp = pg::scan_scope_specs(rel)?;
                out = !rsp.is_null();
            }
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_rs_f1_scp_count(rel: *mut HostRel) -> c_int {
    let mut out = 0;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let rsp = pg::scan_scope_specs(rel)?;
            out = (*rsp.cast::<SiftScopeSpecsHeadC>()).n;
            Ok(())
        });
    }
    out
}
pub unsafe extern "C" fn sift_rs_f1_scp_member_col(rel: *mut HostRel, ord: c_int) -> c_int {
    let mut col = 0;
    unsafe {
        pg_result(ptr::null_mut(), || {
            let rm = rel_meta_info(rel)?;
            let rsp = pg::scan_scope_specs(rel)?;
            let sp = &*rsp.cast::<SiftScopeSpecsHeadC>();
            let fk_nm = (*sp.s[ord as usize]).fk;
            let mut ran =
                pg_leaf!(RootFormat; i32s_0: 10, u32s_0: rm.indrelid, p0: fk_nm.cast_mut());
            ran.try_call()?;
            let fk = ran.i32s_2 as i16;
            for i in 0..rm.natts as usize {
                if *rm.indkey.add(i) == fk {
                    let rtd =
                        pg_leaf!(RootDescriptor; i32s_0: (i + 1) as i32, p0: rel).try_run()?;
                    col = if sift_conn_integer_type(rtd.u32s_0) {
                        (i + 1) as c_int
                    } else {
                        0
                    };
                    break;
                }
            }
            Ok(())
        });
    }
    col
}
pub unsafe extern "C" fn sift_rs_f1_scp_key_codes(kt: u32, t: u32) -> bool {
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
    _q: *const sift_abi::handles::ScanKeyData,
    _nq: c_int,
    _cx: *mut HostMemCtx,
    bk: bool,
    out: *mut sift_abi::handles::SiftScopeMembers,
    rt: *mut *const sift_abi::handles::SiftScopeRouter,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_f1_scope_key_members(SiftRsF1ScopeKeyMembersArgs {
                heap,
                rel,
                ord,
                snap,
                key_type: kt,
                keys: ks,
                nkeys: nk,
                member_type: mt,
                by_key: bk,
                out: out.cast(),
                router: rt.cast(),
            })
        });
    }
}
pub(super) unsafe fn create_fold(
    cx: *mut sift_abi::HostMemCtx,
    name: &'static core::ffi::CStr,
    a: &mut SiftSrcFoldArgsC,
) -> Result<*mut c_void, SiftError> {
    let rfcx = unsafe {
        pg_leaf!(RootMemory; i32s_0: 0, p0: cx, p1: name.as_ptr().cast_mut(), b1: true).try_run()?
    };
    let mut rfn =
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 0, p0: ptr::from_mut(a), p1: rfcx.p2);
    unsafe { rfn.try_call()? };
    Ok(rfn.p2)
}
