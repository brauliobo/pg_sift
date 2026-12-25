//! Rust cutover of `src/core/writer.c` (write target run allocation, extent subtraction, stream writer state machine).

pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_r3_host_pfree;
pub(crate) use crate::r3_core_ffi::crt::io_stream::{
    sift_r3_host_extlist_add, sift_r3_host_page_data_ptr, sift_r3_host_page_init_data,
    sift_r3_host_page_set_used, sift_r3_host_sw_call_emit, sift_r3_host_sw_spool_write,
    sift_r3_host_wt_alloc_in_owner, sift_r3_host_wt_bulk_take, sift_r3_host_wt_expect,
    sift_r3_host_wt_get_page, sift_r3_host_wt_index, sift_r3_host_wt_is_bulk,
    sift_r3_host_wt_log_batch, sift_r3_host_wt_put_bulk, sift_r3_host_wt_shared_take,
    sift_r3_host_wt_spare_push, sift_r3_host_wt_spare_take,
};
pub(crate) use crate::r3_core_ffi::crt::misc_host::sift_wait;
use core::ffi::c_void;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::verify::CExtent;
use super::{
    MAX_BLOCK_NUMBER, cstr_or_empty, set_err, sift_r3_host_check_interrupts, sift_r3_host_rel_name,
};
use crate::r3_f1_ws_ffi::scan::check_status;

const RUN_MIN: u32 = 16;
const RUN_MAX: u32 = 1024;
const RUN_BIG: u32 = 8192;
const EXTENT_TARGET: u64 = 256;
pub const SW_BATCH_PAGES: usize = 8;
const SIFT_PT_DATA: u16 = 4;

pub const SIFT_WRITE_BULK: i32 = 0;
pub const SIFT_WRITE_SHARED: i32 = 1;
pub const SIFT_WRITE_INIT: i32 = 2;
pub const SIFT_WRITE_LAYOUT: i32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CExtentList {
    pub ext: *mut CExtent,
    pub n: i32,
    pub cap: i32,
    pub max: i32,
}

pub type CWriteBytesFn = Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>;

#[repr(C)]
#[derive(Debug)]
pub struct CStreamWriter {
    pub wt: *mut c_void,
    pub gen_id: u64,
    pub pos: u64,
    pub page: *mut u8,
    pub local: *mut u8,
    pub local_blk: [u32; SW_BATCH_PAGES],
    pub nlocal: i32,
    pub used: usize,
    pub blk: u32,
    pub run_next: u32,
    pub run_end: u32,
    pub grow: u32,
    pub blocks: u64,
    pub ext: CExtentList,
    pub spool: *mut c_void,
    pub emit: CWriteBytesFn,
    pub emit_arg: *mut c_void,
}

const _: () = assert!(core::mem::size_of::<CStreamWriter>() == 160);

