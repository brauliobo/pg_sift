//! `SIFT_HOST_TRY`-guarded Format 1 global-order walk host, `sift_cpg_gord_op`,
//! Top-N source, and `f1_order_ops` callbacks (`src/host_pg/f1_leaf_a2.c` op 2/3).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI64, Ordering};

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg_pwt_ffi::abi_wt::{
    CSiftAggTopNSource, CSiftAggTopNSpec, CSiftTopNWinRow, CSiftTournOps,
};
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::r3_aex_ffi::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::group_topk::CSiftAggTopKItem;
use crate::r3_aex_ffi::topn_rows::sift_agg_rows_bound;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::f1_engine::cube_abi::SiftF1UnitSinkC;
use crate::r3_f1_bm_ffi::f1_engine::gorder::{GWalkHostCbs, GWalkRunSpec, GWalkWinnersOut};
use crate::r3_f1_bm_ffi::f1_engine::gorder_exec::{
    sift_rs_f1_gwalk_exec, sift_rs_f1_order_scan_rows,
};
use crate::r3_f1_bm_ffi::f1_engine::pg_cal_key::SiftSrcFoldArgsC;
use crate::r3_f1_bm_ffi::f1_engine::{
    sift_rs_eng_int_bound_narrow, sift_rs_eng_strat_range, sift_rs_eng_walk_rows_est,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, cur_mcxt, index_close, index_open,
    list_len, list_nth_ptr, mcxt_delete, mcxt_reset, mcxt_switch, palloc_cur, rel_meta_info,
    table_close, table_open,
};
use crate::r3_f1_ws_ffi::abi::{SiftCHeadEntC, SiftF1ScanC, SiftSrcUnitC};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::amscan::{SiftOrdBoundC, key_to_tid_d};
use crate::r3_f1_ws_ffi::scan::{SIFT_GORD_PIN_MAX, SiftColZoneTestC};
use crate::r3_f1_ws_ffi::store_ops::sift_f1_att_leaf;
use crate::r3_f1_ws_ffi::store_ops_zone::{sift_rs_f1_key_scan, sift_rs_f1_star_prunes};

pub(super) use sift_abi::pg::{
    DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};

pub(super) use crate::agg_pwt_ffi::abi_par::{SIFT_CMP_GT, SIFT_TOURN_MAX_KEYS};
pub(super) use crate::agg1_exec_ffi::SIFT_AGG_MAX_KEYS;
pub(super) use crate::r3_f1_bm_ffi::f1_engine::BT_EQUAL;
pub(super) use crate::r3_f1_bm_ffi::pg_req_a::{
    F1A_FIRST_LOW_INVALID_ATTNO as FIRST_LOW_INVALID_ATTNO, F1A_TAG_CONST as TAG_CONST,
    F1A_TAG_OP_EXPR as TAG_OP_EXPR, F1A_TAG_PARAM as TAG_PARAM, F1A_TAG_SAO_EXPR as TAG_SAO_EXPR,
    F1A_TAG_VAR as TAG_VAR,
};
pub(super) use crate::r3_f1_ws_ffi::abi::{
    COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_TYPE, SIFT_CRUN_HEAD_MAX,
};
pub(super) use crate::r3_f1_ws_ffi::scan::SIFT_CORDER_MAX_ROWS;
pub(super) const GORD_ZONE_TESTS: usize = 8;
pub(super) const GORD_SCAN_MIN: u64 = 4096;
pub(super) const GORD_SCAN_MULT: u64 = 64;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_col_gorder_answered: AtomicI64;
}

#[inline]
pub(super) fn gord_answered(yes: bool) {
    #[cfg(feature = "testing")]
    if yes {
        unsafe { sift_col_gorder_answered.fetch_add(1, Ordering::Relaxed) };
    }
    #[cfg(not(feature = "testing"))]
    let _ = yes;
}

