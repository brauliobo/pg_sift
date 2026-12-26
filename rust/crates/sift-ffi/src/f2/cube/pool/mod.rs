//! Live Rust replacement for `src/col/f2/cube/pool.c`.
//!
//! Hybrid inline-or-LZ4/ZSTD-compressed-BufFile byte pools (`SiftScopePool`),
//! zero-copy borrowed section references, and bounded external merge sort
//! (`SiftScopeSort`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::{
    sift_host_buffile_create_temp, sift_host_buffile_read_exact, sift_host_buffile_write,
    sift_host_check_interrupts,
};
use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_SCOPE_POOL_BLK, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS,
    SiftScopePoolBudgetC, SiftScopePoolC, SiftScopePoolRefC, SiftScopeSectionC, SiftScopeSortC,
    SiftScopeSpillC, StringInfoDataC, sift_f2a_buffile_close_slot,
    sift_f2a_buffile_close_unwind_slot, sift_f2a_bytes_read, sift_f2a_bytes_view,
    sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_switch, sift_f2a_phase_visit_pool,
    sift_f2a_pool_dir_transition_log, sift_f2a_scpool_read_fn, sift_f2a_sec_call_read,
    sift_f2a_spill_append, sift_f2a_spill_copy_block, sift_f2a_spill_free, sift_f2a_spill_init_blk,
    sift_f2a_spill_read, sift_f2a_spill_seal, sift_f2a_spill_seek, sift_f2a_temp_file_limit,
};
use crate::f2::cube::wire::si_append;
use crate::f2::cube::{
    palloc, palloc_in, pfree, regrow_in, repalloc_or_alloc, set_err, set_err_hint,
};

pub(crate) mod sort;

pub(crate) use sort::{
    sift_rs_f2a_scope_sections_equal, sift_rs_f2a_scpool_append_section, sift_rs_f2a_scpool_read,
    sift_rs_f2a_scpool_seal, sift_rs_f2a_scsort_finish, sift_rs_f2a_scsort_put, sift_scpool_close,
    sift_scpool_close_unwind, sift_scpool_find_source, sift_scpool_same_source,
    sift_scpool_section, sift_scsort_close, sift_scsort_init,
};

use sift_abi::pg::BLCKSZ;

#[inline]
const fn spill_room(limit: u64) -> u64 {
    limit.saturating_sub(BLCKSZ as u64)
}

/// C-ABI export for `sift_scpool_read_slots`.
pub extern "C" fn sift_scpool_read_slots(limit: u64, blk: u32) -> u32 {
    let blks = spill_room(limit) / u64::from(blk);
    let usable = blks.saturating_sub(1);
    u64::from(SIFT_SCOPE_SPILL_SLOTS).min(usable) as u32
}

fn pool_next_cap(buf: &StringInfoDataC, len: u64) -> u64 {
    let need = (buf.len as u64) + len + 1;
    let cap = (buf.maxlen.max(1024)) as u64;
    let max_alloc = PG_MAX_ALLOC_SIZE as u64;
    if need <= cap {
        return cap;
    }
    if need >= max_alloc {
        return max_alloc;
    }
    let ratio = (need - 1) / cap;
    let shift = 64 - ratio.leading_zeros();
    if shift >= 30 || cap > (max_alloc >> shift) {
        return max_alloc;
    }
    cap << shift
}

unsafe fn pool_budget_live(budget: &SiftScopePoolBudgetC) -> u64 {
    let live = if !budget.live_cx.is_null() {
        // SAFETY: queries allocated bytes of `budget.live_cx`.
        unsafe { sift_f2a_mcxt_mem_allocated(budget.live_cx.cast::<HostMemCtx>(), true) as u64 }
    } else {
        0
    };
    budget.used.max(live)
}

unsafe fn pool_budget_charge(p: &mut SiftScopePoolC, want_cap: u64) -> bool {
    if p.shared.is_null() || want_cap <= p.shared_held {
        return true;
    }
    // SAFETY: `p.shared` is non-null.
    let shared = unsafe { &mut *p.shared };
    let delta = want_cap - p.shared_held;
    // SAFETY: queries live budget usage.
    let cur = unsafe { pool_budget_live(shared) };
    if delta > shared.limit || cur > shared.limit - delta {
        return false;
    }
    shared.used += delta;
    p.shared_held += delta;
    if cur + delta > shared.peak {
        shared.peak = cur + delta;
    }
    true
}

