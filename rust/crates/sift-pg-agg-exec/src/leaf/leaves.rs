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

        match (LeafOp::from_raw(op), *u0) {
            (Some(LeafOp::FirstInit), _) => sift_pg_first_init(*p0, *p1, *p2, p3, err),
            (Some(LeafOp::FirstPassNew), _) => {
                sift_pg_first_pass_new(*p0, *p1, *p2, p3, p4, *u0, *u1, err)
            }
            (Some(LeafOp::FirstRowHash), _) => sift_pg_first_row_hash(*i0, *p0, *p1, *p2, u0, err),
            (Some(LeafOp::FirstBeforeHeld), _) => sift_pg_first_before_held(*p0, *p1, *p2, u0, err),
            (Some(LeafOp::FirstSortOffer), _) => sift_pg_first_sort_offer(*i0, *p0, *p1, *p2, err),
            (Some(LeafOp::FirstSortNext), _) => {
                sift_pg_first_sort_next(*p0, *p1, *p2, *p3, *p4, *p5, *u0, u1, err)
            }
            (Some(LeafOp::GtopkInit), _) => sift_pg_gtopk_init(*i0, i1, *p0, *p1, *p2, p3, err),
            (Some(LeafOp::GtopkRow), _) => {
                sift_pg_gtopk_row(*p0, *p1, *p2, *p3, *p4, *p5, *u0, u1, err)
            }
            (Some(LeafOp::GtopkSort), 0) => {
                sift_pg_gtopk_sort_init(*i0, *p0, *p1, *p2, p3, p4, p5, *u1, *u2, err)
            }
            (Some(LeafOp::RowsInit), _) => {
                sift_pg_rows_init(*p0, *p1, *p2, p3, p4, p5, p6, p7, *u0, *u1, u2, u3, u4, err)
            }
            (Some(LeafOp::PsInitDatumCol), _) => {
                sift_pg_ps_init_datum_col(i0, *p0, p1, *u0, u1, err)
            }
            (Some(LeafOp::GtopkCmp), _) => {
                sift_pg_gtopk_cmp(*i0, i1, *p0, *p1, *p2, *u0, *u1, *u2, *u3, *u4, err)
            }
            (Some(LeafOp::ThInit), _) => sift_pg_th_init(*p0, *p1, *p2, *p3, *p4, err),
            (Some(LeafOp::ThEvalSpine), _) => {
                sift_pg_th_eval_spine(*p0, *p1, p2, u0, u1, u2, u3, err)
            }
            (Some(LeafOp::ThEq), 1) => sift_pg_th_eq_probe(*p0, *p1, u1, err),
            (Some(LeafOp::ThProbeEval), _) => sift_pg_th_probe_eval(*p0, *p1, u0, err),
            (Some(LeafOp::ThSpillRow), _) => sift_pg_th_spill_row(*p0, *p1, err),
            (Some(LeafOp::ThPutCell), _) => sift_pg_th_put_cell(*p0, *p1, err),
            (Some(LeafOp::PutDatumByref), _) => sift_pg_put_datum_byref(*i0, *p0, *u0, err),
            (Some(LeafOp::RwFifoOp), _) => {
                sift_pg_rw_fifo(*p0, *p1, *p2, *p3, *p4, p5, *u0, u1, err)
            }
            (Some(LeafOp::VetOp), 3..) => sift_pg_vet_fetch(*p0, *u0, *u1, u2, u3, err),
            (Some(LeafOp::GpuOp), _) => sift_pg_gpu(*i0, *u1, err),
            (Some(LeafOp::WinCb), _) => sift_pg_win_cb(*u1, *u2, *u3, *u4, u5, err),
            (Some(LeafOp::DistCallbackOp), 0) => sift_pg_dist_callback_sum(*p0, *p1, *u1, err),
            (Some(LeafOp::MemOp), _) => sift_pg_mem(*p0, *u0, *u1, err),
            (Some(LeafOp::ThSaveRow), _) => sift_pg_th_save_row(*p0, *p1, *p2, *u0, err),
            (Some(LeafOp::ThRestoreRow), _) => sift_pg_th_restore_row(*p0, *p1, *u0, err),
            (Some(LeafOp::FirstSameHeld), _) => {
                sift_pg_first_same_held(*p0, *p1, *p2, *p3, u0, err)
            }
            (Some(LeafOp::FirstTstoreGet), _) => sift_pg_first_tstore_get(*p0, *p1, p2, u0, err),
            (Some(LeafOp::GtopkSort), 1) => sift_pg_gtopk_sort_put(*i0, *p0, *p1, *p2, *p3, err),
            (Some(LeafOp::GtopkSort), _) => sift_pg_gtopk_sort_get(*p0, *p1, p2, p3, err),
            (Some(LeafOp::TopkHaving), _) => {
                sift_pg_topk_having(*i0, *p0, *p1, *p2, *p3, *p4, u0, err)
            }
            (Some(LeafOp::RowsBsort), 0) => sift_pg_rows_bsort_put(*i0, *p0, *p1, *p2, *p3, err),
            (Some(LeafOp::RowsBsort), 1) => sift_pg_rows_bsort_finish(*p0, err),
            (Some(LeafOp::RowsBsort), 2) => {
                sift_pg_rows_bsort_get(*i0, *p0, *p1, *p2, *p3, u1, err)
            }
            (Some(LeafOp::RowsBsort), _) => sift_pg_rows_bsort_skip(*i0, *p0, err),
            (Some(LeafOp::RowsDatum), 0) => sift_pg_rows_datum_text(*p0, *p1, *u1, u2, err),
            (Some(LeafOp::RowsDatum), _) => {
                sift_pg_rows_datum_key(*i0, *p0, *p1, *p2, *u1, *u2, u3, u4, err)
            }
            (Some(LeafOp::ThEq), 0) => sift_pg_th_eq_spine(*p0, *p1, *p2, u1, err),
            (Some(LeafOp::ThEq), _) => sift_pg_th_eq_match(*p0, *p1, u1, err),
            (Some(LeafOp::TfPutStrview), _) => sift_pg_tf_put_strview(*p0, *u0, *u1, err),
            (Some(LeafOp::TfEvalExpr), _) => {
                sift_pg_tf_eval_expr(*p0, *p1, *p2, *p3, *u0, u1, u2, err)
            }
            (Some(LeafOp::TfSlotGetattr), _) => sift_pg_tf_slot_getattr(*i0, *p0, u0, u1, err),
            (Some(LeafOp::McxtCreate), _) => sift_pg_mcxt_create(*i0, i1, *p0, p1, p2, err),
            (Some(LeafOp::ExecProcNode), _) => sift_pg_exec_proc_node(*p0, p1, err),
            (Some(LeafOp::FusedOp), 0) => sift_pg_fused_create(*p0, p1, *u1, err),
            (Some(LeafOp::FusedOp), 1) => sift_pg_fused_add(*p0, *p1, *p2, *p3, *u1, u2, err),
            (Some(LeafOp::FusedOp), 2) => sift_pg_fused_each(*p0, *p1, *p2, *u1, err),
            (Some(LeafOp::FusedOp), _) => sift_pg_fused_drain(*p0, *p1, *p2, err),
            (Some(LeafOp::HbytesOp), 0) => sift_pg_hbytes_init(*p0, err),
            (Some(LeafOp::HbytesOp), 1) => sift_pg_hbytes_init_context(*p0, *p1, err),
            (Some(LeafOp::HbytesOp), 2) => sift_pg_hbytes_free(*p0, err),
            (Some(LeafOp::HbytesOp), 3) => sift_pg_hbytes_put(*p0, *p1, *u1, err),
            (Some(LeafOp::HbytesOp), 4) => sift_pg_hbytes_byte(*p0, *u1, err),
            (Some(LeafOp::HbytesOp), 5) => sift_pg_hbytes_zero(*p0, *u1, err),
            (Some(LeafOp::HbytesOp), _) => sift_pg_hbytes_align(*p0, err),
            (Some(LeafOp::CellsEnter), _) => {
                sift_pg_cells_enter(*p0, *p1, p2, *p3, p4, *u0, *u1, err)
            }
            (Some(LeafOp::RwInitSlot), _) => sift_pg_rw_init_slot(*p0, *p1, p2, *u0, err),
            (Some(LeafOp::RwSortOp), 0) => sift_pg_rw_sort_begin(*i0, *p0, p1, err),
            (Some(LeafOp::RwSortOp), 1) => sift_pg_rw_sort_put(*p0, *p1, *u1, err),
            (Some(LeafOp::RwSortOp), _) => sift_pg_rw_sort_get(*p0, p1, err),
            (Some(LeafOp::VetOp), _) => sift_pg_vet(*p0, *u1, u2, err),
            (Some(LeafOp::GroupDatumOp), _) => sift_pg_group_datum(*p0, *p1, *p2, u2, u3, err),
            (Some(LeafOp::DistCallbackOp), _) => {
                sift_pg_dist_callback(*p0, *p1, *p2, *u1, *u2, err)
            }
            _ => unreachable!(),
        }
    }
}
