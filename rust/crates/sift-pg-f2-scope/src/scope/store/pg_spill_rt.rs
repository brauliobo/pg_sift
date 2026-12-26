//! Pure-Rust spill / LZ4File / handoff / debug1 helpers (split from `pg_leaf.rs`).

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};

use crate::c_host::{
    sift_host_buffile_read_exact, sift_host_buffile_write, sift_host_check_interrupts,
};

use super::pg_leaf::{
    debug1_str, sift_host_current_mcxt, sift_pg_damage_other_data, sift_pg_mcxt_allocated,
    sift_pg_spill_op,
};
use super::spill_handoff::CSiftHandoffReader;

const SIFT_SCOPE_SPILL_PAGE: usize = 64;

use crate::f2::consts::SIFT_SCOPE_SPILL_SLOTS;
use crate::f2::scope::common::SIFT_LZ4F_MAGIC;

#[inline]
const fn lz4_dir_bytes(nblks: u32) -> u64 {
    if nblks == 0 {
        0
    } else {
        (size_of::<u64>() as u64) * ((nblks as u64) + 1) + (nblks as u64)
    }
}

/// Exact C ABI layout of `SiftScopeSpill` (1376 bytes).
#[repr(C)]
pub(crate) struct CSiftScopeSpill {
    pub file: *mut HostBufFile,
    pub mcxt: *mut c_void,
    pub name: *const c_char,
    pub blk: u32,
    pub nslots: u32,
    pub raw_len: u64,
    pub disk_len: u64,
    pub prefix: *mut c_char,
    pub prefix_cap: u64,
    pub owns_prefix: bool,
    pub pad0: [u8; 3],
    pub nblks: u32,
    pub first: u32,
    pub count: u32,
    pub blk_off: [u64; SIFT_SCOPE_SPILL_PAGE + 1],
    pub blk_lz4: [u8; SIFT_SCOPE_SPILL_PAGE],
    pub offsets: *mut HostBufFile,
    pub flags: *mut HostBufFile,
    pub dir_seek: bool,
    pub pad1: [u8; 7],
    pub refills: u64,
    pub wbuf: *mut c_char,
    pub wlen: u32,
    pub need_seek: bool,
    pub pad2: [u8; 3],
    pub rbuf: [*mut c_char; SIFT_SCOPE_SPILL_SLOTS as usize],
    pub rblk: [u32; SIFT_SCOPE_SPILL_SLOTS as usize],
    pub lru: [u64; SIFT_SCOPE_SPILL_SLOTS as usize],
    pub lru_clock: u64,
    pub blks_decompressed: u64,
    pub bytes_decompressed: u64,
}

const _: () = assert!(size_of::<CSiftScopeSpill>() == 1376);

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct Lz4Footer {
    magic: u32,
    nblks: u32,
    raw_len: u64,
    dir_off: u64,
}

/* ---- Spill / LZ4File / Handoff Rust helpers ---- */

pub(crate) unsafe fn sift_f2b_hook_spill_set_prefix(w: *mut c_void, prefix: *const u8, cap: u64) {
    // SAFETY: `w` is a valid `CSiftScopeSpill`.
    unsafe {
        let sp = &mut *w.cast::<CSiftScopeSpill>();
        sp.prefix = prefix.cast::<c_char>().cast_mut();
        sp.prefix_cap = cap;
    }
}

pub(crate) unsafe fn sift_f2b_hook_spill_raw_len(w: *const c_void) -> u64 {
    // SAFETY: `w` is a valid `CSiftScopeSpill`.
    unsafe { (*w.cast::<CSiftScopeSpill>()).raw_len }
}

pub(crate) unsafe fn sift_f2b_hook_handoff_has_offsets(w: *const c_void) -> bool {
    // SAFETY: `w` is a valid `CSiftScopeSpill`.
    unsafe { !(*w.cast::<CSiftScopeSpill>()).offsets.is_null() }
}

