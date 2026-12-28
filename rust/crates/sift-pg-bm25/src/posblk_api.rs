use crate::c::{sift_host_buffile_read_exact, sift_host_buffile_seek};
use crate::consts::BLK_RAW;
use crate::host::{
    check_interrupts, pg_alloc, pg_mcxt_current, pg_pfree, pg_repalloc, pg_spool_write, set_err,
};
use crate::pos_phrase::{
    SiftRsPosblkStreamPlanArgs, sift_rs_posblk_bits_free, sift_rs_posblk_bits_gap,
    sift_rs_posblk_bits_new, sift_rs_posblk_bits_preamble, sift_rs_posblk_bits_take,
    sift_rs_posblk_stream_plan,
};
use crate::posblk::{sift_rs_posblk_encode, sift_rs_posblk_record_vec, sift_rs_vec_u8_free};
#[cfg(all(feature = "host-pg", feature = "testing"))]
use crate::query_api::check_bm25;
use crate::query_api::check_r3;
use crate::{SIFT_POS_EVERY, SiftPosBlk, SiftPosBuf, SiftPosBytes};
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_bm25::posting::posblk_stream::PosStreamBits;
use sift_pg_base::abi::consts::SEEK_SET;
use sift_pg_base::guard::opt_slice;
#[cfg(all(feature = "host-pg", feature = "testing"))]
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_posbuf_grow(out: &mut SiftPosBuf, n: u32) {
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        let cap = n.max(64).max(out.cap.saturating_mul(2));
        let bytes = (cap as usize) * core::mem::size_of::<u32>();
        let mut nb = ptr::null_mut();
        let ast = if out.v.is_null() {
            let cx = if out.mcxt.is_null() {
                pg_mcxt_current()
            } else {
                out.mcxt
            };
            pg_alloc(cx, bytes, false, false, &mut nb, &mut eb)
        } else {
            pg_repalloc(out.v.cast(), bytes, false, &mut nb, &mut eb)
        };
        if ast == SiftStatus::Ok {
            out.v = nb.cast::<u32>();
            out.cap = cap;
        }
        ast
    };
    check_r3(st, &eb);
}
unsafe fn posbytes_grow(b: &mut SiftPosBytes, need: usize, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if need <= b.cap {
            return SiftStatus::Ok;
        }
        let want = if b.cap > usize::MAX / 2 {
            usize::MAX
        } else {
            need.max(1024).max(b.cap * 2)
        };
        let mut nb = ptr::null_mut();
        let st = if b.data.is_null() {
            let cx = if b.mcxt.is_null() {
                pg_mcxt_current()
            } else {
                b.mcxt
            };
            pg_alloc(cx, want, false, true, &mut nb, eb)
        } else {
            pg_repalloc(b.data.cast(), want, true, &mut nb, eb)
        };
        if st == SiftStatus::Ok {
            b.data = nb.cast::<u8>();
            b.cap = want;
        }
        st
    }
}
unsafe fn append_vec_to_posbytes(
    out: *mut SiftPosBytes,
    vec: *mut u8,
    vlen: usize,
    vcap: usize,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let gst = posbytes_grow(&mut *(out), (*out).len + vlen, eb);
        if gst == SiftStatus::Ok {
            if vlen > 0 {
                ptr::copy_nonoverlapping(vec, (*out).data.add((*out).len), vlen);
            }
            (*out).len += vlen;
        }
        sift_rs_vec_u8_free(vec, vlen, vcap);
        gst
    }
}
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_posblk_put(p: *const u8, len: usize, k: u32, out: *mut SiftPosBytes) {
    unsafe {
        let (mut vec, mut vlen, mut vcap) = (ptr::null_mut(), 0usize, 0usize);
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_posblk_encode(p, len, k, &mut vec, &mut vlen, &mut vcap, &mut eb);
        check_bm25(st, &eb);
        let gst = append_vec_to_posbytes(out, vec, vlen, vcap, &mut eb);
        check_r3(gst, &eb);
    }
}
pub unsafe fn sift_posblk_record(bk: *mut SiftPosBlk, i: u32, out: *mut SiftPosBytes) -> bool {
    unsafe {
        let (mut vec, mut vlen, mut vcap) = (ptr::null_mut(), 0usize, 0usize);
        let ok = sift_rs_posblk_record_vec(bk, i, &mut vec, &mut vlen, &mut vcap);
        if !ok {
            return false;
        }
        let mut eb = SiftErrBuf::default();
        let gst = append_vec_to_posbytes(out, vec, vlen, vcap, &mut eb);
        check_r3(gst, &eb);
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
unsafe fn pos_bits_flush(
    w: *mut PosStreamBits,
    dst: *mut u8,
    pad: bool,
    flushed: &mut u64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let (mut vec, mut vlen, mut vcap) = (ptr::null_mut(), 0usize, 0usize);
    unsafe {
        sift_rs_posblk_bits_take(w, pad, &mut vec, &mut vlen, &mut vcap);
        let st = if vlen > 0 {
            pg_spool_write(dst.cast(), vec.cast(), vlen, eb)
        } else {
            SiftStatus::Ok
        };
        sift_rs_vec_u8_free(vec, vlen, vcap);
        *flushed = vlen as u64;
        st
    }
}
unsafe fn pos_file_leb(file: *mut HostBufFile, out_v: &mut u32, eb: &mut SiftErrBuf) -> SiftStatus {
    let (mut v, mut bits) = (0u32, 0u32);
    loop {
        let mut byte = 0u8;
        crate::try_status!(unsafe { sift_host_buffile_read_exact(file, &mut byte, 1, eb) });
        if bits >= 35 {
            return set_err(
                eb,
                SiftStatus::ErrInvariant,
                "sift: invalid spooled position varint",
            );
        }
        v |= u32::from(byte & 0x7F) << bits;
        if (byte & 0x80) == 0 {
            *out_v = v;
            return SiftStatus::Ok;
        }
        bits += 7;
    }
}
unsafe fn pos_file_first_and_gaps(
    file: *mut HostBufFile,
    first_out: &mut u32,
    gaps_out: &mut u32,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut f = 0u32;
        crate::try_status!(pos_file_leb(file, &mut f, eb));
        let g = if (f & 1) != 0 {
            let mut gv = 0u32;
            crate::try_status!(pos_file_leb(file, &mut gv, eb));
            gv + 1
        } else {
            0
        };
        *first_out = f >> 1;
        *gaps_out = g;
        SiftStatus::Ok
    }
}
struct PosStreamGapsArgs<'a0, 'a1> {
    flushed_out: &'a0 mut u64,
    eb: &'a1 mut SiftErrBuf,
}
unsafe fn pos_stream_gaps(
    src: *mut HostBufFile,
    k: u32,
    w: *mut PosStreamBits,
    dst: *mut u8,
    kr: i32,
    upper: bool,
    PosStreamGapsArgs { flushed_out, eb }: PosStreamGapsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut flushed = 0u64;
        for _ in 0..k {
            let (mut first, mut gaps) = (0u32, 0u32);
            crate::try_status!(pos_file_first_and_gaps(src, &mut first, &mut gaps, eb));
            for j in 0..gaps {
                let mut gap = 0u32;
                crate::try_status!(pos_file_leb(src, &mut gap, eb));
                if sift_rs_posblk_bits_gap(w, gap, kr, upper) >= BLCKSZ {
                    let mut f = 0u64;
                    crate::try_status!(pos_bits_flush(w, dst, false, &mut f, eb));
                    flushed += f;
                }
                if (j & 8191) == 0
                    && let Err(ist) = check_interrupts(eb)
                {
                    return ist;
                }
            }
        }
        *flushed_out = flushed;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn posblk_stream_status(
    src: *mut sift_pg_base::abi::engine::CStreamWriter,
    dst: *mut u8,
    len: usize,
    k: u32,
    written_out: *mut usize,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let file = src.cast::<HostBufFile>();
        crate::try_status!(sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb));
        if len <= 1024 * 1024 {
            let mut raw_ptr = ptr::null_mut();
            crate::try_status!(pg_alloc(
                pg_mcxt_current(),
                len.max(1),
                false,
                false,
                &mut raw_ptr,
                eb,
            ));
            let raw = raw_ptr.cast::<u8>();
            if len > 0 {
                let rst = sift_host_buffile_read_exact(file, raw, len, eb);
                if rst != SiftStatus::Ok {
                    pg_pfree(raw_ptr);
                    return rst;
                }
            }
            let (mut vec, mut vlen, mut vcap) = (ptr::null_mut(), 0usize, 0usize);
            let est = sift_rs_posblk_encode(raw, len, k, &mut vec, &mut vlen, &mut vcap, eb);
            pg_pfree(raw_ptr);
            sift_pg_base::try_status!(est);
            let wst = {
                let wst = pg_spool_write(dst.cast(), vec.cast(), vlen, eb);
                sift_rs_vec_u8_free(vec, vlen, vcap);
                wst
            };
            if wst == SiftStatus::Ok {
                *written_out = vlen;
            }
            return wst;
        }
        let mut first = [0u32; SIFT_POS_EVERY];
        let mut count = [0u32; SIFT_POS_EVERY];
        let (mut ngaps, mut sum) = (0u32, 0u64);
        for i in 0..(k as usize) {
            let (mut f, mut g) = (0u32, 0u32);
            crate::try_status!(pos_file_first_and_gaps(file, &mut f, &mut g, eb));
            first[i] = f;
            count[i] = g;
            ngaps += g;
            for j in 0..g {
                let mut gap = 0u32;
                crate::try_status!(pos_file_leb(file, &mut gap, eb));
                sum += u64::from(gap);
                if (j & 8191) == 0
                    && let Err(ist) = check_interrupts(eb)
                {
                    return ist;
                }
            }
        }
        let (mut header, mut width, mut multi, mut kr) = (0u8, 0u32, 0u32, 0i32);
        let pack = sift_rs_posblk_stream_plan(SiftRsPosblkStreamPlanArgs {
            fs: &first[..k as usize],
            cs: &count[..k as usize],
            ngaps,
            sum,
            raw_len: len,
            header_out: &mut header,
            width_out: &mut width,
            multi_out: &mut multi,
            kr_out: &mut kr,
        });
        if !pack {
            crate::try_status!(sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb));
            let raw_hdr = BLK_RAW;
            crate::try_status!(pg_spool_write(
                dst.cast(),
                (&raw const raw_hdr).cast(),
                1,
                eb
            ));
            let mut buf = [0u8; BLCKSZ];
            let mut left = len;
            while left > 0 {
                if let Err(ist) = check_interrupts(eb) {
                    return ist;
                }
                let take = left.min(BLCKSZ);
                crate::try_status!({
                    let st1 = sift_host_buffile_read_exact(file, buf.as_mut_ptr(), take, eb);
                    if st1 != SiftStatus::Ok {
                        st1
                    } else {
                        pg_spool_write(dst.cast(), buf.as_ptr().cast(), take, eb)
                    }
                });
                left -= take;
            }
            *written_out = len + 1;
            return SiftStatus::Ok;
        }
        crate::try_status!(pg_spool_write(
            dst.cast(),
            (&raw const header).cast(),
            1,
            eb
        ));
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
        let mut written = 0u64;
        if multi != 0 {
            if kr != 0 {
                let st1 = sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb);
                if st1 != SiftStatus::Ok {
                    sift_rs_posblk_bits_free(w);
                    return st1;
                }
                let mut f = 0u64;
                let st2 = pos_stream_gaps(
                    file,
                    k,
                    w,
                    dst,
                    kr,
                    false,
                    PosStreamGapsArgs {
                        flushed_out: &mut f,
                        eb,
                    },
                );
                if st2 != SiftStatus::Ok {
                    sift_rs_posblk_bits_free(w);
                    return st2;
                }
                written += f;
            }
            let st1 = sift_host_buffile_seek(file, 0, 0, SEEK_SET, eb);
            if st1 != SiftStatus::Ok {
                sift_rs_posblk_bits_free(w);
                return st1;
            }
            let mut f = 0u64;
            let st2 = pos_stream_gaps(
                file,
                k,
                w,
                dst,
                kr,
                true,
                PosStreamGapsArgs {
                    flushed_out: &mut f,
                    eb,
                },
            );
            if st2 != SiftStatus::Ok {
                sift_rs_posblk_bits_free(w);
                return st2;
            }
            written += f;
        }
        let mut f = 0u64;
        crate::try_status!({
            let fst = pos_bits_flush(w, dst, true, &mut f, eb);
            sift_rs_posblk_bits_free(w);
            fst
        });
        written += f;
        *written_out = (1 + written) as usize;
        SiftStatus::Ok
    }
}
