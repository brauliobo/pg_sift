//! Shared PostgreSQL AST primitive host (`#[cfg(feature = "host-pg")]`)
//! backed by `pl_cte_leaf` (`sift_pg_pl_cte_leaf`).

use core::ffi::{CStr, c_char, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::pg_ast::{
    PgAstRead, PgCteInfo, PgJoinInfo, PgPtr, PgQueryInfo, PgRteInfo, PgVarInfo,
};

use crate::agg::plan::cte::leaf::{
    FD_CTE_MAT, FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REC, FD_CTE_REFCOUNT, FD_FROM_LIST,
    FD_FROM_QUALS, FD_JOIN_LARG, FD_JOIN_QUALS, FD_JOIN_RARG, FD_JOIN_RTI, FD_JOIN_TYPE,
    FD_Q_CMD_TYPE, FD_Q_CTES, FD_Q_DCLAUSE, FD_Q_GCLAUSE, FD_Q_GSETS, FD_Q_HAS_AGGS,
    FD_Q_HAS_DIST_ON, FD_Q_HAS_GROUP_RTE, FD_Q_HAS_MOD_CTE, FD_Q_HAS_RLS, FD_Q_HAS_SRFS,
    FD_Q_HAS_SUBLINKS, FD_Q_HAS_WIN, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF,
    FD_Q_PERMINFOS, FD_Q_ROWMARKS, FD_Q_RTABLE, FD_Q_SCLAUSE, FD_Q_SETOPS, FD_Q_TLIST,
    FD_Q_WCLAUSE, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_FUNCS, FD_RTE_INH, FD_RTE_JOINALIASVARS,
    FD_RTE_JTYPE, FD_RTE_KIND, FD_RTE_LATERAL, FD_RTE_RELID, FD_RTE_RELKIND, FD_RTE_SEC_BARRIER,
    FD_RTE_SEC_QUALS, FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_RTE_TABLESAMPLE, FD_RTR_RTI,
    FD_SETOP_ALL, FD_SETOP_LARG, FD_SETOP_OP, FD_SETOP_RARG, FD_SGC_REF, FD_SL_SUBSELECT,
    FD_SL_TESTEXPR, FD_VAR_ATTNO, FD_VAR_COLLID, FD_VAR_LVLSUP, FD_VAR_NO, FD_VAR_TYPE, FD_WC_PART,
    NK_FROM, NK_JOIN, NK_QUERY, NK_RTR, NK_SETOP, NK_SUBLINK, PG_CMD_SELECT, PG_CTE_MAT_ALWAYS,
    PG_CTE_MAT_NEVER, PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_INNER, PG_JOIN_LEFT, PG_JOIN_RIGHT,
    PG_JOIN_SEMI, PG_RELKIND_FOREIGN, PG_RELKIND_PARTITIONED, PG_RTE_CTE, PG_RTE_FUNCTION,
    PG_RTE_GROUP, PG_RTE_JOIN, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_VALUES, PG_SETOP_UNION,
    QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_RT_SUBQUERIES, cstr_u64, fd_get, node_tags, p_bms_add,
    p_bms_empty, p_bms_member, p_bms_members, p_lappend, p_list_append_unique_ptr, p_list_len,
    p_list_nth, p_list_nth_int, p_list_nth_oid, pred, void_op,
};
use crate::agg::plan::cte::tree::{WalkCtrl, walk_expr, walk_query};

/// Pointers extracted from a PostgreSQL `Query` node (`SiftPgQueryPtrs` in `ir_rs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPgQueryPtrs {
    pub rtable: *mut c_void,
    pub jointree: *mut c_void,
    pub setops: *mut c_void,
    pub tlist: *mut c_void,
    pub ctes: *mut c_void,
    pub gclause: *mut c_void,
    pub wclause: *mut c_void,
    pub having: *mut c_void,
}

