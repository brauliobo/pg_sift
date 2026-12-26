//! Live C-ABI exports for `src/agg/dictseen.h`, replacing `src/agg/dictseen.c`.
//!
//! Backed by `sift_ht::distinct::DictSeen` with a pull-based emit queue so
//! `SiftDictSeenEmit` callbacks run strictly in C (`src/host_pg/agg_exec_shells.c`)
//! with zero `siglongjmp` unwinding across Rust frames.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_ht::distinct::{DICTSEEN_MAX_BYTES, DICTSEEN_MAX_CODES, DictSeen, DictSrc};

use crate::agg::exec::abi::vec::PG_MAX_ALLOC_SIZE;

const DICTSEEN_MIN_CAP_PG: usize = 256 * 1024;
const DICTSEEN_MAX_CAP_PG: usize = PG_MAX_ALLOC_SIZE / 4;

/// C-ABI mirror of `SiftDictSrc` (`src/agg/dictseen.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDictSrc {
    pub gen_id: u64,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
}

/// Opaque Rust handle owned by `SiftDictSeen` in `src/host_pg/agg_exec_shells.c`.
#[derive(Debug)]
pub struct SiftRsDictSeen {
    inner: DictSeen,
    pending_data: Vec<u8>,
    pending_lens: Vec<u32>,
    cursor_idx: usize,
    cursor_off: usize,
}

impl SiftRsDictSeen {
    fn reset_pending(&mut self) {
        self.pending_data.clear();
        self.pending_lens.clear();
        self.cursor_idx = 0;
        self.cursor_off = 0;
    }

    fn push_emit(&mut self, bytes: &[u8]) {
        self.pending_data.extend_from_slice(bytes);
        self.pending_lens.push(bytes.len() as u32);
    }
}

unsafe fn to_dict_src<'a>(src: *const CSiftDictSrc) -> Option<DictSrc<'a>> {
    // SAFETY: caller passes a valid `CSiftDictSrc` pointer (or null).
    let s = unsafe { src.as_ref() }?;
    let n = s.n as usize;
    if s.off.is_null() {
        return None;
    }
    // SAFETY: `s.off` has `n + 1` readable `u32` offsets.
    let offsets = unsafe { slice::from_raw_parts(s.off, n + 1) };
    let total = offsets[n] as usize;
    let bytes = if total == 0 || s.bytes.is_null() {
        &[]
    } else {
        // SAFETY: `s.bytes` has at least `total` readable bytes.
        unsafe { slice::from_raw_parts(s.bytes.cast::<u8>(), total) }
    };
    Some(DictSrc {
        gen_id: s.gen_id,
        offsets,
        bytes,
    })
}

/// Creates a new Rust `DictSeen` handle.
pub extern "C" fn sift_rs_dictseen_create(cap_bytes: u64) -> *mut SiftRsDictSeen {
    let clamped = (cap_bytes as usize).clamp(DICTSEEN_MIN_CAP_PG, DICTSEEN_MAX_CAP_PG);
    let state = Box::new(SiftRsDictSeen {
        inner: DictSeen::with_exact_cap(clamped),
        pending_data: Vec::new(),
        pending_lens: Vec::new(),
        cursor_idx: 0,
        cursor_off: 0,
    });
    Box::into_raw(state)
}

