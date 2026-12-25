//! Format 2 object-storage tiering and TTL maintenance orchestration
//! (replaces `src/host_pg/f2_tier_pg_maint.c`), driving `#![forbid(unsafe_code)]`
//! `sift_f2_tier::step::{ttl_step, tier_out, sweep_listing}` directly in Rust.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use std::collections::HashMap;
use std::ffi::CString;

use sift_f2_tier::fc_shm::{
    SecRangeSpec, build_object_ranges, estimate_tier_backlog, strip_object_image_extents,
};
use sift_f2_tier::step::{
    SweepEnd, SweepListing, TierMove, TierPartitions, TtlPartitions, sweep_listing, tier_out,
    ttl_step,
};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_storage::col_delta::{
    McxtGuard, check_interrupts, run_pg, run_pg_out, sift_cd_pg_mcxt_op,
    sift_r3_host_alloc_exact_cx,
};
use crate::f2_storage::tier::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2_storage::tier_obj::{SiftTierPartRefC, sift_tier_object_key_ver};
use crate::f2_storage::ttl::{
    sift_ttl_cut_gens, sift_ttl_due_deletes, sift_ttl_plan, sift_ttl_plan_free,
};
use crate::f2d_storage_ffi::abi::{
    CExtent, CPartHeaderData, SEC_VARIANT_EXC, SIFT_PART_FLAG_INLINE_STREAM,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2Store, CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::pg_prims::{mf_find_entry, mf_read_parts, mf_read_range};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::tier_io::{CTierBackend, CTierListing};
use crate::r3_f2_pc_ffi::tier_policy_ffi::{
    CSiftTierPolicy, CSiftTtlPolicy, CTierPgOp, PG_DEBUG1, PG_LOG, PG_WARNING, pg_ereport,
    policy_row_by_relid, sift_tier_backend, sift_tier_cutoff, sift_tier_time_slot,
    tier_backend_try_impl, tier_cache_try_impl, tier_op, tier_raise_err, tier_refs_impl,
};
use crate::r3_f2_pc_ffi::tier_prefetch::CRemoteRange;
use crate::r3_f2_pc_ffi::tier_remote_api::{
    sift_tier_mark_exists, sift_tier_sweep_key, sift_tier_upload_opts,
};
use crate::r3_f2_pc_ffi::tier_sweep::{
    CTierSweepGate, CTierSweepTally, sift_tier_named, sift_tier_part_eligible,
};
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset};

use sift_abi::format::{
    SIFT_F2_FMT_2_4 as ABI_F2_FMT_2_4, SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE,
};
use sift_abi::pg::USECS_PER_SEC;

const INVALID_BLK: u32 = u32::MAX;
const SIFT_PART_DESC_F21_WIDE: u32 = 512;
const SIFT_PART_F21_WIDE: u32 = 1;
const SIFT_PARTHDR_VERSION_2_1: u16 = 2;
const FMT_2_4: c_int = ABI_F2_FMT_2_4 as c_int;
pub(crate) const SIFT_PARTENTRY_HAS_TIME0: u32 = 4;
pub(crate) const SIFT_PARTENTRY_HAS_TIME1: u32 = 8;

#[repr(C)]
struct CTierPartSrc {
    part_gen: u64,
    part_id: u32,
    _pad0: u32,
    image: *const c_char,
    image_len: u32,
    _pad1: u32,
    stream_len: u64,
    read_stream: *const c_void,
    arg: *mut c_void,
    ranges: *const CRemoteRange,
    nranges: u32,
    _pad2: u32,
}

const _: () = assert!(size_of::<CTierPartSrc>() == 72);

#[derive(Copy, Clone)]
pub(crate) struct Step {
    pub(crate) rel: *mut c_void,
    pub(crate) store: *mut CSiftF2Store,
    pub(crate) horizon: u64,
    pub(crate) now: i64,
    pub(crate) keep_dead: bool,
}

