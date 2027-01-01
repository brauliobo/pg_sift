use super::*;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_r3_dv_extents(
    rel: &HostRel,
    d: &CSiftPartDesc,
    out: *mut *mut CExtent,
    out_n: &mut c_int,
) -> Result<(), SiftError> {
    with_dv_extents(rel, d, |exts| {
        let buf = if exts.is_empty() {
            ptr::null_mut()
        } else {
            unsafe {
                let buf = scope_alloc(core::mem::size_of_val(exts), false)?.cast::<CExtent>();
                sift_pg_base::guard::write_slice(buf, exts);
                buf
            }
        };
        unsafe { out.write(buf) };
        *out_n = exts.len() as c_int;
        Ok(())
    })
}
pub fn sift_r3_dv_release(rel: &HostRel, d: &CSiftPartDesc) -> Result<(), SiftError> {
    with_dv_extents(rel, d, |exts| {
        if exts.is_empty() {
            return Ok(());
        }
        sift_r3_dv_fsm_release_try(rel, exts)
    })
}
pub unsafe fn sift_r3_dv_extents_push(
    rel: &HostRel,
    d: &CSiftPartDesc,
    v: *mut *mut CExtent,
    n: *mut c_int,
) -> Result<(), SiftError> {
    with_dv_extents(rel, d, |exts| {
        unsafe {
            if let Some(mut dst) = sift_pg_core::sys::root::extent::ReleaseExtents::from_raw(v.cast(), n) {
                dst.append_parts(exts.as_ptr().cast(), exts.len() as c_int)?;
            }
        };
        Ok(())
    })
}
pub use crate::f2::storage::l0::delvec::consolidate::dv_settle_part_impl;
pub unsafe fn sift_r3_dv_read_stream(
    rel: &sift_abi::HostRel,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    stream_len: *mut u32,
    out: *mut *mut CDv,
) -> Result<(), sift_host::SiftError> {
    let dv = unsafe { dv_read_stream_impl(rel, &*desc.cast::<CSiftPartDesc>(), granule_rows, stream_len)? };
    unsafe { *out = dv };
    Ok(())
}
pub unsafe fn sift_r3_dv_gran_bits(g: &CDvGran, out: &mut *mut u64) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = &*g;
        let words = (g.granule_rows as usize).div_ceil(64);
        let bits = scope_alloc(words.max(1) * 8, true)?.cast::<u64>();
        for &r in opt_slice(g.rows, g.ndead.max(0) as usize) {
            *bits.add((r >> 6) as usize) |= 1u64 << (r & 63);
        }
        *out = bits;
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_read_masks(
    rel: &sift_abi::HostRel,
    desc: *const CPartDesc,
    dir: *const CGranuleDesc,
    ngranules: u32,
    out: &mut *mut CDvMask,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let caller = sift_r3_mcxt_current();
        let scratch = sift_r3_dv_alloc_scratch_cx(caller, c"sift vacuum dv walk".as_ptr())?;
        let masks = scope_alloc((ngranules.max(1) as usize) * core::mem::size_of::<CDvMask>(), true)?.cast::<CDvMask>();
        let caller = sift_pg_base::pg::mcxt_current();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch.cast());
        let res = (|| -> Result<(), SiftError> {
            let rows = scope_alloc((ngranules.max(1) as usize) * 2, false)?.cast::<u16>();
            for i in 0..ngranules as usize {
                let nr = dir.byte_add(i * 64 + 12).cast::<u16>().read_unaligned();
                *rows.add(i) = nr;
            }
            let mut hc = CXidHorizonCacheBuf([0; 528]);
            sift_r3_dv_horizon_init_try(&mut hc, 0)?;
            let rows = opt_slice(rows, ngranules as usize);
            let mut walk = DvWalk::begin(rel, &*desc.cast::<CSiftPartDesc>(), rows)?;
            let mut g = <CDvGran as FromZeros>::new_zeroed();
            while walk.next(&mut g)? {
                let _ = gran_unabort(&mut g, &mut hc)?;
                if g.ndead > 0 {
                    let _caller_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(caller);
                    let words = (g.granule_rows as usize).div_ceil(64);
                    let bits = scope_alloc(words.max(1) * 8, true)?.cast::<u64>();
                    for &r in opt_slice(g.rows, g.ndead.max(0) as usize) {
                        *bits.add((r >> 6) as usize) |= 1u64 << (r & 63);
                    }
                    *masks.add(g.granule_id as usize) = CDvMask { bits, ndead: g.ndead, _pad: 0 };
                }
                sift_dv_gran_free(&mut g);
            }
            Ok(())
        })();
        {
            drop(_mcxt);
            sift_r3_dv_delete_release_cx(scratch.cast());
        }
        res?;
        *out = masks;
        Ok(())
    }
}
pub fn with_dv_image<T>(
    rel: &HostRel,
    desc: &CSiftPartDesc,
    granule_rows: &[u16],
    visit: impl FnOnce(Option<&CDvImage<'_>>, bool) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    if desc.dv_blk == INVALID_BLOCK_NUMBER {
        return visit(None, false);
    }
    unsafe {
        sift_r3_dv_count_image_walk();

        let mut w = DvWalk::begin(rel, desc, granule_rows)?;
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        sift_r3_dv_horizon_init_try(&mut hc, 0)?;
        let cap = w.dirty_bound();
        let buf = alloc_huge(cap * size_of::<ImageGran>(), false)?.cast::<ImageGran>();
        let slots = sift_pg_base::guard::opt_slice_mut(buf.cast::<core::mem::MaybeUninit<ImageGran>>(), cap);
        let mut count = 0;
        let mut unaborted = false;
        let mut g = <CDvGran as FromZeros>::new_zeroed();
        while w.next(&mut g)? {
            let dropped = gran_unabort(&mut g, &mut hc)?;
            let whole = w.entry().filter(|_| !w.patched() && !dropped).copied();
            unaborted |= dropped;
            if g.ndead > 0 {
                slots[count].write(whole.map_or(ImageGran::Patch(g), ImageGran::Base));
                count += 1;
            }
            if g.ndead == 0 || whole.is_some() {
                sift_dv_gran_free(&mut g);
            }
        }
        let image = w.image(opt_slice(buf, count));
        visit(Some(&image), unaborted)
    }
}

