//! Portable C-ABI FFI runtime for `src/core/stream.c`, backed by
//! `#![forbid(unsafe_code)]` `sift_col_am::spool` and `core_runtime::spool_ffi`.

#[cfg(feature = "host-pg")]
use core::ffi::c_char;
use core::ffi::c_void;
use core::fmt::Write as _;
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_col_am::spool::{stream_align_step, stream_narrow_u64_to_u32};

use crate::abi::consts::{SEEK_SET, SIFT_PAGE_DATA_OFFSET, SIFT_PT_SEGHEADER};
use crate::c::{sift_host_buffile_read_exact, sift_host_buffile_seek};
use crate::runtime::arena::{StackFmt, sift_util_raise};
use crate::runtime::spool::{sift_spool_close, sift_spool_len, spool_read_try, spool_rewind_try};

const SPOOL_CHUNK: usize = 65536;
use crate::abi::consts::SIFT_SIMD_ALIGN;
const SIFT_EXTENT_SIZE: usize = 8;
const SIFT_SEGHDR_EXTENTS_OFF: usize = 132;
const SIFT_SEGHDR_NEXTENTS_OFF: usize = 128;
const PG_PD_LOWER_OFF: usize = 12;

use crate::common::AlignedPage;

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    fn sift_util_embed_stream_op(
        op: core::ffi::c_int,
        target: *mut sift_abi::PgNode,
        buf: *const u8,
        len: usize,
        u_io: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
fn page_init_seghdr(page: &mut AlignedPage, gen_id: u64) {
    let ptr = page.0.as_mut_ptr();
    #[cfg(feature = "host-pg")]
    // SAFETY: initializes `SIFT_PT_SEGHEADER` page header on 8 KiB buffer.
    unsafe {
        crate::crt::host::pg_syms::sift_page_init_data(ptr.cast(), SIFT_PT_SEGHEADER, gen_id);
    }
    #[cfg(not(feature = "host-pg"))]
    // SAFETY: initializes `SIFT_PT_SEGHEADER` page header via embedded host leaf.
    unsafe {
        let mut g = gen_id;
        let _ = sift_util_embed_stream_op(
            2,
            ptr.cast(),
            ptr::null(),
            usize::from(SIFT_PT_SEGHEADER),
            &mut g,
            ptr::null_mut(),
        );
    }
}

#[inline]
fn sw_tell(sw: &sift_pg_base::abi::engine::CStreamWriter) -> u64 {
    #[cfg(feature = "host-pg")]
    // SAFETY: reads `sw->pos` directly in Rust.
    unsafe {
        crate::crt::writer::sift_sw_tell(sw)
    }
    #[cfg(not(feature = "host-pg"))]
    // SAFETY: reads `sw->pos` via embedded host leaf.
    unsafe {
        let mut pos = 0u64;
        let _ = sift_util_embed_stream_op(3, crate::ffi_ptr(sw), ptr::null(), 0, &mut pos, ptr::null_mut());
        pos
    }
}

#[inline]
fn sw_write_try(sw: &mut sift_pg_base::abi::engine::CStreamWriter, data: &[u8]) -> Result<(), sift_host::SiftError> {
    crate::guard::call_host(|eb| unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::crt::writer::sift_rs_r3_sw_write(sw, data.as_ptr(), data.len(), eb)
        }
        #[cfg(not(feature = "host-pg"))]
        {
            sift_util_embed_stream_op(1, ptr::from_mut(sw).cast(), data.as_ptr(), data.len(), ptr::null_mut(), eb)
        }
    })
}

#[inline]
fn wt_write_page_impl(wt: &mut sift_abi::HostWriteTarget, page: &mut AlignedPage) -> Result<u32, sift_host::SiftError> {
    let ptr = page.0.as_mut_ptr();
    #[cfg(feature = "host-pg")]
    return unsafe { crate::crt::host::io_stream::wt_write_page_try(wt, ptr.cast::<c_char>()) };
    #[cfg(not(feature = "host-pg"))]
    crate::guard::host_out(0u64, |blk, eb| unsafe {
        sift_util_embed_stream_op(0, ptr::from_mut(wt).cast(), ptr.cast(), 0, blk, eb)
    })
    .map(|blk| blk as u32)
}

