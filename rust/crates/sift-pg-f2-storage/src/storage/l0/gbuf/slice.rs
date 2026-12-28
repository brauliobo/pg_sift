use crate::f2::storage::abi::granule::{CChunkRef, CGranuleView};
use crate::f2::storage::common::{corrupt_err, maxalign_u64};
use crate::f2::storage::granule::part::CLazyGranule;
use crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_load;
use crate::f2::storage::l0::del::delete::sift_r3_del_part_section;
use crate::f2::storage::l0::gbuf::{
    CByteRange, CGbufPtr, SEC_GRANULES, SIFT_GBUF_SLICE_BATCH_BYTES, SIFT_IOS_MAINT_SEQ,
    SIFT_IOS_SELECTIVE, SIFT_PAGE_PAYLOAD, sift_r3_gb_granule_open_part_try,
    sift_r3_gb_part_read_bytes_no_page_try, sift_r3_gb_part_read_ranges_no_page_try,
};
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;
use crate::guard::{call_host, err_from_uninit};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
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
fn alloc_in(cx: *mut sift_abi::HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::uninit_header();
    let p = unsafe { sift_r3_rb_alloc(cx, bytes.max(1), zero, false, eb.as_mut_ptr()) };
    if p.is_null() {
        let st = match SiftStatus::from_u32(eb.status) {
            SiftStatus::Ok => SiftStatus::ErrOom,
            other => other,
        };
        return Err(unsafe { err_from_uninit(st, &eb) });
    }
    Ok(p.cast())
}
fn read_slice_batch(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    gb: CGbufPtr,
    reqs: &[SliceReq],
) -> Result<u64, SiftError> {
    unsafe {
        let cx = gb.cx();
        let (prefix_len, gran_base) = (*gb.prefix_len(), *gb.gran_base());
        let rec = (*gb.rec()).cast::<u8>();
        let (slices, maint) = (*gb.chunk_slices(), *gb.maint_io());
        if reqs.len() == 1 {
            let r = reqs[0];
            let buf = alloc_in(cx.cast(), r.len as usize, false)?;
            let have = if r.off < prefix_len {
                r.len.min(prefix_len - r.off)
            } else {
                0
            };
            if have > 0 {
                ptr::copy_nonoverlapping(rec.add(r.off as usize), buf, have as usize);
            }
            let mut total_read = 0u64;
            if have < r.len {
                let rem = r.len - have;
                call_host(|eb| {
                    if maint {
                        let one = CByteRange {
                            off: gran_base + r.off as u64 + have as u64,
                            len: rem,
                            dst_off: 0,
                        };
                        sift_r3_gb_part_read_ranges_no_page_try(
                            rel,
                            part,
                            &one,
                            1,
                            buf.add(have as usize).cast(),
                            SIFT_IOS_MAINT_SEQ,
                            eb,
                        )
                    } else {
                        sift_r3_gb_part_read_bytes_no_page_try(
                            rel,
                            part,
                            gran_base + r.off as u64 + have as u64,
                            rem as u64,
                            buf.add(have as usize).cast(),
                            eb,
                        )
                    }
                })?;
                total_read += rem as u64;
            }
            *slices.add(r.chunk) = buf.cast::<c_char>();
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
            stage = alloc_in(cx.cast(), stage_len as usize, false)?;
            let mode = if maint {
                SIFT_IOS_MAINT_SEQ
            } else {
                SIFT_IOS_SELECTIVE
            };
            call_host(|eb| {
                sift_r3_gb_part_read_ranges_no_page_try(
                    rel,
                    part,
                    ranges.as_ptr(),
                    ranges.len() as i32,
                    stage.cast(),
                    mode,
                    eb,
                )
            })?;
            total_read = read_bytes;
        }
        for (i, r) in reqs.iter().enumerate() {
            if have[i] == 0 {
                *slices.add(r.chunk) = stage.add(dst_off[i] as usize).cast::<c_char>();
            } else {
                let buf = alloc_in(cx.cast(), r.len as usize, false)?;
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
        Ok(total_read)
    }
}
pub(crate) fn gbuf_ensure_chunks_impl(
    rel: *mut HostRel,
    gb: CGbufPtr,
    chunks: *const c_int,
    nchunks: c_int,
) -> Result<u64, SiftError> {
    unsafe {
        if nchunks <= 0 {
            return Ok(0);
        }
        let slices = *gb.chunk_slices();
        if slices.is_null() {
            let lazy = gb.lazy();
            if lazy.is_null() {
                return Ok(0);
            }
            let mut out = 0u64;
            sift_r3_lazy_granule_load(rel, lazy.cast::<CLazyGranule>(), chunks, nchunks, &mut out)?;
            return Ok(out);
        }
        let hdr = { *gb.view().byte_add(16).cast::<*const u8>() };
        let chunks_arr = hdr.add(16).cast::<CChunkRef>();
        let (total_chunks, prefix_len, rec) = (*gb.nchunks(), *gb.prefix_len(), *gb.rec());
        let mut reqs: Vec<SliceReq> = Vec::with_capacity(nchunks as usize);
        for &c in sift_pg_base::guard::opt_slice(chunks, nchunks as usize) {
            if c < 0 || (c as u32) >= total_chunks || !(*slices.add(c as usize)).is_null() {
                continue;
            }
            let r = &*chunks_arr.add(c as usize);
            if r.len == 0 {
                *slices.add(c as usize) = rec;
                continue;
            }
            if (r.off as u64) + (r.len as u64) <= prefix_len as u64 {
                *slices.add(c as usize) = rec.add(r.off as usize);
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
            sift_host::sort::sort_unstable_by_key(&mut reqs[..], |r| r.off);
        }
        let part = gb.pin().part();
        let mut bytes_read = 0u64;
        let mut from = 0usize;
        while from < reqs.len() {
            let mut batch = reqs[from].len as u64;
            let mut to = from + 1;
            while to < reqs.len() && batch + reqs[to].len as u64 <= SIFT_GBUF_SLICE_BATCH_BYTES {
                batch += reqs[to].len as u64;
                to += 1;
            }
            bytes_read += read_slice_batch(rel, part.cast(), gb, &reqs[from..to])?;
            from = to;
        }
        Ok(bytes_read)
    }
}
pub unsafe fn sift_f2_gbuf_ensure_chunks(
    p_0: *mut HostRel,
    p_1: *mut c_void,
    p_2: *const c_int,
    p_3: c_int,
) -> u64 {
    unsafe {
        pg_result_out(p_0, 0, |out| {
            sift_r3_gbuf_ensure_chunks(p_0, p_1, p_2, p_3, out)
        })
    }
}
pub unsafe fn sift_r3_gbuf_ensure_chunks(
    rel: *mut HostRel,
    gb_p: *mut c_void,
    chunks: *const c_int,
    nchunks: c_int,
    out: *mut u64,
) -> Result<(), SiftError> {
    let n = gbuf_ensure_chunks_impl(rel, CGbufPtr(gb_p.cast()), chunks, nchunks)?;
    unsafe { *out = n };
    Ok(())
}
pub unsafe fn sift_f2_gbuf_load_maint(rel: *mut HostRel, gb_p: *mut c_void) -> *mut c_void {
    unsafe { pg_result(rel, || sift_r3_gbuf_load_maint(rel, gb_p)) };
    gb_p
}
pub unsafe fn sift_r3_gbuf_load_maint(
    rel: *mut HostRel,
    gb_p: *mut c_void,
) -> Result<(), SiftError> {
    let gb = CGbufPtr(gb_p.cast());
    unsafe { *gb.maint_io() = true };
    let nc = unsafe { *gb.nchunks() } as usize;
    let chunks: Vec<c_int> = (0..nc as i32).collect();
    let _ = gbuf_ensure_chunks_impl(rel, gb, chunks.as_ptr(), nc as i32)?;
    Ok(())
}
pub unsafe fn sift_f2_gbuf_init_sliced(
    p_0: *mut HostRel,
    p_1: *mut c_void,
    p_2: *const bool,
    p_3: bool,
) {
    unsafe { pg_result(p_0, || sift_r3_gbuf_init_sliced(p_0, p_1, p_2, p_3)) };
}
pub unsafe fn sift_r3_gbuf_init_sliced(
    rel: *mut HostRel,
    gb_p: *mut c_void,
    want: *const bool,
    load_chunks: bool,
) -> Result<(), SiftError> {
    unsafe {
        let gb = CGbufPtr(gb_p.cast());
        let part = gb.pin().part();
        let gs = sift_r3_del_part_section(part.cast(), SEC_GRANULES);
        let ncols = (*part.byte_add(30).cast::<u16>()) as u32;
        let nchunks = ncols + 1;
        let hdrlen = 16u32 + nchunks * (core::mem::size_of::<CChunkRef>() as u32);
        let gd = gb.gdesc();
        let (data_off, data_len) = (*gd.cast::<u64>(), *gd.byte_add(8).cast::<u32>());
        let gs_off = if gs.is_null() {
            0
        } else {
            *gs.byte_add(8).cast::<u64>()
        };
        let gs_len = if gs.is_null() {
            0
        } else {
            *gs.byte_add(16).cast::<u64>()
        };
        if gs.is_null() || data_off + data_len as u64 > gs_len || hdrlen > data_len {
            let gid = gb.granule_id();
            return Err(corrupt_err(format!(
                "Granule {gid} of the part is outside its section."
            )));
        }
        let base = gs_off + data_off;
        let (remote, wide) = (
            *part.byte_add(176).cast::<*const c_void>(),
            *part.byte_add(184).cast::<*const c_void>(),
        );
        let prefix = if remote.is_null() && wide.is_null() {
            slice_prefix_len(base, hdrlen, data_len)
        } else {
            hdrlen
        };
        let hdr_buf = alloc_in(gb.cx().cast(), prefix as usize, false)?;
        call_host(|eb| {
            sift_r3_gb_part_read_bytes_no_page_try(
                rel,
                part.cast(),
                base,
                prefix as u64,
                hdr_buf.cast(),
                eb,
            )
        })?;
        let chunk_slices = alloc_in(
            gb.cx().cast(),
            (nchunks as usize) * core::mem::size_of::<*mut c_char>(),
            true,
        )?
        .cast::<*mut c_char>();
        let mut view = <CGranuleView as FromZeros>::new_zeroed();
        call_host(|eb| {
            crate::guard::run_ffi(eb, || {
                sift_r3_gb_granule_open_part_try(
                    rel,
                    part.cast(),
                    hdr_buf.cast(),
                    data_len,
                    gd,
                    &mut view,
                )
            })
        })?;
        {
            *(&mut view as *mut CGranuleView)
                .byte_add(24)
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
                if want.is_null() || *want.add(c - 1) {
                    chunks.push(c as i32);
                }
            }
            let _ = gbuf_ensure_chunks_impl(rel, gb, chunks.as_ptr(), chunks.len() as i32)?;
        }
        Ok(())
    }
}
