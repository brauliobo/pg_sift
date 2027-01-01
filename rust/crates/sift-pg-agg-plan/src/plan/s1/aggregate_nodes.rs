use crate::pg::{NodeOpt, opt_abi};
use crate::plan::host::client::{fd_set, fd_set_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{new_node, sift_agg_arg_list};
use crate::plan::host::pg;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
#[derive(Clone, Copy, Debug)]
pub enum AggregateArgument<'pg> {
    CountValue(PgRef<'pg, PgNode>),
    Keep,
    Star,
    Replace(PgRef<'pg, PgNode>),
    Retype(PgRef<'pg, PgNode>),
    Substitute(PgRef<'pg, PgNode>),
}
#[derive(Clone, Copy, Debug)]
pub struct AggregateCopy<'pg> {
    pub function: u32,
    pub star: bool,
    pub filter: Option<NodeOpt<'pg>>,
    pub argument: AggregateArgument<'pg>,
    pub returns_count: bool,
}
impl Default for AggregateCopy<'_> {
    fn default() -> Self {
        Self { function: 0, star: false, filter: None, argument: AggregateArgument::Keep, returns_count: false }
    }
}
pub fn case_when<'pg>(
    memory: McxtRef<'pg>,
    condition: NodeOpt<'_>,
    result: NodeOpt<'_>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let node = new_node(12, [(FD_CASEWHEN_LOCATION, (-1i64) as u64)])?.as_ptr();
        fd_set_ptr(node, FD_CASEWHEN_EXPR, condition.as_ptr());
        fd_set_ptr(node, FD_CASEWHEN_RESULT, result.as_ptr());
        unsafe { sift_pg_base::pg::planner::live(node) }
    })
}
pub fn case_expression<'pg>(
    memory: McxtRef<'pg>,
    typid: u32,
    collation: u32,
    branches: NodeOpt<'_>,
    default: NodeOpt<'_>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let node = new_node(
            11,
            [
                (FD_CASEEXPR_CASETYPE, u64::from(typid)),
                (FD_CASEEXPR_CASECOLLID, u64::from(collation)),
                (FD_CASEEXPR_LOCATION, (-1i64) as u64),
            ],
        )?
        .as_ptr();
        fd_set_ptr(node, FD_CASEEXPR_ARGS, branches.as_ptr());
        fd_set_ptr(node, FD_CASEEXPR_DEFRESULT, default.as_ptr());
        unsafe { sift_pg_base::pg::planner::live(node) }
    })
}
pub fn coalesce<'pg>(memory: McxtRef<'pg>, typid: u32, args: NodeOpt<'_>) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let node = new_node(13, [(FD_COALESCEEXPR_COALESCETYPE, u64::from(typid))])?.as_ptr();
        fd_set_ptr(node, FD_COALESCEEXPR_ARGS, args.as_ptr());
        unsafe { sift_pg_base::pg::planner::live(node) }
    })
}
pub fn boolean_test<'pg>(memory: McxtRef<'pg>, arg: NodeOpt<'_>, test: u64) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let node =
            new_node(10, [(FD_BOOLEANTEST_BOOLTESTTYPE, test), (FD_BOOLEANTEST_LOCATION, (-1i64) as u64)])?.as_ptr();
        fd_set_ptr(node, FD_BOOLEANTEST_ARG, arg.as_ptr());
        unsafe { sift_pg_base::pg::planner::live(node) }
    })
}
fn first_argument(aggregate: NodeOpt<'_>) -> NodeOpt<'_> {
    let agg = crate::pg::tagged(aggregate).and_then(PgRef::cast::<sift_pg_sys::pg::Aggref>);
    opt_abi(agg.and_then(|a| a.args().get(0)))
}
pub fn copy_aggregate<'pg>(
    memory: McxtRef<'pg>,
    node: NodeOpt<'_>,
    change: AggregateCopy<'pg>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| {
        let result: PgRef<'pg, PgNode> = unsafe { sift_pg_base::pg::planner::live(pg::ast_copy(node.as_ptr())?)? };
        let copy = result.as_ptr();
        if change.function != 0 {
            fd_set(copy, FD_AGGREF_AGGFNOID, u64::from(change.function));
        }
        fd_set(copy, FD_AGGREF_AGGSTAR, u64::from(change.star));
        if let Some(filter) = change.filter {
            fd_set_ptr(copy, FD_AGGREF_AGGFILTER, filter.as_ptr());
        }
        match change.argument {
            AggregateArgument::CountValue(arg) => {
                let tle = pg::target_entry(arg.as_ptr(), 1, ptr::null_mut(), 0, 0)?;
                fd_set_ptr(copy, FD_AGGREF_ARGS, pg::list1(tle)?);
                fd_set_ptr(copy, FD_AGGREF_AGGARGTYPES, pg::oid_list(23)?);
            }
            AggregateArgument::Keep => {}
            AggregateArgument::Star => {
                fd_set_ptr(copy, FD_AGGREF_ARGS, ptr::null_mut::<PgNode>());
                fd_set_ptr(copy, FD_AGGREF_AGGARGTYPES, ptr::null_mut::<PgNode>());
            }
            AggregateArgument::Replace(argument) => {
                let info = pg::expression_info(argument.as_ptr())?;
                fd_set_ptr(copy, FD_AGGREF_ARGS, sift_agg_arg_list(Some(argument))?.as_ptr());
                fd_set_ptr(copy, FD_AGGREF_AGGARGTYPES, pg::oid_list(info.ty)?);
                fd_set(copy, FD_AGGREF_INPUTCOLLID, info.collation);
            }
            AggregateArgument::Retype(argument) => {
                fd_set_ptr(first_argument(Some(result)).as_ptr(), FD_TARGETENTRY_EXPR, argument.as_ptr());
                fd_set_ptr(copy, FD_AGGREF_AGGARGTYPES, pg::oid_list(pg::expression_info(argument.as_ptr())?.ty)?);
            }
            AggregateArgument::Substitute(argument) => {
                fd_set_ptr(first_argument(Some(result)).as_ptr(), FD_TARGETENTRY_EXPR, argument.as_ptr());
            }
        }
        if change.returns_count {
            fd_set(copy, FD_AGGREF_AGGTYPE, u64::from(INT8OID));
            fd_set(copy, FD_AGGREF_AGGTRANSTYPE, u64::from(INT8OID));
        }
        fd_set(copy, FD_AGGREF_AGGNO, (-1i64) as u64);
        fd_set(copy, FD_AGGREF_AGGTRANSNO, (-1i64) as u64);
        Ok(result)
    })
}