#[inline]
fn raise_sift_err(e: sift_host::SiftError) -> ! {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `eb` is a valid writable `SiftErrBuf`.
    let st = unsafe { sift_pg_base::guard::write_error(&mut eb, &e) };
    drop(e);
    // SAFETY: zero live `Drop` locals; `sift_util_raise` diverges.
    unsafe { sift_util_raise(ptr::null_mut(), st, &eb) };
}

/// Packs and writes a `SIFT_PT_SEGHEADER` page with extents and optional trailing metadata.
///
/// # Safety
/// `wt` and `h` must be valid; `ext` holds `n` extents when `n > 0`; `extra` holds `extralen` bytes when `extralen > 0`.
pub unsafe extern "C" fn sift_wt_write_seghdr(
    wt: *mut sift_abi::HostWriteTarget,
    h: *const sift_abi::handles::SiftSegHeaderData,
    ext: *const c_void,
    n: u32,
    extra: *const c_void,
    extralen: u32,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let used = (SIFT_SEGHDR_EXTENTS_OFF as u64) + u64::from(n) * (SIFT_EXTENT_SIZE as u64) + u64::from(extralen);
        if used > SIFT_PAGE_PAYLOAD as u64 {
            let mut msg = StackFmt::<256>::new();
            let _ = write!(
                msg,
                "sift: the header page of a segment would take {used} bytes, its page holds {SIFT_PAGE_PAYLOAD}"
            );
            let mut detail = StackFmt::<128>::new();
            let _ = write!(detail, "{n} extents and {extralen} bytes after them.");
            let mut eb = SiftErrBuf::default();
            eb.set(SiftStatus::ErrLimit, msg.as_str(), detail.as_str(), "");
            sift_util_raise(ptr::null_mut(), SiftStatus::ErrLimit, &eb);
        }
        let mut page = AlignedPage::zero();
        let gen_id = ptr::read_unaligned(h.cast::<u64>());

        page_init_seghdr(&mut page, gen_id);
        let hdr = page.0.as_mut_ptr().add(SIFT_PAGE_DATA_OFFSET);
        sift_pg_base::guard::copy_opt(h.cast::<u8>(), hdr, SIFT_SEGHDR_EXTENTS_OFF);
        ptr::write_unaligned(hdr.add(SIFT_SEGHDR_NEXTENTS_OFF).cast::<u32>(), n);
        let ext_bytes = (n as usize) * SIFT_EXTENT_SIZE;
        if ext_bytes > 0 {
            sift_pg_base::guard::copy_opt(ext.cast::<u8>(), hdr.add(SIFT_SEGHDR_EXTENTS_OFF), ext_bytes);
        }
        if extralen > 0 {
            sift_pg_base::guard::copy_opt(
                extra.cast::<u8>(),
                hdr.add(SIFT_SEGHDR_EXTENTS_OFF + ext_bytes),
                extralen as usize,
            );
        }
        let pd_lower = (SIFT_PAGE_DATA_OFFSET + (used as usize)) as u16;
        ptr::write_unaligned(page.0.as_mut_ptr().add(PG_PD_LOWER_OFF).cast::<u16>(), pd_lower);

        match wt_write_page_impl(&mut *wt, &mut page) {
            Ok(blk) => blk,
            Err(e) => raise_sift_err(e),
        }
    }
}

/// Pads `sw` with zero bytes until aligned to `align` (a power of two `<= 64`).
///
/// # Safety
/// `sw` must point to a valid `SiftStreamWriter`.
pub unsafe extern "C" fn sift_sw_align(sw: *mut sift_pg_base::abi::engine::CStreamWriter, align: usize) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if align == 0 || (align & (align - 1)) != 0 || align > SIFT_SIMD_ALIGN {
            let mut msg = StackFmt::<128>::new();
            let _ = write!(msg, "sift: invalid stream alignment {align}");
            raise_sift_err(sift_host::SiftError::invariant(msg.as_str()));
        }
        let sw = &mut *sw;
        let zeros = [0u8; SIFT_SIMD_ALIGN];
        let mut done = false;
        while !done {
            let pos = sw_tell(sw);
            let used = (pos % (SIFT_PAGE_PAYLOAD as u64)) as usize;
            let (pad, is_done) = stream_align_step(used, align, SIFT_PAGE_PAYLOAD, SIFT_PAGE_DATA_OFFSET);
            done = is_done;
            if let Err(e) = sw_write_try(sw, &zeros[..pad]) {
                raise_sift_err(e);
            }
        }
    }
}

