//! Rust orchestration and leaf adapters replacing `src/host_pg/store_host.c`.

use super::leaf::q_sql;
use crate::abi::pg_types::CStripVarOut;
use crate::crt::host::ERRCODE_OBJECT_NOT_IN_PREREQ;
use crate::crt::host::pg;
use crate::crt::host::set_invariant;
use crate::crt::host::set_pg_err;
use crate::crt::{cstr_or_empty, pg_rs_call};
use crate::csys::store::COrderOps;
use crate::csys::store::CStoreOps;
use crate::csys::store::OwnsRelFn;
use crate::csys::store::sift_rs_store_caps_intersect;
use crate::csys::store::sift_rs_store_ops_for_oid;
use crate::csys::store::sift_rs_store_ops_register;
use crate::csys::store::sift_rs_store_ops_require;
use crate::csys::store_qual::{
    CTableColInfo, sift_rs_store_table_operand_exact, sift_rs_store_table_qual,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, PgNode, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// =========================================================================
// 2. Store & Qual Host Adapters & Entrypoints (`store_host.c` -> Rust)
// =========================================================================

#[inline]
pub(crate) fn sift_store_host_catalog_am(is_table: bool) -> u32 {
    q_sql::store_cat_am(i64::from(is_table)) as u32
}

#[inline]
pub(crate) fn sift_store_host_relid_relam(relid: u32) -> u32 {
    q_sql::store_relid_relam(i64::from(relid)) as u32
}

pub(crate) unsafe fn sift_store_host_mcxt_alloc(
    cx: *mut HostMemCtx,
    bytes: usize,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_alloc(cx.cast(), bytes as u64, result, err)
        })
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lbl = cstr_or_empty(
            (crate::crt::host::leaf::q_rt::rel_kind_and_name(i64::from(relid) | (2i64 << 32))
                as usize as *mut c_void)
                .cast(),
        );
        let msg = format!("relation {lbl} is no longer stored by a format of pg_sift");

        set_pg_err(
            err,
            ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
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
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_index_predicate(
                f as *mut c_void,
                u64::from(relid),
                u64::from(is_table),
                result,
                err,
            )
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_col_info(
    schema: *const c_void,
    attno: i16,
    out: *mut CTableColInfo,
) {
    unsafe { q_sql::qual_col_info(schema, out.cast(), i64::from(attno)) };
}

pub(crate) unsafe fn sift_qual_host_node_expr_type(
    node: *const PgNode,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_expr_type(node.cast_mut(), result, err)
        })
    }
}

#[repr(C)]
struct CConstInfoOut {
    datum: usize,
    typid: u32,
    is_const: bool,
    is_null: bool,
}

pub(crate) unsafe fn sift_qual_host_const_info(
    node: *const PgNode,
    is_const_out: &mut bool,
    is_null_out: &mut bool,
    typid_out: &mut u32,
    datum_out: &mut usize,
) {
    let mut out = CConstInfoOut {
        datum: 0,
        typid: 0,
        is_const: false,
        is_null: false,
    };
    unsafe {
        q_sql::qual_const_info(node, (&raw mut out).cast());
        *is_const_out = out.is_const;
        *is_null_out = out.is_null;
        *typid_out = out.typid;
        *datum_out = out.datum;
    }
}

#[inline]
pub(crate) fn sift_qual_host_f4_is_nan(datum: usize) -> bool {
    q_sql::qual_f4_nan(datum as i64) != 0
}

#[inline]
pub(crate) fn sift_qual_host_f8_is_nan(datum: usize) -> bool {
    q_sql::qual_f8_nan(datum as i64) != 0
}

pub(crate) unsafe fn sift_qual_host_numeric_exact(
    scale: c_int,
    datum: usize,
    eq: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| {
            pg::sift_crt_pg_key_fits(datum as u64, u64::from(eq), i64::from(scale), result, err)
        })
    }
}

pub(crate) unsafe fn sift_qual_host_strip_var(
    node: *mut PgNode,
    is_var_out: &mut bool,
    levelsup_out: &mut u32,
    attno_out: &mut i16,
) {
    let mut out = CStripVarOut {
        levelsup: 0,
        attno: 0,
        is_var: false,
    };
    unsafe {
        q_sql::qual_strip_var(node, (&raw mut out).cast());
        *is_var_out = out.is_var;
        *levelsup_out = out.levelsup;
        *attno_out = out.attno;
    }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_clause_kind(clause: *const PgNode) -> u32 {
    unsafe { pg::sift_crt_pg_clause_kind(clause) as u32 }
}

pub(crate) unsafe fn sift_qual_host_bool_qual(
    clause: *mut PgNode,
    out_op: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out_op, |result| {
            pg::sift_crt_pg_qual_copy(clause, result, err)
        })
    }
}

