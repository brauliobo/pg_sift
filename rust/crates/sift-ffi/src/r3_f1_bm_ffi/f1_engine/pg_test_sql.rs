//! `SIFT_HOST_TRY`-guarded Format 1 engine SQL test harnesses
//! (`sift_test_f1_{ops,topn,unnest,match}`, gated under `#[cfg(feature = "testing")]`).

#![cfg(feature = "testing")]

use core::ffi::{CStr, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::flip2_f1::reader_preagg::SiftSrcPreaggC;
use crate::flip2_f1::store_card::SiftSrcLayoutC;
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggExt, CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::group_topk::CSiftAggTopKItem;
use crate::r3_col_ffi::pg_prim::sift_cpg_active_snap;
use crate::r3_f1_bm_ffi::f1_engine::misc_test_sql::{TestF1OpsInfoC, sift_rs_f1_ext_test_sql};
use crate::r3_f1_bm_ffi::f1_engine::pg_cube_ops::sift_rs_f1_pa_keeps_cubes;
use crate::r3_f1_bm_ffi::f1_engine::pg_gorder::SiftF1RelC;
use crate::r3_f1_bm_ffi::f1_engine::pg_src_jsonb::sift_rs_f1_jb_key_leaf;
use crate::r3_f1_bm_ffi::f1_engine::pg_topn::{
    sift_rs_f1_ord_lead_att, sift_rs_f1_ord_scan_rows, sift_rs_f1_ord_sorted_by,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_unnest_par::sift_f1_unnest_run;
use crate::r3_f1_bm_ffi::f1_engine::{SAGG_COUNT_STAR, SAGG_E_RECORDSET, SAGG_E_UNNEST, SVEC_I32};
use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_INTERNAL_ERROR, ERRCODE_WRONG_OBJECT_TYPE, SiftF1APgReq, f1a2_try, pg_rs_call,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, cur_mcxt, palloc_cur, pg_error,
    rel_meta_info, relation_close, table_close, table_open,
};
use crate::r3_f1_ws_ffi::abi::{SiftAggBatchC, SiftF1ScanC};
use crate::r3_f1_ws_ffi::abi_src::{SiftAggInColC, SiftAggInputC, SiftVecC};
use crate::r3_f1_ws_ffi::amscan::key_to_tid_d;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};

use crate::agg_core::consts::SAGG_SRC_ELEM;
use crate::r3_apv_ffi::core_a::DEFAULT_COLLATION_OID;
use sift_abi::pg::{INT4OID, INT8OID, TEXTOID};

unsafe fn active_snap() -> Result<*mut c_void, SiftError> {
    let mut snap = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_cpg_active_snap(&mut snap, &mut eb) };
    crate::r3_f1_bm_ffi::check_host_st(st, &eb)?;
    Ok(snap)
}

unsafe fn test_ops_of(relid: u32, is_table: bool) -> Result<*const c_void, SiftError> {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 4)
        .i(2, 8)
        .u(0, relid)
        .b(0, is_table);
    unsafe { f1a2_try(3, &mut r)? };
    let ops = r.p[1];
    // `SiftStoreOps` starts with `const char *name;`
    let ok = !ops.is_null() && {
        let nm = unsafe { *ops.cast::<*const core::ffi::c_char>() };
        !nm.is_null() && unsafe { CStr::from_ptr(nm).to_bytes() } == b"f1"
    };
    if !ok {
        let mut rn = SiftF1APgReq::sub(1).i(1, 0).i(2, 0).u(0, relid);
        let _ = unsafe { f1a2_try(0, &mut rn) };
        let lbl = if rn.p[1].is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(rn.p[1].cast()) }
                .to_str()
                .unwrap_or("")
        };
        return unsafe {
            pg_error(
                ERRCODE_WRONG_OBJECT_TYPE,
                &format!("Format 1 does not own relation {lbl}"),
                None,
                None,
            )
        }
        .map(|()| ptr::null());
    }
    Ok(ops)
}

unsafe fn open_rel_must_exist(
    relid: u32,
    is_table: bool,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut r = SiftF1APgReq::sub(1)
        .u(0, relid)
        .i(2, ACCESS_SHARE_LOCK)
        .b(0, true);
    unsafe { call3(8, &mut r)? };
    let rel = r.p[0];
    let heap = if is_table {
        rel
    } else {
        let rm = unsafe { rel_meta_info(rel)? };
        unsafe { table_open(rm.indrelid, ACCESS_SHARE_LOCK)? }
    };
    Ok((rel, heap))
}

