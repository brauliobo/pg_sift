use super::remote_api::SiftTierPfTableStepArgs;
use crate::f2::storage::abi::base::{SEC_GRANULES, sift_f2d_part_section};

use super::upload::{CTierRemote, stream_base};
use crate::f2::storage::tier::cache::TierCache;
use crate::f2::storage::tier::core::{SIFT_TIER_E_CORRUPT, SIFT_TIER_OK, SiftTierErrC, write_tier_err};
use crate::f2::storage::tier::io::CTierBackend;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::SiftTierRemote;
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::obj::ranges_cover;
use sift_f2_tier::prefetch::{
    PrefetchConfig, PrefetchPlan, RawRange, SIFT_TIER_PF_MAX_CONCURRENT, SIFT_TIER_PF_MAX_OUTSTANDING,
    SIFT_TIER_PF_WINDOW_GRANULES,
};
use sift_f2_tier::tier_prefetch_records::{PfBuf, PfQueued};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
/// C-ABI mirror of `SiftTierVia` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierVia {
    pub be: *mut CTierBackend,
    pub cache: *mut TierCache,
}
const _: () = assert!(size_of::<CTierVia>() == 16);
pub use sift_f2_tier::tier_prefetch_wire_types::CTierRawRange;
pub use sift_f2_tier::wire::RemoteRange;
pub(crate) struct CTierAsyncDone {
    pub slot: usize,
    pub data: Vec<u8>,
    pub status: c_int,
    pub err: SiftTierErrC,
}
use crate::f2::storage::tier::policy::op_dispatch::pf_slot_cb_cleanup;
use crate::f2::storage::tier::s3_open::{
    sift_r3_s3_async_cancel, sift_r3_s3_async_step, sift_r3_s3_async_submit, sift_rs_s3_async_pop,
};
#[derive(Debug)]
struct PfSlot {
    active: bool,
    req: Option<usize>,
    stream_off: u64,
    len: u64,
    first_range: u32,
    last_range: u32,
}
impl Default for PfSlot {
    fn default() -> Self {
        Self { active: false, req: None, stream_off: 0, len: 0, first_range: 0, last_range: 0 }
    }
}
#[derive(Debug)]
pub struct RustTierPrefetch {
    via: CTierVia,
    remote: ptr::NonNull<CTierRemote>,
    slots: [PfSlot; SIFT_TIER_PF_MAX_CONCURRENT],
    ninflight: usize,
    inflight_bytes: u64,
    queue: Vec<PfQueued>,
    qhead: usize,
    ready: Vec<PfBuf>,
    ready_bytes: u64,
    cursor_off: u64,
    has_err: bool,
    err_off: u64,
    err_len: u64,
    err_status: c_int,
    err_detail: SiftTierErrC,
}
impl RustTierPrefetch {
    fn evict_behind(&mut self, min_off: u64) {
        let mut removed_bytes = 0u64;
        self.ready.retain(|b| {
            if b.stream_off + (b.data.len() as u64) <= min_off {
                removed_bytes += b.data.len() as u64;
                false
            } else {
                true
            }
        });
        self.ready_bytes = self.ready_bytes.saturating_sub(removed_bytes);
    }
    fn range_covered(&self, off: u64, len: u64) -> bool {
        unsafe {
            let end = off + len;
            if self.ready.iter().any(|b| b.stream_off <= off && b.stream_off + (b.data.len() as u64) >= end) {
                return true;
            }
            if self.slots.iter().any(|s| s.active && s.stream_off <= off && s.stream_off + s.len >= end) {
                return true;
            }
            if self.queue[self.qhead..].iter().any(|q| q.stream_off <= off && q.stream_off + q.len >= end) {
                return true;
            }
            let base = stream_base(self.remote.as_ref());
            let obj = self.remote.as_ref().ref_data.object();
            self.via.cache.as_mut().is_some_and(|c| {
                pg_global::result_out(false, |has| {
                    *has = c.has_range(obj, base + off, len)?;
                    Ok(())
                })
            })
        }
    }
    fn record_err(&mut self, off: u64, len: u64, st: c_int, err: &SiftTierErrC) {
        if !self.has_err {
            self.has_err = true;
            self.err_off = off;
            self.err_len = len;
            self.err_status = st;
            self.err_detail = *err;
        }
    }
    fn dispatch(&mut self, owner_ptr: usize) {
        unsafe {
            let base = stream_base(self.remote.as_ref());
            let key = self.remote.as_ref().name();
            while self.qhead < self.queue.len() && self.ninflight < SIFT_TIER_PF_MAX_CONCURRENT {
                let q = &self.queue[self.qhead];
                if self.inflight_bytes + q.len > SIFT_TIER_PF_MAX_OUTSTANDING {
                    break;
                }
                let Some(slot_idx) = self.slots.iter().position(|s| !s.active) else {
                    break;
                };
                let q_off = q.stream_off;
                let q_len = q.len;
                let q_first = q.first_range;
                let q_last = q.last_range;
                let slot = &mut self.slots[slot_idx];
                let data = vec![0u8; q_len as usize];
                slot.stream_off = q_off;
                slot.len = q_len;
                slot.first_range = q_first;
                slot.last_range = q_last;
                let mut err = SiftTierErrC::default();
                match sift_r3_s3_async_submit(
                    &mut *self.via.be.cast(),
                    owner_ptr,
                    key,
                    base + q_off,
                    data,
                    slot_idx,
                    &mut err,
                ) {
                    Ok(req) => slot.req = Some(req),
                    Err(st) => {
                        self.record_err(q_off, q_len, st, &err);
                        self.qhead += 1;
                        break;
                    }
                }
                slot.active = true;
                self.ninflight += 1;
                self.inflight_bytes += q_len;
                self.qhead += 1;
            }
            if self.qhead == self.queue.len() {
                self.queue.clear();
                self.qhead = 0;
            }
        }
    }
    fn verify_and_publish(&mut self, slot_idx: usize, data: Vec<u8>, st: c_int, err: &SiftTierErrC) {
        unsafe {
            if slot_idx >= SIFT_TIER_PF_MAX_CONCURRENT {
                return;
            }
            let slot = &mut self.slots[slot_idx];
            slot.active = false;
            slot.req = None;
            self.ninflight = self.ninflight.saturating_sub(1);
            self.inflight_bytes = self.inflight_bytes.saturating_sub(slot.len);
            let s_off = slot.stream_off;
            let s_len = slot.len;
            let first_r = slot.first_range;
            let last_r = slot.last_range;

            if st != SIFT_TIER_OK {
                self.record_err(s_off, s_len, st, err);
                return;
            }
            let ranges = self.remote.as_ref().ranges();
            for (j, g) in
                ranges.iter().enumerate().skip(first_r as usize).take((last_r.saturating_sub(first_r) + 1) as usize)
            {
                let g_len = u64::from(g.len);
                if g.off < s_off || g.off + g_len > s_off + s_len {
                    continue;
                }
                let rel_off = (g.off - s_off) as usize;
                if crc32c_extend(0, &data[rel_off..(rel_off + g.len as usize)]) != g.crc32c {
                    let ks = self.remote.as_ref().name();
                    let mut cerr = SiftTierErrC::default();
                    let _ = write_tier_err(
                        &mut cerr,
                        SIFT_TIER_E_CORRUPT,
                        &format!("range {j} of object {ks} has the wrong checksum"),
                    );
                    self.record_err(s_off, s_len, SIFT_TIER_E_CORRUPT, &cerr);
                    return;
                }
            }
            let vgen = self.remote.as_ref().verified_gen;
            if !vgen.is_null() {
                let vgen_s = opt_slice_mut(vgen, ranges.len());
                let base = stream_base(self.remote.as_ref());
                let obj = self.remote.as_ref().ref_data.object();
                for (j, g) in
                    ranges.iter().enumerate().skip(first_r as usize).take((last_r.saturating_sub(first_r) + 1) as usize)
                {
                    let g_len = u64::from(g.len);
                    if g.off >= s_off && g.off + g_len <= s_off + s_len {
                        vgen_s[j] = self.via.cache.as_ref().map_or(0, |c| c.slot_gen(obj, base + g.off, g_len));
                    }
                }
            }
            self.ready_bytes += s_len;
            self.ready.push(PfBuf { stream_off: s_off, data });
        }
    }
    fn poll(&mut self, owner_ptr: usize, wait_ms: c_int) {
        unsafe {
            if self.ninflight > 0 {
                let (mut inflight, mut err): (c_int, _) = (0, SiftTierErrC::default());
                let _ = sift_r3_s3_async_step(&mut *self.via.be.cast(), owner_ptr, wait_ms, &mut inflight, &mut err);
            }
            while let Some(done) = pg_global::result_out(None, |done| {
                *done = sift_rs_s3_async_pop(&mut *self.via.be.cast(), owner_ptr)?;
                Ok(())
            }) {
                self.verify_and_publish(done.slot, done.data, done.status, &done.err);
            }
            self.dispatch(owner_ptr);
        }
    }
    fn pending_covers(&self, at: u64) -> bool {
        self.slots.iter().any(|s| s.active && s.stream_off <= at && at < s.stream_off + s.len)
            || self.queue[self.qhead..].iter().any(|q| q.stream_off <= at && at < q.stream_off + q.len)
    }
}
pub extern "C" fn sift_tier_pf_open(via: Option<&CTierVia>, r: Option<&mut SiftTierRemote>) -> *mut RustTierPrefetch {
    let (Some(&v), Some(r)) = (via, r) else { return ptr::null_mut() };
    unsafe {
        if v.be.is_null() || (*v.be).is_local {
            return ptr::null_mut();
        }
        let mut remote = ptr::NonNull::from(&mut *ptr::from_mut(r).cast::<CTierRemote>());
        let part = remote.as_ref();
        if !part.pf.is_null() || part.index_levels > 0 || part.ranges.is_null() {
            return ptr::null_mut();
        }
        let pf = Box::into_raw(Box::new(RustTierPrefetch {
            via: v,
            remote,
            slots: core::array::from_fn(|_| PfSlot::default()),
            ninflight: 0,
            inflight_bytes: 0,
            queue: Vec::new(),
            qhead: 0,
            ready: Vec::new(),
            ready_bytes: 0,
            cursor_off: 0,
            has_err: false,
            err_off: 0,
            err_len: 0,
            err_status: SIFT_TIER_OK,
            err_detail: SiftTierErrC::default(),
        }));
        remote.as_mut().pf = pf;
        pf
    }
}
pub unsafe extern "C" fn sift_tier_pf_close(pf: *mut RustTierPrefetch) {
    sift_pg_base::ffi_catch_or!((), unsafe {
        let Some(mut state) = sift_pg_base::guard::take_raw_box(pf) else {
            return;
        };
        let part = state.remote.as_mut();
        if part.pf == pf {
            part.pf = ptr::null_mut();
        }
        for s in &mut state.slots {
            if let Some(req) = s.req.take() {
                sift_r3_s3_async_cancel(&mut *state.via.be.cast(), req);
            }
        }
    });
}
pub extern "C" fn sift_tier_pf_enqueue(
    pf: Option<&mut RustTierPrefetch>,
    raw: Option<sift_pg_base::pg::borrow::PgRef<'_, CTierRawRange>>,
    nraw: c_int,
) {
    let (Some(state), Some(raw)) = (pf, raw) else { return };
    if nraw <= 0 {
        return;
    }
    unsafe {
        let owner = ptr::from_mut(state) as usize;
        state.poll(owner, 0);
        let remote = state.remote.as_ref();
        let stream_len = remote.hdr.stream_len;
        let ranges = remote.ranges();
        let raw_s = opt_slice(raw.as_ptr(), nraw as usize);
        let mut desired: Vec<RawRange> = Vec::new();
        for item in raw_s {
            if item.len == 0 || item.off.saturating_add(item.len) > stream_len {
                continue;
            }
            let (first, n) = ranges_cover(ranges, item.off, item.len);
            for g in &ranges[first..first + n] {
                if !state.range_covered(g.off, u64::from(g.len)) {
                    desired.push(RawRange { off: g.off, len: u64::from(g.len) });
                }
            }
        }
        if desired.is_empty() {
            return;
        }
        let planned = PrefetchPlan::plan(&desired, &PrefetchConfig::default());
        for pl in &planned.ranges {
            if state.range_covered(pl.off, pl.len) {
                continue;
            }
            let (first, n) = ranges_cover(ranges, pl.off, pl.len);
            if n == 0 {
                continue;
            }
            state.queue.push(PfQueued {
                stream_off: pl.off,
                len: pl.len,
                first_range: first as u32,
                last_range: (first + n - 1) as u32,
            });
        }
        state.dispatch(owner);
    }
}
pub extern "C" fn sift_tier_pf_advance(pf: Option<&mut RustTierPrefetch>, cursor_off: u64) {
    let Some(state) = pf else { return };
    let owner = ptr::from_mut(state) as usize;
    if cursor_off > state.cursor_off {
        state.cursor_off = cursor_off;
        state.evict_behind(cursor_off);
    }
    state.poll(owner, 0);
}
/// Reads from what is prefetched; `None` when some of it is neither there nor on its way.
///
/// # Safety
/// `pf` is null or an open prefetcher whose part, store and cache are open, and nothing else uses them during the call.
pub(crate) fn sift_rs_tier_pf_read(
    pf: Option<&mut RustTierPrefetch>,
    off: u64,
    dst: &mut [u8],
    tier_err: &mut SiftTierErrC,
) -> Result<Option<c_int>, sift_host::SiftError> {
    // SAFETY: the caller promises an open prefetcher.
    let Some(state) = pf else { return Ok(None) };
    if dst.is_empty() {
        return Ok(None);
    }
    let owner = ptr::from_mut(state) as usize;
    state.poll(owner, 0);
    let (mut done, end) = (0usize, off + dst.len() as u64);
    while !dst[done..].is_empty() {
        let at = off + done as u64;
        let ready = state.ready.iter().find(|b| b.stream_off <= at && at < b.stream_off + b.data.len() as u64);
        if let Some(b) = ready {
            let data = &b.data[(at - b.stream_off) as usize..];
            let out = &mut dst[done..];
            let take = data.len().min(out.len());
            out[..take].copy_from_slice(&data[..take]);
            done += take;
            continue;
        }
        if state.has_err && state.err_off < end && state.err_off + state.err_len > at {
            *tier_err = state.err_detail;
            return Ok(Some(state.err_status));
        }
        if !state.pending_covers(at) {
            return Ok(None);
        }
        sift_pg_base::pg::check_interrupts()?;
        state.dispatch(owner);
        state.poll(owner, 50);
    }
    Ok(Some(SIFT_TIER_OK))
}