/// Fields extracted from a PostgreSQL `RangeTblEntry` (`SiftPgRteInfo` in `ir_rs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPgRteInfo {
    pub kind: u8,
    pub jtype: u8,
    pub _pad: [u8; 2],
    pub flags: u32,
    pub relid: u32,
    pub ctelevelsup: u32,
    pub subquery: *mut c_void,
    pub aux: *mut c_void,
    pub ctename: *const c_char,
}

impl Default for SiftPgRteInfo {
    fn default() -> Self {
        Self {
            kind: 0,
            jtype: 0,
            _pad: [0; 2],
            flags: 0,
            relid: 0,
            ctelevelsup: 0,
            subquery: core::ptr::null_mut(),
            aux: core::ptr::null_mut(),
            ctename: core::ptr::null(),
        }
    }
}

/// Fields extracted from a PostgreSQL `RangeTblRef` / `FromExpr` / `JoinExpr` / `SetOperationStmt`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPgJoinInfo {
    pub kind: u8,
    pub jtype: u8,
    pub _pad: [u8; 2],
    pub rti: i32,
    pub a: *mut c_void,
    pub b: *mut c_void,
    pub quals: *mut c_void,
}

impl Default for SiftPgJoinInfo {
    fn default() -> Self {
        Self {
            kind: 0,
            jtype: 0,
            _pad: [0; 2],
            rti: 0,
            a: core::ptr::null_mut(),
            b: core::ptr::null_mut(),
            quals: core::ptr::null_mut(),
        }
    }
}

/// Fields extracted from a PostgreSQL `CommonTableExpr`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPgCteInfo {
    pub mat: u8,
    pub recursive: bool,
    pub _pad: [u8; 2],
    pub refcount: i32,
    pub ctequery: *mut c_void,
    pub name: *const c_char,
}

impl Default for SiftPgCteInfo {
    fn default() -> Self {
        Self {
            mat: 0,
            recursive: false,
            _pad: [0; 2],
            refcount: 0,
            ctequery: core::ptr::null_mut(),
            name: core::ptr::null(),
        }
    }
}

/// Fields extracted from a PostgreSQL `Var`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPgVarInfo {
    pub varno: u32,
    pub levelsup: u32,
    pub vartype: u32,
    pub varcollid: u32,
    pub varattno: i16,
    pub _pad: i16,
}

#[inline]
pub fn to_ptr(p: PgPtr) -> *mut c_void {
    p.0 as usize as *mut c_void
}

#[inline]
pub fn to_cptr(p: PgPtr) -> *const c_void {
    p.0 as usize as *const c_void
}

#[inline]
pub fn from_ptr(p: *const c_void) -> PgPtr {
    PgPtr(p as usize as u64)
}

/// Dereferences a required writable out-pointer or returns `SiftError::InvalidParam`.
///
/// # Safety
/// When non-null, `ptr` must be valid, properly aligned, and exclusively writable for `'a`.
#[inline]
pub unsafe fn req_mut<'a, T>(ptr: *mut T, name: &str) -> Result<&'a mut T, SiftError> {
    // SAFETY: caller upholds validity and exclusivity when non-null.
    unsafe { ptr.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("null {name}"),
    })
}

/// Writes optional `out_b` and `out_p` return slots from a dispatch entrypoint.
///
/// # Safety
/// Each non-null output pointer must be valid and writable.
#[inline]
pub unsafe fn write_opt_bp(out_b: *mut bool, rb: bool, out_p: *mut *mut c_void, rp: PgPtr) {
    // SAFETY: caller upholds validity when `out_b` is non-null.
    if let Some(p) = unsafe { out_b.as_mut() } {
        *p = rb;
    }
    // SAFETY: caller upholds validity when `out_p` is non-null.
    if let Some(p) = unsafe { out_p.as_mut() } {
        *p = to_ptr(rp);
    }
}

/// Converts a nullable C string pointer into an owned Rust `String`.
///
/// # Safety
/// If `p` is non-null, it must point to a valid NUL-terminated C string.
pub unsafe fn cstr_to_string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

pub fn check_stack_and_int() -> Result<(), SiftError> {
    void_op(13, &[])?;
    Ok(())
}

