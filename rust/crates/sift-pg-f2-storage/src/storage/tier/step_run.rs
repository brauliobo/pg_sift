use crate::c::sift_host_free;
use crate::f2::storage::abi::structs::CSiftF2Store;
use crate::f2::storage::col_delta::{check_interrupts, run_pg};
use crate::f2::storage::meta::ttl::sift_ttl_due_deletes;
use crate::f2::storage::root::pg_prims::mf_read_range;
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::io::CTierListing;
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::f2::storage::tier::policy::{
    CSiftTierPolicy, CSiftTtlPolicy, CTierPgOp, PG_LOG, PG_WARNING, pg_ereport,
    policy_row_by_relid, sift_tier_backend, sift_tier_cutoff, sift_tier_time_slot,
    tier_backend_try_impl, tier_cache_try_impl, tier_op, tier_raise_err, tier_refs_impl,
};
use crate::f2::storage::tier::remote_api::{
    SiftTierSweepKeyArgs, sift_tier_mark_exists, sift_tier_sweep_key,
};
use crate::f2::storage::tier::step::{
    SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_HAS_TIME1, Step, TierManifestWalk, TierOutRunner,
    TierPartLockGuard, TierRun, TtlRunner, crash_or_gate, current_ts, my_db_oid, unlock_op,
    warn_store,
};
use crate::f2::storage::tier::sweep::{CTierSweepGate, CTierSweepTally, sift_tier_named};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::pg::USECS_PER_SEC;
use sift_f2_tier::fc_shm::estimate_tier_backlog;
use sift_f2_tier::step::{SweepEnd, SweepListing, sweep_listing, tier_out, ttl_step};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
fn tier_readers_active(rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    let mut op = CTierPgOp {
        rel,
        ..Default::default()
    };
    tier_op(10, &mut op)?;
    if op.b0 {
        unlock_op(rel, 0, 0);
        return Ok(false);
    }
    Ok(true)
}
fn delete_due(s: &Step) -> Result<(), SiftError> {
    unsafe {
        let mut n = 0i32;
        let refs = tier_refs_impl(s.rel, &mut n)?;
        if n <= 0 {
            return Ok(());
        }
        let mut due = vec![0u64; n as usize];
        let nd = sift_ttl_due_deletes(opt_slice(refs, n as usize), n, s.now, due.as_mut_ptr());
        if nd > 0 && !tier_readers_active(s.rel)? {
            let all = mf_read_range(s.rel, ptr::null(), ptr::null())?;
            if all.n > 0 {
                let e0 = *all.entries;
                let mut lop = CTierPgOp {
                    rel: s.rel,
                    n0: 0,
                    u0: e0.part_id,
                    ..Default::default()
                };
                tier_op(11, &mut lop)?;
                let _plg = TierPartLockGuard(s.rel.cast(), e0.part_id);
                let mut cop = CTierPgOp {
                    rel: s.rel,
                    u0: e0.part_id,
                    p0: e0.key_lo.as_ptr().cast_mut().cast(),
                    b1: true,
                    p3: due.as_ptr().cast_mut().cast(),
                    n2: nd,
                    ..Default::default()
                };
                tier_op(15, &mut cop)?;
            }
            if !all.entries.is_null() {
                sift_host_free(all.entries);
            }
        }
        Ok(())
    }
}
struct SweepRunner<'a> {
    s: Step,
    t: &'a TierRun,
    tally: &'a mut CTierSweepTally,
    err: &'a mut SiftTierErrC,
    st: c_int,
    page: Box<CTierListing>,
    probe: Box<CTierListing>,
    refs: *const SiftTierPartRefC,
    nrefs: c_int,
    prefix: CString,
}
impl SweepListing for SweepRunner<'_> {
    fn page(&mut self) -> Result<Option<usize>, SiftError> {
        check_interrupts()?;
        crash_or_gate(4);
        let mut rc = SIFT_TIER_OK;
        let mut eb = sift_abi::SiftErrBuf::default();
        let lst = unsafe {
            crate::f2::storage::tier::sweep::sift_r3_be_list_try(
                self.t.be,
                self.prefix.as_ptr(),
                &mut *self.page,
                self.err,
                &mut rc,
                &mut eb,
            )
        };
        sift_pg_base::pg::error::check_status(lst, &eb)?;
        self.st = rc;
        if rc != SIFT_TIER_OK {
            return Ok(None);
        }
        self.refs = unsafe { tier_refs_impl(self.s.rel, &mut self.nrefs)? };
        Ok(Some(self.page.n.max(0) as usize))
    }
    fn named(&mut self, key: usize) -> Result<bool, SiftError> {
        check_interrupts()?;
        Ok(unsafe {
            sift_tier_named(
                self.t.pol.scope_id,
                self.page.keys[key].as_ptr(),
                self.refs,
                self.nrefs,
            )
        })
    }
    fn marked(&mut self, key: usize) -> Result<Option<bool>, SiftError> {
        self.st = unsafe {
            sift_tier_mark_exists(
                self.t.be,
                self.t.pol.scope_id,
                self.page.keys[key].as_ptr(),
                &mut *self.probe,
                self.err,
            )
        };
        Ok((self.st == SIFT_TIER_OK).then_some(self.probe.n != 0))
    }
    fn try_lock(&mut self) -> Result<bool, SiftError> {
        let mut op = CTierPgOp {
            rel: self.s.rel,
            n0: 2,
            ..Default::default()
        };
        tier_op(11, &mut op)?;
        Ok(op.b0)
    }
    fn sweep(&mut self, key: usize) -> Result<bool, SiftError> {
        self.refs = unsafe { tier_refs_impl(self.s.rel, &mut self.nrefs)? };
        let mut gi = CTierPgOp::default();
        unsafe { crate::f2::storage::tier::policy::sift_tier_pg_info(3, &mut gi) };
        let gate = CTierSweepGate {
            now_s: self.s.now / USECS_PER_SEC,
            grace_s: gi.i0 / USECS_PER_SEC,
            lsn: gi.u0,
            slots_lsn: gi.u1,
            replay_lsn: gi.u2,
            readers_active: tier_readers_active(self.s.rel)?,
            _pad: [0; 7],
        };
        self.st = unsafe {
            sift_tier_sweep_key(SiftTierSweepKeyArgs {
                be: self.t.be,
                scope: self.t.pol.scope_id,
                key: self.page.keys[key].as_ptr(),
                refs: self.refs,
                n: self.nrefs,
                gate: &gate,
                tally: &mut *self.tally,
                err: self.err,
            })
        };
        Ok(self.st == SIFT_TIER_OK)
    }
    fn unlock(&mut self) -> Result<(), SiftError> {
        unlock_op(self.s.rel, 3, 0);
        Ok(())
    }
    fn has_more(&mut self) -> Result<bool, SiftError> {
        Ok(!self.page.cursor.is_null())
    }
}
fn sweep_store(
    s: &Step,
    t: &TierRun,
    tally: &mut CTierSweepTally,
    err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        crate::f2::storage::tier::policy::sift_tier_phase_visit(8);
        *tally = CTierSweepTally {
            deleted: 0,
            marked: 0,
            waiting: 0,
            busy: false,
            _pad: [0; 3],
        };
        let mut runner = SweepRunner {
            s: *s,
            t,
            tally,
            err,
            st: SIFT_TIER_OK,
            page: Box::new(FromZeros::new_zeroed()),
            probe: Box::new(FromZeros::new_zeroed()),
            refs: ptr::null(),
            nrefs: 0,
            prefix: CString::new(format!("r{:016x}/", t.pol.scope_id)).unwrap_or_default(),
        };
        let end = sweep_listing(&mut runner)?;
        runner.tally.busy = end == SweepEnd::Busy;
        let mut cop = CTierPgOp {
            p0: t.be.cast(),
            p1: (&mut *runner.page as *mut CTierListing).cast(),
            ..Default::default()
        };
        let _ = tier_op(28, &mut cop);
        Ok(runner.st)
    }
}
pub(crate) unsafe fn tier_reclaim_impl(
    rel: *mut sift_abi::HostRel,
    pol: &CSiftTierPolicy,
) -> Result<c_int, SiftError> {
    unsafe {
        let pr = *pol;
        if pr.db_oid != my_db_oid() {
            return Ok(0);
        }
        let s = Step {
            rel,
            store: ptr::null_mut(),
            horizon: 0,
            now: current_ts(),
            keep_dead: false,
        };
        let be = sift_tier_backend(&pr);
        let t = TierRun {
            pol: pr,
            be,
            slot: 0,
            cutoff: 0,
        };
        let mut tally = CTierSweepTally {
            deleted: 0,
            marked: 0,
            waiting: 0,
            busy: false,
            _pad: [0; 3],
        };
        let mut err = SiftTierErrC::default();
        let st = sweep_store(&s, &t, &mut tally, &mut err)?;
        if tally.busy {
            return Ok(-1);
        }
        if st != SIFT_TIER_OK {
            tier_raise_err(st, &err, "cannot sweep the object store")?;
        }
        Ok((tally.marked + tally.waiting) as i32)
    }
}
fn tier_step(s: &Step, t: &mut TierRun) -> Result<bool, SiftError> {
    unsafe {
        if t.pol.db_oid != my_db_oid() {
            let rname = crate::f2::storage::tier::policy::sql::rel_name(s.rel);
            let _ = pg_ereport(
                PG_WARNING,
                0,
                &format!(
                    "sift: \"{rname}\" has the tier policy of the database it was copied from: no part moves"
                ),
                Some(
                    "Once no part is in object storage, sift.clear_tier_policy and set the policy again.",
                ),
            );
            delete_due(s)?;
            return Ok(false);
        }
        let mut err = SiftTierErrC::default();
        t.be = tier_backend_try_impl(&t.pol, &mut err)?;
        let cache = if t.be.is_null() {
            ptr::null_mut()
        } else {
            tier_cache_try_impl(&t.pol, &mut err)?
        };
        if t.be.is_null() || cache.is_null() {
            warn_store("the object store of the tier policy cannot be opened", &err);
            return Ok(false);
        }
        let mut sop = CTierPgOp {
            rel: s.rel,
            ..Default::default()
        };
        tier_op(21, &mut sop)?;
        let store = sop.p0.cast::<CSiftF2Store>();
        t.cutoff = sift_tier_cutoff(store, t.slot, s.now, t.pol.move_after_us);
        delete_due(s)?;
        let walk = TierManifestWalk::begin(s.rel)?;
        let mut mo = CTierPgOp {
            rel: s.rel,
            n0: 0,
            ..Default::default()
        };
        tier_op(9, &mut mo)?;
        let has_time = if t.slot == 0 {
            SIFT_PARTENTRY_HAS_TIME0
        } else {
            SIFT_PARTENTRY_HAS_TIME1
        };
        let entries = crate::guard::opt_slice(walk.all.entries, walk.all.n.max(0) as usize);
        let mut parts_est = Vec::with_capacity(entries.len());
        for e in entries {
            let mut cdop = CTierPgOp {
                rel: s.rel,
                e,
                ..Default::default()
            };
            tier_op(19, &mut cdop)?;
            parts_est.push((
                cdop.b0,
                (e.flags & has_time) != 0,
                e.time_min[t.slot as usize],
                e.nparts,
                u32::from(e.l0_count),
            ));
        }
        let backlog = estimate_tier_backlog(&parts_est, t.cutoff, mo.u0);
        let budget = sift_f2_tier::policy::tier_batch_size(backlog);
        let mut runner = TierOutRunner {
            s: *s,
            t,
            walk,
            e: FromZeros::new_zeroed(),
            parts: Vec::new(),
            uploaded: Vec::new(),
            refs: Vec::new(),
        };
        tier_out(&mut runner, budget)
    }
}
pub unsafe fn sift_f2_tier_maintain(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    horizon: u64,
    keep_dead: bool,
) {
    unsafe {
        run_pg(rel, || {
            let s = Step {
                rel,
                store,
                horizon,
                now: current_ts(),
                keep_dead,
            };
            let mut ri = CTierPgOp {
                rel,
                ..Default::default()
            };
            crate::f2::storage::tier::policy::sift_tier_pg_info(1, &mut ri);
            let mut tier = CSiftTierPolicy::default();
            let has_tier = policy_row_by_relid(ri.u0 as u32, &mut tier)?;
            let mut ttl = CSiftTtlPolicy::default();
            let mut qop = CTierPgOp {
                rel,
                p0: (&raw mut ttl).cast(),
                ..Default::default()
            };
            tier_op(2, &mut qop)?;
            let has_ttl = qop.b1;
            let ttl_slot = if has_ttl {
                sift_tier_time_slot(rel, store, ttl.col)
            } else {
                -1
            };
            let rname = crate::f2::storage::tier::policy::sql::rel_name(rel);
            if has_ttl && ttl_slot < 0 {
                let cs = CStr::from_ptr(ttl.col).to_string_lossy();
                let _ = pg_ereport(
                    PG_WARNING,
                    0,
                    &format!(
                        "sift: the TTL column \"{cs}\" of \"{rname}\" is not a time column of the table: the TTL does not run"
                    ),
                    None,
                );
            }
            if ttl_slot >= 0 {
                let mut dop = CTierPgOp {
                    rel,
                    ..Default::default()
                };
                tier_op(20, &mut dop)?;
                if dop.b0 {
                    let _ = pg_ereport(
                        PG_WARNING,
                        0,
                        &format!(
                            "sift: \"{rname}\" is in a logical publication: its TTL does not run"
                        ),
                        None,
                    );
                } else {
                    let cut = sift_tier_cutoff(store, ttl_slot, s.now, ttl.retention_us);
                    let mut runner = TtlRunner {
                        s,
                        slot: ttl_slot,
                        cutoff: cut,
                        walk: TierManifestWalk::begin(rel)?,
                    };
                    ttl_step(&mut runner)?;
                }
            }
            let slot = ttl_slot.max(0);
            if has_tier && (*store).spec.time_cols[slot as usize] > 0 {
                let mut lop = CTierPgOp {
                    rel,
                    n0: 2,
                    ..Default::default()
                };
                tier_op(11, &mut lop)?;
                if lop.b0 {
                    let mut t = TierRun {
                        pol: tier,
                        be: ptr::null_mut(),
                        slot,
                        cutoff: 0,
                    };
                    let complete = {
                        struct MaintLockGuard(*mut c_void);
                        impl Drop for MaintLockGuard {
                            fn drop(&mut self) {
                                unlock_op(self.0.cast(), 3, 0);
                            }
                        }
                        let _mlg = MaintLockGuard(rel.cast());
                        tier_step(&s, &mut t)?
                    };
                    if complete {
                        let mut tally = CTierSweepTally {
                            deleted: 0,
                            marked: 0,
                            waiting: 0,
                            busy: false,
                            _pad: [0; 3],
                        };
                        let mut err = SiftTierErrC::default();
                        if sweep_store(&s, &t, &mut tally, &mut err)? != SIFT_TIER_OK {
                            warn_store("cannot sweep the object store", &err);
                        } else if tally.deleted > 0 || tally.marked > 0 {
                            let _ = pg_ereport(
                                PG_LOG,
                                0,
                                &format!(
                                    "sift: \"{rname}\": {} objects that no commit names were deleted, {} are kept for the standbys",
                                    tally.deleted,
                                    tally.marked + tally.waiting
                                ),
                                None,
                            );
                        }
                    }
                }
            }
            Ok(())
        });
    }
}
