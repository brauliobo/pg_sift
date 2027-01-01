use super::{exports::join_first_quals, reads::FactReads};
use crate::ile::{jsonb_exact, safety};
use crate::plan::abi::rewrite::CAggPlan;
use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID};
use sift_col_api::agg_join::host::{ELEM_UNNEST, EMPTY_ALL, EMPTY_FIRST, EMPTY_NONE};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggExt;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::{sift_agg_late_col, sift_agg_late_key};
use sift_pg_base::pg::{borrow::PgRef, planner};
use sift_pg_sys::pg as sys;
use std::ptr;

fn late_key(x: &CSiftAggExt, skip_tests: bool) -> Result<bool, SiftError> {
    let count = if skip_tests { x.nmain } else { x.ndims };
    if x.dim.iter().take(count as usize).any(|d| (0..d.nkeys).any(|k| sift_agg_late_key(x, d, k))) {
        return Ok(true);
    }
    // SAFETY: the key expression list belongs to this seed's planner context.
    let Some(keys) = (unsafe { PgRef::<sys::Node>::from_raw(x.kexpr.cast()) }) else { return Ok(false) };
    let mut vars = None;
    for (i, col) in x.rcol.iter().take(x.nrcol as usize).enumerate() {
        let raises = col.jmember > 0
            || (col.jleaf > 0 && !col.jtype && (matches!(col.typid, FLOAT8OID | FLOAT4OID | BOOLOID) || col.jint));
        if raises || (!skip_tests && sift_agg_late_col(x, col.src, col.slot)) {
            let columns = match vars {
                Some(columns) => columns,
                None => *vars.insert(planner::vars(keys)?),
            };
            if columns.of::<sys::Var>().any(|v| v.varattno() as usize == i + 1) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn prepare_seed(plan: &mut CAggPlan) -> Result<(), SiftError> {
    let Some(seed) = plan.seed() else { return Ok(()) };
    let inputs = plan.inputs();
    let root = inputs.planner.ok_or_else(|| SiftError::invariant("join seed requires a planner"))?;
    let fact = inputs.base.ok_or_else(|| SiftError::invariant("join seed requires a fact relation"))?;
    let output = || inputs.output.ok_or_else(|| SiftError::invariant("join seed requires an output relation"));
    let elements = inputs.element.map_or(sift_pg_base::pg::borrow::PgSet::EMPTY, |rel| rel.relids());
    let reads = |probe| FactReads { root, fact: fact.relid(), elements, probe };
    let tests = !plan.test_dims.is_null();
    // SAFETY: the exact-key check reads this plan and its live seed.
    let skip_tests = tests && unsafe { jsonb_exact::sift_agg_test_dim_keys_exact_safe(ptr::from_ref(plan).cast())? };
    let all_main = !seed.elem.semi && !tests;
    let nmain = if all_main { seed.ndims } else { seed.nmain };
    let quals_first = safety::planned_clauses_raise(root, fact.baserestrictinfo())?;
    let empty_reads = if seed.elem.semi && nmain == 0 {
        if quals_first || seed.elem.r#fn as u32 != ELEM_UNNEST || !seed.elem_array.is_null() {
            EMPTY_ALL
        } else {
            EMPTY_NONE
        }
    } else if quals_first && nmain > 0 {
        reads(None).output(output()?, true)?.reads
    } else {
        EMPTY_NONE
    };
    let key_raises = plan.kexpr_raises || late_key(seed, skip_tests)?;
    let probe_empty =
        if key_raises && seed.ndims > 0 { reads(Some(true)).output(output()?, false)?.reads } else { EMPTY_NONE };
    let first =
        if empty_reads == EMPTY_FIRST { join_first_quals(root, fact)?.as_ptr().cast() } else { ptr::null_mut() };
    let seed = plan.seed_mut()?;
    if all_main {
        seed.nmain = nmain;
        seed.td_after = nmain;
    }
    seed.quals_first = quals_first;
    seed.empty_reads = empty_reads;
    seed.key_raises = key_raises;
    seed.probe_empty = probe_empty;
    seed.first_quals = first;
    Ok(())
}
