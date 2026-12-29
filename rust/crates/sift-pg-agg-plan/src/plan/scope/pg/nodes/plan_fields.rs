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
pub fn indexoptinfo_indexoid_fields(
    a: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = a as *const sift_abi::PgNode;
    let oid = fd_get(n, FD_INDEXOPTINFO_INDEXOID);
    let am = fd_get(n, FD_INDEXOPTINFO_RELAM);
    let uq = fd_get(n, FD_INDEXOPTINFO_UNIQUE);
    let im = fd_get(n, FD_INDEXOPTINFO_IMMEDIATE);
    let hy = fd_get(n, FD_INDEXOPTINFO_HYPOTHETICAL);
    let nkc = fd_get(n, FD_INDEXOPTINFO_NKEYCOLUMNS);
    let nc = fd_get(n, FD_INDEXOPTINFO_NCOLUMNS);
    let pg = fd_get(n, FD_INDEXOPTINFO_PAGES);
    let pd = fd_get(n, FD_INDEXOPTINFO_INDPRED);
    Ok((
        oid,
        am,
        u64::from(uq != 0)
            | (u64::from(im != 0) << 1)
            | (u64::from(hy != 0) << 2)
            | ((nkc & 0xFFFF) << 8)
            | ((nc & 0xFFFF) << 24)
            | (pg << 40),
        pd,
    ))
}
pub fn indexoptinfo_indexkeys_fields(
    a: *mut sift_abi::PgNode,
    b: u64,
) -> Result<(u64, u64, u64), SiftError> {
    let n = a as *const sift_abi::PgNode;
    let ik = fd_ptr(n, FD_INDEXOPTINFO_INDEXKEYS);
    let opf = fd_ptr(n, FD_INDEXOPTINFO_OPFAMILY);
    let col = fd_ptr(n, FD_INDEXOPTINFO_INDEXCOLLATIONS);
    Ok((
        ap_host::arr_rw(ik, 4, b, false, 1),
        ap_host::arr_rw(opf, 4, b, false, 0),
        ap_host::arr_rw(col, 4, b, false, 0),
    ))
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
            == (&raw const pg_leaf::sift_agg_scope_path_methods)
                .cast_mut()
                .cast();
    Ok((
        sc,
        tc,
        rw,
        u64::from(ps != 0)
            | (u64::from(pi.is_null()) << 1)
            | (u64::from(is_scope) << 2)
            | (u64::from(pt == 11) << 3),
    ))
}
pub fn plan_initplan_fields(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = a as *const sift_abi::PgNode;
    let ip = fd_get(n, FD_PLAN_INITPLAN);
    let ql = fd_get(n, FD_PLAN_QUAL);
    let (_, _, pt, _, _) = node_tags(n, false);
    let o2 = if matches!(pt, 1..=3) {
        fd_get(n, FD_JOIN_JOINQUAL)
    } else {
        0
    };
    let o3 = if pt == 20 {
        fd_get(n, FD_CUSTOMSCAN_CUSTOM_PRIVATE)
    } else {
        0
    };
    Ok((ip, ql, o2, o3))
}
pub fn path_pathtarget_fields(
    a: u64,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let ptg = fd_get(n.cast(), FD_PATH_PATHTARGET) as usize as *mut sift_abi::PgNode;
    let pk = fd_get(n.cast(), FD_PATH_PATHKEYS) as usize as *mut sift_abi::PgNode;
    let par = fd_ptr(n.cast(), FD_PATH_PARENT);
    Ok((ptg, pk, par))
}
pub fn joinpath_outerjoinpath(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    Ok(fd_get(n.cast(), FD_JOINPATH_OUTERJOINPATH))
}
pub fn custompath_custom_paths_fields(
    a: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    let n = a as *const sift_abi::PgNode;
    let out = fd_batch(
        n,
        [
            FD_CUSTOMPATH_CUSTOM_PATHS,
            FD_CUSTOMPATH_CUSTOM_PRIVATE,
            FD_CUSTOMPATH_FLAGS,
            FD_CUSTOMPATH_METHODS,
        ],
    );
    Ok((out[0], out[1], out[2]))
}
pub fn aggplan_spec_route_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let rt = fd_get(n.cast(), FD_AGGPLAN_SPEC_ROUTE);
    let ops = fd_get(n.cast(), FD_AGGPLAN_OPS);
    let rid = fd_get(n.cast(), FD_AGGPLAN_RELID);
    let tbl = fd_get(n.cast(), FD_AGGPLAN_IS_TABLE);
    let np = fd_get(n.cast(), FD_AGGPLAN_SPEC_NPARTS);
    let root = fd_get(n.cast(), FD_AGGPLAN_ROOT);
    Ok((
        rt,
        ops,
        rid | (u64::from(tbl != 0) << 32) | ((np & 0xFFFF_FFFF) << 33),
        root,
    ))
}
pub fn aggplan_rel_fields(a: u64) -> Result<[u64; 4], SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let out = fd_batch(
        n.cast(),
        [
            FD_AGGPLAN_REL,
            FD_AGGPLAN_INDEX,
            FD_AGGPLAN_OUT,
            FD_AGGPLAN_ELEM_REL,
        ],
    );
    Ok(out)
}
pub fn aggplan_spec_ext_fields(a: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let out = fd_batch(
        n.cast(),
        [
            FD_AGGPLAN_SPEC_EXT,
            FD_AGGPLAN_DIM_RELS,
            FD_AGGPLAN_SPEC_KEY_SHARE,
            FD_AGGPLAN_SPEC_KEY_RUNS,
        ],
    );
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn plan_spec_fields(a: u64, b: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let args = [0, b, 0, 0, 0, 0, 0, 0, 0];
    let out = cat_ops::aggplan_spec_fields(n.cast_mut().cast(), &args)?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn plan_spec_ext_fields(a: u64, b: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let args = [1, b, 0, 0, 0, 0, 0, 0, 0];
    let out = cat_ops::aggplan_spec_fields(n.cast_mut().cast(), &args)?;
    Ok((out[0], out[1], out[2]))
}
pub fn plan_lefttree_fields(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = a as *const sift_abi::PgNode;
    let lt = fd_get(n, FD_PLAN_LEFTTREE);
    let rt = fd_get(n, FD_PLAN_RIGHTTREE);
    let tl = fd_get(n, FD_PLAN_TARGETLIST);
    let (_, _, pt, _, _) = node_tags(n, false);
    let o2 = match pt {
        20 => fd_get(n, FD_CUSTOMSCAN_CUSTOM_PLANS),
        21 => fd_get(n, FD_APPEND_APPENDPLANS),
        22 => fd_get(n, FD_MERGEAPPEND_MERGEPLANS),
        23 => fd_get(n, FD_BITMAPAND_BITMAPPLANS),
        24 => fd_get(n, FD_BITMAPOR_BITMAPPLANS),
        _ => 0,
    };
    let o3 = if pt == 7 {
        fd_get(n, FD_SUBQUERYSCAN_SUBPLAN)
    } else {
        tl
    };
    Ok((lt, rt, o2, o3))
}
pub fn scan_flags(a: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let n = a as *const sift_abi::PgNode;
    let cp = fd_get(n, FD_CUSTOMSCAN_CUSTOM_PLANS);
    let ce = fd_get(n, FD_CUSTOMSCAN_CUSTOM_EXPRS);
    let cr = fd_get(n, FD_CUSTOMSCAN_CUSTOM_RELIDS);
    let fl = inspect::scan_flags(n.cast_mut());
    Ok((
        cp,
        ce,
        cr,
        ((fl >> 5) & 1) | (((fl >> 2) & 1) << 1) | (((fl >> 3) & 1) << 2) | (((fl >> 1) & 1) << 3),
    ))
}
pub fn plannedstmt_plantree_fields(a: u64) -> Result<(u64, u64, u64), SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let pt = fd_get(n.cast(), FD_PLANNEDSTMT_PLANTREE);
    let sp = fd_get(n.cast(), FD_PLANNEDSTMT_SUBPLANS);
    let rt = fd_get(n.cast(), FD_PLANNEDSTMT_RTABLE);
    Ok((pt, sp, rt))
}
pub fn scan_scanrelid(a: u64) -> Result<u64, SiftError> {
    let n = p_u64::<sift_abi::PgNode>(a).cast_const();
    let pt = node_tags(n.cast(), false).2;
    Ok(if matches!(pt, 7 | 17..=20 | 25..=27 | 31) {
        fd_get(n.cast(), FD_SCAN_SCANRELID)
    } else {
        0
    })
}
pub fn joinpathextradata_sjinfo(
    a: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let n = a as *const sift_abi::PgNode;
    Ok(fd_ptr(n, FD_JOINPATHEXTRADATA_SJINFO))
}
pub fn joinpathextradata_restrictlist(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let n = a as *const sift_abi::PgNode;
    Ok(fd_get(n, FD_JOINPATHEXTRADATA_RESTRICTLIST))
}
