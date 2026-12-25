//! Rust orchestration and leaf adapters replacing `src/host_pg/store_host.c`.

use super::{
    ERRCODE_OBJECT_NOT_IN_PREREQ, OP_MCXT_ALLOC, OP_QUAL_BOOL_QUAL, OP_QUAL_COMMUTE_OPEXPR,
    OP_QUAL_COPY_NT_STRIP, OP_QUAL_COPY_OPEXPR, OP_QUAL_COPY_SAOP_STRIP, OP_QUAL_DECONSTRUCT_ARR,
    OP_QUAL_EXPR_TYPE, OP_QUAL_NUMERIC_EXACT, OP_STORE_CALL_OWNS, Q_QUAL_CLAUSE_KIND,
    Q_QUAL_COL_INFO, Q_QUAL_CONST_INFO, Q_QUAL_ELEM_TYPE, Q_QUAL_F4_NAN, Q_QUAL_F8_NAN,
    Q_QUAL_NT_INSPECT, Q_QUAL_OP_STRAT, Q_QUAL_OPEXPR_OPNO, Q_QUAL_OPEXPR_STRIP_LHS,
    Q_QUAL_SAOP_INSPECT, Q_QUAL_STRIP_VAR, Q_STORE_CAT_AM, Q_STORE_MEMO_ENV, Q_STORE_NOTE_FOREIGN,
    Q_STORE_RELID_RELAM, crt_call, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_ptr,
    crt_ret_u32, set_invariant, set_pg_err,
};
use crate::r3_core_ffi::{cstr_or_empty, pg_rs_call};
use crate::r3_csys_ffi::store_ops::{
    COrderOps, CStoreOps, OwnsRelFn, sift_rs_store_caps_intersect, sift_rs_store_ops_for_oid,
    sift_rs_store_ops_register, sift_rs_store_ops_require,
};
use crate::r3_csys_ffi::store_qual::{
    CTableColInfo, sift_rs_store_table_operand_exact, sift_rs_store_table_qual,
};
use crate::r3_f2_pc_ffi::pg_rs_call_out;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

// =========================================================================
// 2. Store & Qual Host Adapters & Entrypoints (`store_host.c` -> Rust)
// =========================================================================

#[inline]
pub(crate) unsafe fn sift_store_host_catalog_am(is_table: bool) -> u32 {
    unsafe {
        crt_q(
            Q_STORE_CAT_AM,
            ptr::null(),
            ptr::null(),
            i64::from(is_table),
        ) as u32
    }
}

#[inline]
pub(crate) unsafe fn sift_store_host_relid_relam(relid: u32) -> u32 {
    unsafe {
        crt_q(
            Q_STORE_RELID_RELAM,
            ptr::null(),
            ptr::null(),
            i64::from(relid),
        ) as u32
    }
}

#[inline]
pub(crate) unsafe fn sift_store_host_note_foreign_probe() {
    unsafe {
        crt_q(Q_STORE_NOTE_FOREIGN, ptr::null(), ptr::null(), 0);
    }
}

pub(crate) unsafe fn sift_store_host_mcxt_alloc(
    cx: *mut c_void,
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_ptr(OP_MCXT_ALLOC, &[cx], &[bytes as u64], &[], out, err) }
}

pub(crate) unsafe fn sift_store_host_raise_invariant(
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let s = unsafe { cstr_or_empty(msg) };
    unsafe { set_invariant(err, s) }
}

pub(crate) unsafe fn sift_store_host_raise_no_owner(
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let lbl = unsafe {
        cstr_or_empty(
            crt_q_ptr(
                super::Q_REL_KIND_AND_NAME,
                ptr::null(),
                ptr::null(),
                i64::from(relid) | (2i64 << 32),
            )
            .cast(),
        )
    };
    let msg = format!("relation {lbl} is no longer stored by a format of pg_sift");
    unsafe {
        set_pg_err(
            err,
            ERRCODE_OBJECT_NOT_IN_PREREQ,
            &msg,
            None,
            Some(
                "Run the statement again: its plan was made before the access method of the relation changed.",
            ),
        )
    }
}

