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
unsafe fn page_init_seghdr(page: *mut u8, gen_id: u64) {
    #[cfg(feature = "host-pg")]
    // SAFETY: initializes `SIFT_PT_SEGHEADER` page header on 8 KiB buffer.
    unsafe {
        crate::crt::host::pg_syms::sift_page_init_data(page.cast(), SIFT_PT_SEGHEADER, gen_id);
    }
    #[cfg(not(feature = "host-pg"))]
    // SAFETY: initializes `SIFT_PT_SEGHEADER` page header via embedded host leaf.
    unsafe {
        let mut g = gen_id;
        let _ = sift_util_embed_stream_op(
            2,
            page.cast(),
            ptr::null(),
            usize::from(SIFT_PT_SEGHEADER),
            &mut g,
            ptr::null_mut(),
        );
    }
}

#[inline]
unsafe fn sw_tell(sw: *const sift_pg_base::abi::engine::CStreamWriter) -> u64 {
    #[cfg(feature = "host-pg")]
    // SAFETY: reads `sw->pos` directly in Rust.
    unsafe {
        crate::crt::writer::sift_sw_tell(sw)
    }
    #[cfg(not(feature = "host-pg"))]
    // SAFETY: reads `sw->pos` via embedded host leaf.
    unsafe {
        let mut pos = 0u64;
        let _ = sift_util_embed_stream_op(
            3,
            sw.cast_mut().cast(),
            ptr::null(),
            0,
            &mut pos,
            ptr::null_mut(),
        );
        pos
    }
}

#[inline]
unsafe fn sw_write_try(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    data: *const u8,
    len: usize,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    // SAFETY: calls Rust stream writer core directly (never longjmps).
    unsafe {
        crate::crt::writer::sift_rs_r3_sw_write(sw, data, len, eb)
    }
    #[cfg(not(feature = "host-pg"))]
    // SAFETY: calls embedded `sift_sw_write` inside `UTIL_TRY`.
    unsafe {
        sift_util_embed_stream_op(1, sw.cast(), data, len, ptr::null_mut(), eb)
    }
}

#[inline]
unsafe fn wt_write_page_impl(
    wt: *mut sift_abi::HostWriteTarget,
    page: *mut u8,
    out_blk: &mut u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    // SAFETY: reserves and writes page without longjmp.
    unsafe {
        crate::crt::host::io_stream::wt_write_page_try(wt, page.cast::<c_char>(), out_blk, eb)
    }
    #[cfg(not(feature = "host-pg"))]
    // SAFETY: writes page via embedded `sift_wt_write_page` inside `UTIL_TRY`.
    unsafe {
        let mut blk64 = 0u64;
        let st = sift_util_embed_stream_op(0, wt.cast(), page.cast(), 0, &mut blk64, eb);
        *out_blk = blk64 as u32;
        st
    }
}

#[inline]
fn fail_invariant(msg: &str) -> (SiftStatus, SiftErrBuf) {
    let mut eb = SiftErrBuf::default();
    eb.set(SiftStatus::ErrInvariant, msg, "", "");
    (SiftStatus::ErrInvariant, eb)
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
        let used = (SIFT_SEGHDR_EXTENTS_OFF as u64)
            + u64::from(n) * (SIFT_EXTENT_SIZE as u64)
            + u64::from(extralen);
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

        page_init_seghdr(page.0.as_mut_ptr(), gen_id);
        let hdr = page.0.as_mut_ptr().add(SIFT_PAGE_DATA_OFFSET);
        sift_pg_base::guard::copy_opt(h.cast::<u8>(), hdr, SIFT_SEGHDR_EXTENTS_OFF);
        ptr::write_unaligned(hdr.add(SIFT_SEGHDR_NEXTENTS_OFF).cast::<u32>(), n);
        let ext_bytes = (n as usize) * SIFT_EXTENT_SIZE;
        if ext_bytes > 0 {
            sift_pg_base::guard::copy_opt(
                ext.cast::<u8>(),
                hdr.add(SIFT_SEGHDR_EXTENTS_OFF),
                ext_bytes,
            );
        }
        if extralen > 0 {
            sift_pg_base::guard::copy_opt(
                extra.cast::<u8>(),
                hdr.add(SIFT_SEGHDR_EXTENTS_OFF + ext_bytes),
                extralen as usize,
            );
        }
        let pd_lower = (SIFT_PAGE_DATA_OFFSET + (used as usize)) as u16;
        ptr::write_unaligned(
            page.0.as_mut_ptr().add(PG_PD_LOWER_OFF).cast::<u16>(),
            pd_lower,
        );

        let mut blk = 0u32;
        let mut eb = SiftErrBuf::default();
        let st = wt_write_page_impl(wt, page.0.as_mut_ptr(), &mut blk, &mut eb);
        if !st.is_ok() {
            sift_util_raise(ptr::null_mut(), st, &eb);
        }
        blk
    }
}

