//! Live Rust FFI implementation replacing `src/col/f2/scope/route_members.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{
    CSiftScopeSection, MAX_ALLOC_SIZE, SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_VER, host_palloc,
    host_pfree,
};
use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;

const SIFT_ROUTE_KEY_MASK_CACHE_MAX: u64 = 16 * 1024 * 1024;
use crate::f2::consts::{
    SIFT_ENT_ROUTE_EXACT, SIFT_ENT_ROUTE_FENCE, SIFT_ENT_ROUTE_MULT, SIFT_ENT_ROUTE_MULTI,
    SIFT_PCK2_BLK_HAS_MULT, SIFT_PCK2_BLK_SINGLETON,
};
use crate::f2::scope::common::SIFT_ENT_ROUTE_HAS_PARTS;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPairCkptV2Hdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nmembers: u64,
    pub npairs: u64,
    pub nblocks: u64,
    pub blocks_off: u64,
    pub data_off: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPairBlockV2 {
    pub first_member: i64,
    pub data_off: u64,
    pub data_len: u32,
    pub nmembers: u16,
    pub flags: u16,
}

/// Exact C ABI layout of `SiftScopePck2Cursor` (216 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopePck2Cursor {
    pub s: *const CSiftScopeSection,
    pub h: CSiftPairCkptV2Hdr,
    pub valid: bool,
    pub pad0: [u8; 7],
    pub bidx: u64,
    pub blk: CSiftPairBlockV2,
    pub has_next_first: bool,
    pub pad1: [u8; 7],
    pub next_first: i64,
    pub raw: *const u8,
    pub owned: *mut u8,
    pub cur_p: *const u8,
    pub cur_end: *const u8,
    pub cur_bad: bool,
    pub pad2: u8,
    pub mem_idx: u16,
    pub pad3: u32,
    pub cur_mem: i64,
    pub cur_nd: u64,
    pub peek_valid: bool,
    pub have_last: bool,
    pub pad4: [u8; 6],
    pub last_mem: i64,
    pub last_val_p: *const u8,
    pub last_nd: u64,
    pub have_prev_query: bool,
    pub pad5: [u8; 7],
    pub prev_query_mem: i64,
}

/// Exact C ABI layout of `SiftScopeMultiKeyList` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeMultiKeyList {
    pub keys: *mut i64,
    pub offs: *mut u32,
    pub cnts: *mut u32,
    pub nmulti: u32,
    pub nkeys: u32,
    pub cap_keys: u32,
    pub pad: u32,
}

/// Exact C ABI layout of `SiftScopeReadMask` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeReadMask {
    pub n: u32,
    pub pad: u32,
    pub want: *mut u64,
    pub kept: u64,
}

impl Default for CSiftScopeReadMask {
    fn default() -> Self {
        Self {
            n: 0,
            pad: 0,
            want: ptr::null_mut(),
            kept: 0,
        }
    }
}

use super::dj_rt::{
    sift_f2b_hook_meta_route_secs, sift_f2b_hook_pck2_read_hdr, sift_f2b_hook_rmask_member_one,
};
use super::pg_leaf::{sift_f2b_hook_bytes_read, sift_f2b_hook_bytes_view};

use crate::host::maxalign64 as mroute_pad8;