/// Drops a Rust `DictSeen` handle.
///
/// # Safety
/// `p` must be null or a live pointer returned by `sift_rs_dictseen_create`.
pub unsafe extern "C" fn sift_rs_dictseen_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw` in `sift_rs_dictseen_create`.
        unsafe { drop(Box::from_raw(p.cast::<SiftRsDictSeen>())) };
    }
}

/// Checks whether a part dictionary fits within `DictSeen` limits (`sift_dictseen_fits`).
///
/// # Safety
/// `src` must point to a valid `CSiftDictSrc`.
pub unsafe extern "C" fn sift_dictseen_fits(src: *const CSiftDictSrc) -> bool {
    // SAFETY: `src` is a valid `CSiftDictSrc`.
    let Some(s) = (unsafe { src.as_ref() }) else {
        return false;
    };
    if s.off.is_null() {
        return false;
    }
    let n = s.n as usize;
    // SAFETY: `s.off` has `n + 1` readable offsets.
    let total = unsafe { *s.off.add(n) } as usize;
    n <= DICTSEEN_MAX_CODES && total <= DICTSEEN_MAX_BYTES
}

/// Processes a batch of dictionary codes, queueing any spilled strings for pull-drain in C.
///
/// # Safety
/// All non-null pointers must be valid for the duration of the call.
pub unsafe extern "C" fn sift_rs_dictseen_batch(
    d: *mut SiftRsDictSeen,
    src: *const CSiftDictSrc,
    code: *const u32,
    take: *const u64,
    valid: *const u64,
    n_raw: u16,
) -> bool {
    // SAFETY: `d` is a live `SiftRsDictSeen` handle.
    let Some(st) = (unsafe { d.as_mut() }) else {
        return false;
    };
    // SAFETY: `src` is a valid `CSiftDictSrc`.
    let Some(dsrc) = (unsafe { to_dict_src(src) }) else {
        return false;
    };
    if !dsrc.fits() {
        return false;
    }
    st.reset_pending();
    let n_rows = n_raw as usize;
    let n_words = n_rows.div_ceil(64);
    // SAFETY: caller guarantees `code` holds `n_rows` readable elements when non-null.
    let codes = unsafe { crate::guard::opt_slice(code, n_rows) };
    // SAFETY: caller guarantees `take` holds `n_words` readable elements when non-null.
    let take_s = unsafe { crate::guard::opt_slice(take, n_words) };
    let valid_s = if n_words == 0 || valid.is_null() {
        None
    } else {
        // SAFETY: `valid` has at least `n_words` readable `u64` words.
        Some(unsafe { slice::from_raw_parts(valid, n_words) })
    };
    let mut tmp_data = core::mem::take(&mut st.pending_data);
    let mut tmp_lens = core::mem::take(&mut st.pending_lens);
    let ok = st
        .inner
        .add_batch(&dsrc, codes, take_s, valid_s, n_rows, |bytes| {
            tmp_data.extend_from_slice(bytes);
            tmp_lens.push(bytes.len() as u32);
        });
    st.pending_data = tmp_data;
    st.pending_lens = tmp_lens;
    ok
}

/// Folds a whole part dictionary, queueing any spilled strings for pull-drain in C.
///
/// # Safety
/// `d` and `src` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dictseen_part(d: *mut SiftRsDictSeen, src: *const CSiftDictSrc) {
    // SAFETY: `d` is a live `SiftRsDictSeen` handle.
    let Some(st) = (unsafe { d.as_mut() }) else {
        return;
    };
    // SAFETY: `src` is a valid `CSiftDictSrc`.
    let Some(dsrc) = (unsafe { to_dict_src(src) }) else {
        return;
    };
    st.reset_pending();
    let mut tmp_data = core::mem::take(&mut st.pending_data);
    let mut tmp_lens = core::mem::take(&mut st.pending_lens);
    st.inner.add_whole_part(&dsrc, |bytes| {
        tmp_data.extend_from_slice(bytes);
        tmp_lens.push(bytes.len() as u32);
    });
    st.pending_data = tmp_data;
    st.pending_lens = tmp_lens;
}

/// Folds the active part and returns whether the count is exact (never emitted).
///
/// # Safety
/// `d` and `count` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dictseen_exact(d: *mut SiftRsDictSeen, count: *mut u64) -> bool {
    // SAFETY: `d` is a live `SiftRsDictSeen` handle.
    let Some(st) = (unsafe { d.as_mut() }) else {
        return false;
    };
    st.reset_pending();
    let mut tmp_data = core::mem::take(&mut st.pending_data);
    let mut tmp_lens = core::mem::take(&mut st.pending_lens);
    let exact = st.inner.exact(|bytes| {
        tmp_data.extend_from_slice(bytes);
        tmp_lens.push(bytes.len() as u32);
    });
    st.pending_data = tmp_data;
    st.pending_lens = tmp_lens;
    let cnt = exact.unwrap_or_else(|| st.inner.count());
    if !count.is_null() {
        // SAFETY: `count` is a valid writable `u64`.
        unsafe { *count = cnt };
    }
    exact.is_some()
}

/// Folds the active part and queues every resident string for pull-drain in C.
///
/// # Safety
/// `d` must be a valid `SiftRsDictSeen` pointer.
pub unsafe extern "C" fn sift_rs_dictseen_drain(d: *mut SiftRsDictSeen) {
    // SAFETY: `d` is a live `SiftRsDictSeen` handle.
    let Some(st) = (unsafe { d.as_mut() }) else {
        return;
    };
    st.reset_pending();
    let mut tmp_data = core::mem::take(&mut st.pending_data);
    let mut tmp_lens = core::mem::take(&mut st.pending_lens);
    st.inner.drain(|bytes| {
        tmp_data.extend_from_slice(bytes);
        tmp_lens.push(bytes.len() as u32);
    });
    st.pending_data = tmp_data;
    st.pending_lens = tmp_lens;
}

/// Pulls the next queued string to emit in C; returns `false` when the queue is drained.
///
/// # Safety
/// `d`, `bytes_out`, and `len_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dictseen_next_emit(
    d: *mut SiftRsDictSeen,
    bytes_out: *mut *const u8,
    len_out: *mut u32,
) -> bool {
    // SAFETY: `d` is a live `SiftRsDictSeen` handle.
    let Some(st) = (unsafe { d.as_mut() }) else {
        return false;
    };
    if st.cursor_idx >= st.pending_lens.len() {
        st.reset_pending();
        return false;
    }
    let len = st.pending_lens[st.cursor_idx];
    let off = st.cursor_off;
    st.cursor_idx += 1;
    st.cursor_off = off + len as usize;
    let ptr_val = if len == 0 {
        ptr::null()
    } else {
        // SAFETY: `off..off+len` is within `st.pending_data`.
        unsafe { st.pending_data.as_ptr().add(off) }
    };
    if !bytes_out.is_null() {
        // SAFETY: `bytes_out` is valid and writable.
        unsafe { *bytes_out = ptr_val };
    }
    if !len_out.is_null() {
        // SAFETY: `len_out` is valid and writable.
        unsafe { *len_out = len };
    }
    true
}

/// Returns resident distinct string count.
///
/// # Safety
/// `d` must be null or a live `SiftRsDictSeen`.
pub unsafe extern "C" fn sift_rs_dictseen_count(d: *const SiftRsDictSeen) -> u64 {
    // SAFETY: `d` is null or a valid `SiftRsDictSeen`.
    unsafe { d.as_ref() }.map_or(0, |st| st.inner.count())
}

/// Returns resident memory bytes of `DictSeen`.
///
/// # Safety
/// `d` must be null or a live `SiftRsDictSeen`.
pub unsafe extern "C" fn sift_rs_dictseen_bytes(d: *const SiftRsDictSeen) -> u64 {
    // SAFETY: `d` is null or a valid `SiftRsDictSeen`.
    unsafe { d.as_ref() }.map_or(0, |st| st.inner.memory_bytes() as u64)
}

#[allow(dead_code)]
fn _keep_push_emit(st: &mut SiftRsDictSeen, b: &[u8]) {
    st.push_emit(b);
}
