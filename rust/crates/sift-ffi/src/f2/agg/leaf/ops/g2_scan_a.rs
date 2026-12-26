//! Rust leaf wrappers & migrated orchestration for `scan_fill_ffi` & `agg_source_batch` (replacing `f2_agg_pg_scan.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftStrView;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_ARRAY_OP, A_BMS_OP, A_COLL_OP, A_DATUM_OP, A_ENV_GLOBALS, A_ERR_OP, A_FUNC_TZ_OP, A_LIST_OP,
    A_MCXT_CREATE, A_MCXT_QUERY, A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE, A_STAT_PHASE,
    A_STORE_META, A_STR_NODE, A_SYSCACHE_OP, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, call_c,
    pg_list_len, pg_list_nth, pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_mem_allocated,
    pg_mcxt_switch,
};
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{CF2ScanRelMeta, CF2ZoneClauseInfo};
use crate::f2e_f2agg_ffi::scan_fill_ffi::{CAggCol, CAggMember, CAggScan};

use crate::f2::agg::consts::F_JSONB_ARRAY_LENGTH;
use crate::f2::agg::consts::F_LOWER_TEXT;
use crate::f2::agg::consts::NOT_EXPR;
use crate::f2::agg::consts::SAGG_JX_VALUE;
use crate::f2::agg::consts::SAGG_STAGE_UNCAST_WHERE;
use crate::f2::agg::consts::SAGG_STAGE_WHERE;