/// Pure interval subtraction `a \ b` on disjoint extent lists (`extents_subtract` from `src/core/writer.c`).
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_extents_subtract(
    wt: *mut c_void,
    a: *mut CExtent,
    na: *mut i32,
    b: *mut CExtent,
    nb: i32,
    out_ptr: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `na` is valid; `a` has `*na` entries and `b` has `nb` entries.
    let (n_a, n_b) = unsafe { ((*na).max(0) as usize, nb.max(0) as usize) };
    let mut va = Vec::with_capacity(n_a);
    for i in 0..n_a {
        // SAFETY: `i < n_a`.
        va.push(unsafe { *a.add(i) });
    }
    let mut vb = Vec::with_capacity(n_b);
    for i in 0..n_b {
        // SAFETY: `i < n_b`.
        vb.push(unsafe { *b.add(i) });
    }
    va.sort_unstable_by_key(|e| e.start);
    vb.sort_unstable_by_key(|e| e.start);

    let mut result = Vec::with_capacity(n_a + n_b);
    let mut j = 0usize;
    for ext in &va {
        let mut s = u64::from(ext.start);
        let e = s + u64::from(ext.nblocks);
        while j < vb.len() && u64::from(vb[j].start) + u64::from(vb[j].nblocks) <= s {
            j += 1;
        }
        let mut k = j;
        while k < vb.len() && u64::from(vb[k].start) < e {
            let bs = u64::from(vb[k].start);
            let be = bs + u64::from(vb[k].nblocks);
            if bs > s {
                result.push(CExtent {
                    start: s as u32,
                    nblocks: (bs - s) as u32,
                });
            }
            s = s.max(be);
            k += 1;
        }
        if s < e {
            result.push(CExtent {
                start: s as u32,
                nblocks: (e - s) as u32,
            });
        }
    }

    let alloc_count = result.len().max(1);
    let mut raw: *mut c_void = core::ptr::null_mut();
    // SAFETY: allocates result in `GetMemoryChunkContext(wt)`.
    st_try!(unsafe {
        sift_r3_host_wt_alloc_in_owner(
            wt,
            alloc_count * core::mem::size_of::<CExtent>(),
            &mut raw,
            err,
        )
    });
    let dst = raw.cast::<CExtent>();
    for (i, &ext) in result.iter().enumerate() {
        // SAFETY: `dst` has capacity `alloc_count`.
        unsafe { *dst.add(i) = ext };
    }
    if !a.is_null() {
        // SAFETY: frees old `a` array.
        unsafe { sift_r3_host_pfree(a.cast::<c_void>()) };
    }
    // SAFETY: `na` and `out_ptr` are writable.
    unsafe {
        *na = result.len() as i32;
        *out_ptr = dst;
    }
    SiftStatus::Ok
}

/// Pure sort + trailing-run trim for `bulk_release_spare`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_bulk_trim_spare(
    spare: *mut CExtent,
    nspare: *mut i32,
    next_blk: *mut u32,
) {
    // SAFETY: `nspare`, `next_blk`, and `spare[0..*nspare)` are valid.
    unsafe {
        let n = (*nspare).max(0) as usize;
        if n == 0 {
            return;
        }
        let slice = core::slice::from_raw_parts_mut(spare, n);
        slice.sort_unstable_by_key(|e| e.start);
        let mut len = n;
        let mut nxt = *next_blk;
        while len > 0 && slice[len - 1].start + slice[len - 1].nblocks == nxt {
            len -= 1;
            nxt = slice[len].start;
        }
        *nspare = len as i32;
        *next_blk = nxt;
    }
}

/// Replaces `sift_nap` from `src/core/writer.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_nap(ms: i64) {
    // SAFETY: `SIFT_WAIT_NAP == 0`.
    unsafe { sift_wait(0, ms) };
}

/// Replaces `sift_sw_tell` from `src/core/writer.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_tell(sw: *const CStreamWriter) -> u64 {
    // SAFETY: `sw` is valid.
    unsafe { (*sw).pos }
}

fn wt_take(
    wt: *mut c_void,
    want: u32,
    min: u32,
    got: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut start = 0u32;
    // SAFETY: checks spare list first.
    if unsafe { sift_r3_host_wt_spare_take(wt, want, min, &mut start, got) } {
        return Ok(start);
    }
    // SAFETY: checks whether write target is BULK/INIT.
    if unsafe { sift_r3_host_wt_is_bulk(wt) } {
        let mut overflow = false;
        // SAFETY: reserves contiguous tail blocks in BULK mode.
        unsafe { sift_r3_host_wt_bulk_take(wt, want, &mut start, &mut overflow) };
        if overflow {
            // SAFETY: reads relation name for error message.
            let name = unsafe { cstr_or_empty(sift_r3_host_rel_name(sift_r3_host_wt_index(wt))) };
            let msg = format!("sift index \"{name}\" cannot grow past {MAX_BLOCK_NUMBER} blocks");
            // SAFETY: populates limit error.
            return Err(unsafe {
                set_err(
                    err,
                    SiftStatus::ErrLimit,
                    &msg,
                    None,
                    Some(
                        "A relation holds at most 32 TB with 8 kB blocks: partition the table so that each index stays below it.",
                    ),
                )
            });
        }
        *got = want;
        return Ok(start);
    }
    // SAFETY: allocates from shared free list / extends relation inside `SIFT_HOST_TRY`.
    check_status(unsafe { sift_r3_host_wt_shared_take(wt, want, min, &mut start, got, err) })?;
    Ok(start)
}

