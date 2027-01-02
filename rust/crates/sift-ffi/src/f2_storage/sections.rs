use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::handles::{SiftApiRel, SiftPart};
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID, NUMERICOID, TEXTOID};
use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::cpu::{sift_cpu, sift_simd_level_name};
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::pg::sql_call::CallArgs;
use sift_pg_base::sys::pg::{self, XIDOID};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::am::index_api::sift_col_rel;
use sift_pg_col::am::index_options::CSiftColRel;
use sift_pg_f2_storage::host::{MaintStatusInfo, SectionsHost, ShrinkInfo, SiftScopeMetaC, WorkerStateInfo};
use sift_pg_f2_storage::manifest::core_f2::sift_f2_maintenance_busy;
use sift_pg_f2_storage::manifest::fsm::entry::{
    sift_fsm_quarantine_peek, sift_fsm_reclaim_blocker, sift_fsm_tail_blocker,
};
use sift_pg_f2_storage::manifest::fsm::rt_release::sift_fsm_check;
use sift_pg_f2_storage::manifest::fsm::shrink::sift_fsm_tail_policy;
use sift_pg_f2_storage::manifest::mf::rt_parts::sift_manifest_check;
use sift_pg_f2_storage::manifest::mf::rt_read::sift_rs_manifest_read_range_impl;
use sift_pg_f2_storage::manifest::prog_vm_rt::{CSiftF2Trace, sift_f2_say_maintain, sift_f2_trace_begin};
use sift_pg_f2_storage::storage::compact::runner::pg_try::CSiftCompactChain;
use sift_pg_f2_storage::storage::compact::runner::plan_api::sift_compact_plan_chained_cut;
use sift_pg_f2_storage::storage::compact::runner::vac::maint_api::sift_f2_compact_policy;
use sift_pg_f2_storage::storage::part::prune::time_bounds::sift_f2_rel_cut;
use sift_pg_f2_storage::storage::root::check::blocks::sift_f2_check_blocks;
use sift_pg_f2_storage::storage::root::check::heap::{sift_f2_check_heap, sift_f2_check_keys};
use sift_pg_f2_storage::storage::root::dml::track::sift_f2_track_state;
use sift_pg_f2_storage::storage::root::journal::ops::sift_f2_journal_check;
use sift_pg_f2_storage::storage::root::leaf::sift_f2_col_clustering;
use sift_pg_f2_storage::storage::root::maint::inspect::{CInspRelInfo, CInspScopeLens};
use sift_pg_f2_storage::storage::root::rel::meta_ops::sift_col_meta_read;
use sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel;
use sift_pg_f2_storage::storage::tier::build_anchor::sift_tier_check_remote;
use sift_pg_f2_storage_maint::storage::compact::runner::vac::run_api::sift_f2_vacuum_run;
use sift_pg_runtime::crt::errctx_extlock::sift_errctx_push_diagnostic;
use sift_pg_runtime::crt::host::memory_transactions::sift_check_step;
use sift_pg_runtime::crt::host::sql::{sift_api_check_desc, sift_api_close, sift_api_open};
use sift_pg_runtime::crt::host::sql_inspect::{sift_check_inspect, sift_inspect_expect, sift_inspect_require_ready};
use sift_pg_runtime::crt::host::worker_par::sift_check_maintain;
use sift_pg_runtime::crt::memtrack::sift_mem_budget_bytes;
use sift_pg_runtime::crt::worker::sift_job_name;
use sift_pg_runtime::csys::sql_api::CApiRel;
use sift_pg_runtime::maint::core_ops_req::sift_try_open_index_under;
use sift_pg_runtime::maint::inspect_sql::sift_maint_collect_blockers;
use sift_pg_runtime::maint::pace_crash::sift_maint_standby_blocks_tail;
use sift_pg_runtime::maint::table::sift_maint_rel_state;
use sift_pg_runtime::root::col::types::{sift_col_leaf_path, sift_col_leaf_type};
use sift_pg_table::cd::api::sift_partition_check;

