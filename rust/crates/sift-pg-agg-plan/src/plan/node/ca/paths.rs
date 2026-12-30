use super::*;
request!(
    Paths {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        arg5: Ptr,
        arg6: Ptr,
        arg7: Ptr,
        index0: i32
    } | a,
    _err | sift_ca_paths(
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        &raw mut a.arg3,
        (&raw mut a.arg4).cast(),
        (&raw mut a.arg5).cast(),
        (&raw mut a.arg6).cast(),
        (&raw mut a.arg7).cast(),
        &raw mut a.index0
    )
);
pub fn ownership(root: Ptr, idx: i32) -> Result<bool, SiftError> {
    let (mut f0, mut f1) = (false, false);
    unsafe {
        sift_pg_base::host_result!(sift_ca_ownership(
            &raw mut f0,
            &raw mut f1,
            root.cast(),
            idx,
            idx
        ))?;
    }
    Ok(f1)
}
request!(
    PathTarget {
        flag0: bool,
        flag1: bool,
        cost0: f64,
        cost1: f64,
        number0: i64,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        index0: i32,
        index1: i32
    } | a,
    err | sift_ca_path_target(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.cost0,
        &raw mut a.cost1,
        &raw mut a.number0,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        &raw mut a.index0,
        &raw mut a.index1,
        a.arg3.cast(),
        a.arg4.cast(),
        err
    )
);
#[allow(clippy::too_many_arguments)]
pub fn first_path(
    partial: bool,
    add: bool,
    total: f64,
    rows: f64,
    root: Ptr,
    rel: Ptr,
    child: Ptr,
    packed: Ptr,
    bound: i32,
) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_first_path(
            partial,
            add,
            total,
            rows,
            root.cast(),
            rel.cast(),
            child.cast(),
            (&raw mut out).cast(),
            packed,
            bound
        ))?;
    }
    Ok(out)
}
pub fn first_plan(best: Ptr, tlist: Ptr, cplans: Ptr) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_first_plan(
            best.cast(),
            tlist.cast(),
            cplans.cast(),
            (&raw mut out).cast()
        ))?;
    }
    Ok(out)
}
pub fn sortref(index0: i32, arg0: Ptr, arg1: Ptr, arg2: Ptr) -> Result<Sortref, SiftError> {
    Sortref {
        oid0: 3,
        index0,
        arg0,
        arg1,
        arg2,
        ..Default::default()
    }
    .run()
}
request!(
    Sortref {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        index0: i32,
        index1: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32
    } | a,
    _err | sift_ca_sortref(
        &raw mut a.flag0,
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        &raw mut a.oid4,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.index0
    )
);
pub fn gather(flag0: bool, mut rows: f64, root: Ptr, rel: Ptr, sub: Ptr) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_gather(
            flag0,
            &raw mut rows,
            root.cast(),
            rel.cast(),
            sub.cast(),
            (&raw mut out).cast()
        ))?;
    }
    Ok(out)
}
pub fn slot_meta(
    mut a0: Ptr,
    mut a1: Ptr,
    mut a2: Ptr,
    mut a3: Ptr,
) -> Result<(Ptr, Ptr, Ptr), SiftError> {
    let (mut a4, mut a5, mut a6) = (NULL, NULL, NULL);
    let (in1, in2, in3) = (a1, a2, a3);
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_slot(
            &raw mut a0,
            &raw mut a1,
            &raw mut a2,
            &raw mut a3,
            (&raw mut a4).cast(),
            (&raw mut a5).cast(),
            (&raw mut a6).cast(),
            in1.cast(),
            in2.cast(),
            in3.cast(),
        )
    })?;
    Ok((a4, a5, a6))
}
pub fn scan_slot(flag0: bool, arg0: Ptr, index0: i32) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_scan(
            flag0,
            arg0.cast(),
            (&raw mut out).cast(),
            index0
        ))?;
    }
    Ok(out)
}
pub fn rescan_op(
    num0: i64,
    a0: Ptr,
    a1: Ptr,
    a2: Ptr,
    idx0: i32,
    val0: u64,
) -> Result<Ptr, SiftError> {
    let (mut f0, mut a3) = (false, NULL);
    unsafe {
        sift_pg_base::host_result!(sift_ca_rescan(
            &raw mut f0,
            num0,
            a0.cast(),
            a1.cast(),
            a2.cast(),
            (&raw mut a3).cast(),
            idx0,
            val0
        ))?;
    }
    Ok(a3)
}
pub fn query_limit(q: Ptr) -> Result<u64, SiftError> {
    let mut v = 0u64;
    unsafe { sift_pg_base::host_result!(sift_ca_limit(q.cast(), &raw mut v))? };
    Ok(v)
}
pub fn window_clause(
    f0: bool,
    f1: bool,
    a0: Ptr,
    a1: Ptr,
    oid1: u32,
    oid3: u32,
) -> Result<(Ptr, u32), SiftError> {
    let (mut a2, mut oid2) = (NULL, 0u32);
    unsafe {
        sift_pg_base::host_result!(sift_ca_window_clause(
            f0,
            f1,
            a0.cast(),
            a1.cast(),
            &raw mut a2,
            oid1,
            &raw mut oid2,
            oid3
        ))?;
    }
    Ok((a2, oid2))
}
pub fn is_unique(keys: Ptr, nkeys: i32, relid: u32) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { sift_pg_base::host_result!(sift_ca_unique(&raw mut ok, keys.cast(), nkeys, relid))? };
    Ok(ok)
}
pub fn int_const(val: i32) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe { sift_pg_base::host_result!(sift_ca_int_const((&raw mut out).cast(), val))? };
    Ok(out)
}
pub fn subquery(drop_bounds: bool, q: Ptr, rte: Ptr, sub: Ptr, keep: Ptr) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_subquery(
            drop_bounds,
            q.cast(),
            rte.cast(),
            sub.cast(),
            keep.cast()
        ))
    }
}
pub fn set_distinct(q: Ptr, sort: Ptr, npart: i32) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_distinct(q.cast(), sort.cast(), npart)) }
}
pub fn row_expr(args: Ptr) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe { sift_pg_base::host_result!(sift_ca_row(args.cast(), (&raw mut out).cast()))? };
    Ok(out)
}
pub fn subscript(expr: Ptr, cut_n: i32, arr_t: u32, et: u32, ec: u32) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_subscript(
            expr.cast(),
            (&raw mut out).cast(),
            cut_n,
            arr_t,
            et,
            ec
        ))?;
    }
    Ok(out)
}
#[allow(clippy::too_many_arguments)]
pub fn entry_op(
    f0: bool,
    f1: bool,
    f2: bool,
    a1: Ptr,
    a2: Ptr,
    idx1: i32,
    idx2: i32,
    idx3: i32,
    oid1: u32,
    oid2: u32,
    oid3: u32,
) -> Result<Ptr, SiftError> {
    let (mut a3, mut a5) = (NULL, NULL);
    unsafe {
        sift_pg_base::host_result!(sift_ca_entry(
            f0,
            f1,
            f2,
            a1.cast(),
            a2.cast(),
            &raw mut a3,
            NULL.cast(),
            (&raw mut a5).cast(),
            idx1,
            idx2,
            idx3,
            oid1,
            oid2,
            oid3
        ))?;
    }
    Ok(a3)
}
pub fn build_group_subquery(
    sub: Ptr,
    gtlist: Ptr,
    arr_col: Ptr,
    part: Ptr,
) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_build_group_subquery(
            sub.cast(),
            gtlist.cast(),
            arr_col.cast(),
            part.cast(),
            (&raw mut out).cast()
        ))?;
    }
    Ok(out)
}
pub fn build_unnest_projection(
    q: Ptr,
    flag0: bool,
    gnames: Ptr,
    elem: Ptr,
    top_tlist: Ptr,
    wc: Ptr,
    nkeys: i32,
) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_build_unnest_projection(
            q.cast(),
            flag0,
            gnames.cast(),
            elem.cast(),
            top_tlist.cast(),
            wc,
            (&raw mut out).cast(),
            nkeys
        ))?;
    }
    Ok(out)
}
#[allow(clippy::too_many_arguments)]
pub fn group_target(
    f0: bool,
    f1: bool,
    f2: bool,
    mut a0: Ptr,
    mut a1: Ptr,
    mut a2: Ptr,
    idx1: i32,
    oid1: u32,
) -> Result<(Ptr, Ptr), SiftError> {
    let (mut a3, mut a4) = (NULL, NULL);
    unsafe {
        sift_pg_base::host_result!(sift_ca_group_target(
            f0,
            f1,
            f2,
            (&raw mut a0).cast(),
            &raw mut a1,
            (&raw mut a2).cast(),
            &raw mut a3,
            (&raw mut a4).cast(),
            idx1,
            oid1,
            f2
        ))?;
    }
    Ok((a3, a4))
}
pub fn unwrap_te(te: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_unwrap(te.cast())) }
}
pub fn fold(g: Ptr, a1: Ptr, a2: Ptr, a3: Ptr, idx: i32, oid1: u32) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_fold(
            g.cast(),
            a1.cast(),
            a2.cast(),
            a3.cast(),
            idx,
            oid1
        ))
    }
}
pub fn overflow(f0: bool, f2: bool, g: Ptr, set: Ptr, ht: Ptr) -> Result<bool, SiftError> {
    let mut f1 = false;
    unsafe {
        sift_pg_base::host_result!(sift_ca_overflow(
            f0,
            &raw mut f1,
            f2,
            g.cast(),
            set.cast(),
            ht
        ))?;
    }
    Ok(f1)
}
pub fn shape(g: Ptr, set: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_shape(g.cast(), set.cast())) }
}
