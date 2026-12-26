//! COW planning, batching, repacking, and link cutover (`src/col/f2/scope/chunk_cow.c`).

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use super::chunk_cow::{
    CScopeCowDir, CScopeCowSpan, cow_spans, cow_spans_mut, sift_f2b_hook_cow_batch_cost,
    sift_f2b_hook_cow_flush_batch, sift_f2b_hook_cow_link_run, sift_f2b_hook_cow_plan_read_packed,
    sift_f2b_hook_cow_repack_run, sift_f2b_hook_cow_root_close_cx, sift_f2b_hook_cow_root_open_dir,
    sift_f2b_hook_cow_same_payload, sift_f2b_hook_cow_stats_add, sift_f2b_hook_ctree_cow_ptr,
    sift_f2b_hook_scope_write, sift_f2b_hook_write_meta, sift_scope_cow_size,
};
use super::{SEC_SCOPE_COW_CHUNK, host_palloc};
use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;

use crate::f2::scope::common::SEC_SCOPE_COW_MM;
use crate::f2::scope::common::SIFT_SCOPE_COW_VERSION;
const SIFT_SCOPE_COW_TAGS: usize = (SEC_SCOPE_COW_MM - SEC_SCOPE_COW_CHUNK + 1) as usize;
use crate::f2::scope::common::SIFT_SCOPE_COW_TARGET_PACKED;
const SIFT_SCOPE_COW_PART_LIVE_DENOM: u64 = 2;
const SIFT_SCOPE_COW_DEAD_PCT: u64 = 25;
use sift_abi::pg::BLCKSZ;

pub(crate) fn cow_dir_dead_bytes_slice(spans: &[CScopeCowSpan]) -> (u64, u64) {
    let n = spans.len();
    let mut part_len = vec![0u64; n];
    let mut total = 0u64;
    let mut live_sum = 0u64;
    for s in spans {
        if s.part_gen != 0 {
            let plen = if s.part_len > 0 {
                u64::from(s.part_len)
            } else {
                s.len
            };
            let slot = s.part_slot as usize;
            if part_len[slot] == 0 {
                part_len[slot] = plen;
                total += plen;
            }
            live_sum += s.len;
        }
    }
    let dead = total.saturating_sub(live_sum);
    (dead, total)
}

pub(crate) fn cow_dir_select_slice(
    spans: &[CScopeCowSpan],
    write_out: Option<&mut [bool]>,
) -> bool {
    let n = spans.len();
    let mut live = vec![0u64; n];
    let mut part_len = vec![0u64; n];
    let mut total_len = 0u64;
    let mut dead_len = 0u64;
    for s in spans {
        if s.part_gen != 0 {
            let slot = s.part_slot as usize;
            live[slot] += s.len;
            if part_len[slot] == 0 {
                part_len[slot] = if s.part_len > 0 {
                    u64::from(s.part_len)
                } else {
                    s.len
                };
            }
        } else {
            total_len += s.len;
        }
    }
    for i in 0..n {
        if part_len[i] == 0 {
            continue;
        }
        if live[i] < part_len[i] / SIFT_SCOPE_COW_PART_LIVE_DENOM {
            total_len += live[i];
        } else {
            total_len += part_len[i];
            if part_len[i] > live[i] {
                dead_len += part_len[i] - live[i];
            }
        }
    }
    let index_bloated = total_len > 0 && dead_len * 100 >= total_len * SIFT_SCOPE_COW_DEAD_PCT;
    let mut sparse = false;
    let mut write_opt = write_out;
    for (i, s) in spans.iter().enumerate() {
        let plen = if s.part_len > 0 {
            u64::from(s.part_len)
        } else {
            s.len
        };
        let slot = s.part_slot as usize;
        let moved = s.part_gen != 0
            && (live[slot] < plen / SIFT_SCOPE_COW_PART_LIVE_DENOM
                || (index_bloated && live[slot] < plen));
        sparse |= moved;
        if let Some(w) = write_opt.as_deref_mut() {
            w[i] = moved || s.part_gen == 0;
        }
    }
    sparse
}