unsafe fn pool_budget_release(p: &mut SiftScopePoolC) {
    if !p.shared.is_null() && p.shared_held > 0 {
        // SAFETY: `p.shared` is non-null.
        let shared = unsafe { &mut *p.shared };
        shared.used -= shared.used.min(p.shared_held);
        p.shared_held = 0;
    }
}

unsafe fn pool_fit_spill(p: &mut SiftScopePoolC) {
    let mut room = spill_room(p.limit);
    if p.spill.blk >= SIFT_SCOPE_SPILL_BLK && !p.shared.is_null() {
        // SAFETY: `p.shared` is non-null.
        let slim = unsafe { (*p.shared).limit };
        if slim / 24 > room {
            room = (slim / 24).min(48 * 1024);
        }
    }
    if !p.shared.is_null() {
        // SAFETY: `p.shared` is non-null.
        let shared = unsafe { &*p.shared };
        // SAFETY: reads live budget.
        let live = unsafe { pool_budget_live(shared) };
        if live + u64::from(p.spill.blk).min(room.max(BLCKSZ as u64)) + BLCKSZ as u64 > shared.limit
        {
            room = room.min(32 * 1024);
        }
    }
    p.spill.blk = u64::from(p.spill.blk).min(room.max(BLCKSZ as u64)) as u32;
    let rslots = sift_scpool_read_slots(p.limit, p.spill.blk);
    p.spill.nslots = p.spill.nslots.min(rslots).max(1);
}

unsafe fn pool_write(
    p: &mut SiftScopePoolC,
    data: *const c_char,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pool(1) };
    if p.spill.blk == 0 {
        // SAFETY: writes directly to spill BufFile.
        let st = unsafe {
            sift_host_buffile_write(
                p.spill.file.cast::<HostBufFile>(),
                data.cast::<u8>(),
                len as usize,
                err,
            )
        };
        if st.is_ok() {
            p.spill.disk_len += len;
        }
        st
    } else {
        // SAFETY: appends to compressed block spill.
        unsafe { sift_f2a_spill_append(&mut p.spill, data.cast::<c_void>(), len, err) }
    }
}

/// FFI entrypoint for `sift_scpool_init_blk`.
///
/// # Safety
/// `p` and `mcxt` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_init_blk(
    p: *mut SiftScopePoolC,
    mcxt: *mut HostMemCtx,
    limit: u64,
    blk: u32,
    nslots: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `mcxt`, zeroes `p`, initializes spill & StringInfo.
    let old = unsafe { sift_f2a_mcxt_switch(mcxt) };
    // SAFETY: `p` is valid.
    let pr = unsafe {
        ptr::write_bytes(p, 0, 1);
        &mut *p
    };
    pr.mcxt = mcxt;
    pr.limit = limit;
    // SAFETY: initializes embedded spill metadata.
    unsafe {
        sift_f2a_spill_init_blk(&mut pr.spill, mcxt, c"scope pool".as_ptr(), blk, nslots);
    }
    // SAFETY: allocates 1024-byte StringInfo buffer in `mcxt`.
    let data = unsafe { palloc(1024, false) }.cast::<c_char>();
    if !data.is_null() {
        // SAFETY: NUL-terminates empty buffer.
        unsafe { *data = 0 };
    }
    pr.bytes = StringInfoDataC {
        data,
        len: 0,
        maxlen: 1024,
        cursor: 0,
    };
    // SAFETY: restores memory context.
    unsafe { sift_f2a_mcxt_switch(old) };
    let _ = err;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scpool_init`.
///
/// # Safety
/// `p` and `mcxt` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_init(
    p: *mut SiftScopePoolC,
    mcxt: *mut HostMemCtx,
    limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_f2a_scpool_init_blk`.
    unsafe {
        sift_rs_f2a_scpool_init_blk(
            p,
            mcxt,
            limit,
            SIFT_SCOPE_POOL_BLK,
            SIFT_SCOPE_SPILL_SLOTS,
            err,
        )
    }
}

