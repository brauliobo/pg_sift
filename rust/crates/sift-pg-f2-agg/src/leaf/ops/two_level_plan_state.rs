use crate::two::core::abi::CTwoPsStep;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_host::SiftError;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::pg_special_vars;
use sift_pg_f2_storage::storage::abi::consts::BTEQUAL_STRATEGY;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
fn two_bt_eq(op: u32, vt: u32) -> Result<bool, SiftError> {
    let mut bf = leaf::primitives::DefaultBtreeOpfamily::new(7, vt, true);
    pg_try(|eb| unsafe { bf.call(eb) })?;
    if bf.oid0 == 0 {
        return Ok(false);
    }
    let mut st = leaf::primitives::AggQualPrivateStrategy {
        oid0: 10,
        oid1: bf.oid0,
        oid2: op,
        ..Default::default()
    };
    pg_try(|eb| unsafe { st.call(eb) })?;
    Ok(st.index0 == BTEQUAL_STRATEGY)
}
#[derive(Copy, Clone)]
struct BVar {
    varno: i32,
    attno: i16,
    vartype: u32,
}
unsafe fn two_bvar(tl: *mut c_void, slot: i16) -> Result<Option<BVar>, SiftError> {
    let mut te = leaf::primitives::GetTleByResno::new(i32::from(slot), tl.cast());
    pg_try(|eb| unsafe { te.call(eb) })?;
    if te.arg0.is_null() {
        return Ok(None);
    }
    let nu = unsafe { node_view(te.arg0.cast(), false) };
    Ok(if nu.kind == 1 && nu.levels_up == 0 && nu.unextended {
        Some(BVar {
            varno: nu.varno,
            attno: nu.attno as i16,
            vartype: nu.type_id,
        })
    } else {
        None
    })
}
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
) -> Result<bool, SiftError> {
    let lu = unsafe { node_view(l.cast(), true) };
    if lu.kind != 1 {
        return Ok(false);
    }
    let (_, _, index_var) = pg_special_vars();
    let index_var = index_var as i32;
    let v = if lu.varno == index_var && pl_kind == 4 {
        match unsafe { two_bvar(indextlist, lu.attno as i16)? } {
            Some(bv) => bv,
            None => return Ok(false),
        }
    } else if lu.levels_up == 0 && lu.unextended {
        BVar {
            varno: lu.varno,
            attno: lu.attno as i16,
            vartype: lu.type_id,
        }
    } else {
        return Ok(false);
    };
    if v.varno != relid || v.attno != pk || !two_bt_eq(opno, v.vartype)? {
        return Ok(false);
    }
    let ru = unsafe { node_view(r.cast(), true) };
    if paramno >= 0 {
        return Ok(ru.kind == 9 && ru.param_kind == 1 && ru.param_id == paramno);
    }
    if ru.kind == 2 && !ru.is_null {
        if ru.type_id != INT2OID && ru.type_id != INT4OID && ru.type_id != INT8OID {
            return Ok(false);
        }
        let mut ik = leaf::custom_scan::IntKey2021::new(ru.type_id, ru.value);
        pg_try(|eb| unsafe { ik.call(eb) })?;
        *val_out = ik.number0;
        return Ok(true);
    }
    if ru.kind == 9 && ru.param_kind == 0 && !pli.is_null() {
        let mut pr = leaf::custom_scan::IntKey::new(1, ru.param_id, pli.cast());
        pg_try(|eb| unsafe { pr.call(eb) })?;
        if pr.flag0 && (pr.oid0 == INT2OID || pr.oid0 == INT4OID || pr.oid0 == INT8OID) {
            *val_out = pr.number0;
            return Ok(true);
        }
    }
    Ok(false)
}
unsafe fn two_quals_pk(
    quals: *mut sift_abi::PgList,
    relid: i32,
    pk: i16,
    pl_kind: u32,
    indextlist: *mut c_void,
    pli: *mut c_void,
    paramno: c_int,
    val_out: &mut i64,
) -> Result<bool, SiftError> {
    for qual in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(quals.cast()) } {
        let qu = unsafe { node_view(qual.cast(), false) };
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
                )? || two_op_pk(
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
                )?
            })
        {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) unsafe fn sift_f2pg_two_ps_inspect<H>(
    ps: *mut sift_abi::handles::PlanState,
    kslot: i16,
    pslot: i16,
    h_ptr: *const H,
    pk_mode: bool,
    paramno: c_int,
    out: &mut CTwoPsStep,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(
            (&raw mut *out).cast::<u8>(),
            core::mem::size_of::<CTwoPsStep>(),
        )
        .fill(0);
    }
    let ov = &mut *out;
    let hb = h_ptr.cast::<u8>();
    let (entity_relid, entity_pk_attnum, entity_attr_attnum) = unsafe {
        (
            ptr::read_unaligned(hb.add(8).cast::<u32>()),
            ptr::read_unaligned(hb.add(120).cast::<i16>()),
            ptr::read_unaligned(hb.add(122).cast::<i16>()),
        )
    };
    let mut pi = leaf::custom_scan::OuterPlanState::new(1, ps.cast());
    pg_try(|eb| unsafe { pi.call(eb) })?;
    let (tlist, qual, outer_ps, inner_ps, arr_plans, sub_ps, extra_list, scan_q1, scan_q2, pli) = (
        pi.arg0, pi.arg1, pi.arg2, pi.arg3, pi.arg4, pi.arg5, pi.arg6, pi.arg7, pi.arg8, pi.arg9,
    );
    let (ps_kind, pl_kind, jointype, scanrelid) = (pi.oid0, pi.oid1, pi.oid2, pi.oid3 as i32);
    let (nplans, rtable_len) = (pi.index0, pi.index1);
    if !pk_mode && ps_kind == 1 {
        ov.kind = 1;
        ov.plans = arr_plans.cast();
        ov.nplans = nplans;
        return Ok(());
    }
    let mut p = match unsafe { two_bvar(tlist, pslot)? } {
        Some(v) => v,
        None => return Ok(()),
    };
    let mut k = if pk_mode {
        p
    } else {
        match unsafe { two_bvar(tlist, kslot)? } {
            Some(v) => v,
            None => return Ok(()),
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
            ov.child = inner_ps.cast();
            ov.next_p = p.attno;
            for extra in
                unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(extra_list.cast()) }
            {
                let mut nl = leaf::custom_scan::Paramno::new(2, extra.cast());
                pg_try(|eb| unsafe { nl.call(eb) })?;
                if nl.flag0
                    && nl.index1 == outer_var
                    && nl.index2 == i32::from(k.attno)
                    && ov.nparams < 16
                {
                    ov.paramnos[ov.nparams as usize] = nl.index0;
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
                for extra in
                    unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(extra_list.cast()) }
                {
                    let qu = unsafe { node_view(extra.cast(), false) };
                    if qu.kind != 3 || qu.count != 2 {
                        continue;
                    }
                    let va = unsafe { node_view(qu.first.cast(), true) };
                    let vb = unsafe { node_view(qu.second.cast(), true) };
                    if va.kind != 1
                        || vb.kind != 1
                        || va.levels_up != 0
                        || vb.levels_up != 0
                        || !va.unextended
                        || !vb.unextended
                        || !two_bt_eq(qu.operator_id, va.type_id)?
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
                        ov.child = pc.cast();
                        ov.next_k = if va.varno == p.varno {
                            va.attno as i16
                        } else {
                            vb.attno as i16
                        };
                        ov.next_p = p.attno;
                        return Ok(());
                    }
                }
            }
        }
        return Ok(());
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
        ov.child = ch.cast();
        ov.next_k = k.attno;
        ov.next_p = p.attno;
        return Ok(());
    }
    if ps_kind == 3 && p.varno == index_var {
        let pv = match unsafe { two_bvar(extra_list.cast(), p.attno)? } {
            Some(v) => v,
            None => return Ok(()),
        };
        let kv = if pk_mode {
            pv
        } else {
            match unsafe { two_bvar(extra_list.cast(), k.attno)? } {
                Some(v) => v,
                None => return Ok(()),
            }
        };
        if !outer_ps.is_null() && scan_q2.is_null() {
            ov.kind = 2;
            ov.child = outer_ps.cast();
            ov.next_k = k.attno;
            ov.next_p = p.attno;
            return Ok(());
        }
        if !sub_ps.is_null() && pv.varno == outer_var && (pk_mode || kv.varno == outer_var) {
            ov.kind = 2;
            ov.child = sub_ps.cast();
            ov.next_k = kv.attno;
            ov.next_p = pv.attno;
            return Ok(());
        }
        k = kv;
        p = pv;
    }
    if ps_kind == 4 && p.varno == index_var {
        p = match unsafe { two_bvar(extra_list.cast(), p.attno)? } {
            Some(v) => v,
            None => return Ok(()),
        };
        k = if pk_mode {
            p
        } else {
            match unsafe { two_bvar(extra_list.cast(), k.attno)? } {
                Some(v) => v,
                None => return Ok(()),
            }
        };
        if p.varno != scanrelid {
            return Ok(());
        }
    }
    if (!pk_mode && k.varno != p.varno)
        || p.attno != entity_attr_attnum
        || p.varno <= 0
        || p.varno > rtable_len
    {
        return Ok(());
    }
    let mut rt = leaf::custom_scan::ExecRtFetch::new(1, p.varno as u32, ps.cast());
    pg_try(|eb| unsafe { rt.call(eb) })?;
    if rt.oid1 != 0 || rt.oid0 != entity_relid || rt.flag0 {
        return Ok(());
    }
    if !pk_mode {
        if k.attno == entity_pk_attnum {
            ov.kind = 4;
        }
        return Ok(());
    }
    let indextl = if pl_kind == 4 {
        extra_list
    } else {
        ptr::null_mut()
    };
    let mut pk_val = 0i64;
    let hit = unsafe {
        two_quals_pk(
            qual.cast(),
            p.varno,
            entity_pk_attnum,
            pl_kind,
            indextl.cast(),
            pli.cast(),
            paramno,
            &mut pk_val,
        )? || (matches!(pl_kind, 3 | 4 | 5)
            && two_quals_pk(
                scan_q1.cast(),
                p.varno,
                entity_pk_attnum,
                pl_kind,
                indextl.cast(),
                pli.cast(),
                paramno,
                &mut pk_val,
            )?)
            || (pl_kind == 4
                && two_quals_pk(
                    scan_q2.cast(),
                    p.varno,
                    entity_pk_attnum,
                    pl_kind,
                    indextl.cast(),
                    pli.cast(),
                    paramno,
                    &mut pk_val,
                )?)
    };
    if hit {
        ov.kind = 4;
        ov.pk_val = pk_val;
    }
    Ok(())
}
