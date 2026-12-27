//! `SIFT_HOST_TRY`-guarded Format 1 engine SQL test harnesses
//! (`sift_test_f1_{ops,topn,unnest,match}`, gated under `#[cfg(feature = "testing")]`).

#![cfg(feature = "testing")]

use crate::abi::pg_req::{
    ParallelJson, ParallelPlanner, ParallelWorker, RootArgument, RootDescriptor, RootOpen, RootPage,
};
use crate::leaf::pg;
use core::ffi::{CStr, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg_leaf;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::pg_req::{ERRCODE_INTERNAL_ERROR, ERRCODE_WRONG_OBJECT_TYPE};
use crate::abi::src::{SiftAggInColC, SiftAggInputC, SiftVecC};
use crate::abi::ws::{SiftAggBatchC, SiftF1ScanC};
use crate::amscan::key_to_tid_d;
use crate::amscan::pg_ops::status_from_res;
use crate::col::pg_prim::sift_cpg_active_snap;
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::misc_test_sql::{TestF1OpsInfoC, sift_rs_f1_ext_test_sql};
use crate::engine::pg_cube_ops::sift_rs_f1_pa_keeps_cubes;
use crate::engine::pg_src_jsonb::sift_rs_f1_jb_key_leaf;
use crate::engine::pg_topn::{
    sift_rs_f1_ord_lead_att, sift_rs_f1_ord_scan_rows, sift_rs_f1_ord_sorted_by,
};
use crate::engine::pg_unnest_par::sift_f1_unnest_run;
use crate::engine::{ELEM_UNNEST, SAGG_COUNT_STAR, SAGG_E_RECORDSET};
use crate::execution_kernels::agg_abi::{
    CSiftAggCall, CSiftAggExt, CSiftAggScanStats, CSiftAggSpec,
};
use crate::execution_kernels::group_topk::CSiftAggTopKItem;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, NO_LOCK, cur_mcxt, palloc_cur, pg_error, rel_meta_info, relation_close,
    table_close, table_open,
};
use sift_abi::agg::SVEC_I32;
use sift_pg_agg_exec::expr_str::CSiftAggCol;

use super::DEFAULT_COLLATION;
use sift_abi::pg::{INT4OID, INT8OID, TEXTOID};
use sift_pg_base::abi::consts::SAGG_SRC_ELEM;

unsafe fn active_snap() -> Result<*mut c_void, SiftError> {
    let mut snap = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_cpg_active_snap(&mut snap, &mut eb) };
    crate::common::check_host_st(st, &eb)?;
    Ok(snap)
}

unsafe fn test_ops_of(relid: u32, is_table: bool) -> Result<*const c_void, SiftError> {
    let mut r =
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 8, u32s_0: relid, b0: is_table);
    unsafe { r.try_call()? };
    let ops = r.p1;
    // `SiftStoreOps` starts with `const char *name;`
    let ok = !ops.is_null() && {
        let nm = unsafe { *ops.cast::<*const core::ffi::c_char>() };
        !nm.is_null() && unsafe { CStr::from_ptr(nm).to_bytes() } == b"f1"
    };
    if !ok {
        let mut rn = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: 0, u32s_0: relid);
        let _ = unsafe { rn.try_call() };
        let lbl = if rn.p1.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(rn.p1.cast()) }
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
    let mut r = pg_leaf!(RootOpen; i32s_0: 1, u32s_0: relid, i32s_2: ACCESS_SHARE_LOCK, b0: true);
    unsafe { r.try_call()? };
    let rel = r.p0;
    let heap = if is_table {
        rel
    } else {
        let rm = unsafe { rel_meta_info(rel.cast())? };
        unsafe { table_open(rm.indrelid, ACCESS_SHARE_LOCK)?.cast() }
    };
    Ok((rel, heap))
}