pub fn list_len(list: PgPtr) -> usize {
    p_list_len(list.0)
}

pub fn list_nth(list: PgPtr, idx: usize) -> PgPtr {
    PgPtr(p_list_nth(list.0, idx))
}

pub fn list_nth_int(list: PgPtr, idx: usize) -> i32 {
    p_list_nth_int(list.0, idx)
}

pub fn list_nth_oid(list: PgPtr, idx: usize) -> u32 {
    p_list_nth_oid(list.0, idx)
}

pub fn node_kind(node: PgPtr) -> u8 {
    let k = node_tags(node.0).1;
    if k <= 23 { k } else { 24 }
}

fn enc_jtype_u8(jt: u64) -> u8 {
    match jt {
        PG_JOIN_INNER => 0,
        PG_JOIN_LEFT => 1,
        PG_JOIN_FULL => 2,
        PG_JOIN_RIGHT => 3,
        PG_JOIN_SEMI => 4,
        PG_JOIN_ANTI => 5,
        _ => 6,
    }
}

fn enc_rte_kind_u8(k: u64) -> u8 {
    match k {
        PG_RTE_RELATION => 0,
        PG_RTE_SUBQUERY => 1,
        PG_RTE_JOIN => 2,
        PG_RTE_FUNCTION => 3,
        PG_RTE_VALUES => 4,
        PG_RTE_CTE => 5,
        PG_RTE_GROUP => 6,
        _ => 7,
    }
}

pub fn query_flags(q: PgPtr) -> u32 {
    if q.is_null() {
        return 0;
    }
    let p = q.0;
    let b = |id: u16, bit: u32| if fd_get(p, id) != 0 { 1u32 << bit } else { 0 };
    (if fd_get(p, FD_Q_CMD_TYPE) == PG_CMD_SELECT {
        1
    } else {
        0
    }) | b(FD_Q_HAS_AGGS, 1)
        | b(FD_Q_HAS_WIN, 2)
        | b(FD_Q_HAS_SRFS, 3)
        | b(FD_Q_HAS_SUBLINKS, 4)
        | b(FD_Q_HAS_DIST_ON, 5)
        | b(FD_Q_HAS_MOD_CTE, 6)
        | b(FD_Q_HAS_RLS, 7)
        | b(FD_Q_HAS_GROUP_RTE, 8)
        | b(FD_Q_GSETS, 9)
        | b(FD_Q_GCLAUSE, 10)
        | b(FD_Q_DCLAUSE, 11)
        | b(FD_Q_SCLAUSE, 12)
        | b(FD_Q_LIMIT_CNT, 13)
        | b(FD_Q_ROWMARKS, 14)
        | b(FD_Q_HAVING, 15)
        | b(FD_Q_SETOPS, 16)
        | b(FD_Q_CTES, 17)
        | b(FD_Q_PERMINFOS, 18)
        | b(FD_Q_LIMIT_OFF, 19)
}

pub fn query_ptrs(q: PgPtr) -> SiftPgQueryPtrs {
    if q.is_null() {
        return SiftPgQueryPtrs::default();
    }
    let p = q.0;
    SiftPgQueryPtrs {
        rtable: fd_get(p, FD_Q_RTABLE) as usize as *mut c_void,
        jointree: fd_get(p, FD_Q_JOINTREE) as usize as *mut c_void,
        setops: fd_get(p, FD_Q_SETOPS) as usize as *mut c_void,
        tlist: fd_get(p, FD_Q_TLIST) as usize as *mut c_void,
        ctes: fd_get(p, FD_Q_CTES) as usize as *mut c_void,
        gclause: fd_get(p, FD_Q_GCLAUSE) as usize as *mut c_void,
        wclause: fd_get(p, FD_Q_WCLAUSE) as usize as *mut c_void,
        having: fd_get(p, FD_Q_HAVING) as usize as *mut c_void,
    }
}

