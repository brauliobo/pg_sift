use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_sys::pg;

leaf_try!(Analyze, |r| {
    r.flag0 = (*r.arg0.cast::<pg::ExplainState>()).analyze;
});

leaf_try!(ContainVolatileFunctions, |r| {
    let ri = &*r.arg0.cast::<pg::RestrictInfo>();
    r.flag0 = !(ri.pseudoconstant || ri.security_level > 0 || pg::contain_volatile_functions(ri.clause.cast()));
    r.arg0 = ri.clause.cast();
});

leaf_try!(CreateStandaloneExprContext, |r| {
    r.arg0 =
        if r.flag0 { pg::CreateStandaloneExprContext().cast() } else { pg::CreateExprContext(r.arg0.cast()).cast() };
});

leaf_try!(CustomPs, |r| {
    (*r.arg0.cast::<pg::CustomScanState>()).custom_ps = r.arg1.cast();
});

leaf_try!(EcxtScantuple, |r| {
    (*r.arg0.cast::<pg::ExprContext>()).ecxt_scantuple = r.arg1.cast();
});

leaf_try!(ExecCopySlot, |r| {
    let dst = r.arg0.cast::<pg::TupleTableSlot>();
    let src = r.arg1.cast::<pg::TupleTableSlot>();
    pg::ExecCopySlot(dst, src);
    if r.flag0 {
        (*dst).tts_tid = (*src).tts_tid;
    }
});

leaf_try!(ExecEvalExprSwitchContext, |r| {
    let ec = if !r.arg1.is_null() { r.arg1.cast() } else { (*r.arg2.cast::<pg::PlanState>()).ps_ExprContext };
    r.value0 = pg::ExecEvalExprSwitchContext(r.arg0.cast(), ec, &raw mut r.flag0) as u64;
});

leaf_try!(ExecGetResultType, |r| {
    let td = pg::ExecGetResultType(r.arg0.cast());
    r.arg0 = td.cast();
    r.index1 = if td.is_null() { 0 } else { (*td).natts };
});

leaf_try!(ExecInitExpr, |r| {
    r.arg0 = pg::ExecInitExpr(r.arg0.cast(), r.arg1.cast()).cast();
});

leaf_try!(ExecProcNode, |r| {
    let ps = r.arg0.cast::<pg::PlanState>();
    let slot = (*ps).ExecProcNode.map_or(ptr::null_mut(), |f| f(ps));
    r.arg0 = slot.cast();
    r.flag0 = slot.is_null() || (u32::from((*slot).tts_flags) & pg::TTS_FLAG_EMPTY as u32) != 0;
});

leaf_try!(ExecReScan, |r| {
    pg::ExecReScan(r.arg0.cast());
});

leaf_try!(ExecStoreAllNullTuple, |r| {
    r.arg0 = pg::ExecStoreAllNullTuple(r.arg0.cast()).cast();
});

leaf_try!(ExecStoreVirtualTuple, |r| {
    r.arg0 = pg::ExecStoreVirtualTuple(r.arg0.cast()).cast();
});

leaf_try!(FreeTupleDesc, |r| {
    pg::FreeTupleDesc(r.arg0.cast());
});

leaf_try!(MakeSingleTupleTableSlot, |r| {
    let ops = if r.flag0 { &raw const pg::TTSOpsMinimalTuple } else { &raw const pg::TTSOpsVirtual };
    r.arg0 = pg::MakeSingleTupleTableSlot(r.arg0.cast(), ops).cast();
});

leaf_try!(Min, |r| {
    let root = r.arg0.cast::<pg::PlannerInfo>();
    let rel = r.arg1.cast::<pg::RelOptInfo>();
    let ix = r.arg2.cast::<pg::IndexOptInfo>();
    let rel_pages = f64::from((*rel).pages);
    let ix_pages = f64::from((*ix).pages);
    let total = ((*root).total_table_pages + ix_pages).max(1.0);
    let blk = rel_pages.min(total) as u32;
    r.cost0 = pg::index_pages_fetched(r.cost0, blk, ix_pages, root).min(rel_pages.max(1.0));
    pg::get_tablespace_page_costs((*rel).reltablespace, &raw mut r.cost1, ptr::null_mut());
});