pub(crate) struct TierRun {
    pub(crate) pol: CSiftTierPolicy,
    pub(crate) be: *mut CTierBackend,
    pub(crate) slot: c_int,
    pub(crate) cutoff: i64,
}

pub(crate) fn warn_store(what: &str, err: &SiftTierErrC) {
    let msg = unsafe { CStr::from_ptr(err.msg.as_ptr()) }.to_string_lossy();
    let _ = pg_ereport(PG_WARNING, 0, &format!("sift: {what}: {msg}"), None);
}

pub(crate) fn my_db_oid() -> u32 {
    let mut gi = CTierPgOp::default();
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(0, &mut gi) };
    gi.u0 as u32
}

pub(crate) fn current_ts() -> i64 {
    let mut gi = CTierPgOp::default();
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(0, &mut gi) };
    gi.i0
}

fn format_version() -> c_int {
    let mut gi = CTierPgOp::default();
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(0, &mut gi) };
    gi.n0
}

pub(crate) fn crash_or_gate(kind: c_int) {
    let mut op = CTierPgOp {
        n0: kind,
        ..Default::default()
    };
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(4, &mut op) };
}

pub(crate) fn unlock_op(rel: *mut c_void, kind: c_int, part_id: u64) {
    if kind == 1 {
        unsafe {
            crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_tier_unlock_part(rel, part_id)
        };
        return;
    }
    if kind == 2 {
        unsafe {
            crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_tier_unlock_compaction(
                rel, part_id,
            );
        }
        return;
    }
    let mut op = CTierPgOp {
        rel,
        n0: kind,
        u0: part_id,
        ..Default::default()
    };
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(5, &mut op) };
}

pub(crate) struct Walk {
    pub(crate) all: CSiftManifestRead,
    cx: *mut c_void,
    old: *mut c_void,
}

impl Walk {
    pub(crate) fn begin(rel: *mut c_void) -> Result<Self, SiftError> {
        let all = unsafe { mf_read_range(rel, ptr::null(), ptr::null())? };
        let old = unsafe { sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
        let mut cx = ptr::null_mut();
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            sift_r3_host_alloc_exact_cx(old, c"sift tier partition".as_ptr(), &mut cx, &mut eb)
        };
        if st != sift_abi::SiftStatus::Ok {
            if !all.entries.is_null() {
                unsafe { sift_host_free(all.entries.cast()) };
            }
            return Err(err_from_buf(st, &eb));
        }
        Ok(Self { all, cx, old })
    }

    fn enter(&self, i: usize) -> *const CSiftPartitionEntry {
        unsafe {
            sift_cd_pg_mcxt_op(2, self.cx);
            self.all.entries.add(i)
        }
    }

    fn leave(&self) -> Result<(), SiftError> {
        unsafe {
            sift_cd_pg_mcxt_op(2, self.old);
            pg_mcxt_reset(self.cx);
        }
        check_interrupts()
    }
}

impl Drop for Walk {
    fn drop(&mut self) {
        unsafe {
            sift_cd_pg_mcxt_op(2, self.old);
            pg_mcxt_delete(self.cx);
            if !self.all.entries.is_null() {
                sift_host_free(self.all.entries.cast());
            }
        }
    }
}

fn entry_locked(
    rel: *mut c_void,
    e: &CSiftPartitionEntry,
) -> Result<Option<CSiftPartitionEntry>, SiftError> {
    let mr = unsafe { mf_read_range(rel, e.key_lo.as_ptr(), ptr::null())? };
    let found = if mr.n > 0 {
        let e0 = unsafe { *mr.entries };
        (e0.part_id == e.part_id).then_some(e0)
    } else {
        None
    };
    if !mr.entries.is_null() {
        unsafe { sift_host_free(mr.entries.cast()) };
    }
    Ok(found)
}

fn time_dirty(rel: *mut c_void, e: &CSiftPartitionEntry, slot: c_int) -> Result<bool, SiftError> {
    let mut op = CTierPgOp {
        rel,
        e,
        n0: slot,
        ..Default::default()
    };
    tier_op(12, &mut op)?;
    Ok(op.b0)
}

