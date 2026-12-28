use crate::plan::host::client::{fd_set, fd_set_ptr, list_node, read};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{new_node, sift_agg_arg_list};
use crate::plan::host::pg;
use core::ptr;
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
#[derive(Clone, Copy, Debug)]
pub enum AggregateArgument {
    Keep,
    Star,
    Replace(*mut sift_abi::PgNode),
    Retype(*mut sift_abi::PgNode),
    Substitute(*mut sift_abi::PgNode),
}
#[derive(Clone, Copy, Debug)]
pub struct AggregateCopy {
    pub function: u32,
    pub star: bool,
    pub filter: Option<*mut sift_abi::PgNode>,
    pub argument: AggregateArgument,
    pub returns_count: bool,
}
impl Default for AggregateCopy {
    fn default() -> Self {
        Self {
            function: 0,
            star: false,
            filter: None,
            argument: AggregateArgument::Keep,
            returns_count: false,
        }
    }
}
pub fn case_when(
    condition: *mut sift_abi::PgNode,
    result: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let node = new_node(12, [(FD_CASEWHEN_LOCATION, (-1i64) as u64)])?;
    fd_set_ptr(node, FD_CASEWHEN_EXPR, condition);
    fd_set_ptr(node, FD_CASEWHEN_RESULT, result);
    Ok(node)
}
pub fn case_expression(
    typid: u32,
    collation: u32,
    branches: *mut sift_abi::PgNode,
    default: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let node = new_node(
        11,
        [
            (FD_CASEEXPR_CASETYPE, u64::from(typid)),
            (FD_CASEEXPR_CASECOLLID, u64::from(collation)),
            (FD_CASEEXPR_LOCATION, (-1i64) as u64),
        ],
    )?;
    fd_set_ptr(node, FD_CASEEXPR_ARGS, branches);
    fd_set_ptr(node, FD_CASEEXPR_DEFRESULT, default);
    Ok(node)
}
pub fn coalesce(
    typid: u32,
    args: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let node = new_node(13, [(FD_COALESCEEXPR_COALESCETYPE, u64::from(typid))])?;
    fd_set_ptr(node, FD_COALESCEEXPR_ARGS, args);
    Ok(node)
}
pub fn boolean_test(
    arg: *mut sift_abi::PgNode,
    test: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let node = new_node(
        10,
        [
            (FD_BOOLEANTEST_BOOLTESTTYPE, test),
            (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
        ],
    )?;
    fd_set_ptr(node, FD_BOOLEANTEST_ARG, arg);
    Ok(node)
}
fn first_argument(aggregate: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    list_node(read::agg_args(aggregate).cast(), 0).cast()
}
pub fn copy_aggregate(
    node: *mut sift_abi::PgNode,
    change: AggregateCopy,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let copy = pg::ast_copy(node)?;
    if change.function != 0 {
        fd_set(copy, FD_AGGREF_AGGFNOID, u64::from(change.function));
    }
    fd_set(copy, FD_AGGREF_AGGSTAR, u64::from(change.star));
    if let Some(filter) = change.filter {
        fd_set_ptr(copy, FD_AGGREF_AGGFILTER, filter);
    }
    match change.argument {
        AggregateArgument::Keep => {}
        AggregateArgument::Star => {
            fd_set_ptr(copy, FD_AGGREF_ARGS, ptr::null_mut::<sift_abi::PgNode>());
            fd_set_ptr(
                copy,
                FD_AGGREF_AGGARGTYPES,
                ptr::null_mut::<sift_abi::PgNode>(),
            );
        }
        AggregateArgument::Replace(argument) => {
            let info = pg::expression_info(argument)?;
            fd_set_ptr(copy, FD_AGGREF_ARGS, sift_agg_arg_list(argument)?);
            fd_set_ptr(copy, FD_AGGREF_AGGARGTYPES, pg::oid_list(info.ty)?);
            fd_set(copy, FD_AGGREF_INPUTCOLLID, info.collation);
        }
        AggregateArgument::Retype(argument) => {
            fd_set_ptr(first_argument(copy), FD_TARGETENTRY_EXPR, argument);
            fd_set_ptr(
                copy,
                FD_AGGREF_AGGARGTYPES,
                pg::oid_list(pg::expression_info(argument)?.ty)?,
            );
        }
        AggregateArgument::Substitute(argument) => {
            fd_set_ptr(first_argument(copy), FD_TARGETENTRY_EXPR, argument);
        }
    }
    if change.returns_count {
        fd_set(copy, FD_AGGREF_AGGTYPE, u64::from(INT8OID));
        fd_set(copy, FD_AGGREF_AGGTRANSTYPE, u64::from(INT8OID));
    }
    fd_set(copy, FD_AGGREF_AGGNO, (-1i64) as u64);
    fd_set(copy, FD_AGGREF_AGGTRANSNO, (-1i64) as u64);
    Ok(copy)
}
