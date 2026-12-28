use crate::plan::host::client::{list_length, list_ptr, node_tags};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{PgList, PgNode};
#[inline]
pub fn length(list: *const PgList) -> u64 {
    list_length(list)
}
#[inline]
pub fn nth(list: *const PgList, index: i64) -> *mut sift_abi::PgNode {
    list_ptr(list, index).cast::<c_void>().cast()
}
#[inline]
pub fn strip(node: *const PgNode) -> *mut sift_abi::PgNode {
    node_tags(node.cast(), true).4
}
#[inline]
pub fn tag(node: *const PgNode) -> u64 {
    if node.is_null() {
        0
    } else {
        sift_pg_sys::pg_tag_code(unsafe { sift_pg_sys::pg_node_tag(node.cast()) } as usize)
    }
}
#[inline]
pub fn var_type(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_var_type(node.cast()) }) as u64
}
#[inline]
pub fn var_collation(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_var_collid(node.cast()) }) as u64
}
#[inline]
pub fn const_info(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_const_type(node.cast()) } as u64)
        | ((unsafe { sift_pg_sys::pg_const_isnull(node.cast()) } as u64) << 32)
}
#[inline]
pub fn op_args(node: *const PgNode) -> *mut PgList {
    if node.is_null() {
        return ptr::null_mut();
    }
    ((unsafe { sift_pg_sys::pg_op_args(node.cast()) }).cast::<c_void>()).cast::<PgList>()
}
#[inline]
pub fn op_collation(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_op_inputcollid(node.cast()) }) as u64
}
#[inline]
pub fn func_args(node: *const PgNode) -> *mut sift_abi::PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    (unsafe { sift_pg_sys::pg_func_args(node.cast()) })
        .cast::<c_void>()
        .cast()
}
#[inline]
pub fn func_collation(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_func_inputcollid(node.cast()) }) as u64
}
#[inline]
pub fn result_type(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_func_resulttype(node.cast()) }) as u64
}
#[inline]
pub fn agg_args(node: *const PgNode) -> *mut sift_abi::PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    (unsafe { sift_pg_sys::pg_agg_args(node.cast()) })
        .cast::<c_void>()
        .cast()
}
#[inline]
pub fn agg_filter(node: *const PgNode) -> *mut sift_abi::PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    (unsafe { sift_pg_sys::pg_agg_filter(node.cast()) })
        .cast::<c_void>()
        .cast()
}
#[inline]
pub fn target_expr(node: *const PgNode) -> *mut PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    ((unsafe { sift_pg_sys::pg_tle_expr(node.cast()) }).cast::<c_void>()).cast::<PgNode>()
}
#[inline]
pub fn rtable(node: *const PgNode) -> *mut PgList {
    if node.is_null() {
        return ptr::null_mut();
    }
    ((unsafe { sift_pg_sys::pg_query_rtable(node.cast()) }).cast::<c_void>()).cast::<PgList>()
}
#[inline]
pub fn targets(node: *const PgNode) -> *mut sift_abi::PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    (unsafe { sift_pg_sys::pg_query_target_list(node.cast()) })
        .cast::<c_void>()
        .cast()
}
#[inline]
pub fn windows(node: *const PgNode) -> *mut PgList {
    if node.is_null() {
        return ptr::null_mut();
    }
    unsafe { sift_pg_sys::pg_query_window_clause(node.cast()) }.cast()
}
#[inline]
pub fn distinct(node: *const PgNode) -> *mut sift_abi::PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    (unsafe { sift_pg_sys::pg_query_distinct_clause(node.cast()) })
        .cast::<c_void>()
        .cast()
}
#[inline]
pub fn sort(node: *const PgNode) -> *mut PgList {
    if node.is_null() {
        return ptr::null_mut();
    }
    ((unsafe { sift_pg_sys::pg_query_sort_clause(node.cast()) }).cast::<c_void>()).cast::<PgList>()
}
#[inline]
pub fn groups(node: *const PgNode) -> *mut PgList {
    if node.is_null() {
        return ptr::null_mut();
    }
    unsafe { sift_pg_sys::pg_query_group_clause(node.cast()) }.cast()
}
#[inline]
pub fn limit(node: *const PgNode) -> *mut PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    unsafe { sift_pg_sys::pg_query_limit_count(node.cast()) }.cast()
}
#[inline]
pub fn rte(node: *const PgNode, other: u32) -> *mut sift_abi::PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    list_ptr(
        unsafe { sift_pg_sys::pg_query_rtable(node.cast()) }.cast(),
        i64::from(other) - 1,
    )
    .cast::<c_void>()
    .cast()
}
#[inline]
pub fn relid(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_rte_relid(node.cast()) }) as u64
}
#[inline]
pub fn subquery(node: *const PgNode) -> *mut sift_abi::PgNode {
    if node.is_null() {
        return ptr::null_mut();
    }
    (unsafe { sift_pg_sys::pg_rte_subquery_ptr(node.cast()) })
        .cast::<c_void>()
        .cast()
}
#[inline]
pub fn var_info(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 1 << 48;
    }
    ((unsafe { sift_pg_sys::pg_var_no(node.cast()) }.cast_unsigned() as u64) & 0xffff)
        | (((unsafe { sift_pg_sys::pg_var_attno(node.cast()) } as u64) & 0xffff) << 16)
        | (((unsafe { sift_pg_sys::pg_var_levelsup(node.cast()) } as u64) & 0xffff) << 32)
        | (u64::from(unsafe { sift_pg_sys::pg_var_nulling(node.cast()) }.is_null()) << 48)
}
#[inline]
pub fn target_info(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_tle_resjunk(node.cast()) } as u64)
        | ((unsafe { sift_pg_sys::pg_tle_sortgroupref(node.cast()) } as u64) << 1)
        | (((unsafe { sift_pg_sys::pg_tle_resno(node.cast()) } as u64) & 0xffff) << 33)
}
#[inline]
pub fn const_int(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    {
        let layout = sift_pg_sys::pg_layout();
        let v = unsafe { sift_pg_sys::pg_const_value(node.cast()) } as u64;
        match unsafe { sift_pg_sys::pg_const_type(node.cast()) } {
            t if t == layout.int2oid => v as i16 as u64,
            t if t == layout.int4oid => v as i32 as u64,
            _ => v,
        }
    }
}
#[inline]
pub fn operator(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_op_no(node.cast()) } as u64)
        | ((unsafe { sift_pg_sys::pg_op_funcid(node.cast()) } as u64) << 32)
}
#[inline]
pub fn function(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_func_id(node.cast()) } as u64)
        | ((unsafe { sift_pg_sys::pg_func_retset(node.cast()) } as u64) << 32)
}
#[inline]
pub fn agg_info(node: *const PgNode) -> u64 {
    if node.is_null() {
        return 0;
    }
    (unsafe { sift_pg_sys::pg_agg_fnoid(node.cast()) } as u64)
        | ((unsafe { sift_pg_sys::pg_agg_type(node.cast()) } as u64) << 32)
}
