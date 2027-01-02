use sift_abi::{SiftErrBuf, SiftStatus};
leaf_try!(ExprType, |r| r.oid0 = sift_pg_base::pg::server::exprType(r.arg0));
leaf_try!(NodesEqual, |r| r.result = sift_pg_base::pg::server::equal(r.left.cast(), r.right.cast()));
leaf_try!(ContainsSubplans, |r| r.result = sift_pg_base::pg::server::contain_subplans(r.node));
leaf_try!(ContainsVolatile, |r| r.result = sift_pg_base::pg::server::contain_volatile_functions(r.node));
