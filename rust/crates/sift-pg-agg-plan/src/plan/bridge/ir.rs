//! `PgAstRead` implementation for `PlIrHost` backed by `sift_pl_*` primitives.

#![cfg(feature = "host-pg")]

use core::ffi::{CStr, c_char};

use sift_host::SiftError;
use sift_plan_ir::pg_ast::{
    PG_NODE_AGGREF, PG_NODE_COALESCE, PG_NODE_CONST, PG_NODE_FROM_EXPR, PG_NODE_FUNC_EXPR,
    PG_NODE_JOIN_EXPR, PG_NODE_LIST, PG_NODE_NULL_TEST, PG_NODE_OPER_EXPR, PG_NODE_QUERY,
    PG_NODE_RANGE_TBL_REF, PG_NODE_RELABEL, PG_NODE_SAOP, PG_NODE_SETOP, PG_NODE_SUBLINK,
    PG_NODE_TARGET_ENTRY, PG_NODE_VAR, PG_Q_HAS_AGGS, PG_Q_HAS_CTES, PG_Q_HAS_DISTINCT,
    PG_Q_HAS_DISTINCT_ON, PG_Q_HAS_GROUP_CLAUSE, PG_Q_HAS_GSETS, PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT,
    PG_Q_HAS_MOD_CTE, PG_Q_HAS_OFFSET, PG_Q_HAS_PERMINFOS, PG_Q_HAS_ROW_SEC, PG_Q_HAS_ROWMARKS,
    PG_Q_HAS_SETOPS, PG_Q_HAS_SORT, PG_Q_HAS_SRFS, PG_Q_HAS_SUBLINKS, PG_Q_HAS_WINDOW, PG_Q_SELECT,
    PG_RTE_CTE, PG_RTE_FOREIGN_TABLE, PG_RTE_FUNCTION, PG_RTE_GROUP, PG_RTE_JOIN, PG_RTE_LATERAL,
    PG_RTE_OTHER, PG_RTE_RELATION, PG_RTE_SEC_BARRIER, PG_RTE_SEC_QUALS, PG_RTE_SELF_REF,
    PG_RTE_SUBQUERY, PG_RTE_TABLESAMPLE, PG_RTE_VALUES, PgAstRead, PgCteInfo, PgJoinInfo, PgPtr,
    PgQueryInfo, PgRteInfo, PgVarInfo,
};

use crate::plan::abi::rewrite::{
    REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_COALESCE as TAG_COALESCE,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_FROM_EXPR as TAG_FROM_EXPR,
    REWRITE_TAG_JOIN_EXPR as TAG_JOIN_EXPR, REWRITE_TAG_LIST as TAG_LIST,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_RELABEL as TAG_RELABEL, REWRITE_TAG_RTR as TAG_RTR,
    REWRITE_TAG_SAOP as TAG_SAOP, REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_VAR as TAG_VAR,
    TAG_FUNC_EXPR, TAG_NULL_TEST, TAG_OPER_EXPR, TAG_SETOP, TAG_TARGET_ENTRY,
};
use crate::plan::bridge::pg::bms_add_member;
use crate::plan::bridge::pg::bms_is_empty;
use crate::plan::bridge::pg::bms_is_member;
use crate::plan::bridge::pg::bms_next_member;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_nth_int;
use crate::plan::bridge::pg::list_nth_oid;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::throwing::pg_try;

#[inline]
pub fn pg_ptr(u: u64) -> PgPtr {
    PgPtr(u)
}

#[inline]
pub fn ptr_u(p: PgPtr) -> u64 {
    p.0
}

pub fn cstr_str(p: u64) -> String {
    if p == 0 {
        return String::new();
    }
    // SAFETY: valid C string pointer from PG AST.
    unsafe { CStr::from_ptr(u2p::<c_char>(p)) }
        .to_string_lossy()
        .into_owned()
}

/// Rust-native `PgAstRead` + `FlatRewriteHost` + `UnionCollapseHost` backed by
/// `sift_pl_*` flat C leaf primitives.
#[derive(Debug)]
pub struct PlIrHost;

