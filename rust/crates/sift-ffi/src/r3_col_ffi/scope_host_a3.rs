//! Split submodule of `scope_host_a`.

use super::scope_host_a::{
    col_is_text, cstr_lossy, notice, raise, read_spec, sc_op, sift_scope_max_multiplicity,
};
use crate::agg2_planner_ffi::col_scope_keys::{
    sift_keymap_same_kind, sift_keymap_type, sift_scope_word_type,
};
use crate::flip7_core_root::col_abi::SiftColDef;
use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, cm_op, cm_peek_format, cm_q, cm_rel_info,
    sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close,
    sift_cpg_table_open, sift_r3_lock_rel_name_try, sift_r3_proj_quote_ident,
    sift_r3_raise_err_try,
};
use crate::r3_col_ffi::am_tramps::sift_col_is_index;
use crate::r3_col_ffi::ks_host::{ks_cat_act, ks_dep_scan};
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_ereport_msg, sift_cpg_get_attname};
use crate::r3_col_ffi::scope_tramps::{sift_scope_fact_oid, sift_scope_is_journal};
use crate::r3_col_ffi::track_swap::sift_rs_col_swap_origin;
use crate::r3_f1_bm_ffi::conn::decl::sift_conn_integer_type;
use crate::r3_f1_bm_ffi::root::rowkey::sift_col_row_key_on;
use crate::r3_f2_pc_ffi::pg_rs_call;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_CODED, SIFT_COLD_SCOPE, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_INT8,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use std::ffi::CString;
use std::format;

