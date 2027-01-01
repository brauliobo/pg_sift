#[repr(C)]
#[derive(Debug)]
pub struct CteRead {
    pub key_owner: *const sift_abi::PgNode,
    pub key_cte: *const sift_abi::PgNode,
    pub scannable: bool,
    pub mat_agg_producer: bool,
    pub inlined: bool,
    pub _pad: u8,
    pub copies: i32,
    pub expanded_copies: i32,
    pub body_copy_index: *mut core::ffi::c_void,
    pub body_copies: *mut sift_abi::PgNode,
    pub raises_below: bool,
    pub raises: bool,
    pub deps: *mut sift_abi::PgNode,
}

#[repr(C)]
#[derive(Debug)]
pub struct ScanWalk {
    pub memo: *mut crate::plan::ir::emit::CScanMemo,
    pub rewrite: *mut crate::plan::ir::emit::CCteWalk,
    pub mark_cte: *mut core::ffi::c_void,
    pub outer: *mut sift_abi::PgNode,
    pub scannable: bool,
    pub mat_agg_producer: bool,
    pub copies: i32,
    pub body: *mut CteRead,
    pub raises: bool,
    pub deps: *mut sift_abi::PgNode,
    pub hoist_quals: *const sift_abi::PgNode,
    pub skip_copies: bool,
}

pub(super) fn clear_clauses(rest: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Query>) {
    use core::ptr::null_mut;
    crate::plan::fields::write_fields!(
        rest,
        targetList = null_mut(),
        windowClause = null_mut(),
        groupClause = null_mut(),
        distinctClause = null_mut(),
        sortClause = null_mut(),
        havingQual = null_mut()
    );
}