pub(super) use crate::r3_f1_ws_ffi::abi::SiftF1RelC;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftF1GWalkShapeC {
    pub nkeys: c_int,
    pub key: *const CSiftAggCol,
    pub lead: c_int,
    pub collid: u32,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub rows: u64,
    pub skip: u64,
    pub clauses: *mut c_void,
    pub relid: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct SiftF1GWinnersC {
    pub nkeys: c_int,
    pub n: u32,
    pub room: u32,
    pub skipped: u64,
    pub val: *mut usize,
    pub nul: *mut bool,
    pub tid: *mut u64,
    pub examined: u64,
    pub fetched: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftRowsKeepC {
    pub cx: *mut HostMemCtx,
    pub state: *mut c_void,
}

#[repr(C)]
pub(super) struct SiftF1GOrdKeepC {
    pub cx: *mut HostMemCtx,
    pub reader: *mut c_void,
    pub index: u32,
    pub snapshot: *mut c_void,
}

#[repr(C)]
pub(super) struct SiftStoreQualsC {
    pub clauses: *mut c_void,
    pub estate: *mut c_void,
}

#[derive(Copy, Clone)]
pub(super) struct UCol {
    pub att: i16,
    pub leaf: c_int,
    pub typid: u32,
}

pub(super) struct WalkHost {
    pub sh: *const SiftF1GWalkShapeC,
    pub lay: *const SiftSrcLayoutC,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub snapshot: *mut c_void,
    pub leaf: c_int,
    pub heap_att: i16,
    pub typid: u32,
    pub collid: u32,
    pub bound: SiftOrdBoundC,
    pub bounded: Vec<*mut c_void>,
    pub pinned: Vec<*mut c_void>,
    pub zone: [SiftColZoneTestC; GORD_ZONE_TESTS],
    pub nzone: c_int,
    pub att: [i16; SIFT_AGG_MAX_KEYS],
    pub byval: [bool; SIFT_AGG_MAX_KEYS],
    pub typlen: [i16; SIFT_AGG_MAX_KEYS],
    pub ucol: Vec<UCol>,
    pub ucol_leaf: Vec<c_int>,
    pub ukeys: bool,
    pub uquals: bool,
    pub quals: *mut c_void,
    pub econtext: *mut c_void,
    pub uslot: *mut c_void,
    pub slot: *mut c_void,
    pub xslot: *mut c_void,
    pub fetch: *mut c_void,
    pub nblocks: u32,
}

#[inline]
fn oid_is_int(t: u32) -> bool {
    t == INT2OID || t == INT4OID || t == INT8OID
}

#[inline]
pub(super) fn int_key_type(t: u32) -> bool {
    oid_is_int(t) || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID
}

#[inline]
fn key_of(t: u32, d: u64) -> i64 {
    match t {
        INT2OID => (d as i16) as i64,
        INT4OID | DATEOID => (d as i32) as i64,
        _ => d as i64,
    }
}

#[inline]
pub(super) fn key_datum(t: u32, k: i64) -> usize {
    match t {
        INT2OID => (k as i16) as u16 as usize,
        INT4OID | DATEOID => (k as i32) as u32 as usize,
        _ => k as usize,
    }
}

#[inline]
fn bt_commute(strat: i32) -> i32 {
    match strat {
        1 => 5,
        2 => 4,
        3 => 3,
        4 => 2,
        5 => 1,
        _ => 0,
    }
}

pub(super) unsafe fn int_leaf(
    lay: *const SiftSrcLayoutC,
    index: *mut c_void,
    att: i16,
) -> Result<c_int, SiftError> {
    let im = unsafe { rel_meta_info(index)? };
    for c in 0..im.natts as usize {
        if unsafe { *im.indkey.add(c) } == att {
            let lp = unsafe { sift_f1_att_leaf(lay, (c + 1) as c_int) };
            if !lp.is_null() && int_key_type(unsafe { (*lp).typid }) {
                return Ok(unsafe { lp.offset_from((*lay).leaf) as c_int });
            }
            return Ok(-1);
        }
    }
    Ok(-1)
}

pub(super) unsafe fn btree_strategy(opno: u32, typid: u32) -> Result<i32, SiftError> {
    let mut r = SiftF1APgReq::sub(0).i(1, 1).u(0, opno).u(2, typid);
    unsafe { f1a2_try(2, &mut r)? };
    let opf = r.u32s[1];
    let mut rs = SiftF1APgReq::sub(0).i(1, 3).i(2, 6).u(0, opno).u(2, opf);
    unsafe { call1(1, &mut rs)? };
    Ok(rs.u32s[1] as i32)
}

pub(super) unsafe fn cmp_clause(
    n: *mut c_void,
    relid: u32,
    att: &mut i16,
    val: &mut i64,
) -> Result<i32, SiftError> {
    let mut ni = SiftF1APgReq::sub(1).i(1, 0).p(0, n);
    unsafe { call1_infallible(1, &mut ni) };
    if ni.i32s[2] != TAG_OP_EXPR || unsafe { list_len(ni.p[1]) } != 2 {
        return Ok(0);
    }
    let a0 = unsafe { list_nth_ptr(ni.p[1], 0) };
    let a1 = unsafe { list_nth_ptr(ni.p[1], 1) };
    let mut i0 = SiftF1APgReq::sub(1).i(1, 0).p(0, a0);
    let mut i1 = SiftF1APgReq::sub(1).i(1, 0).p(0, a1);
    unsafe {
        call1_infallible(1, &mut i0);
        call1_infallible(1, &mut i1);
    }
    let swap = i0.i32s[2] == TAG_CONST;
    let (vi, ci) = if swap { (&i1, &i0) } else { (&i0, &i1) };
    if vi.i32s[2] != TAG_VAR
        || ci.i32s[2] != TAG_CONST
        || vi.i32s[3] != relid as i32
        || vi.i32s[5] != 0
        || ci.b[0]
        || !int_key_type(vi.u32s[0])
        || !(ci.u32s[0] == vi.u32s[0] || (oid_is_int(ci.u32s[0]) && oid_is_int(vi.u32s[0])))
    {
        return Ok(0);
    }
    let strat = unsafe { btree_strategy(ni.u32s[0], vi.u32s[0])? };
    *att = vi.i32s[4] as i16;
    *val = key_of(ci.u32s[0], ci.u64s[0]);
    Ok(if strat != 0 && swap {
        bt_commute(strat)
    } else {
        strat
    })
}

pub(super) unsafe fn pin_values(
    n: *mut c_void,
    relid: u32,
    strat: i32,
    att: &mut i16,
    vals: &mut [i64; SIFT_GORD_PIN_MAX],
) -> Result<usize, SiftError> {
    let mut ni = SiftF1APgReq::sub(1).i(1, 0).p(0, n);
    unsafe { call1_infallible(1, &mut ni) };
    if ni.i32s[2] != TAG_SAO_EXPR {
        return Ok(usize::from(strat == BT_EQUAL));
    }
    let a0 = unsafe { list_nth_ptr(ni.p[1], 0) };
    let a1 = unsafe { list_nth_ptr(ni.p[1], 1) };
    let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, a0);
    let mut ci = SiftF1APgReq::sub(1).i(1, 0).p(0, a1);
    unsafe {
        call1_infallible(1, &mut vi);
        call1_infallible(1, &mut ci);
    }
    if !ni.b[0]
        || vi.i32s[2] != TAG_VAR
        || ci.i32s[2] != TAG_CONST
        || vi.i32s[3] != relid as i32
        || vi.i32s[5] != 0
        || ci.b[0]
        || !int_key_type(vi.u32s[0])
    {
        return Ok(0);
    }
    let mut ret = SiftF1APgReq::sub(0).i(1, 3).i(2, 2).u(0, ci.u32s[0]);
    unsafe { call1(1, &mut ret)? };
    if ret.u32s[1] != vi.u32s[0] || unsafe { btree_strategy(ni.u32s[0], vi.u32s[0])? } != BT_EQUAL {
        return Ok(0);
    }
    let mut rd = SiftF1APgReq::sub(2).i(1, 0).u64v(0, ci.u64s[0]).b(0, true);
    unsafe { call1(1, &mut rd)? };
    let nel = rd.i32s[3].max(0) as usize;
    if nel == 0 || nel > SIFT_GORD_PIN_MAX {
        return Ok(0);
    }
    let el = rd.p[2].cast::<u64>();
    let nl = rd.p[3].cast::<bool>();
    for i in 0..nel {
        if unsafe { *nl.add(i) } {
            return Ok(0);
        }
        vals[i] = key_of(vi.u32s[0], unsafe { *el.add(i) });
    }
    *att = vi.i32s[4] as i16;
    Ok(nel)
}

pub(super) unsafe fn ucol_add(p: &mut WalkHost, att: i16) -> Result<bool, SiftError> {
    if p.ucol.iter().any(|u| u.att == att) {
        return Ok(true);
    }
    let leaf = unsafe { int_leaf(p.lay, p.index, att)? };
    if leaf < 0 {
        return Ok(false);
    }
    let mut rtd = SiftF1APgReq::sub(i32::from(att)).p(0, p.heap);
    unsafe { call3(4, &mut rtd)? };
    p.ucol.push(UCol {
        att,
        leaf,
        typid: rtd.u32s[0],
    });
    p.ucol_leaf.push(leaf);
    Ok(true)
}

pub(super) unsafe fn walk_shape_init(
    sh: &SiftF1GWalkShapeC,
    index: *mut c_void,
) -> Result<Option<(*const SiftSrcLayoutC, c_int, i16, u32)>, SiftError> {
    let lead = unsafe { &*sh.key.add(sh.lead as usize) };
    let text = lead.typid == TEXTOID && sh.collid != 0;
    if sh.rows == 0
        || sh.rows > u64::from(SIFT_CORDER_MAX_ROWS)
        || !(int_key_type(lead.typid) || text)
    {
        return Ok(None);
    }
    let mut rnh = SiftF1APgReq::sub(0)
        .i(1, 0)
        .i(2, 0)
        .p(0, sh.clauses)
        .u(0, sh.relid);
    unsafe { f1a2_try(2, &mut rnh)? };
    if rnh.b[0] {
        return Ok(None);
    }
    let im = unsafe { rel_meta_info(index)? };
    for i in 0..sh.nkeys as usize {
        let k = unsafe { &*sh.key.add(i) };
        if k.attno > im.natts
            || k.jleaf != 0
            || k.jmember != 0
            || k.derive != 0
            || unsafe { *im.indkey.add((k.attno - 1) as usize) } == 0
        {
            return Ok(None);
        }
    }
    let mut rlay = SiftF1APgReq::sub(1).i(1, 0).i(2, 1).p(0, index).b(0, false);
    unsafe { f1a2_try(2, &mut rlay)? };
    let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
    let lp = unsafe { sift_f1_att_leaf(lay, lead.attno) };
    if lp.is_null() {
        return Ok(None);
    }
    let leaf = unsafe { lp.offset_from((*lay).leaf) as c_int };
    let hatt = unsafe { *im.indkey.add((lead.attno - 1) as usize) };
    let coll = if text { sh.collid } else { 0 };
    Ok(Some((lay, leaf, hatt, coll)))
}

unsafe extern "C" fn gw_prepare_quals(
    hp: *mut c_void,
    grouped: c_int,
    has_quals: *mut bool,
    uquals: *mut bool,
    nucol: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &mut *hp.cast::<WalkHost>() };
            let sh = unsafe { &*p.sh };
            let mut rest: *mut c_void = ptr::null_mut();
            let nc = unsafe { list_len(sh.clauses) };
            for ci in 0..nc {
                let q = unsafe { list_nth_ptr(sh.clauses, ci) };
                let mut said = p.bounded.contains(&q);
                for i in 0..p.bound.npin as usize {
                    if !said && p.bound.pinleaf[i] == grouped && p.pinned[i] == q {
                        said = true;
                    }
                }
                if !said {
                    let mut ra = SiftF1APgReq::sub(3).i(1, 1).i(2, 4).p(0, rest).p(1, q);
                    unsafe { call1(1, &mut ra)? };
                    rest = ra.p[2];
                }
            }
            if !rest.is_null() {
                let mut rpull = SiftF1APgReq::sub(3).i(1, 0).p(1, rest).u(0, sh.relid);
                unsafe { call1(1, &mut rpull)? };
                let atts = rpull.p[0];
                let mut a = -1;
                loop {
                    let mut rn = SiftF1APgReq::sub(3).i(1, 1).i(2, 8).p(0, atts).i(3, a);
                    unsafe { call1_infallible(1, &mut rn) };
                    a = rn.i32s[4];
                    if a < 0 {
                        break;
                    }
                    let att = (a + FIRST_LOW_INVALID_ATTNO) as i16;
                    if att != p.heap_att {
                        p.uquals &= unsafe { ucol_add(p, att)? };
                    }
                }
                let mut req = SiftF1APgReq::sub(0).i(1, 2).i(2, 0).p(0, rest);
                unsafe { f1a2_try(2, &mut req)? };
                p.quals = req.p[1];
                p.econtext = req.p[2];
            }
            unsafe {
                *has_quals = !p.quals.is_null();
                *uquals = p.uquals;
                *nucol = p.ucol.len() as c_int;
            }
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn gw_fetch_confirm(
    hp: *mut c_void,
    entry: *const CItemPointerData,
    isnull: bool,
    key: i64,
    check: bool,
    str_p: *const c_char,
    slen: u32,
    fetched: *mut bool,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &mut *hp.cast::<WalkHost>() };
            let t = unsafe { &*entry };
            let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
            let found = if blk < p.nblocks {
                let mut rf = SiftF1APgReq::sub(9)
                    .p(0, p.fetch)
                    .p(1, p.snapshot)
                    .p(2, p.slot)
                    .u(0, blk)
                    .u(1, u32::from(t.ip_posid));
                unsafe { call3(20, &mut rf)? };
                rf.b[0]
            } else {
                false
            };
            unsafe { *fetched = found };
            if !found {
                unsafe { *ok = false };
                return Ok(());
            }
            let mut rg = SiftF1APgReq::sub(10)
                .p(0, p.slot)
                .i(2, i32::from(p.heap_att));
            unsafe { call3(20, &mut rg)? };
            let hnull = rg.b[0];
            let ans = if hnull != isnull || hnull {
                hnull == isnull
            } else if p.collid != 0 {
                let mut rt = SiftF1APgReq::sub(2).i(1, 1).u64v(0, rg.u64s[0]);
                unsafe { call1(1, &mut rt)? };
                rt.u32s[0] == slen
                    && unsafe {
                        core::slice::from_raw_parts(rt.p[1].cast::<u8>(), slen as usize)
                            == core::slice::from_raw_parts(str_p.cast::<u8>(), slen as usize)
                    }
            } else if !check {
                true
            } else {
                let mut rik = SiftF1APgReq::sub(2)
                    .i(1, 4)
                    .i(2, 2)
                    .u(0, p.typid)
                    .u64v(0, rg.u64s[0]);
                unsafe { call1(0, &mut rik)? };
                rik.i64s[0] == key
            };
            unsafe { *ok = ans };
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn gw_fetch_exact(
    hp: *mut c_void,
    entry: *const CItemPointerData,
    fetched: *mut bool,
    slot_out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &mut *hp.cast::<WalkHost>() };
            let t = unsafe { &*entry };
            let blk = (u32::from(t.bi_hi) << 16) | u32::from(t.bi_lo);
            let found = if blk < p.nblocks {
                let mut rf = SiftF1APgReq::sub(9)
                    .p(0, p.fetch)
                    .p(1, p.snapshot)
                    .p(2, p.xslot)
                    .u(0, blk)
                    .u(1, u32::from(t.ip_posid));
                unsafe { call3(20, &mut rf)? };
                rf.b[0]
            } else {
                false
            };
            unsafe { *fetched = found };
            if !found {
                let im = unsafe { rel_meta_info(p.index)? };
                return Err(SiftError::Invariant {
                    msg: format!(
                        "the heap holds no row at the address ({blk},{}) of an exact entry of index {}",
                        t.ip_posid, im.oid
                    ),
                });
            }
            unsafe { *slot_out = p.xslot };
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn gw_eval_qual(
    hp: *mut c_void,
    sp: *mut c_void,
    pass: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*hp.cast::<WalkHost>() };
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 2)
        .i(2, 1)
        .p(0, p.quals)
        .p(1, p.econtext)
        .p(2, if !sp.is_null() { sp } else { p.slot });
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe { *pass = r.b[0] };
    }
    status_from_res(res, eb)
}