pub(super) unsafe fn sd_op_hi(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let c = unsafe { &mut *c };
    match op {
        13 => {
            let (heap, idx) = (c.p[0], c.p[1]);
            let mut sc = CpgCall::default().p(0, idx).i(0, -1);
            let st = unsafe { sc_op(1, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let sp_n = sc.i[1];
            let mut origin = 0u32;
            if sp_n > 0 {
                let st = unsafe { sift_rs_col_swap_origin(heap, idx, false, &mut origin, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut sac = CpgCall::default();
                sac.i[0] = 9;
                let _ = unsafe { sc_op(7, &mut sac, eb) };
                let iinfo = unsafe { cm_rel_info(idx) };
                let hinfo = unsafe { cm_rel_info(heap) };
                let is_col = unsafe { sift_col_is_index(idx) };
                if iinfo.u[0] != sac.u[1] && (!is_col || !hinfo.b[0]) {
                    return unsafe {
                        raise(
                            2,
                            "scope: the index must be a sift_col index on a heap table",
                            None,
                            Some("Declare a scope on a sift_col index of a heap table."),
                            eb,
                        )
                    };
                }
                let mut hc = CpgCall::default();
                hc.p[0] = heap;
                let st = unsafe { sc_op(3, &mut hc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                if !c.b[0] && hc.i[1] != 0 {
                    let hname = unsafe { cstr_lossy(sift_cpg_rel_name(heap)) };
                    let st = unsafe {
                        notice(
                            &format!(
                                "scope: \"{hname}\" is a partition: a statement over the partitioned table reads no scope"
                            ),
                            Some(
                                "A statement on this partition reads the scope units of its index; the scope index of each partition is declared on that partition.",
                            ),
                            None,
                            eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
            c.i[0] = sp_n;
            c.u[0] = if origin != 0 {
                origin
            } else {
                unsafe { sift_cpg_rel_oid(idx) }
            } as u64;
            c.b[1] = unsafe { sift_col_is_index(idx) };
            SiftStatus::Ok
        }
        14 => {
            let mut sc = CpgCall::default()
                .i(0, if c.b[0] { 1 } else { 0 })
                .p(0, c.p[0])
                .p(1, c.p[1])
                .i(1, c.i[0])
                .i(2, c.i[1]);
            let st = unsafe { sc_op(7, &mut sc, eb) };
            if st == SiftStatus::Ok && !c.b[0] {
                c.p[0] = sc.p[0];
            }
            st
        }
        15 => {
            let rel = c.p[0];
            let idx_oid = unsafe { sift_cpg_rel_oid(rel) };
            let karr = c.p[1].cast::<u32>();
            let mut keep = std::vec::Vec::new();
            for i in 0..c.u[0] as usize {
                let v = unsafe { *karr.add(i) };
                if !keep.contains(&v) {
                    keep.push(v);
                }
            }
            let st = unsafe { ks_cat_act(5, 0, 0, 0, ptr::null(), eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let (edges, ne) = match unsafe { ks_dep_scan(idx_oid, false, b'n', true, true, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let mut sac = CpgCall::default();
            sac.i[0] = 9;
            let _ = unsafe { sc_op(7, &mut sac, eb) };
            let rinfo = unsafe { cm_rel_info(rel) };
            let mut present = std::vec::Vec::new();
            for i in 0..ne {
                let edge = unsafe { *edges.add(i) };
                let mut qk = CpgCall::default();
                qk.u[0] = edge as u64;
                unsafe { crate::r3_col_ffi::ks_host::sift_cm_ks_q_pub(11, &mut qk) };
                if !qk.b[0] || qk.i[0] as u8 != b'i' {
                    continue;
                }
                let is_col_e = unsafe { crate::r3_col_ffi::am_tramps::sift_col_is_index_oid(edge) };
                let mut gc = CpgCall::default().i(0, 7).u(0, edge as u64).b(0, true);
                let _ = unsafe { sc_op(7, &mut gc, eb) };
                if is_col_e
                    && (!unsafe { sift_scope_is_journal(edge) }
                        || (rinfo.u[0] == sac.u[1] && gc.u[1] == rinfo.u[1]))
                {
                    if unsafe { sift_col_is_index(rel) } {
                        let mut ei = ptr::null_mut();
                        let st =
                            unsafe { sift_cpg_index_open(edge, ACCESS_SHARE_LOCK, &mut ei, eb) };
                        if st != SiftStatus::Ok {
                            unsafe { sift_cpg_pfree(edges.cast()) };
                            return st;
                        }
                        if !unsafe { sift_col_row_key_on(ei) } {
                            if let Ok((_, maj, _)) = unsafe { cm_peek_format(ei, eb) } {
                                if maj == COL_FORMAT2_MAJOR {
                                    let mut bc = CpgCall::default().i(0, 4).p(0, rel).p(1, ei);
                                    let st = unsafe { sc_op(7, &mut bc, eb) };
                                    if st != SiftStatus::Ok {
                                        unsafe {
                                            sift_cpg_index_close(ei, ACCESS_SHARE_LOCK);
                                            sift_cpg_pfree(edges.cast())
                                        };
                                        return st;
                                    }
                                    let uo = bc.u[0] as u32;
                                    if !keep.contains(&uo) {
                                        keep.push(uo);
                                    }
                                }
                            }
                        }
                        unsafe { sift_cpg_index_close(ei, ACCESS_SHARE_LOCK) };
                    }
                    continue;
                }
                present.push(edge);
            }
            if !edges.is_null() {
                unsafe { sift_cpg_pfree(edges.cast()) };
            }
            for &old in &present {
                if !keep.contains(&old) {
                    let st = unsafe { ks_cat_act(2, idx_oid, old, b'n', ptr::null(), eb) };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
            for &bt in &keep {
                if !present.contains(&bt) {
                    let st = unsafe { ks_cat_act(1, idx_oid, bt, b'n', ptr::null(), eb) };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
            unsafe { ks_cat_act(5, 0, 0, 0, ptr::null(), eb) }
        }
        16 => {
            let idx = c.p[0];
            let mut sc = CpgCall::default().p(0, idx).i(0, -1);
            let st = unsafe { sc_op(1, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let n = sc.i[1];
            let mut txt = std::string::String::new();
            let mut missing = false;
            for i in 0..n {
                sc.i[0] = i;
                let st = unsafe { sc_op(1, &mut sc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let sv = match unsafe { read_spec(sc.p[3], 0, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
                if i > 0 {
                    txt.push_str("; ");
                }
                txt.push_str(&unsafe { cstr_lossy(sv.text) });
                if sv.max_mult == 0.0 {
                    let mm = unsafe { sift_scope_max_multiplicity };
                    txt.push_str(&format!(" max_multiplicity({mm})"));
                    missing = true;
                }
            }
            if missing {
                let cs = CString::new(txt).unwrap();
                let mut oc = CpgCall::default()
                    .i(0, 2)
                    .p(0, idx)
                    .p(1, cs.as_ptr() as *mut c_void);
                return unsafe { sc_op(7, &mut oc, eb) };
            }
            SiftStatus::Ok
        }
        17 => {
            let mut mc = CpgCall::default().i(0, 1).p(0, c.p[0]);
            let st = unsafe { cm_op(17, &mut mc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            if mc.u[0] as u16 != COL_FORMAT2_MAJOR {
                return unsafe {
                    raise(
                        2,
                        "a sift_col index of format major 1 has no scope keyed by a date or a timestamp",
                        None,
                        Some("REINDEX the index in format major 2, then declare the scope."),
                        eb,
                    )
                };
            }
            SiftStatus::Ok
        }
        18 | 19 => {
            let idx = c.p[0];
            let mut sc = CpgCall::default().p(0, idx).i(0, c.i[0]);
            let st = unsafe { sc_op(1, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let s_ptr = sc.p[3];
            if op == 18 {
                c.b[0] = match unsafe { col_is_text(idx, s_ptr, true, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
                c.b[1] = match unsafe { col_is_text(idx, s_ptr, false, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
            } else {
                let sv = match unsafe { read_spec(s_ptr, 0, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
                let hoid = unsafe { cm_rel_info(idx) }.u[1] as u32;
                let mut oc = CpgCall::default()
                    .i(0, 18)
                    .u(0, hoid as u64)
                    .p(0, sv.schema as *mut c_void)
                    .p(1, sv.name as *mut c_void)
                    .i(1, NO_LOCK as i64)
                    .b(0, true);
                let st = unsafe { cm_op(12, &mut oc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let roid = oc.u[1] as u32;
                let mut ty = 0u32;
                if roid != 0 {
                    let att = unsafe { sift_cpg_get_attnum(roid, sv.b) };
                    if att != 0 {
                        let mut rel = ptr::null_mut();
                        if unsafe { sift_cpg_table_open(roid, NO_LOCK, &mut rel, eb) }
                            == SiftStatus::Ok
                        {
                            let mut aq = CpgCall::default()
                                .p(0, unsafe { cm_rel_info(rel) }.p[1])
                                .i(0, att as i64);
                            unsafe { cm_q(20, &mut aq) };
                            ty = aq.u[0] as u32;
                            unsafe { sift_cpg_table_close(rel, NO_LOCK) };
                        }
                    }
                }
                c.b[0] = sift_scope_word_type(ty) && !sift_conn_integer_type(ty);
            }
            SiftStatus::Ok
        }
        20 => {
            let idx = c.p[0];
            let defs = c.p[1].cast::<SiftColDef>();
            let mut sc = CpgCall::default().p(0, idx).i(0, c.i[0]);
            let st = unsafe { sc_op(1, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let s_ptr = sc.p[3];
            let sv = match unsafe { read_spec(s_ptr, 0, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let hoid = unsafe { cm_rel_info(idx) }.u[1] as u32;
            let hat = unsafe { sift_cpg_get_attnum(hoid, sv.fk) };
            let mut ic = CpgCall::default().i(0, 4).p(0, idx).i(1, hat as i64);
            let st = unsafe { cm_op(17, &mut ic, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let fk = ic.i[1] as i16;
            if fk == 0 {
                let kn = unsafe { cstr_lossy(sv.key_name) };
                let fks = unsafe { cstr_lossy(sv.fk) };
                return unsafe {
                    raise(
                        5,
                        &format!("scope \"{kn}\": \"{fks}\" is not a column of this index"),
                        None,
                        Some("Name the column of the index that holds the member key."),
                        eb,
                    )
                };
            }
            let coded = match (unsafe { col_is_text(idx, s_ptr, true, eb) }, unsafe {
                col_is_text(idx, s_ptr, false, eb)
            }) {
                (Ok(a), Ok(b)) => a || b,
                (Err(s), _) | (_, Err(s)) => return s,
            };
            let kn = unsafe { cstr_lossy(sv.key_name) };
            let pstr = format!("{kn}#scope");
            let mut pbuf = ptr::null_mut();
            let st = unsafe {
                sift_cpg_palloc(
                    sift_cpg_mcxt_current(),
                    pstr.len() + 1,
                    false,
                    &mut pbuf,
                    eb,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe {
                ptr::copy_nonoverlapping(pstr.as_ptr(), pbuf.cast::<u8>(), pstr.len());
                *pbuf.cast::<u8>().add(pstr.len()) = 0;
                let n = c.i[1] as c_int;
                let mut d = core::mem::MaybeUninit::<SiftColDef>::zeroed().assume_init();
                d.id = n as i16;
                d.parent = -1;
                d.kind = SIFT_COLK_SCALAR;
                d.store = SIFT_COLS_INT;
                d.flags = SIFT_COLD_SCOPE | if coded { SIFT_COLD_CODED } else { 0 };
                d.attno = fk as i16;
                d.col_type = SIFT_COLT_INT8;
                d.path = pbuf.cast();
                *defs.add(n as usize) = d;
            }
            SiftStatus::Ok
        }
        21 => {
            let idx = c.p[0];
            let mut sc = CpgCall::default().p(0, idx).i(0, c.i[0]);
            let st = unsafe { sc_op(1, &mut sc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let sv = match unsafe { read_spec(sc.p[3], 0, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            c.b[0] = sv.has_cols;
            if sv.has_cols {
                let mut lc = CpgCall::default().i(0, 8).p(0, sv.cols_list);
                let st = unsafe { sc_op(7, &mut lc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let nc = lc.i[1] as usize;
                let names = lc.p[1].cast::<*const c_char>();
                let mut arr_p = ptr::null_mut();
                let st = unsafe {
                    sift_cpg_palloc(sift_cpg_mcxt_current(), (nc + 1) * 2, false, &mut arr_p, eb)
                };
                if st != SiftStatus::Ok {
                    if !names.is_null() {
                        unsafe { sift_cpg_pfree(names.cast()) };
                    }
                    return st;
                }
                let atts = arr_p.cast::<i16>();
                let iinfo = unsafe { cm_rel_info(idx) };
                let hat = unsafe { sift_cpg_get_attnum(iinfo.u[1] as u32, sv.fk) };
                let mut ic = CpgCall::default().i(0, 4).p(0, idx).i(1, hat as i64);
                let st = unsafe { cm_op(17, &mut ic, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut natt = 0usize;
                unsafe { *atts.add(natt) = ic.i[1] as i16 };
                natt += 1;
                let natts = iinfo.i[0] as usize;
                for i in 0..nc {
                    let nm = unsafe { *names.add(i) };
                    for a in 1..=natts {
                        let mut aq = CpgCall::default().p(0, iinfo.p[1]).i(0, a as i64);
                        unsafe { cm_q(20, &mut aq) };
                        if unsafe {
                            core::ffi::CStr::from_ptr(aq.p[2].cast()).to_bytes()
                                == core::ffi::CStr::from_ptr(nm).to_bytes()
                        } {
                            unsafe { *atts.add(natt) = a as i16 };
                            natt += 1;
                            break;
                        }
                    }
                }
                if !names.is_null() {
                    unsafe { sift_cpg_pfree(names.cast()) };
                }
                c.p[1] = arr_p;
                c.u[0] = natt as u64;
            }
            SiftStatus::Ok
        }
        22 => {
            let sv = match unsafe { read_spec(c.p[1], 0, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let hoid = unsafe { cm_rel_info(c.p[0]) }.u[1] as u32;
            let mut oc = CpgCall::default()
                .i(0, 18)
                .u(0, hoid as u64)
                .p(0, sv.schema as *mut c_void)
                .p(1, sv.name as *mut c_void)
                .i(1, ACCESS_SHARE_LOCK as i64)
                .b(0, false);
            let st = unsafe { cm_op(12, &mut oc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let roid = oc.u[1] as u32;
            let mut rel = ptr::null_mut();
            let st = unsafe { sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, &mut rel, eb) };
            if st == SiftStatus::Ok {
                c.p[2] = rel;
                c.i[0] = unsafe { sift_cpg_get_attnum(roid, sv.a) } as i64;
                c.i[1] = unsafe { sift_cpg_get_attnum(roid, sv.b) } as i64;
            }
            st
        }
        23 => {
            let mut pc = CpgCall::default();
            pc.u[0] = c.u[0];
            let st = unsafe { sc_op(6, &mut pc, eb) };
            if st == SiftStatus::Ok {
                c.p[0] = pc.p[2];
            }
            st
        }
        24 => {
            if c.b[0] {
                let mut rel = ptr::null_mut();
                let st =
                    unsafe { sift_cpg_table_open(c.u[0] as u32, ACCESS_SHARE_LOCK, &mut rel, eb) };
                if st == SiftStatus::Ok {
                    c.p[0] = rel;
                }
                st
            } else {
                unsafe { sift_cpg_table_close(c.p[0], NO_LOCK) };
                SiftStatus::Ok
            }
        }
        25 => {
            let d = unsafe { &*(c.p[0].cast::<SiftColDef>().add(c.i[0] as usize)) };
            c.i[1] = d.parent as i64;
            c.i[2] = d.lane as i64;
            c.u[0] = d.flags as u64;
            c.i[3] = d.col_type as i64;
            c.i[4] = d.attno as i64;
            SiftStatus::Ok
        }
        26 => {
            let mut sc = CpgCall::default();
            sc.i[0] = 6;
            unsafe { sc_op(7, &mut sc, eb) }
        }
        27 => {
            let sv = match unsafe { read_spec(c.p[0], c.i[0], eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let kn = unsafe { cstr_lossy(sv.key_name) };
            let rn = unsafe { cstr_lossy(sv.name) };
            let ra = unsafe { cstr_lossy(sv.a) };
            let rb = unsafe { cstr_lossy(sv.b) };
            unsafe {
                raise(
                    2,
                    &format!("scope \"{kn}\": the declaration reads \"{rn}\" ({ra}, {rb}) twice"),
                    None,
                    Some(
                        "The direct pairs, the pairs by the via column and the via relation are three different sets of columns.",
                    ),
                    eb,
                )
            }
        }
        28 => unsafe {
            raise(
                3,
                &format!("an index with a scope holds at most {} columns", c.i[0]),
                None,
                Some("Leave out the columns the queries do not read, or create several indexes."),
                eb,
            )
        },
        29 => {
            let mut idx = ptr::null_mut();
            let st = unsafe { sift_cpg_index_open(c.u[0] as u32, ACCESS_SHARE_LOCK, &mut idx, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut bc = CpgCall::default().i(0, 3).p(0, idx);
            let st = unsafe { sc_op(7, &mut bc, eb) };
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
            if st == SiftStatus::Ok {
                c.b[0] = bc.b[1];
            }
            st
        }
        _ => SiftStatus::Ok,
    }
}
