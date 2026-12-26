//! pg targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PgHostHooks;

pub const PG_HOST: PgHostHooks = PgHostHooks {
    #[cfg(feature = "host-pg")]
    pg_special_vars: crate::pg::pg_special_vars,
    #[cfg(feature = "host-pg")]
    explain_group: crate::tgv_host::explain_group,
    #[cfg(feature = "host-pg")]
    explain_int: crate::tgv_host::explain_int,
    #[cfg(feature = "host-pg")]
    explain_text: crate::tgv_host::explain_text,
    #[cfg(feature = "host-pg")]
    explain_uint: crate::tgv_host::explain_uint,
    #[cfg(feature = "host-pg")]
    mcxt_delete: crate::tgv_host::mcxt_delete,
    #[cfg(feature = "host-pg")]
    mcxt_pfree: crate::tgv_host::mcxt_pfree,
    #[cfg(feature = "host-pg")]
    mcxt_reset: crate::tgv_host::mcxt_reset,
};