pub(crate) unsafe fn sift_store_host_call_owns_rel(
    f: OwnsRelFn,
    relid: u32,
    is_table: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_STORE_CALL_OWNS,
            &[f as *mut c_void],
            &[u64::from(relid), u64::from(is_table)],
            &[],
            out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_col_info(
    schema: *const c_void,
    attno: i16,
    out: *mut CTableColInfo,
) {
    unsafe {
        crt_q(Q_QUAL_COL_INFO, schema, out.cast(), i64::from(attno));
    }
}

pub(crate) unsafe fn sift_qual_host_node_expr_type(
    node: *const c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_u32(OP_QUAL_EXPR_TYPE, &[node.cast_mut()], &[], &[], out, err) }
}

#[repr(C)]
struct CConstInfoOut {
    datum: usize,
    typid: u32,
    is_const: bool,
    is_null: bool,
}

pub(crate) unsafe fn sift_qual_host_const_info(
    node: *const c_void,
    is_const_out: *mut bool,
    is_null_out: *mut bool,
    typid_out: *mut u32,
    datum_out: *mut usize,
) {
    let mut out = CConstInfoOut {
        datum: 0,
        typid: 0,
        is_const: false,
        is_null: false,
    };
    unsafe {
        crt_q(Q_QUAL_CONST_INFO, node, (&raw mut out).cast(), 0);
        *is_const_out = out.is_const;
        *is_null_out = out.is_null;
        *typid_out = out.typid;
        *datum_out = out.datum;
    }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_f4_is_nan(datum: usize) -> bool {
    unsafe { crt_q_bool(Q_QUAL_F4_NAN, ptr::null(), ptr::null(), datum as i64) }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_f8_is_nan(datum: usize) -> bool {
    unsafe { crt_q_bool(Q_QUAL_F8_NAN, ptr::null(), ptr::null(), datum as i64) }
}

pub(crate) unsafe fn sift_qual_host_numeric_exact(
    scale: c_int,
    datum: usize,
    eq: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_QUAL_NUMERIC_EXACT,
            &[],
            &[datum as u64, u64::from(eq)],
            &[i64::from(scale)],
            out,
            err,
        )
    }
}

#[repr(C)]
struct CStripVarOut {
    levelsup: u32,
    attno: i16,
    is_var: bool,
}

pub(crate) unsafe fn sift_qual_host_strip_var(
    node: *mut c_void,
    is_var_out: *mut bool,
    levelsup_out: *mut u32,
    attno_out: *mut i16,
) {
    let mut out = CStripVarOut {
        levelsup: 0,
        attno: 0,
        is_var: false,
    };
    unsafe {
        crt_q(Q_QUAL_STRIP_VAR, node, (&raw mut out).cast(), 0);
        *is_var_out = out.is_var;
        *levelsup_out = out.levelsup;
        *attno_out = out.attno;
    }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_clause_kind(clause: *const c_void) -> u32 {
    unsafe { crt_q(Q_QUAL_CLAUSE_KIND, clause, ptr::null(), 0) as u32 }
}

pub(crate) unsafe fn sift_qual_host_bool_qual(
    clause: *mut c_void,
    out_op: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_ptr(OP_QUAL_BOOL_QUAL, &[clause], &[], &[], out_op, err) }
}

