//! Live Rust engine for hybrid bitmask processing, visibility batch grouping,
//! atomic DSM stats, and string/qual classification (`r3_apc_ffi::hybrid_core`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_host::SiftError;
use sift_planner::r3_hybrid::{
    HybridStringVerdict, SIFT_OFFMASK_WORDS, hybrid_array_output_type, hybrid_ascii_lower,
    hybrid_classify_string_lit, hybrid_has_non_ascii, hybrid_has_upper_or_high,
    hybrid_match_page_next, hybrid_point_type, hybrid_table_output_type, hybrid_type_usable,
};

pub use crate::f1_tbl_dml_ffi::f2_lock_vm_vac::CItemPointerData;
use crate::r3_apv_ffi::s1_host::s1_exec_6;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPageMatch {
    pub blk: u32,
    pub offmask: [u64; SIFT_OFFMASK_WORDS],
    pub sure: [u64; SIFT_OFFMASK_WORDS],
    pub attr_sure: [u64; SIFT_OFFMASK_WORDS],
    pub recheck: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMatchKeys {
    pub it: *mut c_void,
    pub pm: CSiftPageMatch,
    pub word: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHybridRow {
    pub key: u64,
    pub score: f32,
    pub value_at: usize,
    pub need_heap: bool,
}

#[repr(C)]
#[derive(Debug)]
pub struct CHybridParHdr {
    pub magic: u32,
    pub n_units: u32,
    pub blk_step: u32,
    pub nblocks: u32,
    pub agg_off: usize,
    pub dir_dp: u64,
    pub chunks: AtomicU64,
    pub bridge_tids: AtomicU64,
    pub grans_seen: AtomicU64,
    pub grans_skipped: AtomicU64,
    pub rows_agg: AtomicU64,
    pub heap_vet_rows: AtomicU64,
    pub workers_ran: AtomicU64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHybridParTotals {
    pub chunks: u64,
    pub bridge_tids: u64,
    pub grans_seen: u64,
    pub grans_skipped: u64,
    pub rows_agg: u64,
    pub heap_vet_rows: u64,
    pub workers_ran: u64,
}

/// Direct C export for `sift_hybrid_point_type`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_hybrid_point_type(typid: u32) -> bool {
    hybrid_point_type(typid)
}

#[inline]
pub(crate) const fn sift_hybrid_tid_of_core(key: u64) -> CItemPointerData {
    let blk = (key >> 16) as u32;
    let off = (key & 0xFFFF) as u16;
    CItemPointerData {
        bi_hi: (blk >> 16) as u16,
        bi_lo: (blk & 0xFFFF) as u16,
        ip_posid: off,
    }
}

/// Direct C export for `sift_hybrid_tid_of`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_hybrid_tid_of(key: u64) -> CItemPointerData {
    sift_hybrid_tid_of_core(key)
}

/// Direct C export for `sift_match_page_next` (called by `src/agg/inset/util_host.c`).
///
/// # Safety
/// `pm`, `word`, and `key` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_match_page_next(
    pm: *mut CSiftPageMatch,
    word: *mut c_int,
    key: *mut u64,
) -> bool {
    // SAFETY: caller guarantees valid pointers.
    let pm_ref = unsafe { &mut *pm };
    // SAFETY: caller guarantees valid `word` pointer.
    let w_ref = unsafe { &mut *word };
    if let Some(k) = hybrid_match_page_next(&mut pm_ref.offmask, pm_ref.blk, w_ref) {
        // SAFETY: `key` is writable.
        unsafe { *key = k };
        true
    } else {
        false
    }
}

fn iter_next_page(it: *mut c_void, pm: &mut CSiftPageMatch) -> Result<bool, SiftError> {
    Ok(s1_exec_6(
        50,
        [
            0,
            0,
            it as usize as u64,
            (pm as *mut CSiftPageMatch) as usize as u64,
            0,
            0,
        ],
        29,
        0,
    )?[0] != 0)
}

/// Advances unscored `SiftMatchKeys` iterator by one TID.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn match_keys_next_impl(
    mk: *mut CSiftMatchKeys,
    key: *mut u64,
    score: *mut f32,
) -> Result<bool, SiftError> {
    // SAFETY: output pointer is writable.
    unsafe { *score = 0.0 };
    // SAFETY: `mk` is valid.
    let mk_ref = unsafe { &mut *mk };
    loop {
        if let Some(k) =
            hybrid_match_page_next(&mut mk_ref.pm.offmask, mk_ref.pm.blk, &mut mk_ref.word)
        {
            // SAFETY: output pointer is writable.
            unsafe { *key = k };
            return Ok(true);
        }
        if !iter_next_page(mk_ref.it, &mut mk_ref.pm)? {
            return Ok(false);
        }
        mk_ref.word = 0;
    }
}