pub(crate) unsafe fn sift_f2b_hook_spill_init(
    w: *mut c_void,
    f: *mut HostBufFile,
    mcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_pg_spill_op(op=0)`.
    unsafe { sift_pg_spill_op(w, 0, f, mcxt, 0, ptr::null(), ptr::null_mut(), 0, err) }
}

pub(crate) unsafe fn sift_f2b_hook_spill_append(
    w: *mut c_void,
    bytes: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_pg_spill_op(op=1)`.
    unsafe {
        sift_pg_spill_op(
            w,
            1,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            bytes,
            ptr::null_mut(),
            len,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_spill_read(
    r: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_pg_spill_op(op=5)`.
    unsafe {
        sift_pg_spill_op(
            r,
            5,
            ptr::null_mut(),
            ptr::null_mut(),
            off,
            ptr::null(),
            dst,
            len,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2b_hook_spill_free(w: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: delegates to `sift_pg_spill_op(op=6)`.
    unsafe {
        sift_pg_spill_op(
            w,
            6,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            ptr::null(),
            ptr::null_mut(),
            0,
            err,
        )
    }
}

unsafe fn lz4_write_col(
    w: *mut CSiftScopeSpill,
    spool: *mut HostBufFile,
    buf: *mut u8,
    cap: usize,
    mut left: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !spool.is_null() {
        // SAFETY: positions `spool` at offset 0.
        let st = unsafe {
            sift_pg_spill_op(
                w.cast(),
                4,
                spool,
                ptr::null_mut(),
                0,
                ptr::null(),
                ptr::null_mut(),
                0,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    while left > 0 {
        let n = (left as usize).min(cap);
        // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_host_check_interrupts(err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if !spool.is_null() {
            // SAFETY: reads `n` bytes from `spool`.
            let st = unsafe { sift_host_buffile_read_exact(spool, buf, n, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        // SAFETY: writes `n` bytes to `w->file`.
        let st = unsafe { sift_host_buffile_write((*w).file, buf, n, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        left -= n as u64;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_hook_spill_finish_lz4(
    w_ptr: *mut c_void,
    total_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let w = w_ptr.cast::<CSiftScopeSpill>();
    // SAFETY: seals spill writer.
    let st = unsafe {
        sift_pg_spill_op(
            w_ptr,
            2,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            ptr::null(),
            ptr::null_mut(),
            0,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: `w` is a valid `CSiftScopeSpill`.
    let sp = unsafe { &mut *w };
    if sp.need_seek {
        let dlen = sp.disk_len;
        // SAFETY: seeks spill file to `disk_len`.
        let st = unsafe {
            sift_pg_spill_op(
                w_ptr,
                3,
                ptr::null_mut(),
                ptr::null_mut(),
                dlen,
                ptr::null(),
                ptr::null_mut(),
                0,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    if sp.nblks > 0 {
        let off_bytes = (u64::from(sp.nblks) + 1) * (size_of::<u64>() as u64);
        // SAFETY: writes block offsets column.
        let st = unsafe {
            lz4_write_col(
                w,
                sp.offsets,
                sp.blk_off.as_mut_ptr().cast::<u8>(),
                size_of::<[u64; SIFT_SCOPE_SPILL_PAGE + 1]>(),
                off_bytes,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        // SAFETY: writes block flags column.
        let st = unsafe {
            lz4_write_col(
                w,
                sp.flags,
                sp.blk_lz4.as_mut_ptr(),
                SIFT_SCOPE_SPILL_PAGE,
                u64::from(sp.nblks),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let dir_off = sp.disk_len - sp.disk_len.min(sp.prefix_cap);
    let ft = Lz4Footer {
        magic: SIFT_LZ4F_MAGIC,
        nblks: sp.nblks,
        raw_len: sp.raw_len,
        dir_off,
    };
    // SAFETY: writes 24-byte LZ4 footer.
    let st = unsafe {
        sift_host_buffile_write(
            sp.file,
            (&raw const ft).cast::<u8>(),
            size_of::<Lz4Footer>(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let dir_bytes = lz4_dir_bytes(sp.nblks);
    // SAFETY: `total_out` is writable.
    unsafe { *total_out = ft.dir_off + dir_bytes + (size_of::<Lz4Footer>() as u64) };
    // SAFETY: frees spill buffers.
    unsafe { sift_f2b_hook_spill_free(w_ptr, err) }
}

pub(crate) unsafe fn sift_f2b_hook_spill_open_lz4(
    r_ptr: *mut c_void,
    f: *mut HostBufFile,
    disk_len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes spill reader in current memory context.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    let st = unsafe { sift_f2b_hook_spill_init(r_ptr, f, cur_cx.cast(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let ft_sz = size_of::<Lz4Footer>() as u64;
    if disk_len < ft_sz {
        let msg = format!("lz4file: truncated file ({disk_len} bytes)");
        let cmsg = CString::new(msg).unwrap_or_default();
        // SAFETY: raises `SIFT_DAMAGE_OTHER_DATA` inside `SIFT_HOST_TRY`.
        return unsafe {
            sift_pg_damage_other_data(
                cmsg.as_ptr(),
                c"Retry the scope build and check temporary storage.".as_ptr(),
                err,
            )
        };
    }
    // SAFETY: seeks to footer position.
    let st = unsafe {
        sift_pg_spill_op(
            r_ptr,
            3,
            ptr::null_mut(),
            ptr::null_mut(),
            disk_len - ft_sz,
            ptr::null(),
            ptr::null_mut(),
            0,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut ft = Lz4Footer::default();
    // SAFETY: reads LZ4 footer.
    let st = unsafe {
        sift_host_buffile_read_exact(f, (&raw mut ft).cast::<u8>(), size_of::<Lz4Footer>(), err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let dir_bytes = lz4_dir_bytes(ft.nblks);
    // SAFETY: `r_ptr` is a valid `CSiftScopeSpill`.
    let sp = unsafe { &mut *r_ptr.cast::<CSiftScopeSpill>() };
    let expect_nblks =
        ft.raw_len / u64::from(sp.blk) + u64::from(ft.raw_len % u64::from(sp.blk) != 0);
    if ft.magic != SIFT_LZ4F_MAGIC
        || ft.dir_off > disk_len - ft_sz
        || (disk_len - ft_sz - ft.dir_off) != dir_bytes
        || expect_nblks != u64::from(ft.nblks)
    {
        // SAFETY: raises `SIFT_DAMAGE_OTHER_DATA` inside `SIFT_HOST_TRY`.
        return unsafe {
            sift_pg_damage_other_data(
                c"lz4file: bad footer".as_ptr(),
                c"Retry the scope build and check temporary storage.".as_ptr(),
                err,
            )
        };
    }
    sp.nblks = ft.nblks;
    sp.raw_len = ft.raw_len;
    sp.disk_len = ft.dir_off;
    SiftStatus::Ok
}

/* ---- Debug1 logging helpers (replaces 6 C hooks via single sift_pg_debug1) ---- */

pub(crate) unsafe fn sift_f2b_hook_handoff_log_write(name: *const c_char, w: *const c_void) {
    if cfg!(feature = "testing") {
        // SAFETY: `name` and `w` are valid.
        let (nm, sp) = unsafe {
            (
                CStr::from_ptr(name).to_string_lossy(),
                &*w.cast::<CSiftScopeSpill>(),
            )
        };
        let nblks = sp.nblks + u32::from(sp.wlen != 0);
        debug1_str(&format!(
            "scope handoff write {nm} block {} blocks {nblks} capacity {}",
            sp.blk, SIFT_SCOPE_SPILL_PAGE
        ));
    }
}

pub(crate) unsafe fn sift_f2b_hook_handoff_log_read(
    r: *mut CSiftHandoffReader,
    name: *const c_char,
) {
    #[cfg(feature = "testing")]
    {
        // SAFETY: `r` and `name` are valid.
        let (nm, sp) = unsafe {
            let bytes = CStr::from_ptr(name).to_bytes();
            let n = bytes.len().min((*r).name.len() - 1);
            ptr::copy_nonoverlapping(bytes.as_ptr(), (*r).name.as_mut_ptr().cast::<u8>(), n);
            (*r).name[n] = 0;
            (
                CStr::from_ptr(name).to_string_lossy(),
                &*(*r).lz4.as_ptr().cast::<CSiftScopeSpill>(),
            )
        };
        debug1_str(&format!(
            "scope handoff read {nm} block {} blocks {} capacity {}",
            sp.blk, sp.nblks, SIFT_SCOPE_SPILL_PAGE
        ));
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (r, name);
    }
}

pub(crate) unsafe fn sift_f2b_hook_handoff_log_consumed(r: *const CSiftHandoffReader) {
    #[cfg(feature = "testing")]
    {
        // SAFETY: `r` is valid.
        let (nm, sp) = unsafe {
            (
                CStr::from_ptr((*r).name.as_ptr()).to_string_lossy(),
                &*(*r).lz4.as_ptr().cast::<CSiftScopeSpill>(),
            )
        };
        debug1_str(&format!(
            "scope handoff consumed {nm} {} blocks, {} refills",
            sp.blks_decompressed, sp.refills
        ));
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = r;
    }
}

pub(crate) unsafe fn sift_f2b_hook_log_dirty_chunks(total: u32, dirty: u32, visits: u32) {
    debug1_str(&format!(
        "scope dirty chunks: total={total} dirty={dirty} visits={visits}"
    ));
}

pub(crate) unsafe fn sift_f2b_hook_log_pub_live() {
    if cfg!(feature = "testing") {
        // SAFETY: reads current memory context allocation bytes.
        let live = unsafe { sift_pg_mcxt_allocated(sift_host_current_mcxt().cast()) };
        debug1_str(&format!("scope publication live={live}"));
    }
}

pub(crate) unsafe fn sift_f2b_hook_log_pair_sort(
    rows: u64,
    passes: u32,
    reads: u64,
    writes: u64,
    comparisons: u64,
    is_members: bool,
) {
    let stream = if is_members { "members" } else { "keys" };
    debug1_str(&format!(
        "scope pair sort: rows={rows} passes={passes} read={reads} written={writes} comparisons={comparisons} stream={stream}"
    ));
}