pub(crate) unsafe fn sift_cpg_test_f1_ops_info(
    relid: u32,
    is_table: bool,
    att: c_int,
    out: *mut TestF1OpsInfoC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let _ = unsafe { test_ops_of(relid, is_table)? };
            let out = unsafe { &mut *out };
            out.has_ops = true;
            out.sorted_by = unsafe { sift_rs_f1_ord_sorted_by(relid, is_table, &att, 1) };
            out.lead_att = if is_table {
                -1
            } else {
                unsafe { sift_rs_f1_ord_lead_att(relid, false) }
            };
            let mut rkl = SiftF1APgReq::sub(1)
                .i(1, 0)
                .i(2, 7)
                .p(3, c"k".as_ptr().cast_mut().cast())
                .b(1, true);
            unsafe { f1a2_try(3, &mut rkl)? };
            out.key_leaf = unsafe { sift_rs_f1_jb_key_leaf(relid, is_table, att, rkl.p[2]) };
            out.has_unnest = true;
            out.has_cube = unsafe { sift_rs_f1_pa_keeps_cubes(relid, is_table) };
            if out.has_cube {
                let mut rel = SiftF1RelC {
                    rel: ptr::null_mut(),
                    heap: ptr::null_mut(),
                };
                let mut rop = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .u(0, relid)
                    .b(0, true)
                    .b(1, is_table);
                unsafe { f1a2_try(2, &mut rop)? };
                let mut pa: SiftSrcPreaggC = unsafe { MaybeUninit::zeroed().assume_init() };
                let mut rpa = SiftF1APgReq::sub(1)
                    .i(1, 0)
                    .i(2, 3)
                    .p(0, rel.rel)
                    .p(3, ptr::from_mut(&mut pa).cast())
                    .b(0, is_table);
                let _ = unsafe { f1a2_try(2, &mut rpa) };
                let mut found = false;
                let (mut dim, mut meas) = (-1, -1);
                for d in 0..pa.ndims as usize {
                    if pa.aggs && !found && !pa.dim[d].ktab && pa.dim[d].nmeas > 0 {
                        dim = pa.dim[d].leaf;
                        meas = pa.dim[d].meas[0];
                        found = true;
                    }
                }
                if found {
                    let mut rlay = SiftF1APgReq::sub(1)
                        .i(1, 0)
                        .i(2, 1)
                        .p(0, rel.rel)
                        .b(0, is_table);
                    unsafe { f1a2_try(2, &mut rlay)? };
                    let lay = unsafe { &*rlay.p[3].cast::<SiftSrcLayoutC>() };
                    out.cube_dim = unsafe { (*lay.leaf.add(dim as usize)).attno };
                    out.cube_meas = unsafe { (*lay.leaf.add(meas as usize)).attno };
                }
                let mut rcl = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .p(0, ptr::from_mut(&mut rel).cast())
                    .b(0, false);
                let _ = unsafe { f1a2_try(2, &mut rcl) };
                out.has_cube = found;
            }
            Ok(())
        })(),
        eb,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_test_f1_topn_exec(
    fcinfo: *mut c_void,
    relid: u32,
    is_table: bool,
    att: c_int,
    desc: bool,
    nulls_first: bool,
    k: c_int,
    has_gt: bool,
    gt_val: i64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let ops = unsafe { test_ops_of(relid, is_table)? };
            let (rel, heap) = unsafe { open_rel_must_exist(relid, is_table)? };
            let res = (|| -> Result<(), SiftError> {
                let rm = unsafe { rel_meta_info(rel)? };
                let heap_att = if is_table {
                    att as i16
                } else {
                    unsafe { *rm.indkey.add((att - 1) as usize) }
                };
                let mut rtd = SiftF1APgReq::sub(i32::from(heap_att)).p(0, heap);
                unsafe { call3(4, &mut rtd)? };
                let typid = rtd.u32s[0];
                let mut rsrf = SiftF1APgReq::sub(0).p(0, fcinfo).b(5, true);
                unsafe { call3(11, &mut rsrf)? };
                let rsi = rsrf.p[1];

                let spec =
                    unsafe { palloc_cur(size_of::<CSiftAggSpec>(), true)? }.cast::<CSiftAggSpec>();
                let key_col =
                    unsafe { palloc_cur(size_of::<CSiftAggCol>(), true)? }.cast::<CSiftAggCol>();
                let mut rop = SiftF1APgReq::sub(0)
                    .i(1, 4)
                    .i(2, 5)
                    .u(0, typid)
                    .p(0, if desc { c">" } else { c"<" }.as_ptr().cast_mut().cast());
                unsafe { f1a2_try(3, &mut rop)? };
                unsafe {
                    (*key_col).attno = att;
                    (*key_col).typid = typid;
                    (*spec).relid = relid;
                    (*spec).is_table = is_table;
                    (*spec).nkeys = 1;
                    (*spec).key = key_col;
                    (*spec).rows = true;
                    (*spec).topk = k as u32;
                    (*spec).ntopk = 1;
                    (*spec).topk_item[0] = CSiftAggTopKItem {
                        pos: 0,
                        sortop: rop.u32s[1],
                        collid: if typid == TEXTOID {
                            DEFAULT_COLLATION_OID
                        } else {
                            0
                        },
                        nulls_first,
                    };
                }
                let mut sk_buf = [0u64; 10];
                if has_gt {
                    let mut rgt = SiftF1APgReq::sub(0)
                        .i(1, 4)
                        .i(2, 5)
                        .u(0, typid)
                        .p(0, c">".as_ptr().cast_mut().cast())
                        .p(1, sk_buf.as_mut_ptr().cast())
                        .i(3, att)
                        .i64v(0, gt_val)
                        .b(0, is_table)
                        .b(1, !is_table);
                    unsafe { f1a2_try(3, &mut rgt)? };
                    if is_table {
                        unsafe { (*spec).indexqual = rgt.p[1] };
                    }
                }
                let mut rrn = SiftF1APgReq::sub(0)
                    .i(1, 4)
                    .i(2, 1)
                    .p(0, unsafe { cur_mcxt() }.cast())
                    .p(1, spec.cast())
                    .b(0, true);
                unsafe { f1a2_try(3, &mut rrn)? };
                let rows = rrn.p[1];
                let mut quals_c = ptr::null_mut();
                if is_table {
                    let mut rcq = SiftF1APgReq::sub(1)
                        .i(1, 1)
                        .i(2, 23)
                        .p(0, ops.cast_mut())
                        .p(1, heap)
                        .p(3, unsafe { (*spec).indexqual })
                        .p(4, unsafe { (*spec).jsonqual })
                        .b(1, false);
                    unsafe { f1a2_try(2, &mut rcq)? };
                    quals_c = rcq.p[2];
                }
                let mut stats: CSiftAggScanStats = unsafe { MaybeUninit::zeroed().assume_init() };
                let snap = unsafe { active_snap()? };
                unsafe {
                    sift_rs_f1_ord_scan_rows(
                        spec.cast(),
                        rows,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        heap,
                        if is_table { ptr::null_mut() } else { rel },
                        sk_buf.as_mut_ptr().cast(),
                        i32::from(has_gt && !is_table),
                        quals_c,
                        snap,
                        ptr::null(),
                        ptr::from_mut(&mut stats).cast(),
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                }
                let mut rrf = SiftF1APgReq::sub(0).i(1, 4).i(2, 2).p(0, rows).b(0, true);
                unsafe { f1a2_try(3, &mut rrf)? };
                let mut rft = SiftF1APgReq::sub(8).p(0, heap);
                let mut rsl = SiftF1APgReq::sub(8).p(0, heap).b(1, true);
                unsafe {
                    call3(20, &mut rft)?;
                    call3(20, &mut rsl)?;
                }
                let (fetch, slot) = (rft.p[1], rsl.p[1]);
                let mut rank = 0i32;
                let loop_res = (|| -> Result<(), SiftError> {
                    loop {
                        let mut rnx = SiftF1APgReq::sub(0).i(1, 4).i(2, 2).p(0, rows).b(3, true);
                        unsafe { f1a2_try(3, &mut rnx)? };
                        if !rnx.b[2] {
                            break;
                        }
                        let td = key_to_tid_d(rnx.u64s[0]);
                        let blk = (u32::from(td.bi_hi) << 16) | u32::from(td.bi_lo);
                        let mut rtu = SiftF1APgReq::sub(9)
                            .p(0, fetch)
                            .p(1, snap)
                            .p(2, slot)
                            .u(0, blk)
                            .u(1, u32::from(td.ip_posid));
                        unsafe { call3(20, &mut rtu)? };
                        if !rtu.b[0] {
                            return unsafe {
                                pg_error(
                                    ERRCODE_INTERNAL_ERROR,
                                    "a row the scan kept is not in the heap",
                                    None,
                                    None,
                                )
                            };
                        }
                        let mut rg = SiftF1APgReq::sub(10).p(0, slot).i(2, i32::from(heap_att));
                        unsafe { call3(20, &mut rg)? };
                        rank += 1;
                        let v_str = if rg.b[0] {
                            ptr::null_mut()
                        } else {
                            let mut ro = SiftF1APgReq::sub(0)
                                .i(1, 3)
                                .u(0, typid)
                                .u64v(0, rg.u64s[0])
                                .b(0, false);
                            unsafe { f1a2_try(2, &mut ro)? };
                            ro.p[1]
                        };
                        let mut rput = SiftF1APgReq::sub(0)
                            .i(1, 4)
                            .i(2, 1)
                            .p(0, rsi)
                            .i(3, rank)
                            .p(1, v_str)
                            .b(0, rg.b[0]);
                        // Emit (int32 rank, text val) via `sift_cpg_srf_put`!
                        let _ = &mut rput;
                        let mut vals = [rank as usize, 0usize];
                        let nulls = [false, rg.b[0]];
                        if !rg.b[0] {
                            let mut ro2 = SiftF1APgReq::sub(0)
                                .i(1, 3)
                                .u(0, typid)
                                .u64v(0, rg.u64s[0])
                                .b(0, true);
                            unsafe { f1a2_try(2, &mut ro2)? };
                            vals[1] = ro2.u64s[1] as usize;
                        }
                        let mut eb2 = SiftErrBuf::zeroed();
                        let st = unsafe {
                            crate::r3_col_ffi::pg_prim::sift_cpg_srf_put(
                                rsi,
                                vals.as_ptr(),
                                nulls.as_ptr(),
                                &mut eb2,
                            )
                        };
                        crate::r3_f1_bm_ffi::check_host_st(st, &eb2)?;
                    }
                    Ok(())
                })();
                let mut rds = SiftF1APgReq::sub(7).p(0, slot).b(1, true);
                let mut rfe = SiftF1APgReq::sub(7).p(0, fetch).b(0, true);
                unsafe {
                    call3_infallible(20, &mut rds);
                    call3_infallible(20, &mut rfe);
                }
                loop_res
            })();
            if !is_table {
                let _ = unsafe { table_close(heap, NO_LOCK) };
            }
            let _ = unsafe { relation_close(rel, NO_LOCK) };
            res
        })(),
        eb,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_test_f1_unnest_exec(
    fcinfo: *mut c_void,
    relid: u32,
    is_table: bool,
    att: c_int,
    group_att: c_int,
    left: bool,
    recordset: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let _ = unsafe { test_ops_of(relid, is_table)? };
            let (rel, heap) = unsafe { open_rel_must_exist(relid, is_table)? };
            let res = (|| -> Result<(), SiftError> {
                let rm = unsafe { rel_meta_info(rel)? };
                let heap_att = if is_table {
                    att as i16
                } else {
                    unsafe { *rm.indkey.add((att - 1) as usize) }
                };
                let etype = if recordset {
                    INT4OID
                } else {
                    let mut rtd = SiftF1APgReq::sub(i32::from(heap_att)).p(0, heap);
                    unsafe { call3(4, &mut rtd)? };
                    let mut ret = SiftF1APgReq::sub(0).i(1, 3).i(2, 2).u(0, rtd.u32s[0]);
                    unsafe { call1(1, &mut ret)? };
                    ret.u32s[1]
                };
                let gtype = if group_att > 0 {
                    let gha = if is_table {
                        group_att as i16
                    } else {
                        unsafe { *rm.indkey.add((group_att - 1) as usize) }
                    };
                    let mut rtd = SiftF1APgReq::sub(i32::from(gha)).p(0, heap);
                    unsafe { call3(4, &mut rtd)? };
                    rtd.u32s[0]
                } else {
                    0
                };
                let mut rsrf = SiftF1APgReq::sub(0).p(0, fcinfo).b(5, true);
                unsafe { call3(11, &mut rsrf)? };
                let rsi = rsrf.p[1];

                let spec =
                    unsafe { palloc_cur(size_of::<CSiftAggSpec>(), true)? }.cast::<CSiftAggSpec>();
                let x =
                    unsafe { palloc_cur(size_of::<CSiftAggExt>(), true)? }.cast::<CSiftAggExt>();
                let nelem = if recordset { 2 } else { 1 };
                let nkeys = nelem + c_int::from(group_att > 0);
                let key_cols =
                    unsafe { palloc_cur(nkeys as usize * size_of::<CSiftAggCol>(), true)? }
                        .cast::<CSiftAggCol>();
                let agg_call =
                    unsafe { palloc_cur(size_of::<CSiftAggCall>(), true)? }.cast::<CSiftAggCall>();
                unsafe {
                    (*x).unnest = true;
                    (*x).elem.r#fn = if recordset {
                        SAGG_E_RECORDSET
                    } else {
                        SAGG_E_UNNEST
                    };
                    (*x).elem.attno = att;
                    (*x).elem.r#type = etype;
                    (*x).elem.left = left;
                    (*x).elem.ncols = nelem;
                    (*x).elem.col_type[0] = etype;
                    (*x).elem.col_type[1] = TEXTOID;
                    if recordset {
                        let mut rln = SiftF1APgReq::sub(1)
                            .i(1, 0)
                            .i(2, 7)
                            .p(3, c"a".as_ptr().cast_mut().cast())
                            .p(4, c"b".as_ptr().cast_mut().cast())
                            .b(2, true);
                        f1a2_try(3, &mut rln)?;
                        (*x).elem_names = rln.p[2];
                    }
                    (*spec).relid = relid;
                    (*spec).is_table = is_table;
                    (*spec).nkeys = nkeys;
                    (*spec).key = key_cols;
                    (*spec).naggs = 1;
                    (*spec).agg = agg_call;
                    (*spec).ext = x;
                    (*agg_call).kind = SAGG_COUNT_STAR;
                    (*agg_call).restype = INT8OID;
                    let mut at = 0usize;
                    if group_att > 0 {
                        (*key_cols.add(at)).attno = group_att;
                        (*key_cols.add(at)).typid = gtype;
                        at += 1;
                    }
                    for c in 0..nelem as usize {
                        (*key_cols.add(at)).src = SAGG_SRC_ELEM;
                        (*key_cols.add(at)).slot = c as c_int;
                        (*key_cols.add(at)).typid = (*x).elem.col_type[c];
                        at += 1;
                    }
                }
                let mut tps = [0u32; 4];
                for i in 0..nkeys as usize {
                    tps[i] = unsafe { (*key_cols.add(i)).typid };
                }
                tps[nkeys as usize] = INT8OID;
                let mut rtd = SiftF1APgReq::sub(0)
                    .i(1, 4)
                    .i(2, 6)
                    .p(0, tps.as_mut_ptr().cast())
                    .i(3, nkeys + 1);
                unsafe { f1a2_try(3, &mut rtd)? };
                let mut rgn = SiftF1APgReq::sub(0)
                    .i(1, 4)
                    .i(2, 1)
                    .p(0, spec.cast())
                    .p(1, unsafe { cur_mcxt() }.cast())
                    .p(2, rtd.p[1]);
                unsafe { f1a2_try(3, &mut rgn)? };
                let g = rgn.p[1];
                let mut reb = SiftF1APgReq::sub(0).i(1, 4).i(2, 7).p(0, spec.cast());
                unsafe { f1a2_try(3, &mut reb)? };
                let estate = reb.p[1];
                let mut stats: CSiftAggScanStats = unsafe { MaybeUninit::zeroed().assume_init() };
                let snap = unsafe { active_snap()? };
                unsafe {
                    sift_f1_unnest_run(
                        spec.cast(),
                        g,
                        heap,
                        if is_table { ptr::null_mut() } else { rel },
                        ptr::null_mut(),
                        0,
                        snap,
                        ptr::null(),
                        ptr::from_mut(&mut stats).cast(),
                        ptr::null_mut(),
                    );
                }
                let mut rfe = SiftF1APgReq::sub(1).i(1, 1).i(2, 2).p(0, estate);
                let mut rgf = SiftF1APgReq::sub(0).i(1, 4).i(2, 2).p(0, g).b(1, true);
                unsafe {
                    call1_infallible(3, &mut rfe);
                    f1a2_try(3, &mut rgf)?;
                }
                let mut vals = [0usize; 4];
                let mut nulls = [false; 4];
                loop {
                    let mut rnx = SiftF1APgReq::sub(0)
                        .i(1, 4)
                        .i(2, 2)
                        .p(0, g)
                        .p(1, vals.as_mut_ptr().cast())
                        .p(2, nulls.as_mut_ptr().cast());
                    unsafe { f1a2_try(3, &mut rnx)? };
                    if !rnx.b[2] {
                        break;
                    }
                    let mut out_v = [0usize; 4];
                    let mut out_n = [true, true, true, false];
                    let mut slot = usize::from(group_att <= 0);
                    for i in 0..nkeys as usize {
                        out_n[slot] = nulls[i];
                        if !nulls[i] {
                            let mut ro = SiftF1APgReq::sub(0)
                                .i(1, 3)
                                .u(0, unsafe { (*key_cols.add(i)).typid })
                                .u64v(0, vals[i] as u64)
                                .b(0, true);
                            unsafe { f1a2_try(2, &mut ro)? };
                            out_v[slot] = ro.u64s[1] as usize;
                        }
                        slot += 1;
                    }
                    out_v[3] = vals[nkeys as usize];
                    let mut eb2 = SiftErrBuf::zeroed();
                    let st = unsafe {
                        crate::r3_col_ffi::pg_prim::sift_cpg_srf_put(
                            rsi,
                            out_v.as_ptr(),
                            out_n.as_ptr(),
                            &mut eb2,
                        )
                    };
                    crate::r3_f1_bm_ffi::check_host_st(st, &eb2)?;
                }
                Ok(())
            })();
            if !is_table {
                let _ = unsafe { table_close(heap, NO_LOCK) };
            }
            let _ = unsafe { relation_close(rel, NO_LOCK) };
            res
        })(),
        eb,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_test_f1_match_extract_tids(
    fcinfo: *mut c_void,
    relid: u32,
    is_table: bool,
    blks_out: *mut *mut u32,
    offs_out: *mut *mut u16,
    nt_out: *mut c_int,
    filter_out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let _ = unsafe { test_ops_of(relid, is_table)? };
            let mut rarg = SiftF1APgReq::sub(1)
                .i(1, 2)
                .i(2, 3)
                .p(0, fcinfo)
                .b(1, true)
                .b(2, true);
            unsafe { f1a2_try(0, &mut rarg)? };
            let mut ra = SiftF1APgReq::sub(2)
                .i(1, 0)
                .u64v(0, rarg.u64s[0])
                .b(0, true);
            unsafe { call1(1, &mut ra)? };
            let nt = ra.i32s[3].max(0) as usize;
            let el = ra.p[2].cast::<usize>();
            let blks = unsafe { palloc_cur(nt.max(1) * size_of::<u32>(), false)? }.cast::<u32>();
            let offs = unsafe { palloc_cur(nt.max(1) * size_of::<u16>(), false)? }.cast::<u16>();
            for i in 0..nt {
                let td = unsafe { &*(*el.add(i) as *const CItemPointerData) };
                unsafe {
                    *blks.add(i) = (u32::from(td.bi_hi) << 16) | u32::from(td.bi_lo);
                    *offs.add(i) = td.ip_posid;
                }
            }
            let mut rf = SiftF1APgReq::sub(1)
                .i(1, 0)
                .i(2, 7)
                .p(0, unsafe { cur_mcxt() }.cast())
                .b(0, true);
            unsafe { f1a2_try(3, &mut rf)? };
            unsafe {
                *blks_out = blks;
                *offs_out = offs;
                *nt_out = nt as c_int;
                *filter_out = rf.p[1];
            }
            Ok(())
        })(),
        eb,
    )
}

