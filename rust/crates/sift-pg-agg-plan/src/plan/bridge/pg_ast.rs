use crate::guard;
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::{
    FD_CTE_MAT, FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REC, FD_CTE_REFCOUNT, FD_Q_HAS_GROUP_RTE,
    FD_SET_COMBINE_ALL, FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG, FD_SGC_REF,
    FD_SL_SUBSELECT, FD_WC_PART, NK_FROM, NK_JOIN, NK_QUERY, NK_RTR, NK_SETOP, NK_SUBLINK,
    PG_CMD_SELECT, PG_CTE_MAT_ALWAYS, PG_CTE_MAT_NEVER, PG_JOIN_ANTI, PG_JOIN_FULL, PG_JOIN_INNER,
    PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_JOIN_SEMI, PG_RELKIND_FOREIGN, PG_RELKIND_PARTITIONED,
    PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_GROUP, PG_RTE_JOIN, PG_RTE_RELATION, PG_RTE_SUBQUERY,
    PG_RTE_VALUES, PG_SET_COMBINE_UNION, QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_RT_SUBQUERIES,
    fd_get, node_tags,
};
use crate::plan::cte::tree::{WalkCtrl, walk_query};
use crate::plan::host::client::read;
use crate::plan::host::{client, pg};
use core::ffi::{CStr, c_char, c_void};
use sift_abi::{PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::pg_ast::{
    PgAstRead, PgCteInfo, PgJoinInfo, PgPtr, PgQueryInfo, PgRteInfo, PgVarInfo,
};
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPgQueryPtrs {
    pub rtable: *mut PgList,
    pub jointree: *mut sift_abi::PgNode,
    pub setops: *mut sift_abi::PgNode,
    pub tlist: *mut PgList,
    pub ctes: *mut sift_abi::PgNode,
    pub gclause: *mut sift_abi::PgNode,
    pub wclause: *mut sift_abi::PgNode,
    pub having: *mut sift_abi::PgNode,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPgRteInfo {
    pub kind: u8,
    pub jtype: u8,
    pub flags: u32,
    pub relid: u32,
    pub ctelevelsup: u32,
    pub subquery: *mut sift_abi::PgNode,
    pub aux: *mut sift_abi::PgNode,
    pub ctename: *const c_char,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPgJoinInfo {
    pub kind: u8,
    pub jtype: u8,
    pub rti: i32,
    pub a: *mut sift_abi::PgNode,
    pub b: *mut sift_abi::PgNode,
    pub quals: *mut PgList,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPgCteInfo {
    pub mat: u8,
    pub recursive: bool,
    pub refcount: i32,
    pub ctequery: *mut sift_abi::PgNode,
    pub name: *const c_char,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPgVarInfo {
    pub varno: u32,
    pub levelsup: u32,
    pub vartype: u32,
    pub varcollid: u32,
    pub varattno: i16,
}
#[inline]
pub fn to_ptr(p: PgPtr) -> *mut sift_abi::PgNode {
    p.raw.cast()
}
#[inline]
pub fn from_ptr(p: *const sift_abi::PgNode) -> PgPtr {
    PgPtr {
        raw: p.cast_mut().cast(),
    }
}
#[inline]
pub unsafe fn req_mut<'a, T>(ptr: *mut T, name: &str) -> Result<&'a mut T, SiftError> {
    unsafe { ptr.as_mut() }.ok_or_else(|| SiftError::invalid(format!("null {name}")))
}
pub unsafe fn cstr_to_string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    let cstr = unsafe { CStr::from_ptr(p) };
    match cstr.to_str() {
        Ok(s) => s.to_owned(),
        Err(_) => cstr.to_string_lossy().into_owned(),
    }
}
pub fn check_stack_and_int() -> Result<(), SiftError> {
    crate::plan::host::pg::ast_check_stack()?;
    Ok(())
}
#[inline]
pub fn list_len(list: PgPtr) -> usize {
    client::list_length(list.raw.cast()) as usize
}
#[inline]
pub fn list_nth(list: PgPtr, idx: usize) -> PgPtr {
    from_ptr(
        unsafe { sift_pg_sys::pg_list_nth_ptr(list.raw.cast(), idx) }.expect("valid list index"),
    )
}
pub fn list_nth_int(list: PgPtr, idx: usize) -> i32 {
    client::list_int(list.raw.cast(), idx as i64) as i32
}
pub fn list_nth_oid(list: PgPtr, idx: usize) -> u32 {
    client::list_oid(list.raw.cast(), idx as i64) as u32
}
#[inline]
pub fn node_kind(node: PgPtr) -> u8 {
    let k = client::node_tags(node.raw.cast(), false).1;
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
#[inline]
pub fn query_flags(q: PgPtr) -> u32 {
    if q.is_null() {
        return 0;
    }
    let p = q.raw.cast::<c_void>();
    let b = |set: bool, bit: u32| u32::from(set) << bit;
    u32::from(read::query_command_type(p) == PG_CMD_SELECT)
        | b(read::query_has_aggs(p) != 0, 1)
        | b(read::query_has_window_funcs(p) != 0, 2)
        | b(read::query_has_target_srfs(p) != 0, 3)
        | b(read::query_has_sub_links(p) != 0, 4)
        | b(read::query_has_distinct_on(p) != 0, 5)
        | b(read::query_has_modifying_cte(p) != 0, 6)
        | b(read::query_has_row_security(p) != 0, 7)
        | b(fd_get(p, FD_Q_HAS_GROUP_RTE) != 0, 8)
        | b(!read::query_grouping_sets(p).is_null(), 9)
        | b(!read::query_group_clause(p).is_null(), 10)
        | b(!read::query_distinct_clause(p).is_null(), 11)
        | b(!read::query_sort_clause(p).is_null(), 12)
        | b(!read::query_limit_count(p).is_null(), 13)
        | b(!read::query_row_marks(p).is_null(), 14)
        | b(!read::query_having_qual(p).is_null(), 15)
        | b(!read::query_set_operations(p).is_null(), 16)
        | b(!read::query_cte_list(p).is_null(), 17)
        | b(!read::query_rteperminfos(p).is_null(), 18)
        | b(!read::query_limit_offset(p).is_null(), 19)
}
#[inline]
pub fn query_ptrs(q: PgPtr) -> SiftPgQueryPtrs {
    if q.is_null() {
        return SiftPgQueryPtrs::default();
    }
    let p = q.raw.cast::<c_void>();
    SiftPgQueryPtrs {
        rtable: read::query_rtable(p),
        jointree: read::query_jointree(p).cast(),
        setops: read::query_set_operations(p).cast(),
        tlist: read::query_target_list(p),
        ctes: read::query_cte_list(p).cast(),
        gclause: read::query_group_clause(p).cast(),
        wclause: read::query_window_clause(p).cast(),
        having: read::query_having_qual(p).cast(),
    }
}
#[inline]
pub fn join_fields(node: PgPtr) -> SiftPgJoinInfo {
    let mut out = SiftPgJoinInfo::default();
    if node.is_null() {
        return out;
    }
    let k = node_kind(node);
    out.kind = k;
    let p = node.raw.cast::<c_void>();
    match k {
        NK_RTR => out.rti = read::range_index(p) as i32,
        NK_FROM => {
            out.a = read::from_list(p).cast();
            out.quals = read::from_quals(p).cast::<sift_abi::PgList>();
        }
        NK_JOIN => {
            out.jtype = enc_jtype_u8(read::join_type(p));
            out.rti = read::join_index(p) as i32;
            out.a = read::join_left(p).cast();
            out.b = read::join_right(p).cast();
            out.quals = read::join_quals(p).cast::<PgList>();
        }
        NK_SETOP => {
            out.jtype = u8::from(
                fd_get(p, FD_SET_COMBINE_OP) == PG_SET_COMBINE_UNION
                    && fd_get(p, FD_SET_COMBINE_ALL) != 0,
            );
            out.a = fd_ptr(p, FD_SET_COMBINE_LARG);
            out.b = fd_ptr(p, FD_SET_COMBINE_RARG);
        }
        _ => {}
    }
    out
}
#[inline]
pub fn rte_fields(rte: PgPtr) -> SiftPgRteInfo {
    if rte.is_null() {
        return SiftPgRteInfo::default();
    }
    let p = rte.raw.cast::<c_void>();
    let rk = read::rte_kind(p);
    let rkind = if rk == PG_RTE_RELATION {
        read::rte_relkind(p)
    } else {
        0
    };
    let flags = u32::from(read::rte_lateral(p) != 0)
        | (u32::from(read::rte_self_reference(p) != 0) << 1)
        | (u32::from(!read::rte_security_quals(p).is_null()) << 2)
        | (u32::from(rk == PG_RTE_RELATION && !read::rte_tablesample(p).is_null()) << 3)
        | (u32::from(read::rte_security_barrier(p) != 0) << 4)
        | (u32::from(read::rte_inh(p) != 0) << 5)
        | (u32::from(rkind == PG_RELKIND_PARTITIONED) << 6)
        | (u32::from(rkind == PG_RELKIND_FOREIGN) << 7);
    let aux = if rk == PG_RTE_JOIN {
        read::rte_joinaliasvars(p).cast::<c_void>()
    } else if rk == PG_RTE_FUNCTION {
        read::rte_functions(p).cast::<c_void>()
    } else {
        core::ptr::null_mut()
    };
    SiftPgRteInfo {
        kind: enc_rte_kind_u8(rk),
        jtype: if rk == PG_RTE_JOIN {
            enc_jtype_u8(read::rte_jointype(p))
        } else {
            0
        },
        flags,
        relid: if rk == PG_RTE_RELATION {
            read::rte_relid(p) as u32
        } else {
            0
        },
        ctelevelsup: if rk == PG_RTE_CTE {
            read::rte_ctelevelsup(p) as u32
        } else {
            0
        },
        subquery: if rk == PG_RTE_SUBQUERY {
            read::rte_subquery(p).cast()
        } else {
            core::ptr::null_mut()
        },
        aux: aux.cast(),
        ctename: if rk == PG_RTE_CTE {
            read::rte_ctename(p).cast()
        } else {
            core::ptr::null()
        },
    }
}
#[inline]
pub fn cte_fields(cte: PgPtr) -> SiftPgCteInfo {
    if cte.is_null() {
        return SiftPgCteInfo::default();
    }
    let p = cte.raw.cast::<c_void>();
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
        refcount: fd_get(p, FD_CTE_REFCOUNT) as i32,
        ctequery: fd_ptr(p, FD_CTE_QUERY),
        name: fd_ptr(p, FD_CTE_NAME).cast(),
    }
}
pub fn var_fields(var: PgPtr) -> SiftPgVarInfo {
    if var.is_null() {
        return SiftPgVarInfo::default();
    }
    let p = var.raw.cast::<c_void>();
    SiftPgVarInfo {
        varno: read::var_no(p) as u32,
        levelsup: read::var_levelsup(p) as u32,
        vartype: read::var_type(p) as u32,
        varcollid: read::var_collid(p) as u32,
        varattno: read::var_attno(p) as i16,
    }
}
pub fn pg_equal(a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
    Ok(pg::ast_equal(to_ptr(a), to_ptr(b))? != 0)
}
pub fn pg_list_from(nodes: impl IntoIterator<Item = PgPtr>) -> Result<PgPtr, SiftError> {
    nodes.into_iter().try_fold(PgPtr::default(), pg_list_append)
}
pub fn pg_list_append(list: PgPtr, elem: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::append(to_ptr(list), to_ptr(elem))?))
}
pub fn pg_list_append_unique_ptr(list: PgPtr, elem: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::unique_ptr(to_ptr(list), to_ptr(elem))?))
}
pub fn pg_bms_add(bms: PgPtr, x: i32) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bms_add_member(to_ptr(bms), i64::from(x))?))
}
pub fn pg_contain_volatile(node: PgPtr) -> Result<bool, SiftError> {
    Ok(pg::ast_volatile(to_ptr(node))? != 0)
}
pub fn collect_sublink_queries(q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
    let mut out = Vec::new();
    if read::query_has_sub_links(q.raw) == 0 {
        return Ok(out);
    }
    walk_query(
        q.raw.cast(),
        QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES,
        true,
        &mut |n| {
            let (_, kind, _) = node_tags(n as usize as *mut sift_abi::PgNode);
            if kind == NK_QUERY {
                return Ok(WalkCtrl::Skip);
            }
            if kind == NK_SUBLINK {
                let sub = fd_ptr(n as usize as *mut sift_abi::PgNode, FD_SL_SUBSELECT)
                    .cast::<sift_abi::PgNode>();
                if !sub.is_null() && node_tags(sub.cast()).1 == NK_QUERY {
                    out.push(PgPtr::new(sub));
                }
            }
            Ok(WalkCtrl::Recurse)
        },
    )?;
    Ok(out)
}
pub fn bms_member(bms: PgPtr, x: i32) -> bool {
    x >= 0 && client::bitmap(bms.raw.cast()).member(x)
}
pub fn bms_members(bms: PgPtr) -> Vec<u32> {
    let set = client::bitmap(bms.raw.cast());
    let mut members = Vec::new();
    let mut x = set.next(-1);
    while x >= 0 {
        members.push(x as u32);
        x = set.next(x);
    }
    members
}
pub unsafe fn guard_bool<F>(out_b: &mut bool, err: &mut SiftErrBuf, f: F) -> SiftStatus
where
    F: FnOnce(&mut PgCteHost) -> Result<bool, SiftError>,
{
    unsafe {
        {
            let _f = || {
                let slot = req_mut(out_b, "out_b")?;
                let mut host = PgCteHost;
                *slot = f(&mut host)?;
                Ok(())
            };
            guard::run_ffi(err, _f)
        }
    }
}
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
        bms_member(bms, x)
    }
    fn bms_empty(&self, bms: PgPtr) -> bool {
        bms.is_null()
    }
    fn bms_members(&self, bms: PgPtr) -> Vec<u32> {
        bms_members(bms)
    }
    fn query_info(&self, q: PgPtr) -> PgQueryInfo {
        let p = query_ptrs(q);
        PgQueryInfo {
            flags: query_flags(q),
            rtable: from_ptr(p.rtable.cast()),
            jointree: from_ptr(p.jointree),
            setops: from_ptr(p.setops),
            tlist: from_ptr(p.tlist.cast()),
            ctes: from_ptr(p.ctes),
            gclause: from_ptr(p.gclause),
            wclause: from_ptr(p.wclause),
            having: from_ptr(p.having),
        }
    }
    fn rte_info(&self, rte: PgPtr) -> PgRteInfo {
        let r = rte_fields(rte);
        let ctename = if r.ctename.is_null() {
            Default::default()
        } else {
            crate::plan::cte::leaf::small_cstr_u64(
                (r.ctename.cast_mut().cast::<c_void>()) as usize as u64,
            )
        };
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
            quals: from_ptr(j.quals.cast()),
        }
    }
    fn cte_info(&self, cte: PgPtr) -> PgCteInfo {
        let c = cte_fields(cte);
        let name = crate::plan::cte::leaf::small_cstr_u64(
            (c.name.cast_mut().cast::<c_void>()) as usize as u64,
        );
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
        client::fd_get(sgc.raw.cast(), FD_SGC_REF) as u32
    }
    fn wc_partition(&self, wc: PgPtr) -> PgPtr {
        sift_plan_ir::pg_ast::PgPtr {
            raw: client::field_pointer(wc.raw, FD_WC_PART),
        }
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
