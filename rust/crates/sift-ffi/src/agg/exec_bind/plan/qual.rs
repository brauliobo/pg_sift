use sift_pg_agg_exec::host::PlanQualHooks;
#[cfg(feature = "host-pg")]
use {
    crate::agg::plan::{qual::batch, s1::host::s1_pg_call},
    sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt},
};
pub const PLAN_QUAL: PlanQualHooks = PlanQualHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_bq_filter: crate::agg::plan::qual::exports::sift_agg_bq_filter,
    #[cfg(feature = "host-pg")]
    sift_agg_bq_open: crate::agg::plan::qual::exports::sift_agg_bq_open,
    #[cfg(feature = "host-pg")]
    sift_agg_doc_chain: crate::agg::plan::qual::exports::sift_agg_doc_chain,
    #[cfg(feature = "host-pg")]
    sift_agg_qual_eval_null_test: |guard, params, result| unsafe {
        s1_pg_call(false, || {
            let Some(value) = batch::eval_null_test(PgRef::from_raw(guard.cast()), PgRef::from_raw(params.cast()))?
            else {
                return Ok(false);
            };
            if let Some(out) = result.as_mut() {
                *out = value;
            }
            Ok(true)
        })
    },
    #[cfg(feature = "host-pg")]
    sift_agg_qual_optional_param: |clause, guard_out| unsafe {
        s1_pg_call(core::ptr::null_mut(), || {
            let (expr, guard) = batch::qual_optional_param(PgRef::from_raw(clause.cast()))?;
            if expr.is_some()
                && let Some(out) = guard_out.as_mut()
            {
                *out = guard.as_ptr().cast();
            }
            Ok(expr.as_ptr().cast())
        })
    },
    #[cfg(feature = "host-pg")]
    sift_agg_qual_scankeys: crate::agg::plan::qual::exports::sift_agg_qual_scankeys,
    #[cfg(feature = "host-pg")]
    sift_agg_source_over_quals: |cx, inner, inp, sq| unsafe {
        s1_pg_call(core::ptr::null_mut(), || {
            let cx =
                PgRef::from_raw(cx.cast()).ok_or_else(|| sift_host::SiftError::invalid("sift: null source context"))?;
            Ok(batch::source_over_quals(cx, PgRef::from_raw(inner.cast()), &*inp.cast(), PgRef::from_raw(sq.cast()))?
                .as_ptr()
                .cast())
        })
    },
    #[cfg(feature = "host-pg")]
    sift_agg_split_quals: |cx, root, quals, relid, params, inp, out| unsafe {
        s1_pg_call(false, || {
            batch::split_quals(
                PgRef::from_raw(cx.cast()),
                PgRef::from_raw(root.cast()),
                PgListRef::from_raw(quals.cast()),
                relid,
                PgRef::from_raw(params.cast()),
                PgRef::from_raw(inp.cast()),
                PgRef::from_raw(out.cast()),
            )
        })
    },
    #[cfg(feature = "host-pg")]
    sift_agg_split_quals_columns: |inp, sq| unsafe {
        s1_pg_call((), || batch::split_quals_columns(PgRef::from_raw(inp.cast()), PgRef::from_raw(sq.cast())))
    },
    #[cfg(feature = "host-pg")]
    sift_agg_bind_params: crate::agg::plan::qual::granule_bounds::sift_agg_bind_params,
};