/// Advances unscored `SiftMatchKeys` iterator by one whole page.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn match_pages_next_impl(
    mk: *mut CSiftMatchKeys,
    blk: *mut u32,
    offmask: *mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: `mk` is valid.
    let mk_ref = unsafe { &mut *mk };
    if !iter_next_page(mk_ref.it, &mut mk_ref.pm)? {
        return Ok(false);
    }
    // SAFETY: output pointers are writable for `SIFT_OFFMASK_WORDS` u64s.
    unsafe {
        *blk = mk_ref.pm.blk;
        ptr::copy_nonoverlapping(mk_ref.pm.offmask.as_ptr(), offmask, SIFT_OFFMASK_WORDS);
    }
    Ok(true)
}

pub(crate) fn hybrid_usable_output_core(
    is_table: bool,
    typid: u32,
    col_flags: u32,
    bad_flags: u32,
) -> bool {
    if is_table {
        return hybrid_table_output_type(typid);
    }
    if (col_flags & bad_flags) != 0 {
        return false;
    }
    hybrid_type_usable(typid) || hybrid_array_output_type(typid)
}

/// Filters `live` bitmap of a hybrid batch against PG visibility map and per-page heap visibility.
///
/// # Safety
/// `tid` and `live` must be valid for `n` rows.
pub(crate) unsafe fn hybrid_visible_batch_impl(
    vis: u64,
    tid: *const u64,
    n: c_int,
    vm_trusted: u64,
    vm_arg: u64,
    live: *mut u64,
) -> Result<(), SiftError> {
    let n_u = n.max(0) as usize;
    if n_u == 0 {
        return Ok(());
    }
    let nwords = n_u.div_ceil(64);
    // SAFETY: caller guarantees `tid` has `n_u` elements and `live` has `nwords` words.
    let tids = unsafe { slice::from_raw_parts(tid, n_u) };
    // SAFETY: caller guarantees `live` is writable for `nwords` words.
    let live_s = unsafe { slice::from_raw_parts_mut(live, nwords) };

    let mut blocks: Vec<u32> = Vec::with_capacity(n_u);
    let mut rows: Vec<usize> = Vec::with_capacity(n_u);
    for (i, &t) in tids.iter().enumerate() {
        if ((live_s[i >> 6] >> (i & 63)) & 1) != 0 {
            rows.push(i);
            blocks.push((t >> 16) as u32);
        }
    }
    let m = rows.len();
    if m == 0 {
        return Ok(());
    }
    let mut allvis = vec![0u64; m.div_ceil(64) + 1];
    let _ = s1_exec_6(
        50,
        [
            0,
            1,
            vis,
            blocks.as_ptr() as usize as u64,
            m as u64,
            allvis.as_mut_ptr() as usize as u64,
        ],
        29,
        0,
    )?;
    if vm_trusted != 0 {
        let trusted = s1_exec_6(50, [0, 3, vm_trusted, vm_arg, 0, 0], 29, 0)?[0] != 0;
        if !trusted {
            allvis.fill(0);
        }
    }
    let mut dirty: Vec<(u32, usize)> = Vec::new();
    for j in 0..m {
        if ((allvis[j >> 6] >> (j & 63)) & 1) == 0 {
            dirty.push((blocks[j], rows[j]));
        }
    }
    if dirty.is_empty() {
        return Ok(());
    }
    dirty.sort_unstable();
    let max_off = (SIFT_OFFMASK_WORDS * 64) as u32;
    let mut i = 0usize;
    while i < dirty.len() {
        let blk = dirty[i].0;
        let mut j = i + 1;
        while j < dirty.len() && dirty[j].0 == blk {
            j += 1;
        }
        let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
        for &(_, r) in &dirty[i..j] {
            let off = (tids[r] & 0xFFFF) as u32;
            if off > 0 && off <= max_off {
                let idx = (off - 1) as usize;
                offmask[idx >> 6] |= 1u64 << (idx & 63);
            }
        }
        let _ = s1_exec_6(
            50,
            [0, 2, vis, u64::from(blk), offmask.as_mut_ptr() as usize as u64, 0],
            29,
            0,
        )?;
        for &(_, r) in &dirty[i..j] {
            let off = (tids[r] & 0xFFFF) as u32;
            let keep = if off > 0 && off <= max_off {
                let idx = (off - 1) as usize;
                ((offmask[idx >> 6] >> (idx & 63)) & 1) != 0
            } else {
                false
            };
            if !keep {
                live_s[r >> 6] &= !(1u64 << (r & 63));
            }
        }
        i = j;
    }
    Ok(())
}

/// # Safety
/// `hdr` must be a valid aligned `CHybridParHdr *`.
pub(crate) unsafe fn hybrid_par_hdr_init_core(hdr: *mut CHybridParHdr) {
    // SAFETY: `hdr` is valid.
    let h = unsafe { &*hdr };
    h.chunks.store(0, Ordering::Relaxed);
    h.bridge_tids.store(0, Ordering::Relaxed);
    h.grans_seen.store(0, Ordering::Relaxed);
    h.grans_skipped.store(0, Ordering::Relaxed);
    h.rows_agg.store(0, Ordering::Relaxed);
    h.heap_vet_rows.store(0, Ordering::Relaxed);
    h.workers_ran.store(0, Ordering::Relaxed);
}