const XID8OID: u32 = 5069;
const SIFT_SMETA_OPEN_LAZY_TOPK: u32 = 1;
const SIFT_CHECK_WHOLE: u64 = 0;
const SIFT_JOB_NONE: c_int = 0;
const SIFT_F2_VACUUM_FULL: c_int = 1;
const SIFT_COLK_SCALAR: u8 = 0;
const SIFT_API_BM25: u32 = 0;
const SIFT_API_COL: u32 = 1;
const SIFT_API_PROJ: u32 = 4;
const SIFT_FMT_EMPTY: u32 = 0;
const SIFT_SKIP_NONE: u32 = 0;
const TYPALIGN_INT: c_char = b'i' as c_char;
const ERRCODE_UNDEFINED_TABLE: c_int = sift_f1_store::store_host_wire_types::make_sqlstate(*b"42P01") as c_int;

#[cfg(feature = "testing")]
unsafe extern "C-unwind" {
    static mut sift_test_col_open_gate: c_int;
    fn sift_test_hold(key: i64);
}

#[inline]
unsafe fn raise_rel_missing(relid: pg::Oid) -> ! {
    // SAFETY: called inside a PG error-trapped context.
    unsafe {
        if pg::errstart(pg::ERROR, ptr::null()) {
            pg::errcode(ERRCODE_UNDEFINED_TABLE);
            pg::errmsg_internal(c"relation with OID %u does not exist".as_ptr(), relid);
            pg::errfinish(c"sections.rs".as_ptr(), 0, ptr::null());
        }
        core::hint::unreachable_unchecked()
    }
}

unsafe fn mt_open_f2(relid: pg::Oid, lock: pg::LOCKMODE, worker: bool) -> pg::Relation {
    // SAFETY: called inside `pg_try_call`.
    unsafe {
        sift_inspect_expect(relid, if worker { ptr::null() } else { c"sift_col".as_ptr() }, ptr::null());
        let rel = if worker {
            if !pg::ConditionalLockRelationOid(relid, pg::AccessShareLock) {
                return ptr::null_mut();
            }
            let r = pg::try_relation_open(relid, pg::NoLock);
            if r.is_null() {
                pg::UnlockRelationOid(relid, pg::AccessShareLock);
                return ptr::null_mut();
            }
            r
        } else {
            let r = sift_try_open_index_under(relid, lock, pg::AccessShareLock).cast::<pg::RelationData>();
            if r.is_null() {
                raise_rel_missing(relid);
            }
            r
        };
        sift_check_inspect(pg::RelationGetRelid(rel));
        if !worker {
            sift_inspect_require_ready(rel.cast());
        }
        rel
    }
}

unsafe extern "C" fn check_fsm(arg: *mut c_void) {
    // SAFETY: `arg` is a live `HostRel`.
    unsafe {
        let _ = sift_fsm_check(&*arg.cast::<HostRel>());
    }
}

unsafe extern "C" fn check_manifest(arg: *mut c_void) {
    // SAFETY: `arg` is a live `HostRel`.
    unsafe {
        let _ = sift_manifest_check(&*arg.cast::<HostRel>());
    }
}

unsafe extern "C" fn check_partitions(arg: *mut c_void) {
    // SAFETY: `arg` is a live `HostRel`.
    unsafe {
        let rel = &*arg.cast::<HostRel>();
        let mr = sift_rs_manifest_read_range_impl(rel, None, None);
        for i in 0..mr.n.max(0) as usize {
            sift_partition_check(Some(rel), Some(&*mr.entries.add(i).cast()));
        }
    }
}

unsafe extern "C" fn check_tier(arg: *mut c_void) {
    // SAFETY: `arg` is a live `HostRel`.
    unsafe {
        sift_tier_check_remote(&*arg.cast::<HostRel>());
    }
}

unsafe extern "C" fn check_blocks(arg: *mut c_void) {
    // SAFETY: `arg` is a live `HostRel`.
    unsafe {
        sift_f2_check_blocks(&*arg.cast::<HostRel>());
    }
}

