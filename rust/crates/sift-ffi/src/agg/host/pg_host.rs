//! `sift-ffi` targets of the aggregate planner's host table: pg host.

use sift_pg_agg_plan::hooks::PgHostHooks;

pub const PLAN_PG_HOST: PgHostHooks = PgHostHooks {
    pg_special_vars: crate::pg::pg_special_vars,
    explain_group: crate::tgv_host::explain_group,
    explain_int: crate::tgv_host::explain_int,
    explain_text: crate::tgv_host::explain_text,
    explain_uint: crate::tgv_host::explain_uint,
    mcxt_alloc: crate::tgv_host::mcxt_alloc,
    mcxt_delete: crate::tgv_host::mcxt_delete,
    mcxt_pfree: crate::tgv_host::mcxt_pfree,
    mcxt_reset: crate::tgv_host::mcxt_reset,
    ord_buffile_create: crate::tgv_host::ord_buffile_create,
    ord_buffile_tell: crate::tgv_host::ord_buffile_tell,
    ord_ctx_mem: crate::tgv_host::ord_ctx_mem,
    ord_phase_visit: crate::tgv_host::ord_phase_visit,
    ord_work_mem_bytes: crate::tgv_host::ord_work_mem_bytes,
};
