use crate::c::{sift_host_buffile_read_exact, sift_host_buffile_seek};
use crate::consts::BLK_RAW;
use crate::host::{
    call_host, check_interrupts_err, pg_alloc_res, pg_mcxt_current, pg_pfree, repalloc_res,
    spool_write, unwrap_or_raise,
};
use crate::pos_phrase::{
    sift_rs_posblk_bits_free, sift_rs_posblk_bits_gap, sift_rs_posblk_bits_new,
    sift_rs_posblk_bits_preamble, sift_rs_posblk_bits_take, sift_rs_posblk_stream_plan,
};
use crate::posblk::{sift_rs_posblk_encode, sift_rs_posblk_record_vec, sift_rs_vec_u8_free};
#[cfg(all(feature = "host-pg", feature = "testing"))]
use crate::query_api::check_bm25;
use crate::{SIFT_POS_EVERY, SiftPosBlk, SiftPosBuf, SiftPosBytes};
use core::ptr;
use sift_abi::HostBufFile;
use sift_abi::pg::BLCKSZ;
use sift_bm25::posting::posblk_stream::PosStreamBits;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SEEK_SET;
use sift_pg_base::guard::opt_slice;
#[cfg(all(feature = "host-pg", feature = "testing"))]
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_posbuf_grow(out: &mut SiftPosBuf, n: u32) {
    unsafe {
        let cap = n.max(64).max(out.cap.saturating_mul(2));
        let bytes = (cap as usize) * core::mem::size_of::<u32>();
        let nb = unwrap_or_raise(if out.v.is_null() {
            let cx = if out.mcxt.is_null() {
                pg_mcxt_current()
            } else {
                out.mcxt
            };
            pg_alloc_res(cx, bytes, false, false)
        } else {
            repalloc_res(out.v, bytes, false)
        });
        out.v = nb;
        out.cap = cap;
    }
}
unsafe fn posbytes_grow(b: &mut SiftPosBytes, need: usize) -> Result<(), SiftError> {
    unsafe {
        if need <= b.cap {
            return Ok(());
        }
        let want = if b.cap > usize::MAX / 2 {
            usize::MAX
        } else {
            need.max(1024).max(b.cap * 2)
        };
        b.data = if b.data.is_null() {
            let cx = if b.mcxt.is_null() {
                pg_mcxt_current()
            } else {
                b.mcxt
            };
            pg_alloc_res(cx, want, false, true)?
        } else {
            repalloc_res(b.data, want, true)?
        };
        b.cap = want;
        Ok(())
    }
}
unsafe fn append_vec_to_posbytes(
    out: *mut SiftPosBytes,
    vec: *mut u8,
    vlen: usize,
    vcap: usize,
) -> Result<(), SiftError> {
    unsafe {
        let Some(need) = (*out).len.checked_add(vlen) else {
            sift_rs_vec_u8_free(vec, vlen, vcap);
            return Err(SiftError::oom("posbytes overflow", "reduce document position count"));
        };
        let res = posbytes_grow(&mut *out, need);
        if res.is_ok() {
            if vlen > 0 {
                sift_pg_base::guard::copy_opt(vec, (*out).data.add((*out).len), vlen);
            }
            (*out).len += vlen;
        }
        sift_rs_vec_u8_free(vec, vlen, vcap);
        res
    }
}
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_posblk_put(p: *const u8, len: usize, k: u32, out: *mut SiftPosBytes) {
    unsafe {
        let (mut vec, mut vlen, mut vcap) = (ptr::null_mut(), 0usize, 0usize);
        let mut eb = sift_abi::SiftErrBuf::default();
        let st = sift_rs_posblk_encode(p, len, k, &mut vec, &mut vlen, &mut vcap, &mut eb);
        check_bm25(st, &eb);
        unwrap_or_raise(append_vec_to_posbytes(out, vec, vlen, vcap));
    }
}
pub unsafe fn sift_posblk_record(bk: *mut SiftPosBlk, i: u32, out: *mut SiftPosBytes) -> bool {
    unsafe {
        let (mut vec, mut vlen, mut vcap) = (ptr::null_mut(), 0usize, 0usize);
        if !sift_rs_posblk_record_vec(bk, i, &mut vec, &mut vlen, &mut vcap) {
            return false;
        }
        unwrap_or_raise(append_vec_to_posbytes(out, vec, vlen, vcap));
        true
    }
}
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_posblk_leb(
    b: *const u8,
    len: u32,
    k: u32,
    out: *mut SiftPosBytes,
    lend: *mut usize,
) -> bool {
    unsafe {
        let mut bk: SiftPosBlk = FromZeros::new_zeroed();
        if !crate::posblk::sift_posblk_open(&raw mut bk, b, len, k) {
            return false;
        }
        let bk = &mut bk;
        for i in 0..k {
            if !sift_posblk_record(bk, i, out) {
                return false;
            }
            *lend.add(i as usize) = (*out).len;
        }
        true
    }
}
unsafe fn pos_bits_flush(w: *mut PosStreamBits, dst: *mut u8, pad: bool) -> Result<u64, SiftError> {
    let (mut vec, mut vlen, mut vcap) = (ptr::null_mut(), 0usize, 0usize);
    unsafe {
        sift_rs_posblk_bits_take(w, pad, &mut vec, &mut vlen, &mut vcap);
        let res = if vlen > 0 {
            spool_write(dst.cast(), vec.cast(), vlen)
        } else {
            Ok(())
        };
        sift_rs_vec_u8_free(vec, vlen, vcap);
        res?;
        Ok(vlen as u64)
    }
}
unsafe fn pos_file_leb(file: *mut HostBufFile) -> Result<u32, SiftError> {
    let (mut v, mut bits) = (0u32, 0u32);
    loop {
        let mut byte = 0u8;
        call_host(|eb| unsafe { sift_host_buffile_read_exact(file, &mut byte, 1, eb) })?;
        if bits >= 35 {
            return Err(SiftError::invariant(
                "sift: invalid spooled position varint",
            ));
        }
        v |= u32::from(byte & 0x7F) << bits;
        if (byte & 0x80) == 0 {
            return Ok(v);
        }
        bits += 7;
    }
}
unsafe fn pos_file_first_and_gaps(file: *mut HostBufFile) -> Result<(u32, u32), SiftError> {
    unsafe {
        let f = pos_file_leb(file)?;
        let g = if (f & 1) != 0 {
            pos_file_leb(file)? + 1
        } else {
            0
        };
        Ok((f >> 1, g))
    }
}
unsafe fn pos_stream_gaps(
    src: *mut HostBufFile,
    k: u32,
    w: *mut PosStreamBits,
    dst: *mut u8,
    kr: i32,
    upper: bool,
) -> Result<u64, SiftError> {
    unsafe {
        let mut flushed = 0u64;
        for _ in 0..k {
            let (_first, gaps) = pos_file_first_and_gaps(src)?;
            for j in 0..gaps {
                let gap = pos_file_leb(src)?;
                if sift_rs_posblk_bits_gap(w, gap, kr, upper) >= BLCKSZ {
                    flushed += pos_bits_flush(w, dst, false)?;
                }
                if (j & 8191) == 0 {
                    check_interrupts_err()?;
                }
            }
        }
        Ok(flushed)
    }
}
pub(crate) unsafe fn posblk_stream(
    src: *mut sift_pg_base::abi::engine::CStreamWriter,
    dst: *mut u8,
    len: usize,
    k: u32,
) -> Result<usize, SiftError> {
    unsafe {
        let file = src.cast::<HostBufFile>();
        call_host(|eb| sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb))?;
        if len <= 1024 * 1024 {
            let raw = pg_alloc_res::<u8>(pg_mcxt_current(), len.max(1), false, false)?;
            if len > 0
                && let Err(e) = call_host(|eb| sift_host_buffile_read_exact(file, raw, len, eb))
            {
                pg_pfree(raw);
                return Err(e);
            }
            let (mut vec, mut vlen, mut vcap) = (ptr::null_mut(), 0usize, 0usize);
            let enc = call_host(|eb| {
                sift_rs_posblk_encode(raw, len, k, &mut vec, &mut vlen, &mut vcap, eb)
            });
            pg_pfree(raw);
            enc?;
            let wres = spool_write(dst.cast(), vec.cast(), vlen);
            sift_rs_vec_u8_free(vec, vlen, vcap);
            wres?;
            return Ok(vlen);
        }
        let mut first = [0u32; SIFT_POS_EVERY];
        let mut count = [0u32; SIFT_POS_EVERY];
        let (mut ngaps, mut sum) = (0u32, 0u64);
        for i in 0..(k as usize) {
            let (f, g) = pos_file_first_and_gaps(file)?;
            first[i] = f;
            count[i] = g;
            ngaps += g;
            for j in 0..g {
                sum += u64::from(pos_file_leb(file)?);
                if (j & 8191) == 0 {
                    check_interrupts_err()?;
                }
            }
        }
        let (mut header, mut width, mut multi, mut kr) = (0u8, 0u32, 0u32, 0i32);
        if !sift_rs_posblk_stream_plan(
            &first[..k as usize],
            &count[..k as usize],
            ngaps,
            sum,
            len,
            &mut header,
            &mut width,
            &mut multi,
            &mut kr,
        ) {
            call_host(|eb| sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb))?;
            let raw_hdr = BLK_RAW;
            spool_write(dst.cast(), (&raw const raw_hdr).cast(), 1)?;
            let mut buf = [0u8; BLCKSZ];
            let mut left = len;
            while left > 0 {
                check_interrupts_err()?;
                let take = left.min(BLCKSZ);
                call_host(|eb| sift_host_buffile_read_exact(file, buf.as_mut_ptr(), take, eb))?;
                spool_write(dst.cast(), buf.as_ptr().cast(), take)?;
                left -= take;
            }
            return Ok(len + 1);
        }
        spool_write(dst.cast(), (&raw const header).cast(), 1)?;
        let w = sift_rs_posblk_bits_new();
        sift_rs_posblk_bits_preamble(
            w,
            header,
            width,
            multi,
            kr,
            opt_slice(first.as_ptr(), k as usize),
            opt_slice(count.as_ptr(), k as usize),
        );
        let res = (|| -> Result<u64, SiftError> {
            let mut written = 0u64;
            if multi != 0 {
                if kr != 0 {
                    call_host(|eb| sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb))?;
                    written += pos_stream_gaps(file, k, w, dst, kr, false)?;
                }
                call_host(|eb| sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb))?;
                written += pos_stream_gaps(file, k, w, dst, kr, true)?;
            }
            written += pos_bits_flush(w, dst, true)?;
            Ok(written)
        })();
        sift_rs_posblk_bits_free(w);
        Ok((1 + res?) as usize)
    }
}
