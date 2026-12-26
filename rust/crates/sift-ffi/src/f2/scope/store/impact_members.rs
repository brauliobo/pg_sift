//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/impact.c`
//! - `src/col/f2/scope/members.c`

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::SIFT_SCOPE_CTREE_MAX_CHUNKS;

use super::{MAX_ALLOC_SIZE, host_palloc};
use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;

/// Exact C ABI layout of `ScopeKeyRangeChunk` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeKeyRangeChunk {
    pub key_lo: i64,
    pub key_hi: i64,
    pub hot_off: u64,
    pub cold_off: u64,
    pub key_first: u32,
    pub key_count: u32,
    pub l1_first: u32,
    pub l1_count: u32,
    pub l0_first: u32,
    pub l0_count: u32,
    pub hot_len: u32,
    pub hot_raw_len: u32,
    pub hot_crc: u32,
    pub cold_len: u32,
    pub cold_raw_len: u32,
    pub cold_crc: u32,
}

/// Exact C ABI layout of `SiftScopeDirty` (40 bytes; `key` at offset 0).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeDirty {
    pub key: i64,
    pub rest: [u8; 32],
}

/// Exact C ABI layout of `SiftScopeImpactPlan` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeImpactPlan {
    pub valid: bool,
    pub delta_only_exempt: bool,
    pub can_handoff: bool,
    pub metadata_only_handoff: bool,
    pub pairs_dirty: bool,
    pub pairs_lock_busy: bool,
    pub pad0: [u8; 2],
    pub dirty_parts: u32,
    pub pad1: u32,
    pub dirty_granules: u64,
    pub dirty_rows: u64,
    pub est_rewrite_bytes: u64,
    pub changed_members: u32,
    pub dirty_chunks: u32,
    pub total_chunks: u32,
    pub pad2: u32,
}

/// Exact C ABI layout of `SiftF2MemberRow` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2MemberRow {
    pub id: i64,
    pub group: u32,
    pub weight: u32,
}

/// Exact C ABI layout of `SiftScopeMembers` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeMembers {
    pub n: u32,
    pub pad: u32,
    pub member: *mut usize,
    pub nkeys: *mut u32,
}

/// Exact C ABI layout of `SiftF2MemberRead` (192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2MemberRead {
    pub mem: [u8; 112],
    pub out: *mut CSiftScopeMembers,
    pub keys: *const i64,
    pub nkeys: u32,
    pub pad0: u32,
    pub rows: *mut c_void,
    pub last: CSiftF2MemberRow,
    pub total: u32,
    pub limit: u32,
    pub map: *mut c_void,
    pub by_key: bool,
    pub pad1: [u8; 7],
    pub key: i64,
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
static MEMBER_PROBES: AtomicU64 = AtomicU64::new(0);

use super::dj_rt::sift_f2b_hook_impact_plan_run;
use super::dj_rt::sift_f2b_hook_ocr_key_chunks;
use super::dj_rt::sift_pg_key_members_run as sift_f2b_hook_key_members_exec;
use super::dj_rt::sift_pg_mem_would_exceed as sift_f2b_hook_mem_would_exceed;
use super::dj_rt::sift_pg_scope_key_datum as sift_f2b_hook_scope_key_datum;
use super::dj_rt::sift_pg_spool_read_row as sift_f2b_hook_spool_read_row;
use super::dj_rt::sift_pg_spool_rewind as sift_f2b_hook_spool_rewind;
use super::dj_rt::sift_pg_spool_write_row as sift_f2b_hook_spool_write_row;
use super::pg_leaf::sift_f2b_hook_log_dirty_chunks;

/// Replaces `sift_f2s_sorted_members` (`src/col/f2/scope/impact.c`).
///
/// # Safety
/// `v` must point to `n` writable `i64` entries (or be null when `n == 0`).
pub(crate) unsafe fn sift_f2s_sorted_members(v: *mut i64, n: u32) -> u32 {
    if n == 0 || v.is_null() {
        return 0;
    }
    // SAFETY: `v` has `n` writable elements.
    let s = unsafe { slice::from_raw_parts_mut(v, n as usize) };
    s.sort_unstable();
    let mut dst = 0usize;
    let mut prev: Option<i64> = None;
    for idx in 0..s.len() {
        let val = s[idx];
        if prev != Some(val) {
            s[dst] = val;
            prev = Some(val);
            dst += 1;
        }
    }
    dst as u32
}

