use crate::lane::live::prelude::*;
use crate::lane::live::{
    CSiftLive2Dead, CSiftLive2RegionRef, CSiftLiveBridge, LiveEdit, LiveEmit, LivePages, SIFT_LIVE2_BOUND_ENTRY_SIZE,
    SIFT_MAX_FIELDS, live_clear_rs, live2_changed_pages_rs, live2_copy_into_edit, live2_write_run_rs, payload_page,
    payload_pages,
};
use crate::store::host::StoreLock;
use sift_abi::bytes::fnv1a_32;
use sift_abi::handles::{SiftLive2BoundEntry, SiftSpool};
use sift_f1_store::live::check_rank_run;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;
fn ranks(l: LivePages<'_>) -> RankLive<LivePages<'_>> {
    RankLive { run: l, nsb: l.nsb, nbits: l.nbits }
}
fn regions<'a>(l: LivePages<'a>, header: &SiftLive2HeaderDataC) -> RegionLive<LivePages<'a>> {
    RegionLive { run: l, header: *header }
}
pub(crate) fn live_check(live: LivePages<'_>) -> Result<(), SiftError> {
    check_rank_run(live.npages, live.nsb, live.nbits).map_err(|e| live.corrupt(e))
}
pub(crate) fn live_ndead(live: LivePages<'_>) -> Result<u32, SiftError> {
    ranks(live).ndead()
}
/// The dead bits of `n` rows from `rank`, in as many words as `out` has.
pub(crate) fn live_bits(live: LivePages<'_>, rank: u64, n: u32, out: &mut [u64]) -> Result<(), SiftError> {
    let mut words = ranks(live).bits(rank, n)?;
    out.fill_with(|| words.next().unwrap_or(0));
    Ok(())
}
pub unsafe fn sift_live_copy(l_ptr: *const CSiftLiveBridge, b: u64, len: u64, out: *mut u8) {
    unsafe {
        let (mut l, out) = (LivePages::open(&*l_ptr), opt_slice_mut(out, len as usize));
        pg_result(l.index.as_ptr(), || l.read(b, out));
    }
}
pub unsafe fn sift_live_dirty(l_ptr: *const CSiftLiveBridge, out: *mut u8) {
    unsafe {
        let l = LivePages::open(&*l_ptr);
        let out = opt_slice_mut(out, l.nsb.div_ceil(8) as usize);
        pg_result(l.index.as_ptr(), || ranks(l).dirty(out));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_ndead(l_ptr: *const CSiftLiveBridge) -> u32 {
    unsafe {
        let l = LivePages::open(&*l_ptr);
        pg_result_out(l.index.as_ptr(), 0u32, |out| {
            *out = live_ndead(l)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_live_clear(l_ptr: *const CSiftLiveBridge, sbidx: u32, dead: *const u64, nd: c_int) {
    unsafe {
        let l = LivePages::open(&*l_ptr);
        let bits = crate::guard::opt_slice(dead, nd.max(0) as usize);
        pg_result(l.index.as_ptr(), || {
            live_clear_rs(&l, 8 + u64::from(sbidx / 8), 1u8 << (sbidx % 8), live_start(l.nsb) as u64 * 8, bits, None)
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
    SiftLive2WriteArgs { wt, generation, nsb, nslots, regions, rows, fields, first, npages }: SiftLive2WriteArgs,
) {
    unsafe {
        pg_global::result(|| {
            let dirty_len = align8_u64(u64::from(nsb).div_ceil(8));
            let rowbytes = sift_spool_len(rows);
            let mut refs = sift_spool_len(regions) / size_of::<CSiftLive2RegionRef>() as u64;
            let mut h = SiftLive2HeaderDataC { nsb, nslots, ..Default::default() };
            h.reg_off = size_of::<SiftLive2HeaderDataC>() as u64
                + dirty_len
                + if fields { (SIFT_MAX_FIELDS * 8) as u64 } else { 0 };
            h.rows_off = h.reg_off + (u64::from(nsb) + 1) * 8;
            h.tbl_off = h.rows_off + rowbytes;
            let base_bytes = region_run_bytes(&h);
            let bnd_off = region_bounds_off(&h);
            let bcap = live2_bounds_cap(nsb, nslots);
            let total_bytes = if bcap > 0 {
                bnd_off + size_of::<SiftLive2BoundsHdrC>() as u64 + u64::from(bcap) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64
            } else {
                base_bytes
            };
            let np = payload_pages(total_bytes);
            *npages = np;
            let fst = pg_leaf!(StoreLock; n0: 5, p0: wt, n2: np).try_run()?.n1;
            *first = fst;
            let mut em = LiveEmit { wt, generation, first: fst, next: 0, used: 0, page: Box::new([0u8; SIFT_BLCKSZ]) };
            let h_bytes = crate::guard::opt_slice(ptr::from_ref(&h).cast::<u8>(), size_of::<SiftLive2HeaderDataC>());
            em.emit(h_bytes)?;
            em.emit_zeros(h.reg_off - size_of::<SiftLive2HeaderDataC>() as u64)?;
            pg_leaf!(StoreLock; n0: 15, p0: regions).try_call()?;
            let mut rref = CSiftLive2RegionRef { after: u32::MAX, end: 0 };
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
                pg_leaf!(StoreLock; n0: 16, p0: rows, p1: buf.as_mut_ptr(), u0: n as u64).try_call()?;
                em.emit(&buf[..n])?;
                left -= n as u64;
            }
            sift_spool_close(rows);
            em.emit_zeros(u64::from(nslots) * 4)?;
            if bcap > 0 {
                let bh = SiftLive2BoundsHdrC { magic: SIFT_LIVE2_BOUNDS_MAGIC, cap: bcap, ..Default::default() };
                em.emit_zeros(bnd_off - base_bytes)?;
                let bhb = crate::guard::opt_slice(ptr::from_ref(&bh).cast::<u8>(), size_of::<SiftLive2BoundsHdrC>());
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
        let l = LivePages::open(&*l_ptr);
        let header = pg_result_out(l.index.as_ptr(), SiftLive2HeaderDataC::default(), |out| {
            *out = RegionLive::open(l, l.nsb, l.nbits)?.header;
            Ok(())
        });
        h.write(header);
    }
}
pub unsafe fn sift_live2_dirty(l_ptr: *const CSiftLiveBridge, h: *const SiftLive2HeaderDataC, out: *mut u8) {
    unsafe {
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        let out = opt_slice_mut(out, hr.nsb.div_ceil(8) as usize);
        pg_result(l.index.as_ptr(), || regions(l, &hr).dirty(out));
    }
}
pub unsafe fn sift_live2_region(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    sbidx: u32,
    len: *mut u64,
) -> u64 {
    unsafe {
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        let region = pg_result_out(l.index.as_ptr(), 0..0, |out| {
            *out = regions(l, &hr).region(sbidx)?;
            Ok(())
        });
        len.write(region.end - region.start);
        region.start
    }
}
pub unsafe fn sift_live2_dead_fields(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut u64,
) -> bool {
    unsafe {
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        let fields = pg_result_out(l.index.as_ptr(), None, |out| {
            *out = regions(l, &hr).dead_fields()?;
            Ok(())
        });
        if let Some(fields) = fields {
            out.cast::<[u64; SIFT_MAX_FIELDS]>().write(fields);
        }
        fields.is_some()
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
        let (l, hr, d) = (LivePages::open(&*l_ptr), *h, *dead);
        let bsl = crate::guard::opt_slice(bits, nd.max(0) as usize);
        pg_result(l.index.as_ptr(), || {
            live_clear_rs(&l, region_dirty_start(&hr) + u64::from(sbidx / 8), 1u8 << (sbidx % 8), 0, bsl, Some(&d))
        });
    }
}
pub unsafe fn sift_live2_dead(l_ptr: *const CSiftLiveBridge, h: *const SiftLive2HeaderDataC, slot: u32) -> u32 {
    unsafe {
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        pg_result_out(l.index.as_ptr(), 0u32, |out| {
            *out = regions(l, &hr).slot_dead(slot)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_live2_dead_all(l_ptr: *const CSiftLiveBridge, h: *const SiftLive2HeaderDataC, out: *mut u32) {
    unsafe {
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        let out = opt_slice_mut(out, hr.nslots as usize);
        pg_result(l.index.as_ptr(), || regions(l, &hr).slots_dead(out));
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
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        let lo = hr.tbl_off + u64::from(slot) * 4;
        let hi = lo + u64::from(nslots) * 4;
        let is_final = slot + nslots == hr.nslots;
        let p0 = payload_page(lo);
        let p1 = if lo == hi { p0 } else { payload_page(hi - 1) };
        let src = if lo < hi { crate::guard::opt_slice(dead.cast::<u8>(), (hi - lo) as usize) } else { &[] };
        pg_result(l.index.as_ptr(), || {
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
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        let header = pg_result_out(l.index.as_ptr(), None, |out| {
            *out = regions(l, &hr).bounds_header::<SIFT_LIVE2_BOUND_ENTRY_SIZE>()?;
            Ok(())
        });
        if let Some(header) = header {
            bh.write(header);
        }
        header.is_some()
    }
}
pub unsafe fn sift_live2_bounds_read(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut *mut SiftLive2BoundEntry,
    mcxt: *mut sift_abi::HostMemCtx,
) -> u32 {
    unsafe {
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        let (entries, n) = pg_result_out(l.index.as_ptr(), (ptr::null_mut(), 0), |out| {
            let Some(bounds) = regions(l, &hr).bounds::<SIFT_LIVE2_BOUND_ENTRY_SIZE>()? else {
                return Ok(());
            };
            let bytes = bounds.as_flattened();
            let entries = crate::common::pg_alloc_aligned(mcxt, bytes.len(), 8, false)?;
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), entries, bytes.len());
            *out = (entries.cast(), bounds.len() as u32);
            Ok(())
        });
        out.write(entries);
        n
    }
}
fn live2_write_bhdr(l: &LivePages<'_>, off: u64, bytes: &[u8]) -> Result<(), SiftError> {
    let e = LiveEdit::begin(l, off, off + size_of::<SiftLive2BoundsHdrC>() as u64 - 1, false)?;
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
        let (l, hr) = (LivePages::open(&*l_ptr), *h);
        let off = region_bounds_off(&hr);
        let ent_lo = off + size_of::<SiftLive2BoundsHdrC>() as u64;
        let ent_bytes = u64::from(nentries) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64;
        let ent_hi = ent_lo + ent_bytes;
        let span_end = ent_lo.max(ent_hi);
        let p_hdr0 = payload_page(off);
        let p_end = payload_page(span_end - 1);
        let ent_slice =
            if ent_bytes > 0 { crate::guard::opt_slice(entries.cast::<u8>(), ent_bytes as usize) } else { &[] };
        pg_result(l.index.as_ptr(), || {
            let Some(cur) = regions(l, &hr).bounds_header::<SIFT_LIVE2_BOUND_ENTRY_SIZE>()? else {
                return Ok(());
            };
            let next = SiftLive2BoundsHdrC {
                magic: SIFT_LIVE2_BOUNDS_MAGIC,
                cap: cur.cap,
                nentries,
                ndead,
                checksum: fnv1a_32(ent_slice),
                pad: 0,
            };
            let next_bytes =
                crate::guard::opt_slice(ptr::from_ref(&next).cast::<u8>(), size_of::<SiftLive2BoundsHdrC>());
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
                let emp_b =
                    crate::guard::opt_slice(ptr::from_ref(&empty).cast::<u8>(), size_of::<SiftLive2BoundsHdrC>());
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
