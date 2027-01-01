use sift_abi::{SiftErrBuf, SiftStatus};
sift_pg_base::pg_status! {
    pub(super) fn sift_pg_f2agg_zone_open(i_0: *mut i64, i_1: *mut i64, i_2: *mut i64, s_0: *mut i32);
    pub fn sift_pg_f2agg_tuple_desc_attr_42_1(p_0: *mut sift_abi::HostRel, p_1: *mut sift_abi::HostSnap, s_0: i32, b_0: *mut bool);
}
leaf_try!(ExprType, |r| r.oid0 = sift_pg_base::pg::server::exprType(r.arg0));
leaf_try!(NodesEqual, |r| r.result = sift_pg_base::pg::server::equal(r.left.cast(), r.right.cast()));
leaf_try!(ContainsSubplans, |r| r.result = sift_pg_base::pg::server::contain_subplans(r.node));
leaf_try!(ContainsVolatile, |r| r.result = sift_pg_base::pg::server::contain_volatile_functions(r.node));