#[inline]
fn check_interrupts() -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_host_check_interrupts` wraps PG interrupt check inside `SIFT_HOST_TRY`.
        unsafe { sift_host_check_interrupts(eb) }
    })
}

#[inline(never)]
fn wire_get_var_slow(mut cur: *const u8, end: *const u8, b0: u8) -> (*const u8, u64, bool) {
    let (mut v, mut shift) = (u64::from(b0 & 0x7F), 7u32);
    while cur < end {
        // SAFETY: `cur < end` within the valid block buffer.
        let b = unsafe { *cur };
        // SAFETY: advancing within `[raw, end]`.
        cur = unsafe { cur.add(1) };
        v |= u64::from(b & 0x7F) << shift;
        if b < 0x80 {
            return (cur, v, false);
        }
        shift += 7;
        if shift >= 64 {
            return (cur, 0, true);
        }
    }
    (cur, 0, true)
}

#[inline(always)]
fn wire_get_var(cur: *const u8, end: *const u8) -> (*const u8, u64, bool) {
    if cur >= end {
        return (cur, 0, true);
    }
    // SAFETY: `cur < end` within the valid block buffer.
    let (b0, next) = unsafe { (*cur, cur.add(1)) };
    if b0 < 0x80 {
        return (next, u64::from(b0), false);
    }
    if next < end {
        // SAFETY: `next < end` within the valid block buffer.
        let b1 = unsafe { *next };
        if b1 < 0x80 {
            // SAFETY: advancing within `[raw, end]`.
            return (
                unsafe { next.add(1) },
                u64::from(b0 & 0x7F) | (u64::from(b1) << 7),
                false,
            );
        }
    }
    wire_get_var_slow(next, end, b0)
}

#[inline(always)]
fn wire_skip_var(cur: *const u8, end: *const u8) -> (*const u8, bool) {
    if cur >= end {
        return (cur, true);
    }
    // SAFETY: cur is inside the loaded block.
    let (byte, next) = unsafe { (*cur, cur.add(1)) };
    if byte < 0x80 {
        return (next, false);
    }
    let mut p = next;
    for _ in 1..10 {
        if p >= end {
            break;
        }
        // SAFETY: p is inside the loaded block.
        let byte = unsafe { *p };
        p = p.wrapping_add(1);
        if byte < 0x80 {
            return (p, false);
        }
    }
    (p, true)
}

use crate::f2::cube::wire::wire_unzig;

#[inline]
fn pck2_decode_keys(
    p: &mut *const u8,
    end: *const u8,
    bad: &mut bool,
    nd: u64,
    has_mult: bool,
    keys: *mut i64,
    max: u32,
) -> u32 {
    let (mut cur, mut cur_bad, mut total, mut k) = (*p, *bad, 0u64, 0i64);
    for j in 0..nd {
        if cur_bad {
            break;
        }
        let (np, v, nb) = wire_get_var(cur, end);
        cur = np;
        cur_bad = nb;
        k = if j == 0 {
            wire_unzig(v)
        } else {
            (k as u64).wrapping_add(v) as i64
        };
        let mult = if has_mult {
            let (mp, mv, mb) = wire_get_var(cur, end);
            cur = mp;
            cur_bad |= mb;
            mv.wrapping_add(1)
        } else {
            1
        };
        let next = total.saturating_add(mult);
        if total < u64::from(max) && !keys.is_null() {
            let count = next.min(u64::from(max)) - total;
            // SAFETY: the output range ends at or before max.
            unsafe { core::slice::from_raw_parts_mut(keys.add(total as usize), count as usize) }
                .fill(k);
        }
        total = next;
    }
    *p = cur;
    *bad = cur_bad;
    total.min(u64::from(u32::MAX)) as u32
}

fn pck2_reset_block(c: &mut CSiftScopePck2Cursor) {
    c.cur_p = c.raw;
    // SAFETY: `c.raw` has at least `c.blk.data_len` readable bytes.
    c.cur_end = unsafe { c.raw.add(c.blk.data_len as usize) };
    c.cur_bad = false;
    c.mem_idx = 0;
    c.cur_mem = c.blk.first_member;
    c.cur_nd = 0;
    c.peek_valid = false;
    c.have_last = false;
    c.have_prev_query = false;
}

fn pck2_load_block(c: &mut CSiftScopePck2Cursor, bidx: u64) -> Result<(), SiftError> {
    if !c.owned.is_null() {
        // SAFETY: `c.owned` came from PG `palloc`.
        unsafe { host_pfree(c.owned.cast::<c_void>()) };
        c.owned = ptr::null_mut();
    }
    let nread = if bidx + 1 < c.h.nblocks { 2u64 } else { 1u64 };
    let mut pair = [CSiftPairBlockV2::default(); 2];
    crate::guard::host_try(|eb| {
        // SAFETY: guarded section read inside `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_bytes_read(
                c.s,
                c.h.blocks_off + bidx * (size_of::<CSiftPairBlockV2>() as u64),
                nread * (size_of::<CSiftPairBlockV2>() as u64),
                pair.as_mut_ptr().cast::<c_void>(),
                eb,
            )
        }
    })?;
    c.blk = pair[0];
    c.has_next_first = nread == 2;
    c.next_first = if nread == 2 { pair[1].first_member } else { 0 };
    c.bidx = bidx;
    let mut owned: *mut u8 = ptr::null_mut();
    let mut view: *const u8 = ptr::null();
    crate::guard::host_try(|eb| {
        // SAFETY: guarded `sift_scope_bytes_view` inside `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_bytes_view(
                c.s,
                c.h.data_off + c.blk.data_off,
                u64::from(c.blk.data_len),
                &mut owned,
                &mut view,
                eb,
            )
        }
    })?;
    c.owned = owned;
    c.raw = view;
    pck2_reset_block(c);
    Ok(())
}

