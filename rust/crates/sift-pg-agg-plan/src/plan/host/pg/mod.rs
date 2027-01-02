use crate::pg::{NodeOpt, planner_node};
use crate::plan::host::invoke::raw;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{PgList, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::MCXT_ALLOC_HUGE;
use sift_pg_base::pg::borrow::{PgListRef, PgRefOpt};
use sift_pg_base::pg::{ast, externs, float4, mcxt, pg_try_call, server};
use sift_pg_sys as sys;
type Ptr = *mut PgNode;
type Visitor = unsafe extern "C-unwind" fn(Ptr, Ptr) -> u32;
type Rewriter = unsafe extern "C-unwind" fn(Ptr, Ptr, *mut Ptr) -> u32;
type Walk =
    unsafe extern "C" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, *mut SiftStatus, *mut SiftErrBuf) -> bool;
pub(crate) type Mutate = unsafe extern "C" fn(
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut SiftStatus,
    *mut SiftErrBuf,
) -> *mut core::ffi::c_void;
type ConstPtr = *const PgNode;

#[inline]
pub(crate) fn try_pg<T>(f: impl FnOnce() -> T) -> Result<T, SiftError> {
    // SAFETY: Caller passes plain-data / PG-allocated closure with no non-trivial Drop across PG longjmp.
    pg_try_call(f)
}

macro_rules! pg_direct {
    ($vis:vis $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr) => {
        $crate::plan::host::pg::pg_direct!(raw $vis $name($($arg: $ty),*) -> $ret => $crate::plan::host::pg::try_pg(|| { $body }));
    };
    (plain $vis:vis $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr) => {
        $crate::plan::host::pg::pg_direct!(raw $vis $name($($arg: $ty),*) -> $ret => Ok({ $body }));
    };
    (raw $vis:vis $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr) => {
        #[inline]
        $vis fn $name($($arg: $ty),*) -> Result<$ret, SiftError> {
            // SAFETY: Caller supplies valid PostgreSQL handles/values for this backend call.
            unsafe { $body }
        }
    };
}

pub(crate) use pg_direct;
macro_rules! pg_nothrow {
    ($vis:vis $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr) => {
        #[inline]
        $vis fn $name($($arg: $ty),*) -> Result<$ret, SiftError> {
            // SAFETY: Caller supplies valid PostgreSQL handles/values; this call does not throw.
            Ok(unsafe { $body })
        }
    };
}
macro_rules! pg_plain {
    ($vis:vis $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr) => {
        #[inline]
        $vis fn $name($($arg: $ty),*) -> $ret {
            // SAFETY: Caller supplies valid PostgreSQL handles/values.
            unsafe { $body }
        }
    };
}
macro_rules! pg_safe_fwd {
    ($vis:vis $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr) => {
        #[inline]
        $vis fn $name($($arg: $ty),*) -> $ret {
            $body
        }
    };
}
pub(crate) use pg_plain;
pg_plain!(pub(crate) pg_plain_node(addr: u64) -> Option<sift_pg_base::pg::borrow::PgRef<'static, sys::pg::Node>> => {
    sift_pg_base::pg::borrow::PgRef::from_raw(core::ptr::with_exposed_provenance(addr as usize))
});
macro_rules! pg_arg {
    (abi Borrowed) => { Ptr };
    (rust Borrowed) => { NodeOpt<'_> };
    ($arg:ident => Borrowed) => { PgRefOpt::as_ptr($arg) };
    ($side:ident $ty:ident) => { $ty };
    ($arg:ident => $ty:ident) => { $arg };
}
macro_rules! pg_call {
    (pub $name:ident, $ffi:ident, ($($arg:ident: $ty:ident),*), $ret:ty) => {
        pg_call!(@emit pub, $name, $ffi, ($($arg: $ty),*), $ret);
    };
    (@emit $vis:vis, $name:ident, $ffi:ident, ($($arg:ident: $ty:ident),*), $ret:ty) => {
        unsafe extern "C" {
            fn $ffi($($arg: pg_arg!(abi $ty),)* result: *mut $ret, err: *mut SiftErrBuf) -> SiftStatus;
        }
        #[inline]
        $vis fn $name($($arg: pg_arg!(rust $ty)),*) -> Result<$ret, SiftError> {
            let mut result = Default::default();
            // SAFETY: the host writes the typed output on success and traps PostgreSQL errors.
            crate::plan::host::invoke::host_call!($ffi($(pg_arg!($arg => $ty),)* &raw mut result))?;
            Ok(result)
        }
    };
    ($name:ident, $ffi:ident, ($($arg:ident: $ty:ident),*), $ret:ty) => {
        pg_call!(@emit pub(crate), $name, $ffi, ($($arg: $ty),*), $ret);
    };
}

unsafe extern "C" {
    fn sift_ap_fuse_union(arm: Ptr);
    fn list_delete_last(list: *mut PgList) -> *mut PgList;
    fn list_concat_unique_ptr(list1: *mut PgList, list2: *const PgList) -> *mut PgList;
    fn list_append_unique_ptr(list: *mut PgList, datum: *mut core::ffi::c_void) -> *mut PgList;
    fn contain_aggs_of_level(node: Ptr, levelsup: c_int) -> bool;
    fn checkExprHasSubLink(node: Ptr) -> bool;
    fn expression_returns_set(clause: Ptr) -> bool;
    fn negate_clause(node: Ptr) -> Ptr;
    fn IncrementVarSublevelsUp(node: Ptr, delta: c_int, min_sublevels_up: c_int);
    fn OffsetVarNodes(node: Ptr, offset: c_int, sublevels_up: c_int);
    fn fix_opfuncids(node: Ptr);
}

#[inline]
pub(crate) fn stack_ok() -> bool {
    // SAFETY: reads `InterruptPending` and checks stack depth without throwing.
    raw!((&raw const sys::pg::InterruptPending).read_volatile() == 0 && !sys::pg::stack_is_too_deep())
}

#[inline]
fn resolve_mcxt<'pg>(context: NodeOpt<'pg>) -> sift_pg_base::pg::McxtRef<'pg> {
    use sift_pg_base::pg::McxtOps;
    let raw = match context {
        Some(c) => c.as_ptr().cast(),
        // SAFETY: `CurrentMemoryContext` is always initialized on a PG backend thread.
        None => raw!(externs::CurrentMemoryContext),
    };
    // SAFETY: `raw` is a live PostgreSQL memory context.
    raw!(sift_pg_base::pg::McxtRef::from_raw(raw))
}

