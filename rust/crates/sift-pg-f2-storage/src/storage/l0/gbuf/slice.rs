use crate::f2::storage::abi::base::sift_f2d_alloc_huge;
use crate::f2::storage::abi::granule::CChunkRef;
use crate::f2::storage::common::{corrupt_err, maxalign_u64};
use crate::f2::storage::granule::part::CLazyGranule;
use crate::f2::storage::granule::part::read_exports::sift_r3_lazy_granule_load;
use crate::f2::storage::l0::gbuf::{
    CByteRange, CSiftF2GranuleBuf, SEC_GRANULES, SIFT_GBUF_SLICE_BATCH_BYTES, SIFT_IOS_MAINT_SEQ, SIFT_IOS_SELECTIVE,
    SIFT_PAGE_PAYLOAD,
};
use crate::manifest::pg_io::pg_call_res;
use crate::storage::part::base::api::sift_part_section;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_col::host::types::CSiftPart;
fn uncached(part: &CSiftPart) -> CSiftPart {
    let mut copy = part.clone();
    copy.read_page = ptr::null_mut();
    copy.read_page_mask = 0;
    copy
}
#[derive(Copy, Clone)]
struct SliceReq {
    chunk: usize,
    off: u32,
    len: u32,
}
#[inline]
fn slice_prefix_len(base: u64, hdrlen: u32, data_len: u32) -> u32 {
    let rem_page = (SIFT_PAGE_PAYLOAD as u64) - ((base + hdrlen as u64 - 1) % (SIFT_PAGE_PAYLOAD as u64)) - 1;
    hdrlen + ((data_len - hdrlen) as u64).min(rem_page) as u32
}
fn read_slice_batch(
    rel: &HostRel,
    part: &CSiftPart,
    gb: &CSiftF2GranuleBuf,
    reqs: &[SliceReq],
) -> Result<u64, SiftError> {
    unsafe {
        let cx = &*gb.cx.cast::<sift_abi::HostMemCtx>();
        let copy = uncached(part);
        let reader = sift_pg_col::host::types::OpenPart::borrow(&copy).map(crate::storage::abi::PartViewRef::from)?;
        let (prefix_len, gran_base) = (gb.prefix_len.get(), gb.gran_base.get());
        let rec_sl = sift_pg_base::guard::opt_slice(gb.rec.get().cast::<u8>(), prefix_len as usize);
        let slices = sift_pg_base::guard::opt_slice_mut(gb.chunk_slices.get(), gb.nchunks.get() as usize);
        let maint = gb.maint_io.get();
        if reqs.len() == 1 {
            let r = reqs[0];
            let buf = sift_f2d_alloc_huge(Some(cx), (r.len as usize).max(1), false)?.into_raw().cast::<u8>();
            let buf_sl = sift_pg_base::guard::opt_slice_mut(buf, r.len as usize);
            let have = if r.off < prefix_len { r.len.min(prefix_len - r.off) } else { 0 };
            if have > 0 {
                buf_sl[..have as usize].copy_from_slice(&rec_sl[r.off as usize..(r.off + have) as usize]);
            }
            let mut total_read = 0u64;
            if have < r.len {
                let rem = r.len - have;
                let dst = &mut buf_sl[have as usize..];
                let off = gran_base + u64::from(r.off) + u64::from(have);
                if maint {
                    reader.read_ranges(rel, &[CByteRange { off, len: rem, dst_off: 0 }], dst, SIFT_IOS_MAINT_SEQ)?;
                } else {
                    reader.read_bytes(rel, off, dst)?;
                }
                total_read += rem as u64;
            }
            slices[r.chunk] = buf.cast::<c_char>();
            return Ok(total_read);
        }
        let n = reqs.len();
        let mut ranges = Vec::with_capacity(n);
        let mut have = vec![0u32; n];
        let mut dst_off = vec![0u32; n];
        let mut stage_len = 0u64;
        let mut read_bytes = 0u64;
        for (i, r) in reqs.iter().enumerate() {
            have[i] = if r.off < prefix_len { r.len.min(prefix_len - r.off) } else { 0 };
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
        let mut stage_sl: &mut [u8] = &mut [];
        let mut total_read = 0u64;
        if !ranges.is_empty() {
            let stage = sift_f2d_alloc_huge(Some(cx), (stage_len as usize).max(1), false)?.into_raw().cast::<u8>();
            stage_sl = sift_pg_base::guard::opt_slice_mut(stage, stage_len as usize);
            let mode = if maint { SIFT_IOS_MAINT_SEQ } else { SIFT_IOS_SELECTIVE };
            reader.read_ranges(rel, &ranges, stage_sl, mode)?;
            total_read = read_bytes;
        }
        for (i, r) in reqs.iter().enumerate() {
            let so = dst_off[i] as usize;
            if have[i] == 0 {
                slices[r.chunk] = stage_sl[so..].as_mut_ptr().cast::<c_char>();
            } else {
                let buf = sift_f2d_alloc_huge(Some(cx), (r.len as usize).max(1), false)?.into_raw().cast::<u8>();
                let buf_sl = sift_pg_base::guard::opt_slice_mut(buf, r.len as usize);
                let hv = have[i] as usize;
                buf_sl[..hv].copy_from_slice(&rec_sl[r.off as usize..r.off as usize + hv]);
                if have[i] < r.len {
                    buf_sl[hv..].copy_from_slice(&stage_sl[so..so + (r.len - have[i]) as usize]);
                }
                slices[r.chunk] = buf.cast::<c_char>();
            }
        }
        Ok(total_read)
    }
}
#[cfg(all(feature = "host-pg", feature = "testing"))]
unsafe extern "C" {
    static mut sift_test_col_read_fail: c_int;
}
/// Fails the read that `sift.test_col_read_fail` counts down to.
#[cfg(all(feature = "host-pg", feature = "testing"))]
fn fail_counted_read() -> Result<(), SiftError> {
    // SAFETY: only the thread of the backend reads and sets the variable.
    let left = unsafe { &mut *&raw mut sift_test_col_read_fail };
    let fails = *left == 1;
    *left = (*left - 1).max(0);
    if fails {
        let canceled = sift_col_am::am_orch::make_sqlstate(b'5', b'7', b'0', b'1', b'4') as u32;
        return Err(SiftError::host_sqlstate(canceled, "sift test: the read of a chunk failed"));
    }
    Ok(())
}
pub(crate) fn ensure_chunks(rel: &HostRel, gb: &CSiftF2GranuleBuf, chunks: &[c_int]) -> Result<u64, SiftError> {
    unsafe {
        if chunks.is_empty() {
            return Ok(0);
        }
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        fail_counted_read()?;
        let slices = gb.chunk_slices.get();
        if slices.is_null() {
            let lazy = gb.lazy;
            if lazy.is_null() {
                return Ok(0);
            }
            return sift_r3_lazy_granule_load(rel, &mut *lazy.cast::<CLazyGranule>(), chunks);
        }
        let (total_chunks, prefix_len, rec) = (gb.nchunks.get(), gb.prefix_len.get(), gb.rec.get());
        let slices = sift_pg_base::guard::opt_slice_mut(slices, total_chunks as usize);
        let chunks_sl = sift_pg_base::guard::opt_slice(gb.view.hdr.add(1).cast::<CChunkRef>(), total_chunks as usize);
        let rec_sl = sift_pg_base::guard::opt_slice(rec.cast::<u8>(), prefix_len as usize);
        let mut reqs: Vec<SliceReq> = Vec::with_capacity(chunks.len());
        for &c in chunks {
            if c < 0 || (c as u32) >= total_chunks || !slices[c as usize].is_null() {
                continue;
            }
            let r = &chunks_sl[c as usize];
            if r.len == 0 {
                slices[c as usize] = rec;
                continue;
            }
            if (r.off as u64) + (r.len as u64) <= prefix_len as u64 {
                slices[c as usize] = rec_sl[r.off as usize..].as_ptr().cast_mut().cast();
                continue;
            }
            if !reqs.iter().any(|x| x.chunk == c as usize) {
                reqs.push(SliceReq { chunk: c as usize, off: r.off, len: r.len });
            }
        }
        if reqs.is_empty() {
            return Ok(0);
        }
        if reqs.len() > 1 {
            sift_host::sort::sort_unstable_by_key(&mut reqs[..], |r| r.off);
        }
        let part = (*gb.pin).part_ptr();
        let mut bytes_read = 0u64;
        let mut from = 0usize;
        while from != reqs.len() {
            let mut batch = reqs[from].len as u64;
            let mut to = from + 1;
            for (idx, req) in reqs.iter().enumerate().skip(from + 1) {
                if batch + req.len as u64 > SIFT_GBUF_SLICE_BATCH_BYTES {
                    break;
                }
                batch += req.len as u64;
                to = idx + 1;
            }
            bytes_read += read_slice_batch(rel, &*part.cast(), gb, &reqs[from..to])?;
            from = to;
        }
        Ok(bytes_read)
    }
}
pub fn sift_f2_gbuf_load_maint(rel: &HostRel, gb: &CSiftF2GranuleBuf) {
    pg_call_res(Some(rel), || {
        gb.maint_io.set(true);
        let chunks: Vec<_> = (0..gb.nchunks.get() as c_int).collect();
        ensure_chunks(rel, gb, &chunks).map(|_| ())
    })
}
pub(crate) fn sift_f2_gbuf_init_sliced(
    rel: &HostRel,
    gb: &mut CSiftF2GranuleBuf,
    load_chunks: bool,
) -> Result<(), SiftError> {
    unsafe {
        let part = (*gb.pin).part_ptr();
        let part_ref = &*part.cast::<sift_pg_col::host::types::CSiftPart>();
        let gs = sift_part_section(part_ref, SEC_GRANULES).as_ref();
        let ncols = u32::from(part_ref.hdr().ncols);
        let nchunks = ncols + 1;
        let hdrlen = 16u32 + nchunks * (core::mem::size_of::<CChunkRef>() as u32);
        let gd = &raw const gb.gdesc;
        let (data_off, data_len) = ((*gd).data_off, (*gd).data_len);
        let (gs_off, gs_len) = gs.map_or((0, 0), |s| (s.off, s.len));
        if gs.is_none() || data_off + data_len as u64 > gs_len || hdrlen > data_len {
            let gid = gb.granule_id;
            return Err(corrupt_err(format!("Granule {gid} of the part is outside its section.")));
        }
        let base = gs_off + data_off;
        let (remote, wide) = (part_ref.remote.cast_const(), part_ref.wide.cast_const());
        let prefix = if remote.is_null() && wide.is_null() { slice_prefix_len(base, hdrlen, data_len) } else { hdrlen };
        let cx = &*gb.cx.cast::<sift_abi::HostMemCtx>();
        let hdr_buf = sift_f2d_alloc_huge(Some(cx), (prefix as usize).max(1), false)?.into_raw().cast::<u8>();
        let header = sift_pg_base::guard::opt_slice_mut(hdr_buf, prefix as usize);
        sift_pg_col::host::types::OpenPart::borrow(&uncached(part_ref))
            .map(crate::storage::abi::PartViewRef::from)?
            .read_bytes(rel, base, header)?;
        let chunk_slices =
            sift_f2d_alloc_huge(Some(cx), ((nchunks as usize) * core::mem::size_of::<*mut c_char>()).max(1), true)?
                .into_raw()
                .cast::<u8>()
                .cast::<*mut c_char>();
        let mut view = crate::storage::granule::core::open_part_prefix(
            sift_pg_col::host::types::PartReader::borrow(rel, part.cast())?,
            header,
            data_len,
            gd.as_ref(),
        )?;
        {
            view.chunks = chunk_slices.cast();
            gb.rec.set(hdr_buf.cast());
            gb.nchunks.set(nchunks);
            gb.prefix_len.set(prefix);
            gb.gran_base.set(base);
            gb.chunk_slices.set(chunk_slices);
            gb.view = view;
        }
        if load_chunks {
            let chunks: Vec<_> = (0..nchunks as c_int).collect();
            ensure_chunks(rel, gb, &chunks)?;
        }
        Ok(())
    }
}
