use crate::c::sift_host_free;
use crate::f2::storage::abi::INVALID_BLOCK_NUMBER;
use crate::f2::storage::abi::base::{
    CExtent, CPartHeaderData, SEC_VARIANT_EXC, SIFT_PART_FLAG_INLINE_STREAM,
};
use crate::f2::storage::abi::structs::{
    CSiftF2Store, CSiftManifestRead, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::col_delta::{
    McxtRestoreGuard, check_interrupts, sift_cd_pg_mcxt_op, sift_r3_host_alloc_exact_cx,
};
use crate::f2::storage::common::{pg_mcxt_delete, pg_mcxt_reset};
use crate::f2::storage::meta::ttl::{sift_ttl_cut_gens, sift_ttl_plan, sift_ttl_plan_free};
use crate::f2::storage::part::base::read::sift_part_section;
use crate::f2::storage::root::pg_prims::{mf_find_entry, mf_read_parts, mf_read_range};
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::io::CTierBackend;
use crate::f2::storage::tier::obj::{SiftTierPartRefC, sift_tier_object_key_ver};
use crate::f2::storage::tier::policy::{
    CSiftTierPolicy, CTierPgOp, PG_DEBUG1, PG_WARNING, pg_ereport, tier_op,
};
use crate::f2::storage::tier::prefetch::CRemoteRange;
use crate::f2::storage::tier::remote_api::sift_tier_upload_opts;
use crate::f2::storage::tier::sweep::sift_tier_part_eligible;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{
    SIFT_F2_FMT_2_4 as ABI_F2_FMT_2_4, SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE,
};
use sift_f2_tier::fc_shm::{SecRangeSpec, build_object_ranges, strip_object_image_extents};
use sift_f2_tier::step::{TierMove, TierPartitions, TtlPartitions, ttl_step};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use std::collections::HashMap;
const SIFT_PART_DESC_F21_WIDE: u32 = 512;
use crate::f2::storage::abi::consts::{SIFT_PART_F21_WIDE, SIFT_PARTHDR_VERSION_2_1};
const FMT_2_4: c_int = ABI_F2_FMT_2_4 as i32;
pub use crate::f2::storage::abi::consts::{SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_HAS_TIME1};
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
    pub(crate) rel: *mut sift_abi::HostRel,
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
    crate::f2::storage::tier::policy::pg_info(0).u0 as u32
}
pub(crate) fn current_ts() -> i64 {
    crate::f2::storage::tier::policy::pg_info(0).i0
}
fn format_version() -> c_int {
    crate::f2::storage::tier::policy::pg_info(0).n0
}
pub(crate) fn crash_or_gate(kind: c_int) {
    let mut op = CTierPgOp {
        n0: kind,
        ..Default::default()
    };
    unsafe { crate::f2::storage::tier::policy::sift_tier_pg_info(4, &mut op) };
}
pub(crate) fn unlock_op(rel: *mut sift_abi::HostRel, kind: c_int, part_id: u64) {
    unsafe {
        if kind == 1 {
            crate::f2::storage::tier::build_anchor::sift_tier_unlock_part(rel, part_id);
            return;
        }
        if kind == 2 {
            crate::f2::storage::tier::build_anchor::sift_tier_unlock_compaction(rel, part_id);
            return;
        }
        let mut op = CTierPgOp {
            rel,
            n0: kind,
            u0: part_id,
            ..Default::default()
        };
        crate::f2::storage::tier::policy::sift_tier_pg_info(5, &mut op);
    }
}
pub(crate) struct TierManifestWalk {
    pub(crate) all: CSiftManifestRead,
    cx: *mut sift_abi::HostMemCtx,
    guard: core::cell::Cell<Option<sift_pg_base::pg::PgMcxtGuard>>,
}
impl TierManifestWalk {
    pub(crate) fn begin(rel: *mut sift_abi::HostRel) -> Result<Self, SiftError> {
        let all = unsafe { mf_read_range(rel, ptr::null(), ptr::null())? };
        let old = unsafe { sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
        let cx = match sift_pg_base::guard::host_out(ptr::null_mut(), |cx, eb| unsafe {
            sift_r3_host_alloc_exact_cx(old, c"sift tier partition".as_ptr(), cx, eb)
        }) {
            Ok(cx) => cx,
            Err(e) => {
                if !all.entries.is_null() {
                    unsafe { sift_host_free(all.entries) };
                }
                return Err(e);
            }
        };
        Ok(Self {
            all,
            cx,
            guard: core::cell::Cell::new(None),
        })
    }
    fn enter(&self, i: usize) -> *const CSiftPartitionEntry {
        unsafe {
            self.guard
                .set(Some(sift_pg_base::pg::PgMcxtGuard::switch(self.cx)));
            self.all.entries.add(i)
        }
    }
    fn leave(&self) -> Result<(), SiftError> {
        self.guard.set(None);
        unsafe {
            pg_mcxt_reset(self.cx);
        }
        check_interrupts()
    }
}
impl Drop for TierManifestWalk {
    fn drop(&mut self) {
        self.guard.set(None);
        unsafe {
            pg_mcxt_delete(self.cx);
            if !self.all.entries.is_null() {
                sift_host_free(self.all.entries);
            }
        }
    }
}
fn entry_locked(
    rel: *mut sift_abi::HostRel,
    e: &CSiftPartitionEntry,
) -> Result<Option<CSiftPartitionEntry>, SiftError> {
    unsafe {
        let mr = mf_read_range(rel, e.key_lo.as_ptr(), ptr::null())?;
        let found = if mr.n > 0 {
            let e0 = *mr.entries;
            (e0.part_id == e.part_id).then_some(e0)
        } else {
            None
        };
        if !mr.entries.is_null() {
            sift_host_free(mr.entries);
        }
        Ok(found)
    }
}
fn time_dirty(
    rel: *mut sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    slot: c_int,
) -> Result<bool, SiftError> {
    let mut op = CTierPgOp {
        rel,
        e,
        n0: slot,
        ..Default::default()
    };
    tier_op(12, &mut op)?;
    Ok(op.b0)
}
pub(crate) struct TierPartLockGuard(pub(crate) *mut c_void, pub(crate) u64);
impl Drop for TierPartLockGuard {
    fn drop(&mut self) {
        unlock_op(self.0.cast(), 1, self.1);
    }
}
struct CompLockGuard(*mut c_void, u64);
impl Drop for CompLockGuard {
    fn drop(&mut self) {
        unlock_op(self.0.cast(), 2, self.1);
    }
}
fn ttl_commit(
    s: &Step,
    slot: c_int,
    cutoff: i64,
    e: &CSiftPartitionEntry,
) -> Result<(), SiftError> {
    unsafe {
        let (parts_raw, np) = mf_read_parts(s.rel, e)?;
        let parts = {
            let ptr: *const CSiftPartDesc = parts_raw.cast();
            crate::guard::opt_slice(ptr, np.max(0) as usize)
        };
        let eff_cut = if time_dirty(s.rel, e, slot)? {
            i64::MIN
        } else {
            cutoff
        };
        let plan_p = sift_ttl_plan(parts_raw.cast(), np, slot, eff_cut, s.horizon);
        struct PlanGuard(*mut crate::f2::storage::meta::ttl::SiftTtlPlanC);
        impl Drop for PlanGuard {
            fn drop(&mut self) {
                unsafe { sift_ttl_plan_free(self.0) };
            }
        }
        let _pg = PlanGuard(plan_p);
        let plan = &mut *plan_p;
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
                    unlock_op(self.0.cast(), 0, 0);
                }
            }
        }
        let _rg = RelExclGuard(s.rel.cast(), locked_rel);
        let by_gen: HashMap<u64, &CSiftPartDesc> = parts.iter().map(|p| (p.part_gen, p)).collect();
        let mut upd = Vec::with_capacity((plan.nmark + plan.nunmark).max(0) as usize);
        for &g in opt_slice(plan.mark_gens, plan.nmark.max(0) as usize) {
            if let Some(&d) = by_gen.get(&g) {
                let mut copy = *d;
                copy.ext_flags |= SIFT_PART_EXT_EXPIRED;
                upd.push(copy);
            }
        }
        for &g in opt_slice(plan.unmark_gens, plan.nunmark.max(0) as usize) {
            if let Some(&d) = by_gen.get(&g) {
                let mut copy = *d;
                copy.ext_flags &= !SIFT_PART_EXT_EXPIRED;
                upd.push(copy);
            }
        }
        if plan.ndrop + (upd.len() as i32) > 0 {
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
                n1: upd.len() as i32,
                s0: rop.p2.cast(),
                i0: i64::from(rop.n2),
                b2: true,
                ..Default::default()
            };
            tier_op(15, &mut cop)?;
            if plan.ndrop > 0 {
                crash_or_gate(1);
            }
            let rname = crate::f2::storage::tier::policy::sql::rel_name(s.rel);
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
}
pub(crate) fn ttl_cut(
    s: &Step,
    slot: c_int,
    cutoff: i64,
    listed: &CSiftPartitionEntry,
) -> Result<(), SiftError> {
    unsafe {
        let mut gens = Vec::new();
        let entry_opt = {
            let mut lop = CTierPgOp {
                rel: s.rel,
                n0: 0,
                u0: listed.part_id,
                ..Default::default()
            };
            tier_op(11, &mut lop)?;
            let _plg = TierPartLockGuard(s.rel.cast(), listed.part_id);
            let eopt = entry_locked(s.rel, listed)?;
            if let Some(ref e) = eopt
                && !time_dirty(s.rel, e, slot)?
            {
                let (parts_raw, np) = mf_read_parts(s.rel, e)?;
                gens.resize(np.max(1) as usize, 0u64);
                let ncut = sift_ttl_cut_gens(
                    opt_slice(parts_raw.cast(), np.max(0) as usize),
                    np,
                    slot,
                    cutoff,
                    s.horizon,
                    gens.as_mut_ptr(),
                );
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
                n0: gens.len() as i32,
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
}
pub(crate) struct TtlRunner {
    pub(crate) s: Step,
    pub(crate) slot: c_int,
    pub(crate) cutoff: i64,
    pub(crate) walk: TierManifestWalk,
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
        let _plg = TierPartLockGuard(self.s.rel.cast(), listed.part_id);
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
pub(crate) fn ttl_unmark_all_impl(rel: *mut sift_abi::HostRel) -> Result<(), SiftError> {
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
        walk: TierManifestWalk::begin(rel)?,
    };
    ttl_step(&mut runner)
}
fn commit_tiered(
    s: &Step,
    listed: &CSiftPartitionEntry,
    uploaded: &[CSiftPartDesc],
    refs: &mut [SiftTierPartRefC],
) -> Result<(), SiftError> {
    unsafe {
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
        let _clg = CompLockGuard(s.rel.cast(), listed.part_id);
        let mut plop = CTierPgOp {
            rel: s.rel,
            n0: 0,
            u0: listed.part_id,
            ..Default::default()
        };
        tier_op(11, &mut plop)?;
        let _plg = TierPartLockGuard(s.rel.cast(), listed.part_id);
        let Some(e) = mf_find_entry(s.rel, listed.part_id, listed.key_lo.as_ptr())? else {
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
        let (parts_raw, np) = mf_read_parts(s.rel, &e)?;
        let parts = {
            let ptr: *const CSiftPartDesc = parts_raw.cast();
            crate::guard::opt_slice(ptr, np.max(0) as usize)
        };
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
            r.header_blk = INVALID_BLOCK_NUMBER;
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
                n1: gens.len() as i32,
                b0: false,
                ..Default::default()
            };
            tier_op(13, &mut rop)?;
            let mut cop = CTierPgOp {
                rel: s.rel,
                u0: e.part_id,
                p0: e.key_lo.as_ptr().cast_mut().cast(),
                p2: remote.as_ptr().cast_mut().cast(),
                n1: remote.len() as i32,
                b0: true,
                p3: kept_refs.as_ptr().cast_mut().cast(),
                n2: kept_refs.len() as i32,
                s0: rop.p2.cast(),
                i0: i64::from(rop.n2),
                ..Default::default()
            };
            tier_op(15, &mut cop)?;
            crash_or_gate(2);
        }
        Ok(())
    }
}
fn move_part(
    s: &Step,
    t: &TierRun,
    e: &CSiftPartitionEntry,
    d: &CSiftPartDesc,
    rref: &mut SiftTierPartRefC,
) -> Result<TierMove, SiftError> {
    unsafe {
        let mut pop = CTierPgOp {
            rel: s.rel,
            d,
            e,
            ..Default::default()
        };
        tier_op(17, &mut pop)?;
        let part = &*pop.p0.cast::<CSiftPart>();
        if part.is_packed || (part.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0 {
            return Ok(TierMove::Skipped);
        }
        if !sift_part_section(pop.p0.cast(), SEC_VARIANT_EXC).is_null() {
            if part.hdr.version < SIFT_PARTHDR_VERSION_2_1 {
                return Ok(TierMove::Skipped);
            }
            let mut ri = CTierPgOp {
                rel: s.rel,
                ..Default::default()
            };
            crate::f2::storage::tier::policy::sift_tier_pg_info(1, &mut ri);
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
        sift_pg_base::guard::copy_opt(part.inline_payload.cast::<u8>(), image.as_mut_ptr(), ilen);
        if image.len() < size_of::<CPartHeaderData>() {
            return Err(SiftError::corrupt_data(
                "part inline payload shorter than header",
            ));
        }
        let mut h = image.as_ptr().cast::<CPartHeaderData>().read_unaligned();
        strip_object_image_extents(
            &mut image,
            h.extents_off as usize,
            h.ninline_extents as usize,
            size_of::<CExtent>(),
        );
        h.total_extents = 0;
        h.ninline_extents = 0;
        h.extlist_blk = INVALID_BLOCK_NUMBER;
        h.fmt21_flags &= !SIFT_PART_F21_WIDE;
        image
            .as_mut_ptr()
            .cast::<CPartHeaderData>()
            .write_unaligned(h);
        let sec_sl = crate::guard::opt_slice(part.secdir, usize::from(part.hdr.nsec));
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
        crate::f2::storage::tier::policy::sift_tier_pg_info(8, &mut cb_info);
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
        crate::f2::storage::tier::policy::sift_tier_pg_info(1, &mut ri);
        let rel_num = ri.u1 as u32;
        let mut key: [c_char; 160] = [0; 160];
        sift_tier_object_key_ver(
            key.as_mut_ptr(),
            key.len(),
            t.pol.scope_id,
            rel_num,
            e.part_id as u32,
            d.part_gen,
            use_v2,
        );
        let mut err = SiftTierErrC::default();
        let st = sift_tier_upload_opts(
            t.be,
            key.as_ptr(),
            (&raw const src).cast(),
            t.pol.policy_id,
            current_ts(),
            use_v2,
            rref,
            &mut err,
        );
        if st != SIFT_TIER_OK {
            warn_store("cannot move a part to object storage", &err);
            return Ok(TierMove::StoreFailed);
        }
        rref.rel_number = rel_num;
        crash_or_gate(3);
        crash_or_gate(4);
        Ok(TierMove::Uploaded)
    }
}
pub(crate) struct TierOutRunner<'a> {
    pub(crate) s: Step,
    pub(crate) t: &'a TierRun,
    pub(crate) walk: TierManifestWalk,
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
        unsafe {
            let listed = *self.walk.enter(partition);
            self.uploaded.clear();
            self.refs.clear();
            self.parts.clear();
            let Some(e) = mf_find_entry(self.s.rel, listed.part_id, listed.key_lo.as_ptr())? else {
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
            let (parts_raw, np) = mf_read_parts(self.s.rel, &e)?;
            let cap = budget.min(np.max(0) as usize);
            if cap == 0 {
                return Ok(None);
            }
            self.e = e;
            self.parts = {
                let ptr: *const CSiftPartDesc = parts_raw.cast();
                crate::guard::opt_slice(ptr, np.max(0) as usize)
            }
            .to_vec();
            Ok(Some(self.parts.len()))
        }
    }
    fn eligible(&mut self, part: usize) -> Result<bool, SiftError> {
        Ok(unsafe {
            sift_tier_part_eligible(
                (&raw const self.parts[part]).cast(),
                self.t.slot,
                self.t.cutoff,
            )
        })
    }
    fn upload(&mut self, part: usize) -> Result<TierMove, SiftError> {
        let cur = unsafe { sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
        let cx = sift_pg_base::guard::host_out(ptr::null_mut(), |cx, eb| unsafe {
            sift_r3_host_alloc_exact_cx(cur, c"sift tier part".as_ptr(), cx, eb)
        })?;
        let _cg = crate::f2::storage::store::types::StoreMcxtGuard { cx, prev: None };
        let mut rref: SiftTierPartRefC = FromZeros::new_zeroed();
        let mv = {
            let _mg = unsafe { McxtRestoreGuard::switch_to(cx) };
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