pg_direct!(pub append(list: Ptr, item: Ptr) -> Ptr => server::lappend(list.cast(), item.cast()).cast());
pg_direct!(pub(crate) append_int(list: Ptr, index: i64) -> Ptr => server::lappend_int(list.cast(), index as c_int).cast());
pg_direct!(pub(crate) append_oid(list: Ptr, oid: u64) -> Ptr => server::lappend_oid(list.cast(), oid as u32).cast());
pg_direct!(pub(crate) prepend(list: Ptr, item: Ptr) -> Ptr => sift_pg_agg_exec::abi::pg_sys::lcons(item.cast(), list.cast()).cast());
pg_direct!(pub list1(a: Ptr) -> Ptr => server::lappend(ptr::null_mut(), a.cast()).cast());
pg_direct!(pub list2(a: Ptr, b: Ptr) -> Ptr => server::lappend(server::lappend(ptr::null_mut(), a.cast()), b.cast()).cast());
pg_direct!(pub(crate) list3(a: Ptr, b: Ptr, c: Ptr) -> Ptr => {
    let l = server::lappend(server::lappend(ptr::null_mut(), a.cast()), b.cast());
    server::lappend(l, c.cast()).cast()
});
pg_direct!(pub(crate) list4(a: Ptr, b: Ptr, c: Ptr, d: Ptr) -> Ptr => {
    let l = server::lappend(server::lappend(ptr::null_mut(), a.cast()), b.cast());
    server::lappend(server::lappend(l, c.cast()), d.cast()).cast()
});
pg_direct!(pub(crate) list5(a: Ptr, b: Ptr, c: Ptr, d: Ptr, e: Ptr) -> Ptr => {
    let l = server::lappend(server::lappend(ptr::null_mut(), a.cast()), b.cast());
    let l = server::lappend(server::lappend(l, c.cast()), d.cast());
    server::lappend(l, e.cast()).cast()
});
pg_direct!(pub(crate) int_list(index: i64) -> Ptr => server::lappend_int(ptr::null_mut(), index as c_int).cast());
pg_direct!(pub(crate) oid_list(oid: u64) -> Ptr => server::lappend_oid(ptr::null_mut(), oid as u32).cast());
pg_direct!(pub(crate) copy_list(list: Ptr) -> Ptr => if list.is_null() { ptr::null_mut() } else { server::list_copy(list.cast()).cast() });
pg_direct!(pub(crate) copy_head(list: Ptr, index: i64) -> Ptr => if list.is_null() || index <= 0 { ptr::null_mut() } else { server::list_copy_head(list.cast(), index as c_int).cast() });
pg_direct!(pub(crate) copy_tail(list: Ptr, index: i64) -> Ptr => if list.is_null() { ptr::null_mut() } else { sift_pg_sys::pg::list_copy_tail(list.cast(), index as c_int).cast() });
pg_direct!(pub(crate) concat(list: Ptr, other: Ptr) -> Ptr => server::list_concat(list.cast(), other.cast()).cast());
pg_direct!(pub(crate) concat_copy(list: Ptr, other: Ptr) -> Ptr => server::list_concat_copy(list.cast(), other.cast()).cast());
pg_direct!(pub(crate) concat_unique(list: Ptr, other: Ptr) -> Ptr => list_concat_unique_ptr(list.cast(), other.cast()).cast());
pg_direct!(pub(crate) unique_ptr(list: Ptr, item: Ptr) -> Ptr => list_append_unique_ptr(list.cast(), item.cast()).cast());
pg_direct!(pub(crate) unique_oid(list: Ptr, oid: u64) -> Ptr => externs::list_append_unique_oid(list.cast(), oid as u32).cast());
pg_call!(insert, sift_ap_insert, (list: Ptr, index: i64, item: Ptr), Ptr);
pg_nothrow!(pub(crate) delete_ptr(list: Ptr, item: Ptr) -> Ptr => sift_pg_sys::pg::list_delete_ptr(list.cast(), item.cast()).cast());
pg_nothrow!(pub(crate) delete_last(list: Ptr) -> Ptr => list_delete_last(list.cast()).cast());
pg_call!(difference, sift_ap_difference, (list: Ptr, other: Ptr), Ptr);
pg_nothrow!(pub(crate) truncate(list: Ptr, index: i64) -> Ptr => sift_pg_sys::pg::list_truncate(list.cast(), index as c_int).cast());
pg_nothrow!(pub(crate) free_list(list: Ptr) -> Ptr => { if !list.is_null() { externs::list_free(list.cast()); } list });
pg_nothrow!(pub(crate) free_deep(list: Ptr) -> Ptr => { if !list.is_null() { externs::list_free_deep(list.cast()); } list });
pg_direct!(pub(crate) list_member(list: Ptr, item: Ptr) -> u64 => if list.is_null() { 0 } else { u64::from(server::list_member(list.cast(), item.cast())) });
pg_call!(sort_paths, sift_ap_sort_paths, (list: Ptr), Ptr);
pg_call!(append_unique, sift_ap_append_unique, (list: Ptr, item: Ptr), Ptr);
pg_direct!(pub(crate) bms_singleton(member: i64) -> Ptr => externs::bms_make_singleton(member as c_int).cast());
pg_direct!(pub(crate) bms_add_member(set: Ptr, member: i64) -> Ptr => server::bms_add_member(set.cast(), member as c_int).cast());
pg_nothrow!(pub(crate) bms_del_member(set: Ptr, member: i64) -> Ptr => sift_pg_agg_exec::shared::externs::bms_del_member(set.cast(), member as c_int).cast());
pg_call!(bms_add_range, sift_ap_bms_add_range, (set: Ptr, member: i64, last: i64), Ptr);
pg_direct!(pub(crate) bms_union(set: Ptr, other: Ptr) -> Ptr => externs::bms_union(set.cast(), other.cast()).cast());
pg_direct!(pub(crate) bms_add_members(set: Ptr, other: Ptr) -> Ptr => externs::bms_add_members(set.cast(), other.cast()).cast());
pg_direct!(pub(crate) bms_intersect(set: Ptr, other: Ptr) -> Ptr => {
    if set.is_null() || other.is_null() || sys::pg_bitmap_words(set.cast()).iter().zip(sys::pg_bitmap_words(other.cast())).all(|(a, b)| (a & b) == 0) { ptr::null_mut() } else { externs::bms_intersect(set.cast(), other.cast()).cast() }
});
pg_direct!(pub(crate) bms_difference(set: Ptr, other: Ptr) -> Ptr => externs::bms_difference(set.cast(), other.cast()).cast());
pg_nothrow!(pub(crate) bms_del_members(set: Ptr, other: Ptr) -> Ptr => externs::bms_del_members(set.cast(), other.cast()).cast());
#[inline]
pub(crate) fn bms_copy(set: Ptr) -> Result<Ptr, SiftError> {
    if set.is_null() {
        return Ok(ptr::null_mut());
    }
    let sz = sys::pg_layout().bitmap_words + raw!(sys::pg_bitmap_nwords(set.cast())) as usize * size_of::<usize>();
    let cp = mcxt::pg_alloc_cur(sz, false)?;
    crate::plan::host::invoke::copy_bytes!(set.cast::<u8>(), cp, sz);
    Ok(cp.cast())
}
pg_nothrow!(pub(crate) bms_free(set: Ptr) -> Ptr => { if !set.is_null() { externs::bms_free(set.cast()); } set });
pg_direct!(pub(crate) make_bitmap(values: Ptr, count: u64) -> Ptr => {
    let mut out = ptr::null_mut();
    for &v in sift_pg_base::guard::opt_slice(values.cast::<u64>(), count as usize) { out = server::bms_add_member(out, v as c_int); }
    out.cast()
});
pg_direct!(pub(crate) make_list(values: Ptr, count: u64) -> Ptr => {
    let mut out = ptr::null_mut();
    for &v in sift_pg_base::guard::opt_slice(values.cast::<u64>(), count as usize) { out = server::lappend(out, (v as usize as Ptr).cast()); }
    out.cast()
});
pg_direct!(pub(crate) make_ints(values: Ptr, count: u64) -> Ptr => {
    let mut out = ptr::null_mut();
    for &v in sift_pg_base::guard::opt_slice(values.cast::<u64>(), count as usize) { out = server::lappend_int(out, v as c_int); }
    out.cast()
});
pg_call!(resize, sift_ap_resize, (value: Ptr, bytes: u64), Ptr);
pg_nothrow!(pub free(value: Ptr) -> Ptr => { externs::pfree(value.cast()); value });
#[inline]
pub(crate) fn duplicate(value: ConstPtr) -> Result<Ptr, SiftError> {
    let bytes = raw!(sift_pg_base::cstr::cstr_bytes_with_nul(value.cast()));
    let cp = mcxt::pg_alloc_cur(bytes.len(), false)?;
    crate::plan::host::invoke::copy_bytes!(bytes.as_ptr(), cp, bytes.len());
    Ok(cp.cast())
}
#[inline]
pub(crate) fn duplicate_n(value: ConstPtr, bytes: u64) -> Result<Ptr, SiftError> {
    let (max, src) = (bytes as usize, value.cast::<u8>());
    // SAFETY: `src` is readable up to the first NUL or `max` bytes and `cp` has `len + 1` writable bytes.
    unsafe {
        let src_s = sift_pg_base::guard::opt_slice(src, max);
        let len = src_s.iter().position(|&b| b == 0).unwrap_or(max);
        let cp = mcxt::pg_alloc_cur(len + 1, false)?;
        let dst = sift_pg_base::guard::opt_slice_mut(cp, len + 1);
        dst[..len].copy_from_slice(&src_s[..len]);
        dst[len] = 0;
        Ok(cp.cast())
    }
}
pg_direct!(pub(crate) aligned(context: Ptr, bytes: u64, align: u64, flags: i64) -> Ptr => server::MemoryContextAllocAligned(resolve_mcxt(sift_pg_base::pg::borrow::PgRef::from_raw(context)).as_ptr(), bytes as usize, align as usize, flags as c_int).cast());
pg_direct!(pub delete_context(context: Ptr) -> Ptr => { externs::MemoryContextDelete(context.cast()); context });
pg_direct!(pub reset_context(context: Ptr) -> Ptr => { externs::MemoryContextReset(context.cast()); context });
pg_call!(create_context, sift_ap_create_context, (context: Ptr, label: ConstPtr), Ptr);
pg_direct!(pub(crate) register_drop(context: Ptr, value: Ptr, dropper: sift_pg_base::callback::HostCallback) -> Ptr => server::sift_rs_own(context.cast(), value.cast(), dropper).cast());
pg_call!(pub own, sift_ap_own, (context: Ptr, value: Ptr, dropper: ConstPtr), Ptr);
pg_nothrow!(pub(crate) drop_owned(owned: Ptr) -> Ptr => { externs::sift_rs_owned_drop(owned.cast()); owned });
pg_direct!(pub(crate) fuse_union(arm: Ptr) -> () => sift_ap_fuse_union(arm));
pg_call!(on_reset, sift_ap_on_reset, (context: Ptr, callback: Ptr, arg: Ptr), Ptr);
pg_direct!(pub(crate) huge_zero(context: NodeOpt<'_>, bytes: u64) -> Ptr => externs::MemoryContextAllocExtended(resolve_mcxt(context).as_ptr(), bytes as usize, MCXT_ALLOC_HUGE | 0x04).cast());
pg_nothrow!(pub allocated(context: Ptr, recurse: u64) -> u64 => externs::MemoryContextMemAllocated(resolve_mcxt(sift_pg_base::pg::borrow::PgRef::from_raw(context)).as_ptr(), recurse != 0) as u64);
pg_direct!(pub small_context(context: Ptr, label: ConstPtr) -> Ptr => sift_pg_sys::pg::AllocSetContextCreateInternal(resolve_mcxt(sift_pg_base::pg::borrow::PgRef::from_raw(context)).as_ptr().cast(), label.cast(), 0, 1024, 8 * 1024).cast());
pub(crate) fn chunk_context(p: Ptr) -> Ptr {
    // SAFETY: p is a live PostgreSQL memory chunk.
    raw!(sift_pg_sys::pg::GetMemoryChunkContext(p.cast()).cast())
}
pub(crate) use stats_pg::{
    att_notnull_validated_raw, btree_strategies_raw, budget_check_raw, collate_is_c, ctype_is_c, index_beginscan_raw,
    index_scan_set_instrument_raw, merge_outer_presorted_raw, numeric_int8_raw, pg_catalog_opname_raw,
    pgstat_count_index_scan_raw, rel_unique_bound_raw, relid_is_sift_table, stat_add_raw, table_beginscan_raw,
};
pg_call!(make_node_special, sift_ap_make_node_special, (kind: u64), Ptr);
fn node_size_tag(kind: u64) -> Option<(usize, sys::pg::NodeTag)> {
    use core::mem::size_of;
    use sys::pg::{self, NodeTag};
    Some(match kind {
        1 => (size_of::<pg::Query>(), NodeTag::T_Query),
        2 => (size_of::<pg::RangeTblEntry>(), NodeTag::T_RangeTblEntry),
        3 => (size_of::<pg::RangeTblRef>(), NodeTag::T_RangeTblRef),
        4 => (size_of::<pg::FromExpr>(), NodeTag::T_FromExpr),
        5 => (size_of::<pg::JoinExpr>(), NodeTag::T_JoinExpr),
        6 => (size_of::<pg::CommonTableExpr>(), NodeTag::T_CommonTableExpr),
        7 => (size_of::<pg::SortGroupClause>(), NodeTag::T_SortGroupClause),
        8 => (size_of::<pg::Param>(), NodeTag::T_Param),
        9 => (size_of::<pg::NullTest>(), NodeTag::T_NullTest),
        10 => (size_of::<pg::BooleanTest>(), NodeTag::T_BooleanTest),
        11 => (size_of::<pg::CaseExpr>(), NodeTag::T_CaseExpr),
        12 => (size_of::<pg::CaseWhen>(), NodeTag::T_CaseWhen),
        13 => (size_of::<pg::CoalesceExpr>(), NodeTag::T_CoalesceExpr),
        14 => (size_of::<pg::BoolExpr>(), NodeTag::T_BoolExpr),
        15 => (size_of::<pg::RowCompareExpr>(), NodeTag::T_RowCompareExpr),
        16 => (size_of::<pg::JsonExpr>(), NodeTag::T_JsonExpr),
        18 => (size_of::<pg::ScalarArrayOpExpr>(), NodeTag::T_ScalarArrayOpExpr),
        19 => (size_of::<pg::SubLink>(), NodeTag::T_SubLink),
        20 => (size_of::<pg::Aggref>(), NodeTag::T_Aggref),
        21 => (size_of::<pg::CustomPath>(), NodeTag::T_CustomPath),
        22 => (size_of::<pg::CustomScan>(), NodeTag::T_CustomScan),
        23 => (size_of::<pg::WindowAggPath>(), NodeTag::T_WindowAggPath),
        24 => (size_of::<pg::SubqueryScanPath>(), NodeTag::T_SubqueryScanPath),
        25 => (size_of::<pg::IndexOptInfo>(), NodeTag::T_IndexOptInfo),
        26 => (size_of::<pg::RelOptInfo>(), NodeTag::T_RelOptInfo),
        27 => (size_of::<pg::AggPath>(), NodeTag::T_AggPath),
        28 => (size_of::<pg::GroupPath>(), NodeTag::T_GroupPath),
        29 => (size_of::<pg::GroupingSetsPath>(), NodeTag::T_GroupingSetsPath),
        30 => (size_of::<pg::ProjectionPath>(), NodeTag::T_ProjectionPath),
        31 => (size_of::<pg::PathTarget>(), NodeTag::T_PathTarget),
        32 => (size_of::<pg::SetOperationStmt>(), NodeTag::T_SetOperationStmt),
        33 => (size_of::<pg::CaseTestExpr>(), NodeTag::T_CaseTestExpr),
        34 => (size_of::<pg::CoerceViaIO>(), NodeTag::T_CoerceViaIO),
        35 => (size_of::<pg::PlannerInfo>(), NodeTag::T_PlannerInfo),
        36 => (size_of::<pg::RelabelType>(), NodeTag::T_RelabelType),
        37 => (size_of::<pg::RestrictInfo>(), NodeTag::T_RestrictInfo),
        38 => (size_of::<pg::GroupingFunc>(), NodeTag::T_GroupingFunc),
        39 => (size_of::<pg::PlannerGlobal>(), NodeTag::T_PlannerGlobal),
        40 => (size_of::<pg::JoinDomain>(), NodeTag::T_JoinDomain),
        _ => return None,
    })
}
pg_direct!(make_or_copy_known(sz: usize, tag: sys::pg::NodeTag, src: Ptr) -> Ptr => {
    let cx = mcxt::mcxt_current();
    if !src.is_null() {
        let dst = server::MemoryContextAlloc(cx, sz);
        sift_pg_base::guard::copy_opt(src.cast::<u8>(), dst, sz);
        dst.cast()
    } else {
        let dst = server::MemoryContextAllocZero(cx, sz);
        (*dst.cast::<sys::pg::Node>()).type_ = tag;
        dst.cast()
    }
});
pg_direct!(copy_object_raw(src: Ptr) -> Ptr => server::copyObjectImpl(src));
pub(crate) fn make_or_copy(kind: u64, src: Ptr) -> Result<Ptr, SiftError> {
    if let Some((sz, tag)) = node_size_tag(kind) {
        return make_or_copy_known(sz, tag, src);
    }
    if src.is_null() && (kind == 17 || kind == 41) {
        return make_node_special(kind);
    }
    if src.is_null() {
        return Ok(ptr::null_mut());
    }
    copy_object_raw(src)
}
pub(crate) fn make_node<'pg, T: sift_pg_base::pg::nodes::PgNodeType>(
    kind: u64,
) -> Result<sift_pg_base::pg::borrow::PgRef<'pg, T>, SiftError> {
    let node = make_or_copy(kind, ptr::null_mut())?;
    crate::plan::fields::required(crate::plan::host::invoke::opt_ref!(node))
}