unsafe extern "C" fn check_keys(arg: *mut c_void) {
    // SAFETY: `arg` is a live `HostRel`.
    unsafe {
        let _ = sift_f2_check_keys(arg.cast());
    }
}

unsafe extern "C" fn check_journal(arg: *mut c_void) {
    // SAFETY: `arg` is a live `HostRel`.
    unsafe {
        sift_f2_journal_check(&*arg.cast::<HostRel>());
    }
}

unsafe extern "C" fn check_heap(arg: *mut c_void) {
    // SAFETY: `arg` is a live `HostRel`.
    unsafe {
        sift_f2_check_heap(&*arg.cast::<HostRel>());
    }
}

fn check_relation(ck: *mut c_void, rel: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `ck` and `rel` are valid for the duration of the check steps.
    unsafe {
        pg_try_call(|| {
            let steps: [unsafe extern "C" fn(*mut c_void); 6] =
                [check_fsm, check_manifest, check_partitions, check_tier, check_blocks, check_keys];
            for step in steps {
                if !sift_check_step(ck.cast(), SIFT_CHECK_WHOLE, step, rel.as_ptr().cast()) {
                    break;
                }
            }
        })
    }
}

fn check_journal_step(ck: *mut c_void, rel: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `ck` and `rel` are valid.
    unsafe {
        pg_try_call(|| {
            let _ = sift_check_step(ck.cast(), SIFT_CHECK_WHOLE, check_journal, rel.as_ptr().cast());
        })
    }
}

fn check_heap_step(ck: *mut c_void, rel: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `ck` and `rel` are valid.
    unsafe {
        pg_try_call(|| {
            let _ = sift_check_step(ck.cast(), SIFT_CHECK_WHOLE, check_heap, rel.as_ptr().cast());
        })
    }
}

fn verify(rel: &HostRel, heap: bool) -> Result<(), SiftError> {
    // SAFETY: `rel` is a live relation; PG error traps catch any failure.
    unsafe {
        pg_try_call(|| {
            let raw = rel.as_ptr().cast::<c_void>();
            check_fsm(raw);
            check_manifest(raw);
            check_partitions(raw);
            check_tier(raw);
            check_blocks(raw);
            let keys = sift_f2_check_keys(rel.as_ptr());
            let relname = pg::RelationGetRelationName(rel.as_ptr().cast());
            if pg::errstart(pg::NOTICE, ptr::null()) {
                pg::errmsg_internal(c"sift_col index \"%s\": %s".as_ptr(), relname, keys);
                pg::errfinish(c"sections.rs".as_ptr(), 0, ptr::null());
            }
            check_journal(raw);
            if heap {
                check_heap(raw);
            }
        })
    }
}

fn diagnostic_open(
    fcinfo: Option<&HostCallInfo>,
    indexoid: u32,
    ctx: *mut c_void,
) -> Result<(*mut HostRel, bool), SiftError> {
    // SAFETY: `fcinfo` (when present) and `ctx` are live for the SQL call.
    unsafe {
        let (idx, heap) = pg_try_call(|| {
            let rid = match fcinfo {
                Some(fc) => fc.args().value::<u32>(0),
                None => indexoid,
            };
            let rel = mt_open_f2(rid, pg::AccessShareLock, false);
            sift_check_maintain(pg::RelationGetRelid(rel));
            let heap = fcinfo.is_some_and(|fc| fc.args().value::<bool>(1));
            (rel, heap)
        })?;
        sift_errctx_push_diagnostic(ctx.cast(), pg::RelationGetRelid(idx));
        Ok((idx.cast(), heap))
    }
}

