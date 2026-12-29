use super::progress_ops::sift_progress_requests;
use super::verify::CExtent;
use super::{INVALID_BLOCK_NUMBER, MAX_BLOCK_NUMBER, set_err, sift_r3_host_check_interrupts};
use crate::abi::consts::FIRST_DATA_BLKNO;
pub use crate::abi::consts::SIFT_SR_PINS;
use crate::crt::host::leaf::{op_io, q};
use crate::crt::host::{outputs, pg, pg_syms, return_value};
use crate::f1::scan::check_status;
use core::ffi::c_void;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::handles::BufferAccessStrategyData;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub const SIFT_PREFETCH_MAX_BLKS: usize = 512;
const SR_SLOW_US: u64 = 25;
const SR_SLOW_READS: i32 = 2;
pub use sift_pg_base::abi::engine::{CMultiRange, CSrAheadFn, CSrRange, CStreamReader};
#[inline]
pub fn page_block(sr: &CStreamReader, lpage: u32, hint: &mut i32) -> u32 {
    let mut lo = *hint;
    unsafe {
        if lpage < *sr.pagestart.add(lo as usize) || lpage >= *sr.pagestart.add((lo + 1) as usize) {
            let mut hi = sr.nextents - 1;
            lo = 0;
            while lo < hi {
                let mid = (lo + hi + 1) / 2;
                if *sr.pagestart.add(mid as usize) <= lpage {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            *hint = lo;
        }
        let ext = *sr.extents.add(lo as usize);
        ext.start + (lpage - *sr.pagestart.add(lo as usize))
    }
}
pub(crate) unsafe fn sift_rs_r3_sr_page_block(
    sr: &CStreamReader,
    lpage: u32,
    hint: *mut i32,
) -> u32 {
    unsafe { page_block(sr, lpage, &mut *hint) }
}
pub unsafe fn sift_rs_r3_sr_init(
    sr_ptr: *mut CStreamReader,
    index: *mut HostRel,
    extents: *const CExtent,
    nextents: i32,
    gen_id: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mcxt, bas, pagestart) = match outputs(|(p0, p1, p2)| {
            op_io::sr_init_env(i64::from(nextents), p0, p1, p2, &mut *err)
        }) {
            Ok((p0, p1, p2)) => (p0.cast(), p1, p2.cast::<u32>()),
            Err(st) => return st,
        };
        sift_pg_base::zero::zero_slice(sr_ptr, 1);
        let sr = &mut *sr_ptr;
        sr.index = index;
        sr.mcxt = mcxt;
        sr.extents = extents;
        sr.nextents = nextents;
        sr.gen_id = gen_id;
        sr.buf = 0; // InvalidBuffer
        sr.bas = bas.cast();
        sr.blkno = INVALID_BLOCK_NUMBER;
        sr.miss_page = -9;
        sr.pagestart = pagestart;
        let mut total = 0u64;
        for (i, &e) in sift_pg_base::guard::opt_slice(extents, nextents.max(0) as usize)
            .iter()
            .enumerate()
        {
            if e.nblocks == 0
                || e.start < FIRST_DATA_BLKNO
                || u64::from(e.start) + u64::from(e.nblocks) > u64::from(MAX_BLOCK_NUMBER)
            {
                let msg = format!(
                    "Segment {gen_id} has an invalid extent {}+{}.",
                    e.start, e.nblocks
                );
                return set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None);
            }
            *pagestart.add(i) = total as u32;
            total += u64::from(e.nblocks);
        }
        *pagestart.add(nextents.max(0) as usize) = total as u32;
        if total > u64::from(u32::MAX) {
            let msg = format!("Segment {gen_id} spans {total} pages.");
            return set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None);
        }
        (*sr_ptr).npages = total as u32;
        SiftStatus::Ok
    }
}
fn sr_unlock(sr: &mut CStreamReader) {
    if sr.locked {
        unsafe { pg_syms::sift_pg_lock_buffer(sr.buf, pg_syms::BUFFER_LOCK_UNLOCK) };
    }
    sr.locked = false;
}
fn sr_unpin(sr: &mut CStreamReader) {
    sr_unlock(sr);
    sr.buf = 0;
    for i in 0..SIFT_SR_PINS {
        let b = sr.pin[i];
        if b == 0 {
            break;
        }
        sr.pin[i] = 0;
        unsafe { pg_syms::ReleaseBuffer(b) };
    }
    sr.pin = [0; SIFT_SR_PINS];
}
fn sr_fetch(
    sr: &mut CStreamReader,
    lpage: u32,
    blk: u32,
    err: &mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    unsafe {
        if sr.stream.is_null() && sr.cold && sr.ahead.is_some() {
            check_status(op_io::sr_stream_begin(
                core::ptr::from_mut(sr).cast(),
                0,
                0,
                0,
                err,
            ))?;
        }
        while !sr.stream.is_null() && lpage < sr.pf_limit {
            if sr.pf_buf == 0 {
                let (next_buf, next_page) = outputs(|(i0, u0)| {
                    op_io::sr_stream_next(core::ptr::from_mut(sr).cast(), i0, u0, err)
                })?;
                if next_buf as i32 == 0 {
                    sr.ahead = None;
                    q::sr_stream_end(core::ptr::from_mut(sr).cast());
                    break;
                }
                sr.pf_buf = next_buf as i32;
                sr.pf_buf_page = next_page as u32;
            }
            if sr.pf_buf_page > lpage {
                break;
            }
            pg_syms::ReleaseBuffer(sr.pf_buf);
            sr.pf_buf = 0;
            if sr.pf_buf_page == lpage {
                break;
            }
        }
        let timed = sr.ahead.is_some() && !sr.cold;
        let reads = pg_syms::pgBufferUsage.shared_blks_read as u64;
        let combine_lim = pg_syms::io_combine_limit.max(1) as u32;
        let seq = i64::from(lpage) > sr.miss_page
            && i64::from(lpage) - sr.miss_page <= 2
            && sr.stream.is_null();
        let end = if seq {
            let step = (sr.ra * 2).min(combine_lim).max(4);
            lpage.saturating_add(step).min(sr.npages)
        } else {
            lpage.min(sr.npages)
        };
        if seq {
            check_status(op_io::sr_read_range(
                core::ptr::from_mut(sr).cast(),
                u64::from(lpage),
                u64::from(end),
                err,
            ))?;
        }
        let (mut buf, mut us) = (0i32, 0u64);
        check_status(pg::sift_crt_pg_read_buffer(
            sr.index, blk, timed, &mut us, &mut buf, err,
        ))?;
        let reads_after = pg_syms::pgBufferUsage.shared_blks_read as u64;
        if reads_after != reads {
            sr.miss_page = if seq {
                i64::from(end) - 1
            } else {
                i64::from(lpage)
            };
            sr.ra = if seq { end - lpage } else { 0 };
            if timed && us >= SR_SLOW_US {
                sr.slow += 1;
                if sr.slow >= SR_SLOW_READS {
                    sr.cold = true;
                    if sr.stream.is_null() {
                        check_status(op_io::sr_stream_begin(
                            core::ptr::from_mut(sr).cast(),
                            0,
                            0,
                            0,
                            err,
                        ))?;
                    }
                }
            }
        }
        Ok(buf)
    }
}
fn sr_pinned(
    sr: &mut CStreamReader,
    lpage: u32,
    blk: u32,
    err: &mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let mut i = 0usize;
    while i < SIFT_SR_PINS && sr.pin[i] != 0 && sr.pin_blk[i] != blk {
        i += 1;
    }
    let buf = if i < SIFT_SR_PINS && sr.pin[i] != 0 {
        sr.pin[i]
    } else {
        let b = sr_fetch(sr, lpage, blk, err)?;
        if i == SIFT_SR_PINS {
            i -= 1;
            unsafe { pg_syms::ReleaseBuffer(sr.pin[i]) };
        }
        b
    };
    if i > 0 {
        sr.pin.copy_within(0..i, 1);
        sr.pin_blk.copy_within(0..i, 1);
    }
    sr.pin[0] = buf;
    sr.pin_blk[0] = blk;
    Ok(buf)
}
fn sr_bytes(
    sr: &mut CStreamReader,
    lpage: u32,
    in_off: usize,
    len: usize,
    err: &mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    let mut cur = sr.cur;
    let blk = page_block(sr, lpage, &mut cur);
    sr.cur = cur;
    if sr.buf == 0 || sr.blkno != blk {
        sr_unlock(sr);
        sr.buf = sr_pinned(sr, lpage, blk, err)?;
        sr.blkno = blk;
    }
    let mut ptr = core::ptr::null();
    check_status(unsafe {
        return_value(&mut ptr, |res| {
            op_io::sr_lock_check(
                core::ptr::from_mut(sr).cast(),
                in_off as u64,
                len as u64,
                res,
                err,
            )
        })
    })?;
    Ok(ptr)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_point(sr: *mut CStreamReader) {
    unsafe { (*sr).miss_page = -9 };
}
pub unsafe fn sift_rs_r3_sr_get(
    sr_ptr: *mut CStreamReader,
    off: u64,
    mut len: usize,
    scratch: *mut sift_abi::HostMemCtx,
    out_ptr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if len == 0 {
            *out_ptr = scratch.cast();
            return SiftStatus::Ok;
        }
        sift_progress_requests(1);
        let sr = &mut *sr_ptr;
        let size = u64::from(sr.npages) * (SIFT_PAGE_PAYLOAD as u64);
        if off > size || (len as u64) > size - off {
            let msg = format!(
                "Read of {len} bytes at offset {off} is past the end of segment {}.",
                sr.gen_id
            );
            return set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None);
        }
        let mut lpage = (off / (SIFT_PAGE_PAYLOAD as u64)) as u32;
        let in_off = (off % (SIFT_PAGE_PAYLOAD as u64)) as usize;
        let last = ((off + len as u64 - 1) / (SIFT_PAGE_PAYLOAD as u64)) as u32 + 1;
        let res: Result<*const c_void, SiftStatus> = (|| {
            if in_off + len <= SIFT_PAGE_PAYLOAD {
                return sr_bytes(sr, lpage, in_off, len, &mut *err).map(<*const u8>::cast);
            }
            let reads = pg_syms::pgBufferUsage.shared_blks_read as u64;
            let first_n = SIFT_PAGE_PAYLOAD - in_off;
            let p0 = sr_bytes(sr, lpage, in_off, first_n, &mut *err)?;
            lpage += 1;
            let mut dst = scratch.cast::<u8>();
            core::ptr::copy_nonoverlapping(p0, dst, first_n);
            dst = dst.add(first_n);
            sr_unlock(sr);
            len -= first_n;
            let reads_after = pg_syms::pgBufferUsage.shared_blks_read as u64;
            if sr.stream.is_null() && (reads != reads_after || last - lpage >= 3) {
                op_io::sr_copy_stream(
                    core::ptr::from_mut(sr).cast(),
                    dst.cast(),
                    u64::from(lpage),
                    u64::from(last),
                    0,
                    len as u64,
                    &mut *err,
                )
                .into_result()?;
                sr.miss_page = i64::from(last) - 1;
                sr.ra = 0;
                return Ok(scratch.cast());
            }
            while len > 0 {
                let n = len.min(SIFT_PAGE_PAYLOAD);
                let p = sr_bytes(sr, lpage, 0, n, &mut *err)?;
                lpage += 1;
                core::ptr::copy_nonoverlapping(p, dst, n);
                dst = dst.add(n);
                sr_unlock(sr);
                sift_r3_host_check_interrupts(err).into_result()?;
                len -= n;
            }
            Ok(scratch.cast())
        })();
        match res {
            Ok(p) => {
                *out_ptr = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
unsafe extern "C" fn sr_no_more(_arg: *mut c_void, _off: *mut u64, _len: *mut u64) -> bool {
    false
}
pub unsafe extern "C" fn sift_sr_ahead(
    sr_ptr: *mut CStreamReader,
    next: CSrAheadFn,
    arg: *mut c_void,
    upto: u64,
) {
    unsafe {
        let sr = &mut *sr_ptr;
        if q::sr_test_ahead_cold() != 0 {
            sr.cold = true;
        }
        let same_fn = match (next, sr.ahead) {
            (Some(a), Some(b)) => core::ptr::fn_addr_eq(a, b),
            _ => false,
        };
        if same_fn && arg == sr.ahead_arg {
            return;
        }
        q::sr_stream_end(sr_ptr.cast());
        sr.ahead = if pg_syms::effective_io_concurrency > 0 {
            next
        } else {
            None
        };
        sr.ahead_arg = arg;
        sr.pf_limit = (((upto / (SIFT_PAGE_PAYLOAD as u64)) as u32) + 1).min(sr.npages);
    }
}
pub(crate) unsafe fn sift_rs_r3_sr_prefetch(
    sr_ptr: *mut CStreamReader,
    off: u64,
    mut len: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_sr_ahead(sr_ptr, None, core::ptr::null_mut(), 0);
        let sr = &mut *sr_ptr;
        let size = u64::from(sr.npages) * (SIFT_PAGE_PAYLOAD as u64);
        if len == 0 || off >= size {
            return SiftStatus::Ok;
        }
        len = len.min(size - off);
        let p_first = (off / (SIFT_PAGE_PAYLOAD as u64)) as u32;
        let p_last = ((off + len - 1) / (SIFT_PAGE_PAYLOAD as u64)) as u32;
        if p_last == p_first {
            return SiftStatus::Ok;
        }
        sr.ahead = Some(sr_no_more);
        sr.pf_limit = sr.npages;
        op_io::sr_stream_begin(
            sr_ptr.cast(),
            u64::from(p_first),
            u64::from(p_last + 1),
            1,
            err,
        )
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_unlock(sr: *mut CStreamReader) {
    sr_unlock(unsafe { &mut *sr });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_release(sr_ptr: *mut CStreamReader) {
    unsafe {
        let sr = &mut *sr_ptr;
        sr_unpin(sr);
        sift_sr_ahead(sr_ptr, None, core::ptr::null_mut(), 0);
        sr.cold = false;
        sr.slow = 0;
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_set_strategy(
    sr: *mut CStreamReader,
    bas: *mut BufferAccessStrategyData,
) {
    unsafe { (*sr).bas = bas.cast() };
}
pub unsafe fn sift_rs_r3_sr_read_ranges(
    sr: *const CStreamReader,
    r: *const CSrRange,
    n: i32,
    out_reads: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if n <= 0 {
            *out_reads = 0;
            return SiftStatus::Ok;
        }
        return_value(&mut *out_reads, |res| {
            op_io::sr_read_ranges(
                sr.cast_mut().cast(),
                r.cast_mut().cast(),
                i64::from(n),
                res,
                &mut *err,
            )
        })
    }
}
pub(crate) unsafe fn sift_rs_r3_sr_prefetch_multi(
    ranges: *const CMultiRange,
    n: i32,
    out_reads: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (reads0, max_blks) = unsafe {
        let cap = crate::c::sift_host_limit_get(
            c"prefetch_blocks".as_ptr(),
            SIFT_PREFETCH_MAX_BLKS as i64,
        )
        .clamp(1, SIFT_PREFETCH_MAX_BLKS as i64) as usize;
        (
            pg_syms::pgBufferUsage.shared_blks_read as u64,
            (q::sr_prefetch_lim() as usize).clamp(1, cap),
        )
    };
    let mut blks: Vec<u32> = Vec::with_capacity(max_blks);
    let count = n.max(0) as usize;
    for &mr in unsafe { sift_pg_base::guard::opt_slice(ranges, count) } {
        let sr = unsafe { &*mr.sr };
        let size = u64::from(sr.npages) * (SIFT_PAGE_PAYLOAD as u64);
        if mr.len == 0 || mr.off >= size {
            continue;
        }
        let len = mr.len.min(size - mr.off);
        let mut cur = sr.cur;
        let p0 = (mr.off / (SIFT_PAGE_PAYLOAD as u64)) as u32;
        let p1 = ((mr.off + len - 1) / (SIFT_PAGE_PAYLOAD as u64)) as u32;
        for p in p0..=p1 {
            blks.push(page_block(sr, p, &mut cur));
            if blks.len() >= max_blks {
                blks.sort_unstable();
                blks.dedup();
                st_try!(unsafe {
                    op_io::sr_multi_wave(
                        mr.sr.cast_mut().cast(),
                        blks.as_ptr().cast_mut().cast(),
                        blks.len() as i64,
                        err,
                    )
                });
                blks.clear();
            }
        }
    }
    if !blks.is_empty() && count > 0 {
        blks.sort_unstable();
        blks.dedup();
        let sr0 = unsafe { (*ranges).sr };
        st_try!(unsafe {
            op_io::sr_multi_wave(
                sr0.cast_mut().cast(),
                blks.as_ptr().cast_mut().cast(),
                blks.len() as i64,
                err,
            )
        });
    }
    let reads1 = unsafe { pg_syms::pgBufferUsage.shared_blks_read as u64 };
    unsafe { *out_reads = reads1.wrapping_sub(reads0) };
    SiftStatus::Ok
}
