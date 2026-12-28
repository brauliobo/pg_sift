use crate::abi::vec::{PG_MAX_ALLOC_SIZE, host_alloc_huge, host_realloc_huge};
use crate::c::sift_host_free;
use crate::pg::externs::work_mem;
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::{ptr, slice};
use sift_abi::HostMemCtx;
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_pg_core::sys::root::tidbridge_probe::{
    sift_tidbridge_granule_may_match, sift_tidbridge_probe_vec,
};
use sift_vec::VEC_WORDS;
pub type SiftBridgeDeadFn = unsafe extern "C" fn(arg: *mut c_void, tid: u64) -> bool;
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
/// C-ABI mirror of `F2Scan` (`src/col/f2/scan/int.h`, size 5544).
#[repr(C)]
struct CF2Scan {
    _pad0: [u8; 128],
    cx: *mut HostMemCtx,
    _pad1: [u8; 2208],
    stream: *mut CSiftF2Stream,
    _pad2: [u8; 3192],
}
/// C-ABI mirror of `struct SiftF2Pull` (`src/col/f2/ffi.h`, size 6048).
#[repr(C)]
struct CSiftF2Pull {
    _pad0: [u8; 5880],
    vec: *mut CSiftVec,
    valid: *mut *mut u64,
    nan: *mut *mut u64,
    _pad1: [u8; 144],
}
/* -------------------------------------------------------------------------
 * 1. col/f2/scan/bridge_core.h
 * ------------------------------------------------------------------------- */
pub unsafe fn sift_f2_bridge_part_excluded(
    br: *const c_void,
    part_tid_min: u64,
    part_tid_max: u64,
    remapped: bool,
) -> bool {
    let bridge = unsafe { &*br.cast::<CSiftTidBridge>() };
    !remapped
        && part_tid_max != 0
        && (part_tid_max < bridge.min_tid || part_tid_min > bridge.max_tid)
}
pub fn sift_f2_tid_range_excludes(
    lo: u64,
    hi: u64,
    remapped: bool,
    tid_min: u64,
    tid_max: u64,
) -> bool {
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
    !br.is_null()
        && !remapped
        && !unsafe { sift_tidbridge_granule_may_match(br.cast(), tid_min, tid_max, blk_bloom) }
}
#[derive(Debug)]
pub struct SiftF2BridgeProbeRowsArgs {
    pub br: *const c_void,
    pub tids: *const u64,
    pub n: c_int,
    pub dead: *const u64,
    pub pend_dead: Option<SiftBridgeDeadFn>,
    pub pend_arg: *mut c_void,
    pub active: *mut u64,
    pub scores: *mut f32,
}
pub unsafe fn sift_f2_bridge_probe_rows(
    SiftF2BridgeProbeRowsArgs {
        br,
        tids,
        n,
        dead,
        pend_dead,
        pend_arg,
        active,
        scores,
    }: SiftF2BridgeProbeRowsArgs,
) -> c_int {
    unsafe {
        let nw = (n.max(0) as usize).div_ceil(64);
        let mut out = vec![0u64; nw.max(1)];
        for w in 0..nw {
            if !dead.is_null() {
                *active.add(w) &= !*dead.add(w);
            }
            if let Some(pfn) = pend_dead {
                let mut bits = *active.add(w);
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let r = w * 64 + bit;
                    if pfn(pend_arg, *tids.add(r)) {
                        *active.add(w) &= !(1u64 << bit);
                    }
                }
            }
        }
        let kept = sift_tidbridge_probe_vec(br.cast(), tids, active, n, out.as_mut_ptr(), scores);
        if nw > 0 {
            ptr::copy_nonoverlapping(out.as_ptr(), active, nw);
        }
        kept
    }
}
pub unsafe fn sift_f2_bridge_slab_rows(
    br: *const c_void,
    tids: *const u64,
    n: c_int,
    mask: *mut u64,
    scores: *mut f32,
) -> c_int {
    unsafe { sift_tidbridge_probe_vec(br.cast(), tids, ptr::null(), n, mask, scores) }
}
/* -------------------------------------------------------------------------
 * 2. col/f2/scan/stream.h
 * ------------------------------------------------------------------------- */