unsafe extern "C" fn gw_fill_unit(
    hp: *mut c_void,
    lead_isnull: bool,
    lead_key: i64,
    lead_str: *const u8,
    lead_slen: u32,
    uv: *const i64,
    ust: *const u8,
    m: u32,
    kk: u32,
    slot_out: *mut *mut c_void,
) {
    let p = unsafe { &*hp.cast::<WalkHost>() };
    let mut rs = SiftF1APgReq::sub(0).i(1, 5).p(0, p.uslot);
    let _ = unsafe { f1a2_try(2, &mut rs) };
    let vals = rs.p[1].cast::<usize>();
    let nulls = rs.p[2].cast::<bool>();
    let natts = rs.i32s[2] as usize;
    unsafe {
        ptr::write_bytes(nulls, 1, natts);
        *nulls.add((p.heap_att - 1) as usize) = lead_isnull;
        *vals.add((p.heap_att - 1) as usize) = if lead_isnull {
            0
        } else if p.collid != 0 {
            let mut rt = SiftF1APgReq::sub(2)
                .i(1, 4)
                .i(2, 3)
                .p(0, lead_str.cast_mut().cast())
                .u(0, lead_slen)
                .b(1, true);
            call1_infallible(0, &mut rt);
            rt.u64s[0] as usize
        } else {
            key_datum(p.typid, lead_key)
        };
        for (c, uc) in p.ucol.iter().enumerate() {
            let at = c * (m as usize) + (kk as usize);
            let isn = *ust.add(at) == 2;
            *nulls.add((uc.att - 1) as usize) = isn;
            *vals.add((uc.att - 1) as usize) = if isn {
                0
            } else {
                key_datum(uc.typid, *uv.add(at))
            };
        }
        let mut rsv = SiftF1APgReq::sub(0).i(1, 5).p(0, p.uslot).b(2, true);
        let _ = f1a2_try(2, &mut rsv);
        *slot_out = p.uslot;
    }
}