fn open(fcinfo: &HostCallInfo, mode: i32) -> Result<(*mut HostRel, u32), SiftError> {
    // SAFETY: `fcinfo` is a live SQL call.
    unsafe {
        pg_try_call(|| {
            let rid = fcinfo.args().value::<u32>(0);
            let rel = if mode == 3
                && (pg::get_rel_relkind(rid) != pg::RELKIND_INDEX as c_char
                    || crate::f2::preagg::pdl::derived_bind::sift_am_oid_is_derived(pg::get_rel_relam(rid)))
            {
                sift_inspect_expect(rid, ptr::null(), ptr::null());
                sift_check_inspect(rid);
                let r = pg::try_relation_open(rid, pg::AccessShareLock);
                if r.is_null() {
                    raise_rel_missing(rid);
                }
                r
            } else {
                mt_open_f2(rid, pg::AccessShareLock, mode == 2)
            };
            let blocks =
                if !rel.is_null() { pg::RelationGetNumberOfBlocksInFork(rel, pg::ForkNumber::MAIN_FORKNUM) } else { 0 };
            (rel.cast(), blocks)
        })
    }
}

fn srf(fcinfo: &HostCallInfo, shape: i32) -> Result<*mut c_void, SiftError> {
    const BREAKDOWN: [u32; 4] = [TEXTOID, INT8OID, NUMERICOID, NUMERICOID];
    const SECTIONS: [u32; 3] = [TEXTOID, TEXTOID, INT8OID];
    const GRANULES: [u32; 11] =
        [INT8OID, INT8OID, INT4OID, INT4OID, INT4OID, INT4OID, BOOLOID, BOOLOID, BOOLOID, XIDOID, XIDOID];
    // SAFETY: `fcinfo` is a live SQL call.
    unsafe {
        pg_try_call(|| {
            pg::InitMaterializedSRF(fcinfo.as_ptr().cast(), 0);
            let rsi = (*fcinfo.as_ptr().cast::<pg::FunctionCallInfoBaseData>()).resultinfo.cast::<pg::ReturnSetInfo>();
            let desc = (*rsi).setDesc.cast();
            if shape == 1 {
                sift_api_check_desc(desc, BREAKDOWN.as_ptr(), 4, 4);
            } else if shape == 2 {
                sift_api_check_desc(desc, SECTIONS.as_ptr(), 3, 3);
            } else if shape == 3 {
                sift_api_check_desc(desc, GRANULES.as_ptr(), 11, 11);
            }
            rsi.cast()
        })
    }
}

fn schema(rel: &HostRel) -> Result<(i32, *const c_char), SiftError> {
    // SAFETY: `rel` is an open sift_col relation.
    unsafe {
        pg_try_call(|| {
            let col_rel = sift_col_rel(rel.as_ptr()).cast::<CSiftColRel>();
            let ncols = (*(*col_rel).schema).ncols() as i32;
            let simd = sift_simd_level_name(sift_cpu.active.load(Ordering::Relaxed));
            (ncols, simd)
        })
    }
}

fn job_name(job: i32) -> *const c_char {
    let name = sift_job_name(job);
    if name.is_null() { c"".as_ptr() } else { name }
}

fn check_maintain(rel: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `rel` is an open relation.
    unsafe { pg_try_call(|| sift_check_maintain(pg::RelationGetRelid(rel.as_ptr().cast()))) }
}

fn clustering(fcinfo: &HostCallInfo) -> Result<usize, SiftError> {
    pg_try_call(|| sift_f2_col_clustering(fcinfo.as_ptr()))
}

fn maintain(fcinfo: &HostCallInfo) -> Result<usize, SiftError> {
    // SAFETY: `fcinfo` is a live SQL call.
    unsafe {
        pg_try_call(|| {
            pg::PreventCommandIfReadOnly(c"sift.col_maintain()".as_ptr());
            pg::PreventCommandDuringRecovery(c"sift.col_maintain()".as_ptr());
            let mut info: pg::IndexVacuumInfo = core::mem::zeroed();
            info.index = mt_open_f2(fcinfo.args().value::<u32>(0), pg::ShareUpdateExclusiveLock, false);
            sift_check_maintain(pg::RelationGetRelid(info.index));
            let mut trace: CSiftF2Trace = core::mem::zeroed();
            sift_f2_trace_begin(&mut trace, info.index.cast(), SIFT_JOB_NONE, true);
            sift_f2_vacuum_run(Some(&mut info), None, SIFT_F2_VACUUM_FULL);
            sift_f2_say_maintain(Some(&trace));
            pg::index_close(info.index, pg::AccessShareLock);
            1usize
        })
    }
}