/// # Safety
/// `hdr` must be a valid aligned `CHybridParHdr *`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn hybrid_par_hdr_publish_core(
    hdr: *mut CHybridParHdr,
    chunks: u64,
    bridge_tids: u64,
    grans_seen: u64,
    grans_skipped: u64,
    rows_agg: u64,
    heap_vet_rows: u64,
    is_worker: bool,
) {
    // SAFETY: `hdr` is valid.
    let h = unsafe { &*hdr };
    h.chunks.fetch_add(chunks, Ordering::Relaxed);
    h.bridge_tids.fetch_add(bridge_tids, Ordering::Relaxed);
    h.grans_seen.fetch_add(grans_seen, Ordering::Relaxed);
    h.grans_skipped.fetch_add(grans_skipped, Ordering::Relaxed);
    h.rows_agg.fetch_add(rows_agg, Ordering::Relaxed);
    h.heap_vet_rows.fetch_add(heap_vet_rows, Ordering::Relaxed);
    if is_worker {
        h.workers_ran.fetch_add(1, Ordering::Relaxed);
    }
}

/// # Safety
/// `hdr` and `out` must be valid.
pub(crate) unsafe fn hybrid_par_hdr_totals_core(
    hdr: *const CHybridParHdr,
    out: *mut CHybridParTotals,
) {
    // SAFETY: `hdr` is valid.
    let h = unsafe { &*hdr };
    let totals = CHybridParTotals {
        chunks: h.chunks.load(Ordering::Relaxed),
        bridge_tids: h.bridge_tids.load(Ordering::Relaxed),
        grans_seen: h.grans_seen.load(Ordering::Relaxed),
        grans_skipped: h.grans_skipped.load(Ordering::Relaxed),
        rows_agg: h.rows_agg.load(Ordering::Relaxed),
        heap_vet_rows: h.heap_vet_rows.load(Ordering::Relaxed),
        workers_ran: h.workers_ran.load(Ordering::Relaxed),
    };
    // SAFETY: `out` is writable.
    unsafe { *out = totals };
}

/// Evaluates case-folded string literal for `SHQ_IEQ` / `SHQ_IPREFIX`.
///
/// # Safety
/// `src` readable for `len` bytes; `dst` writable for `len.max(1)` bytes; outputs writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn hybrid_eval_string_core(
    is_ieq: bool,
    fold: bool,
    src: *const c_char,
    len: u32,
    dst: *mut c_char,
    litlen_out: *mut u32,
    col_op_out: *mut u32,
    nvals_out: *mut c_int,
) -> c_int {
    let n = len as usize;
    let src_s = if n == 0 || src.is_null() {
        &[]
    } else {
        // SAFETY: `src` is valid for `n` bytes.
        unsafe { slice::from_raw_parts(src.cast::<u8>(), n) }
    };
    let dst_s = if n == 0 {
        &mut []
    } else {
        // SAFETY: `dst` is writable for `n` bytes.
        unsafe { slice::from_raw_parts_mut(dst.cast::<u8>(), n) }
    };
    if fold {
        hybrid_ascii_lower(src_s, dst_s);
    } else if n > 0 {
        dst_s.copy_from_slice(src_s);
    }
    let mut litlen = len;
    let shape = if !is_ieq {
        // SAFETY: `sift_like_parse` parses in-place without PG throws.
        (unsafe {
            crate::shred::sift_like_parse(dst.cast::<u8>(), len, dst.cast::<u8>(), &mut litlen)
        }) as u32
    } else {
        sift_planner::r3_hybrid::SIFT_LIKE_EQUAL
    };
    let lit_slice = if litlen == 0 {
        &[]
    } else {
        // SAFETY: `litlen <= len`, within `dst`.
        unsafe { slice::from_raw_parts(dst.cast::<u8>(), litlen as usize) }
    };
    // SAFETY: `litlen_out` is writable.
    unsafe { *litlen_out = litlen };
    match hybrid_classify_string_lit(is_ieq, fold, shape, lit_slice) {
        HybridStringVerdict::ToHeap => 1,
        HybridStringVerdict::Unsat => 2,
        HybridStringVerdict::Pred { col_op, nvals } => {
            // SAFETY: output pointers are writable.
            unsafe {
                *col_op_out = col_op;
                *nvals_out = nvals;
            }
            0
        }
    }
}

/// Checks an `SHQ_IIN` array element: returns 0 = keep, 1 = to_heap (non-ASCII), 2 = skip (uppercase).
///
/// # Safety
/// `s` must be readable for `len` bytes.
pub(crate) unsafe fn hybrid_iin_elem_class_core(s: *const c_char, len: u32) -> c_int {
    let bytes = if len == 0 || s.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `s` is valid for `len` bytes.
        unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) }
    };
    if hybrid_has_non_ascii(bytes) {
        1
    } else if hybrid_has_upper_or_high(bytes) {
        2
    } else {
        0
    }
}