pub(crate) struct PartLockGuard(pub(crate) *mut c_void, pub(crate) u64);
impl Drop for PartLockGuard {
    fn drop(&mut self) {
        unlock_op(self.0, 1, self.1);
    }
}

struct CompLockGuard(*mut c_void, u64);
impl Drop for CompLockGuard {
    fn drop(&mut self) {
        unlock_op(self.0, 2, self.1);
    }
}

fn ttl_commit(
    s: &Step,
    slot: c_int,
    cutoff: i64,
    e: &CSiftPartitionEntry,
) -> Result<(), SiftError> {
    let (parts_raw, np) = unsafe { mf_read_parts(s.rel, e)? };
    let parts =
        unsafe { crate::guard::opt_slice(parts_raw.cast::<CSiftPartDesc>(), np.max(0) as usize) };
    let eff_cut = if time_dirty(s.rel, e, slot)? {
        i64::MIN
    } else {
        cutoff
    };
    let plan_p = unsafe { sift_ttl_plan(parts_raw.cast(), np, slot, eff_cut, s.horizon) };
    struct PlanGuard(*mut crate::f2_storage::ttl::SiftTtlPlanC);
    impl Drop for PlanGuard {
        fn drop(&mut self) {
            unsafe { sift_ttl_plan_free(self.0) };
        }
    }
    let _pg = PlanGuard(plan_p);
    let plan = unsafe { &mut *plan_p };
    let mut locked_rel = false;
    if plan.ndrop > 0 {
        let mut lop = CTierPgOp {
            rel: s.rel,
            ..Default::default()
        };
        tier_op(10, &mut lop)?;
        if lop.b0 {
            locked_rel = true;
        } else {
            plan.ndrop = 0;
        }
    }
    struct RelExclGuard(*mut c_void, bool);
    impl Drop for RelExclGuard {
        fn drop(&mut self) {
            if self.1 {
                unlock_op(self.0, 0, 0);
            }
        }
    }
    let _rg = RelExclGuard(s.rel, locked_rel);
    let by_gen: HashMap<u64, &CSiftPartDesc> = parts.iter().map(|p| (p.part_gen, p)).collect();
    let mut upd = Vec::with_capacity((plan.nmark + plan.nunmark).max(0) as usize);
    for i in 0..plan.nmark.max(0) as usize {
        let g = unsafe { *plan.mark_gens.add(i) };
        if let Some(&d) = by_gen.get(&g) {
            let mut copy = *d;
            copy.ext_flags |= SIFT_PART_EXT_EXPIRED;
            upd.push(copy);
        }
    }
    for i in 0..plan.nunmark.max(0) as usize {
        let g = unsafe { *plan.unmark_gens.add(i) };
        if let Some(&d) = by_gen.get(&g) {
            let mut copy = *d;
            copy.ext_flags &= !SIFT_PART_EXT_EXPIRED;
            upd.push(copy);
        }
    }
    if plan.ndrop + (upd.len() as c_int) > 0 {
        let mut rop = CTierPgOp {
            rel: s.rel,
            store: s.store,
            e,
            p0: parts_raw.cast(),
            n0: np,
            p1: plan.drop_gens.cast(),
            n1: plan.ndrop,
            b0: true,
            ..Default::default()
        };
        tier_op(13, &mut rop)?;
        if plan.ndrop > 0 {
            let mut vop = CTierPgOp {
                rel: s.rel,
                p0: parts_raw.cast(),
                n0: np,
                p1: plan.drop_gens.cast(),
                n1: plan.ndrop,
                ..Default::default()
            };
            tier_op(14, &mut vop)?;
            crash_or_gate(0);
        }
        let mut cop = CTierPgOp {
            rel: s.rel,
            u0: e.part_id,
            p0: e.key_lo.as_ptr().cast_mut().cast(),
            p1: plan.drop_gens.cast(),
            n0: plan.ndrop,
            p2: upd.as_ptr().cast_mut().cast(),
            n1: upd.len() as c_int,
            s0: rop.p2.cast(),
            i0: i64::from(rop.n2),
            b2: true,
            ..Default::default()
        };
        tier_op(15, &mut cop)?;
        if plan.ndrop > 0 {
            crash_or_gate(1);
        }
        let rname = crate::r3_f2_pc_ffi::tier_policy_ffi::sql::rel_name(s.rel);
        let _ = pg_ereport(
            PG_DEBUG1,
            0,
            &format!(
                "sift: TTL of \"{rname}\" partition {}: {} parts dropped, {} marked, {} unmarked",
                e.part_id, plan.ndrop, plan.nmark, plan.nunmark
            ),
            None,
        );
    }
    Ok(())
}

