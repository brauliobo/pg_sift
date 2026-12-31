use super::*;
pub fn specialjoininfo_jointype_fields(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let jt = fd_get(n.cast(), FD_SPECIALJOININFO_JOINTYPE);
    let mr = fd_get(n.cast(), FD_SPECIALJOININFO_MIN_RIGHTHAND);
    let sr = fd_get(n.cast(), FD_SPECIALJOININFO_SYN_RIGHTHAND);
    Ok((
        match jt {
            0 => 0,
            4 => 4,
            1 => 1,
            _ => 99,
        },
        mr,
        sr,
    ))
}
pub fn grouppathextradata_havingqual(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let n = a as *const sift_abi::PgNode;
    Ok(fd_get(n, FD_GROUPPATHEXTRADATA_HAVINGQUAL))
}
pub fn path_startup_cost_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let sc = fd_get(n.cast(), FD_PATH_STARTUP_COST);
    let tc = fd_get(n.cast(), FD_PATH_TOTAL_COST);
    let rw = fd_get(n.cast(), FD_PATH_ROWS);
    let ps = fd_get(n.cast(), FD_PATH_PARALLEL_SAFE);
    let pi = fd_ptr(n.cast(), FD_PATH_PARAM_INFO);
    let (_, _, _, pt, _) = node_tags(n.cast(), false);
    let is_scope = pt == 10
        && fd_ptr(n.cast(), FD_CUSTOMPATH_METHODS)
            == (&raw const pg_leaf::sift_agg_scope_path_methods) as *mut sift_abi::PgNode;
    Ok((
        sc,
        tc,
        rw,
        u64::from(ps != 0) | (u64::from(pi.is_null()) << 1) | (u64::from(is_scope) << 2) | (u64::from(pt == 11) << 3),
    ))
}
pub fn path_pathtarget_fields(
    a: u64,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let ptg = crate::pg::node_ptr(fd_get(n.cast(), FD_PATH_PATHTARGET));
    let pk = crate::pg::node_ptr(fd_get(n.cast(), FD_PATH_PATHKEYS));
    let par = fd_ptr(n.cast(), FD_PATH_PARENT);
    Ok((ptg, pk, par))
}
pub fn custompath_custom_paths_fields(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64), SiftError> {
    let n = a as *const sift_abi::PgNode;
    let out = fd_batch(
        n,
        [FD_CUSTOMPATH_CUSTOM_PATHS, FD_CUSTOMPATH_CUSTOM_PRIVATE, FD_CUSTOMPATH_FLAGS, FD_CUSTOMPATH_METHODS],
    );
    Ok((out[0], out[1], out[2]))
}
pub fn bitmap_plans(plan: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Plan>)
    -> sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::Node>
{
    use sift_pg_base::pg::borrow::PgListRef;
    let node = plan.as_ptr().cast();
    let field = match node_tags(node, false).2 {
        23 => FD_BITMAPAND_BITMAPPLANS,
        24 => FD_BITMAPOR_BITMAPPLANS,
        _ => return PgListRef::NIL,
    };
    unsafe { PgListRef::from_raw(fd_ptr(node, field).cast()) }
}
