//! Rust migrated orchestration for `agg_two_core_ffi` (part B: cohort costing, quals, PlanState inspect, spine/jexpr/slot).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListPart;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_DATUM_OP, A_EXPR_PRED, A_LIST_OP, A_MEM_TRACKER, A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE,
    A_STR_NODE, A_SYSCACHE_OP, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, call_c, pg_list_free,
    pg_list_len, pg_list_nth, pg_mcxt_current, pg_mcxt_switch, pg_pfree,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::group_abi::CSiftMemTracker;
use crate::r3_f2as_ffi::agg_cohort_kmap_ffi::sift_rs_two_whole_month_days;
use crate::r3_f2as_ffi::agg_two_core_ffi::abi::{
    CSiftAggBound, CSiftAggPgIn, CSiftAggPgItem, CSiftDerivedListBindCtx, CTwoPreaggCtx, CTwoPsStep,
};
use crate::r3_f2as_ffi::sift_host_pg_mcxt_reset;

use crate::f2::agg::consts::SIFT_AGG_MAX_BOUNDS;
use crate::f2::agg::consts::SIFT_AGG_MAX_COLS;
use crate::f2::agg::consts::SIFT_MEM_MAX_BLOCK;
use crate::f2::storage::abi::consts::BTEQUAL_STRATEGY;
use crate::pg::pg_special_vars;

// PG NodeTag constants (verified in PG 17/18/19 `nodes/nodetags.h`? NEVER guess NodeTag values!
// Instead use a tiny tag helper OR match via `leaf_c`!).
// Wait: let's check `two_ps_inspect` — PG NodeTag numbers change across PG 17/18/19!
// So let's return small stable kind ints in `leaf_c` op 202 w=1 (`s[2]`: 1=Append/MergeAppend, 2=NestLoop, 3=Hash/MergeJoin, 4=Subquery/CteScan, 5=CustomScan, 6=IndexOnlyScan, 7=IndexScan, 8=BitmapHeapScan)!
// That is 100% PG-version-independent!

unsafe fn two_bt_eq(op: u32, vt: u32, err: *mut SiftErrBuf) -> bool {
    let mut bf = F2AggLeafArgs::default().ws_arr([7, vt]).bs_arr([true]);
    if unsafe { call_a(A_TYPE_OP, &mut bf, err) } != SiftStatus::Ok || bf.w[0] == 0 {
        return false;
    }
    let mut st = F2AggLeafArgs::default().ws_arr([10, bf.w[0], op]);
    unsafe { call_a(A_TYPE_OP, &mut st, err) == SiftStatus::Ok && st.s[0] == BTEQUAL_STRATEGY }
}

#[derive(Copy, Clone)]
struct BVar {
    varno: i32,
    attno: i16,
    vartype: u32,
}