pub(crate) unsafe fn sift_qual_host_copy_opexpr(
    op: *mut c_void,
    out_copy: *mut *mut c_void,
    out_l: *mut *mut c_void,
    out_r: *mut *mut c_void,
    out_opno: *mut u32,
    out_nargs: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { crt_call(OP_QUAL_COPY_OPEXPR, &[op], &[], &[], err) } {
        Ok(a) => {
            unsafe {
                *out_copy = a.p[0];
                *out_l = a.p[1];
                *out_r = a.p[2];
                *out_opno = a.u[0] as u32;
                *out_nargs = a.i[0] as c_int;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_qual_host_commute_opexpr(
    q: *mut c_void,
    lp: *mut *mut c_void,
    rp: *mut *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_QUAL_COMMUTE_OPEXPR,
            &[q, lp.cast(), rp.cast()],
            &[],
            &[],
            out_ok,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_opexpr_opno(q: *const c_void) -> u32 {
    unsafe { crt_q(Q_QUAL_OPEXPR_OPNO, q, ptr::null(), 0) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_op_strategy(opno: u32, opfamily: u32) -> c_int {
    let packed = (i64::from(opno) << 32) | i64::from(opfamily);
    unsafe { crt_q(Q_QUAL_OP_STRAT, ptr::null(), ptr::null(), packed) as c_int }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_opexpr_strip_lhs(q: *mut c_void, l: *mut c_void) {
    unsafe {
        crt_q(Q_QUAL_OPEXPR_STRIP_LHS, q, l, 0);
    }
}

#[repr(C)]
struct CSaopInspectOut {
    l: *mut c_void,
    r: *mut c_void,
    opno: u32,
    use_or: bool,
}

pub(crate) unsafe fn sift_qual_host_saop_inspect(
    sa: *mut c_void,
    use_or_out: *mut bool,
    opno_out: *mut u32,
    l_out: *mut *mut c_void,
    r_out: *mut *mut c_void,
) {
    let mut out = CSaopInspectOut {
        l: ptr::null_mut(),
        r: ptr::null_mut(),
        opno: 0,
        use_or: false,
    };
    unsafe {
        crt_q(Q_QUAL_SAOP_INSPECT, sa, (&raw mut out).cast(), 0);
        *use_or_out = out.use_or;
        *opno_out = out.opno;
        *l_out = out.l;
        *r_out = out.r;
    }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_elem_type(arr_type: u32) -> u32 {
    unsafe {
        crt_q(
            Q_QUAL_ELEM_TYPE,
            ptr::null(),
            ptr::null(),
            i64::from(arr_type),
        ) as u32
    }
}

pub(crate) unsafe fn sift_qual_host_deconstruct_datum_array(
    arr_datum: usize,
    elemtype: u32,
    out_el: *mut *mut usize,
    out_nl: *mut *mut bool,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crt_call(
            OP_QUAL_DECONSTRUCT_ARR,
            &[],
            &[arr_datum as u64, u64::from(elemtype)],
            &[0],
            err,
        )
    } {
        Ok(a) => {
            unsafe {
                *out_el = a.p[0].cast();
                *out_nl = a.p[1].cast();
                *out_n = a.i[0] as c_int;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_qual_host_copy_saop_strip_lhs(
    sa: *mut c_void,
    l: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_ptr(OP_QUAL_COPY_SAOP_STRIP, &[sa, l], &[], &[], out, err) }
}

pub(crate) unsafe fn sift_qual_host_nulltest_inspect(
    nt: *mut c_void,
    argisrow_out: *mut bool,
    arg_out: *mut *mut c_void,
) {
    let mut arg: *mut c_void = ptr::null_mut();
    let isrow = unsafe { crt_q_bool(Q_QUAL_NT_INSPECT, nt, (&raw mut arg).cast(), 0) };
    unsafe {
        *argisrow_out = isrow;
        *arg_out = arg;
    }
}

pub(crate) unsafe fn sift_qual_host_copy_nulltest_strip(
    nt: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_ptr(OP_QUAL_COPY_NT_STRIP, &[nt], &[], &[], out, err) }
}

// ---- StoreOps 8-entry memo cache (moved from `store_host.c` to Rust!) ----

#[derive(Copy, Clone)]
struct StoreOpsMemo {
    relid: u32,
    is_table: bool,
    inval: u64,
    cid: u32,
    qgen: u64,
    fmt: i32,
    ops: *const CStoreOps,
}

impl StoreOpsMemo {
    const EMPTY: Self = Self {
        relid: 0,
        is_table: false,
        inval: 0,
        cid: 0,
        qgen: 0,
        fmt: 0,
        ops: ptr::null(),
    };
}

struct StoreMemoRing {
    slots: [StoreOpsMemo; 8],
    next: usize,
}

thread_local! {
    static STORE_MEMO: RefCell<StoreMemoRing> = const {
        RefCell::new(StoreMemoRing {
            slots: [StoreOpsMemo::EMPTY; 8],
            next: 0,
        })
    };
}

#[repr(C)]
struct CStoreMemoEnv {
    inval: u64,
    qgen: u64,
    cid: u32,
    fmt: i32,
    in_tx: bool,
    quar: bool,
}

#[inline]
unsafe fn read_store_memo_env(is_table: bool) -> CStoreMemoEnv {
    let mut env = CStoreMemoEnv {
        inval: 0,
        qgen: 0,
        cid: 0,
        fmt: 0,
        in_tx: false,
        quar: false,
    };
    unsafe {
        crt_q(
            Q_STORE_MEMO_ENV,
            (&raw mut env).cast(),
            ptr::null(),
            i64::from(is_table),
        );
    }
    env
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_ops_register(ops: *const CStoreOps) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_store_ops_register(ops, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const CStoreOps {
    let env = unsafe { read_store_memo_env(is_table) };
    if env.in_tx && relid != 0 && !env.quar {
        let hit = STORE_MEMO.with(|c| {
            let s = c.borrow();
            s.slots.iter().find_map(|m| {
                (m.relid == relid
                    && m.is_table == is_table
                    && m.inval == env.inval
                    && m.cid == env.cid
                    && m.qgen == env.qgen
                    && m.fmt == env.fmt)
                    .then_some(m.ops)
            })
        });
        if let Some(ops) = hit {
            return ops;
        }
    }
    let ops = unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_store_ops_for_oid(relid, is_table, out, eb)
        })
    };
    if env.in_tx && relid != 0 && !env.quar && !ops.is_null() {
        let env2 = unsafe { read_store_memo_env(is_table) };
        if env2.inval == env.inval && (is_table || (!env2.quar && env2.qgen == env.qgen)) {
            STORE_MEMO.with(|c| {
                let mut s = c.borrow_mut();
                let idx = s.next;
                s.slots[idx] = StoreOpsMemo {
                    relid,
                    is_table,
                    inval: env.inval,
                    cid: env.cid,
                    qgen: env.qgen,
                    fmt: env.fmt,
                    ops,
                };
                s.next = (idx + 1) & 7;
            });
        }
    }
    ops
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_ops_require(relid: u32, is_table: bool) -> *const CStoreOps {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_store_ops_require(relid, is_table, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_order_ops(relid: u32, is_table: bool) -> *const COrderOps {
    let ops = unsafe { sift_store_ops_for_oid(relid, is_table) };
    if ops.is_null() {
        ptr::null()
    } else {
        unsafe { (*ops).order }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_caps_intersect(
    a: *const CStoreOps,
    b: *const CStoreOps,
    cx: *mut c_void,
) -> *const CStoreOps {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_store_caps_intersect(a, b, cx, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_table_operand_exact(
    coltype: u32,
    scale: c_int,
    operand: *const c_void,
    eq: bool,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_store_table_operand_exact(coltype, scale, operand, eq, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_commute_opexpr(
    q: *mut c_void,
    lp: *mut *mut c_void,
    rp: *mut *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_qual_host_commute_opexpr(q, lp, rp, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_deconstruct_array(
    arr: *mut c_void,
    elemtype: u32,
    el: *mut *mut usize,
    nl: *mut *mut bool,
    n: *mut c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match crt_call(
                OP_QUAL_DECONSTRUCT_ARR,
                &[arr],
                &[0, u64::from(elemtype)],
                &[1],
                eb,
            ) {
                Ok(a) => {
                    *el = a.p[0].cast();
                    *nl = a.p[1].cast();
                    *n = a.i[0] as c_int;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_bool_qual(clause: *mut c_void) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_qual_host_bool_qual(clause, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_table_qual(
    t: *const c_void,
    clause: *mut c_void,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_store_table_qual(t, clause, out, eb)
        })
    }
}
