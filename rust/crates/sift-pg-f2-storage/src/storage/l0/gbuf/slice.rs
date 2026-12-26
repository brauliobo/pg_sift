//! Live C-ABI cutover replacing `src/col/f2/gbuf/slice.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::abi::granule::{CChunkRef, CGranuleView};
use crate::f2::storage::common::{corrupt_err, maxalign_u64};
use crate::f2::storage::granule::part::CLazyGranule;
use crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_load;
use crate::f2::storage::l0::del_ops::delete::sift_r3_del_part_section;
use crate::f2::storage::l0::gbuf::{
    CByteRange, CGbufPtr, SEC_GRANULES, SIFT_GBUF_SLICE_BATCH_BYTES, SIFT_IOS_MAINT_SEQ,
    SIFT_IOS_SELECTIVE, SIFT_PAGE_PAYLOAD, sift_r3_gb_granule_open_part_try,
    sift_r3_gb_part_read_bytes_no_page_try, sift_r3_gb_part_read_ranges_no_page_try,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;
use crate::guard::{err_from_uninit, host_try_uninit};

#[derive(Copy, Clone)]
struct SliceReq {
    chunk: usize,
    off: u32,
    len: u32,
}

#[inline]
fn slice_prefix_len(base: u64, hdrlen: u32, data_len: u32) -> u32 {
    let rem_page =
        (SIFT_PAGE_PAYLOAD as u64) - ((base + hdrlen as u64 - 1) % (SIFT_PAGE_PAYLOAD as u64)) - 1;
    hdrlen + ((data_len - hdrlen) as u64).min(rem_page) as u32
}

fn alloc_in(cx: *mut c_void, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let p = unsafe { sift_r3_rb_alloc(cx, bytes.max(1), zero, false, eb.as_mut_ptr()) };
    if p.is_null() {
        let st = match SiftStatus::from_u32(eb.status) {
            SiftStatus::Ok => SiftStatus::ErrOom,
            other => other,
        };
        // SAFETY: C callback populated initialized error prefixes in `eb`.
        return Err(unsafe { err_from_uninit(st, &eb) });
    }
    Ok(p.cast())
}

fn read_slice_batch(
    rel: *mut c_void,
    part: *const c_void,
    gb: CGbufPtr,
    reqs: &[SliceReq],
) -> Result<u64, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cx = unsafe { gb.cx() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let prefix_len = unsafe { *gb.prefix_len() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let gran_base = unsafe { *gb.gran_base() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rec = unsafe { *gb.rec() }.cast::<u8>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let slices = unsafe { *gb.chunk_slices() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let maint = unsafe { *gb.maint_io() };

    if reqs.len() == 1 {
        let r = reqs[0];
        let buf = alloc_in(cx, r.len as usize, false)?;
        let have = if r.off < prefix_len {
            r.len.min(prefix_len - r.off)
        } else {
            0
        };
        if have > 0 {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(rec.add(r.off as usize), buf, have as usize) };
        }
        let mut total_read = 0u64;
        if have < r.len {
            let rem = r.len - have;
            host_try_uninit(|eb| {
                if maint {
                    let one = CByteRange {
                        off: gran_base + r.off as u64 + have as u64,
                        len: rem,
                        dst_off: 0,
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_gb_part_read_ranges_no_page_try(
                            rel,
                            part,
                            &one,
                            1,
                            buf.add(have as usize).cast(),
                            SIFT_IOS_MAINT_SEQ,
                            eb,
                        )
                    }
                } else {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_gb_part_read_bytes_no_page_try(
                            rel,
                            part,
                            gran_base + r.off as u64 + have as u64,
                            rem as u64,
                            buf.add(have as usize).cast(),
                            eb,
                        )
                    }
                }
            })?;
            total_read += rem as u64;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *slices.add(r.chunk) = buf.cast::<c_char>() };
        return Ok(total_read);
    }

    let n = reqs.len();
    let mut ranges = Vec::with_capacity(n);
    let mut have = vec![0u32; n];
    let mut dst_off = vec![0u32; n];
    let mut stage_len = 0u64;
    let mut read_bytes = 0u64;
    for (i, r) in reqs.iter().enumerate() {
        have[i] = if r.off < prefix_len {
            r.len.min(prefix_len - r.off)
        } else {
            0
        };
        dst_off[i] = stage_len as u32;
        if have[i] < r.len {
            let rem = r.len - have[i];
            ranges.push(CByteRange {
                off: gran_base + r.off as u64 + have[i] as u64,
                len: rem,
                dst_off: stage_len as u32,
            });
            stage_len = maxalign_u64(stage_len + rem as u64);
            read_bytes += rem as u64;
        }
    }
    let mut stage = ptr::null_mut();
    let mut total_read = 0u64;
    if !ranges.is_empty() {
        stage = alloc_in(cx, stage_len as usize, false)?;
        let mode = if maint {
            SIFT_IOS_MAINT_SEQ
        } else {
            SIFT_IOS_SELECTIVE
        };
        host_try_uninit(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_gb_part_read_ranges_no_page_try(
                    rel,
                    part,
                    ranges.as_ptr(),
                    ranges.len() as c_int,
                    stage.cast(),
                    mode,
                    eb,
                )
            }
        })?;
        total_read = read_bytes;
    }
    for (i, r) in reqs.iter().enumerate() {
        if have[i] == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *slices.add(r.chunk) = stage.add(dst_off[i] as usize).cast::<c_char>() };
        } else {
            let buf = alloc_in(cx, r.len as usize, false)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(rec.add(r.off as usize), buf, have[i] as usize);
                if have[i] < r.len {
                    ptr::copy_nonoverlapping(
                        stage.add(dst_off[i] as usize),
                        buf.add(have[i] as usize),
                        (r.len - have[i]) as usize,
                    );
                }
                *slices.add(r.chunk) = buf.cast::<c_char>();
            }
        }
    }
    Ok(total_read)
}