pub(crate) fn ttl_cut(
    s: &Step,
    slot: c_int,
    cutoff: i64,
    listed: &CSiftPartitionEntry,
) -> Result<(), SiftError> {
    let mut gens = Vec::new();
    let entry_opt = {
        let mut lop = CTierPgOp {
            rel: s.rel,
            n0: 0,
            u0: listed.part_id,
            ..Default::default()
        };
        tier_op(11, &mut lop)?;
        let _plg = PartLockGuard(s.rel, listed.part_id);
        let eopt = entry_locked(s.rel, listed)?;
        if let Some(ref e) = eopt
            && !time_dirty(s.rel, e, slot)?
        {
            let (parts_raw, np) = unsafe { mf_read_parts(s.rel, e)? };
            gens.resize(np.max(1) as usize, 0u64);
            let ncut = unsafe {
                sift_ttl_cut_gens(
                    parts_raw.cast(),
                    np,
                    slot,
                    cutoff,
                    s.horizon,
                    gens.as_mut_ptr(),
                )
            };
            gens.truncate(ncut.max(0) as usize);
        }
        eopt
    };
    if !gens.is_empty()
        && let Some(e) = entry_opt
    {
        let mut cop = CTierPgOp {
            rel: s.rel,
            store: s.store,
            e: &e,
            p0: gens.as_ptr().cast_mut().cast(),
            n0: gens.len() as c_int,
            n1: slot,
            i0: cutoff,
            u0: s.horizon,
            b0: s.keep_dead,
            ..Default::default()
        };
        tier_op(16, &mut cop)?;
    }
    Ok(())
}

pub(crate) struct TtlRunner {
    pub(crate) s: Step,
    pub(crate) slot: c_int,
    pub(crate) cutoff: i64,
    pub(crate) walk: Walk,
}

impl TtlPartitions for TtlRunner {
    fn count(&mut self) -> Result<usize, SiftError> {
        Ok(self.walk.all.n.max(0) as usize)
    }
    fn cut(&mut self, partition: usize) -> Result<(), SiftError> {
        let listed = unsafe { *self.walk.enter(partition) };
        ttl_cut(&self.s, self.slot, self.cutoff, &listed)
    }
    fn lock(&mut self, partition: usize) -> Result<bool, SiftError> {
        let pid = unsafe { (*self.walk.all.entries.add(partition)).part_id };
        let mut op = CTierPgOp {
            rel: self.s.rel,
            n0: 1,
            u0: pid,
            ..Default::default()
        };
        tier_op(11, &mut op)?;
        Ok(op.b0)
    }
    fn expire(&mut self, partition: usize) -> Result<(), SiftError> {
        let listed = unsafe { *self.walk.all.entries.add(partition) };
        let mut lop = CTierPgOp {
            rel: self.s.rel,
            n0: 0,
            u0: listed.part_id,
            ..Default::default()
        };
        tier_op(11, &mut lop)?;
        let _plg = PartLockGuard(self.s.rel, listed.part_id);
        if let Some(e) = entry_locked(self.s.rel, &listed)? {
            ttl_commit(&self.s, self.slot, self.cutoff, &e)?;
        }
        Ok(())
    }
    fn unlock(&mut self, partition: usize) -> Result<(), SiftError> {
        let pid = unsafe { (*self.walk.all.entries.add(partition)).part_id };
        unlock_op(self.s.rel, 2, pid);
        Ok(())
    }
    fn leave(&mut self) -> Result<(), SiftError> {
        self.walk.leave()
    }
}

