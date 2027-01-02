//! PostgreSQL host helpers ported from `postgres/buf/derived/deps.c` for compaction and vacuum.

use crate::f2::consts::{SIFT_COMPAT_PACK_OWNERS, SIFT_MK_TAIL_SHRINK};
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::structs::CSiftF2Store;
use crate::f2::storage::root::rel::meta_ops::sift_col_meta_read;
use crate::host::{CSiftPreaggPart, SiftPreaggPlan};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use sift_abi::handles::{SiftPreaggDecl, SiftPreaggPart};
use sift_abi::{HostRel, PgSharedFileSet, SiftErrBuf, SiftStatus};
use sift_host::sift_abi_types::CSiftMaintOptions;
use sift_host::{SiftError, SqlState};
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::error::pg_ereport;
use sift_pg_base::pg::externs::{self as pge, sift_catalog};
use sift_pg_base::pg::{pg_try_call, server as pgs};
use sift_pg_sys::pg::{self, BufferAccessStrategyData};

const SIFT_COL_DELTA_MAX_PAGES: i64 = 60_000;
const SIFT_COL_DELTA_HIGH_FOLD_BUDGET: i64 = 16 * 1024 * 1024;
const SIFT_COMPACT_L0_MAX: i64 = sift_f2_compact::tiered::SIFT_COMPACT_L0_MAX as i64;
const SIFT_COMPACT_FOREGROUND: c_int = 0;
const TIMESTAMPTZOID: u32 = 1184;
const O_RDONLY: c_int = 0;

#[repr(C)]
struct CSiftParLeader {
    pcxt: *mut pg::ParallelContext,
    aux_workers: c_int,
    paced: bool,
    snapshot: pg::Snapshot,
    shared: *mut c_void,
    parts: *mut c_void,
}

#[repr(C)]
struct CSiftDerivedOptions {
    maintenance: CSiftMaintOptions,
    delay: c_int,
    threshold: c_int,
    scale: f64,
    base: c_int,
    populate: c_int,
    refresh: c_int,
}

#[repr(C)]
struct CSiftPreaggIndexOptions {
    common: CSiftDerivedOptions,
    measures: c_int,
    sketches: c_int,
    unnest: c_int,
    dims: c_int,
    list_lookup: c_int,
    element_enum: c_int,
    grouping_sets: c_int,
    granularity: c_int,
}

unsafe extern "C" {
    static mut sift_stat_v: i64;
    #[cfg(feature = "testing")]
    static sift_test_dsm_fail: *const c_char;
}

/// The vacuum ring as the strategy of maintenance reads. Dropping it puts the previous strategy back.
#[repr(transparent)]
#[derive(Debug)]
pub struct MaintRing(*mut BufferAccessStrategyData);

impl MaintRing {
    pub fn open() -> Self {
        let prev = unsafe { pge::sift_maint_ring };
        (crate::host::bindings().maint.sift_maint_ring_open)();
        Self(prev)
    }
}

impl Drop for MaintRing {
    fn drop(&mut self) {
        unsafe { pge::sift_maint_ring = self.0 };
    }
}

#[cfg(feature = "testing")]
pub fn test_maint_ring() -> bool {
    let ring = MaintRing::open();
    let used = unsafe { !pge::sift_maint_ring.is_null() };
    drop(ring);
    used
}

#[inline]
fn write_err_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}

pub fn sift_f2c_par_read_wide(
    fs: *mut PgSharedFileSet,
    share: u32,
    n: u32,
    dst: *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe {
        pg_try_call(|| {
            let name = std::ffi::CString::new(format!("sift_compact_wide.{share}")).unwrap_or_default();
            let f =
                pg::BufFileOpenFileSet(&raw mut (*fs.cast::<pg::SharedFileSet>()).fs, name.as_ptr(), O_RDONLY, false);
            pg::BufFileReadExact(f, dst.cast(), (n as usize) * size_of::<CExtent>());
            pg::BufFileClose(f);
        })
    };
    write_err_status(res, err)
}