impl PlIrHost {
    pub fn list_from_ptrs(&mut self, ptrs: &[PgPtr]) -> Result<PgPtr, SiftError> {
        let mut l = 0u64;
        for &p in ptrs {
            l = lappend(l, ptr_u(p))?;
        }
        Ok(pg_ptr(l))
    }
}

impl PgAstRead for PlIrHost {
    type Error = SiftError;

    fn check_stack_and_int(&mut self) -> Result<(), SiftError> {
        let _ = pg_try(96, &[])?;
        Ok(())
    }

    fn node_kind(&self, n: PgPtr) -> u8 {
        match tag_of(ptr_u(n)) {
            TAG_QUERY => PG_NODE_QUERY,
            TAG_RTR => PG_NODE_RANGE_TBL_REF,
            TAG_FROM_EXPR => PG_NODE_FROM_EXPR,
            TAG_JOIN_EXPR => PG_NODE_JOIN_EXPR,
            TAG_SETOP => PG_NODE_SETOP,
            TAG_VAR => PG_NODE_VAR,
            TAG_CONST => PG_NODE_CONST,
            TAG_OPER_EXPR => PG_NODE_OPER_EXPR,
            TAG_FUNC_EXPR => PG_NODE_FUNC_EXPR,
            TAG_NULL_TEST => PG_NODE_NULL_TEST,
            TAG_SAOP => PG_NODE_SAOP,
            TAG_SUBLINK => PG_NODE_SUBLINK,
            TAG_RELABEL => PG_NODE_RELABEL,
            TAG_AGGREF => PG_NODE_AGGREF,
            TAG_COALESCE => PG_NODE_COALESCE,
            TAG_TARGET_ENTRY => PG_NODE_TARGET_ENTRY,
            TAG_LIST => PG_NODE_LIST,
            _ => 0,
        }
    }

    fn list_len(&self, list: PgPtr) -> usize {
        list_len(ptr_u(list)).max(0) as usize
    }

    fn list_nth(&self, list: PgPtr, idx: usize) -> PgPtr {
        pg_ptr(list_nth(ptr_u(list), idx as i32).unwrap_or(0))
    }

    fn list_nth_int(&self, list: PgPtr, idx: usize) -> i32 {
        list_nth_int(ptr_u(list), idx as i32).unwrap_or(0)
    }

    fn list_nth_oid(&self, list: PgPtr, idx: usize) -> u32 {
        list_nth_oid(ptr_u(list), idx as i32).unwrap_or(0)
    }

    fn bms_member(&self, bms: PgPtr, x: i32) -> bool {
        bms_is_member(x, ptr_u(bms)).unwrap_or(false)
    }

    fn bms_empty(&self, bms: PgPtr) -> bool {
        bms_is_empty(ptr_u(bms))
    }

    fn bms_members(&self, bms: PgPtr) -> Vec<u32> {
        let u = ptr_u(bms);
        let mut out = Vec::new();
        let mut prev = -1i32;
        while let Ok(x) = bms_next_member(u, prev) {
            if x < 0 {
                break;
            }
            out.push(x as u32);
            prev = x;
        }
        out
    }