/// Fallible Rust core of `sift_wt_reserve`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_wt_reserve(
    wt: *mut c_void,
    nblocks: u32,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut got = 0u32;
    match wt_take(wt, nblocks, nblocks, &mut got, err) {
        Ok(blk) => {
            // SAFETY: `out_blk` is writable.
            unsafe { *out_blk = blk };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[inline]
fn run_cap(sw: &CStreamWriter) -> u32 {
    let share = ((sw.pos / (SIFT_PAGE_PAYLOAD as u64)) / 16) as u32;
    // SAFETY: reads `wt->expect` and `wt->bulk`.
    let (expect, is_bulk) = unsafe {
        (
            sift_r3_host_wt_expect(sw.wt),
            sift_r3_host_wt_is_bulk(sw.wt),
        )
    };
    if expect == 0 && !is_bulk {
        RUN_BIG.min(RUN_MIN.max(share))
    } else {
        RUN_MAX.max(RUN_BIG.min(share))
    }
}

#[inline]
fn run_min(sw: &CStreamWriter) -> u32 {
    // SAFETY: reads `wt->expect`.
    let expect = unsafe { sift_r3_host_wt_expect(sw.wt) };
    if expect == 0 {
        return RUN_MIN.max(sw.grow / 4);
    }
    if expect < u64::from(RUN_MIN) {
        return if expect > sw.blocks {
            (expect - sw.blocks) as u32
        } else {
            1
        };
    }
    RUN_MIN.max(sw.grow.min((expect / EXTENT_TARGET) as u32))
}

#[inline]
fn run_want(sw: &CStreamWriter, min: u32) -> u32 {
    // SAFETY: reads `wt->expect`.
    let raw_expect = unsafe { sift_r3_host_wt_expect(sw.wt) };
    if raw_expect == 0 {
        return sw.grow;
    }
    let expect = raw_expect + raw_expect / 16 + u64::from(RUN_MIN);
    let rem = if expect > sw.blocks {
        (expect - sw.blocks).min(u64::from(u32::MAX)) as u32
    } else {
        0
    };
    min.max(sw.grow.min(rem))
}

fn sw_log_local(sw: &mut CStreamWriter, err: *mut SiftErrBuf) -> SiftStatus {
    let n = sw.nlocal;
    if n <= 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: logs `n` pages from `sw.local` inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_wt_log_batch(sw.wt, sw.local_blk.as_ptr(), sw.local, n, err) });
    sw.nlocal = 0;
    SiftStatus::Ok
}

fn sw_flush(sw: &mut CStreamWriter, err: *mut SiftErrBuf) -> SiftStatus {
    if sw.page.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: sets `pd_lower` on page.
    unsafe { sift_r3_host_page_set_used(sw.page, sw.used) };
    // SAFETY: checks `wt->bulk`.
    if unsafe { sift_r3_host_wt_is_bulk(sw.wt) } {
        // SAFETY: bulk writes page inside `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_r3_host_wt_put_bulk(sw.wt, sw.blk, sw.page, err) });
    } else {
        if sw.nlocal as usize >= SW_BATCH_PAGES {
            st_try!(sw_log_local(sw, err));
        }
        let idx = sw.nlocal as usize;
        sw.local_blk[idx] = sw.blk;
        sw.nlocal += 1;
        if sw.nlocal as usize == SW_BATCH_PAGES {
            st_try!(sw_log_local(sw, err));
        }
    }
    sw.page = core::ptr::null_mut();
    // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
    unsafe { sift_r3_host_check_interrupts(err) }
}