/// Replaces `sift_f2s_mark_dirty_chunks` (`src/col/f2/scope/impact.c`).
///
/// # Safety
/// `ocr` must be valid; `part_keys` or `edits` must provide `nkeys` entries;
/// `chunk_dirty` (if non-null) must hold `ocr->hdr.nchunks` booleans.
pub(crate) unsafe extern "C" fn sift_f2s_mark_dirty_chunks(
    ocr: *const c_void,
    part_keys: *const i64,
    edits: *const CSiftScopeDirty,
    nkeys: u32,
    chunk_dirty: *mut bool,
    est_bytes_out: *mut u64,
) -> u32 {
    let (mut total_chunks, mut nkey_chunks, mut kc_ptr, mut max_hi_ptr, mut chunks_ptr) =
        (0u16, 0u16, ptr::null(), ptr::null(), ptr::null());
    // SAFETY: reads `ocr` fields cleanly.
    unsafe {
        sift_f2b_hook_ocr_key_chunks(
            ocr,
            &mut total_chunks,
            &mut nkey_chunks,
            &mut kc_ptr,
            &mut max_hi_ptr,
            &mut chunks_ptr,
        );
    }
    if nkey_chunks == 0 || nkeys == 0 {
        // SAFETY: optional SIFT_TESTING debug log hook.
        unsafe { sift_f2b_hook_log_dirty_chunks(u32::from(total_chunks), 0, 0) };
        return 0;
    }
    let nkc = usize::from(nkey_chunks);
    // SAFETY: `ocr` arrays have `nkc` / `total_chunks` entries.
    let (key_chunks, max_hi, chunks) = unsafe {
        (
            slice::from_raw_parts(kc_ptr, nkc),
            slice::from_raw_parts(max_hi_ptr, nkc),
            slice::from_raw_parts(chunks_ptr, usize::from(total_chunks)),
        )
    };
    let key_at = |idx: u32| -> i64 {
        if !part_keys.is_null() {
            // SAFETY: caller provides `nkeys` entries in `part_keys`.
            unsafe { *part_keys.add(idx as usize) }
        } else {
            // SAFETY: caller provides `nkeys` entries in `edits`.
            unsafe { (*edits.add(idx as usize)).key }
        }
    };

    let mut dirty = 0u32;
    let mut visits = 0u32;
    if (nkeys as usize) < nkc {
        let mut seen = [false; SIFT_SCOPE_CTREE_MAX_CHUNKS];
        let mut c_lo = 0usize;
        for k in 0..nkeys {
            if c_lo >= nkc {
                break;
            }
            let key = key_at(k);
            let mut lo = c_lo;
            let mut hi = nkc;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                visits += 1;
                if max_hi[mid] < key {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo >= nkc {
                break;
            }
            c_lo = lo;
            for &c_u16 in &key_chunks[lo..nkc] {
                let c = usize::from(c_u16);
                let ch = &chunks[c];
                if ch.key_lo > key {
                    break;
                }
                let already = if !chunk_dirty.is_null() {
                    // SAFETY: `chunk_dirty` holds `total_chunks` entries.
                    unsafe { *chunk_dirty.add(c) }
                } else {
                    seen[c]
                };
                if ch.key_hi >= key && !already {
                    if !chunk_dirty.is_null() {
                        // SAFETY: `chunk_dirty` holds `total_chunks` entries.
                        unsafe { *chunk_dirty.add(c) = true };
                    } else {
                        seen[c] = true;
                    }
                    dirty += 1;
                    if !est_bytes_out.is_null() {
                        // SAFETY: `est_bytes_out` is writable.
                        unsafe { *est_bytes_out += u64::from(ch.hot_len) + u64::from(ch.cold_len) };
                    }
                }
            }
        }
    } else {
        for &c_u16 in key_chunks {
            let c = usize::from(c_u16);
            let ch = &chunks[c];
            let mut lo = 0u32;
            let mut hi = nkeys;
            visits += 1;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if key_at(mid) < ch.key_lo {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo < nkeys && key_at(lo) <= ch.key_hi {
                if !chunk_dirty.is_null() {
                    // SAFETY: `chunk_dirty` holds `total_chunks` entries.
                    unsafe { *chunk_dirty.add(c) = true };
                }
                dirty += 1;
                if !est_bytes_out.is_null() {
                    // SAFETY: `est_bytes_out` is writable.
                    unsafe { *est_bytes_out += u64::from(ch.hot_len) + u64::from(ch.cold_len) };
                }
            }
        }
    }
    // SAFETY: optional SIFT_TESTING debug log hook.
    unsafe { sift_f2b_hook_log_dirty_chunks(u32::from(total_chunks), dirty, visits) };
    dirty
}

/// Replaces `sift_scope_am_plan_impact` (`src/col/f2/scope/impact.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_am_plan_impact(
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    ledger: *const c_void,
    plan: *const c_void,
    out: *mut CSiftScopeImpactPlan,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_impact_plan_run` runs inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_impact_plan_run(heap, base, index, ledger, plan, out, &mut ok, eb)
            }
        })?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/* ---- members.c ---- */

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Testing helper backing `sift_test_scope_member_probes`.
pub(crate) fn sift_rs_f2b_member_probes_get(reset: bool) -> i64 {
    if reset {
        MEMBER_PROBES.swap(0, Ordering::Relaxed) as i64
    } else {
        MEMBER_PROBES.load(Ordering::Relaxed) as i64
    }
}

#[inline]
fn member_key_at(keys: &[i64], i: usize) -> i64 {
    #[cfg(feature = "testing")]
    MEMBER_PROBES.fetch_add(1, Ordering::Relaxed);
    keys[i]
}

/// Replaces `sift_f2s_selected_key` (`src/col/f2/scope/members.c`).
///
/// # Safety
/// `r` must be a valid `const SiftF2MemberRead *` with `nkeys >= 1`.
pub(crate) unsafe fn sift_f2s_selected_key(r: *const CSiftF2MemberRead, key: i64) -> *const i64 {
    // SAFETY: caller guarantees `r` and `r->keys[0..nkeys)` are valid.
    let (keys_ptr, nkeys) = unsafe { ((*r).keys, (*r).nkeys as usize) };
    if keys_ptr.is_null() || nkeys == 0 {
        return ptr::null();
    }
    // SAFETY: `keys_ptr` holds `nkeys` sorted entries.
    let keys = unsafe { slice::from_raw_parts(keys_ptr, nkeys) };
    let mut lo = 0usize;
    let mut hi = nkeys - 1;
    let first = member_key_at(keys, 0) as u64;
    let offset = (key as u64).wrapping_sub(first);
    if (member_key_at(keys, hi) as u64).wrapping_sub(first) == hi as u64 {
        return if offset <= hi as u64 {
            // SAFETY: `offset <= hi < nkeys`.
            unsafe { keys_ptr.add(offset as usize) }
        } else {
            ptr::null()
        };
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if member_key_at(keys, mid) < key {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if member_key_at(keys, lo) == key {
        // SAFETY: `lo < nkeys`.
        unsafe { keys_ptr.add(lo) }
    } else {
        ptr::null()
    }
}

/// Replaces `sift_f2s_member_add` (`src/col/f2/scope/members.c`).
///
/// # Safety
/// `r`, `key_ptr`, `ok_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_member_add(
    r_ptr: *mut CSiftF2MemberRead,
    member: i64,
    key_ptr: *const i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r_ptr` and `key_ptr` are valid.
        let (r, key_val) = unsafe { (&mut *r_ptr, *key_ptr) };
        if r.last.weight > 0 && r.last.id == member {
            if r.key == key_val {
                // SAFETY: `ok_out` is writable.
                unsafe { *ok_out = true };
                return Ok(());
            }
            if !r.by_key {
                r.last.weight += 1;
                r.key = key_val;
                // SAFETY: `ok_out` is writable.
                unsafe { *ok_out = true };
                return Ok(());
            }
        }
        r.total += 1;
        if r.total > r.limit {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        if r.last.weight > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded spool write inside `SIFT_HOST_TRY`.
                unsafe { sift_f2b_hook_spool_write_row(r.rows, &raw const r.last, eb) }
            })?;
        }
        let group = if r.by_key {
            // SAFETY: `key_ptr` lies inside `r.keys[0..r.nkeys)`.
            (unsafe { key_ptr.offset_from(r.keys) }) as u32
        } else {
            0
        };
        r.last = CSiftF2MemberRow {
            id: member,
            group,
            weight: 1,
        };
        // SAFETY: `r.out[group]` is within `groups` bounds.
        unsafe { (*r.out.add(group as usize)).n += 1 };
        r.key = key_val;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Finishes `SiftF2MemberRead` (called by `sift_f2s_key_members`).
///
/// # Safety
/// `r_ptr` and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_member_finish(
    r_ptr: *mut CSiftF2MemberRead,
    member_type: u32,
    groups: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r_ptr` is valid.
        let r = unsafe { &mut *r_ptr };
        if r.total == 0 {
            return Ok(());
        }
        let weighted = !r.by_key && r.nkeys > 1;
        let per_row = size_of::<usize>() + if weighted { size_of::<u32>() } else { 0 };
        let bytes = (r.total as usize).saturating_mul(per_row);
        if r.total <= r.limit {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded spool write inside `SIFT_HOST_TRY`.
                unsafe { sift_f2b_hook_spool_write_row(r.rows, &raw const r.last, eb) }
            })?;
        }
        // SAFETY: pure memory budget check on `r.mem`.
        let over_mem = unsafe { sift_f2b_hook_mem_would_exceed(r.mem.as_mut_ptr().cast(), bytes) };
        if r.total > r.limit || bytes > MAX_ALLOC_SIZE || over_mem {
            // SAFETY: clears `r.out[0..groups)` and stores total count in `r.out[0].n`.
            unsafe {
                ptr::write_bytes(r.out, 0, groups as usize);
                (*r.out).n = r.total;
            }
            return Ok(());
        }
        for i in 0..(groups as usize) {
            // SAFETY: `r.out[i]` is valid.
            let m = unsafe { &mut *r.out.add(i) };
            if m.n > 0 {
                m.member = host_palloc((m.n as usize) * size_of::<usize>(), false)?.cast::<usize>();
                if weighted {
                    m.nkeys = host_palloc((m.n as usize) * size_of::<u32>(), false)?.cast::<u32>();
                }
                m.n = 0;
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: guarded spool rewind inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_spool_rewind(r.rows, eb) }
        })?;
        for _ in 0..r.total {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded interrupt check.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            let mut row = CSiftF2MemberRow::default();
            crate::guard::host_try(|eb| {
                // SAFETY: guarded spool read inside `SIFT_HOST_TRY`.
                unsafe { sift_f2b_hook_spool_read_row(r.rows, &mut row, eb) }
            })?;
            let mut d = 0usize;
            crate::guard::host_try(|eb| {
                // SAFETY: guarded datum conversion inside `SIFT_HOST_TRY`.
                unsafe { sift_f2b_hook_scope_key_datum(member_type, r.map, row.id, &mut d, eb) }
            })?;
            // SAFETY: `row.group < groups` and `m.n` is within allocated capacity.
            unsafe {
                let m = &mut *r.out.add(row.group as usize);
                *m.member.add(m.n as usize) = d;
                if weighted {
                    *m.nkeys.add(m.n as usize) = row.weight;
                }
                m.n += 1;
            }
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_key_members` (`src/col/f2/scope/members.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_key_members(
    heap: *mut c_void,
    index: *mut c_void,
    summary: *mut c_void,
    ord: i32,
    snap: *mut c_void,
    km: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    member_type: u32,
    by_key: bool,
    out: *mut CSiftScopeMembers,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    super::run_eb(err, |eb| {
        // SAFETY: `sift_f2b_hook_key_members_exec` runs inside `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_key_members_exec(
                heap,
                index,
                summary,
                ord,
                snap,
                km,
                keys,
                nkeys,
                member_type,
                by_key,
                out,
                eb,
            )
        }
    })
}