pub(crate) unsafe fn sift_cpg_test_f1_ops_info(
    relid: u32,
    is_table: bool,
    att: c_int,
    out: *mut TestF1OpsInfoC,
) -> Result<(), SiftError> {
    let _ = unsafe { test_ops_of(relid, is_table)? };
    let out = unsafe { &mut *out };
    out.has_ops = true;
    out.sorted_by = unsafe { sift_rs_f1_ord_sorted_by(relid, is_table, &att, 1) };
    out.lead_att = if is_table {
        -1
    } else {
        unsafe { sift_rs_f1_ord_lead_att(relid, false) }
    };
    let mut rkl = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 7, p3: c"k".as_ptr().cast_mut().cast(), b1: true);
    unsafe { rkl.try_call()? };
    out.key_leaf = unsafe { sift_rs_f1_jb_key_leaf(relid, is_table, att, rkl.p2) };
    out.has_unnest = true;
    out.has_cube = unsafe { sift_rs_f1_pa_keeps_cubes(relid, is_table) };
    if out.has_cube {
        out.has_cube = super::cube_abi::with_f1_rel(relid, is_table, |rel| {
            let pa = unsafe { super::pg_cube_ops::preagg_info(rel.rel, is_table)? };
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
                let mut rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: rel.rel.cast(), b0: is_table);
                unsafe { rlay.try_call()? };
                let lay = unsafe { &*rlay.p3.cast::<SiftSrcLayoutC>() };
                out.cube_dim = unsafe { (*lay.leaf.add(dim as usize)).attno };
                out.cube_meas = unsafe { (*lay.leaf.add(meas as usize)).attno };
            }
            Ok(found)
        })?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_test_f1_topn_exec(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    is_table: bool,
    att: c_int,
    desc: bool,
    nulls_first: bool,
    k: c_int,
    has_gt: bool,
    gt_val: i64,
) -> Result<(), SiftError> {
    let ops = unsafe { test_ops_of(relid, is_table)? };
    let (rel, heap) = unsafe { open_rel_must_exist(relid, is_table)? };
    let res = (|| -> Result<(), SiftError> {
        let heap_att = unsafe { heap_attribute(rel.cast(), is_table, att)? };
        let mut rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(heap_att), p0: heap);
        unsafe { rtd.try_call()? };
        let typid = rtd.u32s_0;
        let mut rsrf = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.cast(), b5: true);
        unsafe { rsrf.try_call()? };
        let rsi = rsrf.p1;

        let spec = unsafe { palloc_cur(size_of::<CSiftAggSpec>(), true)? }.cast::<CSiftAggSpec>();
        let key_col = unsafe { palloc_cur(size_of::<CSiftAggCol>(), true)? }.cast::<CSiftAggCol>();
        let mut rop = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 5, u32s_0: typid, p0: if desc { c">" } else { c"<" }.as_ptr().cast_mut().cast());
        unsafe { rop.try_call()? };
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
                sortop: rop.u32s_1,
                collid: if typid == TEXTOID {
                    DEFAULT_COLLATION
                } else {
                    0
                },
                nulls_first,
            };
        }
        let mut sk_buf = [0u64; 10];
        if has_gt {
            let mut rgt = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 5, u32s_0: typid, p0: c">".as_ptr().cast_mut().cast(), p1: sk_buf.as_mut_ptr().cast(), i32s_3: att, i64s_0: gt_val, b0: is_table, b1: !is_table);
            unsafe { rgt.try_call()? };
            if is_table {
                unsafe { (*spec).indexqual = rgt.p1 };
            }
        }
        let mut rrn = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 1, p0: unsafe { cur_mcxt() }.cast(), p1: spec.cast(), b0: true);
        unsafe { rrn.try_call()? };
        let rows = rrn.p1;
        let mut quals_c = ptr::null_mut();
        if is_table {
            let mut rcq = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 1, i32s_2: 23, p0: ops.cast_mut(), p1: heap, p3: unsafe { (*spec).indexqual }, p4: unsafe { (*spec).jsonqual }, b1: false);
            unsafe { rcq.try_call()? };
            quals_c = rcq.p2;
        }
        let mut stats: CSiftAggScanStats = unsafe { MaybeUninit::zeroed().assume_init() };
        let snap = unsafe { active_snap()? };
        unsafe {
            sift_rs_f1_ord_scan_rows(
                spec.cast(),
                rows,
                ptr::null_mut(),
                ptr::null_mut(),
                heap.cast(),
                if is_table {
                    ptr::null_mut()
                } else {
                    rel.cast()
                },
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
        let mut rrf = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 2, p0: rows, b0: true);
        unsafe { rrf.try_call()? };
        let mut rft = pg_leaf!(RootPage; i32s_0: 8, p0: heap);
        let mut rsl = pg_leaf!(RootPage; i32s_0: 8, p0: heap, b1: true);
        unsafe {
            rft.try_call()?;
            rsl.try_call()?;
        }
        let (fetch, slot) = (rft.p1, rsl.p1);
        let mut rank = 0i32;
        let loop_res = (|| -> Result<(), SiftError> {
            loop {
                let mut rnx =
                    pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 2, p0: rows, b3: true);
                unsafe { rnx.try_call()? };
                if !rnx.b2 {
                    break;
                }
                let td = key_to_tid_d(rnx.u64s_0);
                let blk = (u32::from(td.bi_hi) << 16) | u32::from(td.bi_lo);
                let mut rtu = pg_leaf!(RootPage; i32s_0: 9, p0: fetch, p1: snap, p2: slot, u32s_0: blk, u32s_1: u32::from(td.ip_posid));
                unsafe { rtu.try_call()? };
                if !rtu.b0 {
                    return unsafe {
                        pg_error(
                            ERRCODE_INTERNAL_ERROR,
                            "a row the scan kept is not in the heap",
                            None,
                            None,
                        )
                    };
                }
                let mut rg = pg_leaf!(RootPage; i32s_0: 10, p0: slot, i32s_2: i32::from(heap_att));
                unsafe { rg.try_call()? };
                rank += 1;
                let mut vals = [rank as usize, 0usize];
                let nulls = [false, rg.b0];
                if !rg.b0 {
                    let mut ro2 = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 3, u32s_0: typid, u64s_0: rg.u64s_0, b0: true);
                    unsafe { ro2.try_call()? };
                    vals[1] = ro2.u64s_1 as usize;
                }
                unsafe { put_row(rsi, &vals, &nulls)? };
            }
            Ok(())
        })();
        let mut rds = pg_leaf!(RootPage; i32s_0: 7, p0: slot, b1: true);
        let mut rfe = pg_leaf!(RootPage; i32s_0: 7, p0: fetch, b0: true);
        unsafe {
            let _ = rds.try_call();
            let _ = rfe.try_call();
        }
        loop_res
    })();
    if !is_table {
        let _ = unsafe { table_close(heap.cast(), NO_LOCK) };
    }
    let _ = unsafe { relation_close(rel.cast(), NO_LOCK) };
    res
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_test_f1_unnest_exec(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    is_table: bool,
    att: c_int,
    group_att: c_int,
    left: bool,
    recordset: bool,
) -> Result<(), SiftError> {
    let _ = unsafe { test_ops_of(relid, is_table)? };
    let (rel, heap) = unsafe { open_rel_must_exist(relid, is_table)? };
    let res = (|| -> Result<(), SiftError> {
        let heap_att = unsafe { heap_attribute(rel.cast(), is_table, att)? };
        let etype = if recordset {
            INT4OID
        } else {
            let mut rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(heap_att), p0: heap);
            unsafe { rtd.try_call()? };
            let ret = unsafe { pg::get_element_type(rtd.u32s_0) }?;
            ret
        };
        let gtype = if group_att > 0 {
            let gha = unsafe { heap_attribute(rel.cast(), is_table, group_att)? };
            let mut rtd = pg_leaf!(RootDescriptor; i32s_0: i32::from(gha), p0: heap);
            unsafe { rtd.try_call()? };
            rtd.u32s_0
        } else {
            0
        };
        let mut rsrf = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.cast(), b5: true);
        unsafe { rsrf.try_call()? };
        let rsi = rsrf.p1;

        let spec = unsafe { palloc_cur(size_of::<CSiftAggSpec>(), true)? }.cast::<CSiftAggSpec>();
        let x = unsafe { palloc_cur(size_of::<CSiftAggExt>(), true)? }.cast::<CSiftAggExt>();
        let nelem = if recordset { 2 } else { 1 };
        let nkeys = nelem + c_int::from(group_att > 0);
        let key_cols = unsafe { palloc_cur(nkeys as usize * size_of::<CSiftAggCol>(), true)? }
            .cast::<CSiftAggCol>();
        let agg_call =
            unsafe { palloc_cur(size_of::<CSiftAggCall>(), true)? }.cast::<CSiftAggCall>();
        unsafe {
            (*x).unnest = true;
            (*x).elem.r#fn = if recordset {
                SAGG_E_RECORDSET
            } else {
                ELEM_UNNEST
            };
            (*x).elem.attno = att;
            (*x).elem.r#type = etype;
            (*x).elem.left = left;
            (*x).elem.ncols = nelem;
            (*x).elem.col_type[0] = etype;
            (*x).elem.col_type[1] = TEXTOID;
            if recordset {
                let mut rln = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 7, p3: c"a".as_ptr().cast_mut().cast(), p4: c"b".as_ptr().cast_mut().cast(), b2: true);
                rln.try_call()?;
                (*x).elem_names = rln.p2;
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
        let mut rtd = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 6, p0: tps.as_mut_ptr().cast(), i32s_3: nkeys + 1);
        unsafe { rtd.try_call()? };
        let mut rgn = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 1, p0: spec.cast(), p1: unsafe { cur_mcxt() }.cast(), p2: rtd.p1);
        unsafe { rgn.try_call()? };
        let g = rgn.p1;
        let mut reb = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 7, p0: spec.cast());
        unsafe { reb.try_call()? };
        let estate = reb.p1;
        let mut stats: CSiftAggScanStats = unsafe { MaybeUninit::zeroed().assume_init() };
        let snap = unsafe { active_snap()? };
        unsafe {
            sift_f1_unnest_run(
                spec.cast(),
                g,
                heap.cast(),
                if is_table {
                    ptr::null_mut()
                } else {
                    rel.cast()
                },
                ptr::null_mut(),
                0,
                snap,
                ptr::null(),
                ptr::from_mut(&mut stats).cast(),
                ptr::null_mut(),
            );
        }

        let mut rgf = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 2, p0: g, b1: true);
        unsafe {
            {
                let _ = pg::scan_free_executor_state(estate);
            };
            rgf.try_call()?;
        }
        let mut vals = [0usize; 4];
        let mut nulls = [false; 4];
        loop {
            let mut rnx = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 4, i32s_2: 2, p0: g, p1: vals.as_mut_ptr().cast(), p2: nulls.as_mut_ptr().cast());
            unsafe { rnx.try_call()? };
            if !rnx.b2 {
                break;
            }
            let mut out_v = [0usize; 4];
            let mut out_n = [true, true, true, false];
            let mut slot = usize::from(group_att <= 0);
            for i in 0..nkeys as usize {
                out_n[slot] = nulls[i];
                if !nulls[i] {
                    let mut ro = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 3, u32s_0: unsafe { (*key_cols.add(i)).typid }, u64s_0: vals[i] as u64, b0: true);
                    unsafe { ro.try_call()? };
                    out_v[slot] = ro.u64s_1 as usize;
                }
                slot += 1;
            }
            out_v[3] = vals[nkeys as usize];
            unsafe { put_row(rsi, &out_v, &out_n)? };
        }
        Ok(())
    })();
    if !is_table {
        let _ = unsafe { table_close(heap.cast(), NO_LOCK) };
    }
    let _ = unsafe { relation_close(rel.cast(), NO_LOCK) };
    res
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_test_f1_match_extract_tids(
    fcinfo: *mut sift_abi::HostCallInfo,
    relid: u32,
    is_table: bool,
    blks_out: *mut *mut u32,
    offs_out: *mut *mut u16,
    nt_out: *mut c_int,
    filter_out: *mut *mut c_void,
) -> Result<(), SiftError> {
    let _ = unsafe { test_ops_of(relid, is_table)? };
    let mut rarg = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 2, i32s_2: 3, p0: fcinfo.cast(), b1: true, b2: true);
    unsafe { rarg.try_call()? };
    let ra = unsafe { pg::datum_get_array_type_p(rarg.u64s_0, true) }?;
    let nt = ra.6.max(0) as usize;
    let el = ra.4.cast::<usize>();
    let blks = unsafe { palloc_cur(nt.max(1) * size_of::<u32>(), false)? }.cast::<u32>();
    let offs = unsafe { palloc_cur(nt.max(1) * size_of::<u16>(), false)? }.cast::<u16>();
    for i in 0..nt {
        let td = unsafe { &*(*el.add(i) as *const CItemPointerData) };
        unsafe {
            *blks.add(i) = (u32::from(td.bi_hi) << 16) | u32::from(td.bi_lo);
            *offs.add(i) = td.ip_posid;
        }
    }
    let mut rf = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 7, p0: unsafe { cur_mcxt() }.cast(), b0: true);
    unsafe { rf.try_call()? };
    unsafe {
        *blks_out = blks;
        *offs_out = offs;
        *nt_out = nt as c_int;
        *filter_out = rf.p1;
    }
    Ok(())
}

