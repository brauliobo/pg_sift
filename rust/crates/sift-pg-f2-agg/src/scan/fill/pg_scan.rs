pub(crate) use crate::leaf::ops::{
    mem_jb_array_layout_from_lengths, mem_jb_make_array_length_expr, mem_jb_not_array_payload, mem_jb_numeric_int,
    mem_jb_numeric_match_val, mem_jb_payload_member, mem_jb_test_key, scan_tid_mask, sf_json_array_length,
    sf_json_array_length_raise, sf_json_exception_raise, sf_json_exception_read, sf_json_float_int,
    sf_json_float_int_raise, sflt_late_jexpr_raise, sflt_pull_var_attnos, sift_pg_mem_fetch_jsonb,
    sift_pg_mem_init_info, sift_pg_scan_prefetch_open, sift_pg_scan_rel_meta, sift_pg_sf_bind_gates,
    sift_pg_sf_quals_read, sift_pg_sf_stat_op, sift_pg_topn_phase_and_cap, sift_pg_zones_or_and_ranges,
    sift_pg_zones_unpack_clause, src_fetch_tid_attrs, src_index_par_plan, zones_init_input,
};
use crate::stats::colstat::CRelFileLocator;
use core::ffi::{c_int, c_void};

use sift_abi::{HostMemCtx, HostSnap};
use sift_pg_base::pg::{LockMode, OpenRel};
use sift_pg_table::col::api::SiftColSchema;
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CF2ScanRelMeta {
    pub natts: usize,
    pub schema: *const SiftColSchema,
    pub first: *const c_int,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub desc: *mut sift_abi::PgTupleDesc,
    pub relid: u32,
    pub indrelid: u32,
    pub locator: CRelFileLocator,
    pub schema_hash: u32,
    pub ncols: c_int,
    pub timed: bool,
    pub headerless: bool,
}
/// C-ABI mirror of `F2ZoneClauseInfo` (`src/host_pg/f2_agg_pg_scan.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CF2ZoneClauseInfo {
    pub kind: c_int,
    pub opno: u32,
    pub collid: u32,
    pub comm_opno: u32,
    pub use_or: bool,
    pub is_not_null: bool,
    pub lhs: *const c_void,
    pub rhs: *const c_void,
    pub lhs_type: u32,
    pub rhs_type: u32,
    pub rhs_elem_type: u32,
    pub lower_collid: u32,
    pub lower_side: c_int,
    pub v_is: [bool; 2],
    pub v_no: [u32; 2],
    pub v_att: [i16; 2],
    pub v_sup: [u32; 2],
    pub v_ty: [u32; 2],
}
pub(crate) use crate::leaf::scan_api::sift_f2e_pg_part_read_sec;
pub(crate) use crate::preagg::core::host::mcxt_create_exact_rs;
pub(crate) use crate::proj::ctx_key::sift_f2e_pg_collate_is_c;
pub(crate) use leaf::pg_mcxt_current as mcxt_cur;
pub(crate) use leaf::pg_mcxt_mem_allocated as mcxt_allocated;
pub(crate) use sift_pg_base::pg::externs::sift_f2agg_mcxt_create;
pub(crate) use sift_pg_base::pg::externs::{
    sift_f2e_pg_collation_ascii_lower, sift_f2e_pg_collation_deterministic, sift_f2e_pg_varlena_bytes,
    sift_r3_host_check_interrupts,
};
pub(crate) use sift_pg_col::am::host_b::sift_r3_pred_key_value_try;
use sift_pg_f2_storage::storage::leaf;
pub(crate) use sift_pg_f2_storage::storage::root::rel::rel::sift_f2_key_leaf;
crate::scan::pg_safe_fns! {
    pub(crate) get_typlenbyval_pg(typid: u32) -> Result<(i16, bool), sift_host::SiftError> => {
    let mut query = leaf::primitives::GetTyplenbyval::new(typid);
    sift_pg_base::pg::error::pg_try(|eb| { query.invoke(Some(eb)) })?;
    Ok((query.index0 as i16, query.flag0))
    };
}
#[derive(Clone, Copy)]
pub(crate) enum ScanRelation {
    Table = 0,
    Index = 1,
    Relation = 2,
}
impl ScanRelation {
    pub(crate) fn open(self, relid: u32) -> Result<OpenRel, sift_host::SiftError> {
        let lock = LockMode::ACCESS_SHARE;
        use sift_pg_base::pg::server;
        let open = match self {
            Self::Table => server::table_open,
            Self::Index => server::index_open,
            Self::Relation => server::relation_open,
        };
        // SAFETY: opened here in `lock` and wrapped in `OpenRel`.
        unsafe {
            let result = sift_pg_base::pg::pg_try_call(|| open(relid, lock.as_raw()))?;
            OpenRel::from_raw(result.cast(), lock)
        }
        .ok_or_else(|| sift_host::SiftError::invariant("the relation was not opened"))
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) pg_estate_info(estate: &sift_abi::PgExecutorState,) -> Result<(&HostMemCtx, Option<&HostSnap>), sift_host::SiftError> => {
    let mut a = sift_pg_f2_storage::storage::leaf::preaggregate::EsQueryCxt::new(estate.as_ptr().cast());
    // SAFETY: `estate` is a live PG EState whose query context and snapshot outlive the call.
    {
        sift_pg_base::pg::error::pg_try(|eb| a.call(eb))?;
        let cx = a
            .arg0
            .cast::<HostMemCtx>()
            .as_ref()
            .ok_or_else(|| sift_host::SiftError::invariant("missing executor query context"))?;
        Ok((cx, a.arg1.cast::<HostSnap>().as_ref()))
    }
    };
}