pub unsafe fn sift_f2_stream_put(s_raw: *mut c_void, key: u64) -> bool {
    unsafe {
        let scan = &mut *s_raw.cast::<CF2Scan>();
        let cx = scan.cx;
        if scan.stream.is_null() {
            let Ok(p) = host_alloc_huge(cx, size_of::<CSiftF2Stream>(), 8, true, ptr::null_mut())
            else {
                return false;
            };
            scan.stream = p.cast::<CSiftF2Stream>();
        }
        let st = &mut *scan.stream;
        if st.n == st.cap {
            let cap = if st.cap == 0 { 1024 } else { st.cap * 2 };
            let wm = work_mem as u64;
            let limit = (wm * 1024 / 4).min(PG_MAX_ALLOC_SIZE as u64);
            let bytes = cap.saturating_mul(size_of::<u64>() as u64);
            if bytes > limit {
                return false;
            }
            let new_k = if st.key.is_null() {
                host_alloc_huge(cx, bytes as usize, 8, false, ptr::null_mut())
            } else {
                host_realloc_huge(st.key.cast(), bytes as usize, ptr::null_mut())
            };
            let Ok(ptr_k) = new_k else {
                return false;
            };
            st.key = ptr_k.cast::<u64>();
            st.cap = cap;
        }
        *st.key.add(st.n as usize) = key;
        st.n += 1;
        true
    }
}
pub unsafe extern "C" fn sift_f2_stream_drain(s_raw: *mut c_void, put: SiftStreamPutFn) {
    unsafe {
        let st_p = {
            let scan = &mut *s_raw.cast::<CF2Scan>();
            let p = scan.stream;
            scan.stream = ptr::null_mut();
            p
        };
        if st_p.is_null() {
            return;
        }
        let keys = {
            let st = &*st_p;
            let v = if st.n == 0 || st.key.is_null() {
                Vec::new()
            } else {
                slice::from_raw_parts(st.key, st.n as usize).to_vec()
            };
            if !st.key.is_null() {
                sift_host_free(st.key);
            }
            sift_host_free(st_p);
            v
        };
        for k in keys {
            put(s_raw, k);
        }
    }
}
pub unsafe extern "C" fn sift_f2_stream_finish(s_raw: *mut c_void) {
    unsafe {
        let st_p = (*s_raw.cast::<CF2Scan>()).stream;
        if st_p.is_null() {
            return;
        }
        {
            let st = &mut *st_p;
            if st.n > 1 && !st.key.is_null() {
                slice::from_raw_parts_mut(st.key, st.n as usize).sort_unstable();
            }
        }
    }
}
pub unsafe fn sift_f2_stream_next(s_raw: *mut c_void, dir: c_int, key_out: &mut u64) -> bool {
    unsafe {
        if dir == 0 {
            return false;
        }
        let st = &mut *(*s_raw.cast::<CF2Scan>()).stream;
        let fwd = dir > 0;
        if !st.started {
            st.pos = if fwd { 0 } else { (st.n as i64) - 1 };
            st.started = true;
        }
        if st.pos < 0 || (st.pos as u64) >= st.n {
            return false;
        }
        let idx = st.pos as usize;
        st.pos += if fwd { 1 } else { -1 };
        *key_out = *st.key.add(idx);
        true
    }
}
pub unsafe fn sift_f2_stream_rewind(s_raw: *mut c_void) {
    unsafe {
        let st_p = (*s_raw.cast::<CF2Scan>()).stream;
        if !st_p.is_null() {
            (*st_p).pos = 0;
            (*st_p).started = false;
        }
    }
}
/* -------------------------------------------------------------------------
 * 3. col/f2/sink/ext_int.h NaN bitmap helpers (`ext_nan.c`)
 * ------------------------------------------------------------------------- */
pub unsafe fn sift_f2_pull_nan_reset(p_raw: *mut c_void, i: c_int) {
    let idx = i as usize;
    unsafe {
        let p = &*p_raw.cast::<CSiftF2Pull>();
        (*p.vec.add(idx)).nan = ptr::null();
        let nan_p = *p.nan.add(idx);
        if !nan_p.is_null() {
            ptr::write_bytes(nan_p, 0, VEC_WORDS);
        }
    }
}
pub unsafe fn sift_f2_pull_put_nan(p_raw: *mut c_void, i: c_int, j: u32, isnull: bool, tag: u8) {
    let idx = i as usize;
    let word = (j >> 6) as usize;
    let bit = 1u64 << (j & 63);
    unsafe {
        let p = &*p_raw.cast::<CSiftF2Pull>();
        let nan_p = *p.nan.add(idx);
        if nan_p.is_null() {
            return;
        }
        if isnull && tag == SIFT_COLTAG_UNSURE {
            *nan_p.add(word) |= bit;
            (*p.vec.add(idx)).nan = nan_p;
        } else {
            *nan_p.add(word) &= !bit;
        }
    }
}
const _: () = {
    assert!(size_of::<CSiftTidBridge>() == 240);
    assert!(offset_of!(CSiftTidBridge, min_tid) == 120);
    assert!(offset_of!(CSiftTidBridge, max_tid) == 128);
    assert!(size_of::<CF2Scan>() == 5544);
    assert!(offset_of!(CF2Scan, cx) == 128);
    assert!(offset_of!(CF2Scan, stream) == 2344);
    assert!(size_of::<CSiftF2Pull>() == 6048);
    assert!(offset_of!(CSiftF2Pull, vec) == 5880);
    assert!(offset_of!(CSiftF2Pull, nan) == 5896);
};