/// FFI entrypoint for `sift_scpool_init_entries`.
///
/// # Safety
/// `p` and `parent` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_init_entries(
    p: *mut SiftScopePoolC,
    parent: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pool(0) };
    let cap = (SIFT_SCOPE_POOL_BLK * 3 / 4) as i32;
    // SAFETY: allocates inline buffer in `parent`.
    let data = unsafe { palloc_in(parent, cap as usize, false) }.cast::<c_char>();
    if data.is_null() {
        return set_err(err, SiftStatus::ErrOom, "out of memory");
    }
    // SAFETY: initializes `p` fields.
    unsafe {
        ptr::write_bytes(p, 0, 1);
        let pr = &mut *p;
        pr.mcxt = parent;
        pr.limit = (cap - 1) as u64;
        pr.spill.name = c"scope slice directory".as_ptr();
        *data = 0;
        pr.bytes = StringInfoDataC {
            data,
            len: 0,
            maxlen: cap,
            cursor: 0,
        };
    }
    SiftStatus::Ok
}

/// C-ABI export for `sift_scpool_attach_budget`.
///
/// # Safety
/// `p` must be valid; `budget` may be null.
pub(crate) unsafe extern "C" fn sift_scpool_attach_budget(
    p: *mut SiftScopePoolC,
    budget: *mut SiftScopePoolBudgetC,
) {
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    // SAFETY: releases any previously held budget.
    unsafe { pool_budget_release(pr) };
    pr.shared = budget;
    if !budget.is_null() && !pr.bytes.data.is_null() && pr.bytes.maxlen > 0 {
        let init = pr.bytes.maxlen as u64;
        pr.shared_held = init;
        // SAFETY: `budget` is non-null.
        let br = unsafe { &mut *budget };
        br.used += init;
        if br.used > br.peak {
            br.peak = br.used;
        }
    }
}