#[inline]
fn batch_full(pending: u64, len: u64) -> bool {
    pending > 0
        && (pending >= SIFT_SCOPE_COW_TARGET_PACKED || len > SIFT_SCOPE_COW_TARGET_PACKED - pending)
}

fn cow_dir_batches_exec<F>(
    spans: &[CScopeCowSpan],
    write: &[bool],
    mut cb: F,
) -> Result<(), SiftError>
where
    F: FnMut(u16, &[u32], u64) -> Result<(), SiftError>,
{
    let mut idxs: [Vec<u32>; SIFT_SCOPE_COW_TAGS] = Default::default();
    let mut lens = [0u64; SIFT_SCOPE_COW_TAGS];
    for (i, s) in spans.iter().enumerate() {
        if !write[i] {
            continue;
        }
        let t = (s.tag - SEC_SCOPE_COW_CHUNK) as usize;
        if batch_full(lens[t], s.len) {
            cb(s.tag, &idxs[t], lens[t])?;
            idxs[t].clear();
            lens[t] = 0;
        }
        idxs[t].push(i as u32);
        lens[t] += s.len;
    }
    for (t, v) in idxs.iter().enumerate() {
        if !v.is_empty() {
            cb(SEC_SCOPE_COW_CHUNK + (t as u16), v, lens[t])?;
        }
    }
    Ok(())
}

#[inline]
fn cow_span_bucket(tag: u16, len: u64, crc: u32, mask: usize) -> usize {
    let mut h = (u64::from(tag) << 32) | u64::from(crc);
    h ^= len.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    (h as usize) & mask
}

fn copy_local(
    packed: *const c_void,
    local: *mut c_void,
    mut from: u64,
    to: u64,
) -> Result<(), SiftError> {
    let mut buf = [0u8; BLCKSZ];
    while from < to {
        let n = (to - from).min(BLCKSZ as u64);
        crate::guard::host_try(|eb| {
            // SAFETY: guarded packed read.
            unsafe { sift_f2b_hook_cow_plan_read_packed(packed, from, n, buf.as_mut_ptr(), eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded write to `local`.
            unsafe { sift_f2b_hook_scope_write(local, buf.as_ptr().cast(), n, eb) }
        })?;
        from += n;
    }
    Ok(())
}

fn span_crc(packed: *const c_void, base_off: u64, len: u64) -> Result<u32, SiftError> {
    let mut buf = vec![0u8; (len as usize).clamp(1, 64 * 1024)];
    if len <= buf.len() as u64 {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded packed read.
            unsafe {
                sift_f2b_hook_cow_plan_read_packed(packed, base_off, len, buf.as_mut_ptr(), eb)
            }
        })?;
        return Ok(crc32c(&buf[..len as usize]));
    }
    let mut full = vec![0u8; len as usize];
    let mut off = 0u64;
    while off < len {
        let n = (len - off).min(BLCKSZ as u64);
        crate::guard::host_try(|eb| {
            // SAFETY: guarded packed read.
            unsafe {
                sift_f2b_hook_cow_plan_read_packed(
                    packed,
                    base_off + off,
                    n,
                    full[off as usize..].as_mut_ptr(),
                    eb,
                )
            }
        })?;
        off += n;
    }
    Ok(crc32c(&full))
}