pub fn join_fields(node: PgPtr) -> SiftPgJoinInfo {
    let mut out = SiftPgJoinInfo::default();
    if node.is_null() {
        return out;
    }
    let k = node_kind(node);
    out.kind = k;
    let p = node.0;
    match k {
        NK_RTR => out.rti = fd_get(p, FD_RTR_RTI) as i32,
        NK_FROM => {
            out.a = fd_get(p, FD_FROM_LIST) as usize as *mut c_void;
            out.quals = fd_get(p, FD_FROM_QUALS) as usize as *mut c_void;
        }
        NK_JOIN => {
            out.jtype = enc_jtype_u8(fd_get(p, FD_JOIN_TYPE));
            out.rti = fd_get(p, FD_JOIN_RTI) as i32;
            out.a = fd_get(p, FD_JOIN_LARG) as usize as *mut c_void;
            out.b = fd_get(p, FD_JOIN_RARG) as usize as *mut c_void;
            out.quals = fd_get(p, FD_JOIN_QUALS) as usize as *mut c_void;
        }
        NK_SETOP => {
            out.jtype =
                u8::from(fd_get(p, FD_SETOP_OP) == PG_SETOP_UNION && fd_get(p, FD_SETOP_ALL) != 0);
            out.a = fd_get(p, FD_SETOP_LARG) as usize as *mut c_void;
            out.b = fd_get(p, FD_SETOP_RARG) as usize as *mut c_void;
        }
        _ => {}
    }
    out
}

pub fn rte_fields(rte: PgPtr) -> SiftPgRteInfo {
    if rte.is_null() {
        return SiftPgRteInfo::default();
    }
    let p = rte.0;
    let rk = fd_get(p, FD_RTE_KIND);
    let rkind = fd_get(p, FD_RTE_RELKIND);
    let flags = u32::from(fd_get(p, FD_RTE_LATERAL) != 0)
        | (u32::from(fd_get(p, FD_RTE_SELF_REF) != 0) << 1)
        | (u32::from(fd_get(p, FD_RTE_SEC_QUALS) != 0) << 2)
        | (u32::from(fd_get(p, FD_RTE_TABLESAMPLE) != 0) << 3)
        | (u32::from(fd_get(p, FD_RTE_SEC_BARRIER) != 0) << 4)
        | (u32::from(fd_get(p, FD_RTE_INH) != 0) << 5)
        | (u32::from(rkind == PG_RELKIND_PARTITIONED) << 6)
        | (u32::from(rkind == PG_RELKIND_FOREIGN) << 7);
    let aux = if rk == PG_RTE_JOIN {
        fd_get(p, FD_RTE_JOINALIASVARS)
    } else {
        fd_get(p, FD_RTE_FUNCS)
    };
    SiftPgRteInfo {
        kind: enc_rte_kind_u8(rk),
        jtype: enc_jtype_u8(fd_get(p, FD_RTE_JTYPE)),
        _pad: [0; 2],
        flags,
        relid: fd_get(p, FD_RTE_RELID) as u32,
        ctelevelsup: fd_get(p, FD_RTE_CTE_LVL) as u32,
        subquery: fd_get(p, FD_RTE_SUBQUERY) as usize as *mut c_void,
        aux: aux as usize as *mut c_void,
        ctename: fd_get(p, FD_RTE_CTENAME) as usize as *const c_char,
    }
}

pub fn cte_fields(cte: PgPtr) -> SiftPgCteInfo {
    if cte.is_null() {
        return SiftPgCteInfo::default();
    }
    let p = cte.0;
    let m = fd_get(p, FD_CTE_MAT);
    SiftPgCteInfo {
        mat: if m == PG_CTE_MAT_ALWAYS {
            1
        } else if m == PG_CTE_MAT_NEVER {
            2
        } else {
            0
        },
        recursive: fd_get(p, FD_CTE_REC) != 0,
        _pad: [0; 2],
        refcount: fd_get(p, FD_CTE_REFCOUNT) as i32,
        ctequery: fd_get(p, FD_CTE_QUERY) as usize as *mut c_void,
        name: fd_get(p, FD_CTE_NAME) as usize as *const c_char,
    }
}

