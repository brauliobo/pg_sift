//! Split submodule of `scope_host_a`.

use super::scope_host_a::{
    PairBtreeCand, check_same_type, check_select, cstr_lossy, notice, open_table_and_cols, raise,
    read_spec, sc_op, scope_relation_rs,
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

pub(super) unsafe fn sd_op_lo(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    let c = unsafe { &mut *c };
    match op {
        1 => {
            let idx = c.p[0];
            let info = unsafe { cm_rel_info(idx) };
            c.b[0] = info.u[1] != 0;
            c.u[0] = unsafe { sift_scope_fact_oid(idx) } as u64;
            if c.i[0] == -2 {
                let sv = match unsafe { read_spec(c.p[2], 0, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
                c.b[1] = sv.has_joined;
            } else {
                let mut sc = CpgCall::default().p(0, idx).i(0, c.i[0]);
                let st = unsafe { sc_op(1, &mut sc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let n = sc.i[1];
                if c.i[0] >= 0 && c.i[0] < n {
                    let s_ptr = sc.p[3];
                    c.p[1] = s_ptr;
                    let sv = match unsafe { read_spec(s_ptr, 0, eb) } {
                        Ok(v) => v,
                        Err(s) => return s,
                    };
                    c.b[1] = sv.has_joined;
                    if !c.p[2].is_null() {
                        let sv2 = match unsafe { read_spec(c.p[2], c.i[1], eb) } {
                            Ok(v) => v,
                            Err(s) => return s,
                        };
                        c.b[2] = !sv2.index_name.is_null();
                    }
                } else {
                    c.i[0] = n;
                }
            }
            SiftStatus::Ok
        }
        2 => {
            let (mut rel, mut a, mut b) = (ptr::null_mut(), 0i16, 0i16);
            let st =
                unsafe { scope_relation_rs(c.p[0], c.p[1], c.p[2], &mut rel, &mut a, &mut b, eb) };
            if st == SiftStatus::Ok {
                c.p[3] = rel;
                c.i[0] = a as i64;
                c.i[1] = b as i64;
            }
            st
        }
        3 => match unsafe { open_table_and_cols(c.p[0], c.p[1], c.i[0], eb) } {
            Ok((rel, a, b)) => {
                c.p[2] = rel;
                c.i[1] = a as i64;
                c.i[2] = b as i64;
                SiftStatus::Ok
            }
            Err(s) => s,
        },
        4 => {
            let st = unsafe { check_select(c.p[0], c.p[1], c.i[1] as i16, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe { check_select(c.p[0], c.p[1], c.i[2] as i16, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut rc = CpgCall::default();
            rc.p[0] = c.p[1];
            let st = unsafe { sc_op(3, &mut rc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let sv = match unsafe { read_spec(c.p[0], c.i[0], eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            if rc.b[2] {
                let kn = unsafe { cstr_lossy(sv.key_name) };
                let rname = unsafe { cstr_lossy(sift_cpg_rel_name(c.p[1])) };
                return unsafe {
                    raise(
                        17,
                        &format!(
                            "scope \"{kn}\": row-level security applies to \"{rname}\" for this role"
                        ),
                        Some(
                            "The segments of a scope index hold every pair of the relation, which the policies hide from this role.",
                        ),
                        Some(
                            "Build the index with a role the policies do not apply to (the owner of the relation or a role with BYPASSRLS).",
                        ),
                        eb,
                    )
                };
            }
            if rc.i[2] != 0 {
                let kn = unsafe { cstr_lossy(sv.key_name) };
                let rname = unsafe { cstr_lossy(sift_cpg_rel_name(c.p[1])) };
                let msg = CString::new(format!(
                    "scope \"{kn}\": \"{rname}\" has row-level security enabled"
                ))
                .unwrap();
                let det = c"A statement of a role the policies apply to reads its join to the relation as written.";
                return unsafe {
                    crate::r3_col_ffi::pg_prim::sift_cpg_ereport_msg(
                        18,
                        msg.as_ptr(),
                        det.as_ptr(),
                        ptr::null(),
                        eb,
                    )
                };
            }
            SiftStatus::Ok
        }
        5 => {
            let rel = c.p[0];
            let sv = match unsafe { read_spec(c.p[1], c.i[0], eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let mut lc = CpgCall::default().i(0, 7).p(0, rel);
            let st = unsafe { cm_op(13, &mut lc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let n = lc.i[1] as usize;
            let oids = lc.p[1].cast::<u32>();
            let mut arr = ptr::null_mut();
            if n > 0 {
                let st = unsafe {
                    sift_cpg_palloc(
                        sift_cpg_mcxt_current(),
                        n * core::mem::size_of::<PairBtreeCand>(),
                        false,
                        &mut arr,
                        eb,
                    )
                };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_pfree(oids.cast()) };
                    return st;
                }
            }
            let cands = arr.cast::<PairBtreeCand>();
            for i in 0..n {
                let ioid = unsafe { *oids.add(i) };
                let mut idx = ptr::null_mut();
                let st = unsafe { sift_cpg_index_open(ioid, ACCESS_SHARE_LOCK, &mut idx, eb) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_pfree(oids.cast()) };
                    return st;
                }
                let mut bc = CpgCall::default()
                    .i(0, 3)
                    .p(0, idx)
                    .i(1, c.i[1])
                    .i(2, c.i[2]);
                let st = unsafe { sc_op(7, &mut bc, eb) };
                let mut pq = CpgCall::default().p(0, idx).i(0, -1);
                unsafe { cm_q(21, &mut pq) };
                let mut uq = CpgCall::default().i(0, 16).u(0, ioid as u64);
                let _ = unsafe { cm_op(12, &mut uq, eb) };
                let named = !sv.index_name.is_null()
                    && unsafe {
                        core::ffi::CStr::from_ptr(sift_cpg_rel_name(idx)).to_bytes()
                            == core::ffi::CStr::from_ptr(sv.index_name).to_bytes()
                    };
                // Check indisunique from pg_index syscache? Actually read via op 12 w=16 or keep unique flag in bc!
                let is_unique = bc.b[1];
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_pfree(oids.cast()) };
                    return st;
                }
                unsafe {
                    *cands.add(i) = PairBtreeCand {
                        oid: ioid,
                        ok: bc.b[0],
                        named,
                        has_pred: pq.b[0],
                        is_unique,
                    };
                }
            }
            if !oids.is_null() {
                unsafe { sift_cpg_pfree(oids.cast()) };
            }
            c.p[2] = arr;
            c.u[0] = n as u64;
            c.b[0] = !sv.index_name.is_null();
            SiftStatus::Ok
        }
        6 => {
            let sv = match unsafe { read_spec(c.p[0], c.i[0], eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let kn = unsafe { cstr_lossy(sv.key_name) };
            let rn = unsafe { cstr_lossy(sv.name) };
            let ra = unsafe { cstr_lossy(sv.a) };
            let rb = unsafe { cstr_lossy(sv.b) };
            let iname = unsafe { cstr_lossy(sv.index_name) };
            match c.i[1] {
                1 => unsafe {
                    raise(
                        2,
                        &format!(
                            "scope \"{kn}\": index \"{iname}\" is not a valid immediate btree on exactly ({ra}, {rb})"
                        ),
                        None,
                        Some(&format!(
                            "Name a btree of {rn} on its member and scope key columns, in either order; it may be unique or not, and partial."
                        )),
                        eb,
                    )
                },
                2 => unsafe {
                    raise(
                        6,
                        &format!("scope \"{kn}\": \"{rn}\" has no index \"{iname}\""),
                        None,
                        Some("USING names a btree of the scope relation."),
                        eb,
                    )
                },
                3 | 4 => {
                    let u = if c.i[1] == 4 { "" } else { "unique " };
                    unsafe {
                        raise(
                            18,
                            &format!(
                                "scope \"{kn}\": \"{rn}\" has two partial {u}btrees on ({ra}, {rb})"
                            ),
                            None,
                            Some(
                                "The predicate of the btree says which rows are pairs: name the one that does with USING <index> after the columns.",
                            ),
                            eb,
                        )
                    }
                }
                _ => SiftStatus::Ok,
            }
        }
        7 => {
            let rel = c.p[0];
            let roid = unsafe { sift_cpg_rel_oid(rel) };
            let (edges, n) =
                match unsafe { ks_dep_scan(c.u[0] as u32, false, b'n', true, true, eb) } {
                    Ok(v) => v,
                    Err(s) => return s,
                };
            let mut found = 0u32;
            for i in 0..n {
                let edge = unsafe { *edges.add(i) };
                let mut qk = CpgCall::default();
                qk.u[0] = edge as u64;
                unsafe { crate::r3_col_ffi::ks_host::sift_cm_ks_q_pub(11, &mut qk) };
                if !qk.b[0] || qk.i[0] as u8 != b'i' {
                    continue;
                }
                let mut gc = CpgCall::default().i(0, 7).u(0, edge as u64).b(0, true);
                if unsafe { sc_op(7, &mut gc, eb) } != SiftStatus::Ok || gc.u[1] as u32 != roid {
                    continue;
                }
                let mut idx = ptr::null_mut();
                let st = unsafe { sift_cpg_index_open(edge, ACCESS_SHARE_LOCK, &mut idx, eb) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_pfree(edges.cast()) };
                    return st;
                }
                let mut bc = CpgCall::default()
                    .i(0, 3)
                    .p(0, idx)
                    .i(1, c.i[0])
                    .i(2, c.i[1]);
                let st = unsafe { sc_op(7, &mut bc, eb) };
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                if st != SiftStatus::Ok {
                    unsafe { sift_cpg_pfree(edges.cast()) };
                    return st;
                }
                if bc.b[0] {
                    found = edge;
                    break;
                }
            }
            if !edges.is_null() {
                unsafe { sift_cpg_pfree(edges.cast()) };
            }
            c.u[1] = found as u64;
            SiftStatus::Ok
        }
        8 => unsafe { sc_op(5, c, eb) },
        9 => {
            let fact = c.p[0];
            let foid = unsafe { sift_cpg_rel_oid(fact) };
            let sv = match unsafe { read_spec(c.p[1], 0, eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let mut oc = CpgCall::default()
                .i(0, 18)
                .u(0, foid as u64)
                .p(0, sv.schema as *mut c_void)
                .p(1, sv.name as *mut c_void)
                .i(1, ACCESS_SHARE_LOCK as i64)
                .b(0, true);
            let st = unsafe { cm_op(12, &mut oc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let roid = oc.u[1] as u32;
            let (mut rel, mut a, mut b, mut bt) = (ptr::null_mut(), 0i16, 0i16, 0u32);
            if roid != 0 && roid != foid {
                let st = unsafe { sift_cpg_table_open(roid, ACCESS_SHARE_LOCK, &mut rel, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                a = unsafe { sift_cpg_get_attnum(roid, sv.a) };
                b = unsafe { sift_cpg_get_attnum(roid, sv.b) };
                let rinfo = unsafe { cm_rel_info(rel) };
                if rinfo.b[0] && a > 0 && b > 0 && a != b {
                    let (mut qa, mut qb) = (CpgCall::default(), CpgCall::default());
                    qa.p[0] = rinfo.p[1];
                    qa.i[0] = a as i64;
                    qb.p[0] = rinfo.p[1];
                    qb.i[0] = b as i64;
                    unsafe {
                        cm_q(20, &mut qa);
                        cm_q(20, &mut qb);
                    }
                    if qa.b[1] && qb.b[1] {
                        let mut lc = CpgCall::default().i(0, 7).p(0, rel);
                        let st = unsafe { cm_op(13, &mut lc, eb) };
                        if st != SiftStatus::Ok {
                            unsafe { sift_cpg_table_close(rel, NO_LOCK) };
                            return st;
                        }
                        let n = lc.i[1] as usize;
                        let oids = lc.p[1].cast::<u32>();
                        for i in 0..n {
                            let ioid = unsafe { *oids.add(i) };
                            let mut idx = ptr::null_mut();
                            let st = unsafe {
                                sift_cpg_index_open(ioid, ACCESS_SHARE_LOCK, &mut idx, eb)
                            };
                            if st != SiftStatus::Ok {
                                unsafe {
                                    sift_cpg_pfree(oids.cast());
                                    sift_cpg_table_close(rel, NO_LOCK)
                                };
                                return st;
                            }
                            let mut bc = CpgCall::default()
                                .i(0, 3)
                                .p(0, idx)
                                .i(1, a as i64)
                                .i(2, b as i64);
                            let _ = unsafe { sc_op(7, &mut bc, eb) };
                            let mut pq = CpgCall::default().p(0, idx).i(0, -1);
                            unsafe { cm_q(21, &mut pq) };
                            let plain = bc.b[0]
                                && bc.b[1]
                                && !pq.b[0]
                                && (sv.index_name.is_null()
                                    || unsafe {
                                        core::ffi::CStr::from_ptr(sift_cpg_rel_name(idx)).to_bytes()
                                            == core::ffi::CStr::from_ptr(sv.index_name).to_bytes()
                                    });
                            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                            if plain {
                                bt = ioid;
                                break;
                            }
                        }
                        if !oids.is_null() {
                            unsafe { sift_cpg_pfree(oids.cast()) };
                        }
                    }
                }
                if bt == 0 {
                    unsafe { sift_cpg_table_close(rel, NO_LOCK) };
                    rel = ptr::null_mut();
                }
            }
            c.p[2] = rel;
            c.i[0] = a as i64;
            c.i[1] = b as i64;
            c.u[0] = bt as u64;
            SiftStatus::Ok
        }
        10 => {
            let sv = match unsafe { read_spec(c.p[1], c.i[0], eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let mut rc = CpgCall::default().i(0, 5).p(0, c.p[0]);
            let st = unsafe { sc_op(7, &mut rc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            let kn = unsafe { cstr_lossy(sv.key_name) };
            let iname = unsafe { cstr_lossy(sift_cpg_rel_name(c.p[0])) };
            let ra = unsafe { cstr_lossy(sv.a) };
            let rb = unsafe { cstr_lossy(sv.b) };
            let rn = unsafe { cstr_lossy(sv.name) };
            let iref = unsafe { cstr_lossy(rc.p[2].cast()) };
            unsafe {
                raise(
                    6,
                    &format!(
                        "scope \"{kn}\": index \"{iname}\" has no recorded btree on ({ra}, {rb}) of \"{rn}\""
                    ),
                    None,
                    Some(&format!("REINDEX INDEX {iref} records it again.")),
                    eb,
                )
            }
        }
        11 => {
            let sv = match unsafe { read_spec(c.p[0], c.i[0], eb) } {
                Ok(v) => v,
                Err(s) => return s,
            };
            let kn = unsafe { cstr_lossy(sv.key_name) };
            let rn = unsafe { cstr_lossy(sv.name) };
            let ra = unsafe { cstr_lossy(sv.a) };
            let rb = unsafe { cstr_lossy(sv.b) };
            let iname = unsafe { cstr_lossy(sv.index_name) };
            if c.i[1] == 1 {
                let mut bn = ptr::null_mut();
                let st = unsafe { sift_r3_lock_rel_name_try(c.u[0] as u32, &mut bn, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let bns = unsafe { cstr_lossy(bn) };
                unsafe {
                    raise(
                        2,
                        &format!(
                            "scope \"{kn}\": the scope segments were written under the pairs of \"{bns}\", not \"{iname}\""
                        ),
                        None,
                        Some(
                            "Change the btree that defines the pairs with DROP INDEX and CREATE INDEX of this index, or make the index again without the scope and with it.",
                        ),
                        eb,
                    )
                }
            } else if c.i[1] == 2 {
                unsafe {
                    raise(
                        6,
                        &format!("scope \"{kn}\": \"{rn}\" has no btree index on ({ra}, {rb})"),
                        None,
                        Some(&format!(
                            "CREATE UNIQUE INDEX on {rn} ({ra}, {rb}), or make them its primary key: an immediate btree on exactly those two columns (a non-unique one makes the pairs a multiset of rows)."
                        )),
                        eb,
                    )
                }
            } else {
                let what =
                    ["direct pairs", "joined pairs", "via relation"][(c.i[0] as usize).min(2)];
                let bt = c.u[0] as u32;
                let mut pc = CpgCall::default().u(0, bt as u64).p(1, c.p[1]);
                let st = unsafe { sc_op(6, &mut pc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut bn = ptr::null_mut();
                let st = unsafe { sift_r3_lock_rel_name_try(bt, &mut bn, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let bns = unsafe { cstr_lossy(bn) };
                let mut idx = ptr::null_mut();
                let st = unsafe { sift_cpg_index_open(bt, ACCESS_SHARE_LOCK, &mut idx, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let mut bc = CpgCall::default().i(0, 3).p(0, idx);
                let _ = unsafe { sc_op(7, &mut bc, eb) };
                let uniq = bc.b[1];
                unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
                let pred_txt = if pc.p[3].is_null() {
                    std::string::String::new()
                } else {
                    format!(" that satisfy {}", unsafe { cstr_lossy(pc.p[3].cast()) })
                };
                if !uniq {
                    let label = if !sv.has_joined { "pairs" } else { what };
                    unsafe {
                        notice(
                            &format!(
                                "scope \"{kn}\": the {label} of \"{rn}\" ({ra}, {rb}) are the distinct rows of its non-unique btree \"{bns}\"{pred_txt}"
                            ),
                            Some(
                                "A pair may be several rows: a read with the meaning of IN or EXISTS counts a fact once, a join counts it once for each row and runs as written.",
                            ),
                            None,
                            eb,
                        )
                    }
                } else if !sv.has_joined {
                    unsafe {
                        notice(
                            &format!(
                                "scope \"{kn}\": the pairs of \"{rn}\" are the rows of its unique btree \"{bns}\"{pred_txt}"
                            ),
                            None,
                            None,
                            eb,
                        )
                    }
                } else {
                    unsafe {
                        notice(
                            &format!(
                                "scope \"{kn}\": the {what} of \"{rn}\" ({ra}, {rb}) are the rows of its unique btree \"{bns}\"{pred_txt}"
                            ),
                            None,
                            None,
                            eb,
                        )
                    }
                }
            }
        }
        12 => {
            if c.b[0] {
                let st = unsafe {
                    check_same_type(
                        c.p[0],
                        "via",
                        c.p[2],
                        c.i[2] as i16,
                        c.p[3],
                        c.i[4] as i16,
                        eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                let st = unsafe {
                    check_same_type(
                        c.p[0],
                        "member",
                        c.p[1],
                        c.i[0] as i16,
                        c.p[3],
                        c.i[5] as i16,
                        eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return st;
                }
                unsafe {
                    check_same_type(
                        c.p[0],
                        "scope key",
                        c.p[1],
                        c.i[1] as i16,
                        c.p[2],
                        c.i[3] as i16,
                        eb,
                    )
                }
            } else {
                let mut pc = CpgCall::default().u(0, c.u[0]).b(0, true);
                let st = unsafe { sc_op(6, &mut pc, eb) };
                if st != SiftStatus::Ok {
                    return st;
                }
                let arr = pc.p[4].cast::<i16>();
                let n = pc.i[1] as usize;
                for i in 0..n {
                    let st = unsafe { check_select(c.p[0], c.p[1], *arr.add(i), eb) };
                    if st != SiftStatus::Ok {
                        if !arr.is_null() {
                            unsafe { sift_cpg_pfree(arr.cast()) };
                        }
                        return st;
                    }
                }
                if !arr.is_null() {
                    unsafe { sift_cpg_pfree(arr.cast()) };
                }
                SiftStatus::Ok
            }
        }
        _ => SiftStatus::Ok,
    }
}