macro_rules! pg_action {
    (pub $name:ident, $ffi:ident, ($($arg:ident: $ty:ident),*)) => {
        pg_action!(@emit pub, $name, $ffi, ($($arg: $ty),*));
    };
    (@emit $vis:vis, $name:ident, $ffi:ident, ($($arg:ident: $ty:ident),*)) => {
        unsafe extern "C" {
            fn $ffi($($arg: pg_arg!(abi $ty),)* err: *mut SiftErrBuf) -> SiftStatus;
        }
        #[inline]
        $vis fn $name($($arg: pg_arg!(rust $ty)),*) -> Result<(), SiftError> {
            // SAFETY: the host traps errors raised while processing live planner arguments.
            crate::plan::host::invoke::host_call!($ffi($(pg_arg!($arg => $ty)),*))
        }
    };
    ($name:ident, $ffi:ident, ($($arg:ident: $ty:ident),*)) => {
        pg_action!(@emit pub(crate), $name, $ffi, ($($arg: $ty),*));
    };
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct ApExpandedRte {
    pub(crate) names: Ptr,
    pub(crate) columns: Ptr,
}
pg_direct!(pub(crate) ast_equal(n: Ptr, other: Ptr) -> u64 => if n == other { 1 } else if n.is_null() || other.is_null() { 0 } else { u64::from(ast::nodes_equal(n.cast(), other.cast())) });
#[inline]
fn bool_op_is(n: Ptr, op: i32) -> u64 {
    let l = sys::pg_layout();
    u64::from(!n.is_null() && raw!(sys::pg_node_tag(n.cast()) == l.t_boolexpr && sys::pg_bool_op(n.cast()) == op))
}
pg_call!(pub ast_has_vars, sift_ap_ast_has_vars, (n: Ptr), u64);
pg_direct!(pub(crate) ast_vars_at_level(n: Ptr, index: i64) -> u64 => {
    if n.is_null() { 0 } else {
        let (l, tag) = (sys::pg_layout(), sys::pg_node_tag(n.cast()));
        if tag == l.t_const || tag == l.t_param { 0 }
        else if tag == l.t_var { u64::from(sys::pg_var_levelsup(n.cast()) == index as u32) }
        else { u64::from(externs::contain_vars_of_level(n.cast(), index as c_int)) }
    }
});
pub(crate) fn ast_volatile(n: Ptr) -> Result<u64, SiftError> {
    sift_pg_core::sys::crt::host_cb::volatile(n.cast_const())
}
pub(crate) fn ast_mutable(n: NodeOpt<'_>) -> Result<u64, SiftError> {
    sift_pg_core::sys::crt::host_cb::mutable(PgRefOpt::as_ptr(n).cast_const())
}
pg_direct!(pub(crate) ast_subplans(n: Ptr) -> u64 => {
    if n.is_null() { 0 } else {
        let (l, tag) = (sys::pg_layout(), sys::pg_node_tag(n.cast()));
        if tag == l.t_var || tag == l.t_const || tag == l.t_param { 0 } else { u64::from(server::contain_subplans(n)) }
    }
});
pg_call!(ast_agg, sift_ap_ast_agg, (n: Ptr), u64);
pg_direct!(pub(crate) ast_aggs_at_level(n: Ptr, index: i64) -> u64 => {
    if n.is_null() { 0 } else {
        let (l, tag) = (sys::pg_layout(), sys::pg_node_tag(n.cast()));
        if tag == l.t_var || tag == l.t_const || tag == l.t_param { 0 } else { u64::from(contain_aggs_of_level(n, index as c_int)) }
    }
});
pg_call!(ast_window, sift_ap_ast_window, (n: Ptr), u64);
pg_direct!(pub(crate) ast_sublink(n: Ptr) -> u64 => {
    if n.is_null() { 0 } else {
        let (l, tag) = (sys::pg_layout(), sys::pg_node_tag(n.cast()));
        if tag == l.t_var || tag == l.t_const || tag == l.t_param { 0 } else { u64::from(checkExprHasSubLink(n)) }
    }
});
pg_direct!(pub(crate) ast_returns_set(n: Ptr) -> u64 => {
    if n.is_null() { 0 } else {
        let (l, tag) = (sys::pg_layout(), sys::pg_node_tag(n.cast()));
        if tag == l.t_var || tag == l.t_const || tag == l.t_param { 0 } else { u64::from(expression_returns_set(n)) }
    }
});
pg_call!(ast_leaked_vars, sift_ap_ast_leaked_vars, (n: Borrowed), u64);
#[inline]
pub(crate) fn ast_const_list(n: Ptr) -> u64 {
    u64::from(!n.is_null() && super::rewrite::throwing::is_const_list(planner_node(&n.cast())))
}
pg_call!(ast_implied, sift_ap_ast_implied, (n: Ptr, other: Ptr, first: u64), u64);
pg_call!(ast_refuted, sift_ap_ast_refuted, (n: Ptr, other: Ptr, first: u64), u64);
pub(crate) fn ast_leader_only(n: Ptr) -> Result<u64, SiftError> {
    Ok(u64::from(sift_pg_base::pg::tree::ast_leader_only(pg_plain_node(n.addr() as u64))?))
}
pg_direct!(pub(crate) ast_copy(n: Ptr) -> Ptr => if n.is_null() { ptr::null_mut() } else { ast::copy_node(n) });
pg_direct!(pub(crate) ast_negate(n: NodeOpt<'_>) -> NodeOpt<'_> => crate::pg::borrow_node(negate_clause(n.as_ptr())));
pg_direct!(pub(crate) ast_eval_const(n: Ptr, other: Ptr) -> Ptr => externs::eval_const_expressions(other.cast(), n.cast()).cast());
pg_direct!(pub(crate) ast_ands_implicit(n: Ptr) -> Ptr => if n.is_null() { ptr::null_mut() } else { sift_pg_sys::pg::make_ands_implicit(n.cast()).cast() });
pg_direct!(pub(crate) ast_ands_explicit(n: Ptr) -> Ptr => crate::plan::host::exec::hybrid::make_ands_explicit(n.cast()).cast());
pg_direct!(pub(crate) ast_make_and(n: Ptr) -> Ptr => externs::make_andclause(n.cast()).cast());
pg_direct!(pub(crate) ast_make_or(n: Ptr) -> Ptr => externs::make_orclause(n.cast()).cast());
pg_direct!(pub(crate) ast_make_not(n: NodeOpt<'_>) -> NodeOpt<'_> => crate::pg::borrow_node(externs::make_notclause(n.as_ptr().cast())));
pg_direct!(pub(crate) ast_change_vars(n: Ptr, first: u64, second: u64, index: i64) -> () => server::ChangeVarNodes(n, first as c_int, second as c_int, index as c_int));
pg_direct!(pub(crate) ast_increment_levels(n: Ptr, index: i64, level: i64) -> () => IncrementVarSublevelsUp(n, index as c_int, level as c_int));
pg_direct!(pub(crate) ast_offset_vars(n: Ptr, index: i64, level: i64) -> () => OffsetVarNodes(n, index as c_int, level as c_int));
pg_direct!(pub(crate) ast_fix_ops(n: Ptr) -> () => fix_opfuncids(n));
pg_action!(ast_set_op, sift_ap_ast_set_op, (n: Ptr));
#[inline]
pub fn ast_check_stack() -> Result<(), SiftError> {
    if stack_ok() {
        return Ok(());
    }
    sift_pg_base::pg::check_interrupts()?;
    // SAFETY: `check_stack_depth` checks the PG stack limit and may `ereport`.
    crate::plan::host::invoke::caught!(sift_pg_sys::pg::check_stack_depth)
}
pg_call!(ast_varattnos, sift_ap_ast_varattnos, (n: Ptr, first: u64), Ptr);
pg_action!(ast_combine_tables, sift_ap_ast_combine_tables, (query: Ptr, source: Ptr));
pg_call!(ast_map_attnos, sift_ap_ast_map_attnos, (n: Ptr, other: Ptr, first: u64, index: i64, level: i64), Ptr);
pg_call!(ast_expand_rte, sift_ap_ast_expand_rte, (n: Borrowed, index: i64), ApExpandedRte);
pg_call!(ast_and_qual, sift_ap_ast_and_qual, (n: Ptr, other: Ptr), Ptr);
#[inline]
pub(crate) fn ast_not_arg(n: Ptr) -> Ptr {
    if n.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller supplies a `BoolExpr` NOT clause with at least one argument.
    raw!(sys::pg_list_nth_ptr::<PgNode>(sys::pg_bool_args(n.cast()), 0)).unwrap_or(ptr::null_mut())
}
pg_call!(ast_strip_coercions, sift_ap_ast_strip_coercions, (n: Borrowed), Ptr);
#[inline]
pub(crate) fn ast_strip_relabel(n: Ptr) -> Ptr {
    // SAFETY: `n` is null or a live PG `Expr`.
    raw!(ast::strip_relabel(n.cast()).cast())
}
pub(crate) fn ast_func_args(n: NodeOpt<'_>) -> PgListRef<'_, sys::Node> {
    let Some(node) = crate::pg::tagged(n) else { return Default::default() };
    if let Some(call) = node.cast::<sys::pg::FuncExpr>() {
        call.args()
    } else {
        node.cast::<sys::pg::OpExpr>().map(|op| op.args()).unwrap_or_default()
    }
}
pg_call!(ast_varnos, sift_ap_ast_varnos, (n: Ptr, other: Ptr), Ptr);
pg_call!(ast_varnos_at_level, sift_ap_ast_varnos_at_level, (n: Ptr, other: Ptr, index: i64), Ptr);
pg_direct!(pub ast_var_clause(n: Ptr, index: i64) -> Ptr => server::pull_var_clause(n, index as c_int).cast());
pg_call!(ast_vars_of_level, sift_ap_ast_vars_of_level, (n: Ptr, index: i64), Ptr);
pg_call!(ast_nonnullable, sift_ap_ast_nonnullable, (n: Borrowed), Ptr);
pg_call!(ast_jointree_relids, sift_ap_ast_jointree_relids, (n: Ptr, first: u64, second: u64), Ptr);
pg_call!(ast_add_nulling, sift_ap_ast_add_nulling, (n: Ptr, other: Ptr, parent: Ptr), Ptr);
#[inline]
pub(crate) fn ast_tle_by_resno(n: Ptr, index: i64) -> Ptr {
    let want = index as i16;
    // SAFETY: `n` is NIL or a live PG `List` of `TargetEntry`.
    let entries: PgListRef<'_, sys::TargetEntry> = crate::plan::host::invoke::opt_list!(n);
    entries.iter().flatten().find(|e| e.resno() == want).map_or(ptr::null_mut(), |e| e.as_ptr().cast())
}
pg_call!(ast_permissions, sift_ap_ast_permissions, (n: Ptr, other: Ptr), Ptr);
pg_call!(ast_attrmap, sift_ap_ast_attrmap, (index: i64), Ptr);
pg_call!(ast_coerce, sift_ap_ast_coerce, (n: Borrowed, first: u64, second: u64, index: i64, explicit_cast: u64), Ptr);
pg_call!(ast_actual_clauses, sift_ap_ast_actual_clauses, (n: Ptr, first: u64), Ptr);
pg_call!(ast_adjust_appendrel, sift_ap_ast_adjust_appendrel, (n: Ptr, other: Ptr, parent: Ptr, child: Ptr), Ptr);
pg_call!(quote_name, sift_ap_quote_name, (name: Ptr), Ptr);
pg_call!(format_string, sift_ap_format_string, (fmt: Ptr, value: Ptr), Ptr);
pg_action!(report_error, sift_ap_report_error, (code: i32, msg: Ptr));
pg_call!(mutate_expr_buffer, sift_ap_mutate_expr_buffer, (node: Ptr, buffer: Ptr, capacity: usize, apply: bool), u64);
pub(crate) fn walk_expr_children(node: Ptr) -> Result<Ptr, SiftError> {
    let Some(node) = (unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(node.cast::<sys::Node>()) }) else {
        return Ok(ptr::null_mut());
    };
    let items: Vec<_> = sift_pg_base::pg::tree::expression_children(node)?.into_iter().map(Some).collect();
    if items.is_empty() {
        return Ok(ptr::null_mut());
    }
    Ok(mcxt::with_current(|cx| {
        Ok::<_, sift_pg_base::pg::PgError>(
            sift_pg_base::pg::build::PgListBuf::<sift_pg_base::pg::borrow::PgRef<'_, sys::Node>>::list_in(cx, &items)?
                .as_ptr()
                .cast(),
        )
    })?)
}
pg_call!(walk_expr, sift_ap_walk_expr, (node: Ptr, callback: Walk, context: Ptr), u64);
pg_call!(mutate_expr, sift_ap_mutate_expr, (node: Ptr, callback: Mutate, context: Ptr), Ptr);
pg_safe_fwd!(pub(crate) deep_expr_children(node: Ptr, callback: Visitor, context: Ptr, skip: bool, target: u64) -> Result<u64, SiftError> => {
    sift_pg_base::pg::tree::deep_expr_children(
        pg_plain_node(node.addr() as u64),
        callback,
        context.addr() as u64,
        skip,
        target,
    )
});
pub(crate) fn deep_mutate(
    node: Ptr,
    is_query: bool,
    flags: i32,
    callback: Rewriter,
    context: Ptr,
) -> Result<Ptr, SiftError> {
    sift_pg_base::pg::tree::deep_mutate(node, is_query, flags, callback, context)
}
#[inline]
pub(crate) fn walk_lookup_reads(ps: Ptr, reads: Ptr) -> Result<bool, SiftError> {
    crate::plan_path_pg::cte::paths::walk_lookup_reads(ps, reads.cast())
}
pg_call!(raw_walk_expr, sift_ap_raw_walk_expr, (node: Ptr, context: Ptr), u64);
pg_call!(mutate_query_buffer, sift_ap_mutate_query_buffer, (node: Ptr, buffer: Ptr, capacity: usize, apply: bool, flags: i32), u64);
pg_call!(walk_query, sift_ap_walk_query, (node: Ptr, callback: Walk, context: Ptr, flags: i32), u64);
pg_call!(mutate_query, sift_ap_mutate_query, (node: Ptr, callback: Mutate, context: Ptr, flags: i32), Ptr);
pg_safe_fwd!(pub(crate) deep_query(node: Ptr, callback: Visitor, context: Ptr, skip: bool, target: u64, flags: i32) -> Result<u64, SiftError> => {
    sift_pg_base::pg::tree::deep_query(
        pg_plain_node(node.addr() as u64),
        callback,
        context.addr() as u64,
        skip,
        target,
        flags,
    )
});
pg_call!(raw_walk_query, sift_ap_raw_walk_query, (node: Ptr, context: Ptr), u64);
pg_call!(short_mutate, sift_ap_short_mutate, (node: Ptr, callback: Mutate, context: Ptr, root: Ptr, count: Ptr), Ptr);
pub type Mutator = unsafe extern "C" fn(Ptr, Ptr) -> Ptr;
pg_call!(raw_mutate_expr, sift_ap_raw_mutate_expr, (node: Ptr, callback: Mutator, context: Ptr), Ptr);
pg_call!(make_var, sift_ap_make_var, (varno: u64, attno: i64, ty: u64, typmod: i64, coll: u64, level: u64), Ptr);
pg_direct!(pub(crate) make_const(ty: u64, typmod: i64, coll: u64, length: i64, value: u64, is_null: u64, byval: u64) -> Ptr => server::makeConst(ty as u32, typmod as i32, coll as u32, length as c_int, value, is_null != 0, byval != 0).cast());
pg_call!(make_op, sift_ap_make_op, (op: u64, ty: u64, returns_set: u64, left: Ptr, right: Ptr, coll: u64, input_coll: u64, resolve: i64), Ptr);
pg_direct!(pub(crate) make_func(function: u64, ty: u64, args: Ptr, coll: u64, input_coll: u64, form: i64) -> Ptr => server::makeFuncExpr(function as u32, ty as u32, args.cast(), coll as u32, input_coll as u32, form as u32).cast());
pg_call!(bool_const, sift_ap_bool_const, (value: u64, is_null: u64), Ptr);
pg_call!(null_const, sift_ap_null_const, (ty: u64, typmod: i64, coll: u64), Ptr);
pg_direct!(pub(crate) bool_expr(kind: i64, args: Ptr, location: i64) -> Ptr => externs::makeBoolExpr(kind as c_int, args.cast(), location as c_int).cast());
#[inline]
pub(crate) fn target_entry(expr: Ptr, resno: i64, name: Ptr, dup: u64, junk: i64) -> Result<Ptr, SiftError> {
    let resname = if !name.is_null() && dup != 0 { duplicate(name)? } else { name };
    // SAFETY: allocates a PG `TargetEntry` node in `CurrentMemoryContext`.
    crate::plan::host::invoke::caught!(server::makeTargetEntry, expr, resno as i16, resname.cast(), junk != 0)
}
pg_call!(var_from_entry, sift_ap_var_from_entry, (varno: u64, entry: Ptr), Ptr);
pg_direct!(pub(crate) relabel(expr: NodeOpt<'_>, ty: u64, typmod: i64, coll: u64, form: i64) -> Ptr => externs::makeRelabelType(expr.as_ptr().cast(), ty as u32, typmod as i32, coll as u32, form as c_int).cast());
pg_call!(from_expr, sift_ap_from_expr, (from_list: Ptr, quals: Ptr), Ptr);
pg_call!(make_string, sift_ap_make_string, (value: Ptr, duplicate: u64), Ptr);
pg_call!(make_integer, sift_ap_make_integer, (value: i64), Ptr);
pg_call!(make_alias, sift_ap_make_alias, (name: Ptr, duplicate: u64, columns: Ptr), Ptr);
pg_call!(grouping_set, sift_ap_grouping_set, (kind: i64, content: Ptr, location: i64), Ptr);
pg_call!(copy_entry, sift_ap_copy_entry, (entry: Borrowed), Ptr);

mod publish;
pub use publish::*;
mod ext;
mod stats_pg;
mod stats_val_pg;
pub use ext::*;
pub(crate) fn alloc(bytes: u64) -> Result<Ptr, SiftError> {
    mcxt::pg_alloc_cur(bytes as usize, false).map(|p| p.cast())
}
pub(crate) fn alloc_zero(bytes: u64) -> Result<Ptr, SiftError> {
    mcxt::pg_alloc_cur(bytes as usize, true).map(|p| p.cast())
}
pub fn context_alloc(context: Ptr, bytes: u64) -> Result<Ptr, SiftError> {
    mcxt::pg_alloc_in(context.cast(), bytes as usize, false).map(|p| p.cast())
}
pub fn context_zero(context: Ptr, bytes: u64) -> Result<Ptr, SiftError> {
    mcxt::pg_alloc_in(context.cast(), bytes as usize, true).map(|p| p.cast())
}
pub(crate) fn ast_is_and(n: Ptr) -> u64 {
    bool_op_is(n, sys::pg_layout().and_expr)
}
pub(crate) fn ast_is_or(n: Ptr) -> u64 {
    bool_op_is(n, sys::pg_layout().or_expr)
}
pub(crate) fn ast_is_not(n: Ptr) -> u64 {
    bool_op_is(n, sys::pg_layout().not_expr)
}
