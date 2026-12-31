use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::bridge::shells::CSiftAggLeaves;
use crate::plan::join::grace::CSiftGraceStats;
use crate::plan::join::pg::u64_p;
use core::cell::UnsafeCell;
use core::ffi::c_int;
use core::marker::{PhantomData, PhantomPinned};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::pg::{BOOLOID, DATEOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostRel, PgNode};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_misc::{sift_agg_force, sift_enable_agg};
use sift_pg_agg_abi::fuse_scope::CSiftAggFuseArm;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::{externs, mcxt};
use sift_pg_sys as sys;
use sift_pg_sys::pg as pg_sys;

macro_rules! c_opaque {
    ($($name:ident),+ $(,)?) => { $(
        #[derive(Debug)]
        #[repr(C)]
        pub struct $name {
            _data: UnsafeCell<[u8; 0]>,
            _marker: PhantomData<(*mut u8, PhantomPinned)>,
        }
    )+ };
}

c_opaque!(SiftJoinParDsm, SiftHeapVetStats, SiftScopeShow, SiftColSchemaRef);

unsafe extern "C" {
    static sift_agg_scope: bool;
    fn sift_pg_plan_read_spec(p0: *const PgNode) -> u64;
    fn sift_pg_plan_read_col_def_arrlen_head(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_keymap_type(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_maxalign() -> u64;
    fn sift_pg_plan_read_offsetof() -> u64;
    fn sift_pg_plan_read_maxalign_3_0(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_pg_atomic_compare_exchange_u32(p0: *const PgNode) -> u64;
    fn sift_pg_plan_read_pg_write_barrier(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_pg_atomic_read_u32(p0: *const PgNode) -> u64;
    fn sift_pg_plan_read_pg_write_barrier_3_4(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_pg_read_barrier(p0: *const PgNode) -> u64;
    fn sift_pg_plan_read_maxalign_3_6(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_pg_atomic_fetch_add_u32(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_pg_atomic_read_u64(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_pg_atomic_fetch_add_u32_3_9(p0: *const PgNode) -> u64;
    fn sift_pg_plan_read_stat_add(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_plan_disabled(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_f64_u64_6_0(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_min(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_batch_ok(p0: *const PgNode) -> u64;
    fn sift_pg_plan_read_agg_two_input_states(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_table(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_scope_spec(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_agg_part_prune_at_start(p0: *const PgNode) -> u64;
    fn sift_pg_plan_read_heap_vet_rows(p0: *const PgNode, p1: *const PgNode) -> u64;
    fn sift_pg_plan_read_agg_key_bin(p0: *const PgNode, p1: *const PgNode, i0: i64) -> u64;
    fn sift_pg_plan_read_agg_spec_part_oid(p0: *const PgNode, p1: *const PgNode, i0: i64) -> u64;
    pub(crate) fn sift_pg_plan_read_spec_part_info(spec: *const PgNode, k: i32) -> u64;
}

pub(crate) fn current_context() -> u64 {
    // SAFETY: `CurrentMemoryContext` is valid on a PG backend thread.
    unsafe { u64_p(mcxt::mcxt_current()) }
}

pub(crate) fn agg_gucs() -> (bool, bool, bool) {
    (
        sift_enable_agg.load(Ordering::Relaxed),
        // SAFETY: backend GUC owned by the single PG backend thread.
        unsafe { sift_agg_scope },
        sift_agg_force.load(Ordering::Relaxed),
    )
}

pub(crate) fn cpu_operator_cost() -> f64 {
    // SAFETY: backend GUC owned by the single PG backend thread.
    unsafe { pg_sys::cpu_operator_cost }
}

pub(crate) fn seq_page_cost() -> f64 {
    // SAFETY: backend GUC owned by the single PG backend thread.
    unsafe { pg_sys::seq_page_cost }
}

pub(crate) fn max_align_f64() -> f64 {
    f64::from(pg_sys::MAXIMUM_ALIGNOF)
}

pub(crate) fn const_int_value(c: PgRef<'_, pg_sys::Const>) -> u64 {
    if c.constisnull() {
        return 0;
    }
    let v = c.constvalue() as u64;
    match c.consttype() {
        BOOLOID => u64::from((v & 0xff) != 0),
        INT2OID => i64::from(v as i16) as u64,
        INT4OID | DATEOID => i64::from(v as i32) as u64,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | FLOAT8OID => v,
        _ => 0,
    }
}

pub(crate) fn set_list_item(list: PgListRef<'_, pg_sys::Node>, index: usize, value: Option<PgRef<'_, pg_sys::Node>>) {
    // SAFETY: `list` is a live pointer `List` and `index` is checked against its length.
    unsafe {
        if let Some(cell) = sys::pg_list_nth_cell(list.as_ptr().cast(), index) {
            let ptr = value.map_or(ptr::null_mut(), PgRef::as_ptr);
            cell.byte_add(sys::pg_layout().cell_ptr).cast::<*mut pg_sys::Node>().write(ptr);
        }
    }
}

pub(crate) fn set_left_plan(plan: PgRef<'_, pg_sys::Plan>, child: Option<PgRef<'_, pg_sys::Plan>>) {
    // SAFETY: `plan` is a live `Plan` and `child` is null or a live `Plan`.
    unsafe { (*plan.as_ptr()).lefttree = child.map_or(ptr::null_mut(), PgRef::as_ptr) };
}

pub(crate) fn set_right_plan(plan: PgRef<'_, pg_sys::Plan>, child: Option<PgRef<'_, pg_sys::Plan>>) {
    // SAFETY: `plan` is a live `Plan` and `child` is null or a live `Plan`.
    unsafe { (*plan.as_ptr()).righttree = child.map_or(ptr::null_mut(), PgRef::as_ptr) };
}

pub(crate) fn set_subquery_plan(scan: PgRef<'_, pg_sys::SubqueryScan>, child: Option<PgRef<'_, pg_sys::Plan>>) {
    // SAFETY: `scan` is a live `SubqueryScan` and `child` is null or a live `Plan`.
    unsafe { (*scan.as_ptr()).subplan = child.map_or(ptr::null_mut(), PgRef::as_ptr) };
}

pub(crate) fn set_plan_tree(stmt: PgRef<'_, pg_sys::PlannedStmt>, plan: Option<PgRef<'_, pg_sys::Plan>>) {
    // SAFETY: `stmt` is a live `PlannedStmt` and `plan` is null or a live `Plan`.
    unsafe { (*stmt.as_ptr()).planTree = plan.map_or(ptr::null_mut(), PgRef::as_ptr) };
}

pub(crate) fn group_by_distinct(q: PgRef<'_, pg_sys::Query>, group_clause: PgListRef<'_, pg_sys::Node>) {
    // SAFETY: `q` is a live `Query` and `group_clause` is a live `List`.
    unsafe {
        let qp = q.as_ptr();
        (*qp).groupClause = group_clause.as_ptr();
        (*qp).distinctClause = ptr::null_mut();
        (*qp).hasAggs = true;
    }
}

pub(crate) fn arm_has_marker(arm: &CSiftAggFuseArm) -> bool {
    unsafe { sift_pg_plan_read_spec(ptr::from_ref(arm).cast()) != 0 }
}
pub(crate) fn column_has_array_length(schema: PgRef<'_, SiftColSchemaRef>, col: usize) -> bool {
    unsafe { sift_pg_plan_read_col_def_arrlen_head(schema.as_ptr().cast(), col as *const PgNode) != 0 }
}
pub(crate) fn column_is_keymap_type(rel: &HostRel, att: i16) -> bool {
    unsafe { sift_pg_plan_read_keymap_type(rel.as_ptr().cast(), (att as isize as usize) as *const PgNode) != 0 }
}
pub(crate) fn join_dsm_bytes() -> u64 {
    unsafe { sift_pg_plan_read_maxalign() }
}
pub(crate) fn fuse_cohort_arms_offset() -> u64 {
    unsafe { sift_pg_plan_read_offsetof() }
}
pub(crate) fn join_dsm_init(dsm: PgRef<'_, SiftJoinParDsm>, cap: u64, npart: u32) {
    let args = [cap, u64::from(npart)];
    unsafe {
        let _ = sift_pg_plan_read_maxalign_3_0(dsm.as_ptr().cast(), args.as_ptr().cast());
    }
}
pub(crate) fn join_dsm_claim_build(dsm: PgRef<'_, SiftJoinParDsm>) -> bool {
    unsafe { sift_pg_plan_read_pg_atomic_compare_exchange_u32(dsm.as_ptr().cast()) != 0 }
}
pub(crate) fn in_parallel_worker() -> u64 {
    unsafe { u64::from(externs::sift_pg_is_parallel_worker()) }
}
pub(crate) fn add_statistic(stat: c_int, delta: i64) {
    unsafe {
        let _ =
            sift_pg_plan_read_stat_add((stat as isize as usize) as *const PgNode, (delta as usize) as *const PgNode);
    }
}
pub(crate) fn join_dsm_set_error(dsm: PgRef<'_, SiftJoinParDsm>) {
    unsafe {
        let _ = sift_pg_plan_read_pg_write_barrier(dsm.as_ptr().cast(), ptr::null());
    }
}
pub(crate) fn join_dsm_has_error(dsm: PgRef<'_, SiftJoinParDsm>) -> bool {
    unsafe { sift_pg_plan_read_pg_atomic_read_u32(dsm.as_ptr().cast()) != 0 }
}
pub(crate) fn join_dsm_publish(dsm: PgRef<'_, SiftJoinParDsm>, shared_ok: bool) {
    let flag = if shared_ok { 1usize as *const PgNode } else { ptr::null() };
    unsafe {
        let _ = sift_pg_plan_read_pg_write_barrier_3_4(dsm.as_ptr().cast(), flag);
    }
}
pub(crate) fn join_dsm_is_shared(dsm: PgRef<'_, SiftJoinParDsm>) -> bool {
    unsafe { sift_pg_plan_read_pg_read_barrier(dsm.as_ptr().cast()) != 0 }
}
pub(crate) fn join_dsm_fields(dsm: PgRef<'_, SiftJoinParDsm>) -> [u64; 10] {
    let mut out = [0u64; 10];
    unsafe {
        let _ = sift_pg_plan_read_maxalign_3_6(dsm.as_ptr().cast(), out.as_mut_ptr().cast());
    }
    out
}
pub(crate) fn join_dsm_add_stats(dsm: PgRef<'_, SiftJoinParDsm>, stats: &CSiftGraceStats) {
    unsafe {
        let _ = sift_pg_plan_read_pg_atomic_fetch_add_u32(dsm.as_ptr().cast(), ptr::from_ref(stats).cast());
    }
}
pub(crate) fn join_dsm_read_stats(dsm: PgRef<'_, SiftJoinParDsm>) -> (u32, CSiftGraceStats) {
    let mut stats = CSiftGraceStats::default();
    let workers = unsafe { sift_pg_plan_read_pg_atomic_read_u64(dsm.as_ptr().cast(), (&raw mut stats).cast()) as u32 };
    (workers, stats)
}
pub(crate) fn join_dsm_add_worker(dsm: PgRef<'_, SiftJoinParDsm>) {
    unsafe {
        let _ = sift_pg_plan_read_pg_atomic_fetch_add_u32_3_9(dsm.as_ptr().cast());
    }
}
pub(crate) fn plan_disabled_cost(p0: *const sift_abi::PgNode, p1: *const sift_abi::PgNode) -> u64 {
    unsafe { sift_pg_plan_read_plan_disabled(p0.cast(), p1.cast()) }
}
pub(crate) fn bin_fields(spec: &CSiftAggSpec, key_idx: c_int) -> Option<(i32, i64, bool)> {
    let mut out = [0u64; 4];
    let ok = unsafe {
        sift_pg_plan_read_agg_key_bin(ptr::from_ref(spec).cast(), out.as_mut_ptr().cast(), 10 + i64::from(key_idx))
    };
    (ok != 0).then(|| (out[0] as i32, out[1] as i64, out[2] != 0))
}
pub(crate) fn agg_plan_fields(p: &CAggPlan) -> [u64; 16] {
    let mut out = [0u64; 16];
    unsafe {
        let _ = sift_pg_plan_read_f64_u64_6_0(ptr::from_ref(p).cast(), out.as_mut_ptr().cast());
    }
    out
}
pub(crate) fn agg_plan_seed_fields(p: &CAggPlan) -> [u64; 11] {
    let mut out = [0u64; 11];
    unsafe {
        let _ = sift_pg_plan_read_min(ptr::from_ref(p).cast(), out.as_mut_ptr().cast());
    }
    out
}
pub(crate) fn allow_batches(p: &CAggPlan) {
    unsafe {
        let _ = sift_pg_plan_read_batch_ok(ptr::from_ref(p).cast());
    }
}
pub(crate) fn two_input_states(ps: PgRef<'_, pg_sys::PlanState>) -> [*mut sift_abi::PgList; 4] {
    let mut out: [*mut sift_abi::PgList; 4] = [ptr::null_mut(); 4];
    unsafe {
        let _ = sift_pg_plan_read_agg_two_input_states(ps.as_ptr().cast(), out.as_mut_ptr().cast());
    }
    out
}
pub(crate) fn bind_relation_leaves(rel: &HostRel, leaves: &mut CSiftAggLeaves) -> bool {
    unsafe { sift_pg_plan_read_table(rel.as_ptr().cast(), ptr::from_mut(leaves).cast()) != 0 }
}
pub(crate) fn scope_show_fields(s: PgRef<'_, SiftScopeShow>) -> [u64; 9] {
    let mut out = [0u64; 9];
    unsafe {
        let _ = sift_pg_plan_read_scope_spec(s.as_ptr().cast(), out.as_mut_ptr().cast());
    }
    out
}
pub(crate) fn prunes_partitions_at_start(p: &CAggPlan) -> bool {
    unsafe { sift_pg_plan_read_agg_part_prune_at_start(ptr::from_ref(p).cast()) != 0 }
}
pub(crate) fn heap_vet_stats(stats: PgRef<'_, SiftHeapVetStats>) -> [u64; 8] {
    let mut out = [0u64; 8];
    unsafe {
        let _ = sift_pg_plan_read_heap_vet_rows(stats.as_ptr().cast(), out.as_mut_ptr().cast());
    }
    out
}
pub(crate) fn spec_part_source(p: &CAggPlan, leaf: PgRef<'_, pg_sys::RelOptInfo>, k: usize) -> u64 {
    unsafe { sift_pg_plan_read_agg_spec_part_oid(ptr::from_ref(p).cast(), leaf.as_ptr().cast(), k as i64) }
}
pub(crate) fn index_key_at(leaf: PgRef<'_, pg_sys::RelOptInfo>, oid: u32, col: usize) -> u64 {
    leaf.indexlist()
        .of::<pg_sys::IndexOptInfo>()
        .find(|ix| ix.indexoid() == oid)
        .and_then(|ix| ix.key_columns().get(col))
        .map_or(0, |k| i64::from(k) as u64)
}