fn leaf(rel: &HostRel, col: i32) -> Result<(bool, *const c_char, *const c_char), SiftError> {
    // SAFETY: `rel` is an open sift_col relation and `col` is a valid leaf index.
    unsafe {
        pg_try_call(|| {
            let col_rel = sift_col_rel(rel.as_ptr()).cast::<CSiftColRel>();
            let d = &(*(*col_rel).schema).cols()[col as usize];
            let rd_att = (*rel.as_ptr().cast::<pg::RelationData>()).rd_att.cast::<sift_abi::PgTupleDesc>();
            let scalar = d.kind == SIFT_COLK_SCALAR;
            let path = sift_col_leaf_path(rd_att.as_ref(), Some(d));
            let type_name = sift_col_leaf_type(rd_att.as_ref(), Some(d));
            (scalar, path.cast_const(), type_name.cast_const())
        })
    }
}

fn column_name(rel: &HostRel, col: i32) -> Result<*const c_char, SiftError> {
    // SAFETY: `rel` is an open sift_col relation and `col` is a valid leaf index.
    unsafe {
        pg_try_call(|| {
            let col_rel = sift_col_rel(rel.as_ptr()).cast::<CSiftColRel>();
            let d = &(*(*col_rel).schema).cols()[col as usize];
            if let Some(path) = d.path()
                && !path.is_empty()
            {
                path.as_ptr()
            } else {
                let rd_att = (*rel.as_ptr().cast::<pg::RelationData>()).rd_att;
                let att = pg::TupleDescAttr(rd_att, usize::try_from(d.attno - 1).unwrap_or(0));
                (*att).attname.data.as_ptr()
            }
        })
    }
}

fn tracking(rel: &HostRel) -> Result<(bool, bool, bool), SiftError> {
    // SAFETY: `rel` is an open sift_col relation.
    unsafe {
        pg_try_call(|| {
            #[cfg(feature = "testing")]
            sift_test_hold(i64::from(sift_test_col_open_gate));
            let (mut active, mut sealed) = (false, false);
            sift_f2_track_state(rel, &mut active, &mut sealed);
            let enabled = sift_pg_f1::root::rowkey::sift_col_track_on(rel.as_ptr());
            (enabled, active, sealed)
        })
    }
}

fn plan_cut(rel: &HostRel, parts: *const c_void, n: i32, part_id: u64, crowded: bool) -> Result<i32, SiftError> {
    // SAFETY: `rel` is open and `parts` points to `n` part descriptors.
    unsafe {
        pg_try_call(|| {
            let mut chain: CSiftCompactChain = FromZeros::new_zeroed();
            chain.policy = sift_f2_compact_policy(rel.as_ptr());
            chain.l0_crowded = crowded;
            chain.rel = rel.as_ptr();
            chain.part_id = part_id;
            let cut = sift_f2_rel_cut(sift_f2_rel(rel.as_ptr()).cast());
            let mut groups: c_int = 0;
            let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1);
            let _ = sift_compact_plan_chained_cut(
                parts.cast(),
                n,
                budget as u64,
                Some(&*(&raw const cut).cast()),
                Some(&chain),
                Some(&mut groups),
            );
            groups
        })
    }
}

fn maint_status(rel: &HostRel) -> Result<MaintStatusInfo, SiftError> {
    // SAFETY: `rel` is an open index relation.
    unsafe {
        pg_try_call(|| {
            let oid = (*(*rel.as_ptr().cast::<pg::RelationData>()).rd_index).indrelid;
            let tab = pg::pgstat_fetch_stat_tabentry(oid);
            let mut blk = [0usize; 6];
            let nblk = sift_maint_collect_blockers(rel.as_ptr(), blk.as_mut_ptr());
            let blockers =
                pg::PointerGetDatum(pg::construct_array(blk.as_mut_ptr(), nblk, TEXTOID, -1, false, TYPALIGN_INT))
                    as u64;
            let mut info = MaintStatusInfo {
                heap: oid,
                blockers,
                has_stats: !tab.is_null(),
                vacuumed: false,
                last_vacuum: 0,
                changes: 0,
                threshold: 0,
            };
            if !tab.is_null() {
                let t = &*pg::pgstat_tab_entry_fields(tab);
                let scaled = pg::autovacuum_vac_scale * (t.live_tuples.max(0) as f64);
                info.vacuumed = t.last_vacuum_time != 0 || t.last_autovacuum_time != 0;
                info.last_vacuum = t.last_vacuum_time.max(t.last_autovacuum_time);
                info.changes = t.dead_tuples.max(0) + t.ins_since_vacuum.max(0);
                info.threshold = i64::from(pg::autovacuum_vac_thresh) + scaled as i64;
            }
            info
        })
    }
}