pub(crate) unsafe fn sift_pg_scan_rel_meta(
    rel: *mut c_void,
    is_table: bool,
    out: *mut CF2ScanRelMeta,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe { *out = CF2ScanRelMeta::default() };
    let mut rm = F2AggLeafArgs::default().ps([rel]);
    if unsafe { call_a(A_REL_META, &mut rm, err) } != SiftStatus::Ok {
        return false;
    }
    let mut sm = F2AggLeafArgs::default().ps([rel]).bs_arr([is_table]);
    if unsafe { call_a(A_STORE_META, &mut sm, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        *out = CF2ScanRelMeta {
            schema: sm.p[1].cast(),
            first: sm.p[2].cast(),
            store: if is_table { sm.p[3] } else { ptr::null_mut() },
            f2rel: if is_table { ptr::null() } else { sm.p[3] },
            desc: rm.p[1],
            relid: rm.w[0],
            indrelid: if is_table { 0 } else { rm.w[2] },
            locator: CRelFileLocator {
                spc_oid: rm.w[3],
                db_oid: rm.w[4],
                rel_number: rm.w[5],
            },
            schema_hash: sm.w[0],
            ncols: sm.s[0],
            is_table,
            timed: sm.b[1],
            headerless: is_table && sm.b[2],
        };
    }
    true
}

pub(crate) unsafe fn sift_pg_scan_mcxt_op(
    op: c_int,
    a0: *mut c_void,
    b0: *const c_void,
    c0: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    match op {
        1 => {
            a.w[0] = 1;
            a.p[0] = a0;
            unsafe { call_a(A_MCXT_QUERY, &mut a, ptr::null_mut()) };
            a.p[0]
        }
        2 => {
            unsafe { *c0.cast::<usize>() = pg_mcxt_mem_allocated(a0.cast()) };
            ptr::null_mut()
        }
        4 => (unsafe { pg_list_len(a0) }) as usize as *mut c_void,
        5 => unsafe { pg_list_nth(a0, b0 as usize as c_int) },
        0 => {
            a = F2AggLeafArgs::ws(1, 0).ps([a0, b0.cast_mut()]);
            if unsafe { call_a(A_MCXT_CREATE, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
        3 => {
            a.w[0] = 3;
            a.w[1] = a0 as usize as u32;
            if unsafe { call_a(A_TYPE_OP, &mut a, err) } == SiftStatus::Ok {
                unsafe {
                    *b0.cast_mut().cast::<i16>() = a.s[0] as i16;
                    *c0.cast::<bool>() = a.b[0];
                }
            }
            ptr::null_mut()
        }
        6..=8 => {
            a.w[0] = match op {
                6 => 2,
                7 => 0,
                _ => 1,
            };
            a.w[1] = a0 as usize as u32;
            a.s[0] = 1; // AccessShareLock
            if unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
        _ => {
            a.w[0] = match op {
                10 => 6,
                11 => 7,
                _ => 8,
            };
            a.s[0] = if op == 9 { 1 } else { 0 };
            a.p[0] = a0;
            unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) };
            ptr::null_mut()
        }
    }
}

pub(crate) unsafe fn sift_pg_sf_quals_read(s: *const CAggScan, c: *const CAggCol) -> bool {
    let a = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(
            108,
            0,
            0,
            &[s.cast_mut().cast(), c.cast_mut().cast()],
        )
    };
    a.b[0]
}

pub(crate) unsafe fn sift_pg_sf_bind_gates(
    s: *mut CAggScan,
    any_only: bool,
    err: *mut SiftErrBuf,
) -> bool {
    let sr = unsafe { &mut *s };
    let mut a9 =
        F2AggLeafArgs::ws(0, 9).ps([ptr::null_mut(), ptr::null_mut(), sr.spec.cast_mut().cast()]);
    unsafe { call_b(106, &mut a9, err) };
    let nflt = a9.s[1] as usize;
    let cl_sz = a9.u[0] as usize;
    let flt_list = a9.p[1];
    let arr = unsafe { pg_mcxt_alloc(ptr::null_mut(), nflt.max(1) * cl_sz, 0, false, err) };
    if arr.is_null() {
        return false;
    }
    sr.gate_clause = arr.cast();
    for f in 0..nflt {
        let mut ba = F2AggLeafArgs::ws(1, 0).ps([
            unsafe { pg_list_nth(flt_list, f as c_int) },
            sr.spec.cast_mut().cast(),
            unsafe { arr.cast::<u8>().add(f * cl_sz) }.cast(),
        ]);
        if unsafe { call_b(104, &mut ba, err) } != SiftStatus::Ok {
            return false;
        }
        if !ba.b[0] {
            if any_only {
                let mut inv = F2AggLeafArgs::ws(6, 0);
                inv.p[0] = c"FILTER clause of aggregate scan is not compiled"
                    .as_ptr()
                    .cast_mut()
                    .cast();
                unsafe { call_a(A_ERR_OP, &mut inv, err) };
            }
            sr.gate_clause = ptr::null_mut();
            return false;
        }
    }
    true
}

pub(crate) unsafe fn sift_pg_sf_stat_op(kind: c_int, id: c_int, n: u64, mask: c_int) {
    let mut a = F2AggLeafArgs::default();
    a.w[0] = match kind {
        0 => 1,
        1 => 2,
        _ => 3,
    };
    a.s[0] = if kind == 1 { mask } else { id };
    a.u[0] = n;
    unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
}

pub(crate) unsafe fn sift_pg_sf_batch_op(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *const c_void,
    n: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([op + 1, n])
        .ps([a0, b0, c0.cast_mut()]);
    let ok = unsafe { call_b(108, &mut a, err) == SiftStatus::Ok };
    ok && (op != 5 || a.b[0])
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_sf_json_op(
    op: c_int,
    typid: u32,
    jcast: bool,
    cls: u32,
    pay: *const c_char,
    plen: u32,
    fval: f64,
    cx: *mut c_void,
    i_out: *mut i64,
    f_out: *mut f64,
    s_out: *mut CSiftStrView,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let old = unsafe { pg_mcxt_switch(cx.cast()) };
            a.s[0] = 7;
            a.p[0] = pay.cast_mut().cast();
            a.w[1] = plen;
            let st = unsafe { call_b(108, &mut a, err) };
            unsafe { pg_mcxt_switch(old) };
            if st == SiftStatus::Ok && a.b[0] {
                unsafe { *i_out = a.i[0] };
                1
            } else {
                0
            }
        }
        1 | 2 => {
            a = F2AggLeafArgs::default()
                .ws_arr([3, typid, plen])
                .bs_arr([jcast])
                .ss_arr([if op == 1 { 0 } else { 2 }]);
            a.s[2] = if op == 1 && typid == TEXTOID {
                SAGG_C_TEXT as c_int
            } else {
                cls as c_int
            };
            a.f[0] = fval;
            a.p[0] = pay.cast_mut().cast();
            a.p[1] = cx;
            if unsafe { call_c(203, &mut a, err) } != SiftStatus::Ok {
                return 0;
            }
            if a.s[1] == SAGG_JX_VALUE {
                if op == 1 && (cls == SAGG_C_TEXT || typid == TEXTOID) {
                    unsafe {
                        *s_out = crate::agg_exec_f2_ffi::expr_str::sift_vx_strview(
                            a.p[2].cast(),
                            a.w[3],
                        );
                    }
                } else if cls == SAGG_C_F64 {
                    unsafe { *f_out = a.f[0] };
                } else {
                    unsafe { *i_out = a.i[0] };
                }
            }
            a.s[1]
        }
        3 => {
            a = F2AggLeafArgs::ws(0, 30)
                .ws_arr([0, plen])
                .ps([pay.cast_mut().cast(), cx]);
            if unsafe { call_c(203, &mut a, err) } == SiftStatus::Ok && a.b[0] {
                unsafe { *i_out = a.i[0] };
                1
            } else {
                0
            }
        }
        4 => {
            a = F2AggLeafArgs::default()
                .ws_arr([3, typid, plen])
                .bs_arr([jcast])
                .ss_arr([1])
                .ps([pay.cast_mut().cast(), cx]);
            unsafe { call_c(203, &mut a, err) };
            0
        }
        5 => {
            a = F2AggLeafArgs::ws(0, 31)
                .ws_arr([0, plen])
                .ps([pay.cast_mut().cast(), cx]);
            unsafe { call_c(203, &mut a, err) };
            0
        }
        _ => {
            a = F2AggLeafArgs::ws(0, 14).ws_arr([0, typid]).fs_arr([fval]);
            unsafe { call_b(108, &mut a, err) };
            0
        }
    }
}

pub(crate) unsafe fn sift_pg_mem_init_info(
    s: *const CAggScan,
    c: *const CSiftAggCol,
    m: *mut CAggMember,
    err: *mut SiftErrBuf,
) -> bool {
    let sr = unsafe { &*s };
    let cr = unsafe { &*c };
    let mr = unsafe { &mut *m };
    let mut mp = F2AggLeafArgs::default()
        .ws_arr([4])
        .ss_arr([8, i32::from(cr.jmember)])
        .ps([sr.spec.cast_mut().cast()]);
    if unsafe { call_b(104, &mut mp, err) } != SiftStatus::Ok {
        return false;
    }
    let path = mp.p[0];
    let mut nm = F2AggLeafArgs::default()
        .ss_arr([15, i32::from(cr.jmember)])
        .ps([sr.spec.cast_mut().cast()]);
    unsafe { call_b(108, &mut nm, err) };
    mr.path = path;
    mr.doc_att = if sr.is_table {
        cr.attno as i16
    } else {
        let mut ik = F2AggLeafArgs::ws(3, i32::from(cr.attno)).ps([sr.host]);
        unsafe { call_a(A_REL_META, &mut ik, err) };
        ik.s[1] as i16
    };
    if !mr.length {
        let plen = unsafe { pg_list_len(path) };
        let mut sv = F2AggLeafArgs::default().ps([unsafe { pg_list_nth(path, plen - 1) }]);
        unsafe { call_a(A_STR_NODE, &mut sv, err) };
        let name: *const c_char = sv.p[0].cast();
        mr.name = name;
        mr.len = unsafe { CStr::from_ptr(name).to_bytes().len() as u32 };
        mr.numeric_match = nm.p[0];
        if cr.typid == BOOLOID && !cr.jsonb_cast && nm.p[0].is_null() {
            let mut ct = F2AggLeafArgs::ws(2, 0)
                .bs_arr([true])
                .ps([name.cast_mut().cast()]);
            if unsafe { call_a(A_DATUM_OP, &mut ct, err) } != SiftStatus::Ok {
                return false;
            }
            mr.key_datum = ct.u[0] as usize as *mut c_void;
        }
    }
    true
}

pub(crate) unsafe fn sift_pg_mem_fetch_jsonb(
    vet: *mut c_void,
    batch_cx: *mut c_void,
    att: i16,
    tid: u64,
    need_fetch: bool,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if need_fetch {
        let mut ft = F2AggLeafArgs::ws(10, 0).us_arr([tid]).ps([vet]);
        if unsafe { call_b(100, &mut ft, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        if !ft.b[0] {
            let mut inv = F2AggLeafArgs::ws(6, 0);
            inv.p[0] = c"kept aggregate row missing on member read"
                .as_ptr()
                .cast_mut()
                .cast();
            unsafe { call_a(A_ERR_OP, &mut inv, err) };
            return ptr::null_mut();
        }
    }
    // `SiftAggVet.slot` is at offset 24 (heap:8, snap:8, fetch:8, slot:8 — read via op 201 w=2 s=7 using slot).
    // Even safer: read `vet->slot`! Let's check offset of `slot` in `SiftAggVet` (it's in `r3_f2su_ffi/unnest_run/abi.rs`!).
    let slot = unsafe { *(vet.cast::<*mut c_void>().add(3)) };
    let mut ga = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([7, i32::from(att)])
        .ps([slot]);
    if unsafe { call_c(201, &mut ga, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    unsafe { *isnull_out = ga.b[0] };
    if ga.b[0] {
        return ptr::null_mut();
    }
    let old = unsafe { pg_mcxt_switch(batch_cx.cast()) };
    let mut jb = F2AggLeafArgs::ws(7, 0).us_arr([ga.u[0]]);
    let st = unsafe { call_a(A_DATUM_OP, &mut jb, err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok {
        return ptr::null_mut();
    }
    jb.p[0]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_mem_jb_op(
    op: c_int,
    jb: *mut c_void,
    c: *const CAggCol,
    pay: *const c_char,
    plen: u32,
    cx: *mut c_void,
    i_out: *mut i64,
    pay_out: *mut *const c_char,
    plen_out: *mut u32,
    expr_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let mem = unsafe { &*(*c).member };
            a.w[0] = 7;
            a.p[0] = jb;
            a.p[1] = mem.key_datum;
            unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        1 => {
            let cr = unsafe { &*c };
            let mem = unsafe { &*cr.member };
            if cr.jsonb_cast
                || (cr.typid != INT2OID && cr.typid != INT4OID && cr.typid != INT8OID)
                || unsafe { pg_list_len(mem.path) } != 1
            {
                return false;
            }
            a.w[0] = 7;
            a.s[0] = 2;
            a.w[1] = mem.len;
            a.p[0] = jb;
            a.p[1] = mem.name.cast_mut().cast();
            if unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return false;
            }
            let v = a.i[0];
            unsafe { *i_out = v };
            cr.typid == INT8OID
                || (if cr.typid == INT4OID {
                    (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(&v)
                } else {
                    (i64::from(i16::MIN)..=i64::from(i16::MAX)).contains(&v)
                })
        }
        2 => {
            let path = if !c.is_null() {
                unsafe { (*(*c).member).path }
            } else {
                let mut ms = F2AggLeafArgs::ws(3, 0).ps([unsafe { *pay_out }.cast_mut().cast()]);
                if unsafe { call_a(A_STR_NODE, &mut ms, err) } != SiftStatus::Ok {
                    return false;
                }
                let mut m1 = F2AggLeafArgs::ws(13, 1).ps([ms.p[0]]);
                if unsafe { call_a(A_LIST_OP, &mut m1, err) } != SiftStatus::Ok {
                    return false;
                }
                m1.p[0]
            };
            a.s[0] = 29;
            a.w[1] = plen;
            a.p[0] = pay.cast_mut().cast();
            a.p[1] = path;
            a.p[2] = cx;
            if unsafe { call_c(203, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return false;
            }
            unsafe {
                *pay_out = a.p[3].cast();
                *plen_out = a.w[2];
            }
            true
        }
        3 => {
            let old = unsafe { pg_mcxt_switch(cx.cast()) };
            a.w[0] = 7;
            a.s[0] = 1;
            a.b[0] = unsafe { *i_out } != 0;
            let st = unsafe { call_a(A_FUNC_TZ_OP, &mut a, err) };
            unsafe { pg_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *pay_out = a.p[0].cast();
                *plen_out = a.w[0];
            }
            true
        }
        4 => {
            let cp = unsafe { pg_mcxt_alloc(cx.cast(), plen as usize, 0, false, err) };
            if cp.is_null() {
                return false;
            }
            unsafe { ptr::copy_nonoverlapping(pay.cast::<u8>(), cp.cast::<u8>(), plen as usize) };
            let mut mc = F2AggLeafArgs::default()
                .ws_arr([9, JSONBOID])
                .ss_arr([-1, -1])
                .us_arr([cp as usize as u64]);
            if unsafe { call_a(A_STR_NODE, &mut mc, err) } != SiftStatus::Ok {
                return false;
            }
            let mut m1 = F2AggLeafArgs::ws(13, 1).ps([mc.p[0]]);
            if unsafe { call_a(A_LIST_OP, &mut m1, err) } != SiftStatus::Ok {
                return false;
            }
            let mut mf = F2AggLeafArgs::default()
                .ws_arr([10, F_JSONB_ARRAY_LENGTH, INT4OID])
                .ps([m1.p[0]]);
            if unsafe { call_a(A_STR_NODE, &mut mf, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *expr_out = mf.p[0] };
            true
        }
        6 => {
            let nm = unsafe { (*(*c).member).numeric_match };
            let mut nu = F2AggLeafArgs::default().ps([nm.cast_mut()]);
            unsafe { call_a(A_NODE_UNPACK, &mut nu, err) };
            unsafe { *i_out = nu.u[0] as i64 };
            true
        }
        _ => {
            let old = unsafe { pg_mcxt_switch(cx.cast()) };
            a.s[0] = 8;
            a.w[1] = plen;
            a.p[0] = pay.cast_mut().cast();
            a.p[1] = unsafe { *pay_out }.cast_mut().cast();
            a.p[2] = expr_out.cast();
            let st = unsafe { call_b(108, &mut a, err) };
            unsafe { pg_mcxt_switch(old) };
            st == SiftStatus::Ok
        }
    }
}
pub(crate) unsafe fn sift_pg_sflt_pipe_op(
    op: c_int,
    p: *mut c_void,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *const c_void,
    cb_i: *const c_void,
    cb_e: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a;
    match op {
        0..=2 => {
            a = F2AggLeafArgs::ws(0, 9 + op).ps([
                p,
                a0,
                if op == 0 { cb_i.cast_mut() } else { b0 },
                c0.cast_mut(),
            ]);
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            if op == 2 {
                a.u[0] as usize as *mut c_void
            } else {
                a.p[0]
            }
        }
        3 => {
            let pp = unsafe { &*p.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggPipe>() };
            let jexpr = unsafe { (*(*pp.spec).ext).jexpr };
            let nj = unsafe { pg_list_len(jexpr) };
            for i in 0..nj {
                let je = unsafe { pg_list_nth(jexpr, i) };
                let mut vc = F2AggLeafArgs::ws(9, 0).ps([je]);
                if unsafe { call_a(A_BMS_OP, &mut vc, err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let nv = unsafe { pg_list_len(vc.p[0]) };
                let mut hit = false;
                for vi in 0..nv {
                    let mut nu = F2AggLeafArgs::default().ps([unsafe { pg_list_nth(vc.p[0], vi) }]);
                    unsafe { call_a(A_NODE_UNPACK, &mut nu, err) };
                    let att = nu.s[2];
                    if att > 0 {
                        let mut chk = F2AggLeafArgs::default()
                            .ss_arr([12, pp.rslot[(att - 1) as usize]])
                            .bs_arr([true])
                            .ps([
                                ptr::null_mut(),
                                cb_i.cast_mut(),
                                ptr::null_mut(),
                                c0.cast_mut(),
                            ]);
                        if unsafe { call_b(108, &mut chk, err) } == SiftStatus::Ok && chk.s[1] >= 0
                        {
                            hit = true;
                            break;
                        }
                    }
                }
                if hit {
                    let old = unsafe { pg_mcxt_switch(b0.cast()) };
                    let mut mt = F2AggLeafArgs::ws(0, 12).ps([
                        je,
                        cb_i.cast_mut(),
                        cb_e.cast_mut(),
                        c0.cast_mut(),
                        pp.rslot.as_ptr().cast_mut().cast(),
                    ]);
                    let st = unsafe { call_b(108, &mut mt, err) };
                    unsafe { pg_mcxt_switch(old) };
                    if st != SiftStatus::Ok {
                        return ptr::null_mut();
                    }
                    let mut ev = F2AggLeafArgs::ws(0, 13).ps([p, a0, mt.p[0]]);
                    let _ = unsafe { call_b(108, &mut ev, err) };
                }
            }
            ptr::null_mut()
        }
        _ => {
            let node = if !b0.is_null() {
                let mut m2 = F2AggLeafArgs::ws(13, 2).ps([a0, b0]);
                if unsafe { call_a(A_LIST_OP, &mut m2, err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                m2.p[0]
            } else {
                a0
            };
            let mut vc = F2AggLeafArgs::ws(9, 0).ps([node]);
            if unsafe { call_a(A_BMS_OP, &mut vc, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let vars = vc.p[0];
            let cap = p as usize as c_int;
            let out = c0.cast_mut().cast::<c_int>();
            let len = unsafe { pg_list_len(vars) };
            let mut n = 0i32;
            for i in 0..len {
                if n >= cap {
                    break;
                }
                let mut nu = F2AggLeafArgs::default().ps([unsafe { pg_list_nth(vars, i) }]);
                unsafe { call_a(A_NODE_UNPACK, &mut nu, err) };
                unsafe { *out.add(n as usize) = nu.s[2] };
                n += 1;
            }
            n as usize as *mut c_void
        }
    }
}