/// Pads `sw` with zero bytes until aligned to `align` (a power of two `<= 64`).
///
/// # Safety
/// `sw` must point to a valid `SiftStreamWriter`.
pub unsafe extern "C" fn sift_sw_align(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    align: usize,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if align == 0 || (align & (align - 1)) != 0 || align > SIFT_SIMD_ALIGN {
            let mut msg = StackFmt::<128>::new();
            let _ = write!(msg, "sift: invalid stream alignment {align}");
            let (st, eb) = fail_invariant(msg.as_str());
            sift_util_raise(ptr::null_mut(), st, &eb);
        }
        let zeros = [0u8; SIFT_SIMD_ALIGN];
        let mut done = false;
        let mut eb = SiftErrBuf::default();
        while !done {
            let pos = sw_tell(sw.cast_const());
            let used = (pos % (SIFT_PAGE_PAYLOAD as u64)) as usize;
            let (pad, is_done) =
                stream_align_step(used, align, SIFT_PAGE_PAYLOAD, SIFT_PAGE_DATA_OFFSET);
            done = is_done;
            let st = sw_write_try(sw, zeros.as_ptr().cast(), pad, &mut eb);
            if !st.is_ok() {
                sift_util_raise(ptr::null_mut(), st, &eb);
            }
        }
    }
}

unsafe fn sw_write_file_inner(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    file: *mut HostBufFile,
    mut len: u64,
) -> Result<(), (SiftStatus, SiftErrBuf)> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = sift_host_buffile_seek(file, 0, 0, SEEK_SET, &mut eb);
        if !st.is_ok() {
            return Err(fail_invariant("sift: could not rewind a spool file"));
        }
        let mut buf = vec![0u8; SPOOL_CHUNK];
        while len > 0 {
            let n = len.min(SPOOL_CHUNK as u64) as usize;
            let rst = sift_host_buffile_read_exact(file, buf.as_mut_ptr(), n, &mut eb);
            if !rst.is_ok() {
                return Err((rst, eb));
            }
            let wst = sw_write_try(sw, buf.as_ptr().cast(), n, &mut eb);
            if !wst.is_ok() {
                return Err((wst, eb));
            }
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
    if let Err((st, eb)) = unsafe { sw_write_file_inner(sw, file, len) } {
        // SAFETY: zero live `Drop` locals.
        unsafe { sift_util_raise(ptr::null_mut(), st, &eb) };
    }
}

unsafe fn sw_write_spool_inner(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    sp: *mut sift_abi::handles::SiftAggSpec,
) -> Result<(), (SiftStatus, SiftErrBuf)> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut len = sift_spool_len(sp.cast());
        let mut eb = SiftErrBuf::default();
        spool_rewind_try(sp.cast(), &mut eb).map_err(|st| (st, eb))?;
        let cap = (len.min(SPOOL_CHUNK as u64) as usize).max(1);
        let mut buf = vec![0u8; cap];
        while len > 0 {
            let n = len.min(SPOOL_CHUNK as u64) as usize;
            spool_read_try(sp.cast(), buf.as_mut_ptr(), n, &mut eb).map_err(|st| (st, eb))?;
            let st = sw_write_try(sw, buf.as_ptr().cast(), n, &mut eb);
            if !st.is_ok() {
                return Err((st, eb));
            }
            len -= n as u64;
        }
        sift_spool_close(sp.cast());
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
    if let Err((st, eb)) = unsafe { sw_write_spool_inner(sw, sp.cast()) } {
        // SAFETY: zero live `Drop` locals.
        unsafe { sift_util_raise(ptr::null_mut(), st, &eb) };
    }
}

unsafe fn sw_write_spool32_inner(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    sp: *mut sift_abi::handles::SiftAggSpec,
) -> Result<(), (SiftStatus, SiftErrBuf)> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut wide = [0u64; 256];
        let mut narrow = [0u32; 256];
        let mut eb = SiftErrBuf::default();
        spool_rewind_try(sp.cast(), &mut eb).map_err(|st| (st, eb))?;
        let mut left = sift_spool_len(sp.cast()) / 8;
        while left > 0 {
            let k = left.min(wide.len() as u64) as usize;
            spool_read_try(sp.cast(), wide.as_mut_ptr().cast::<u8>(), k * 8, &mut eb)
                .map_err(|st| (st, eb))?;
            stream_narrow_u64_to_u32(&wide[..k], &mut narrow[..k]);
            let st = sw_write_try(sw, narrow.as_ptr().cast(), k * 4, &mut eb);
            if !st.is_ok() {
                return Err((st, eb));
            }
            left -= k as u64;
        }
        sift_spool_close(sp.cast());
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
    if let Err((st, eb)) = unsafe { sw_write_spool32_inner(sw, sp.cast()) } {
        // SAFETY: zero live `Drop` locals.
        unsafe { sift_util_raise(ptr::null_mut(), st, &eb) };
    }
}
