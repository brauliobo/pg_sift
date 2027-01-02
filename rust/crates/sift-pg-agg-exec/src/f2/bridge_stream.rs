use crate::abi::vec::{PG_MAX_ALLOC_SIZE, allocate, resize};
use crate::c::sift_host_free;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::pg::externs::work_mem;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::handles::F2Scan;
use sift_pg_core::sys::root::tidbridge_probe::{sift_tidbridge_granule_may_match, sift_tidbridge_probe_vec};
pub type SiftStreamPutFn = unsafe extern "C" fn(s: *mut c_void, key: u64);
#[repr(C)]
struct CSiftF2Stream {
    key: *mut u64,
    n: u64,
    cap: u64,
    pos: i64,
    started: bool,
}
/// C-ABI mirror of `SiftTidBridge` (`src/core/span.h`, size 240).
use sift_pg_base::abi::shared_types::CSiftTidBridge;
/// C-ABI mirror of `F2Scan` (`src/col/f2/scan/int.h`, size 5448).
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CF2Scan {
    _pad0: [u8; 128],
    cx: *mut HostMemCtx,
    _pad1: [u8; 2208],
    stream: *mut CSiftF2Stream,
    _pad2: [u8; 3096],
}
/* -------------------------------------------------------------------------
 * 1. col/f2/scan/bridge_core.h
 * ------------------------------------------------------------------------- */
pub fn sift_f2_bridge_part_excluded(
    bridge: &CSiftTidBridge,
    part_tid_min: u64,
    part_tid_max: u64,
    remapped: bool,
) -> bool {
    !remapped && part_tid_max != 0 && (part_tid_max < bridge.min_tid || part_tid_min > bridge.max_tid)
}
pub fn sift_f2_tid_range_excludes(lo: u64, hi: u64, remapped: bool, tid_min: u64, tid_max: u64) -> bool {
    if remapped || tid_max == 0 {
        return false;
    }
    lo >= hi || (tid_max >> 16) < (lo >> 16) || (tid_min >> 16) > ((hi - 1) >> 16)
}
pub unsafe fn sift_f2_bridge_granule_excluded(
    br: *const c_void,
    remapped: bool,
    tid_min: u64,
    tid_max: u64,
    blk_bloom: u64,
) -> bool {
    !br.is_null() && !remapped && !unsafe { sift_tidbridge_granule_may_match(br.cast(), tid_min, tid_max, blk_bloom) }
}
pub unsafe fn sift_f2_bridge_probe_rows(
    br: *const c_void,
    tids: *const u64,
    n: c_int,
    dead: *const u64,
    pend_dead: Option<impl Fn(u64) -> bool>,
    active: *mut u64,
    scores: *mut f32,
) -> c_int {
    let (n_rows, nw) = (n.max(0) as usize, (n.max(0) as usize).div_ceil(64));
    let (mut stack_out, mut heap_out) = ([0u64; 32], Vec::new());
    let out = if nw <= 32 {
        &mut stack_out[..nw.max(1)]
    } else {
        heap_out.resize(nw, 0);
        &mut heap_out
    };
    unsafe {
        let (active_s, dead_s, tids_s) = (opt_slice_mut(active, nw), opt_slice(dead, nw), opt_slice(tids, n_rows));
        for (w, act_w) in active_s.iter_mut().enumerate() {
            if let Some(&dw) = dead_s.get(w) {
                *act_w &= !dw;
            }
            if let Some(pfn) = &pend_dead {
                let mut bits = *act_w;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if pfn(tids_s[w * 64 + bit]) {
                        *act_w &= !(1u64 << bit);
                    }
                }
            }
        }
        let kept = sift_tidbridge_probe_vec(br.cast(), tids, active, n, out.as_mut_ptr(), scores);
        active_s.copy_from_slice(&out[..nw]);
        kept
    }
}
/* -------------------------------------------------------------------------
 * 2. col/f2/scan/stream.h
 * ------------------------------------------------------------------------- */
