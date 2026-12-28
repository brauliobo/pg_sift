use crate::f2::storage::abi::base::{CGranuleDesc, SEC_GRANULES, sift_f2d_part_section};
use crate::f2::storage::tier::cache_api::{sift_tier_cache_has_range, sift_tier_cache_slot_gen};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_CORRUPT, SIFT_TIER_OK, SiftTierErrC, write_tier_err,
};
use crate::f2::storage::tier::io::{CTierBackend, CTierRangeGet};
use crate::f2::storage::tier::obj_parse::sift_tier_ranges_cover;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::handles::SiftTierRemote;
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::prefetch::{
    PrefetchConfig, PrefetchPlan, RawRange, SIFT_TIER_PF_MAX_CONCURRENT,
    SIFT_TIER_PF_MAX_OUTSTANDING, SIFT_TIER_PF_WINDOW_GRANULES,
};
use sift_f2_tier::wire::{RemotePartHeader, SIFT_TIER_OBJ_V2};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
const OFF_REMOTE_KEY: usize = 0;
const OFF_REMOTE_REF: usize = 160;
const OFF_REMOTE_HDR: usize = 256;
const OFF_REMOTE_RANGES: usize = 328;
const OFF_REMOTE_VERIFIED_GEN: usize = 336;
const OFF_REMOTE_INDEX_LEVELS: usize = 344;
const OFF_REMOTE_PF: usize = 496;
const OFF_REF_FLAGS: usize = 12;
const OFF_HDR_HEADER_LEN: usize = 12;
const OFF_HDR_NRANGES: usize = 28;
const OFF_HDR_STREAM_LEN: usize = 32;
const OFF_PIN_PART: usize = 160;
const OFF_PIN_GDIR: usize = 480;
use crate::f2::storage::abi::OFF_PART_HDR_NGRANULES;
use crate::f2::storage::abi::consts::OFF_PART_REMOTE;
/// C-ABI mirror of `SiftTierVia` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierVia {
    pub be: *mut CTierBackend,
    pub cache: *mut c_void,
}
const _: () = assert!(size_of::<CTierVia>() == 16);
/// C-ABI mirror of `SiftRemoteRange` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRemoteRange {
    pub col: u32,
    pub granule: u32,
    pub off: u64,
    pub len: u32,
    pub crc32c: u32,
}
const _: () = assert!(size_of::<CRemoteRange>() == 24);
/// C-ABI mirror of `SiftTierRawRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierRawRange {
    pub off: u64,
    pub len: u64,
}
const _: () = assert!(size_of::<CTierRawRange>() == 16);
/// C-ABI mirror of `SiftTierAsyncDone` (240 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierAsyncDone {
    pub ud: *mut c_void,
    pub status: c_int,
    pub err: SiftTierErrC,
}
const _: () = assert!(size_of::<CTierAsyncDone>() == 240);
type AsyncSubmitFn = unsafe extern "C" fn(
    be: *mut CTierBackend,
    owner: *mut c_void,
    get: *const CTierRangeGet,
    ud: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int;
type AsyncStepFn = unsafe extern "C" fn(
    be: *mut CTierBackend,
    owner: *mut c_void,
    wait_ms: c_int,
    inflight: *mut c_int,
    err: *mut SiftTierErrC,
) -> c_int;
type AsyncPopFn = unsafe extern "C" fn(
    be: *mut CTierBackend,
    owner: *mut c_void,
    done: *mut CTierAsyncDone,
) -> bool;
type AsyncCancelFn = unsafe extern "C" fn(be: *mut CTierBackend, req: *mut c_void);
#[repr(C)]
struct CTierBackendOpsPartial {
    _head: [*const c_void; 8],
    async_submit: Option<AsyncSubmitFn>,
    async_step: Option<AsyncStepFn>,
    async_pop: Option<AsyncPopFn>,
    async_cancel: Option<AsyncCancelFn>,
}
use crate::f2::storage::tier::policy::op_dispatch::{
    sift_r3_tier_host_pf_open_try, sift_r3_tier_pf_register_cb,
};
#[derive(Debug)]
struct PfBuf {
    stream_off: u64,
    data: Vec<u8>,
}
#[derive(Debug)]
struct PfSlot {
    active: bool,
    req: *mut c_void,
    stream_off: u64,
    len: u64,
    first_range: u32,
    last_range: u32,
    buf: Vec<u8>,
}
impl Default for PfSlot {
    fn default() -> Self {
        Self {
            active: false,
            req: ptr::null_mut(),
            stream_off: 0,
            len: 0,
            first_range: 0,
            last_range: 0,
            buf: Vec::new(),
        }
    }
}
#[derive(Debug)]
struct PfQueued {
    stream_off: u64,
    len: u64,
    first_range: u32,
    last_range: u32,
}
#[derive(Debug)]
pub struct RustTierPrefetch {
    via: CTierVia,
    remote: *mut c_void,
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
#[inline]
unsafe fn remote_stream_base(r: *const c_void) -> u64 {
    unsafe {
        let flags = r
            .byte_add(OFF_REMOTE_REF + OFF_REF_FLAGS)
            .cast::<u32>()
            .read();
        if (flags & SIFT_TIER_OBJ_V2) != 0 {
            0
        } else {
            let header_len = r
                .byte_add(OFF_REMOTE_HDR + OFF_HDR_HEADER_LEN)
                .cast::<u32>()
                .read();
            (size_of::<RemotePartHeader>() as u64) + u64::from(header_len)
        }
    }
}
#[inline]
unsafe fn remote_nranges(r: *const c_void) -> u32 {
    unsafe {
        r.byte_add(OFF_REMOTE_HDR + OFF_HDR_NRANGES)
            .cast::<u32>()
            .read()
    }
}
#[inline]
unsafe fn remote_stream_len(r: *const c_void) -> u64 {
    unsafe {
        r.byte_add(OFF_REMOTE_HDR + OFF_HDR_STREAM_LEN)
            .cast::<u64>()
            .read()
    }
}
#[inline]
unsafe fn remote_ranges(r: *const c_void) -> *const CRemoteRange {
    unsafe {
        r.byte_add(OFF_REMOTE_RANGES)
            .cast::<*const CRemoteRange>()
            .read()
    }
}
#[inline]
unsafe fn remote_key_ptr(r: *const c_void) -> *const c_char {
    unsafe { r.byte_add(OFF_REMOTE_KEY).cast::<c_char>() }
}
#[inline]
unsafe fn remote_ref_ptr(r: *const c_void) -> *const c_void {
    unsafe { r.byte_add(OFF_REMOTE_REF) }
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
            if self
                .ready
                .iter()
                .any(|b| b.stream_off <= off && b.stream_off + (b.data.len() as u64) >= end)
            {
                return true;
            }
            if self
                .slots
                .iter()
                .any(|s| s.active && s.stream_off <= off && s.stream_off + s.len >= end)
            {
                return true;
            }
            if self.queue[self.qhead..]
                .iter()
                .any(|q| q.stream_off <= off && q.stream_off + q.len >= end)
            {
                return true;
            }
            if !self.via.cache.is_null() {
                let base = remote_stream_base(self.remote);
                if sift_tier_cache_has_range(
                    self.via.cache.cast(),
                    remote_ref_ptr(self.remote).cast(),
                    base + off,
                    len,
                ) {
                    return true;
                }
            }
            false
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
    fn ops(&self) -> &CTierBackendOpsPartial {
        unsafe { &*(*self.via.be).ops.cast::<CTierBackendOpsPartial>() }
    }
    fn dispatch(&mut self, owner_ptr: *mut c_void) {
        unsafe {
            let Some(submit_fn) = self.ops().async_submit else {
                return;
            };
            let base = remote_stream_base(self.remote);
            let key_ptr = remote_key_ptr(self.remote);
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
                slot.buf = vec![0u8; q_len as usize];
                slot.stream_off = q_off;
                slot.len = q_len;
                slot.first_range = q_first;
                slot.last_range = q_last;
                let get = CTierRangeGet {
                    key: key_ptr,
                    off: base + q_off,
                    len: q_len,
                    dst: slot.buf.as_mut_ptr().cast(),
                };
                let mut req = ptr::null_mut();
                let mut err = SiftTierErrC::default();
                let ud = (slot_idx + 1) as *mut u8;
                let st = submit_fn(self.via.be, owner_ptr, &get, ud.cast(), &mut req, &mut err);
                if st != SIFT_TIER_OK {
                    slot.buf.clear();
                    slot.req = ptr::null_mut();
                    self.record_err(q_off, q_len, st, &err);
                    self.qhead += 1;
                    break;
                }
                slot.req = req;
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
    fn verify_and_publish(&mut self, slot_idx: usize, st: c_int, err: &SiftTierErrC) {
        unsafe {
            if slot_idx >= SIFT_TIER_PF_MAX_CONCURRENT {
                return;
            }
            let slot = &mut self.slots[slot_idx];
            slot.active = false;
            slot.req = ptr::null_mut();
            self.ninflight = self.ninflight.saturating_sub(1);
            self.inflight_bytes = self.inflight_bytes.saturating_sub(slot.len);
            let s_off = slot.stream_off;
            let s_len = slot.len;
            let first_r = slot.first_range;
            let last_r = slot.last_range;
            let data = core::mem::take(&mut slot.buf);
            if st != SIFT_TIER_OK {
                self.record_err(s_off, s_len, st, err);
                return;
            }
            let nranges = remote_nranges(self.remote);
            let ranges = slice::from_raw_parts(remote_ranges(self.remote), nranges as usize);
            for (j, g) in ranges
                .iter()
                .enumerate()
                .skip(first_r as usize)
                .take((last_r.saturating_sub(first_r) + 1) as usize)
            {
                let g_len = u64::from(g.len);
                if g.off < s_off || g.off + g_len > s_off + s_len {
                    continue;
                }
                let rel_off = (g.off - s_off) as usize;
                if crc32c_extend(0, &data[rel_off..(rel_off + g.len as usize)]) != g.crc32c {
                    let ks = CStr::from_ptr(remote_key_ptr(self.remote))
                        .to_str()
                        .unwrap_or("");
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
            let vgen = self
                .remote
                .byte_add(OFF_REMOTE_VERIFIED_GEN)
                .cast::<*mut u64>()
                .read();
            if !vgen.is_null() {
                let base = remote_stream_base(self.remote);
                let rref = remote_ref_ptr(self.remote);
                for (j, g) in ranges
                    .iter()
                    .enumerate()
                    .skip(first_r as usize)
                    .take((last_r.saturating_sub(first_r) + 1) as usize)
                {
                    let g_len = u64::from(g.len);
                    if g.off >= s_off && g.off + g_len <= s_off + s_len {
                        let sg = sift_tier_cache_slot_gen(
                            self.via.cache.cast(),
                            rref.cast(),
                            base + g.off,
                            g_len,
                        );
                        vgen.add(j).write(sg);
                    }
                }
            }
            self.ready_bytes += s_len;
            self.ready.push(PfBuf {
                stream_off: s_off,
                data,
            });
        }
    }
    fn poll(&mut self, owner_ptr: *mut c_void, wait_ms: c_int) {
        unsafe {
            let step_fn = self.ops().async_step;
            let pop_fn = self.ops().async_pop;
            if self.ninflight > 0
                && let Some(step) = step_fn
            {
                let mut inflight: c_int = 0;
                let mut err = SiftTierErrC::default();
                let _ = step(self.via.be, owner_ptr, wait_ms, &mut inflight, &mut err);
            }
            if let Some(pop) = pop_fn {
                let mut done = CTierAsyncDone {
                    ud: ptr::null_mut(),
                    status: SIFT_TIER_OK,
                    err: SiftTierErrC::default(),
                };
                while pop(self.via.be, owner_ptr, &mut done) {
                    let slot_idx = (done.ud as usize).wrapping_sub(1);
                    self.verify_and_publish(slot_idx, done.status, &done.err);
                }
            }
            self.dispatch(owner_ptr);
        }
    }
    fn pending_covers(&self, at: u64) -> bool {
        self.slots
            .iter()
            .any(|s| s.active && s.stream_off <= at && at < s.stream_off + s.len)
            || self.queue[self.qhead..]
                .iter()
                .any(|q| q.stream_off <= at && at < q.stream_off + q.len)
    }
}
pub unsafe extern "C" fn sift_tier_pf_open(
    via: *const CTierVia,
    r: *mut SiftTierRemote,
) -> *mut RustTierPrefetch {
    unsafe {
        if via.is_null() || r.is_null() {
            return ptr::null_mut();
        }
        let v = *via;
        if v.be.is_null() {
            return ptr::null_mut();
        }
        let ops = &*(*v.be).ops.cast::<CTierBackendOpsPartial>();
        if ops.async_submit.is_none() {
            return ptr::null_mut();
        }
        let (existing_pf, idx_levels, ranges) = {
            let base = r.cast::<u8>();
            (
                base.add(OFF_REMOTE_PF).cast::<*mut c_void>().read(),
                base.add(OFF_REMOTE_INDEX_LEVELS).cast::<u16>().read(),
                base.add(OFF_REMOTE_RANGES).cast::<*const c_void>().read(),
            )
        };
        if !existing_pf.is_null() || idx_levels > 0 || ranges.is_null() {
            return ptr::null_mut();
        }
        let pf = Box::into_raw(Box::new(RustTierPrefetch {
            via: v,
            remote: r.cast(),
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
        r.byte_add(OFF_REMOTE_PF)
            .cast::<*mut RustTierPrefetch>()
            .write(pf);
        pf
    }
}
pub unsafe extern "C" fn sift_tier_pf_close(pf: *mut RustTierPrefetch) {
    unsafe {
        if pf.is_null() {
            return;
        }
        let mut state = Box::from_raw(pf);
        if !state.remote.is_null() {
            let slot = state
                .remote
                .byte_add(OFF_REMOTE_PF)
                .cast::<*mut RustTierPrefetch>();
            if slot.read() == pf {
                slot.write(ptr::null_mut());
            }
        }
        let cancel_fn = state.ops().async_cancel;
        for s in &mut state.slots {
            if s.active && !s.req.is_null() {
                if let Some(cancel) = cancel_fn {
                    cancel(state.via.be, s.req);
                }
                s.active = false;
                s.req = ptr::null_mut();
            }
        }
    }
}
pub unsafe extern "C" fn sift_tier_pf_enqueue(
    pf: *mut RustTierPrefetch,
    raw: *const CTierRawRange,
    nraw: c_int,
) {
    unsafe {
        if pf.is_null() || nraw <= 0 || raw.is_null() {
            return;
        }
        let owner = pf.cast();
        let state = &mut *pf;
        state.poll(owner, 0);
        let stream_len = remote_stream_len(state.remote);
        let nranges = remote_nranges(state.remote);
        let ranges_ptr = remote_ranges(state.remote);
        let (ranges, raw_s) = (
            slice::from_raw_parts(ranges_ptr, nranges as usize),
            slice::from_raw_parts(raw, nraw as usize),
        );
        let mut desired: Vec<RawRange> = Vec::new();
        for item in raw_s {
            if item.len == 0 || item.off.saturating_add(item.len) > stream_len {
                continue;
            }
            let mut first = 0u32;
            let nr = sift_tier_ranges_cover(
                opt_slice(ranges_ptr.cast(), nranges as usize),
                nranges,
                item.off,
                item.len,
                &mut first,
            );
            for g in &ranges[(first as usize)..((first + nr) as usize)] {
                if !state.range_covered(g.off, u64::from(g.len)) {
                    desired.push(RawRange {
                        off: g.off,
                        len: u64::from(g.len),
                    });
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
            let mut first = 0u32;
            let nr = sift_tier_ranges_cover(
                opt_slice(ranges_ptr.cast(), nranges as usize),
                nranges,
                pl.off,
                pl.len,
                &mut first,
            );
            if nr == 0 {
                continue;
            }
            state.queue.push(PfQueued {
                stream_off: pl.off,
                len: pl.len,
                first_range: first,
                last_range: first + nr - 1,
            });
        }
        state.dispatch(owner);
    }
}
pub unsafe extern "C" fn sift_tier_pf_advance(pf: *mut RustTierPrefetch, cursor_off: u64) {
    if pf.is_null() {
        return;
    }
    let owner = pf.cast();
    let state = unsafe { &mut *pf };
    if cursor_off > state.cursor_off {
        state.cursor_off = cursor_off;
        state.evict_behind(cursor_off);
    }
    state.poll(owner, 0);
}
pub(crate) unsafe fn sift_rs_tier_pf_read(
    pf: *mut RustTierPrefetch,
    off: u64,
    len: u64,
    dst: *mut u8,
    handled: *mut bool,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        handled.write(false);
        rc_out.write(SIFT_TIER_OK);
        if pf.is_null() || len == 0 {
            return Ok(());
        }
        let owner = pf.cast();
        let state = &mut *pf;
        state.poll(owner, 0);
        let (mut at, end) = (off, off + len);
        while at < end {
            if let Some(b) = state
                .ready
                .iter()
                .find(|b| b.stream_off <= at && at < b.stream_off + (b.data.len() as u64))
            {
                let take = (end - at).min(b.stream_off + (b.data.len() as u64) - at);
                let src_off = (at - b.stream_off) as usize;
                let dst_off = (at - off) as usize;
                ptr::copy_nonoverlapping(
                    b.data.as_ptr().add(src_off),
                    dst.cast::<u8>().add(dst_off),
                    take as usize,
                );
                at += take;
                continue;
            }
            if state.has_err && state.err_off < end && state.err_off + state.err_len > at {
                handled.write(true);
                if !tier_err.is_null() {
                    tier_err.write(state.err_detail);
                }
                rc_out.write(state.err_status);
                return Ok(());
            }
            if !state.pending_covers(at) {
                return Ok(());
            }
            sift_pg_base::pg::check_interrupts()?;
            state.dispatch(owner);
            state.poll(owner, 50);
        }
        handled.write(true);
        Ok(())
    }
}
pub(crate) struct SiftRsTierPfTableStepArgs {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) pin: *mut c_void,
    pub(crate) g: u32,
    pub(crate) owner_cx: *mut sift_abi::HostMemCtx,
    pub(crate) pf_slot: *mut *mut RustTierPrefetch,
    pub(crate) next_g: *mut u32,
    pub(crate) cb_armed: *mut bool,
    pub(crate) wanted: Option<unsafe extern "C" fn(*mut c_void, u32) -> bool>,
    pub(crate) wanted_arg: *mut c_void,
}
pub(crate) unsafe fn sift_rs_tier_pf_table_step(
    SiftRsTierPfTableStepArgs {
        rel,
        pin,
        g,
        owner_cx,
        pf_slot,
        next_g,
        cb_armed,
        wanted,
        wanted_arg,
    }: SiftRsTierPfTableStepArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if pin.is_null() {
            return Ok(());
        }
        let (part, gdir) = {
            let p = pin.cast::<u8>();
            (
                p.add(OFF_PIN_PART)
                    .cast::<*const sift_pg_col::host::types::CSiftPart>()
                    .read(),
                p.add(OFF_PIN_GDIR).cast::<*const CGranuleDesc>().read(),
            )
        };
        if part.is_null() || gdir.is_null() {
            return Ok(());
        }
        let remote = part.byte_add(OFF_PART_REMOTE).cast::<*mut c_void>().read();
        if remote.is_null() {
            return Ok(());
        }
        let gs = sift_f2d_part_section(part, SEC_GRANULES);
        if gs.is_null() {
            return Ok(());
        }
        let ng = part.byte_add(OFF_PART_HDR_NGRANULES).cast::<u32>().read();
        if g >= ng {
            return Ok(());
        }
        if !*cb_armed {
            host_result!(sift_r3_tier_pf_register_cb(owner_cx, pf_slot.cast()))?;
            *cb_armed = true;
        }
        if (*pf_slot).is_null() {
            let opened = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_tier_host_pf_open_try(rel, remote, output, eb)
            })?;
            *pf_slot = opened.cast::<RustTierPrefetch>();
        }
        let pf = *pf_slot;
        if pf.is_null() {
            return Ok(());
        }
        let gs_off = (*gs).off;
        if g >= *next_g {
            let hi = ng.min(g.saturating_add(SIFT_TIER_PF_WINDOW_GRANULES as u32));
            let mut raw = [CTierRawRange { off: 0, len: 0 }; SIFT_TIER_PF_WINDOW_GRANULES];
            let mut nraw = 0usize;
            for k in g..hi {
                let dk = *gdir.add(k as usize);
                if dk.data_len > 0 && (k == g || wanted.is_none_or(|f| f(wanted_arg, k))) {
                    raw[nraw] = CTierRawRange {
                        off: gs_off + dk.data_off,
                        len: u64::from(dk.data_len),
                    };
                    nraw += 1;
                }
            }
            *next_g = hi;
            if nraw > 0 {
                sift_tier_pf_enqueue(pf, raw.as_ptr(), nraw as i32);
            }
        }
        let dg = *gdir.add(g as usize);
        sift_tier_pf_advance(pf, gs_off + dg.data_off);
        Ok(())
    }
}