leaf_try!(PathkeySortop, |r| {
    let pk = r.arg2.cast::<pg::PathKey>();
    let ec = (*pk).pk_eclass;
    let mut only: *mut pg::EquivalenceMember = ptr::null_mut();
    if !(*ec).ec_has_volatile {
        for em in sift_pg_base::pg::ast::list_iter_ptr::<pg::EquivalenceMember>((*ec).ec_members.cast()) {
            if (*em).em_is_child {
                continue;
            }
            if !only.is_null() {
                only = ptr::null_mut();
                break;
            }
            only = em;
        }
    }
    r.flag0 = !only.is_null();
    if !only.is_null() {
        let rl = r.arg1.cast::<pg::RelOptInfo>();
        let root = r.arg0.cast::<pg::PlannerInfo>();
        r.arg0 = if (*rl).reloptkind == pg::RelOptKind::RELOPT_OTHER_MEMBER_REL {
            let top = pg::bms_singleton_member((*rl).top_parent_relids);
            let parent = pg::find_base_rel(root, top);
            pg::adjust_appendrel_attrs_multilevel(root, (*only).em_expr.cast(), rl, parent).cast()
        } else {
            (*only).em_expr.cast()
        };
        r.oid0 = (*ec).ec_collation;
        r.oid1 = sift_pg_sys::version::pathkey_sortop(pk, (*only).em_datatype);
        r.oid2 = (*pk).pk_opfamily;
        r.index0 = (*rl).relid as i32;
        r.flag0 = true;
        r.flag1 = sift_pg_sys::version::pathkey_descending(pk);
        r.flag2 = (*pk).pk_nulls_first;
        r.arg1 = ptr::null_mut();
        r.arg2 = ptr::null_mut();
    }
});

leaf_try!(PlannerRtFetch, |r| {
    if r.flag0 {
        r.arg0 = (*r.arg2.cast::<pg::IndexOptInfo>()).indpred.cast();
        r.arg1 = ptr::null_mut();
        r.arg2 = ptr::null_mut();
        r.arg3 = ptr::null_mut();
        r.index0 = 0;
        r.oid0 = 0;
    } else {
        let rl = r.arg1.cast::<pg::RelOptInfo>();
        let root = r.arg0.cast::<pg::PlannerInfo>();
        let rtes =
            sift_pg_base::guard::opt_slice((*root).simple_rte_array, (*root).simple_rel_array_size.max(0) as usize);
        let rte = rtes[(*rl).relid as usize];
        r.oid0 = (*rte).relid;
        r.index0 = (*rl).relid as i32;
        r.arg0 = ptr::null_mut();
        r.arg2 = (*(*rl).reltarget).exprs.cast();
        r.arg3 = (*rl).baserestrictinfo.cast();
    }
    r.flag0 = false;
});

leaf_try!(ResetExprContext, |r| {
    pg::ResetExprContext(r.arg0.cast());
});

leaf_try!(SlotGetallattrs, |r| {
    let s = r.arg0.cast::<pg::TupleTableSlot>();
    pg::slot_getsomeattrs(s, (*(*s).tts_tupleDescriptor).natts);
});

leaf_try!(SlotGetattr, |r| {
    let s = r.arg0.cast::<pg::TupleTableSlot>();
    r.value0 = pg::slot_getattr(s, r.index1, &mut r.flag0) as u64;
    r.arg1 = (*s).tts_tupleDescriptor.cast();
});

leaf_try!(TtsValues, |r| {
    let s = r.arg0.cast::<pg::TupleTableSlot>();
    r.arg0 = (*s).tts_values.cast();
    r.arg1 = (*s).tts_isnull;
    r.arg2 = (*s).tts_tupleDescriptor.cast();
    r.index0 = (*(*s).tts_tupleDescriptor).natts;
});

leaf_try!(TuplesortBeginHeap, |r| {
    let mem = if r.index2 > 0 { r.index2 } else { pg::work_mem };
    r.arg0 = pg::tuplesort_begin_heap(
        r.arg0.cast(),
        r.index1,
        r.arg1,
        r.arg2,
        r.arg3,
        r.arg4,
        mem,
        ptr::null_mut(),
        pg::TUPLESORT_ALLOWBOUNDED,
    )
    .cast();
});

leaf_try!(TuplestoreGettupleslot, |r| {
    r.flag0 = pg::tuplestore_gettupleslot(r.arg0.cast(), true, false, r.arg1.cast());
});
