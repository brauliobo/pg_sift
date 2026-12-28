use crate::plan::node::ca::*;
unsafe extern "C" {
    pub(super) fn sift_ca_numeric(
        arg0: *mut sift_abi::PgNode,
        index0: i32,
        value0: *mut u64,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_raw_size(value0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ca_image_hash(
        flag0: bool,
        index0: i32,
        value0: *mut u64,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_image_eq(
        flag0: bool,
        index0: i32,
        value0: *mut u64,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_text(
        arg0: *mut *mut sift_abi::PgNode,
        value0: u64,
        oid0: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_serialize(
        flag0: bool,
        arg0: *mut *mut sift_abi::PgNode,
        index0: i32,
        value0: *mut u64,
        oid0: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_type(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        index0: *mut i32,
        value0: *mut u64,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_sort_support(
        arg0: *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        oid1: u32,
        oid2: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_tell(
        num0: *mut i64,
        arg0: *mut sift_abi::PgNode,
        index0: *mut i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_compare(
        arg0: *mut sift_abi::PgNode,
        index0: *mut i32,
        value0: u64,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_read(
        flag0: bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_seek(
        num0: i64,
        arg0: *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_indexes(
        arg0: *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_desc_equal(
        flag0: *mut bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_catalogs(
        index0: *mut i32,
        index1: *mut i32,
        index2: *mut i32,
        index3: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: *mut u32,
        oid4: *mut u32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_covers(
        flag0: *mut bool,
        arg0: *mut sift_abi::PgNode,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_relation(
        flag0: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_locator(
        flag0: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        oid0: u32,
        oid1: u32,
        oid2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_procedure(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        flag4: bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        arg3: *mut sift_abi::PgNode,
        index0: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: u32,
        oid4: u32,
        input_b2: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_index(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        arg0: *mut sift_abi::PgNode,
        index0: *mut i32,
        index1: *mut i32,
        index2: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        input_b4: bool,
        input_w1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_attribute(
        flag0: *mut bool,
        index0: i32,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_column(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        index0: i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: *mut u32,
        oid4: *mut u32,
        input_w2: u32,
        input_w3: u32,
        input_w4: u32,
        input_w5: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_explain(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
    ) -> SiftStatus;
    pub(super) fn sift_ca_budgets(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        flag4: *mut bool,
        cost0: *mut f64,
        cost1: *mut f64,
        cost2: *mut f64,
        cost3: *mut f64,
        index0: *mut i32,
        index1: *mut i32,
        value0: *mut u64,
        value1: *mut u64,
        value2: *mut u64,
        value3: *mut u64,
        value4: *mut u64,
        value5: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ca_pacer(
        flag0: *mut bool,
        flag1: bool,
        num0: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_stats(arg0: *mut sift_abi::PgNode) -> SiftStatus;
    pub(super) fn sift_ca_phase(index0: i32, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ca_deparse(
        flag0: bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_context(
        flag0: bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_rewrite(
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        oid1: u32,
        oid2: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_cut(
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_step(
        flag0: bool,
        num0: *mut i64,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_walk(
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        value0: *mut u64,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_alias(
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        index0: i32,
        oid0: *mut u32,
        oid1: *mut u32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_reads(
        arg0: *mut sift_abi::PgNode,
        value0: *mut u64,
        value1: *mut u64,
        value2: *mut u64,
        value3: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_param(
        flag0: *mut bool,
        flag1: *mut bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_array(
        flag0: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_restriction(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        value0: *mut u64,
        input_b0: bool,
    ) -> SiftStatus;
    pub(super) fn sift_ca_integer(
        num0: *mut i64,
        value0: u64,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_add_var(
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        index0: *mut i32,
        index1: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_ranges(
        flag0: *mut bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        arg3: *mut sift_abi::PgNode,
        arg4: *mut sift_abi::PgNode,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_session(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        flag4: *mut bool,
        flag5: *mut bool,
        input_p0: *mut sift_abi::PgNode,
        input_s0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_planstate(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        flag4: *mut bool,
        cost0: *mut f64,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        arg5: *mut *mut sift_abi::PgNode,
        arg6: *mut *mut sift_abi::PgNode,
        arg7: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_children(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        arg5: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        input_p6: *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_predicate(
        flag0: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        arg5: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        index1: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_attr(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        arg0: *mut sift_abi::PgNode,
        index0: *mut i32,
        index1: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: *mut u32,
        oid4: *mut u32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_plan(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        arg5: *mut *mut sift_abi::PgNode,
        arg6: *mut *mut sift_abi::PgNode,
        arg7: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        input_p1: *mut sift_abi::PgNode,
    ) -> SiftStatus;
    pub(super) fn sift_ca_join(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        flag3: *mut bool,
        flag4: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        arg5: *mut *mut sift_abi::PgNode,
        arg6: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        index1: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: *mut u32,
        oid4: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_ordering(
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        input_b0: bool,
    ) -> SiftStatus;
    pub(super) fn sift_ca_target(
        flag0: *mut bool,
        arg0: *mut sift_abi::PgNode,
        index1: i32,
        oid0: *mut u32,
        oid1: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_statement(
        flag0: *mut bool,
        flag1: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        arg5: *mut *mut sift_abi::PgNode,
        arg6: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        oid1: u32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_append(
        flag0: *mut bool,
        flag1: *mut bool,
        flag2: *mut bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        input_p0: *mut sift_abi::PgNode,
        input_p3: *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_register(
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_aggref(
        flag0: bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        arg3: *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        index0: i32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_list(
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        index0: i32,
        index1: i32,
        oid1: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_custom(
        flag0: bool,
        flag1: bool,
        flag2: *mut bool,
        flag3: bool,
        flag4: bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        input_p0: *mut sift_abi::PgNode,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_change_var(
        arg0: *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_members(
        flag0: bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        index0: i32,
        index1: *mut i32,
    ) -> SiftStatus;
    pub(super) fn sift_ca_window(
        win: *const sift_abi::PgNode,
        filter: *mut *mut sift_abi::PgNode,
        function: *mut u32,
        ty: *mut u32,
        collation: *mut u32,
        input_collation: *mut u32,
        location: *mut i32,
        star: *mut bool,
    ) -> SiftStatus;
    pub(super) fn sift_ca_list_number(
        items: *const sift_abi::PgNode,
        index: i32,
        oid: bool,
        value: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ca_quals(
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        arg5: *mut *mut sift_abi::PgNode,
        arg6: *mut *mut sift_abi::PgNode,
        input_b0: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_expression(
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_eval(
        flag0: *mut bool,
        arg0: *mut sift_abi::PgNode,
        arg1: *mut sift_abi::PgNode,
        arg2: *mut sift_abi::PgNode,
        arg3: *mut sift_abi::PgNode,
        arg4: *mut *mut sift_abi::PgNode,
        index0: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ca_gen_info(
        flag0: *mut bool,
        flag1: bool,
        arg0: *mut *mut sift_abi::PgNode,
        arg1: *mut *mut sift_abi::PgNode,
        arg2: *mut *mut sift_abi::PgNode,
        arg3: *mut *mut sift_abi::PgNode,
        index0: *mut i32,
        index1: *mut i32,
        oid0: *mut u32,
        oid1: *mut u32,
        oid2: *mut u32,
        oid3: *mut u32,
        oid4: *mut u32,
        oid5: *mut u32,
        input_p0: *mut sift_abi::PgNode,
    ) -> SiftStatus;
}