pub fn var_fields(var: PgPtr) -> SiftPgVarInfo {
    if var.is_null() {
        return SiftPgVarInfo::default();
    }
    let p = var.0;
    SiftPgVarInfo {
        varno: fd_get(p, FD_VAR_NO) as u32,
        levelsup: fd_get(p, FD_VAR_LVLSUP) as u32,
        vartype: fd_get(p, FD_VAR_TYPE) as u32,
        varcollid: fd_get(p, FD_VAR_COLLID) as u32,
        varattno: fd_get(p, FD_VAR_ATTNO) as i16,
        _pad: 0,
    }
}

pub fn pg_equal(a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
    Ok(pred(101, a.0, b.0, 0)? != 0)
}

pub fn pg_list_append(list: PgPtr, elem: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(PgPtr(p_lappend(list.0, elem.0)?))
}

pub fn pg_list_append_unique_ptr(list: PgPtr, elem: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(PgPtr(p_list_append_unique_ptr(list.0, elem.0)?))
}

pub fn pg_bms_add(bms: PgPtr, x: i32) -> Result<PgPtr, SiftError> {
    Ok(PgPtr(p_bms_add(bms.0, x)?))
}

pub fn pg_contain_volatile(node: PgPtr) -> Result<bool, SiftError> {
    Ok(pred(106, node.0, 0, 0)? != 0)
}

pub fn collect_sublink_queries(q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
    let mut out = Vec::new();
    walk_query(
        q.0,
        QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES,
        true,
        &mut |n| {
            let (_, k, _) = node_tags(n);
            if k == NK_SUBLINK {
                let sub = fd_get(n, FD_SL_SUBSELECT);
                if sub != 0 && node_tags(sub).1 == NK_QUERY {
                    out.push(PgPtr(sub));
                }
                let te = fd_get(n, FD_SL_TESTEXPR);
                let mut inner = Vec::new();
                walk_expr(te, true, &mut |x| {
                    let (_, xk, _) = node_tags(x);
                    if xk == NK_SUBLINK {
                        let s2 = fd_get(x, FD_SL_SUBSELECT);
                        if s2 != 0 && node_tags(s2).1 == NK_QUERY {
                            inner.push(PgPtr(s2));
                        }
                        return Ok(WalkCtrl::Recurse);
                    }
                    Ok(if xk == NK_QUERY {
                        WalkCtrl::Skip
                    } else {
                        WalkCtrl::Recurse
                    })
                })?;
                out.extend(inner);
                return Ok(WalkCtrl::Skip);
            }
            Ok(if k == NK_QUERY {
                WalkCtrl::Skip
            } else {
                WalkCtrl::Recurse
            })
        },
    )?;
    Ok(out)
}

pub fn bms_members(bms: PgPtr) -> Vec<u32> {
    p_bms_members(bms.0)
}

/// Runs a fallible closure inside `ffi_guard!` and writes its boolean result to `out_b`.
///
/// # Safety
/// `out_b` must be a valid writable `*mut bool`, and `err` must satisfy `ffi_guard!`.
pub unsafe fn guard_bool<F>(out_b: *mut bool, err: *mut SiftErrBuf, f: F) -> SiftStatus
where
    F: FnOnce(&mut PgCteHost) -> Result<bool, SiftError>,
{
    crate::ffi_guard!(err, {
        // SAFETY: caller guarantees `out_b` is valid and writable.
        let slot = unsafe { req_mut(out_b, "out_b") }?;
        let mut host = PgCteHost;
        *slot = f(&mut host)?;
        Ok(())
    })
}

/// Shared zero-sized PG AST host implementing [`PgAstRead`] and per-pass CTE host traits.
#[derive(Debug)]
pub struct PgCteHost;

impl PgAstRead for PgCteHost {
    type Error = SiftError;

    fn check_stack_and_int(&mut self) -> Result<(), SiftError> {
        check_stack_and_int()
    }