/// Replaces `sift_scope_cow_plan` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// All non-optional pointers must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_cow_plan(
    rel: *mut c_void,
    packed: *const c_void,
    old: *mut c_void,
    spans_ptr: *const CScopeCowSpan,
    nspans: i32,
    local: *mut c_void,
    cost_out: *mut u64,
    dir_out: *mut *mut CScopeCowDir,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = nspans.max(0) as usize;
        let in_spans = if n == 0 || spans_ptr.is_null() {
            &[]
        } else {
            // SAFETY: `spans_ptr` holds `n` spans.
            unsafe { slice::from_raw_parts(spans_ptr, n) }
        };
        let prior_ptr = if old.is_null() {
            ptr::null()
        } else {
            // SAFETY: reads `old->cow`.
            unsafe { sift_f2b_hook_ctree_cow_ptr(old) }
        };
        let prior_spans: &[CScopeCowSpan] = if prior_ptr.is_null() {
            &[]
        } else {
            // SAFETY: `prior_ptr` is a valid `ScopeCowDir`.
            unsafe { cow_spans(prior_ptr) }
        };
        let mut slots = vec![0u32; prior_spans.len()];
        let need_prior_index = !prior_spans.is_empty() && in_spans.iter().any(|s| s.part_gen == 0);
        let (mut head, mut next, mut mask) = (Vec::new(), Vec::new(), 0usize);
        if need_prior_index {
            let mut nbuckets = 16usize;
            while nbuckets < prior_spans.len() * 2 && nbuckets < (1usize << 24) {
                nbuckets <<= 1;
            }
            mask = nbuckets - 1;
            head = vec![u32::MAX; nbuckets];
            next = vec![u32::MAX; prior_spans.len()];
            for idx in (0..prior_spans.len()).rev() {
                let prev = &prior_spans[idx];
                let b = cow_span_bucket(prev.tag, prev.len, prev.crc, mask);
                next[idx] = head[b];
                head[b] = idx as u32;
            }
        }

        let mut packed_len = 0u64;
        let (mut hm, mut hmr, mut rr) = (false, false, false);
        // SAFETY: reads `packed->len`.
        unsafe { sift_f2b_hook_write_meta(packed, &mut packed_len, &mut hm, &mut hmr, &mut rr) };

        let dir_sz = sift_scope_cow_size(n as u32) as usize;
        let dir = host_palloc(dir_sz, true)?.cast::<CScopeCowDir>();
        // SAFETY: initializes `ScopeCowDir` header.
        unsafe {
            (*dir).len = packed_len;
            (*dir).n = n as u32;
            (*dir).version = SIFT_SCOPE_COW_VERSION;
        }
        // SAFETY: `dir` has `n` writable `ScopeCowSpan` slots.
        let out_spans = unsafe { cow_spans_mut(dir) };
        let mut at = 0u64;
        for (i, &in_s) in in_spans.iter().enumerate() {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded interrupt check.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            let s = &mut out_spans[i];
            *s = in_s;
            copy_local(packed, local, at, s.off)?;
            at = s.off + s.len;
            if s.part_gen != 0 {
                let prev_slot = s.part_slot as usize;
                if slots[prev_slot] == 0 {
                    slots[prev_slot] = (i as u32) + 1;
                }
                s.part_slot = slots[prev_slot] - 1;
                // SAFETY: updates optional testing counter.
                unsafe { sift_f2b_hook_cow_stats_add(1) };
                continue;
            }
            s.crc = span_crc(packed, in_s.off, s.len)?;
            if !head.is_empty() {
                let b = cow_span_bucket(s.tag, s.len, s.crc, mask);
                let mut prev_link: Option<usize> = None;
                let mut cur = head[b];
                while cur != u32::MAX {
                    let p = cur as usize;
                    let prev = &prior_spans[p];
                    let mut matched = false;
                    if prev.tag == s.tag && prev.len == s.len && prev.crc == s.crc {
                        crate::guard::host_try(|eb| {
                            // SAFETY: guarded byte-for-byte payload compare.
                            unsafe {
                                sift_f2b_hook_cow_same_payload(
                                    old,
                                    prev,
                                    packed,
                                    in_s.off,
                                    &mut matched,
                                    eb,
                                )
                            }
                        })?;
                    }
                    if matched {
                        s.part_gen = prev.part_gen;
                        s.part_bytes = prev.part_bytes;
                        s.header_blk = prev.header_blk;
                        s.part_off = prev.part_off;
                        s.part_len = prev.part_len;
                        let ps = prev.part_slot as usize;
                        if slots[ps] == 0 {
                            slots[ps] = (i as u32) + 1;
                        }
                        s.part_slot = slots[ps] - 1;
                        let nxt = next[p];
                        match prev_link {
                            None => head[b] = nxt,
                            Some(pl) => next[pl] = nxt,
                        }
                        // SAFETY: updates optional testing counter.
                        unsafe { sift_f2b_hook_cow_stats_add(2) };
                        break;
                    }
                    prev_link = Some(p);
                    cur = next[p];
                }
            }
        }
        copy_local(packed, local, at, packed_len)?;
        let mut write = vec![false; n];
        let _ = cow_dir_select_slice(out_spans, Some(&mut write));
        let mut add_cost = 0u64;
        cow_dir_batches_exec(out_spans, &write, |_tag, _idxs, blen| {
            // SAFETY: pure write-cost estimate.
            add_cost += unsafe { sift_f2b_hook_cow_batch_cost(rel, blen) };
            Ok(())
        })?;
        // SAFETY: output pointers are writable.
        unsafe {
            *cost_out += add_cost;
            *dir_out = dir;
        }
        Ok(())
    })
}

