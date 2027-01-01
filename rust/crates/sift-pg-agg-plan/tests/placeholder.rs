#![cfg(all(feature = "host-pg", feature = "testing"))]

use sift_abi::pg::INT4OID;
use sift_pg_agg_plan::plan::join::search::column_free_safe;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
use sys::{Expr, NodeTag, ParamKind};

#[test]
fn column_free_expressions_distinguish_external_and_executor_parameters() {
    let mut constant = sys::Const {
        xpr: Expr { type_: NodeTag::T_Const },
        consttype: INT4OID,
        consttypmod: -1,
        constcollid: 0,
        constlen: 4,
        constvalue: 1,
        constisnull: false,
        constbyval: true,
        location: -1,
    };
    let mut cast = sys::RelabelType {
        xpr: Expr { type_: NodeTag::T_RelabelType },
        arg: core::ptr::from_mut(&mut constant).cast(),
        resulttype: INT4OID,
        resulttypmod: -1,
        resultcollid: 0,
        relabelformat: sys::CoercionForm::COERCE_IMPLICIT_CAST,
        location: -1,
    };
    let mut param = sys::Param {
        xpr: Expr { type_: NodeTag::T_Param },
        paramkind: ParamKind::PARAM_EXTERN,
        paramid: 1,
        paramtype: INT4OID,
        paramtypmod: -1,
        paramcollid: 0,
        location: -1,
    };
    fn check<T: sift_pg_base::pg::nodes::PgNodeType>(e: &T) -> bool {
        // SAFETY: each complete tagged expression and its children live through this call.
        column_free_safe(unsafe { PgRef::from_raw(core::ptr::from_ref(e)).unwrap() }.node())
    }
    assert!(check(&constant));
    assert!(check(&cast));
    assert!(check(&param));
    param.paramkind = ParamKind::PARAM_EXEC;
    cast.arg = core::ptr::from_mut(&mut param).cast();
    assert!(!check(&param));
    assert!(!check(&cast));
}