pub(crate) unsafe fn sift_qual_host_copy_opexpr(
    op: *mut PgNode,
    out_copy: &mut *mut PgNode,
    out_l: &mut *mut PgNode,
    out_r: &mut *mut PgNode,
    out_opno: &mut u32,
    out_nargs: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        crate::crt::host::outputs(|(result_p0, result_p1, result_p2, result_u0, result_i0)| {
            crate::crt::host::leaf::op_sql::qual_copy_opexpr(
                op, result_i0, result_p0, result_p1, result_p2, result_u0, err,
            )
        })
    } {
        Ok((result_p0, result_p1, result_p2, result_u0, result_i0)) => {
            *out_copy = result_p0;
            *out_l = result_p1;
            *out_r = result_p2;
            *out_opno = result_u0 as u32;
            *out_nargs = result_i0 as c_int;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_qual_host_commute_opexpr(
    q: *mut PgNode,
    lp: *mut *mut PgNode,
    rp: *mut *mut PgNode,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out_ok, |result| {
            pg::sift_crt_pg_qual_array(q, lp.cast(), rp.cast(), result, err)
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_qual_host_opexpr_opno(q: *const PgNode) -> u32 {
    unsafe { pg::sift_crt_pg_opno(q) as u32 }
}

#[inline]
pub(crate) fn sift_qual_host_op_strategy(opno: u32, opfamily: u32) -> c_int {
    let packed = (i64::from(opno) << 32) | i64::from(opfamily);
    q_sql::qual_op_strat(packed) as c_int
}

#[inline]
pub(crate) unsafe fn sift_qual_host_opexpr_strip_lhs(q: *mut PgNode, l: *mut PgNode) {
    unsafe { pg::sift_crt_pg_strip_lhs(q, l) };
}

#[repr(C)]
struct CSaopInspectOut {
    l: *mut PgNode,
    r: *mut PgNode,
    opno: u32,
    use_or: bool,
}

pub(crate) unsafe fn sift_qual_host_saop_inspect(
    sa: *mut PgNode,
    use_or_out: &mut bool,
    opno_out: &mut u32,
    l_out: &mut *mut PgNode,
    r_out: &mut *mut PgNode,
) {
    let mut out = CSaopInspectOut {
        l: ptr::null_mut(),
        r: ptr::null_mut(),
        opno: 0,
        use_or: false,
    };
    unsafe {
        q_sql::qual_saop_inspect(sa, (&raw mut out).cast());
        *use_or_out = out.use_or;
        *opno_out = out.opno;
        *l_out = out.l;
        *r_out = out.r;
    }
}

#[inline]
pub(crate) fn sift_qual_host_elem_type(arr_type: u32) -> u32 {
    unsafe {
        (u64::from(crate::crt::host::pg_syms::get_element_type(
            (i64::from(arr_type)) as u32,
        ))) as u32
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
        crate::crt::host::outputs(|(result_p0, result_p1, result_i0)| {
            crate::crt::host::leaf::op_sql::qual_deconstruct_arr(
                core::ptr::null_mut(),
                arr_datum as u64,
                u64::from(elemtype),
                0,
                result_i0,
                result_p0,
                result_p1,
                err,
            )
        })
    } {
        Ok((result_p0, result_p1, result_i0)) => {
            unsafe {
                *out_el = result_p0.cast();
                *out_nl = result_p1.cast();
                *out_n = result_i0 as c_int;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_qual_host_copy_saop_strip_lhs(
    sa: *mut PgNode,
    l: *mut PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| pg::sift_crt_pg_qual_left(sa, l, result, err))
    }
}

pub(crate) unsafe fn sift_qual_host_nulltest_inspect(
    nt: *mut PgNode,
    argisrow_out: &mut bool,
    arg_out: &mut *mut PgNode,
) {
    let mut arg: *mut c_void = ptr::null_mut();
    let isrow = unsafe { pg::sift_crt_pg_null_test(nt, (&raw mut arg).cast()) != 0 };
    *argisrow_out = isrow;
    *arg_out = arg.cast();
}

pub(crate) unsafe fn sift_qual_host_copy_nulltest_strip(
    nt: *mut PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::crt::host::return_value(out, |result| pg::sift_crt_pg_qual_right(nt, result, err))
    }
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
    const EMPTY_SLOT: Self = Self {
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
            slots: [StoreOpsMemo::EMPTY_SLOT; 8],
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
fn read_store_memo_env() -> CStoreMemoEnv {
    let mut env = CStoreMemoEnv {
        inval: 0,
        qgen: 0,
        cid: 0,
        fmt: 0,
        in_tx: false,
        quar: false,
    };
    unsafe { q_sql::store_memo_env((&raw mut env).cast()) };
    env
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_ops_register(ops: *const CStoreOps) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_store_ops_register(ops, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const CStoreOps {
    let env = read_store_memo_env();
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
        let env2 = read_store_memo_env();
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

pub unsafe extern "C" fn sift_store_table_operand_exact(
    coltype: u32,
    scale: c_int,
    operand: *const PgNode,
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
    q: *mut PgNode,
    lp: *mut *mut PgNode,
    rp: *mut *mut PgNode,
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
            match crate::crt::host::outputs(|(result_p0, result_p1, result_i0)| {
                crate::crt::host::leaf::op_sql::qual_deconstruct_arr(
                    arr,
                    0,
                    u64::from(elemtype),
                    1,
                    result_i0,
                    result_p0,
                    result_p1,
                    eb,
                )
            }) {
                Ok((result_p0, result_p1, result_i0)) => {
                    *el = result_p0.cast();
                    *nl = result_p1.cast();
                    *n = result_i0 as c_int;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
}

pub unsafe extern "C" fn sift_store_bool_qual(clause: *mut PgNode) -> *mut PgNode {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_qual_host_bool_qual(clause, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_table_qual(
    t: *const c_void,
    clause: *mut PgNode,
) -> *mut PgNode {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_store_table_qual(t, clause, out, eb)
        })
    }
}
