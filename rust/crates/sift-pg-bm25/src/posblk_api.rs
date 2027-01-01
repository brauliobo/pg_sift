use crate::c::{sift_host_buffile_read_exact, sift_host_buffile_seek};
use crate::consts::BLK_RAW;
use crate::host::{call_host, check_interrupts_err, pg_alloc_res, pg_pfree, repalloc_res, unwrap_or_raise};
use crate::posblk::{sift_rs_posblk_encode, sift_rs_posblk_record_vec};
use crate::runs::RunSpool;
use crate::{SIFT_POS_EVERY, SiftPosBlk, SiftPosBuf, SiftPosBytes};
use sift_abi::HostBufFile;
use sift_abi::pg::BLCKSZ;
use sift_bm25::posting::posblk_stream::{
    PosStreamBits, PosblkStreamPlan, posblk_stream_plan, posblk_stream_put_gap, posblk_stream_write_preamble,
};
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
            pg_alloc_res(out.mcxt.as_ref(), bytes, false, false)
        } else {
            repalloc_res(crate::guard::opt_slice_mut(out.v.cast(), out.cap as usize * size_of::<u32>()), bytes, false)
        });
        out.v = nb.as_mut_ptr().cast();
        out.cap = cap;
    }
}
unsafe fn posbytes_grow(b: &mut SiftPosBytes, need: usize) -> Result<(), SiftError> {
    unsafe {
        if need <= b.cap {
            return Ok(());
        }
        let want = if b.cap > usize::MAX / 2 { usize::MAX } else { need.max(1024).max(b.cap * 2) };
        b.data = if b.data.is_null() {
            pg_alloc_res(b.mcxt.as_ref(), want, false, true)?.as_mut_ptr().cast()
        } else {
            repalloc_res(crate::guard::opt_slice_mut(b.data.cast(), b.cap), want, true)?.as_mut_ptr().cast()
        };
        b.cap = want;
        Ok(())
    }
}
unsafe fn append_vec_to_posbytes(out: &mut SiftPosBytes, bytes: &[u8]) -> Result<(), SiftError> {
    let need = out.len.checked_add(bytes.len());
    let need = need.ok_or_else(|| SiftError::oom("posbytes overflow", "reduce document position count"))?;
    unsafe {
        posbytes_grow(out, need)?;
        if !bytes.is_empty() {
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), out.data.add(out.len), bytes.len());
        }
    }
    out.len = need;
    Ok(())
}
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
pub(crate) fn sift_posblk_put(bytes: &[u8], k: u32, out: &mut SiftPosBytes) {
    let encoded = unwrap_or_raise(sift_rs_posblk_encode(bytes, k));
    unwrap_or_raise(unsafe { append_vec_to_posbytes(out, &encoded) });
}
pub unsafe fn sift_posblk_record(bk: &mut SiftPosBlk, i: u32, out: &mut SiftPosBytes) -> bool {
    unsafe {
        let Some(record) = sift_rs_posblk_record_vec(bk, i) else {
            return false;
        };
        unwrap_or_raise(append_vec_to_posbytes(out, &record));
        true
    }
}
#[cfg(feature = "host-pg")]
#[cfg(feature = "testing")]
pub(crate) fn sift_posblk_leb(bytes: &[u8], k: u32, out: &mut SiftPosBytes, lend: &mut [usize]) -> bool {
    let mut bk: SiftPosBlk = FromZeros::new_zeroed();
    if !crate::posblk::sift_posblk_open(&mut bk, bytes, k) {
        return false;
    }
    for i in 0..k {
        if !unsafe { sift_posblk_record(&mut bk, i, out) } {
            return false;
        }
        lend[i as usize] = out.len;
    }
    true
}
fn pos_bits_flush(w: &mut PosStreamBits, dst: &RunSpool, pad: bool) -> Result<u64, SiftError> {
    if pad {
        w.flush_pad();
    }
    let bytes = w.take_bytes();
    if !bytes.is_empty() {
        dst.write(&bytes)?;
    }
    Ok(bytes.len() as u64)
}
unsafe fn pos_file_leb(file: &mut HostBufFile) -> Result<u32, SiftError> {
    let (mut v, mut bits) = (0u32, 0u32);
    loop {
        let mut byte = 0u8;
        call_host(|eb| unsafe { sift_host_buffile_read_exact(core::ptr::from_mut(file), &mut byte, 1, eb) })?;
        if bits >= 35 {
            return Err(SiftError::invariant("sift: invalid spooled position varint"));
        }
        v |= u32::from(byte & 0x7F) << bits;
        if (byte & 0x80) == 0 {
            return Ok(v);
        }
        bits += 7;
    }
}
unsafe fn pos_file_first_and_gaps(file: &mut HostBufFile) -> Result<(u32, u32), SiftError> {
    unsafe {
        let f = pos_file_leb(file)?;
        let g = if (f & 1) != 0 { pos_file_leb(file)? + 1 } else { 0 };
        Ok((f >> 1, g))
    }
}
unsafe fn pos_stream_gaps(
    src: &mut HostBufFile,
    k: u32,
    w: &mut PosStreamBits,
    dst: &RunSpool,
    kr: i32,
    upper: bool,
) -> Result<u64, SiftError> {
    unsafe {
        let mut flushed = 0u64;
        for _ in 0..k {
            let (_first, gaps) = pos_file_first_and_gaps(src)?;
            for j in 0..gaps {
                let gap = pos_file_leb(src)?;
                posblk_stream_put_gap(w, gap, kr.max(0) as u32, upper);
                if w.buffered_len() >= BLCKSZ {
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
    src: &mut sift_pg_base::abi::engine::CStreamWriter,
    dst: &RunSpool,
    len: usize,
    k: u32,
) -> Result<usize, SiftError> {
    unsafe {
        let file = &mut *core::ptr::from_mut(src).cast::<HostBufFile>();
        call_host(|eb| sift_host_buffile_seek(core::ptr::from_mut(file), 0, 0, SEEK_SET, eb))?;
        if len <= 1024 * 1024 {
            let raw = pg_alloc_res(None, len.max(1), false, false)?.as_mut_ptr().cast::<u8>();
            if len > 0
                && let Err(e) = call_host(|eb| sift_host_buffile_read_exact(core::ptr::from_mut(file), raw, len, eb))
            {
                pg_pfree(raw);
                return Err(e);
            }
            let encoded = sift_rs_posblk_encode(opt_slice(raw, len), k);
            pg_pfree(raw);
            let encoded = encoded?;
            dst.write(&encoded)?;
            return Ok(encoded.len());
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
        let plan = posblk_stream_plan(&first[..k as usize], &count[..k as usize], ngaps, sum, len);
        let Some(PosblkStreamPlan { header, width, multi, kr, .. }) = plan else {
            call_host(|eb| sift_host_buffile_seek(core::ptr::from_mut(file), 0, 0, SEEK_SET, eb))?;
            dst.write(&[BLK_RAW])?;
            let mut buf = [0u8; BLCKSZ];
            let mut left = len;
            while left > 0 {
                check_interrupts_err()?;
                let take = left.min(BLCKSZ);
                call_host(|eb| sift_host_buffile_read_exact(core::ptr::from_mut(file), buf.as_mut_ptr(), take, eb))?;
                dst.write(&buf[..take])?;
                left -= take;
            }
            return Ok(len + 1);
        };
        let kr = kr as i32;
        dst.write(&[header])?;
        let mut w = PosStreamBits::with_capacity(8192);
        let preamble = PosblkStreamPlan { header, width, multi, kr: kr.max(0) as u32 };
        posblk_stream_write_preamble(&mut w, preamble, &first[..k as usize], &count[..k as usize]);
        let res = (|| -> Result<u64, SiftError> {
            let mut written = 0u64;
            if multi != 0 {
                if kr != 0 {
                    call_host(|eb| sift_host_buffile_seek(core::ptr::from_mut(file), 0, 0, SEEK_SET, eb))?;
                    written += pos_stream_gaps(file, k, &mut w, dst, kr, false)?;
                }
                call_host(|eb| sift_host_buffile_seek(core::ptr::from_mut(file), 0, 0, SEEK_SET, eb))?;
                written += pos_stream_gaps(file, k, &mut w, dst, kr, true)?;
            }
            written += pos_bits_flush(&mut w, dst, true)?;
            Ok(written)
        })();
        Ok((1 + res?) as usize)
    }
}
