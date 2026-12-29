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
request!(
    Target {
        flag0: bool,
        arg0: Ptr,
        index1: i32,
        oid0: u32,
        oid1: u32
    } | a,
    err | sift_ca_target(
        &raw mut a.flag0,
        a.arg0.cast(),
        a.index1,
        &raw mut a.oid0,
        &raw mut a.oid1,
        err
    )
);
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
request!(
    Append {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32
    } | a,
    err | sift_ca_append(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        &raw mut a.arg2,
        &raw mut a.index0,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        a.arg0.cast(),
        a.arg3.cast(),
        err
    )
);
request!(
    Register {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr
    } | a,
    err | sift_ca_register(a.arg0.cast(), a.arg1.cast(), a.arg2.cast(), err)
);
request!(
    Aggref {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        index0: i32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32
    } | a,
    err | sift_ca_aggref(
        a.flag0,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        (&raw mut a.arg4).cast(),
        a.index0,
        a.oid1,
        a.oid2,
        a.oid3,
        a.oid4,
        err
    )
);
request!(
    List {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        index0: i32,
        index1: i32,
        oid1: u32
    } | a,
    err | sift_ca_list(
        a.flag0,
        a.flag1,
        a.flag2,
        a.arg0.cast(),
        &raw mut a.arg1,
        a.arg2.cast(),
        a.index0,
        a.index1,
        a.oid1,
        err
    )
);
request!(
    Custom {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        flag4: bool,
        state: Ptr,
        rewritten: Ptr,
        targets: Ptr,
        children: Ptr
    } | a,
    err | sift_ca_custom(
        a.flag0,
        a.flag1,
        &raw mut a.flag2,
        a.flag3,
        a.flag4,
        &raw mut a.state,
        (&raw mut a.rewritten).cast(),
        &raw mut a.targets,
        (&raw mut a.children).cast(),
        a.state.cast(),
        err
    )
);
request!(
    ChangeVar {
        arg0: Ptr,
        arg1: Ptr,
        index0: i32
    } | a,
    err | sift_ca_change_var(a.arg0.cast(), (&raw mut a.arg1).cast(), a.index0, err)
);
request!(
    Members {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        index0: i32,
        index1: i32
    } | a,
    _err | {
        a.index1 = if a.flag0 {
            i32::from(sift_pg_base::pg::externs::bms_is_subset(
                a.arg0.cast(),
                a.arg1.cast(),
            ))
        } else {
            sift_pg_base::pg::externs::bms_next_member(a.arg0.cast(), a.index0)
        };
        SiftStatus::Ok
    }
);
request!(
    Window {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        index0: i32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32
    } | a,
    _err | sift_ca_window(
        a.arg0.cast(),
        (&raw mut a.arg1).cast(),
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        &raw mut a.oid4,
        &raw mut a.index0,
        &raw mut a.flag0
    )
);
#[derive(Default, Clone, Copy, Debug)]
pub struct ListNumber {
    pub flag0: bool,
    pub arg0: Ptr,
    pub index0: i32,
    pub value0: u64,
}
impl Request for ListNumber {
    fn execute(&mut self) -> Result<(), SiftError> {
        self.value0 = if self.flag0 {
            crate::plan::host::client::list_oid(self.arg0.cast(), i64::from(self.index0))
        } else {
            crate::plan::host::client::list_int(self.arg0.cast(), i64::from(self.index0))
        };
        Ok(())
    }
}
request!(
    Quals {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        arg5: Ptr,
        arg6: Ptr
    } | a,
    err | sift_ca_quals(
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        (&raw mut a.arg3).cast(),
        (&raw mut a.arg4).cast(),
        (&raw mut a.arg5).cast(),
        (&raw mut a.arg6).cast(),
        a.flag0,
        err
    )
);
request!(
    Expression {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32
    } | a,
    err | sift_ca_expression(
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        (&raw mut a.arg3).cast(),
        a.index0,
        err
    )
);
request!(
    Eval {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        index0: i32
    } | a,
    err | sift_ca_eval(
        &raw mut a.flag0,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        &raw mut a.arg4,
        a.index0,
        err
    )
);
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
request!(
    Keep {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        value0: u64
    } | a,
    err | sift_ca_keep(a.arg0.cast(), a.arg1.cast(), a.arg2.cast(), a.value0, err)
);
request!(
    Each {
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_each(a.arg0.cast(), a.arg1, err)
);
