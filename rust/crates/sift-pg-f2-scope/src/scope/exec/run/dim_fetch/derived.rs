//! A dimension that is an expression over the dimensions of the scope.
use crate::scope::exec::run::abi::{CSiftScopeDerivedDim, CSiftScopeDerivedInput};
use core::ptr;
use sift_abi::PgCustomScanState;
use sift_abi::pg::INT4OID;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::host::inlines::sift_tupdesc_finalize;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::executor::{Executor, ScanNode};
use sift_pg_base::pg::{McxtOps, guard, tree};
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self, INDEX_VAR};

const MAX_INPUTS: usize = 32;

/// Collects the dimensions that an expression reads, `true` when it reads more than the executor keeps.
fn exceeds_inputs(expr: PgRef<'_, Node>, inputs: &mut Vec<CSiftScopeDerivedInput>) -> Result<bool, SiftError> {
    let Some(var) = expr.cast::<pg::Var>() else {
        return tree::any_child(expr, |part| exceeds_inputs(part, inputs));
    };
    let dim = i32::from(var.varattno()) - 1;
    if var.varno() != INDEX_VAR || dim < 0 || inputs.iter().any(|input| input.dim == dim) {
        return Ok(false);
    }
    if dim as usize >= MAX_INPUTS || inputs.len() >= MAX_INPUTS {
        return Ok(true);
    }
    let (in_type, in_typmod, in_collid) = (var.vartype(), var.vartypmod(), var.varcollid());
    inputs.push(CSiftScopeDerivedInput { dim, in_type, in_typmod, in_collid });
    Ok(false)
}

/// The expression ready to run over a row of dimensions, in the memory of the query; none when it reads no dimension
/// or too many.
pub(super) fn derived_dimension(
    node: &PgCustomScanState,
    expr: PgRef<'_, Node>,
) -> Result<Option<CSiftScopeDerivedDim>, SiftError> {
    let mut found = Vec::new();
    if exceeds_inputs(expr, &mut found)? {
        return Ok(None);
    }
    let Some(columns) = found.iter().map(|input| input.dim + 1).max() else { return Ok(None) };
    let query = node.executor()?;
    query.memory().switch(|| {
        let inputs = query.memory().alloc_slice(&found)?;
        // SAFETY: the descriptor has `columns` columns, and each input names one of them.
        let desc = guard(|| unsafe {
            let desc = pg::CreateTemplateTupleDesc(columns);
            for column in 1..=columns as i16 {
                pg::TupleDescInitEntry(desc, column, ptr::null(), INT4OID, -1, 0);
            }
            for input in &*inputs {
                let column = input.dim as i16 + 1;
                pg::TupleDescInitEntry(desc, column, ptr::null(), input.in_type, input.in_typmod, 0);
                if input.in_collid != 0 {
                    pg::TupleDescInitEntryCollation(desc, column, input.in_collid);
                }
            }
            desc
        })?;
        sift_tupdesc_finalize(desc.cast())?;
        // SAFETY: the node, its query and the descriptor live as long as the slot, the context and the expression.
        let (slot, context, state) = guard(|| unsafe {
            let slot = pg::MakeSingleTupleTableSlot(desc, &raw const pg::TTSOpsVirtual);
            let context = pg::CreateExprContext(query.as_ptr().cast());
            (*context).ecxt_scantuple = slot;
            (slot, context, pg::ExecInitExpr(expr.as_ptr().cast(), node.as_ptr().cast()))
        })?;
        let (ninputs, inputs) = (inputs.len() as i32, inputs.as_mut_ptr());
        Ok(Some(CSiftScopeDerivedDim { state, slot: slot.cast(), ectx: context.cast(), ninputs, inputs }))
    })
}