pub(crate) fn sift_rs_tier_pf_table_step(
    SiftTierPfTableStepArgs { rel, pin, g, owner_cx, pf_slot, next_g, cb_armed }: SiftTierPfTableStepArgs<'_>,
    wanted: impl Fn(u32) -> bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gdir_s = pin.granules();
        let ng = gdir_s.len() as u32;
        if g >= ng {
            return Ok(());
        }
        let part = pin.part_ptr();
        let remote = (*part).remote;
        if remote.is_null() {
            return Ok(());
        }
        let Some(gs) = sift_f2d_part_section(part, SEC_GRANULES).as_ref() else { return Ok(()) };
        if !*cb_armed {
            sift_pg_base::guard::call_host(|err| {
                crate::f2::storage::col_delta::sift_host_mcxt_register_cb(
                    owner_cx.as_ptr(),
                    pf_slot_cb_cleanup,
                    pf_slot.cast(),
                    err,
                )
            })?;
            *cb_armed = true;
        }
        if (*pf_slot).is_null() {
            *pf_slot = crate::f2::storage::compact::runner::pg_try::pg_try(move || {
                sift_pg_base::pg::borrow::PgRefOpt::as_ptr(super::build_anchor::sift_tier_host_pf_open(
                    rel,
                    remote.cast::<sift_abi::handles::SiftTierRemote>().as_ref(),
                ))
                .cast()
            })?;
        }
        let pf = *pf_slot;
        if pf.is_null() {
            return Ok(());
        }
        let gs_off = gs.off;
        if g >= *next_g {
            let hi = ng.min(g.saturating_add(SIFT_TIER_PF_WINDOW_GRANULES as u32));
            let mut raw = [CTierRawRange { off: 0, len: 0 }; SIFT_TIER_PF_WINDOW_GRANULES];
            let mut nraw = 0usize;
            for (k, &dk) in gdir_s.iter().enumerate().skip(g as usize).take((hi - g) as usize) {
                let k_u32 = k as u32;
                if dk.data_len > 0 && (k_u32 == g || wanted(k_u32)) {
                    raw[nraw] = CTierRawRange { off: gs_off + dk.data_off, len: u64::from(dk.data_len) };
                    nraw += 1;
                }
            }
            *next_g = hi;
            if nraw > 0 {
                sift_tier_pf_enqueue(pf.as_mut(), sift_pg_base::pg::borrow::PgRef::from_raw(raw.as_ptr()), nraw as i32);
            }
        }
        let dg = gdir_s[g as usize];
        sift_tier_pf_advance(pf.as_mut(), gs_off + dg.data_off);
        Ok(())
    }
}