fn sw_start_page(sw: &mut CStreamWriter, err: *mut SiftErrBuf) -> SiftStatus {
    if sw.run_next == sw.run_end {
        let min = run_min(sw);
        let want = run_want(sw, min);
        let mut got = 0u32;
        let start = match wt_take(sw.wt, want, min, &mut got, err) {
            Ok(b) => b,
            Err(st) => return st,
        };
        sw.run_next = start;
        sw.run_end = start + got;
        sw.blocks += u64::from(got);
        sw.grow = (sw.grow * 2).min(run_cap(sw));
    }
    sw.blk = sw.run_next;
    sw.run_next += 1;
    // SAFETY: extends `sw.ext` inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_extlist_add(&raw mut sw.ext, sw.blk, err) });
    let local_slot = if sw.local.is_null() {
        core::ptr::null_mut()
    } else {
        // SAFETY: `nlocal < SW_BATCH_PAGES` and each block is `8192` bytes.
        unsafe { sw.local.add((sw.nlocal as usize) * 8192) }
    };
    let mut page: *mut u8 = core::ptr::null_mut();
    // SAFETY: acquires page buffer inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_wt_get_page(sw.wt, local_slot, &mut page, err) });
    sw.page = page;
    // SAFETY: initializes `SIFT_PT_DATA` page header.
    unsafe { sift_r3_host_page_init_data(sw.page, SIFT_PT_DATA, sw.gen_id) };
    sw.used = 0;
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_sw_write`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_sw_write(
    sw_ptr: *mut CStreamWriter,
    data: *const c_void,
    mut len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sw_ptr` is valid.
    let sw = unsafe { &mut *sw_ptr };
    if let Some(emit_fn) = sw.emit {
        // SAFETY: invokes emit callback inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_host_sw_call_emit(Some(emit_fn), sw.emit_arg, data, len, err) };
        if st == SiftStatus::Ok {
            sw.pos += len as u64;
        }
        return st;
    }
    if !sw.spool.is_null() {
        // SAFETY: writes to spool inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_host_sw_spool_write(sw.spool, data, len, err) };
        if st == SiftStatus::Ok {
            sw.pos += len as u64;
        }
        return st;
    }
    let mut p = data.cast::<u8>();
    while len > 0 {
        if sw.page.is_null() || sw.used == SIFT_PAGE_PAYLOAD {
            st_try!(sw_flush(sw, err));
            st_try!(sw_start_page(sw, err));
        }
        let n = len.min(SIFT_PAGE_PAYLOAD - sw.used);
        // SAFETY: copies `n` payload bytes into page data area.
        unsafe {
            let dst = sift_r3_host_page_data_ptr(sw.page).add(sw.used);
            core::ptr::copy_nonoverlapping(p, dst, n);
            p = p.add(n);
        }
        sw.used += n;
        sw.pos += n as u64;
        len -= n;
    }
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_sw_finish`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_sw_finish(
    sw_ptr: *mut CStreamWriter,
    out_nextents: *mut i32,
    out_ext: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sw_ptr` is valid.
    let sw = unsafe { &mut *sw_ptr };
    st_try!(sw_flush(sw, err));
    if sw.nlocal > 0 {
        st_try!(sw_log_local(sw, err));
    }
    let rem = sw.run_end - sw.run_next;
    if rem > 0 {
        // SAFETY: returns unused tail of run to `wt->spare`.
        st_try!(unsafe { sift_r3_host_wt_spare_push(sw.wt, sw.run_next, rem, err) });
    }
    sw.run_next = sw.run_end;
    // SAFETY: `out_nextents` and `out_ext` are writable.
    unsafe {
        *out_nextents = sw.ext.n;
        *out_ext = sw.ext.ext;
    }
    SiftStatus::Ok
}