unsafe fn two_bvar(tl: *mut c_void, slot: i16, err: *mut SiftErrBuf) -> Option<BVar> {
    let mut te = F2AggLeafArgs::ws(5, i32::from(slot)).ps([tl]);
    if unsafe { call_a(A_EXPR_PRED, &mut te, err) } != SiftStatus::Ok || te.p[0].is_null() {
        return None;
    }
    let mut nu = F2AggLeafArgs::default().ps([te.p[0]]);
    unsafe { call_a(A_NODE_UNPACK, &mut nu, err) };
    if nu.s[0] == 1 && nu.s[3] == 0 && nu.b[0] {
        Some(BVar {
            varno: nu.s[1],
            attno: nu.s[2] as i16,
            vartype: nu.w[0],
        })
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn two_op_pk(
    opno: u32,
    l: *mut c_void,
    r: *mut c_void,
    relid: i32,
    pk: i16,
    pl_kind: u32,
    indextlist: *mut c_void,
    pli: *mut c_void,
    paramno: c_int,
    val_out: &mut i64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut lu = F2AggLeafArgs::default().ps([l]).bs_arr([true]);
    unsafe { call_a(A_NODE_UNPACK, &mut lu, err) };
    if lu.s[0] != 1 {
        return false;
    }
    let (_, _, index_var) = pg_special_vars();
    let index_var = index_var as i32;
    let v = if lu.s[1] == index_var && pl_kind == 4 {
        match unsafe { two_bvar(indextlist, lu.s[2] as i16, err) } {
            Some(bv) => bv,
            None => return false,
        }
    } else if lu.s[3] == 0 && lu.b[0] {
        BVar {
            varno: lu.s[1],
            attno: lu.s[2] as i16,
            vartype: lu.w[0],
        }
    } else {
        return false;
    };
    if v.varno != relid || v.attno != pk || !unsafe { two_bt_eq(opno, v.vartype, err) } {
        return false;
    }
    let mut ru = F2AggLeafArgs::default().ps([r]).bs_arr([true]);
    unsafe { call_a(A_NODE_UNPACK, &mut ru, err) };
    if paramno >= 0 {
        return ru.s[0] == 9 && ru.s[1] == 1 && ru.s[2] == paramno;
    }
    if ru.s[0] == 2 && !ru.b[0] {
        if ru.w[0] != INT2OID && ru.w[0] != INT4OID && ru.w[0] != INT8OID {
            return false;
        }
        let mut ik = F2AggLeafArgs::default()
            .ws_arr([1, ru.w[0]])
            .ss_arr([4])
            .us_arr([ru.u[0]]);
        unsafe { call_c(202, &mut ik, err) };
        *val_out = ik.i[0];
        return true;
    }
    if ru.s[0] == 9 && ru.s[1] == 0 && !pli.is_null() {
        let mut pr = F2AggLeafArgs::default()
            .ws_arr([1])
            .ss_arr([3, ru.s[2]])
            .ps([pli]);
        if unsafe { call_c(202, &mut pr, err) } == SiftStatus::Ok
            && pr.b[0]
            && (pr.w[0] == INT2OID || pr.w[0] == INT4OID || pr.w[0] == INT8OID)
        {
            *val_out = pr.i[0];
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
unsafe fn two_quals_pk(
    quals: *mut c_void,
    relid: i32,
    pk: i16,
    pl_kind: u32,
    indextlist: *mut c_void,
    pli: *mut c_void,
    paramno: c_int,
    val_out: &mut i64,
    err: *mut SiftErrBuf,
) -> bool {
    let n = unsafe { pg_list_len(quals) };
    for i in 0..n {
        let mut qu = F2AggLeafArgs::default().ps([unsafe { pg_list_nth(quals, i) }]);
        unsafe { call_a(A_NODE_UNPACK, &mut qu, err) };
        if qu.s[0] == 3
            && qu.s[1] == 2
            && (unsafe {
                two_op_pk(
                    qu.w[0], qu.p[2], qu.p[3], relid, pk, pl_kind, indextlist, pli, paramno,
                    val_out, err,
                ) || two_op_pk(
                    qu.w[0], qu.p[3], qu.p[2], relid, pk, pl_kind, indextlist, pli, paramno,
                    val_out, err,
                )
            })
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_ps_inspect<H>(
    ps: *mut c_void,
    kslot: i16,
    pslot: i16,
    h_ptr: *const H,
    pk_mode: bool,
    paramno: c_int,
    out: *mut CTwoPsStep,
    err: *mut SiftErrBuf,
) {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let ov = unsafe { &mut *out };
    let hb = h_ptr.cast::<u8>();
    // Offsets in `SiftDerivedListHdr` (`src/col/f2/lookup/sec.h`, 168 bytes):
    // `entity_relid` at 8 (u32), `entity_pk_attnum` at 120 (i16), `entity_attr_attnum` at 122 (i16).
    let entity_relid = unsafe { ptr::read_unaligned(hb.add(8).cast::<u32>()) };
    let entity_pk_attnum = unsafe { ptr::read_unaligned(hb.add(120).cast::<i16>()) };
    let entity_attr_attnum = unsafe { ptr::read_unaligned(hb.add(122).cast::<i16>()) };
    let mut pi = F2AggLeafArgs::ws(1, 0).ps([ps]);
    if unsafe { call_c(202, &mut pi, err) } != SiftStatus::Ok {
        return;
    }
    let (tlist, qual, outer_ps, inner_ps, arr_plans, sub_ps, extra_list, scan_q1, scan_q2, pli) = (
        pi.p[0], pi.p[1], pi.p[2], pi.p[3], pi.p[4], pi.p[5], pi.p[6], pi.p[7], pi.p[8], pi.p[9],
    );
    let (ps_kind, pl_kind, jointype, scanrelid) = (pi.w[0], pi.w[1], pi.w[2], pi.w[3] as i32);
    let (nplans, rtable_len) = (pi.s[0], pi.s[1]);
    if !pk_mode && ps_kind == 1 {
        ov.kind = 1;
        ov.plans = arr_plans.cast();
        ov.nplans = nplans;
        return;
    }
    let mut p = match unsafe { two_bvar(tlist, pslot, err) } {
        Some(v) => v,
        None => return,
    };
    let mut k = if pk_mode {
        p
    } else {
        match unsafe { two_bvar(tlist, kslot, err) } {
            Some(v) => v,
            None => return,
        }
    };
    let (inner_var, outer_var, index_var) = pg_special_vars();
    let (inner_var, outer_var, index_var) = (inner_var as i32, outer_var as i32, index_var as i32);
    if !pk_mode && k.varno != p.varno {
        if pl_kind == 1
            && k.varno == outer_var
            && p.varno == inner_var
            && !inner_ps.is_null()
            && (jointype == 0 || jointype == 4)
        {
            ov.kind = 3;
            ov.child = inner_ps;
            ov.next_p = p.attno;
            let nn = unsafe { pg_list_len(extra_list) };
            for i in 0..nn {
                let mut nl = F2AggLeafArgs::ws(1, 2).ps([unsafe { pg_list_nth(extra_list, i) }]);
                unsafe { call_c(202, &mut nl, err) };
                if nl.b[0]
                    && nl.s[1] == outer_var
                    && nl.s[2] == i32::from(k.attno)
                    && ov.nparams < 16
                {
                    ov.paramnos[ov.nparams as usize] = nl.s[0];
                    ov.nparams += 1;
                }
            }
        } else if (k.varno == outer_var && p.varno == inner_var)
            || (k.varno == inner_var && p.varno == outer_var)
        {
            let pc = if p.varno == outer_var {
                outer_ps
            } else {
                inner_ps
            };
            if !pc.is_null() && pl_kind == 2 {
                let nc = unsafe { pg_list_len(extra_list) };
                for i in 0..nc {
                    let mut qu =
                        F2AggLeafArgs::default().ps([unsafe { pg_list_nth(extra_list, i) }]);
                    unsafe { call_a(A_NODE_UNPACK, &mut qu, err) };
                    if qu.s[0] != 3 || qu.s[1] != 2 {
                        continue;
                    }
                    let mut va = F2AggLeafArgs::default().ps([qu.p[2]]).bs_arr([true]);
                    unsafe { call_a(A_NODE_UNPACK, &mut va, err) };
                    let mut vb = F2AggLeafArgs::default().ps([qu.p[3]]).bs_arr([true]);
                    unsafe { call_a(A_NODE_UNPACK, &mut vb, err) };
                    if va.s[0] != 1
                        || vb.s[0] != 1
                        || va.s[3] != 0
                        || vb.s[3] != 0
                        || !va.b[0]
                        || !vb.b[0]
                        || !unsafe { two_bt_eq(qu.w[0], va.w[0], err) }
                    {
                        continue;
                    }
                    if (va.s[1] == k.varno && va.s[2] == i32::from(k.attno) && vb.s[1] == p.varno)
                        || (vb.s[1] == k.varno
                            && vb.s[2] == i32::from(k.attno)
                            && va.s[1] == p.varno)
                    {
                        ov.kind = 2;
                        ov.child = pc;
                        ov.next_k = if va.s[1] == p.varno {
                            va.s[2] as i16
                        } else {
                            vb.s[2] as i16
                        };
                        ov.next_p = p.attno;
                        return;
                    }
                }
            }
        }
        return;
    }
    let ch = if ps_kind == 2 && p.varno == scanrelid {
        sub_ps
    } else if p.varno == outer_var {
        outer_ps
    } else if p.varno == inner_var {
        inner_ps
    } else {
        ptr::null_mut()
    };
    if !ch.is_null() {
        ov.kind = 2;
        ov.child = ch;
        ov.next_k = k.attno;
        ov.next_p = p.attno;
        return;
    }
    if ps_kind == 3 && p.varno == index_var {
        let pv = match unsafe { two_bvar(extra_list, p.attno, err) } {
            Some(v) => v,
            None => return,
        };
        let kv = if pk_mode {
            pv
        } else {
            match unsafe { two_bvar(extra_list, k.attno, err) } {
                Some(v) => v,
                None => return,
            }
        };
        if !outer_ps.is_null() && scan_q2.is_null() {
            ov.kind = 2;
            ov.child = outer_ps;
            ov.next_k = k.attno;
            ov.next_p = p.attno;
            return;
        }
        k = kv;
        p = pv;
    }
    if ps_kind == 4 && p.varno == index_var {
        p = match unsafe { two_bvar(extra_list, p.attno, err) } {
            Some(v) => v,
            None => return,
        };
        k = if pk_mode {
            p
        } else {
            match unsafe { two_bvar(extra_list, k.attno, err) } {
                Some(v) => v,
                None => return,
            }
        };
        if p.varno != scanrelid {
            return;
        }
    }
    if (!pk_mode && k.varno != p.varno)
        || p.attno != entity_attr_attnum
        || p.varno <= 0
        || p.varno > rtable_len
    {
        return;
    }
    let mut rt = F2AggLeafArgs::default()
        .ws_arr([1, p.varno as u32])
        .ss_arr([1])
        .ps([ps]);
    unsafe { call_c(202, &mut rt, err) };
    if rt.w[1] != 0 || rt.w[0] != entity_relid || rt.b[0] {
        return;
    }
    if !pk_mode {
        if k.attno == entity_pk_attnum {
            ov.kind = 4;
        }
        return;
    }
    let indextl = if pl_kind == 4 {
        extra_list
    } else {
        ptr::null_mut()
    };
    let mut pk_val = 0i64;
    let hit = unsafe {
        two_quals_pk(
            qual,
            p.varno,
            entity_pk_attnum,
            pl_kind,
            indextl,
            pli,
            paramno,
            &mut pk_val,
            err,
        ) || (matches!(pl_kind, 3 | 4 | 5)
            && two_quals_pk(
                scan_q1,
                p.varno,
                entity_pk_attnum,
                pl_kind,
                indextl,
                pli,
                paramno,
                &mut pk_val,
                err,
            ))
            || (pl_kind == 4
                && two_quals_pk(
                    scan_q2,
                    p.varno,
                    entity_pk_attnum,
                    pl_kind,
                    indextl,
                    pli,
                    paramno,
                    &mut pk_val,
                    err,
                ))
    };
    if hit {
        ov.kind = 4;
        ov.pk_val = pk_val;
    }
}
