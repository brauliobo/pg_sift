use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge::node_view;

use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::two::core::abi::CTwoPsStep;
use sift_pg_f2_storage::storage::leaf_bridge::{
    A_EXPR_PRED, A_TYPE_OP, F2AggLeafArgs, call_a, call_c, pg_list_len, pg_list_nth,
};

use sift_pg_base::pg::pg_special_vars;
use sift_pg_f2_storage::storage::abi::consts::BTEQUAL_STRATEGY;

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
    let mut te = F2AggLeafArgs::ws(5, i32::from(slot)).ptrs((tl,));
    if unsafe { call_a(A_EXPR_PRED, &mut te, err) } != SiftStatus::Ok || te.p[0].is_null() {
        return None;
    }
    let nu = unsafe { node_view(te.p[0], false) };
    if nu.kind == 1 && nu.levels_up == 0 && nu.unextended {
        Some(BVar {
            varno: nu.varno,
            attno: nu.attno as i16,
            vartype: nu.type_id,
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
    let lu = unsafe { node_view(l, true) };
    if lu.kind != 1 {
        return false;
    }
    let (_, _, index_var) = pg_special_vars();
    let index_var = index_var as i32;
    let v = if lu.varno == index_var && pl_kind == 4 {
        match unsafe { two_bvar(indextlist, lu.attno as i16, err) } {
            Some(bv) => bv,
            None => return false,
        }
    } else if lu.levels_up == 0 && lu.unextended {
        BVar {
            varno: lu.varno,
            attno: lu.attno as i16,
            vartype: lu.type_id,
        }
    } else {
        return false;
    };
    if v.varno != relid || v.attno != pk || !unsafe { two_bt_eq(opno, v.vartype, err) } {
        return false;
    }
    let ru = unsafe { node_view(r, true) };
    if paramno >= 0 {
        return ru.kind == 9 && ru.param_kind == 1 && ru.param_id == paramno;
    }
    if ru.kind == 2 && !ru.is_null {
        if ru.type_id != INT2OID && ru.type_id != INT4OID && ru.type_id != INT8OID {
            return false;
        }
        let mut ik = F2AggLeafArgs::default()
            .ws_arr([1, ru.type_id])
            .ss_arr([4])
            .us_arr([ru.value]);
        unsafe { call_c(202, &mut ik, err) };
        *val_out = ik.i[0];
        return true;
    }
    if ru.kind == 9 && ru.param_kind == 0 && !pli.is_null() {
        let mut pr = F2AggLeafArgs::default()
            .ws_arr([1])
            .ss_arr([3, ru.param_id])
            .ptrs((pli,));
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
        let qu = unsafe { node_view(pg_list_nth(quals, i), false) };
        if qu.kind == 3
            && qu.count == 2
            && (unsafe {
                two_op_pk(
                    qu.operator_id,
                    qu.first,
                    qu.second,
                    relid,
                    pk,
                    pl_kind,
                    indextlist,
                    pli,
                    paramno,
                    val_out,
                    err,
                ) || two_op_pk(
                    qu.operator_id,
                    qu.second,
                    qu.first,
                    relid,
                    pk,
                    pl_kind,
                    indextlist,
                    pli,
                    paramno,
                    val_out,
                    err,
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
    // Offsets in `SiftDerivedListHdr` (`src/col/f2/lookup/deps.h`, 168 bytes):
    // `entity_relid` at 8 (u32), `entity_pk_attnum` at 120 (i16), `entity_attr_attnum` at 122 (i16).
    let entity_relid = unsafe { ptr::read_unaligned(hb.add(8).cast::<u32>()) };
    let entity_pk_attnum = unsafe { ptr::read_unaligned(hb.add(120).cast::<i16>()) };
    let entity_attr_attnum = unsafe { ptr::read_unaligned(hb.add(122).cast::<i16>()) };
    let mut pi = F2AggLeafArgs::ws(1, 0).ptrs((ps,));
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
                let mut nl = F2AggLeafArgs::ws(1, 2).ptrs((unsafe { pg_list_nth(extra_list, i) },));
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
                    let qu = unsafe { node_view(pg_list_nth(extra_list, i), false) };
                    if qu.kind != 3 || qu.count != 2 {
                        continue;
                    }
                    let va = unsafe { node_view(qu.first, true) };
                    let vb = unsafe { node_view(qu.second, true) };
                    if va.kind != 1
                        || vb.kind != 1
                        || va.levels_up != 0
                        || vb.levels_up != 0
                        || !va.unextended
                        || !vb.unextended
                        || !unsafe { two_bt_eq(qu.operator_id, va.type_id, err) }
                    {
                        continue;
                    }
                    if (va.varno == k.varno
                        && va.attno == i32::from(k.attno)
                        && vb.varno == p.varno)
                        || (vb.varno == k.varno
                            && vb.attno == i32::from(k.attno)
                            && va.varno == p.varno)
                    {
                        ov.kind = 2;
                        ov.child = pc;
                        ov.next_k = if va.varno == p.varno {
                            va.attno as i16
                        } else {
                            vb.attno as i16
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
        .ptrs((ps,));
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
