use sift_abi::{SiftErrBuf, SiftStatus};

leaf_try!(ExplainPropertyText, |r| sift_pg_base::pg::server::ExplainPropertyText(r.label, r.value, r.state.cast()));
leaf_try!(ExecClearTuple, |r| {
    sift_pg_sys::pg::ExecClearTuple(r.arg0.cast());
});
leaf_try!(ExecDropSingleTupleTableSlot, |r| sift_pg_base::pg::server::ExecDropSingleTupleTableSlot(r.arg0));
leaf_try!(TuplesortPerformsort, |r| sift_pg_sys::pg::tuplesort_performsort(r.arg0));
leaf_try!(EndSort, |r| sift_pg_sys::pg::tuplesort_end(r.sort));
leaf_try!(ClauselistSelectivity, |r| r.cost0 = sift_pg_base::pg::server::clauselist_selectivity(
    r.arg0,
    r.arg1,
    sift_pg_base::sys::pg_relopt_relid(r.arg2.cast()) as i32,
    0,
    core::ptr::null_mut()
));
leaf_try!(ExplainPropertyInteger, |r| sift_pg_base::pg::server::ExplainPropertyInteger(
    r.arg1,
    core::ptr::null(),
    r.number0,
    r.arg0
));
leaf_try!(FreeExprContext, |r| sift_pg_base::pg::server::FreeExprContext(r.arg0, true));
leaf_try!(TableSlotCreate, |r| r.arg0 =
    sift_pg_base::pg::server::table_slot_create(r.arg0, core::ptr::null_mut()).cast());
leaf_try!(TuplesortGettupleslot, |r| r.flag0 =
    sift_pg_base::pg::server::tuplesort_gettupleslot(r.arg0, true, false, r.arg1, core::ptr::null_mut()));
leaf_try!(TuplesortPuttupleslot, |r| sift_pg_base::pg::server::tuplesort_puttupleslot(r.arg0, r.arg1));
leaf_try!(TuplestoreBeginHeap, |r| r.arg0 =
    sift_pg_base::pg::server::tuplestore_begin_heap(false, false, (sift_pg_base::pg::externs::work_mem / 2).max(64)));
leaf_try!(TuplestorePutvalues, |r| sift_pg_base::pg::server::tuplestore_putvalues(
    r.arg0,
    r.arg1,
    r.arg2.cast(),
    r.arg3
));
leaf_try!(ExecEndNode, |r| sift_pg_base::pg::server::ExecEndNode(r.arg0.cast()));
leaf_try!(ExplainPropertyUinteger, |r| sift_pg_base::pg::server::ExplainPropertyUInteger(
    r.arg1,
    core::ptr::null(),
    r.value0,
    r.arg0
));
leaf_try!(TuplestoreEnd, |r| sift_pg_base::pg::server::tuplestore_end(r.arg0));
