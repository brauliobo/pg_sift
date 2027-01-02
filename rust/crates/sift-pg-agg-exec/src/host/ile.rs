#[cfg(feature = "host-pg")]
pub type SourceInputs<'pg> = (
    sift_pg_base::pg::borrow::PgRef<'pg, sift_pg_base::sys::pg::PlannerInfo>,
    sift_pg_base::pg::borrow::PgRef<'pg, sift_pg_base::sys::pg::RelOptInfo>,
);
#[cfg(feature = "host-pg")]
use sift_abi::handles::{SiftAggSource, SiftAggVexpr, SiftCardStatsView};
#[cfg(feature = "host-pg")]
use sift_pg_base::sys::pg::Path;
crate::agg_exec_hooks! {
    ile: IleHooks;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_spec_pack(s: *const crate::abi::spec::CSiftAggSpec) -> *mut sift_abi::PgList;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_spec_unpack(l: *const sift_abi::PgList, params: *mut sift_pg_base::sys::pg::ParamListInfoData) -> *mut crate::abi::spec::CSiftAggSpec;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_xdim_key_col(xd: *const crate::abi::spec::CSiftAggXDim, k: core::ffi::c_int) -> crate::shared::exec_vexpr_expr_str::CSiftAggCol;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_base_rel_ok(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_rel_sources_alloc(inputs:SourceInputs<'_>)->Result<&'_ [crate::shared::ile_keys_src::CSiftAggRelSource],sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_rescan_child(node: *mut sift_pg_base::sys::pg::PlanState, child: *mut sift_pg_base::sys::pg::PlanState);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_source_close(rel: *mut sift_abi::HostRel, is_table: bool, lm: core::ffi::c_int);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_source_enter(source: *mut sift_abi::HostRel, is_table: bool, snap: *mut sift_abi::HostSnap);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_source_open(reloid: u32, is_table: bool, lm: core::ffi::c_int, in_out: *mut crate::shared::f1_abi_src::SiftAggInputC) -> *mut sift_abi::HostRel;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_source_scan_price(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo, s: *const crate::shared::ile_keys_src::CSiftAggRelSource, key: i16, open: *mut f64, total: *mut f64);
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_source_usable(s:&crate::shared::ile_keys_src::CSiftAggRelSource)->Result<bool,sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] safe_raw fn sift_agg_table_lead(relid: u32) -> i16;
    #[cfg(feature = "host-pg")] [unsafe] unsafe fn sift_agg_text_close(ptr: *mut core::ffi::c_void);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_planned_rinfos_may_raise(root: *mut sift_abi::HostPlannerInfo, rinfos: *const sift_abi::PgList) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_query_has_rls(root: *mut sift_abi::HostPlannerInfo) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_index_col(ii: *const sift_abi::HostIndexOptInfo, a: i16) -> core::ffi::c_int;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_text_chunk(arg: *mut core::ffi::c_void, bridge: *mut *const sift_abi::handles::SiftTidBridge) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_text_open(spec: &crate::abi::spec::CSiftAggSpec, heap: sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostRel>, snap: sift_pg_base::pg::borrow::PgRef<'_, sift_abi::HostSnap>, parent: sift_pg_base::pg::McxtRef<'_>) -> Result<*mut core::ffi::c_void, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_planned_qual_may_raise(root: *mut sift_abi::HostPlannerInfo, n: *mut sift_abi::PgNode) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_node_alone(n: *mut sift_abi::PgNode) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_node_has_exec_param(n: *const sift_abi::PgNode) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_node_has_param(n: *const sift_abi::PgNode) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_node_may_raise(n: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::Node>>) -> bool;
    #[cfg(feature = "host-pg")] [extern "C" ] safe fn agg_node_null_on_null(n: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::Node>>) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_node_quiet(n: *mut sift_abi::PgNode) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn agg_planned_expr_may_raise(root: *mut sift_abi::HostPlannerInfo, n: *mut sift_abi::PgNode) -> bool;
    #[cfg(feature = "host-pg")] [] safe fn sift_agg_var_nonnull(root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::PlannerInfo>, rel: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::RelOptInfo>>, v: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_pg_base::sys::pg::Var>>) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_force_price(p: *mut Path);
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_input_holds(inp: *const crate::shared::f1_abi_src::SiftAggInputC, att: core::ffi::c_int, cls: u32) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] safe_raw fn sift_agg_rel_card_view(reloid: u32, is_table: bool) -> *const SiftCardStatsView;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_rel_open(estate: *mut sift_abi::PgExecutorState, inp: *const crate::shared::f1_abi_src::SiftAggInputC, quals: *const SiftAggVexpr, sorted: bool) -> *mut SiftAggSource;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] safe_raw fn sift_agg_rel_ordered(relid: u32, is_table: bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] safe_raw fn sift_agg_rel_owned(relid: u32, is_table: bool) -> bool;
    #[cfg(feature = "host-pg")] [unsafe extern "C" ] unsafe fn sift_agg_rel_sorted_by(relid: u32, is_table: bool, atts: *const core::ffi::c_int, n: core::ffi::c_int) -> bool;
    #[cfg(feature = "host-pg")] [extern "C"] safe fn sift_agg_quals_in_order<'pg>(root: Option<sift_pg_base::pg::borrow::PgRef<'pg, sift_pg_base::sys::pg::PlannerInfo>>, infos: sift_pg_base::pg::borrow::PgListRef<'pg, sift_pg_base::sys::pg::Node>) -> Option<sift_pg_base::pg::borrow::PgRef<'pg, sift_abi::PgList>>;
}