pub(crate) unsafe fn sift_cpg_test_f1_filter_add_page(
    f: *mut c_void,
    blk: u32,
    offmask: *const u64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 7, p0: f, u32s_0: blk, p1: offmask.cast_mut().cast(), b0: false);
    status_from_res(unsafe { r.try_call() }, eb)
}

pub(crate) unsafe fn sift_cpg_test_f1_match_scan(
    rsi: *mut c_void,
    relid: u32,
    is_table: bool,
    att: c_int,
    f: *mut c_void,
) -> Result<(), SiftError> {
    let (rel, _) = unsafe { open_rel_must_exist(relid, is_table)? };
    let res = (|| -> Result<(), SiftError> {
        let heap_att = unsafe { heap_attribute(rel.cast(), is_table, att)? };
        let mut inp: SiftAggInputC = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut rini = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: ptr::from_mut(&mut inp).cast(), p1: rel, b0: is_table, b1: !is_table);
        unsafe { rini.try_call()? };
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
        let mut rso = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: unsafe { cur_mcxt() }.cast(), p1: snap, p2: ptr::from_mut(&mut inp).cast(), p4: ptr::from_mut(&mut scan).cast());
        unsafe { rso.try_call()? };
        let src = rso.p2;
        let loop_res = (|| -> Result<(), SiftError> {
            let mut b: SiftAggBatchC = unsafe { MaybeUninit::zeroed().assume_init() };
            loop {
                let mut rnx = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, p1: ptr::from_mut(&mut b).cast(), b0: true);
                unsafe { rnx.try_call()? };
                if !rnx.b1 {
                    break;
                }
                for r in 0..b.n as usize {
                    if !b.mask.is_null() && ((unsafe { *b.mask.add(r >> 6) } >> (r & 63)) & 1) == 0
                    {
                        continue;
                    }
                    let mut val = 0usize;
                    let mut isnull = false;
                    let mut rft = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, u64s_0: unsafe { *b.tag.add(r) }, p1: ptr::from_ref(&heap_att).cast_mut().cast(), i32s_3: 1, p2: ptr::from_mut(&mut val).cast(), p3: ptr::from_mut(&mut isnull).cast());
                    unsafe { rft.try_call()? };
                    if !rft.b3 {
                        continue;
                    }
                    let v0 = unsafe { *(*b.col.cast::<SiftVecC>()).data.cast::<i32>().add(r) }
                        as u32 as usize;
                    let vals = [v0, val];
                    let nulls = [false, isnull];
                    unsafe { put_row(rsi, &vals, &nulls)? };
                }
            }
            Ok(())
        })();
        let mut rcl = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, b1: true);
        let _ = unsafe { rcl.try_call() };
        loop_res
    })();
    let _ = unsafe { relation_close(rel.cast(), NO_LOCK) };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f1_ops(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        pg_result_out(ptr::null_mut(), 0usize, |out| {
            sift_rs_f1_ext_test_sql(0, fcinfo, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f1_topn(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        pg_result_out(ptr::null_mut(), 0usize, |out| {
            sift_rs_f1_ext_test_sql(1, fcinfo, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f1_unnest(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        pg_result_out(ptr::null_mut(), 0usize, |out| {
            sift_rs_f1_ext_test_sql(2, fcinfo, out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f1_match(fcinfo: *mut sift_abi::HostCallInfo) -> usize {
    unsafe {
        pg_result_out(ptr::null_mut(), 0usize, |out| {
            sift_rs_f1_ext_test_sql(3, fcinfo, out)
        })
    }
}

unsafe fn put_row<const N: usize>(
    rsi: *mut c_void,
    vals: &[usize; N],
    nulls: &[bool; N],
) -> Result<(), SiftError> {
    let mut eb2 = SiftErrBuf::zeroed();
    let st = unsafe {
        crate::col::pg_prim::sift_cpg_srf_put(rsi, vals.as_ptr(), nulls.as_ptr(), &mut eb2)
    };
    crate::common::check_host_st(st, &eb2)
}

unsafe fn heap_attribute(rel: *mut HostRel, is_table: bool, att: c_int) -> Result<i16, SiftError> {
    let rm = unsafe { rel_meta_info(rel)? };
    let heap_att = if is_table {
        att as i16
    } else {
        unsafe { *rm.indkey.add((att - 1) as usize) }
    };
    Ok(heap_att)
}