/// Replaces `sift_scope_cow_write` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_cow_write(
    rel: *mut c_void,
    build: *mut c_void,
    packed: *const c_void,
    dir: *mut CScopeCowDir,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `dir` is valid.
        let spans = unsafe { cow_spans(dir) };
        if spans.is_empty() {
            return Ok(());
        }
        let mut write = vec![false; spans.len()];
        let _ = cow_dir_select_slice(spans, Some(&mut write));
        let mut parts_cache: Vec<*mut c_void> = vec![ptr::null_mut(); spans.len()];
        cow_dir_batches_exec(spans, &write, |tag, idxs, blen| {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded `flush_batch` inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_f2b_hook_cow_flush_batch(
                        rel,
                        build,
                        packed,
                        dir,
                        parts_cache.as_mut_ptr(),
                        dir,
                        tag,
                        idxs.as_ptr(),
                        idxs.len() as u32,
                        blen,
                        eb,
                    )
                }
            })
        })
    })
}

/// Replaces `sift_scope_cow_needs_repack` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// `rel`, `root`, `need_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_cow_needs_repack(
    rel: *mut c_void,
    root: *const c_void,
    need_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut dir: *const CScopeCowDir = ptr::null();
        let mut cx: *mut c_void = ptr::null_mut();
        let mut prev: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: opens root part + COW dir in scratch context inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_root_open_dir(rel, root, &mut dir, &mut cx, &mut prev, eb) }
        })?;
        let need = if dir.is_null() {
            false
        } else {
            // SAFETY: `dir` is valid until `cx` is deleted below.
            let spans = unsafe { cow_spans(dir) };
            !spans.is_empty() && cow_dir_select_slice(spans, None)
        };
        // SAFETY: switches back to `prev` and deletes scratch `cx`.
        unsafe {
            sift_f2b_hook_cow_root_close_cx(cx, prev);
            *need_out = need;
        }
        Ok(())
    })
}

/// Replaces `sift_scope_cow_dead_bytes` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// `rel`, `root`, `dead_out`, `total_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_cow_dead_bytes(
    rel: *mut c_void,
    root: *const c_void,
    dead_out: *mut u64,
    total_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut dir: *const CScopeCowDir = ptr::null();
        let mut cx: *mut c_void = ptr::null_mut();
        let mut prev: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: opens root part + COW dir in scratch context inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_root_open_dir(rel, root, &mut dir, &mut cx, &mut prev, eb) }
        })?;
        let (dead, total) = if dir.is_null() {
            (0, 0)
        } else {
            // SAFETY: `dir` is valid until `cx` is deleted below.
            cow_dir_dead_bytes_slice(unsafe { cow_spans(dir) })
        };
        // SAFETY: restores context and writes outputs.
        unsafe {
            sift_f2b_hook_cow_root_close_cx(cx, prev);
            *dead_out = dead;
            *total_out = total;
        }
        Ok(())
    })
}

/// Replaces `sift_scope_cow_repack` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_cow_repack(
    rel: *mut c_void,
    build: *mut c_void,
    root: *mut c_void,
    publication_cost: u64,
    started: u64,
    done_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut done = false;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded COW repack inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_cow_repack_run(
                    rel,
                    build,
                    root,
                    publication_cost,
                    started,
                    &mut done,
                    eb,
                )
            }
        })?;
        // SAFETY: `done_out` is writable.
        unsafe { *done_out = done };
        Ok(())
    })
}

/// Replaces `sift_scope_cow_link` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_cow_link(
    rel: *mut c_void,
    root: *const c_void,
    staging: *const c_void,
    build: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded COW link inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_link_run(rel, root, staging, build, eb) }
        })
    })
}