    fn node_kind(&self, n: PgPtr) -> u8 {
        node_kind(n)
    }

    fn list_len(&self, list: PgPtr) -> usize {
        list_len(list)
    }

    fn list_nth(&self, list: PgPtr, idx: usize) -> PgPtr {
        list_nth(list, idx)
    }

    fn list_nth_int(&self, list: PgPtr, idx: usize) -> i32 {
        list_nth_int(list, idx)
    }

    fn list_nth_oid(&self, list: PgPtr, idx: usize) -> u32 {
        list_nth_oid(list, idx)
    }

    fn bms_member(&self, bms: PgPtr, x: i32) -> bool {
        p_bms_member(bms.0, x)
    }

    fn bms_empty(&self, bms: PgPtr) -> bool {
        p_bms_empty(bms.0)
    }

    fn bms_members(&self, bms: PgPtr) -> Vec<u32> {
        bms_members(bms)
    }

    fn query_info(&self, q: PgPtr) -> PgQueryInfo {
        let p = query_ptrs(q);
        PgQueryInfo {
            flags: query_flags(q),
            rtable: from_ptr(p.rtable),
            jointree: from_ptr(p.jointree),
            setops: from_ptr(p.setops),
            tlist: from_ptr(p.tlist),
            ctes: from_ptr(p.ctes),
            gclause: from_ptr(p.gclause),
            wclause: from_ptr(p.wclause),
            having: from_ptr(p.having),
        }
    }

    fn rte_info(&self, rte: PgPtr) -> PgRteInfo {
        let r = rte_fields(rte);
        let ctename = cstr_u64(r.ctename as usize as u64);
        PgRteInfo {
            kind: r.kind,
            jtype: r.jtype,
            flags: r.flags,
            relid: r.relid,
            ctelevelsup: r.ctelevelsup,
            subquery: from_ptr(r.subquery),
            aux: from_ptr(r.aux),
            ctename,
        }
    }

    fn join_info(&self, n: PgPtr) -> PgJoinInfo {
        let j = join_fields(n);
        PgJoinInfo {
            kind: j.kind,
            jtype: j.jtype,
            rti: j.rti,
            a: from_ptr(j.a),
            b: from_ptr(j.b),
            quals: from_ptr(j.quals),
        }
    }

    fn cte_info(&self, cte: PgPtr) -> PgCteInfo {
        let c = cte_fields(cte);
        let name = cstr_u64(c.name as usize as u64);
        PgCteInfo {
            mat: c.mat,
            recursive: c.recursive,
            refcount: c.refcount,
            ctequery: from_ptr(c.ctequery),
            name,
        }
    }

    fn var_info(&self, var: PgPtr) -> PgVarInfo {
        let v = var_fields(var);
        PgVarInfo {
            varno: v.varno,
            levelsup: v.levelsup,
            vartype: v.vartype,
            varcollid: v.varcollid,
            varattno: v.varattno,
        }
    }

    fn sgc_ref(&self, sgc: PgPtr) -> u32 {
        fd_get(sgc.0, FD_SGC_REF) as u32
    }

    fn wc_partition(&self, wc: PgPtr) -> PgPtr {
        PgPtr(fd_get(wc.0, FD_WC_PART))
    }

    fn equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        pg_equal(a, b)
    }

    fn contain_volatile(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        pg_contain_volatile(n)
    }

    fn list_append(&mut self, list: PgPtr, elem: PgPtr) -> Result<PgPtr, SiftError> {
        pg_list_append(list, elem)
    }

    fn list_append_unique_ptr(&mut self, list: PgPtr, elem: PgPtr) -> Result<PgPtr, SiftError> {
        pg_list_append_unique_ptr(list, elem)
    }

    fn bms_add(&mut self, bms: PgPtr, x: i32) -> Result<PgPtr, SiftError> {
        pg_bms_add(bms, x)
    }

    fn collect_sublink_queries(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        collect_sublink_queries(q)
    }
}