pub(crate) unsafe fn sift_cpg_test_f1_filter_add_page(
    f: *mut c_void,
    blk: u32,
    offmask: *const u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 0)
        .i(2, 7)
        .p(0, f)
        .u(0, blk)
        .p(1, offmask.cast_mut().cast())
        .b(0, false);
    status_from_res(unsafe { f1a2_try(3, &mut r) }, eb)
}

pub(crate) unsafe fn sift_cpg_test_f1_match_scan(
    rsi: *mut c_void,
    relid: u32,
    is_table: bool,
    att: c_int,
    f: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let (rel, _) = unsafe { open_rel_must_exist(relid, is_table)? };
            let res = (|| -> Result<(), SiftError> {
                let rm = unsafe { rel_meta_info(rel)? };
                let heap_att = if is_table {
                    att as i16
                } else {
                    unsafe { *rm.indkey.add((att - 1) as usize) }
                };
                let mut inp: SiftAggInputC = unsafe { MaybeUninit::zeroed().assume_init() };
                let mut rini = SiftF1APgReq::sub(1)
                    .i(1, 0)
                    .i(2, 5)
                    .p(0, ptr::from_mut(&mut inp).cast())
                    .p(1, rel)
                    .b(0, is_table)
                    .b(1, !is_table);
                unsafe { f1a2_try(3, &mut rini)? };
                inp.col[0] = SiftAggInColC {
                    attno: att as i16,
                    typid: INT4OID,
                    r#type: SVEC_I32 as c_int,
                    ..unsafe { MaybeUninit::zeroed().assume_init() }
                };
                inp.ncols = 1;
                let mut scan: SiftF1ScanC = unsafe { MaybeUninit::zeroed().assume_init() };
                scan.keep = f;
                let snap = unsafe { active_snap()? };
                let mut rso = SiftF1APgReq::sub(0)
                    .i(1, 1)
                    .i(2, 4)
                    .p(0, unsafe { cur_mcxt() }.cast())
                    .p(1, snap)
                    .p(2, ptr::from_mut(&mut inp).cast())
                    .p(4, ptr::from_mut(&mut scan).cast());
                unsafe { f1a2_try(3, &mut rso)? };
                let src = rso.p[2];
                let loop_res = (|| -> Result<(), SiftError> {
                    let mut b: SiftAggBatchC = unsafe { MaybeUninit::zeroed().assume_init() };
                    loop {
                        let mut rnx = SiftF1APgReq::sub(0)
                            .i(1, 1)
                            .i(2, 5)
                            .p(0, src)
                            .p(1, ptr::from_mut(&mut b).cast())
                            .b(0, true);
                        unsafe { f1a2_try(3, &mut rnx)? };
                        if !rnx.b[1] {
                            break;
                        }
                        for r in 0..b.n as usize {
                            if !b.mask.is_null()
                                && ((unsafe { *b.mask.add(r >> 6) } >> (r & 63)) & 1) == 0
                            {
                                continue;
                            }
                            let mut val = 0usize;
                            let mut isnull = false;
                            let mut rft = SiftF1APgReq::sub(0)
                                .i(1, 1)
                                .i(2, 5)
                                .p(0, src)
                                .u64v(0, unsafe { *b.tag.add(r) })
                                .p(1, ptr::from_ref(&heap_att).cast_mut().cast())
                                .i(3, 1)
                                .p(2, ptr::from_mut(&mut val).cast())
                                .p(3, ptr::from_mut(&mut isnull).cast());
                            unsafe { f1a2_try(3, &mut rft)? };
                            if !rft.b[3] {
                                continue;
                            }
                            let v0 =
                                unsafe { *(*b.col.cast::<SiftVecC>()).data.cast::<i32>().add(r) }
                                    as u32 as usize;
                            let vals = [v0, val];
                            let nulls = [false, isnull];
                            let mut eb2 = SiftErrBuf::zeroed();
                            let st = unsafe {
                                crate::r3_col_ffi::pg_prim::sift_cpg_srf_put(
                                    rsi,
                                    vals.as_ptr(),
                                    nulls.as_ptr(),
                                    &mut eb2,
                                )
                            };
                            crate::r3_f1_bm_ffi::check_host_st(st, &eb2)?;
                        }
                    }
                    Ok(())
                })();
                let mut rcl = SiftF1APgReq::sub(0).i(1, 1).i(2, 5).p(0, src).b(1, true);
                let _ = unsafe { f1a2_try(3, &mut rcl) };
                loop_res
            })();
            let _ = unsafe { relation_close(rel, NO_LOCK) };
            res
        })(),
        eb,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f1_ops(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_ext_test_sql(0, fcinfo, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f1_topn(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_ext_test_sql(1, fcinfo, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f1_unnest(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_ext_test_sql(2, fcinfo, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f1_match(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_ext_test_sql(3, fcinfo, &mut out, eb)
        })
    };
    out
}