fn worker_state(
    rel: &HostRel,
    caught: u32,
    reason: *const c_char,
    failures: u32,
    last_error: u32,
    message: *const c_char,
) -> Result<WorkerStateInfo, SiftError> {
    // SAFETY: `rel`, `reason`, and `message` are valid for the call.
    unsafe {
        pg_try_call(|| {
            let q = sift_maint_rel_state(pg::RelationGetRelid(rel.as_ptr().cast()));
            let mut code = if q.last_sqlstate != 0 { q.last_sqlstate } else { caught };
            if failures != 0 {
                code = last_error;
            }
            let running = q.running || sift_f2_maintenance_busy(rel.as_ptr());
            let skipped = q.next_retry != 0 && q.last_skip != SIFT_SKIP_NONE;
            let detail = if failures != 0 && !message.is_null() && *message != 0 {
                message
            } else if q.err_detail[0] != 0 {
                pg::pstrdup(q.err_detail.as_ptr().cast()).cast_const()
            } else {
                pg::pstrdup(reason).cast_const()
            };
            let sqlstate = pg::unpack_sql_state(code as c_int);
            WorkerStateInfo { retry: q.next_retry, code, running, skipped, detail, sqlstate }
        })
    }
}

fn shrink(fcinfo: &HostCallInfo, rel: &HostRel, empty: bool) -> Result<ShrinkInfo, SiftError> {
    const TYPES: [u32; 8] = [INT8OID, XID8OID, XID8OID, XID8OID, BOOLOID, TEXTOID, TEXTOID, TEXTOID];
    // SAFETY: `fcinfo` and `rel` are live.
    unsafe {
        pg_try_call(|| {
            let mut desc: pg::TupleDesc = ptr::null_mut();
            if pg::get_call_result_type(fcinfo.as_ptr().cast(), ptr::null_mut(), &mut desc) != pg::TYPEFUNC_COMPOSITE {
                if pg::errstart(pg::ERROR, ptr::null()) {
                    pg::errmsg_internal(c"sift_internal.shrink_detail must return a row".as_ptr());
                    pg::errfinish(c"sections.rs".as_ptr(), 0, ptr::null());
                }
            }
            sift_api_check_desc(desc.cast(), TYPES.as_ptr(), 6, 8);
            let mut info = ShrinkInfo {
                blocks: 0,
                min_safe: 0,
                horizon: 0,
                standby_hz: 0,
                vac_reading: false,
                standby_blocks: false,
                blocker: ptr::null(),
                tail: ptr::null(),
                policy: ptr::null(),
            };
            if !empty {
                let p = sift_fsm_quarantine_peek(rel);
                info.blocks = p.blocks;
                info.min_safe = p.min_safexid;
                info.horizon = p.horizon;
                info.standby_hz = p.standby_horizon;
                info.vac_reading = p.vacuum_reading;
                info.standby_blocks = sift_maint_standby_blocks_tail();
                info.blocker = sift_fsm_reclaim_blocker(rel, &p);
                info.tail = crate::sys::crt::misc::sift_shrink_block_name(sift_fsm_tail_blocker(rel) as u32);
                info.policy = sift_fsm_tail_policy();
            }
            info
        })
    }
}