pub fn sift_f2c_par_dsm_fail(tag: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| {
        #[cfg(feature = "testing")]
        // SAFETY: `sift_test_dsm_fail` and `tag` are null-checked before reading as C strings.
        unsafe {
            if !sift_test_dsm_fail.is_null() && !tag.is_null() {
                let hay = cstr_or_empty(sift_test_dsm_fail);
                let needle = cstr_or_empty(tag);
                if hay.contains(needle) {
                    pg_ereport(
                        pg::ERROR,
                        SqlState::new(b"53100"),
                        &format!("sift test: parallel compaction injected failure ({needle})"),
                        None,
                    );
                }
            }
        }
        let _ = tag;
    });
    write_err_status(res, err)
}

pub fn sift_f2v_par_leader_ptrs(ldr: *mut sift_abi::HostParallelLeader, sh: *mut *mut c_void, pt: *mut *mut c_void) {
    unsafe {
        let l = &*ldr.cast::<CSiftParLeader>();
        *sh = l.shared;
        *pt = l.parts;
    }
}

pub fn sift_f2c_hyb_copy_preagg_plan(
    pa: *mut u8,
    pp0: *const SiftPreaggPart,
    decl: *const SiftPreaggDecl,
    nc: c_int,
    extrema: bool,
) {
    unsafe {
        let pa = &mut *pa.cast::<SiftPreaggPlan>();
        let pp = &*pp0.cast::<CSiftPreaggPart>();
        let ncubes = usize::from(pp.ncubes);
        pa.ncubes = ncubes as c_int;
        pa.ncols = nc;
        pa.extrema_counts = extrema;
        for k in 0..ncubes {
            pa.cube[k] = pp.cube[k];
            pa.sketches[k] = pp.sketches[k];
            if (crate::host::bindings().preagg.sift_preagg_cube_declared)(
                decl.cast::<sift_pg_table::types::SiftPreaggDecl>().as_ref(),
                &pp.cube[k],
            ) {
                pa.exempt |= 1u64 << k;
            }
        }
    }
}

pub fn sift_f2c_preagg_am() -> u32 {
    unsafe { (*sift_catalog()).preagg_am }
}

pub fn sift_f2c_preagg_heap(rel: *mut HostRel, out: *mut *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let res = unsafe {
        pg_try_call(|| {
            let r = rel.cast::<pg::RelationData>();
            let idx = (*r).rd_index;
            if !idx.is_null() {
                let indrelid = (*idx).indrelid;
                let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::RELOID, indrelid as usize);
                if tup.is_null() {
                    pg_ereport(
                        pg::ERROR,
                        SqlState::new(b"42P01"),
                        &format!("relation with OID {indrelid} does not exist"),
                        None,
                    );
                } else {
                    pg::ReleaseSysCache(tup);
                }
                *out = pgs::table_open(indrelid, pg::AccessShareLock as c_int);
            } else {
                *out = rel;
            }
        })
    };
    write_err_status(res, err)
}

pub fn sift_f2c_index_am(oid: u32) -> u32 {
    unsafe {
        let rel = pg::RelationIdGetRelation(oid);
        if rel.is_null() {
            return pg::InvalidOid;
        }
        let am = (*(*rel).rd_rel).relam;
        pg::RelationClose(rel);
        am
    }
}

pub fn sift_f2c_needs_dicts(idx: *mut HostRel) -> bool {
    unsafe {
        let r = idx.cast::<pg::RelationData>();
        let mut needs = false;
        if !(*r).rd_options.is_null() {
            let o = &*(*r).rd_options.cast::<CSiftPreaggIndexOptions>();
            needs = o.measures != 0
                || o.sketches != 0
                || o.unnest != 0
                || o.dims != 0
                || o.list_lookup != 0
                || o.element_enum != 0;
        }
        if !needs {
            let desc = (*r).rd_att;
            let natts = sift_pg_sys::pg_tupdesc_natts(desc.cast());
            let indkey = (*(*r).rd_index).indkey.values.as_ptr();
            for i in 0..natts.max(0) as usize {
                let att = sift_pg_sys::pg_tupdesc_full_attr(desc.cast(), i);
                if !sift_pg_sys::pg_att_byval(att) || *indkey.add(i) <= 0 {
                    needs = true;
                    break;
                }
            }
        }
        needs
    }
}