pub(crate) fn gbuf_ensure_chunks_impl(
    rel: *mut c_void,
    gb: CGbufPtr,
    chunks: *const c_int,
    nchunks: c_int,
) -> Result<u64, SiftError> {
    if nchunks <= 0 {
        return Ok(0);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let slices = unsafe { *gb.chunk_slices() };
    if slices.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let lazy = unsafe { gb.lazy() };
        if lazy.is_null() {
            return Ok(0);
        }
        let mut out = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe {
                sift_r3_lazy_granule_load(
                    rel,
                    lazy.cast::<CLazyGranule>(),
                    chunks,
                    nchunks,
                    &mut out,
                    eb,
                )
            }
        })?;
        return Ok(out);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hdr = unsafe { *gb.view().cast::<u8>().add(16).cast::<*const u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let chunks_arr = unsafe { hdr.add(16).cast::<CChunkRef>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let total_chunks = unsafe { *gb.nchunks() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let prefix_len = unsafe { *gb.prefix_len() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rec = unsafe { *gb.rec() };
    let mut reqs: Vec<SliceReq> = Vec::with_capacity(nchunks as usize);
    for i in 0..nchunks as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let c = unsafe { *chunks.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if c < 0 || (c as u32) >= total_chunks || !unsafe { (*slices.add(c as usize)).is_null() } {
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe { &*chunks_arr.add(c as usize) };
        if r.len == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *slices.add(c as usize) = rec };
            continue;
        }
        if (r.off as u64) + (r.len as u64) <= prefix_len as u64 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *slices.add(c as usize) = rec.add(r.off as usize) };
            continue;
        }
        if !reqs.iter().any(|x| x.chunk == c as usize) {
            reqs.push(SliceReq {
                chunk: c as usize,
                off: r.off,
                len: r.len,
            });
        }
    }
    if reqs.is_empty() {
        return Ok(0);
    }
    if reqs.len() > 1 {
        reqs.sort_unstable_by_key(|r| r.off);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let part = unsafe { gb.pin().part() };
    let mut bytes_read = 0u64;
    let mut from = 0usize;
    while from < reqs.len() {
        let mut batch = reqs[from].len as u64;
        let mut to = from + 1;
        while to < reqs.len() && batch + reqs[to].len as u64 <= SIFT_GBUF_SLICE_BATCH_BYTES {
            batch += reqs[to].len as u64;
            to += 1;
        }
        bytes_read += read_slice_batch(rel, part, gb, &reqs[from..to])?;
        from = to;
    }
    Ok(bytes_read)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_gbuf_ensure_chunks`.
pub unsafe extern "C" fn sift_f2_gbuf_ensure_chunks(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *const c_int,
    p_3: c_int,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_r3_gbuf_ensure_chunks(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_gbuf_ensure_chunks(
    rel: *mut c_void,
    gb_p: *mut c_void,
    chunks: *const c_int,
    nchunks: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let n = gbuf_ensure_chunks_impl(rel, CGbufPtr(gb_p.cast()), chunks, nchunks)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = n };
        Ok(())
    })
}

/// Direct C-ABI entrypoint replacing `sift_f2_gbuf_load_maint`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_gbuf_load_maint`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_load_maint(
    rel: *mut c_void,
    gb_p: *mut c_void,
) -> *mut c_void {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call(rel, |eb| sift_r3_gbuf_load_maint(rel, gb_p, eb))
    };
    gb_p
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_gbuf_load_maint(
    rel: *mut c_void,
    gb_p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let gb = CGbufPtr(gb_p.cast());
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *gb.maint_io() = true };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let nc = unsafe { *gb.nchunks() } as usize;
        let chunks: Vec<c_int> = (0..nc as c_int).collect();
        let _ = gbuf_ensure_chunks_impl(rel, gb, chunks.as_ptr(), nc as c_int)?;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_gbuf_init_sliced`.
pub unsafe extern "C" fn sift_f2_gbuf_init_sliced(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *const bool,
    p_3: bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call(p_0, |eb| {
            sift_r3_gbuf_init_sliced(p_0, p_1, p_2, p_3, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_gbuf_init_sliced(
    rel: *mut c_void,
    gb_p: *mut c_void,
    want: *const bool,
    load_chunks: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let gb = CGbufPtr(gb_p.cast());
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let part = unsafe { gb.pin().part() };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let gs = unsafe { sift_r3_del_part_section(part, SEC_GRANULES) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ncols = unsafe { *part.cast::<u8>().add(30).cast::<u16>() } as u32;
        let nchunks = ncols + 1;
        let hdrlen = 16u32 + nchunks * (core::mem::size_of::<CChunkRef>() as u32);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let gd = unsafe { gb.gdesc() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let data_off = unsafe { *gd.cast::<u8>().cast::<u64>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let data_len = unsafe { *gd.cast::<u8>().add(8).cast::<u32>() };
        let gs_off = if gs.is_null() {
            0
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *gs.cast::<u8>().add(8).cast::<u64>() }
        };
        let gs_len = if gs.is_null() {
            0
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *gs.cast::<u8>().add(16).cast::<u64>() }
        };
        if gs.is_null() || data_off + data_len as u64 > gs_len || hdrlen > data_len {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let gid = unsafe { gb.granule_id() };
            return Err(corrupt_err(format!(
                "Granule {gid} of the part is outside its section."
            )));
        }
        let base = gs_off + data_off;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let remote = unsafe { *part.cast::<u8>().add(176).cast::<*const c_void>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let wide = unsafe { *part.cast::<u8>().add(184).cast::<*const c_void>() };
        let prefix = if remote.is_null() && wide.is_null() {
            slice_prefix_len(base, hdrlen, data_len)
        } else {
            hdrlen
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let hdr_buf = alloc_in(unsafe { gb.cx() }, prefix as usize, false)?;
        host_try_uninit(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_gb_part_read_bytes_no_page_try(
                    rel,
                    part,
                    base,
                    prefix as u64,
                    hdr_buf.cast(),
                    eb,
                )
            }
        })?;
        let chunk_slices = alloc_in(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { gb.cx() },
            (nchunks as usize) * core::mem::size_of::<*mut c_char>(),
            true,
        )?
        .cast::<*mut c_char>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut view = unsafe { core::mem::zeroed::<CGranuleView>() };
        host_try_uninit(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_gb_granule_open_part_try(
                    rel,
                    part,
                    hdr_buf.cast(),
                    data_len,
                    gd,
                    &mut view,
                    eb,
                )
            }
        })?;
        // `view.chunks` is at offset 24 in `SiftGranuleView`.
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *(&mut view as *mut CGranuleView)
                .cast::<u8>()
                .add(24)
                .cast::<*const *const c_char>() = chunk_slices.cast();
            *gb.rec() = hdr_buf.cast();
            *gb.nchunks() = nchunks;
            *gb.prefix_len() = prefix;
            *gb.gran_base() = base;
            *gb.chunk_slices() = chunk_slices;
            *gb.view() = view;
        }
        if load_chunks {
            let mut chunks: Vec<c_int> = Vec::with_capacity(nchunks as usize);
            chunks.push(0);
            for c in 1..nchunks as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if want.is_null() || unsafe { *want.add(c - 1) } {
                    chunks.push(c as c_int);
                }
            }
            let _ = gbuf_ensure_chunks_impl(rel, gb, chunks.as_ptr(), chunks.len() as c_int)?;
        }
        Ok(())
    })
}