pub(crate) fn ttl_unmark_all_impl(rel: *mut c_void) -> Result<(), SiftError> {
    let s = Step {
        rel,
        store: ptr::null_mut(),
        horizon: 0,
        now: 0,
        keep_dead: false,
    };
    let mut runner = TtlRunner {
        s,
        slot: 0,
        cutoff: i64::MIN,
        walk: Walk::begin(rel)?,
    };
    ttl_step(&mut runner)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_ttl_unmark_all`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_ttl_unmark_all(rel: *mut c_void) {
    run_pg(rel, || ttl_unmark_all_impl(rel));
}

fn commit_tiered(
    s: &Step,
    listed: &CSiftPartitionEntry,
    uploaded: &[CSiftPartDesc],
    refs: &mut [SiftTierPartRefC],
) -> Result<(), SiftError> {
    if uploaded.is_empty() {
        return Ok(());
    }
    let mut lop = CTierPgOp {
        rel: s.rel,
        n0: 1,
        u0: listed.part_id,
        ..Default::default()
    };
    tier_op(11, &mut lop)?;
    if !lop.b0 {
        return Ok(());
    }
    let _clg = CompLockGuard(s.rel, listed.part_id);
    let mut plop = CTierPgOp {
        rel: s.rel,
        n0: 0,
        u0: listed.part_id,
        ..Default::default()
    };
    tier_op(11, &mut plop)?;
    let _plg = PartLockGuard(s.rel, listed.part_id);
    let Some(e) = (unsafe { mf_find_entry(s.rel, listed.part_id, listed.key_lo.as_ptr())? }) else {
        return Ok(());
    };
    let mut cdop = CTierPgOp {
        rel: s.rel,
        e: &e,
        ..Default::default()
    };
    tier_op(19, &mut cdop)?;
    if cdop.b0 {
        return Ok(());
    }
    let (parts_raw, np) = unsafe { mf_read_parts(s.rel, &e)? };
    let parts =
        unsafe { crate::guard::opt_slice(parts_raw.cast::<CSiftPartDesc>(), np.max(0) as usize) };
    let by_gen: HashMap<u64, &CSiftPartDesc> = parts.iter().map(|p| (p.part_gen, p)).collect();
    let mut remote = Vec::with_capacity(uploaded.len());
    let mut gens = Vec::with_capacity(uploaded.len());
    let mut kept_refs = Vec::with_capacity(uploaded.len());
    for (i, up) in uploaded.iter().enumerate() {
        let Some(&now) = by_gen.get(&refs[i].part_gen) else {
            continue;
        };
        if now.header_blk != up.header_blk
            || (now.ext_flags & (SIFT_PART_EXT_REMOTE | SIFT_PART_EXT_EXPIRED)) != 0
        {
            continue;
        }
        gens.push(now.part_gen);
        let mut r = *now;
        r.ext_flags |= SIFT_PART_EXT_REMOTE;
        r.section_flags &= !SIFT_PART_DESC_F21_WIDE;
        r.header_blk = INVALID_BLK;
        remote.push(r);
        kept_refs.push(refs[i]);
    }
    if !remote.is_empty() {
        let mut rop = CTierPgOp {
            rel: s.rel,
            store: s.store,
            e: &e,
            p0: parts_raw.cast(),
            n0: np,
            p1: gens.as_ptr().cast_mut().cast(),
            n1: gens.len() as c_int,
            b0: false,
            ..Default::default()
        };
        tier_op(13, &mut rop)?;
        let mut cop = CTierPgOp {
            rel: s.rel,
            u0: e.part_id,
            p0: e.key_lo.as_ptr().cast_mut().cast(),
            p2: remote.as_ptr().cast_mut().cast(),
            n1: remote.len() as c_int,
            b0: true,
            p3: kept_refs.as_ptr().cast_mut().cast(),
            n2: kept_refs.len() as c_int,
            s0: rop.p2.cast(),
            i0: i64::from(rop.n2),
            ..Default::default()
        };
        tier_op(15, &mut cop)?;
        crash_or_gate(2);
    }
    Ok(())
}

fn move_part(
    s: &Step,
    t: &TierRun,
    e: &CSiftPartitionEntry,
    d: &CSiftPartDesc,
    rref: &mut SiftTierPartRefC,
) -> Result<TierMove, SiftError> {
    let mut pop = CTierPgOp {
        rel: s.rel,
        d,
        e,
        ..Default::default()
    };
    tier_op(17, &mut pop)?;
    let part = unsafe { &*pop.p0.cast::<CSiftPart>() };
    if part.is_packed || (part.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0 {
        return Ok(TierMove::Skipped);
    }
    if !unsafe { sift_part_section(pop.p0, SEC_VARIANT_EXC) }.is_null() {
        if part.hdr.version < SIFT_PARTHDR_VERSION_2_1 {
            return Ok(TierMove::Skipped);
        }
        let mut ri = CTierPgOp {
            rel: s.rel,
            ..Default::default()
        };
        unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(1, &mut ri) };
        if !ri.b0 {
            let mut wop = CTierPgOp {
                rel: s.rel,
                part,
                ..Default::default()
            };
            tier_op(18, &mut wop)?;
            if wop.b0 {
                return Ok(TierMove::Skipped);
            }
        }
    }
    let use_v2 = format_version() >= FMT_2_4;
    let ilen = part.inline_len as usize;
    let mut image = vec![0u8; ilen];
    unsafe { ptr::copy_nonoverlapping(part.inline_payload.cast::<u8>(), image.as_mut_ptr(), ilen) };
    let h = unsafe { &mut *image.as_mut_ptr().cast::<CPartHeaderData>() };
    strip_object_image_extents(
        &mut image,
        h.extents_off as usize,
        h.ninline_extents as usize,
        size_of::<CExtent>(),
    );
    h.total_extents = 0;
    h.ninline_extents = 0;
    h.extlist_blk = INVALID_BLK;
    h.fmt21_flags &= !SIFT_PART_F21_WIDE;

    let sec_sl = unsafe { crate::guard::opt_slice(part.secdir, usize::from(part.hdr.nsec)) };
    let specs: Vec<SecRangeSpec> = sec_sl
        .iter()
        .map(|sc| SecRangeSpec {
            tag: sc.tag,
            flags: sc.flags,
            off: sc.off,
            len: sc.len,
        })
        .collect();
    let ranges: Vec<CRemoteRange> = build_object_ranges(&specs)
        .into_iter()
        .map(|r| CRemoteRange {
            off: r.off,
            len: r.len,
            crc32c: r.crc32c,
            granule: r.granule,
            col: r.col,
        })
        .collect();
    let mut cb_info = CTierPgOp::default();
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(8, &mut cb_info) };
    let mut lp = CTierPgOp {
        rel: s.rel,
        part,
        ..Default::default()
    };
    let src = CTierPartSrc {
        part_gen: d.part_gen,
        part_id: e.part_id as u32,
        _pad0: 0,
        image: image.as_ptr().cast(),
        image_len: part.inline_len,
        _pad1: 0,
        stream_len: part.hdr.stream_bytes,
        read_stream: cb_info.p0,
        arg: (&raw mut lp).cast(),
        ranges: ranges.as_ptr(),
        nranges: ranges.len() as u32,
        _pad2: 0,
    };
    let mut ri = CTierPgOp {
        rel: s.rel,
        ..Default::default()
    };
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(1, &mut ri) };
    let rel_num = ri.u1 as u32;
    let mut key: [c_char; 160] = [0; 160];
    unsafe {
        sift_tier_object_key_ver(
            key.as_mut_ptr(),
            key.len(),
            t.pol.scope_id,
            rel_num,
            e.part_id as u32,
            d.part_gen,
            use_v2,
        )
    };
    let mut err = SiftTierErrC::default();
    let st = unsafe {
        sift_tier_upload_opts(
            t.be,
            key.as_ptr(),
            (&src as *const CTierPartSrc).cast(),
            t.pol.policy_id,
            current_ts(),
            use_v2,
            rref,
            &mut err,
        )
    };
    if st != SIFT_TIER_OK {
        warn_store("cannot move a part to object storage", &err);
        return Ok(TierMove::StoreFailed);
    }
    rref.rel_number = rel_num;
    crash_or_gate(3);
    crash_or_gate(4);
    Ok(TierMove::Uploaded)
}

pub(crate) struct TierOutRunner<'a> {
    pub(crate) s: Step,
    pub(crate) t: &'a TierRun,
    pub(crate) walk: Walk,
    pub(crate) e: CSiftPartitionEntry,
    pub(crate) parts: Vec<CSiftPartDesc>,
    pub(crate) uploaded: Vec<CSiftPartDesc>,
    pub(crate) refs: Vec<SiftTierPartRefC>,
}

impl TierPartitions for TierOutRunner<'_> {
    fn count(&mut self) -> Result<usize, SiftError> {
        Ok(self.walk.all.n.max(0) as usize)
    }
    fn enter(&mut self, partition: usize, budget: usize) -> Result<Option<usize>, SiftError> {
        let listed = unsafe { *self.walk.enter(partition) };
        self.uploaded.clear();
        self.refs.clear();
        self.parts.clear();
        let Some(e) =
            (unsafe { mf_find_entry(self.s.rel, listed.part_id, listed.key_lo.as_ptr())? })
        else {
            return Ok(None);
        };
        let mut cdop = CTierPgOp {
            rel: self.s.rel,
            e: &e,
            ..Default::default()
        };
        tier_op(19, &mut cdop)?;
        if cdop.b0 {
            return Ok(None);
        }
        let (parts_raw, np) = unsafe { mf_read_parts(self.s.rel, &e)? };
        let cap = budget.min(np.max(0) as usize);
        if cap == 0 {
            return Ok(None);
        }
        self.e = e;
        self.parts =
            unsafe { crate::guard::opt_slice(parts_raw.cast::<CSiftPartDesc>(), np as usize) }
                .to_vec();
        Ok(Some(self.parts.len()))
    }
    fn eligible(&mut self, part: usize) -> Result<bool, SiftError> {
        Ok(unsafe {
            sift_tier_part_eligible(
                (&self.parts[part] as *const CSiftPartDesc).cast(),
                self.t.slot,
                self.t.cutoff,
            )
        })
    }
    fn upload(&mut self, part: usize) -> Result<TierMove, SiftError> {
        let cur = unsafe { sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
        let mut cx = ptr::null_mut();
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            sift_r3_host_alloc_exact_cx(cur, c"sift tier part".as_ptr(), &mut cx, &mut eb)
        };
        if st != sift_abi::SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let _cg = crate::f2_storage::store::types::StoreMcxtGuard {
            cx,
            prev: ptr::null_mut(),
        };
        let mut rref: SiftTierPartRefC = unsafe { zeroed() };
        let mv = {
            let _mg = unsafe { McxtGuard::switch_to(cx) };
            move_part(&self.s, self.t, &self.e, &self.parts[part], &mut rref)?
        };
        if mv == TierMove::Uploaded {
            self.uploaded.push(self.parts[part]);
            self.refs.push(rref);
        }
        Ok(mv)
    }
    fn commit(&mut self) -> Result<(), SiftError> {
        commit_tiered(&self.s, &self.e, &self.uploaded, &mut self.refs)
    }
    fn leave(&mut self) -> Result<(), SiftError> {
        self.walk.leave()
    }
}