fn inspect_open(relid: u32) -> Result<(*mut SiftApiRel, CInspRelInfo), SiftError> {
    // SAFETY: allocates in CurrentMemoryContext and opens the relation under `pg_try_call`.
    unsafe {
        pg_try_call(|| {
            let handle = pg::palloc(size_of::<CApiRel>()).cast::<CApiRel>();
            *handle = sift_api_open(relid, pg::AccessShareLock);
            let h = &*handle;
            let is_col = h.am == SIFT_API_COL;
            let ncols = if is_col {
                let col_rel = sift_col_rel(h.rel).cast::<CSiftColRel>();
                (*(*col_rel).schema).ncols() as i32
            } else {
                0
            };
            let info = CInspRelInfo {
                rel: h.rel,
                am: h.am as c_int,
                is_derived: h.am >= 2 && h.am <= 4,
                is_empty: h.peek.status == SIFT_FMT_EMPTY,
                is_col,
                ncols,
                major: h.peek.major,
                is_bm25: h.am == SIFT_API_BM25,
                is_proj: h.am == SIFT_API_PROJ,
            };
            (handle.cast(), info)
        })
    }
}

fn inspect_close(handle_buf: *mut SiftApiRel) {
    // SAFETY: `handle_buf` was allocated by `inspect_open`.
    unsafe {
        let handle = handle_buf.cast::<CApiRel>();
        sift_api_close(handle.as_mut(), pg::AccessShareLock);
        pg::pfree(handle_buf.cast());
    }
}

fn scope_lens(rel: &HostRel, part: *const SiftPart) -> Result<Option<CInspScopeLens>, SiftError> {
    // SAFETY: `rel` and `part` are live for the call.
    unsafe {
        pg_try_call(|| {
            let mut m: SiftScopeMetaC = FromZeros::new_zeroed();
            let opened = sift_pg_f2_scope::scope::store::cow::api::sift_f2_scope_open_part(
                rel.as_ptr(),
                part.cast(),
                (&raw mut m).cast(),
                SIFT_SMETA_OPEN_LAZY_TOPK,
            );
            if !opened {
                return None;
            }
            let cr = &*m.chunk_reader.cast::<sift_pg_f2_scope::scope::store::chunk::tree_types::CScopeChunkReader>();
            let lens = CInspScopeLens {
                has_cow: !cr.cow.is_null(),
                em_len: cr.em_len,
                total_len: m.len,
                l0: m.l0.len(),
                l1: m.l1.len(),
                l2: m.l2.len() + m.l2_year.len(),
                dayblocks: m.dayblocks.len(),
                topk: if m.topk_packed.get() { m.topk_stored.get() } else { m.topk.len() },
                monthmap: m.monthmap.len(),
            };
            sift_pg_f2_scope::cube::route_api::object::sift_scope_meta_close((&raw mut m).cast());
            Some(lens)
        })
    }
}

fn derived_parts(
    rel: &HostRel,
    visit: unsafe extern "C" fn(
        *mut HostRel,
        u64,
        *const sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc,
        *mut c_void,
    ),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `rel` is an open derived relation.
    unsafe {
        pg_try_call(|| {
            let meta = sift_col_meta_read(rel.as_ptr());
            let _ = sift_pg_f2_scope::preagg::derived_maint_api::inspect::sift_derived_inspect_parts(
                rel.as_ptr(),
                (&raw const meta).cast(),
                Some(core::mem::transmute(visit)),
                arg,
            );
        })
    }
}

fn maint_is_busy(rel: &HostRel) -> bool {
    // SAFETY: `rel` is an open relation.
    unsafe { sift_f2_maintenance_busy(rel.as_ptr()) }
}

pub(super) const SECTIONS_HOST: SectionsHost = SectionsHost {
    check_relation,
    check_journal: check_journal_step,
    check_heap: check_heap_step,
    verify,
    diagnostic_open,
    open,
    srf,
    schema,
    job_name,
    check_maintain,
    clustering,
    maintain,
    leaf,
    column_name,
    tracking,
    plan_cut,
    maint_status,
    worker_state,
    shrink,
    inspect_open,
    inspect_close,
    scope_lens,
    derived_parts,
    maint_is_busy,
};