    fn query_info(&self, q: PgPtr) -> PgQueryInfo {
        let u = ptr_u(q);
        if u == 0 {
            return PgQueryInfo::default();
        }
        let q0 = node_get(1, u, 0);
        let q1 = node_get(1, u, 1);
        let q3 = node_get(1, u, 3);
        let f = q0[0];
        let mut flags = 0u32;
        let bit = |b: u32| ((f >> b) & 1) != 0;
        if bit(0) {
            flags |= PG_Q_SELECT;
        }
        if bit(1) {
            flags |= PG_Q_HAS_AGGS;
        }
        if bit(3) {
            flags |= PG_Q_HAS_WINDOW;
        }
        if bit(4) {
            flags |= PG_Q_HAS_SRFS;
        }
        if bit(2) {
            flags |= PG_Q_HAS_SUBLINKS;
        }
        if bit(5) {
            flags |= PG_Q_HAS_DISTINCT_ON;
        }
        if bit(6) {
            flags |= PG_Q_HAS_MOD_CTE;
        }
        if bit(7) {
            flags |= PG_Q_HAS_ROW_SEC;
        }
        if bit(10) {
            flags |= PG_Q_HAS_GSETS;
        }
        if bit(9) {
            flags |= PG_Q_HAS_GROUP_CLAUSE;
        }
        if bit(12) {
            flags |= PG_Q_HAS_DISTINCT;
        }
        if bit(13) {
            flags |= PG_Q_HAS_SORT;
        }
        if bit(14) {
            flags |= PG_Q_HAS_LIMIT;
        }
        if bit(17) {
            flags |= PG_Q_HAS_ROWMARKS;
        }
        if bit(11) {
            flags |= PG_Q_HAS_HAVING;
        }
        if bit(8) {
            flags |= PG_Q_HAS_SETOPS;
        }
        if bit(16) {
            flags |= PG_Q_HAS_CTES;
        }
        if bit(22) {
            flags |= PG_Q_HAS_PERMINFOS;
        }
        if bit(15) {
            flags |= PG_Q_HAS_OFFSET;
        }
        PgQueryInfo {
            flags,
            rtable: pg_ptr(q0[1]),
            jointree: pg_ptr(q0[2]),
            setops: pg_ptr(q1[3]),
            tlist: pg_ptr(q0[3]),
            ctes: pg_ptr(q3[0]),
            gclause: pg_ptr(q1[0]),
            wclause: pg_ptr(q3[1]),
            having: pg_ptr(q1[2]),
        }
    }

    fn rte_info(&self, r: PgPtr) -> PgRteInfo {
        let u = ptr_u(r);
        if u == 0 {
            return PgRteInfo::default();
        }
        let r0 = node_get(2, u, 0);
        let r1 = node_get(2, u, 1);
        let r2 = node_get(2, u, 2);
        let rk = (r0[0] & 0xFF) as u8;
        let kind = match rk {
            1 => PG_RTE_RELATION,
            2 => PG_RTE_SUBQUERY,
            3 => PG_RTE_JOIN,
            4 => PG_RTE_FUNCTION,
            5 => PG_RTE_VALUES,
            6 => PG_RTE_CTE,
            7 => PG_RTE_GROUP,
            _ => PG_RTE_OTHER,
        };
        let bit = |b: u32| ((r0[0] >> b) & 1) != 0;
        let relkind = ((r0[0] >> 8) & 0xFF) as u8;
        let mut flags = 0u32;
        if bit(17) {
            flags |= PG_RTE_LATERAL;
        }
        if bit(19) {
            flags |= PG_RTE_SELF_REF;
        }
        if bit(21) {
            flags |= PG_RTE_SEC_QUALS;
        }
        if bit(20) {
            flags |= PG_RTE_TABLESAMPLE;
        }
        if bit(18) {
            flags |= PG_RTE_SEC_BARRIER;
        }
        if relkind == b'f' {
            flags |= PG_RTE_FOREIGN_TABLE;
        }
        PgRteInfo {
            kind,
            jtype: r2[3] as u8,
            flags,
            relid: r0[1] as u32,
            ctelevelsup: r0[2] as u32,
            subquery: pg_ptr(r1[0]),
            aux: pg_ptr(if rk == 3 {
                r2[0]
            } else if rk == 4 {
                r2[1]
            } else {
                r1[3]
            }),
            ctename: cstr_str(r1[1]),
        }
    }