pub fn sift_f2v_vm_bounds(h: *mut HostRel, nb: *mut u32, nvm: *mut u32) -> bool {
    unsafe {
        let r = h.cast::<pg::RelationData>();
        if (*(*r).rd_rel).relam != pg::HEAP_TABLE_AM_OID {
            *nb = 0;
            *nvm = 0;
            return false;
        }
        *nb = pgs::RelationGetNumberOfBlocksInFork(h, sift_pg_sys::pg_layout().main_forknum);
        let smgr = pg::RelationGetSmgr(r);
        *nvm = if pg::smgrexists(smgr, pg::VISIBILITYMAP_FORKNUM) {
            pg::smgrnblocks(smgr, pg::VISIBILITYMAP_FORKNUM)
        } else {
            0
        };
        true
    }
}

pub fn sift_f2v_stat_add(stat: c_int, delta: i64) {
    unsafe {
        let slot = (&raw mut sift_stat_v).add(stat as usize);
        *slot += delta;
    }
    (crate::host::bindings().agg.sift_stats_share)(stat, delta);
}

pub fn sift_f2v_report_vacuum(rel: &HostRel, live: u64, dead: u64) {
    let started = pg::GetCurrentTimestamp();
    sift_pg_base::pg::vacuum::report_vacuum(rel, live, dead, started);
}

pub fn sift_f2v_drop_dsm_wide_fail() {
    #[cfg(feature = "testing")]
    unsafe {
        if !sift_test_dsm_fail.is_null() && cstr_or_empty(sift_test_dsm_fail).contains("wide_extents") {
            pg_ereport(
                pg::ERROR,
                SqlState::new(b"53000"),
                "sift test: the wide values of a part cannot be read (wide_extents)",
                None,
            );
        }
    }
}