fn pck2_bsearch(
    c: &CSiftScopePck2Cursor,
    mut lo: u64,
    mut hi: u64,
    member: i64,
) -> Result<u64, SiftError> {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut b = CSiftPairBlockV2::default();
        crate::guard::host_try(|eb| {
            // SAFETY: guarded section read inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_bytes_read(
                    c.s,
                    c.h.blocks_off + mid * (size_of::<CSiftPairBlockV2>() as u64),
                    size_of::<CSiftPairBlockV2>() as u64,
                    (&raw mut b).cast::<c_void>(),
                    eb,
                )
            }
        })?;
        if b.first_member <= member {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

#[inline]
fn pck2_lookup_inner(
    c: &mut CSiftScopePck2Cursor,
    member: i64,
    keys: *mut i64,
    max: u32,
) -> Result<u32, SiftError> {
    if !c.valid {
        return Ok(0);
    }
    if c.have_last && c.last_mem == member {
        let mut rp = c.last_val_p;
        let mut rbad = false;
        return Ok(pck2_decode_keys(
            &mut rp,
            c.cur_end,
            &mut rbad,
            c.last_nd,
            (c.blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0,
            keys,
            max,
        ));
    }
    if c.bidx == u64::MAX || member < c.blk.first_member {
        let hi = if c.bidx == u64::MAX {
            c.h.nblocks
        } else {
            c.bidx
        };
        let lo = pck2_bsearch(c, 0, hi, member)?;
        if lo == 0 {
            return Ok(0);
        }
        pck2_load_block(c, lo - 1)?;
    } else if c.has_next_first && member >= c.next_first {
        pck2_load_block(c, c.bidx + 1)?;
        if c.has_next_first && member >= c.next_first {
            let lo = pck2_bsearch(c, c.bidx + 1, c.h.nblocks, member)?;
            pck2_load_block(c, lo - 1)?;
        }
    } else if c.peek_valid && member < c.cur_mem {
        if c.have_prev_query && member >= c.prev_query_mem {
            c.prev_query_mem = member;
            return Ok(0);
        }
        pck2_reset_block(c);
    } else if !c.peek_valid && c.mem_idx > 0 && member <= c.cur_mem {
        pck2_reset_block(c);
    }

    let singleton = (c.blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
    let has_mult = (c.blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
    let (nmembers, cur_end) = (c.blk.nmembers, c.cur_end);
    let (mut cur_p, mut cur_bad) = (c.cur_p, c.cur_bad);
    let (mut mem_idx, mut cur_mem, mut cur_nd, mut peek_valid) =
        (c.mem_idx, c.cur_mem, c.cur_nd, c.peek_valid);
    let mut found_total = 0u32;

    while mem_idx < nmembers && !cur_bad {
        if !peek_valid {
            if mem_idx > 0 {
                let (np, d, nb) = wire_get_var(cur_p, cur_end);
                cur_p = np;
                cur_bad = nb;
                cur_mem = (cur_mem as u64).wrapping_add(d) as i64;
            }
            if singleton {
                cur_nd = 1;
            } else {
                let (np, nd, nb) = wire_get_var(cur_p, cur_end);
                cur_p = np;
                cur_bad |= nb;
                cur_nd = nd;
            }
            peek_valid = true;
            if cur_bad {
                break;
            }
        }
        if cur_mem < member {
            if singleton && !has_mult {
                (cur_p, cur_bad) = wire_skip_var(cur_p, cur_end);
            } else {
                for _ in 0..cur_nd {
                    if cur_bad {
                        break;
                    }
                    (cur_p, cur_bad) = wire_skip_var(cur_p, cur_end);
                    if has_mult && !cur_bad {
                        (cur_p, cur_bad) = wire_skip_var(cur_p, cur_end);
                    }
                }
            }
            mem_idx += 1;
            peek_valid = false;
            continue;
        }
        if cur_mem == member {
            c.have_last = true;
            c.last_mem = member;
            c.last_val_p = cur_p;
            c.last_nd = cur_nd;
            found_total = pck2_decode_keys(
                &mut cur_p,
                cur_end,
                &mut cur_bad,
                cur_nd,
                has_mult,
                keys,
                max,
            );
            mem_idx += 1;
            peek_valid = false;
        }
        break;
    }
    c.mem_idx = mem_idx;
    c.cur_mem = cur_mem;
    c.cur_nd = cur_nd;
    c.peek_valid = peek_valid;
    c.have_prev_query = true;
    c.prev_query_mem = member;
    c.cur_p = cur_p;
    c.cur_bad = cur_bad;
    Ok(found_total)
}

/// Replaces `sift_scope_pck2_cursor_open` (`src/col/f2/scope/route_members.c`).
///
/// # Safety
/// `c` and `err` must be valid pointers; `s` may be null.
pub(crate) unsafe fn sift_rs_f2b_pck2_cursor_open(
    c: *mut CSiftScopePck2Cursor,
    s: *const CSiftScopeSection,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is writable.
        unsafe { ptr::write_bytes(c, 0, 1) };
        // SAFETY: `c` is valid.
        let cur = unsafe { &mut *c };
        cur.s = s;
        cur.bidx = u64::MAX;
        let slen = if s.is_null() {
            0
        } else {
            // SAFETY: `s` is non-null.
            unsafe { (*s).len }
        };
        if slen > 0 {
            let mut ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_f2b_hook_pck2_read_hdr` guards header read in `SIFT_HOST_TRY`.
                unsafe { sift_f2b_hook_pck2_read_hdr(s, &mut cur.h, &mut ok, eb) }
            })?;
            cur.valid = ok && cur.h.nblocks > 0;
        }
        Ok(())
    })
}

/// Replaces `sift_scope_pck2_cursor_close` (`src/col/f2/scope/route_members.c`).
///
/// # Safety
/// `c` must be a valid `SiftScopePck2Cursor *`.
pub(crate) unsafe fn sift_scope_pck2_cursor_close(c: *mut CSiftScopePck2Cursor) {
    if c.is_null() {
        return;
    }
    // SAFETY: `c` is valid and `owned` came from PG `palloc`.
    unsafe {
        if !(*c).owned.is_null() {
            host_pfree((*c).owned.cast::<c_void>());
            (*c).owned = ptr::null_mut();
        }
    }
}

/// Replaces `sift_scope_pck2_cursor_lookup` (`src/col/f2/scope/route_members.c`).
///
/// # Safety
/// `c`, `count_out`, and `err` must be valid; `keys` must hold `max` entries.
pub(crate) unsafe fn sift_rs_f2b_pck2_cursor_lookup(
    c: *mut CSiftScopePck2Cursor,
    member: i64,
    keys: *mut i64,
    max: u32,
    count_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` is a valid mutable `SiftScopePck2Cursor`.
        let cur = unsafe { &mut *c };
        let cnt = pck2_lookup_inner(cur, member, keys, max)?;
        // SAFETY: `count_out` is writable.
        unsafe { *count_out = cnt };
        Ok(())
    })
}

fn copy_slice_to_pg<T: Copy>(src: &[T], min_elems: usize) -> Result<*mut T, SiftError> {
    let n = src.len().max(min_elems);
    let dst = host_palloc(n * size_of::<T>(), false)?.cast::<T>();
    if !src.is_empty() {
        // SAFETY: `dst` was freshly allocated for `n >= src.len()` elements.
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
    }
    Ok(dst)
}

fn read_sec(s: *const CSiftScopeSection, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
    super::section_read_bytes(s, off, dst, false)
}

fn read_u32_le(s: *const CSiftScopeSection, off: u64) -> Result<u32, SiftError> {
    let mut b = [0u8; 4];
    read_sec(s, off, &mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_i64_le(s: *const CSiftScopeSection, off: u64) -> Result<i64, SiftError> {
    let mut b = [0u8; 8];
    read_sec(s, off, &mut b)?;
    Ok(i64::from_le_bytes(b))
}

/// Replaces `sift_scope_route_members_keys` (`src/col/f2/scope/route_members.c`).
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_route_members_keys(
    m: *const c_void,
    members_ptr: *const i64,
    nmembers: u32,
    keys_out: *mut *mut i64,
    nkeys_out: *mut u32,
    multi_out: *mut CSiftScopeMultiKeyList,
    keyless_out: *mut *mut i64,
    nkeyless_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut s_ptr: *const CSiftScopeSection = ptr::null();
        let mut pck2_ptr: *const CSiftScopeSection = ptr::null();
        // SAFETY: extracts `&m->member_keys` and `&m->pair_ckpt_v2`.
        unsafe { sift_f2b_hook_meta_route_secs(m, &mut s_ptr, &mut pck2_ptr) };

        let members = if nmembers == 0 || members_ptr.is_null() {
            &[]
        } else {
            // SAFETY: `members_ptr` holds `nmembers` elements.
            unsafe { slice::from_raw_parts(members_ptr, nmembers as usize) }
        };
        // SAFETY: zero-initialize multi output.
        unsafe { ptr::write_bytes(multi_out, 0, 1) };

        if nmembers == 0 {
            let (kbuf, klbuf) = (
                copy_slice_to_pg::<i64>(&[], 16)?,
                copy_slice_to_pg::<i64>(&[], 1)?,
            );
            // SAFETY: caller provides writable output pointers.
            unsafe {
                (*keys_out, *keyless_out, *nkeys_out, *nkeyless_out) = (kbuf, klbuf, 0, 0);
            }
            return Ok(());
        }

        // SAFETY: `pck2_ptr` is non-null from `meta_route_secs`.
        let use_pck2 = unsafe { (*pck2_ptr).len } > 0;
        let mut pcur = core::mem::MaybeUninit::<CSiftScopePck2Cursor>::zeroed();
        let mut pcur_open = false;

        let mut keys_vec: Vec<i64> = Vec::with_capacity((nmembers as usize).max(16));
        let mut keyless_vec: Vec<i64> = Vec::new();
        let mut multi_offs: Vec<u32> = Vec::new();
        let mut multi_cnts: Vec<u32> = Vec::new();
        let mut multi_keys: Vec<i64> = Vec::new();
        let mut tmp: Vec<i64> = Vec::with_capacity(16);

        let mut all_keyless = false;
        let (mut keys_off, mut fences_off, mut ids_off, mut refs_off, mut over_off) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let (mut h_nentities, mut h_nhome, mut h_nfences, mut h_noverflow) =
            (0u32, 0u32, 0u32, 0u32);

        if use_pck2 {
            crate::guard::host_try(|eb| {
                // SAFETY: initializes `pcur` via `sift_rs_f2b_pck2_cursor_open`.
                unsafe { sift_rs_f2b_pck2_cursor_open(pcur.as_mut_ptr(), pck2_ptr, eb) }
            })?;
            pcur_open = true;
        } else {
            // SAFETY: `s_ptr` is valid.
            let slen = unsafe { (*s_ptr).len };
            if slen < 32 {
                all_keyless = true;
            } else {
                let mut hb = [0u8; 32];
                read_sec(s_ptr, 0, &mut hb)?;
                let magic = u32::from_le_bytes([hb[0], hb[1], hb[2], hb[3]]);
                let ver = u16::from_le_bytes([hb[4], hb[5]]);
                let flags = u16::from_le_bytes([hb[6], hb[7]]);
                h_nentities = u32::from_le_bytes([hb[8], hb[9], hb[10], hb[11]]);
                h_noverflow = u32::from_le_bytes([hb[12], hb[13], hb[14], hb[15]]);
                h_nhome = u32::from_le_bytes([hb[16], hb[17], hb[18], hb[19]]);
                h_nfences = u32::from_le_bytes([hb[20], hb[21], hb[22], hb[23]]);
                let base_len = 32
                    + 8 * u64::from(h_nhome)
                    + 8 * u64::from(h_nfences)
                    + 8 * u64::from(h_nentities)
                    + mroute_pad8(4 * u64::from(h_nentities))
                    + mroute_pad8(4 * u64::from(h_noverflow));
                let allowed = SIFT_ENT_ROUTE_HAS_PARTS | SIFT_ENT_ROUTE_MULT | SIFT_ENT_ROUTE_EXACT;
                let expected_fences =
                    u64::from(h_nentities).div_ceil(u64::from(SIFT_ENT_ROUTE_FENCE));
                let len_ok = if (flags & SIFT_ENT_ROUTE_HAS_PARTS) != 0 {
                    base_len + 16 <= slen
                } else {
                    base_len == slen
                };
                if magic != SIFT_ENT_ROUTE_MAGIC
                    || ver != SIFT_ENT_ROUTE_VER
                    || (flags & !allowed) != 0
                    || h_nentities == 0
                    || u64::from(h_nfences) != expected_fences
                    || !len_ok
                {
                    all_keyless = true;
                } else {
                    keys_off = 32;
                    fences_off = keys_off + 8 * u64::from(h_nhome);
                    ids_off = fences_off + 8 * u64::from(h_nfences);
                    refs_off = ids_off + 8 * u64::from(h_nentities);
                    over_off = refs_off + mroute_pad8(4 * u64::from(h_nentities));
                }
            }
        }

        let mut cur_f = 0u32;
        let mut blk_f = u32::MAX;
        let mut blk_cnt = 0usize;
        let mut blk_ids = [0i64; SIFT_ENT_ROUTE_FENCE as usize];

        if !all_keyless {
            for &mem in members {
                check_interrupts()?;
                tmp.clear();
                if use_pck2 {
                    // SAFETY: `pcur` was initialized above.
                    let cur_ref = unsafe { pcur.assume_init_mut() };
                    tmp.resize(16, 0);
                    let cnt = pck2_lookup_inner(cur_ref, mem, tmp.as_mut_ptr(), 16)?;
                    if cnt == 0 {
                        keyless_vec.push(mem);
                        continue;
                    }
                    if cnt > 16 {
                        tmp.resize(cnt as usize, 0);
                        let _ = pck2_lookup_inner(cur_ref, mem, tmp.as_mut_ptr(), cnt)?;
                    } else {
                        tmp.truncate(cnt as usize);
                    }
                } else {
                    let mut lo = cur_f;
                    let mut hi = h_nfences;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        if read_i64_le(s_ptr, fences_off + u64::from(mid) * 8)? <= mem {
                            lo = mid + 1;
                        } else {
                            hi = mid;
                        }
                    }
                    if lo == 0 {
                        keyless_vec.push(mem);
                        continue;
                    }
                    let f = lo - 1;
                    cur_f = f;
                    if f != blk_f {
                        blk_cnt = SIFT_ENT_ROUTE_FENCE.min(h_nentities - f * SIFT_ENT_ROUTE_FENCE)
                            as usize;
                        let mut raw_ids = vec![0u8; blk_cnt * 8];
                        super::section_read_bytes(
                            s_ptr,
                            ids_off + u64::from(f) * u64::from(SIFT_ENT_ROUTE_FENCE) * 8,
                            &mut raw_ids,
                            false,
                        )?;
                        for idx in 0..blk_cnt {
                            let s = &raw_ids[idx * 8..(idx + 1) * 8];
                            blk_ids[idx] = i64::from_le_bytes(s.try_into().unwrap_or([0; 8]));
                        }
                        blk_f = f;
                    }
                    let Ok(b_lo) = blk_ids[..blk_cnt].binary_search(&mem) else {
                        keyless_vec.push(mem);
                        continue;
                    };
                    let at = f * SIFT_ENT_ROUTE_FENCE + (b_lo as u32);
                    let r = read_u32_le(s_ptr, refs_off + u64::from(at) * 4)?;
                    let (cnt, off) = if (r & SIFT_ENT_ROUTE_MULTI) != 0 {
                        let o = r & !SIFT_ENT_ROUTE_MULTI;
                        if o >= h_noverflow {
                            all_keyless = true;
                            break;
                        }
                        let c = read_u32_le(s_ptr, over_off + u64::from(o) * 4)?;
                        if c == 0 || c > h_noverflow - (o + 1) {
                            all_keyless = true;
                            break;
                        }
                        (c, o + 1)
                    } else {
                        if r >= h_nhome {
                            all_keyless = true;
                            break;
                        }
                        (1u32, 0u32)
                    };
                    for q in 0..cnt {
                        let k = if (r & SIFT_ENT_ROUTE_MULTI) != 0 {
                            let kval = read_u32_le(s_ptr, over_off + u64::from(off + q) * 4)?;
                            if kval >= h_nhome {
                                all_keyless = true;
                                break;
                            }
                            kval
                        } else {
                            r
                        };
                        tmp.push(read_i64_le(s_ptr, keys_off + u64::from(k) * 8)?);
                    }
                    if all_keyless {
                        break;
                    }
                }
                tmp.sort_unstable();
                tmp.dedup();
                if tmp.len() == 1 {
                    keys_vec.push(tmp[0]);
                } else if !tmp.is_empty() {
                    multi_offs.push(multi_keys.len() as u32);
                    multi_cnts.push(tmp.len() as u32);
                    multi_keys.extend_from_slice(&tmp);
                }
            }
        }

        if pcur_open {
            // SAFETY: `pcur` was initialized and needs closing.
            unsafe { sift_scope_pck2_cursor_close(pcur.as_mut_ptr()) };
        }

        if all_keyless {
            let (kbuf, klbuf) = (
                copy_slice_to_pg::<i64>(&[], 16)?,
                copy_slice_to_pg(members, 1)?,
            );
            // SAFETY: caller provides writable output pointers.
            unsafe {
                (*keys_out, *nkeys_out, *keyless_out, *nkeyless_out) = (kbuf, 0, klbuf, nmembers);
            }
            return Ok(());
        }

        keys_vec.sort_unstable();
        keys_vec.dedup();

        let kbuf = copy_slice_to_pg(&keys_vec, 1)?;
        let klbuf = copy_slice_to_pg(&keyless_vec, 1)?;
        // SAFETY: caller provides writable output pointers.
        unsafe {
            *keys_out = kbuf;
            *nkeys_out = keys_vec.len() as u32;
            *keyless_out = klbuf;
            *nkeyless_out = keyless_vec.len() as u32;
        }
        if !multi_offs.is_empty() {
            let obuf = copy_slice_to_pg(&multi_offs, 1)?;
            let cbuf = copy_slice_to_pg(&multi_cnts, 1)?;
            let mkbuf = copy_slice_to_pg(&multi_keys, 1)?;
            // SAFETY: caller provides writable `multi_out`.
            unsafe {
                *multi_out = CSiftScopeMultiKeyList {
                    keys: mkbuf,
                    offs: obuf,
                    cnts: cbuf,
                    nmulti: multi_offs.len() as u32,
                    nkeys: multi_keys.len() as u32,
                    cap_keys: multi_keys.len() as u32,
                    pad: 0,
                };
            }
        }
        Ok(())
    })
}

fn fetch_rmask_one(m: *const c_void, key: i64) -> Result<CSiftScopeReadMask, SiftError> {
    let mut km = CSiftScopeReadMask::default();
    crate::guard::host_try(|eb| {
        // SAFETY: guarded `sift_scope_rmask_members` call inside `SIFT_HOST_TRY`.
        unsafe { sift_f2b_hook_rmask_member_one(m, key, &mut km, eb) }
    })?;
    Ok(km)
}

/// Replaces `sift_scope_member_mask_multi` (`src/col/f2/scope/route_members.c`).
///
/// # Safety
/// `m`, `keys` (`nkeys`), `multi`, `mask`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_member_mask_multi(
    m: *const c_void,
    keys_ptr: *const i64,
    nkeys: u32,
    multi_ptr: *const CSiftScopeMultiKeyList,
    mask_ptr: *mut CSiftScopeReadMask,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `multi_ptr` and `mask_ptr` are valid.
        let (multi, mask) = unsafe { (&*multi_ptr, &mut *mask_ptr) };
        let words = usize::try_from(u64::from(mask.n).div_ceil(64)).unwrap_or(0);
        if multi.nmulti == 0 || words == 0 {
            return Ok(());
        }
        let keys = if nkeys == 0 || keys_ptr.is_null() {
            &[]
        } else {
            // SAFETY: `keys_ptr` holds `nkeys` sorted keys.
            unsafe { slice::from_raw_parts(keys_ptr, nkeys as usize) }
        };
        // SAFETY: `multi.offs`/`multi.cnts` have `multi.nmulti` elements, `multi.keys` has `multi.nkeys`.
        let (offs, cnts, mkeys) = unsafe {
            (
                slice::from_raw_parts(multi.offs, multi.nmulti as usize),
                slice::from_raw_parts(multi.cnts, multi.nmulti as usize),
                slice::from_raw_parts(multi.keys, multi.nkeys as usize),
            )
        };
        // SAFETY: `mask.want` has `words` `u64` words.
        let want = unsafe { slice::from_raw_parts_mut(mask.want, words) };

        let mut uncov: Vec<usize> = Vec::with_capacity(multi.nmulti as usize);
        let mut ukeys: Vec<i64> = Vec::new();
        for j in 0..(multi.nmulti as usize) {
            let mk = &mkeys[offs[j] as usize..(offs[j] + cnts[j]) as usize];
            if mk.iter().any(|k| keys.binary_search(k).is_ok()) {
                continue;
            }
            uncov.push(j);
            ukeys.extend_from_slice(mk);
        }
        if uncov.is_empty() {
            return Ok(());
        }
        ukeys.sort_unstable();
        ukeys.dedup();

        let slab_words = (ukeys.len() as u64).saturating_mul(words as u64);
        if slab_words > (MAX_ALLOC_SIZE / size_of::<u64>()) as u64
            || slab_words.saturating_mul(8) > SIFT_ROUTE_KEY_MASK_CACHE_MAX
        {
            for &j in &uncov {
                check_interrupts()?;
                let mk = &mkeys[offs[j] as usize..(offs[j] + cnts[j]) as usize];
                let tmp = fetch_rmask_one(m, mk[0])?;
                // SAFETY: `tmp.want` has `words` words.
                let tmp_w = unsafe { slice::from_raw_parts_mut(tmp.want, words) };
                for &k in &mk[1..] {
                    let km = match fetch_rmask_one(m, k) {
                        Ok(km) => km,
                        Err(e) => {
                            // SAFETY: frees `tmp.want` before unwinding error.
                            unsafe { host_pfree(tmp.want.cast::<c_void>()) };
                            return Err(e);
                        }
                    };
                    // SAFETY: `km.want` has `words` words.
                    let km_w = unsafe { slice::from_raw_parts(km.want, words) };
                    for w in 0..words {
                        tmp_w[w] &= km_w[w];
                    }
                    // SAFETY: frees PG-allocated `km.want`.
                    unsafe { host_pfree(km.want.cast::<c_void>()) };
                }
                for w in 0..words {
                    want[w] |= tmp_w[w];
                }
                // SAFETY: frees PG-allocated `tmp.want`.
                unsafe { host_pfree(tmp.want.cast::<c_void>()) };
            }
            mask.kept = want.iter().map(|w| u64::from(w.count_ones())).sum();
            return Ok(());
        }

        let mut kmasks = vec![0u64; slab_words as usize];
        for (u, &uk) in ukeys.iter().enumerate() {
            check_interrupts()?;
            let km = fetch_rmask_one(m, uk)?;
            // SAFETY: `km.want` has `words` words.
            let km_w = unsafe { slice::from_raw_parts(km.want, words) };
            kmasks[u * words..(u + 1) * words].copy_from_slice(km_w);
            // SAFETY: frees PG-allocated `km.want`.
            unsafe { host_pfree(km.want.cast::<c_void>()) };
        }
        let mut inter = vec![0u64; words];
        for &j in &uncov {
            let mk = &mkeys[offs[j] as usize..(offs[j] + cnts[j]) as usize];
            let u0 = ukeys.binary_search(&mk[0]).unwrap_or(0);
            inter.copy_from_slice(&kmasks[u0 * words..(u0 + 1) * words]);
            for &k in &mk[1..] {
                let uq = ukeys.binary_search(&k).unwrap_or(0);
                let src = &kmasks[uq * words..(uq + 1) * words];
                for w in 0..words {
                    inter[w] &= src[w];
                }
            }
            for w in 0..words {
                want[w] |= inter[w];
            }
        }
        mask.kept = want.iter().map(|w| u64::from(w.count_ones())).sum();
        Ok(())
    })
}