/// FFI entrypoint for `sift_scpool_append`.
///
/// # Safety
/// `p` and `data` (for `len` bytes) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_append(
    p: *mut SiftScopePoolC,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    if pr.spill.file.is_null() {
        let over_own = len > pr.limit || pr.owned_len > pr.limit - len;
        let mut want_cap = if over_own {
            0
        } else {
            pool_next_cap(&pr.bytes, len)
        };
        // SAFETY: checks shared budget.
        let mut over_shared = !over_own && !unsafe { pool_budget_charge(pr, want_cap) };
        // SAFETY: reads PG `temp_file_limit`.
        let tfl = unsafe { sift_f2a_temp_file_limit() };

        if over_shared && tfl == 0 && !pr.shared.is_null() {
            // SAFETY: `pr.shared` is non-null.
            let shared = unsafe { &*pr.shared };
            let need = (pr.bytes.len as u64) + len + 1;
            // SAFETY: reads live usage.
            let cur = unsafe { pool_budget_live(shared) };
            let max_cap = if cur < shared.limit {
                (PG_MAX_ALLOC_SIZE as u64).min(pr.shared_held + (shared.limit - cur))
            } else {
                pr.shared_held
            };
            if need <= max_cap {
                let step = (pr.bytes.maxlen as u64).max(BLCKSZ as u64) / 4;
                let grow = need.max((pr.bytes.maxlen as u64) + step.max(BLCKSZ as u64));
                want_cap = max_cap.min(grow);
                // SAFETY: retries budget charge.
                if unsafe { pool_budget_charge(pr, want_cap) } {
                    // SAFETY: grows `pr.bytes.data` in `pr.mcxt`.
                    let old = unsafe { sift_f2a_mcxt_switch(pr.mcxt) };
                    // SAFETY: reallocates buffer.
                    pr.bytes.data = unsafe {
                        repalloc_or_alloc(pr.bytes.data.cast::<c_void>(), want_cap as usize)
                    }
                    .cast::<c_char>();
                    pr.bytes.maxlen = want_cap as i32;
                    // SAFETY: restores context.
                    unsafe { sift_f2a_mcxt_switch(old) };
                    over_shared = false;
                }
            }
        }

        if over_own || over_shared {
            if tfl == 0 {
                let (need, lim) = if over_shared {
                    // SAFETY: `pr.shared` is non-null when `over_shared`.
                    let shared = unsafe { &*pr.shared };
                    // SAFETY: reads live usage.
                    let cur = unsafe { pool_budget_live(shared) };
                    (cur + want_cap.saturating_sub(pr.shared_held), shared.limit)
                } else {
                    (pr.owned_len + len, pr.limit)
                };
                let name = if pr.spill.name.is_null() {
                    "scope pool"
                } else {
                    // SAFETY: `pr.spill.name` is a static NUL-terminated C string.
                    unsafe { core::ffi::CStr::from_ptr(pr.spill.name) }
                        .to_str()
                        .unwrap_or("scope pool")
                };
                let msg = format!(
                    "scope build pool \"{name}\" needs {need} bytes, more than its {lim}-byte memory budget with temp_file_limit = 0"
                );
                return set_err_hint(
                    err,
                    SiftStatus::ErrLimit,
                    &msg,
                    "Raise maintenance_work_mem or temp_file_limit.",
                );
            }
            // SAFETY: switches to `pr.mcxt` to create spill BufFile.
            let old = unsafe { sift_f2a_mcxt_switch(pr.mcxt) };
            let mut f: *mut HostBufFile = ptr::null_mut();
            // SAFETY: creates temp BufFile.
            let st = unsafe { sift_host_buffile_create_temp(false, &mut f, err) };
            if !st.is_ok() {
                // SAFETY: restores context.
                unsafe { sift_f2a_mcxt_switch(old) };
                return st;
            }
            pr.spill.file = f.cast::<c_void>();
            if pr.spill.blk == 0 {
                // SAFETY: optional SIFT_TESTING debug1 log.
                unsafe { sift_f2a_pool_dir_transition_log(pr) };
            }
            let keep_prefix = pr.spill.blk != 0 && {
                // SAFETY: tunes spill block size & slots.
                unsafe { pool_fit_spill(pr) };
                !over_shared
                    && (pr.shared.is_null() || {
                        // SAFETY: `pr.shared` is non-null.
                        let shared = unsafe { &*pr.shared };
                        // SAFETY: checks prefix budget fit.
                        let live = unsafe { pool_budget_live(shared) };
                        live + u64::from(pr.spill.blk) + BLCKSZ as u64 <= shared.limit
                    })
            };
            // The write below may never return, and teardown must then find one owner of the buffer.
            let inline = core::mem::take(&mut pr.bytes);
            if keep_prefix {
                pr.spill.prefix = inline.data;
                pr.spill.prefix_cap = pr.limit.min(inline.maxlen as u64);
                pr.spill.owns_prefix = true;
            }
            let mut st_w = SiftStatus::Ok;
            if inline.len > 0 {
                // SAFETY: flushes inline bytes to spill.
                st_w = unsafe { pool_write(pr, inline.data, inline.len as u64, err) };
            }
            if !keep_prefix {
                // SAFETY: frees the inline buffer, which the spill never owned.
                unsafe { pfree(inline.data.cast::<c_void>()) };
            }
            if !pr.spill.owns_prefix {
                // SAFETY: releases the shared budget of the freed buffer.
                unsafe { pool_budget_release(pr) };
            }
            // SAFETY: restores context.
            unsafe { sift_f2a_mcxt_switch(old) };
            crate::try_status!(st_w);
        }
    }

    if !pr.spill.file.is_null() {
        // SAFETY: writes data to spill file.
        crate::try_status!(unsafe { pool_write(pr, data.cast::<c_char>(), len, err) });
    } else {
        // SAFETY: `data` spans `len` bytes.
        let sl = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), len as usize) };
        // SAFETY: appends binary bytes to `pr.bytes`.
        crate::try_status!(unsafe {
            si_append(ptr::from_mut(&mut pr.bytes).cast::<c_void>(), sl, err)
        });
        if !pr.shared.is_null() && (pr.bytes.maxlen as u64) < pr.shared_held {
            let refund = pr.shared_held - (pr.bytes.maxlen as u64);
            // SAFETY: `pr.shared` is non-null.
            let shared = unsafe { &mut *pr.shared };
            shared.used -= shared.used.min(refund);
            pr.shared_held -= refund;
        }
    }
    pr.len += len;
    pr.owned_len += len;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scpool_copy_blocks`.
///
/// # Safety
/// `p`, `src`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_copy_blocks(
    p: *mut SiftScopePoolC,
    src: *mut SiftScopeSpillC,
    mut off: u64,
    mut len: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `p`, `src`.
    let (pr, sr) = unsafe {
        sift_f2a_phase_visit_pool(2);
        *ok_out = false;
        (&mut *p, &mut *src)
    };
    let blk = u64::from(sr.blk);
    if sr.file.is_null()
        || blk == 0
        || len < blk
        || !off.is_multiple_of(blk)
        || !pr.owned_len.is_multiple_of(blk)
        || (pr.spill.file.is_null() && pr.owned_len + len <= pr.limit)
    {
        return SiftStatus::Ok;
    }
    if pr.spill.file.is_null() {
        pr.spill.blk = sr.blk;
        let scaled = SIFT_SCOPE_SPILL_SLOTS * SIFT_SCOPE_POOL_BLK / sr.blk;
        pr.spill.nslots = scaled.clamp(1, SIFT_SCOPE_SPILL_SLOTS);
        // SAFETY: tunes destination spill settings.
        unsafe { pool_fit_spill(pr) };
    }
    if pr.spill.blk != sr.blk {
        return SiftStatus::Ok;
    }
    // SAFETY: switches into `pr.mcxt` and allocates block buffer.
    let old = unsafe { sift_f2a_mcxt_switch(pr.mcxt) };
    // SAFETY: allocates `blk` bytes.
    let buf = unsafe { palloc(blk as usize, false) }.cast::<c_char>();
    let mut status = SiftStatus::Ok;
    while len > 0 {
        let take = len.min(blk);
        // SAFETY: checks interrupts.
        status = unsafe { sift_host_check_interrupts(err) };
        if !status.is_ok() {
            break;
        }
        if !pr.spill.file.is_null() && take == blk {
            let b = (off / blk) as u32;
            // SAFETY: raw-copies one compressed spill block without recompressing.
            status = unsafe {
                sift_f2a_spill_copy_block(&mut pr.spill, sr, b, buf.cast::<c_void>(), err)
            };
            if !status.is_ok() {
                break;
            }
            pr.owned_len += blk;
            pr.len += blk;
        } else {
            // SAFETY: reads uncompressed slice from `sr` and appends to `pr`.
            status = unsafe { sift_f2a_spill_read(sr, off, take, buf.cast::<c_void>(), err) };
            if !status.is_ok() {
                break;
            }
            // SAFETY: appends slice to `p`.
            status = unsafe { sift_rs_f2a_scpool_append(p, buf.cast::<c_void>(), take, err) };
            if !status.is_ok() {
                break;
            }
        }
        off += take;
        len -= take;
    }
    // SAFETY: frees scratch buffer and restores context.
    unsafe {
        pfree(buf.cast::<c_void>());
        sift_f2a_mcxt_switch(old);
    }
    if status.is_ok() {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
    }
    status
}

fn next_pool_ref(p: &SiftScopePoolC, off: u64) -> u32 {
    let mut lo = 0u32;
    let mut hi = p.nrefs;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < p.nrefs`.
        let r = unsafe { &*p.refs.add(mid as usize) };
        if r.off + r.len <= off {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

unsafe fn append_ref(
    p: &mut SiftScopePoolC,
    source: SiftScopeSectionC,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if p.nrefs > 0 {
        // SAFETY: `p.nrefs - 1 < p.cap_refs`.
        let prev = unsafe { &mut *p.refs.add((p.nrefs - 1) as usize) };
        if prev.off + prev.len == p.len && prev.source.off + prev.len == source.off {
            prev.len += len;
            p.len += len;
            return SiftStatus::Ok;
        }
    }
    if p.nrefs == p.cap_refs {
        let cap = (p.cap_refs * 2).max(16);
        if (cap as usize) > PG_MAX_ALLOC_SIZE / size_of::<SiftScopePoolRefC>() {
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                "scope pool reference index exceeds memory limit",
                "Use fewer scope keys or partitions per summary build.",
            );
        }
        // SAFETY: grows `p.refs` in `p.mcxt`.
        p.refs = unsafe {
            regrow_in(
                p.mcxt,
                p.refs.cast::<c_void>(),
                (cap as usize) * size_of::<SiftScopePoolRefC>(),
            )
        }
        .cast::<SiftScopePoolRefC>();
        p.cap_refs = cap;
    }
    // SAFETY: `p.nrefs < p.cap_refs`.
    unsafe {
        *p.refs.add(p.nrefs as usize) = SiftScopePoolRefC {
            off: p.len,
            len,
            owned_off: p.owned_len,
            source,
        };
    }
    p.nrefs += 1;
    p.len += len;
    SiftStatus::Ok
}