pub(crate) fn merge_dv_image(
    img: Option<&CDvImage<'_>>,
    marks: &[CDvMark],
    part_gen: u64,
    dv_gen: u64,
    granule_rows: &[u16],
) -> Result<CDvStream, SiftError> {
    // SAFETY: the image borrows validated granules throughout the build, and marks_sorted checks each row.
    unsafe {
        let mut slots = img.map_or(&[][..], CDvImage::slots).iter().peekable();
        let mut t = marks_sorted(marks, granule_rows)?;
        let hz = dv_horizon_open()?;
        let mut b = CDvBuilder::new(&hz.ops, granule_rows.len() as u32, part_gen, dv_gen);
        let mut i = 0usize;
        while let Some(gid) = match (slots.peek(), t.get(i)) {
            (Some(s), Some(m)) => Some(s.id().min(m.granule)),
            (Some(s), None) => Some(s.id()),
            (None, Some(m)) => Some(m.granule),
            (None, None) => None,
        } {
            let s = slots.next_if(|s| s.id() == gid).zip(img);
            let (run_start, m) = marks_run(&mut t, &mut i, gid);
            if m > 0 {
                let mut base = <CDvGran as FromZeros>::new_zeroed();
                let mut g = CDvGran {
                    granule_id: gid,
                    granule_rows: granule_rows[gid as usize],
                    _pad0: 0,
                    ndead: 0,
                    _pad1: 0,
                    rows: ptr::null_mut(),
                    xmax: ptr::null_mut(),
                    xid_max: 0,
                };
                let bg = match s {
                    Some((ImageGran::Base(entry), im)) => {
                        let why = dvd_read_granule_impl(&mut base, entry, None, im.header(), im.bytes(), granule_rows)?;
                        if !why.is_null() {
                            let msg = CStr::from_ptr(why).to_string_lossy();
                            return Err(corrupt_err(format!(
                                "the granule of a deletion vector read before does not read: {msg}"
                            )));
                        }
                        Some(&base)
                    }
                    Some((ImageGran::Patch(g), _)) => Some(g),
                    None => None,
                };
                merge_rows(&mut g, bg, &t[run_start..run_start + m])?;
                dvb_gran_impl(&mut b, &g)?;
                sift_dv_gran_free(&mut g);
                if !base.rows.is_null() {
                    sift_dv_gran_free(&mut base);
                }
            } else if let Some((ig, im)) = s {
                match ig {
                    ImageGran::Base(entry) => dvb_raw_impl(&mut b, entry, im.bytes())?,
                    ImageGran::Patch(g) => dvb_gran_impl(&mut b, g)?,
                }
            }
        }
        let (bytes, len) = dvb_finish_impl(&mut b, &[])?;
        Ok(CDvStream { dv_gen, bytes, len, _pad: 0 })
    }
}