pub fn sift_f2v_req_check(r: *mut HostRel, kind: c_int) -> c_int {
    unsafe {
        let rel = r.cast::<pg::RelationData>();
        let relform = &*(*rel).rd_rel;
        let enabled = if relform.relkind == pg::RELKIND_INDEX && !(*rel).rd_options.is_null() {
            (*(*rel).rd_options.cast::<CSiftMaintOptions>()).enabled
        } else {
            true
        };
        if !enabled {
            return 0;
        }
        if relform.relpersistence == pg::RELPERSISTENCE_TEMP
            || pg::RecoveryInProgress()
            || pge::sift_pg_is_parallel_worker()
        {
            return -1;
        }
        if kind != SIFT_MK_TAIL_SHRINK
            || (relform.relkind == pg::RELKIND_INDEX && sift_pg_table::host::sift_am_oid_is_derived(relform.relam))
        {
            return 1;
        }
        c_int::from((sift_col_meta_read(r).common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0)
    }
}

pub fn sift_f2v_index_delta_fold(mode: c_int) -> c_int {
    let mut fold = if mode != SIFT_COMPACT_FOREGROUND { 0 } else { 1 };
    unsafe {
        let lay = sift_pg_sys::pg_layout();
        if fold == 1 && !pg::ActivePortal.is_null() {
            let portal_p = pg::ActivePortal.cast::<u8>();
            let cmd_tag = portal_p.byte_add(lay.portal_command_tag).cast::<u32>().read();
            let stmts = portal_p.byte_add(lay.portal_stmts).cast::<*mut pg::List>().read();
            if cmd_tag == lay.cmdtag_vacuum && !stmts.is_null() {
                if let Some(stmt) = sift_pg_base::pg::list_nth::<pg::Node>(stmts.cast(), 0) {
                    if !stmt.is_null() && (*stmt).type_ == pg::NodeTag::T_PlannedStmt {
                        let util = (*stmt.cast::<pg::PlannedStmt>()).utilityStmt;
                        if !util.is_null() && (*util).type_.0 == lay.t_vacuumstmt {
                            let options = util.cast::<u8>().byte_add(lay.vacuum_options).cast::<*mut pg::List>().read();
                            let n = sift_pg_sys::pg_list_len(options.cast()).max(0) as usize;
                            for i in 0..n {
                                if let Some(opt_node) = sift_pg_base::pg::list_nth::<pg::Node>(options.cast(), i) {
                                    if !opt_node.is_null() && (*opt_node).type_ == pg::NodeTag::T_DefElem {
                                        let opt = &*opt_node.cast::<pg::DefElem>();
                                        if !opt.defname.is_null()
                                            && cstr_or_empty(opt.defname) == "freeze"
                                            && pg::defGetBoolean(opt_node.cast())
                                        {
                                            fold = 2;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    fold
}

pub fn sift_f2v_limits_cd_fold(mp: *mut u32, fb: *mut u64, lm: *mut u32) {
    unsafe {
        *mp = crate::c::limit_of(c"col_delta_max_pages", SIFT_COL_DELTA_MAX_PAGES) as u32;
        *fb = crate::c::limit_of(c"col_delta_fold_budget", SIFT_COL_DELTA_HIGH_FOLD_BUDGET) as u64;
        *lm = crate::c::limit_of(c"compact_l0_max", SIFT_COMPACT_L0_MAX) as u32;
    }
}

pub fn sift_f2v_policy_index(rel: &HostRel, l0: &mut c_int, sc: &mut f64) {
    unsafe {
        let opts = &*sift_pg_col::am::relation_access::sift_col_options(rel.as_ptr())
            .cast::<sift_col_am::options::SiftColOptions>();
        *l0 = opts.compact_l0_threshold;
        *sc = opts.dead_scale_factor;
    }
}

#[inline]
fn full_xid_from_allowable_at(next_fxid: u64, xid: u32) -> u64 {
    if !sift_abi::xid::xid_is_normal(xid) {
        return u64::from(xid);
    }
    let next_xid = next_fxid as u32;
    let mut epoch = next_fxid >> 32;
    if sift_abi::xid::xid_precedes(next_xid, xid) {
        if xid < next_xid {
            epoch = epoch.wrapping_add(1);
        }
    } else if xid > next_xid {
        epoch = epoch.wrapping_sub(1);
    }
    (epoch << 32) | u64::from(xid)
}

pub fn sift_vac_drop_clock_horizon(
    rel: *mut HostRel,
    store: *const CSiftF2Store,
    slot: c_int,
    cutoff: i64,
    clock: *mut i64,
    horizon: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe {
        pg_try_call(|| {
            let st = &*store;
            let tc = st.spec.time_cols[slot as usize] as usize;
            let attno = *st.leaf_attno.add(tc - 1) as usize;
            let desc = sift_pg_sys::pg_relation_desc(rel.cast());
            let typid = sift_pg_sys::pg_att_type(sift_pg_sys::pg_tupdesc_full_attr(desc, attno - 1));
            *clock = if typid == TIMESTAMPTZOID {
                cutoff
            } else {
                pg::DirectFunctionCall1Coll(Some(pg::timestamptz_timestamp), pg::InvalidOid, cutoff as usize) as i64
            };
            let next_fxid = pg::ReadNextFullTransactionId().value;
            let oldest = pg::GetOldestNonRemovableTransactionId(rel.cast());
            *horizon = full_xid_from_allowable_at(next_fxid, oldest);
        })
    };
    write_err_status(res, err)
}