fn sw_write_file_inner(
    sw: &mut sift_pg_base::abi::engine::CStreamWriter,
    file: &mut HostBufFile,
    mut len: u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `file` is a valid borrowed `HostBufFile`.
    unsafe {
        sift_pg_base::guard::call_host(|eb| sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb))?;
        let mut buf = vec![0u8; SPOOL_CHUNK];
        while len > 0 {
            let n = len.min(SPOOL_CHUNK as u64) as usize;
            sift_pg_base::guard::call_host(|eb| sift_host_buffile_read_exact(file, buf.as_mut_ptr(), n, eb))?;
            sw_write_try(sw, &buf[..n])?;
            len -= n as u64;
        }
        Ok(())
    }
}

/// Copies `len` bytes from `file` (rewound to offset 0) into `sw`.
///
/// # Safety
/// `sw` and `file` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_write_file(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    file: *mut HostBufFile,
    len: u64,
) {
    // SAFETY: `sw_write_file_inner` drops its `Vec<u8>` buffer before returning `Err`.
    if let Err(e) = unsafe { sw_write_file_inner(&mut *sw, &mut *file, len) } {
        raise_sift_err(e);
    }
}

fn sw_write_spool_inner(
    sw: &mut sift_pg_base::abi::engine::CStreamWriter,
    sp: &mut sift_abi::handles::SiftSpool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `sp` is a valid borrowed `SiftSpool`.
    unsafe {
        let sp_ptr = sp as *mut sift_abi::handles::SiftSpool;
        let mut len = sift_spool_len(sp_ptr.cast());
        spool_rewind_try(&mut *sp_ptr.cast())?;
        let cap = (len.min(SPOOL_CHUNK as u64) as usize).max(1);
        let mut buf = vec![0u8; cap];
        while len > 0 {
            let n = len.min(SPOOL_CHUNK as u64) as usize;
            spool_read_try(&mut *sp_ptr.cast(), &mut buf[..n])?;
            sw_write_try(sw, &buf[..n])?;
            len -= n as u64;
        }
        sift_spool_close(sp_ptr.cast());
        Ok(())
    }
}

/// Drains `sp` into `sw` and closes `sp`.
///
/// # Safety
/// `sw` and `sp` must be valid; `sp` is consumed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_write_spool(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    sp: *mut sift_abi::handles::SiftSpool,
) {
    // SAFETY: `sw_write_spool_inner` drops its `Vec<u8>` buffer before returning `Err`.
    if let Err(e) = unsafe { sw_write_spool_inner(&mut *sw, &mut *sp) } {
        raise_sift_err(e);
    }
}

fn sw_write_spool32_inner(
    sw: &mut sift_pg_base::abi::engine::CStreamWriter,
    sp: &mut sift_abi::handles::SiftSpool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `sp` is a valid borrowed `SiftSpool`.
    unsafe {
        let sp_ptr = sp as *mut sift_abi::handles::SiftSpool;
        let mut wide = [0u64; 256];
        let mut narrow = [0u32; 256];
        spool_rewind_try(&mut *sp_ptr.cast())?;
        let mut left = sift_spool_len(sp_ptr.cast()) / 8;
        while left > 0 {
            let k = left.min(wide.len() as u64) as usize;
            spool_read_try(
                &mut *sp_ptr.cast(),
                sift_pg_base::guard::opt_slice_mut(wide.as_mut_ptr().cast::<u8>(), k * 8),
            )?;
            stream_narrow_u64_to_u32(&wide[..k], &mut narrow[..k]);
            let bytes = sift_pg_base::guard::opt_slice(narrow.as_ptr().cast::<u8>(), k * 4);
            sw_write_try(sw, bytes)?;
            left -= k as u64;
        }
        sift_spool_close(sp_ptr.cast());
        Ok(())
    }
}

/// Narrows `uint64` values from `sp` to `uint32`, writes them to `sw`, and closes `sp`.
///
/// # Safety
/// `sw` and `sp` must be valid; `sp` is consumed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sw_write_spool32(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    sp: *mut sift_abi::handles::SiftSpool,
) {
    // SAFETY: `sw_write_spool32_inner` uses only stack arrays (zero `Drop` locals).
    if let Err(e) = unsafe { sw_write_spool32_inner(&mut *sw, &mut *sp) } {
        raise_sift_err(e);
    }
}