unsafe extern "C" fn gw_extract_keys(
    hp: *mut c_void,
    sp: *mut c_void,
    val: *mut usize,
    nul: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &*hp.cast::<WalkHost>() };
            let slot = if !sp.is_null() { sp } else { p.slot };
            let nkeys = unsafe { (*p.sh).nkeys } as usize;
            for j in 0..nkeys {
                let mut rg = SiftF1APgReq::sub(10).p(0, slot).i(2, i32::from(p.att[j]));
                unsafe { call3(20, &mut rg)? };
                unsafe {
                    *nul.add(j) = rg.b[0];
                    *val.add(j) = if rg.b[0] {
                        0
                    } else {
                        let mut rc = SiftF1APgReq::sub(2)
                            .i(1, 4)
                            .i(2, 3)
                            .u64v(0, rg.u64s[0])
                            .b(2, p.byval[j])
                            .i(3, i32::from(p.typlen[j]));
                        call1(0, &mut rc)?;
                        rc.u64s[0] as usize
                    };
                }
            }
            Ok(())
        })(),
        eb,
    )
}

unsafe extern "C" fn gw_lead_datum(
    hp: *mut c_void,
    isnull: bool,
    key: i64,
    str_p: *const u8,
    slen: u32,
    val: *mut usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let p = unsafe { &*hp.cast::<WalkHost>() };
            let d = if isnull {
                0
            } else if p.collid != 0 {
                let mut rt = SiftF1APgReq::sub(2)
                    .i(1, 4)
                    .i(2, 3)
                    .p(0, str_p.cast_mut().cast())
                    .u(0, slen)
                    .b(1, true);
                unsafe { call1(0, &mut rt)? };
                rt.u64s[0] as usize
            } else {
                key_datum(p.typid, key)
            };
            unsafe { *val = d };
            Ok(())
        })(),
        eb,
    )
}

pub(super) static GW_CBS: GWalkHostCbs = GWalkHostCbs {
    prepare_quals: gw_prepare_quals,
    fetch_confirm: gw_fetch_confirm,
    fetch_exact_slot: gw_fetch_exact,
    eval_cur_slot_qual: gw_eval_qual,
    fill_unit_slot: gw_fill_unit,
    extract_keys: gw_extract_keys,
    lead_datum: gw_lead_datum,
};