#[inline]
fn bytes_check(s: &SiftScopeSectionC, off: u64, len: u64, err: *mut SiftErrBuf) -> SiftStatus {
    if off <= s.len && len <= s.len - off {
        SiftStatus::Ok
    } else {
        set_err(
            err,
            SiftStatus::ErrCorruptOtherData,
            "corrupt scope object: section byte range exceeds section length",
        )
    }
}

/// FFI entrypoint for `sift_scpool_borrow`.
///
/// # Safety
/// `arg`, `s`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_borrow(
    arg: *mut c_void,
    s: *const SiftScopeSectionC,
    mut off: u64,
    mut len: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg`, `s`, `ok_out` are valid.
    let (p, sr) = unsafe {
        *ok_out = false;
        (&mut *arg.cast::<SiftScopePoolC>(), &*s)
    };
    if p.borrow_source.is_null() || !sr.p.is_null() || len == 0 {
        return SiftStatus::Ok;
    }
    if sr.arg.cast_const() == p.borrow_source {
        crate::try_status!(bytes_check(sr, off, len, err));
        let mut source = *sr;
        source.off += off;
        // SAFETY: appends borrowed ref.
        let st = unsafe { append_ref(p, source, len, err) };
        if st.is_ok() {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = true };
        }
        return st;
    }
    // SAFETY: returns the static `sift_scpool_read` C callback pointer.
    let read_fn = unsafe { sift_f2a_scpool_read_fn() };
    if sr.read != read_fn {
        return SiftStatus::Ok;
    }
    // SAFETY: `sr.arg` points to a `SiftScopePoolC` when `sr.read == sift_scpool_read`.
    let from = unsafe { &*sr.arg.cast::<SiftScopePoolC>() };
    if from.borrow_source != p.borrow_source || from.nrefs == 0 {
        return SiftStatus::Ok;
    }
    crate::try_status!(bytes_check(sr, off, len, err));
    off += sr.off;
    let mut i = next_pool_ref(from, off);
    while len > 0 {
        let r = if i < from.nrefs {
            // SAFETY: `i < from.nrefs`.
            Some(unsafe { &*from.refs.add(i as usize) })
        } else {
            None
        };
        let take = match r {
            Some(rr) if off >= rr.off => {
                let take = len.min(rr.off + rr.len - off);
                let mut source = rr.source;
                source.off += off - rr.off;
                // SAFETY: re-borrows ref from `from`.
                crate::try_status!(unsafe { append_ref(p, source, take, err) });
                i += 1;
                take
            }
            _ => {
                let take = match r {
                    Some(rr) => len.min(rr.off - off),
                    None => len,
                };
                let owned = SiftScopeSectionC {
                    p: ptr::null(),
                    len: from.len,
                    off: 0,
                    read: read_fn,
                    arg: sr.arg,
                };
                // SAFETY: copies owned range or gap before `rr` from `from`.
                crate::try_status!(unsafe {
                    sift_rs_f2a_scpool_append_section(p, &owned, off, take, err)
                });
                take
            }
        };
        off += take;
        len -= take;
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}