    fn join_info(&self, n: PgPtr) -> PgJoinInfo {
        let u = ptr_u(n);
        let t = tag_of(u);
        if t == TAG_RTR {
            PgJoinInfo {
                kind: PG_NODE_RANGE_TBL_REF,
                jtype: 0,
                rti: node_get(25, u, 0)[0] as i32,
                a: PgPtr::default(),
                b: PgPtr::default(),
                quals: PgPtr::default(),
            }
        } else if t == TAG_FROM_EXPR {
            let f = node_get(24, u, 0);
            PgJoinInfo {
                kind: PG_NODE_FROM_EXPR,
                jtype: 0,
                rti: 0,
                a: pg_ptr(f[0]),
                b: PgPtr::default(),
                quals: pg_ptr(f[1]),
            }
        } else if t == TAG_JOIN_EXPR {
            let j = node_get(23, u, 0);
            PgJoinInfo {
                kind: PG_NODE_JOIN_EXPR,
                jtype: (j[0] & 0xFFFF_FFFF) as u8,
                rti: (j[0] >> 32) as i32,
                a: pg_ptr(j[1]),
                b: pg_ptr(j[2]),
                quals: pg_ptr(j[3]),
            }
        } else if t == TAG_SETOP {
            let s = node_get(26, u, 0);
            PgJoinInfo {
                kind: PG_NODE_SETOP,
                jtype: ((s[0] >> 8) & 1) as u8,
                rti: (s[0] & 0xFF) as i32,
                a: pg_ptr(s[1]),
                b: pg_ptr(s[2]),
                quals: PgPtr::default(),
            }
        } else {
            PgJoinInfo::default()
        }
    }

    fn cte_info(&self, c: PgPtr) -> PgCteInfo {
        let u = ptr_u(c);
        if u == 0 {
            return PgCteInfo::default();
        }
        let ct = node_get(30, u, 0);
        PgCteInfo {
            mat: (ct[2] & 0xFF) as u8,
            recursive: ((ct[2] >> 8) & 1) != 0,
            refcount: ct[3] as i64 as i32,
            ctequery: pg_ptr(ct[1]),
            name: cstr_str(ct[0]),
        }
    }

    fn var_info(&self, v: PgPtr) -> PgVarInfo {
        let u = ptr_u(v);
        if u == 0 {
            return PgVarInfo::default();
        }
        let v0 = node_get(11, u, 0);
        PgVarInfo {
            varno: v0[0] as u32,
            varattno: v0[1] as i64 as i16,
            levelsup: v0[2] as u32,
            vartype: (v0[2] >> 32) as u32,
            varcollid: v0[3] as u32,
        }
    }

    fn sgc_ref(&self, sgc: PgPtr) -> u32 {
        let u = ptr_u(sgc);
        if u == 0 {
            0
        } else {
            node_get(29, u, 0)[0] as u32
        }
    }

    fn wc_partition(&self, wc: PgPtr) -> PgPtr {
        let u = ptr_u(wc);
        pg_ptr(if u == 0 { 0 } else { node_get(40, u, 0)[1] })
    }

    fn equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        pg_equal(ptr_u(a), ptr_u(b))
    }

    fn contain_volatile(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(pg_try(55, &[ptr_u(n), 0, 0])?[0] != 0)
    }

    fn list_append(&mut self, list: PgPtr, elem: PgPtr) -> Result<PgPtr, SiftError> {
        Ok(pg_ptr(lappend(ptr_u(list), ptr_u(elem))?))
    }

    fn list_append_unique_ptr(&mut self, list: PgPtr, elem: PgPtr) -> Result<PgPtr, SiftError> {
        let lu = ptr_u(list);
        let eu = ptr_u(elem);
        if list_to_vec(lu)?.contains(&eu) {
            return Ok(list);
        }
        Ok(pg_ptr(lappend(lu, eu)?))
    }

    fn bms_add(&mut self, bms: PgPtr, x: i32) -> Result<PgPtr, SiftError> {
        Ok(pg_ptr(bms_add_member(ptr_u(bms), x)?))
    }

    fn collect_sublink_queries(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let l = crate::plan::bridge::ast_helpers::collect_sublinks_impl(ptr_u(q), 0)?;
        let mut out = Vec::new();
        for sl in list_to_vec(l)? {
            let sq = node_get(19, sl, 0)[2];
            if sq != 0 && tag_of(sq) == TAG_QUERY {
                out.push(pg_ptr(sq));
            }
        }
        Ok(out)
    }
}
