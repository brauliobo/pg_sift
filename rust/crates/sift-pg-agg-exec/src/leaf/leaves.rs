use super::*;
unsafe extern "C" {
    fn sift_pg_first_init(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_first_pass_new(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut *mut c_void,
        ptr4: *mut *mut c_void,
        value0: u64,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_first_row_hash(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_first_before_held(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_first_sort_offer(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_first_sort_next(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        ptr4: *mut c_void,
        ptr5: *mut c_void,
        value0: u64,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_gtopk_init(
        num0: i64,
        num1: *mut i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_gtopk_row(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        ptr4: *mut c_void,
        ptr5: *mut c_void,
        value0: u64,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_gtopk_sort_init(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut *mut c_void,
        ptr4: *mut *mut c_void,
        ptr5: *mut *mut c_void,
        value1: u64,
        value2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rows_init(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut *mut c_void,
        ptr4: *mut *mut c_void,
        ptr5: *mut *mut c_void,
        ptr6: *mut *mut c_void,
        ptr7: *mut *mut c_void,
        value0: u64,
        value1: u64,
        value2: *mut u64,
        value3: *mut u64,
        value4: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_ps_init_datum_col(
        num0: *mut i64,
        ptr0: *mut c_void,
        ptr1: *mut *mut c_void,
        value0: u64,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_gtopk_cmp(
        num0: i64,
        num1: *mut i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value0: u64,
        value1: u64,
        value2: u64,
        value3: u64,
        value4: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_init(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        ptr4: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_eval_spine(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut *mut c_void,
        value0: *mut u64,
        value1: *mut u64,
        value2: *mut u64,
        value3: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_eq_probe(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_probe_eval(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_spill_row(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_put_cell(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_put_datum_byref(
        num0: i64,
        ptr0: *mut c_void,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rw_fifo(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        ptr4: *mut c_void,
        ptr5: *mut *mut c_void,
        value0: u64,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_vet_fetch(
        ptr0: *mut c_void,
        value0: u64,
        value1: u64,
        value2: *mut u64,
        value3: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_gpu(num0: i64, value1: u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_win_cb(
        value1: u64,
        value2: u64,
        value3: u64,
        value4: u64,
        value5: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_dist_callback_sum(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_mem(ptr0: *mut c_void, value0: u64, value1: u64, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_pg_th_save_row(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_restore_row(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_first_same_held(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_first_tstore_get(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_gtopk_sort_put(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_gtopk_sort_get(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut *mut c_void,
        ptr3: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_topk_having(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        ptr4: *mut c_void,
        value0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rows_bsort_put(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rows_bsort_finish(ptr0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_rows_bsort_get(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rows_bsort_skip(num0: i64, ptr0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_rows_datum_text(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        value1: u64,
        value2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rows_datum_key(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value1: u64,
        value2: u64,
        value3: *mut u64,
        value4: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_eq_spine(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_th_eq_match(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_tf_put_strview(
        ptr0: *mut c_void,
        value0: u64,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_tf_eval_expr(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        value0: u64,
        value1: *mut u64,
        value2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_tf_slot_getattr(
        num0: i64,
        ptr0: *mut c_void,
        value0: *mut u64,
        value1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_mcxt_create(
        num0: i64,
        num1: *mut i64,
        ptr0: *mut c_void,
        ptr1: *mut *mut c_void,
        ptr2: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_exec_proc_node(
        ptr0: *mut c_void,
        ptr1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_fused_create(
        ptr0: *mut c_void,
        ptr1: *mut *mut c_void,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_fused_add(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        ptr3: *mut c_void,
        value1: u64,
        value2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_fused_each(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_fused_drain(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_hbytes_init(ptr0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_hbytes_init_context(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_hbytes_free(ptr0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_hbytes_put(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_hbytes_byte(ptr0: *mut c_void, value1: u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_hbytes_zero(ptr0: *mut c_void, value1: u64, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_hbytes_align(ptr0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_pg_cells_enter(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut *mut c_void,
        ptr3: *mut c_void,
        ptr4: *mut *mut c_void,
        value0: u64,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rw_init_slot(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut *mut c_void,
        value0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rw_sort_begin(
        num0: i64,
        ptr0: *mut c_void,
        ptr1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rw_sort_put(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        value1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_rw_sort_get(
        ptr0: *mut c_void,
        ptr1: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_vet(
        ptr0: *mut c_void,
        value1: u64,
        value2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_group_datum(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value2: *mut u64,
        value3: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_pg_dist_callback(
        ptr0: *mut c_void,
        ptr1: *mut c_void,
        ptr2: *mut c_void,
        value1: u64,
        value2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
#[inline]
pub(super) unsafe fn run(op: u32, a: &mut SiftAggLeafArgs, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let [p0, p1, p2, p3, p4, p5, p6, p7, ..] = &mut a.p;
        let [u0, u1, u2, u3, u4, u5, ..] = &mut a.u;
        let [i0, i1, ..] = &mut a.i;

        match (op, *u0) {
            (LOP_FIRST_INIT, _) => sift_pg_first_init(*p0, *p1, *p2, p3, err),
            (LOP_FIRST_PASS_NEW, _) => sift_pg_first_pass_new(*p0, *p1, *p2, p3, p4, *u0, *u1, err),
            (LOP_FIRST_ROW_HASH, _) => sift_pg_first_row_hash(*i0, *p0, *p1, *p2, u0, err),
            (LOP_FIRST_BEFORE_HELD, _) => sift_pg_first_before_held(*p0, *p1, *p2, u0, err),
            (LOP_FIRST_SORT_OFFER, _) => sift_pg_first_sort_offer(*i0, *p0, *p1, *p2, err),
            (LOP_FIRST_SORT_NEXT, _) => {
                sift_pg_first_sort_next(*p0, *p1, *p2, *p3, *p4, *p5, *u0, u1, err)
            }
            (LOP_GTOPK_INIT, _) => sift_pg_gtopk_init(*i0, i1, *p0, *p1, *p2, p3, err),
            (LOP_GTOPK_ROW, _) => sift_pg_gtopk_row(*p0, *p1, *p2, *p3, *p4, *p5, *u0, u1, err),
            (LOP_GTOPK_SORT, 0) => {
                sift_pg_gtopk_sort_init(*i0, *p0, *p1, *p2, p3, p4, p5, *u1, *u2, err)
            }
            (LOP_ROWS_INIT, _) => {
                sift_pg_rows_init(*p0, *p1, *p2, p3, p4, p5, p6, p7, *u0, *u1, u2, u3, u4, err)
            }
            (LOP_PS_INIT_DATUM_COL, _) => sift_pg_ps_init_datum_col(i0, *p0, p1, *u0, u1, err),
            (LOP_GTOPK_CMP, _) => {
                sift_pg_gtopk_cmp(*i0, i1, *p0, *p1, *p2, *u0, *u1, *u2, *u3, *u4, err)
            }
            (LOP_TH_INIT, _) => sift_pg_th_init(*p0, *p1, *p2, *p3, *p4, err),
            (LOP_TH_EVAL_SPINE, _) => sift_pg_th_eval_spine(*p0, *p1, p2, u0, u1, u2, u3, err),
            (LOP_TH_EQ, 1) => sift_pg_th_eq_probe(*p0, *p1, u1, err),
            (LOP_TH_PROBE_EVAL, _) => sift_pg_th_probe_eval(*p0, *p1, u0, err),
            (LOP_TH_SPILL_ROW, _) => sift_pg_th_spill_row(*p0, *p1, err),
            (LOP_TH_PUT_CELL, _) => sift_pg_th_put_cell(*p0, *p1, err),
            (LOP_PUT_DATUM_BYREF, _) => sift_pg_put_datum_byref(*i0, *p0, *u0, err),
            (LOP_RW_FIFO_OP, _) => sift_pg_rw_fifo(*p0, *p1, *p2, *p3, *p4, p5, *u0, u1, err),
            (LOP_VET_OP, 3..) => sift_pg_vet_fetch(*p0, *u0, *u1, u2, u3, err),
            (LOP_GPU_OP, _) => sift_pg_gpu(*i0, *u1, err),
            (LOP_WIN_CB, _) => sift_pg_win_cb(*u1, *u2, *u3, *u4, u5, err),
            (LOP_DIST_CALLBACK_OP, 0) => sift_pg_dist_callback_sum(*p0, *p1, *u1, err),
            (LOP_MEM_OP, _) => sift_pg_mem(*p0, *u0, *u1, err),
            (LOP_TH_SAVE_ROW, _) => sift_pg_th_save_row(*p0, *p1, *p2, *u0, err),
            (LOP_TH_RESTORE_ROW, _) => sift_pg_th_restore_row(*p0, *p1, *u0, err),
            (LOP_FIRST_SAME_HELD, _) => sift_pg_first_same_held(*p0, *p1, *p2, *p3, u0, err),
            (LOP_FIRST_TSTORE_GET, _) => sift_pg_first_tstore_get(*p0, *p1, p2, u0, err),
            (LOP_GTOPK_SORT, 1) => sift_pg_gtopk_sort_put(*i0, *p0, *p1, *p2, *p3, err),
            (LOP_GTOPK_SORT, _) => sift_pg_gtopk_sort_get(*p0, *p1, p2, p3, err),
            (LOP_TOPK_HAVING, _) => sift_pg_topk_having(*i0, *p0, *p1, *p2, *p3, *p4, u0, err),
            (LOP_ROWS_BSORT, 0) => sift_pg_rows_bsort_put(*i0, *p0, *p1, *p2, *p3, err),
            (LOP_ROWS_BSORT, 1) => sift_pg_rows_bsort_finish(*p0, err),
            (LOP_ROWS_BSORT, 2) => sift_pg_rows_bsort_get(*i0, *p0, *p1, *p2, *p3, u1, err),
            (LOP_ROWS_BSORT, _) => sift_pg_rows_bsort_skip(*i0, *p0, err),
            (LOP_ROWS_DATUM, 0) => sift_pg_rows_datum_text(*p0, *p1, *u1, u2, err),
            (LOP_ROWS_DATUM, _) => {
                sift_pg_rows_datum_key(*i0, *p0, *p1, *p2, *u1, *u2, u3, u4, err)
            }
            (LOP_TH_EQ, 0) => sift_pg_th_eq_spine(*p0, *p1, *p2, u1, err),
            (LOP_TH_EQ, _) => sift_pg_th_eq_match(*p0, *p1, u1, err),
            (LOP_TF_PUT_STRVIEW, _) => sift_pg_tf_put_strview(*p0, *u0, *u1, err),
            (LOP_TF_EVAL_EXPR, _) => sift_pg_tf_eval_expr(*p0, *p1, *p2, *p3, *u0, u1, u2, err),
            (LOP_TF_SLOT_GETATTR, _) => sift_pg_tf_slot_getattr(*i0, *p0, u0, u1, err),
            (LOP_MCXT_CREATE, _) => sift_pg_mcxt_create(*i0, i1, *p0, p1, p2, err),
            (LOP_EXEC_PROC_NODE, _) => sift_pg_exec_proc_node(*p0, p1, err),
            (LOP_FUSED_OP, 0) => sift_pg_fused_create(*p0, p1, *u1, err),
            (LOP_FUSED_OP, 1) => sift_pg_fused_add(*p0, *p1, *p2, *p3, *u1, u2, err),
            (LOP_FUSED_OP, 2) => sift_pg_fused_each(*p0, *p1, *p2, *u1, err),
            (LOP_FUSED_OP, _) => sift_pg_fused_drain(*p0, *p1, *p2, err),
            (LOP_HBYTES_OP, 0) => sift_pg_hbytes_init(*p0, err),
            (LOP_HBYTES_OP, 1) => sift_pg_hbytes_init_context(*p0, *p1, err),
            (LOP_HBYTES_OP, 2) => sift_pg_hbytes_free(*p0, err),
            (LOP_HBYTES_OP, 3) => sift_pg_hbytes_put(*p0, *p1, *u1, err),
            (LOP_HBYTES_OP, 4) => sift_pg_hbytes_byte(*p0, *u1, err),
            (LOP_HBYTES_OP, 5) => sift_pg_hbytes_zero(*p0, *u1, err),
            (LOP_HBYTES_OP, _) => sift_pg_hbytes_align(*p0, err),
            (LOP_CELLS_ENTER, _) => sift_pg_cells_enter(*p0, *p1, p2, *p3, p4, *u0, *u1, err),
            (LOP_RW_INIT_SLOT, _) => sift_pg_rw_init_slot(*p0, *p1, p2, *u0, err),
            (LOP_RW_SORT_OP, 0) => sift_pg_rw_sort_begin(*i0, *p0, p1, err),
            (LOP_RW_SORT_OP, 1) => sift_pg_rw_sort_put(*p0, *p1, *u1, err),
            (LOP_RW_SORT_OP, _) => sift_pg_rw_sort_get(*p0, p1, err),
            (LOP_VET_OP, _) => sift_pg_vet(*p0, *u1, u2, err),
            (LOP_GROUP_DATUM_OP, _) => sift_pg_group_datum(*p0, *p1, *p2, u2, u3, err),
            (LOP_DIST_CALLBACK_OP, _) => sift_pg_dist_callback(*p0, *p1, *p2, *u1, *u2, err),
            _ => unreachable!(),
        }
    }
}
