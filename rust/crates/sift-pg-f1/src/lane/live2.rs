use crate::lane::live::prelude::*;
use crate::lane::live::{
    CSiftLive2Dead, CSiftLive2RegionRef, CSiftLiveBridge, LiveEdit, LiveEmit,
    SIFT_LIVE2_BOUND_ENTRY_SIZE, SIFT_MAX_FIELDS, eb_msg, live_clear_rs, live_copy_rs, live_start,
    live2_bounds_header_rs, live2_bounds_off, live2_bytes, live2_changed_pages_rs,
    live2_copy_into_edit, live2_dirty_start, live2_write_run_rs, payload_page, payload_pages,
};
use crate::store::host::StoreLock;
use sift_abi::handles::{SiftLive2BoundEntry, SiftSpool};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_check(l_ptr: *const CSiftLiveBridge) {
    unsafe {
        let l = *l_ptr;
        let mut local_eb = SiftErrBuf::default();
        if !live_check_rs(l.npages, l.nsb, l.nbits, &mut local_eb).is_ok() {
            pg_result(l.index, || {
                try_raise_seg_corrupt(l.index, l.generation, eb_msg(&local_eb))
            });
        }
    }
}
pub unsafe fn sift_live_copy(l_ptr: *const CSiftLiveBridge, b: u64, len: u64, out: *mut u8) {
    unsafe {
        let l = *l_ptr;
        pg_result(l.index, || live_copy_rs(&l, b, len, out));
    }
}
pub unsafe fn sift_live_dirty(l_ptr: *const CSiftLiveBridge, out: *mut u8) {
    unsafe {
        let l = *l_ptr;
        pg_result(l.index, || {
            live_copy_rs(&l, 8, u64::from(l.nsb).div_ceil(8), out)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_ndead(l_ptr: *const CSiftLiveBridge) -> u32 {
    unsafe {
        let l = *l_ptr;
        pg_result_out(l.index, 0u32, |out| {
            let mut lh = [0u32; 2];
            live_copy_rs(&l, 0, 8, lh.as_mut_ptr().cast())?;
            let [_, ndead] = lh;
            if u64::from(ndead) > l.nbits {
                let msg = format!("Liveness header counts {ndead} dead of {} rows.", l.nbits);
                return try_raise_seg_corrupt(l.index, l.generation, &msg);
            }
            *out = ndead;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_bits(
    l_ptr: *const CSiftLiveBridge,
    rank: u64,
    n: u32,
    out: *mut u64,
    nwords: u32,
) {
    unsafe {
        if n == 0 {
            sift_pg_base::zero::zero_slice(out, nwords as usize);
            return;
        }
        let l = *l_ptr;
        let sh = (rank % 8) as u32;
        let nin = (sh + n).div_ceil(8);
        let nw = (n as usize).div_ceil(64);
        pg_result(l.index, || {
            let mut raw = vec![0u8; nw * 8 + 8];
            live_copy_rs(
                &l,
                live_start(l.nsb) + rank / 8,
                u64::from(nin),
                raw.as_mut_ptr(),
            )?;
            live_bits_unpack_rs(raw.as_ptr(), sh, n, out, nwords);
            Ok(())
        });
    }
}
pub unsafe fn sift_live_clear(
    l_ptr: *const CSiftLiveBridge,
    sbidx: u32,
    dead: *const u64,
    nd: c_int,
) {
    unsafe {
        let l = *l_ptr;
        let bits = crate::guard::opt_slice(dead, nd.max(0) as usize);
        pg_result(l.index, || {
            live_clear_rs(
                &l,
                8 + u64::from(sbidx / 8),
                1u8 << (sbidx % 8),
                live_start(l.nsb) * 8,
                bits,
                None,
            )
        });
    }
}
#[derive(Debug)]
pub struct SiftLive2WriteArgs {
    pub wt: *mut sift_abi::HostWriteTarget,
    pub generation: u64,
    pub nsb: u32,
    pub nslots: u32,
    pub regions: *mut SiftSpool,
    pub rows: *mut SiftSpool,
    pub fields: bool,
    pub first: *mut u32,
    pub npages: *mut u32,
}
pub unsafe fn sift_live2_write(
    SiftLive2WriteArgs {
        wt,
        generation,
        nsb,
        nslots,
        regions,
        rows,
        fields,
        first,
        npages,
    }: SiftLive2WriteArgs,
) {
    unsafe {
        pg_global::result(|| {
            let dirty_len = align8_u64(u64::from(nsb).div_ceil(8));
            let rowbytes = sift_spool_len(rows);
            let mut refs = sift_spool_len(regions) / size_of::<CSiftLive2RegionRef>() as u64;
            let mut h = SiftLive2HeaderDataC {
                nsb,
                nslots,
                ..Default::default()
            };
            h.reg_off = size_of::<SiftLive2HeaderDataC>() as u64
                + dirty_len
                + if fields {
                    (SIFT_MAX_FIELDS * 8) as u64
                } else {
                    0
                };
            h.rows_off = h.reg_off + (u64::from(nsb) + 1) * 8;
            h.tbl_off = h.rows_off + rowbytes;
            let base_bytes = live2_bytes(&h);
            let bnd_off = live2_bounds_off(&h);
            let bcap = live2_bounds_cap_rs(nsb, nslots);
            let total_bytes = if bcap > 0 {
                bnd_off
                    + size_of::<SiftLive2BoundsHdrC>() as u64
                    + u64::from(bcap) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64
            } else {
                base_bytes
            };
            let np = payload_pages(total_bytes);
            *npages = np;
            let fst = pg_leaf!(StoreLock; n0: 5, p0: wt, n2: np).try_run()?.n1;
            *first = fst;
            let mut em = LiveEmit {
                wt,
                generation,
                first: fst,
                next: 0,
                used: 0,
                page: vec![0u8; SIFT_BLCKSZ],
            };
            let h_bytes = crate::guard::opt_slice(
                ptr::from_ref(&h).cast::<u8>(),
                size_of::<SiftLive2HeaderDataC>(),
            );
            em.emit(h_bytes)?;
            em.emit_zeros(h.reg_off - size_of::<SiftLive2HeaderDataC>() as u64)?;
            pg_leaf!(StoreLock; n0: 15, p0: regions).try_call()?;
            let mut rref = CSiftLive2RegionRef {
                after: u32::MAX,
                end: 0,
            };
            if refs > 0 {
                pg_leaf!(StoreLock; n0: 16, p0: regions, p1: ptr::from_mut(&mut rref), u0: size_of::<CSiftLive2RegionRef>() as u64)
                    .try_call()?;
                refs -= 1;
            }
            let mut end = 0u64;
            let mut offsets = [0u64; 256];
            for base in (0..=nsb).step_by(offsets.len()) {
                let n = ((nsb - base) as usize + 1).min(offsets.len());
                for (k, slot) in offsets.iter_mut().take(n).enumerate() {
                    let i = base + k as u32;
                    if rref.after == i {
                        end = rref.end;
                        rref.after = u32::MAX;
                        if refs > 0 {
                            pg_leaf!(StoreLock; n0: 16, p0: regions, p1: ptr::from_mut(&mut rref), u0: size_of::<CSiftLive2RegionRef>() as u64)
                                .try_call()?;
                            refs -= 1;
                        }
                    }
                    *slot = end;
                }
                let ob = crate::guard::opt_slice(offsets.as_ptr().cast::<u8>(), n * 8);
                em.emit(ob)?;
            }
            sift_spool_close(regions);
            pg_leaf!(StoreLock; n0: 15, p0: rows).try_call()?;
            let mut buf = vec![0u8; SIFT_PAGE_PAYLOAD];
            let mut left = rowbytes;
            while left > 0 {
                let n = (left as usize).min(SIFT_PAGE_PAYLOAD);
                pg_leaf!(StoreLock; n0: 16, p0: rows, p1: buf.as_mut_ptr(), u0: n as u64)
                    .try_call()?;
                em.emit(&buf[..n])?;
                left -= n as u64;
            }
            sift_spool_close(rows);
            em.emit_zeros(u64::from(nslots) * 4)?;
            if bcap > 0 {
                let bh = SiftLive2BoundsHdrC {
                    magic: SIFT_LIVE2_BOUNDS_MAGIC,
                    cap: bcap,
                    ..Default::default()
                };
                em.emit_zeros(bnd_off - base_bytes)?;
                let bhb = crate::guard::opt_slice(
                    ptr::from_ref(&bh).cast::<u8>(),
                    size_of::<SiftLive2BoundsHdrC>(),
                );
                em.emit(bhb)?;
                em.emit_zeros(u64::from(bcap) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64)?;
            }
            if em.used > 0 {
                em.flush()?;
            }
            Ok(())
        });
    }
}
pub unsafe fn sift_live2_header(l_ptr: *const CSiftLiveBridge, h: *mut SiftLive2HeaderDataC) {
    unsafe {
        let l = *l_ptr;
        pg_result(l.index, || {
            live_copy_rs(&l, 0, size_of::<SiftLive2HeaderDataC>() as u64, h.cast())?;
            let mut local_eb = SiftErrBuf::default();
            if !live2_header_check_rs(&*h, l.nsb, l.npages, l.nbits, &mut local_eb).is_ok() {
                return try_raise_seg_corrupt(l.index, l.generation, eb_msg(&local_eb));
            }
            Ok(())
        });
    }
}
pub unsafe fn sift_live2_dirty(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut u8,
) {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        pg_result(l.index, || {
            live_copy_rs(
                &l,
                live2_dirty_start(&hr),
                u64::from(hr.nsb).div_ceil(8),
                out,
            )
        });
    }
}
pub unsafe fn sift_live2_region(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    sbidx: u32,
    len: *mut u64,
) -> u64 {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        pg_result_out(l.index, 0u64, |start| {
            let mut reg = [0u64; 2];
            live_copy_rs(
                &l,
                hr.reg_off + u64::from(sbidx) * 8,
                16,
                reg.as_mut_ptr().cast(),
            )?;
            let mut local_eb = SiftErrBuf::default();
            if !live2_region_check_rs(&hr, sbidx, reg[0], reg[1], start, &mut *len, &mut local_eb)
                .is_ok()
            {
                return try_raise_seg_corrupt(l.index, l.generation, eb_msg(&local_eb));
            }
            Ok(())
        })
    }
}
pub unsafe fn sift_live2_dead_fields(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut u64,
) -> bool {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        if live2_dirty_start(&hr) == size_of::<SiftLive2HeaderDataC>() as u64 {
            return false;
        }
        pg_result(l.index, || {
            live_copy_rs(
                &l,
                size_of::<SiftLive2HeaderDataC>() as u64,
                (SIFT_MAX_FIELDS * 8) as u64,
                out.cast(),
            )
        });
        true
    }
}
pub unsafe fn sift_live2_clear(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    sbidx: u32,
    bits: *const u64,
    nd: c_int,
    dead: *mut CSiftLive2Dead,
) {
    unsafe {
        let (l, hr, d) = (*l_ptr, *h, *dead);
        let bsl = crate::guard::opt_slice(bits, nd.max(0) as usize);
        pg_result(l.index, || {
            live_clear_rs(
                &l,
                live2_dirty_start(&hr) + u64::from(sbidx / 8),
                1u8 << (sbidx % 8),
                0,
                bsl,
                Some(&d),
            )
        });
    }
}
pub unsafe fn sift_live2_dead(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    slot: u32,
) -> u32 {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        pg_result_out(l.index, 0u32, |v| {
            if slot >= hr.nslots {
                let msg = format!("Slot {slot} of a table of {}.", hr.nslots);
                return try_raise_seg_corrupt(l.index, l.generation, &msg);
            }
            live_copy_rs(
                &l,
                hr.tbl_off + u64::from(slot) * 4,
                4,
                ptr::from_mut(v).cast(),
            )
        })
    }
}
pub unsafe fn sift_live2_dead_all(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut u32,
) {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        pg_result(l.index, || {
            live_copy_rs(&l, hr.tbl_off, u64::from(hr.nslots) * 4, out.cast())
        });
    }
}
pub unsafe fn sift_live2_set_dead(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    slot: u32,
    nslots: u32,
    dead: *const u32,
) {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        let lo = hr.tbl_off + u64::from(slot) * 4;
        let hi = lo + u64::from(nslots) * 4;
        let is_final = slot + nslots == hr.nslots;
        let p0 = payload_page(lo);
        let p1 = if lo == hi { p0 } else { payload_page(hi - 1) };
        let src = if lo < hi {
            crate::guard::opt_slice(dead.cast::<u8>(), (hi - lo) as usize)
        } else {
            &[]
        };
        pg_result(l.index, || {
            let mut changed = vec![false; (p1 - p0 + 1) as usize];
            if lo < hi {
                live2_changed_pages_rs(&l, lo, hi, src, &mut changed)?;
            }
            let (mut p, mut header_done) = (p0, false);
            loop {
                if p > p1 || lo >= hi {
                    break;
                }
                if !changed[(p - p0) as usize] {
                    p += 1;
                    continue;
                }
                let max_extra = ((p1 - p) as usize).min(MAX_GENERIC_XLOG_PAGES - 1);
                let mut q = p + changed[(p + 1 - p0) as usize..(p + 1 - p0) as usize + max_extra]
                    .iter()
                    .take_while(|&&c| c)
                    .count() as u32;
                let mut more = ((q + 1)..=p1).any(|r| changed[(r - p0) as usize]);
                if is_final && !more && p > 0 && (q - p + 1) as usize == MAX_GENERIC_XLOG_PAGES {
                    q -= 1;
                    more = true;
                }
                let tail = is_final && !more;
                live2_write_run_rs(&l, lo, hi, src, p, q, tail)?;
                header_done = tail;
                if header_done {
                    break;
                }
                p = q + 1;
            }
            if is_final && !header_done {
                let e = LiveEdit::begin(&l, 0, 0, false)?;
                let hh = &mut *(e.at(0).cast::<SiftLive2HeaderDataC>());
                hh.tbl_ndead = hh.ndead;
                return e.end(true);
            }
            Ok(())
        });
    }
}
pub unsafe fn sift_live2_bounds_header(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    bh: *mut SiftLive2BoundsHdrC,
) -> bool {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        pg_result_out(l.index, false, |has| {
            *has = live2_bounds_header_rs(&l, &hr, &mut *bh)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_live2_bounds_read(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut *mut SiftLive2BoundEntry,
    mcxt: *mut sift_abi::HostMemCtx,
) -> u32 {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        let off = live2_bounds_off(&hr);
        *out = ptr::null_mut();
        pg_result_out(l.index, 0u32, |res_n| {
            for _ in 0..2 {
                let mut bh1 = SiftLive2BoundsHdrC::default();
                let has1 = live2_bounds_header_rs(&l, &hr, &mut bh1)?;
                if !has1
                    || bh1.nentries == 0
                    || bh1.nentries > sift_f1_store::live::SIFT_LIVE2_BOUNDS_MAX
                {
                    return Ok(());
                }
                let n = bh1.nentries;
                let bytes = n as usize * SIFT_LIVE2_BOUND_ENTRY_SIZE;
                let entries = crate::common::pg_alloc_aligned(mcxt, bytes, 8, false)?;
                let step = live_copy_rs(
                    &l,
                    off + size_of::<SiftLive2BoundsHdrC>() as u64,
                    bytes as u64,
                    entries,
                )
                .and_then(|()| {
                    let mut bh2 = SiftLive2BoundsHdrC::default();
                    let has2 = live2_bounds_header_rs(&l, &hr, &mut bh2)?;
                    Ok((bh2, has2))
                });
                let (bh2, has2) = match step {
                    Ok(v) => v,
                    Err(e) => {
                        sift_host_free(entries);
                        return Err(e);
                    }
                };
                let same = has2
                    && bh1.magic == bh2.magic
                    && bh1.cap == bh2.cap
                    && bh1.nentries == bh2.nentries
                    && bh1.ndead == bh2.ndead
                    && bh1.checksum == bh2.checksum
                    && bh1.pad == bh2.pad;
                if same && sift_live2_bounds_checksum(entries.cast(), n) == bh1.checksum {
                    *out = entries.cast();
                    *res_n = n;
                    return Ok(());
                }
                sift_host_free(entries);
            }
            Ok(())
        })
    }
}
fn live2_write_bhdr(l: &CSiftLiveBridge, off: u64, bytes: &[u8]) -> Result<(), SiftError> {
    let e = LiveEdit::begin(
        l,
        off,
        off + size_of::<SiftLive2BoundsHdrC>() as u64 - 1,
        false,
    )?;
    live2_copy_into_edit(&e, off, bytes);
    e.end(true)
}
pub unsafe fn sift_live2_set_bounds(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    entries: *const SiftLive2BoundEntry,
    nentries: u32,
    ndead: u32,
) {
    unsafe {
        let (l, hr) = (*l_ptr, *h);
        let off = live2_bounds_off(&hr);
        let ent_lo = off + size_of::<SiftLive2BoundsHdrC>() as u64;
        let ent_bytes = u64::from(nentries) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64;
        let ent_hi = ent_lo + ent_bytes;
        let span_end = ent_lo.max(ent_hi);
        let p_hdr0 = payload_page(off);
        let p_end = payload_page(span_end - 1);
        let ent_slice = if ent_bytes > 0 {
            crate::guard::opt_slice(entries.cast::<u8>(), ent_bytes as usize)
        } else {
            &[]
        };
        pg_result(l.index, || {
            let mut cur = SiftLive2BoundsHdrC::default();
            if !live2_bounds_header_rs(&l, &hr, &mut cur)? {
                return Ok(());
            }
            let next = SiftLive2BoundsHdrC {
                magic: SIFT_LIVE2_BOUNDS_MAGIC,
                cap: cur.cap,
                nentries,
                ndead,
                checksum: sift_live2_bounds_checksum(entries.cast(), nentries),
                pad: 0,
            };
            let next_bytes = crate::guard::opt_slice(
                ptr::from_ref(&next).cast::<u8>(),
                size_of::<SiftLive2BoundsHdrC>(),
            );
            if ((p_end - p_hdr0 + 1) as usize) <= MAX_GENERIC_XLOG_PAGES {
                let e = LiveEdit::begin(&l, off, span_end - 1, false)?;
                live2_copy_into_edit(&e, off, next_bytes);
                if ent_bytes > 0 {
                    live2_copy_into_edit(&e, ent_lo, ent_slice);
                }
                return e.end(true);
            }
            if cur.nentries > 0 {
                let mut empty = cur;
                empty.nentries = 0;
                empty.checksum = 0;
                let emp_b = crate::guard::opt_slice(
                    ptr::from_ref(&empty).cast::<u8>(),
                    size_of::<SiftLive2BoundsHdrC>(),
                );
                live2_write_bhdr(&l, off, emp_b)?;
            }
            if ent_bytes > 0 {
                let p0 = payload_page(ent_lo);
                let p1 = payload_page(ent_hi - 1);
                let mut changed = vec![false; (p1 - p0 + 1) as usize];
                live2_changed_pages_rs(&l, ent_lo, ent_hi, ent_slice, &mut changed)?;
                let mut p = p0;
                loop {
                    if p > p1 {
                        break;
                    }
                    if !changed[(p - p0) as usize] {
                        p += 1;
                        continue;
                    }
                    let max_extra = ((p1 - p) as usize).min(MAX_GENERIC_XLOG_PAGES - 1);
                    let q = p + changed[(p + 1 - p0) as usize..(p + 1 - p0) as usize + max_extra]
                        .iter()
                        .take_while(|&&c| c)
                        .count() as u32;
                    live2_write_run_rs(&l, ent_lo, ent_hi, ent_slice, p, q, false)?;
                    p = q + 1;
                }
            }
            live2_write_bhdr(&l, off, next_bytes)
        });
    }
}
