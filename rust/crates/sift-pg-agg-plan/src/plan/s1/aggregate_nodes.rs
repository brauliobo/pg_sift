use super::ast;
use crate::pg::{NodeOpt, opt_abi};
use crate::plan::fields::set_fields;
use crate::plan::host::inlines::sift_agg_arg_list;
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
    memory.switch(|| ast::new_case_when(condition, result))
}
pub fn case_expression<'pg>(
    memory: McxtRef<'pg>,
    typid: u32,
    collation: u32,
    branches: NodeOpt<'_>,
    default: NodeOpt<'_>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    ast::make_case(memory, u64::from(typid), u64::from(collation), branches.as_ptr() as u64, default.as_ptr() as u64, 0)
}
pub fn coalesce<'pg>(memory: McxtRef<'pg>, typid: u32, args: NodeOpt<'_>) -> Result<PgRef<'pg, PgNode>, SiftError> {
    ast::make_coalesce(memory, u64::from(typid), args.as_ptr() as u64, 0)
}
pub fn boolean_test<'pg>(memory: McxtRef<'pg>, arg: NodeOpt<'_>, test: u64) -> Result<PgRef<'pg, PgNode>, SiftError> {
    memory.switch(|| ast::new_boolean_test(arg, test, -1))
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
            set_fields!(copy, Aggref, aggfnoid = (u64::from(change.function)) as _);
        }
        set_fields!(copy, Aggref, aggstar = change.star);
        if let Some(filter) = change.filter {
            set_fields!(copy, Aggref, aggfilter = filter.as_ptr().cast());
        }
        match change.argument {
            AggregateArgument::CountValue(arg) => {
                let tle = pg::target_entry(arg.as_ptr(), 1, ptr::null_mut(), 0, 0)?;
                set_fields!(copy, Aggref, args = pg::list1(tle)?.cast(), aggargtypes = pg::oid_list(23)?.cast());
            }
            AggregateArgument::Keep => {}
            AggregateArgument::Star => {
                set_fields!(copy, Aggref, args = core::ptr::null_mut(), aggargtypes = core::ptr::null_mut());
            }
            AggregateArgument::Replace(argument) => {
                let info = pg::expression_info(argument.as_ptr())?;
                set_fields!(
                    copy,
                    Aggref,
                    args = sift_agg_arg_list(Some(argument))?.as_ptr().cast(),
                    aggargtypes = pg::oid_list(info.ty)?.cast(),
                    inputcollid = (info.collation) as _
                );
            }
            AggregateArgument::Retype(argument) => {
                set_fields!(first_argument(Some(result)).as_ptr(), TargetEntry, expr = argument.as_ptr().cast());
                set_fields!(
                    copy,
                    Aggref,
                    aggargtypes = pg::oid_list(pg::expression_info(argument.as_ptr())?.ty)?.cast()
                );
            }
            AggregateArgument::Substitute(argument) => {
                set_fields!(first_argument(Some(result)).as_ptr(), TargetEntry, expr = argument.as_ptr().cast());
            }
        }
        if change.returns_count {
            set_fields!(copy, Aggref, aggtype = (u64::from(INT8OID)) as _, aggtranstype = (u64::from(INT8OID)) as _);
        }
        set_fields!(copy, Aggref, aggno = (-1i64) as _, aggtransno = (-1i64) as _);
        Ok(result)
    })
}