pub unsafe fn sift_f2_stream_put(s_raw: *mut CF2Scan, key: u64) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let scan = &mut *s_raw.cast::<CF2Scan>();
        let cx = scan.cx;
        if scan.stream.is_null() {
            let p = allocate(cx, size_of::<CSiftF2Stream>(), 8, true)?;
            scan.stream = p.cast::<CSiftF2Stream>();
        }
        let st = &mut *scan.stream;
        if st.n == st.cap {
            let cap = if st.cap == 0 { 1024 } else { st.cap * 2 };
            let wm = work_mem as u64;
            let limit = (wm * 1024 / 4).min(PG_MAX_ALLOC_SIZE as u64);
            let bytes = cap.saturating_mul(size_of::<u64>() as u64);
            if bytes > limit {
                return Ok(false);
            }
            let new_k = if st.key.is_null() {
                allocate(cx, bytes as usize, 8, false)
            } else {
                resize(st.key.cast(), bytes as usize)
            };
            let ptr_k = new_k?;
            st.key = ptr_k.cast::<u64>();
            st.cap = cap;
        }
        opt_slice_mut(st.key, st.cap as usize)[st.n as usize] = key;
        st.n += 1;
        Ok(true)
    }
}
pub extern "C" fn sift_f2_stream_drain(s_raw: Option<&mut F2Scan>, put: SiftStreamPutFn) {
    let Some(s_raw) = s_raw else { return };
    let s_raw = ptr::from_mut(s_raw);
    unsafe {
        let st_p = core::mem::replace(&mut (*s_raw.cast::<CF2Scan>()).stream, ptr::null_mut());
        let Some(st) = st_p.as_ref() else { return };
        let keys = if st.n == 0 || st.key.is_null() {
            Vec::new()
        } else {
            crate::guard::opt_slice(st.key, st.n as usize).to_vec()
        };
        if !st.key.is_null() {
            sift_host_free(st.key);
        }
        sift_host_free(st_p);
        for k in keys {
            put(s_raw.cast(), k);
        }
    }
}
pub extern "C" fn sift_f2_stream_finish(s_raw: Option<&mut F2Scan>) {
    let Some(s_raw) = s_raw else { return };
    unsafe {
        let st_p = (*ptr::from_mut(s_raw).cast::<CF2Scan>()).stream;
        if let Some(st) = st_p.as_mut()
            && st.n > 1
            && !st.key.is_null()
        {
            crate::guard::opt_slice_mut(st.key, st.n as usize).sort_unstable();
        }
    }
}
pub fn sift_f2_stream_next(scan: &sift_abi::HostF2Scan, dir: c_int) -> Option<u64> {
    if dir == 0 {
        return None;
    }
    unsafe {
        let st = &mut *(*scan.as_ptr().cast::<CF2Scan>()).stream;
        let fwd = dir > 0;
        if !st.started {
            st.pos = if fwd { 0 } else { (st.n as i64) - 1 };
            st.started = true;
        }
        if st.pos < 0 || (st.pos as u64) >= st.n {
            return None;
        }
        let idx = st.pos as usize;
        st.pos += if fwd { 1 } else { -1 };
        opt_slice(st.key, st.n as usize).get(idx).copied()
    }
}
pub unsafe fn sift_f2_stream_rewind(s_raw: *mut CF2Scan) {
    unsafe {
        let st_p = (*s_raw.cast::<CF2Scan>()).stream;
        if !st_p.is_null() {
            let st_p = &mut *st_p;
            st_p.pos = 0;
            st_p.started = false;
        }
    }
}
const _: () = {
    assert!(size_of::<CSiftTidBridge>() == 240);
    assert!(offset_of!(CSiftTidBridge, min_tid) == 120);
    assert!(offset_of!(CSiftTidBridge, max_tid) == 128);
    assert!(size_of::<CF2Scan>() == 5448);
    assert!(offset_of!(CF2Scan, cx) == 128);
    assert!(offset_of!(CF2Scan, stream) == 2344);
};
