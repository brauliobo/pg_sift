use super::*;
request!(
    Planstate {
        cache_enabled: bool,
        has_subplans: bool,
        plain_gather: bool,
        scan: bool,
        scan_ok: bool,
        rows: f64,
        state: Ptr,
        snapshot: Ptr,
        outer: Ptr,
        inner: Ptr,
        plan: Ptr,
        statement: Ptr,
        quals: Ptr,
        relation: Ptr,
        tag: i32
    } | a,
    err | sift_ca_planstate(
        &raw mut a.cache_enabled,
        &raw mut a.has_subplans,
        &raw mut a.plain_gather,
        &raw mut a.scan,
        &raw mut a.scan_ok,
        &raw mut a.rows,
        (&raw mut a.state).cast(),
        (&raw mut a.snapshot).cast(),
        (&raw mut a.outer).cast(),
        (&raw mut a.inner).cast(),
        (&raw mut a.plan).cast(),
        (&raw mut a.statement).cast(),
        (&raw mut a.quals).cast(),
        (&raw mut a.relation).cast(),
        &raw mut a.tag,
        err
    )
);
request!(
    Children {
        simple: bool,
        returns_set: bool,
        recheck_or_backward: bool,
        parallel: bool,
        state: Ptr,
        child_or_index: Ptr,
        relation: Ptr,
        inputs: Ptr,
        index_quals: Ptr,
        identity: Ptr,
        keys: Ptr,
        children: i32,
        oid0: u32,
        kind: u32,
        bitmap_kind: u32
    } | a,
    err | sift_ca_children(
        &raw mut a.simple,
        &raw mut a.returns_set,
        &raw mut a.recheck_or_backward,
        &raw mut a.parallel,
        (&raw mut a.state).cast(),
        &raw mut a.child_or_index,
        (&raw mut a.relation).cast(),
        (&raw mut a.inputs).cast(),
        &raw mut a.index_quals,
        (&raw mut a.identity).cast(),
        &raw mut a.children,
        &raw mut a.oid0,
        &raw mut a.kind,
        &raw mut a.bitmap_kind,
        a.keys.cast(),
        err
    )
);
request!(
    Predicate {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        arg5: Ptr,
        index0: i32,
        index1: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32
    } | a,
    err | sift_ca_predicate(
        &raw mut a.flag0,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        (&raw mut a.arg3).cast(),
        (&raw mut a.arg4).cast(),
        (&raw mut a.arg5).cast(),
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        err
    )
);
request!(
    Attr {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        arg0: Ptr,
        index0: i32,
        index1: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32
    } | a,
    _err | sift_ca_attr(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        &raw mut a.flag3,
        a.arg0.cast(),
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        &raw mut a.oid4
    )
);
request!(
    Plan {
        has_external_params: bool,
        quiet_targets: bool,
        has_pruning: bool,
        sort_or_gather: bool,
        plan: Ptr,
        external_params: Ptr,
        left: Ptr,
        right: Ptr,
        targets: Ptr,
        quals: Ptr,
        init_plans: Ptr,
        pruning_or_params: Ptr,
        index0: i32
    } | a,
    _err | sift_ca_plan(
        &raw mut a.has_external_params,
        &raw mut a.quiet_targets,
        &raw mut a.has_pruning,
        &raw mut a.sort_or_gather,
        (&raw mut a.plan).cast(),
        (&raw mut a.external_params).cast(),
        (&raw mut a.left).cast(),
        (&raw mut a.right).cast(),
        (&raw mut a.targets).cast(),
        (&raw mut a.quals).cast(),
        (&raw mut a.init_plans).cast(),
        &raw mut a.pruning_or_params,
        &raw mut a.index0,
        a.external_params.cast()
    )
);
request!(
    Join {
        requires_check: bool,
        volatile: bool,
        aggregate: bool,
        two_level: bool,
        first: bool,
        plan: Ptr,
        arg1: Ptr,
        expressions: Ptr,
        secondary: Ptr,
        keys: Ptr,
        ordering: Ptr,
        chain_or_operators: Ptr,
        index0: i32,
        option: i32,
        oid0: u32,
        index_id: u32,
        scan_rel: u32,
        kind: u32,
        subtype: u32
    } | a,
    err | sift_ca_join(
        &raw mut a.requires_check,
        &raw mut a.volatile,
        &raw mut a.aggregate,
        &raw mut a.two_level,
        &raw mut a.first,
        (&raw mut a.plan).cast(),
        &raw mut a.arg1,
        &raw mut a.expressions,
        &raw mut a.secondary,
        (&raw mut a.keys).cast(),
        (&raw mut a.ordering).cast(),
        &raw mut a.chain_or_operators,
        &raw mut a.index0,
        &raw mut a.option,
        &raw mut a.oid0,
        &raw mut a.index_id,
        &raw mut a.scan_rel,
        &raw mut a.kind,
        &raw mut a.subtype,
        err
    )
);
request!(
    Ordering {
        ordering: bool,
        plan: Ptr,
        columns: Ptr,
        operators: Ptr,
        collations: Ptr,
        count: i32
    } | a,
    _err | sift_ca_ordering(
        (&raw mut a.plan).cast(),
        &raw mut a.columns,
        &raw mut a.operators,
        (&raw mut a.collations).cast(),
        &raw mut a.count,
        a.ordering
    )
);
pub fn target_info(mut op: u32, child: Ptr, att: i32) -> Result<(bool, u32), SiftError> {
    let (mut ok, mut typ) = (false, 0u32);
    unsafe {
        sift_pg_base::host_result!(sift_ca_target(
            &raw mut ok,
            child.cast(),
            att,
            &raw mut op,
            &raw mut typ
        ))?;
    }
    Ok((ok, typ))
}
request!(
    Statement {
        requires_check: bool,
        hashed: bool,
        statement: Ptr,
        subplan: Ptr,
        subplans: Ptr,
        append_relations: Ptr,
        args: Ptr,
        test: Ptr,
        arg6: Ptr,
        id: i32,
        relation: u32
    } | a,
    _err | sift_ca_statement(
        &raw mut a.requires_check,
        &raw mut a.hashed,
        (&raw mut a.statement).cast(),
        (&raw mut a.subplan).cast(),
        (&raw mut a.subplans).cast(),
        (&raw mut a.append_relations).cast(),
        (&raw mut a.args).cast(),
        (&raw mut a.test).cast(),
        (&raw mut a.arg6).cast(),
        &raw mut a.id,
        a.relation
    )
);
#[allow(clippy::too_many_arguments)]
pub fn append_op(
    mut f0: bool,
    mut f1: bool,
    mut f2: bool,
    mut a0: Ptr,
    mut a1: Ptr,
    mut a2: Ptr,
    a3: Ptr,
    mut oid1: u32,
) -> Result<(bool, bool, bool, Ptr, i32, u32, u32), SiftError> {
    let (mut idx0, mut oid0, mut oid2) = (0i32, 5u32, 0u32);
    let in_a0 = a0;
    unsafe {
        sift_pg_base::host_result!(sift_ca_append(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            (&raw mut a0).cast(),
            (&raw mut a1).cast(),
            &raw mut a2,
            &raw mut idx0,
            &raw mut oid0,
            &raw mut oid1,
            &raw mut oid2,
            in_a0.cast(),
            a3.cast()
        ))?;
    }
    Ok((f0, f1, f2, a2, idx0, oid1, oid2))
}
pub fn register_dim(root: Ptr, dim: Ptr, plan: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_register(root.cast(), dim.cast(), plan.cast())) }
}
#[allow(clippy::too_many_arguments)]
pub fn aggref(
    flag0: bool,
    a0: Ptr,
    a1: Ptr,
    a2: Ptr,
    a3: Ptr,
    index0: i32,
    oid1: u32,
    oid2: u32,
    oid3: u32,
    oid4: u32,
) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_aggref(
            flag0,
            a0.cast(),
            a1.cast(),
            a2.cast(),
            a3.cast(),
            (&raw mut out).cast(),
            index0,
            oid1,
            oid2,
            oid3,
            oid4
        ))?;
    }
    Ok(out)
}
pub fn custom_op(
    f0: bool,
    f1: bool,
    f3: bool,
    f4: bool,
    mut state: Ptr,
    mut rewritten: Ptr,
) -> Result<(bool, Ptr, Ptr, Ptr), SiftError> {
    let (mut f2, mut targets, mut children) = (false, NULL, NULL);
    let in_state = state;
    unsafe {
        sift_pg_base::host_result!(sift_ca_custom(
            f0,
            f1,
            &raw mut f2,
            f3,
            f4,
            &raw mut state,
            (&raw mut rewritten).cast(),
            &raw mut targets,
            (&raw mut children).cast(),
            in_state.cast()
        ))?;
    }
    Ok((f2, rewritten, targets, children))
}
pub fn change_var(key: Ptr, varno: i32) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_change_var(key.cast(), (&raw mut out).cast(), varno))?;
    }
    Ok(out)
}
pub fn window_info(expr: Ptr) -> Result<(Ptr, u32, u32, u32, u32, i32, bool), SiftError> {
    let (mut flt, mut o1, mut o2, mut o3, mut o4, mut loc, mut star) = (NULL, 0, 0, 0, 0, 0, false);
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_window(
            expr.cast(),
            (&raw mut flt).cast(),
            &raw mut o1,
            &raw mut o2,
            &raw mut o3,
            &raw mut o4,
            &raw mut loc,
            &raw mut star,
        )
    })?;
    Ok((flt, o1, o2, o3, o4, loc, star))
}
pub fn quals(
    flag0: bool,
    mut a0: Ptr,
    mut a1: Ptr,
    mut a2: Ptr,
) -> Result<(Ptr, Ptr, Ptr, Ptr), SiftError> {
    let (mut a3, mut a4, mut a5, mut a6) = (NULL, NULL, NULL, NULL);
    unsafe {
        sift_pg_base::host_result!(sift_ca_quals(
            (&raw mut a0).cast(),
            (&raw mut a1).cast(),
            (&raw mut a2).cast(),
            (&raw mut a3).cast(),
            (&raw mut a4).cast(),
            (&raw mut a5).cast(),
            (&raw mut a6).cast(),
            flag0
        ))?;
    }
    Ok((a3, a4, a5, a6))
}
pub fn expression(spec: Ptr, cx: Ptr, ps: Ptr, idx: i32) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_expression(
            spec.cast(),
            cx.cast(),
            ps.cast(),
            (&raw mut out).cast(),
            idx
        ))?;
    }
    Ok(out)
}
pub fn eval(
    mut flag0: bool,
    a0: Ptr,
    a1: Ptr,
    a2: Ptr,
    a3: Ptr,
    idx: i32,
) -> Result<(bool, Ptr), SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_eval(
            &raw mut flag0,
            a0.cast(),
            a1.cast(),
            a2.cast(),
            a3.cast(),
            &raw mut out,
            idx
        ))?;
    }
    Ok((flag0, out))
}
pub fn gen_info(
    flag1: bool,
    index0: i32,
    arg0: Ptr,
    arg1: Ptr,
    oid5: u32,
) -> Result<GenInfo, SiftError> {
    GenInfo {
        oid0: 8,
        flag1,
        index0,
        arg0,
        arg1,
        oid5,
        ..Default::default()
    }
    .run()
}
request!(
    GenInfo {
        flag0: bool,
        flag1: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32,
        index1: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32,
        oid5: u32
    } | a,
    _err | sift_ca_gen_info(
        &raw mut a.flag0,
        a.flag1,
        &raw mut a.arg0,
        &raw mut a.arg1,
        &raw mut a.arg2,
        (&raw mut a.arg3).cast(),
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        &raw mut a.oid4,
        &raw mut a.oid5,
        a.arg0.cast()
    )
);
pub fn keep(agen: Ptr, ga: Ptr, acc: Ptr, val: u64) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_keep(agen.cast(), ga.cast(), acc.cast(), val)) }
}
pub fn each_acc(ga: Ptr, h: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_each(ga.cast(), h)) }
}
