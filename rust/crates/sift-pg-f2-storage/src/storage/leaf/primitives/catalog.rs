use core::ffi::c_void;
use sift_abi::{HostMemCtx, HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{externs, list_nth_oid, server};
use sift_pg_base::sys;

sift_pg_base::pg_status! {
    pub fn sift_pg_f2agg_mem_allocset_exact_create(p_0: *mut *mut HostMemCtx, p_1: *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_list_append_unique_ptr(p_0: *mut *mut PgList, p_1: *mut c_void);
    pub fn sift_pg_f2agg_pstrdup(p_0: *mut *mut core::ffi::c_char);
    pub fn sift_pg_f2agg_try_index_open_nowait(p_0: *mut *mut c_void, w_1: u32, s_0: i32, b_0: *mut bool);
    pub fn sift_pg_f2agg_relid_relam(w_0: *mut u32, w_1: u32);
}
sift_pg_base::pg_try_status_fns! {
    pub sift_pg_f2agg_table_close(p_0: *mut HostRel, s_0: i32) => externs::table_close(p_0, s_0);
    pub sift_pg_f2agg_index_close(p_0: *mut HostRel, s_0: i32) => externs::index_close(p_0, s_0);
    pub sift_pg_f2agg_relation_close(p_0: *mut HostRel, s_0: i32) => externs::relation_close(p_0, s_0);
}

use sift_pg_sys::pg::makeNullConst;

use sift_pg_base::pg::{McxtOps, McxtRef};

leaf_try!(Lappend, |r| r.arg0 = server::lappend(r.arg0, r.arg1));
leaf_try!(TableOpen, |r| r.arg0 = server::table_open(r.oid1, r.index0).cast());
leaf_try!(IndexOpen, |r| r.arg0 = server::index_open(r.oid1, r.index0).cast());
leaf_try!(RelationOpen, |r| r.arg0 = server::relation_open(r.oid1, r.index0).cast());
leaf_try!(GetRelName, |r| r.arg0 = sift_pg_sys::pg::get_rel_name(r.oid1).cast());

leaf_plain!(StrVal, |r| {
    r.arg0 = sys::pg_str_value(r.arg0.cast()).cast();
    SiftStatus::Ok
});
leaf_try!(CacheCreateContext, |r| r.arg0 = (crate::host::bindings().crt.sift_cache_create_context)(r.arg1));
leaf_try!(GetAtttype, |r| r.oid0 = externs::get_atttype(r.oid1, r.index0 as i16));
leaf_plain!(IntVal, |r| {
    r.index0 = sys::pg_int_value(r.arg0.cast());
    SiftStatus::Ok
});
leaf_try!(LappendInt, |r| r.arg0 = server::lappend_int(r.arg0, r.index0));
leaf_try!(ListConcatCopy, |r| r.arg0 = server::list_concat_copy(r.arg0, r.arg1));
leaf_try!(ListMember, |r| r.flag0 = server::list_member(r.arg0, r.arg1));
leaf_try!(MakeConst, |r| r.arg0 = server::makeConst(r.oid1, r.index0, r.oid2, r.index1, r.value0, r.flag0, r.flag1));
leaf_try!(MakeFuncExpr, |r| r.arg0 = server::makeFuncExpr(r.oid1, r.oid2, r.arg0, 0, 0, 0).cast());
leaf_try!(MakeNullConst, |r| r.arg0 = makeNullConst(r.oid1, -1, 0));
leaf_try!(MakeRelabelType, |r| {
    let relabel = r.arg1.cast::<sys::RelabelType>();
    r.arg0 = externs::makeRelabelType(
        r.arg0.cast(),
        sys::pg_relabel_resulttype(relabel),
        sys::pg_relabel_resulttypmod(relabel),
        sys::pg_relabel_resultcollid(relabel),
        sys::pg_relabel_format(relabel),
    )
    .cast();
});
leaf_try!(MemAllocsetCreate, |r| r.arg0 =
    (crate::host::bindings().crt.sift_mem_allocset_create)(McxtRef::from_raw(r.arg0).as_ptr(), r.arg1));
leaf_try!(PullVarClause, |r| r.arg0 =
    server::pull_var_clause(r.arg0, sys::pg_layout().pvc_recurse_placeholders).cast());
leaf_plain!(BmsNextMember, |r| {
    r.index0 = sift_pg_base::pg::ast::bms_iter(r.arg0.cast()).find(|&x| x > r.index0).unwrap_or(-1);
    SiftStatus::Ok
});
leaf_plain!(ListNthOid, |r| {
    r.oid0 = list_nth_oid(r.arg0, r.index0 as usize).unwrap_or(0);
    SiftStatus::Ok
});
leaf_try!(CacheCreateContextIn, |r| r.arg0 =
    (crate::host::bindings().crt.sift_cache_create_context_in)(McxtRef::from_raw(r.arg0).as_ptr(), r.arg1));
leaf_try!(RelationGetIndexList, |r| {
    let rel = r.arg0;
    r.arg0 = externs::RelationGetIndexList(rel).cast();
});
