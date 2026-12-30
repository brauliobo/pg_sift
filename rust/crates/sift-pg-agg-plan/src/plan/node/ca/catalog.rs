use super::*;
pub fn numeric_datum(
    digits: *const u16,
    len: i32,
    weight: u32,
    sign: u32,
    scale: u32,
) -> Result<u64, SiftError> {
    let mut val = 0u64;
    unsafe {
        sift_pg_base::host_result!(sift_ca_numeric(
            digits.cast_mut().cast(),
            len,
            &raw mut val,
            len as u32,
            weight,
            sign,
            scale
        ))?;
    }
    Ok(val)
}
pub fn raw_size(mut val: u64) -> Result<u64, SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_raw_size(&raw mut val))? };
    Ok(val)
}
pub fn detoast_text(val: u64) -> Result<(Ptr, u32), SiftError> {
    let (mut ptr, mut len) = (core::ptr::null_mut(), 0u32);
    unsafe { sift_pg_base::host_result!(sift_ca_text(&raw mut ptr, val, &raw mut len))? };
    Ok((ptr, len))
}
request!(
    ImageHash {
        flag0: bool,
        index0: i32,
        value0: u64,
        oid1: u32
    } | a,
    err | sift_ca_image_hash(a.flag0, a.index0, &raw mut a.value0, a.oid1, err)
);
request!(
    ImageEq {
        flag0: bool,
        index0: i32,
        value0: u64,
        value1: u64
    } | a,
    err | sift_ca_image_eq(a.flag0, a.index0, &raw mut a.value0, a.value1, err)
);
request!(
    Serialize {
        flag0: bool,
        arg0: Ptr,
        index0: i32,
        value0: u64,
        oid0: u32
    } | a,
    err | sift_ca_serialize(
        a.flag0,
        &raw mut a.arg0,
        a.index0,
        &raw mut a.value0,
        &raw mut a.oid0,
        err
    )
);
request!(
    Type {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        index0: i32,
        value0: u64,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32
    } | a,
    err | sift_ca_type(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        a.arg0.cast(),
        a.arg1.cast(),
        &raw mut a.index0,
        &raw mut a.value0,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        err
    )
);
request!(
    SortSupport {
        arg0: Ptr,
        arg1: Ptr,
        oid1: u32,
        oid2: u32
    } | a,
    err | sift_ca_sort_support(a.arg0.cast(), (&raw mut a.arg1).cast(), a.oid1, a.oid2, err)
);
request!(
    Tell {
        number0: i64,
        arg0: Ptr,
        index0: i32
    } | a,
    _err | sift_ca_tell(&raw mut a.number0, a.arg0.cast(), &raw mut a.index0)
);
request!(
    Compare {
        arg0: Ptr,
        index0: i32,
        value0: u64,
        value1: u64
    } | a,
    err | sift_ca_compare(a.arg0.cast(), &raw mut a.index0, a.value0, a.value1, err)
);
request!(
    Read {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        value0: u64
    } | a,
    err | sift_ca_read(a.flag0, a.arg0.cast(), a.arg1, &raw mut a.value0, err)
);
request!(
    Seek {
        number0: i64,
        arg0: Ptr
    } | a,
    err | sift_ca_seek(a.number0, a.arg0.cast(), err)
);
request!(
    Indexes {
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | crate::guard::run_ffi(err, || {
        a.arg1 = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::externs::RelationGetIndexList(a.arg0.cast())
        })?
        .cast();
        Ok(())
    })
);
request!(
    DescEqual {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_desc_equal(&raw mut a.flag0, a.arg0.cast(), a.arg1.cast(), err)
);
request!(
    Catalogs {
        index0: i32,
        index1: i32,
        index2: i32,
        index3: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32
    } | a,
    _err | sift_ca_catalogs(
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.index2,
        &raw mut a.index3,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        &raw mut a.oid4
    )
);
request!(
    Covers {
        flag0: bool,
        arg0: Ptr,
        oid1: u32
    } | a,
    err | sift_ca_covers(&raw mut a.flag0, a.arg0.cast(), a.oid1, err)
);
request!(
    Relation {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32
    } | a,
    err | sift_ca_relation(
        &raw mut a.flag0,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        (&raw mut a.arg3).cast(),
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        err
    )
);
request!(
    Locator {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        oid0: u32,
        oid1: u32,
        oid2: u32
    } | a,
    err | sift_ca_locator(
        &raw mut a.flag0,
        &raw mut a.arg0,
        a.arg1.cast(),
        a.arg2.cast(),
        a.oid0,
        a.oid1,
        &raw mut a.oid2,
        err
    )
);
request!(
    Procedure {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        flag4: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32
    } | a,
    err | sift_ca_procedure(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        &raw mut a.flag3,
        a.flag4,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        &raw mut a.index0,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        a.oid3,
        a.oid4,
        a.flag2,
        err
    )
);
request!(
    Index {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        flag4: bool,
        arg0: Ptr,
        index0: i32,
        index1: i32,
        index2: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32
    } | a,
    err | sift_ca_index(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        &raw mut a.flag3,
        a.arg0,
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.index2,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        a.flag4,
        a.oid1,
        err
    )
);
request!(
    Attribute {
        flag0: bool,
        index0: i32,
        oid1: u32
    } | a,
    err | sift_ca_attribute(&raw mut a.flag0, a.index0, a.oid1, err)
);
request!(
    Column {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        index0: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32,
        oid5: u32
    } | a,
    err | sift_ca_column(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        a.index0,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        &raw mut a.oid4,
        a.oid2,
        a.oid3,
        a.oid4,
        a.oid5,
        err
    )
);
request!(
    Explain {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr
    } | a,
    _err | sift_ca_explain(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        &raw mut a.flag3,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast()
    )
);
request!(
    Budgets {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        flag4: bool,
        cost0: f64,
        cost1: f64,
        cost2: f64,
        cost3: f64,
        index0: i32,
        index1: i32,
        value0: u64,
        value1: u64,
        value2: u64,
        value3: u64,
        value4: u64,
        value5: u64
    } | a,
    _err | sift_ca_budgets(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        &raw mut a.flag3,
        &raw mut a.flag4,
        &raw mut a.cost0,
        &raw mut a.cost1,
        &raw mut a.cost2,
        &raw mut a.cost3,
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.value0,
        &raw mut a.value1,
        &raw mut a.value2,
        &raw mut a.value3,
        &raw mut a.value4,
        &raw mut a.value5
    )
);
request!(
    Pacer {
        flag0: bool,
        flag1: bool,
        number0: i64
    } | a,
    err | sift_ca_pacer(&raw mut a.flag0, a.flag1, &raw mut a.number0, err)
);
request!(Stats { arg0: Ptr } | a, _err | sift_ca_stats(a.arg0.cast()));
request!(
    Phase { index0: i32 } | a,
    err | sift_ca_phase(a.index0, err)
);
request!(
    Deparse {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr
    } | a,
    err | sift_ca_deparse(
        a.flag0,
        a.arg0.cast(),
        a.arg1.cast(),
        (&raw mut a.arg2).cast(),
        err
    )
);
request!(
    Context {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        oid1: u32
    } | a,
    err | sift_ca_context(
        a.flag0,
        a.arg0.cast(),
        a.arg1.cast(),
        (&raw mut a.arg2).cast(),
        a.oid1,
        err
    )
);
request!(
    Rewrite {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        oid1: u32,
        oid2: u32
    } | a,
    err | sift_ca_rewrite(
        a.flag0,
        a.flag1,
        a.flag2,
        a.flag3,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2,
        &raw mut a.arg3,
        a.oid1,
        a.oid2,
        err
    )
);
request!(
    Cut {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr
    } | a,
    err | sift_ca_cut(a.arg0.cast(), a.arg1.cast(), (&raw mut a.arg2).cast(), err)
);
request!(
    Step {
        flag0: bool,
        step: i64,
        expression: Ptr,
        var: Ptr,
        label: Ptr
    } | a,
    err | sift_ca_step(
        a.flag0,
        &raw mut a.step,
        (&raw mut a.expression).cast(),
        &raw mut a.var,
        (&raw mut a.label).cast(),
        err
    )
);
request!(
    Walk {
        state: Ptr,
        arg1: Ptr,
        states: Ptr,
        result: u64,
        mode: u32
    } | a,
    err | sift_ca_walk(
        (&raw mut a.state).cast(),
        &raw mut a.arg1,
        &raw mut a.states,
        &raw mut a.result,
        a.mode,
        err
    )
);
request!(
    Alias {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        index0: i32,
        oid0: u32,
        oid1: u32
    } | a,
    _err | sift_ca_alias(
        &raw mut a.arg0,
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        a.index0,
        &raw mut a.oid0,
        &raw mut a.oid1
    )
);
request!(
    Reads {
        state: Ptr,
        read: u64,
        loaded: u64,
        index_scans: u64,
        probes: u64
    } | a,
    err | sift_ca_reads(
        a.state.cast(),
        &raw mut a.read,
        &raw mut a.loaded,
        &raw mut a.index_scans,
        &raw mut a.probes,
        err
    )
);
request!(
    Param {
        flag0: bool,
        flag1: bool,
        arg0: Ptr,
        arg1: Ptr,
        value0: u64
    } | a,
    err | sift_ca_param(
        &raw mut a.flag0,
        &raw mut a.flag1,
        a.arg0.cast(),
        a.arg1.cast(),
        &raw mut a.value0,
        err
    )
);
request!(
    Array {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32,
        oid1: u32
    } | a,
    err | sift_ca_array(
        &raw mut a.flag0,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        (&raw mut a.arg3).cast(),
        &raw mut a.index0,
        a.oid1,
        err
    )
);
request!(
    Restriction {
        flag0: bool,
        case_or_array: bool,
        case_when: bool,
        node: Ptr,
        clause: Ptr,
        arg2: Ptr,
        value: u64
    } | a,
    _err | sift_ca_restriction(
        &raw mut a.flag0,
        &raw mut a.case_or_array,
        &raw mut a.case_when,
        (&raw mut a.node).cast(),
        &raw mut a.clause,
        (&raw mut a.arg2).cast(),
        &raw mut a.value,
        a.flag0
    )
);
request!(
    Integer {
        number0: i64,
        value0: u64,
        oid1: u32
    } | a,
    err | sift_ca_integer(&raw mut a.number0, a.value0, a.oid1, err)
);
request!(
    AddVar {
        arg0: Ptr,
        arg1: Ptr,
        index0: i32,
        index1: i32
    } | a,
    err | sift_ca_add_var(
        a.arg0.cast(),
        a.arg1.cast(),
        &raw mut a.index0,
        &raw mut a.index1,
        err
    )
);
request!(
    Ranges {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        oid1: u32
    } | a,
    err | sift_ca_ranges(
        &raw mut a.flag0,
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        a.arg4.cast(),
        a.oid1,
        err
    )
);
request!(
    Session {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        flag4: bool,
        flag5: bool,
        arg0: Ptr,
        index0: i32
    } | a,
    err | sift_ca_session(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        &raw mut a.flag3,
        &raw mut a.flag4,
        &raw mut a.flag5,
        a.arg0.cast(),
        a.index0,
        err
    )
);
