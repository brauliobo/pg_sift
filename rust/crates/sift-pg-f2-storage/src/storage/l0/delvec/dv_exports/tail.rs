use super::*;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub fn sift_r3_dv_extents(rel: &HostRel, d: &CSiftPartDesc) -> Result<Vec<CExtent>, SiftError> {
    with_dv_extents(rel, d, |exts| Ok(exts.to_vec()))
}
pub fn sift_r3_dv_release(rel: &HostRel, d: &CSiftPartDesc) -> Result<(), SiftError> {
    with_dv_extents(rel, d, |exts| {
        if exts.is_empty() {
            return Ok(());
        }
        sift_r3_dv_fsm_release_try(rel, exts)
    })
}
pub fn sift_r3_dv_extents_push(
    rel: &HostRel,
    d: &CSiftPartDesc,
    mut release: sift_pg_core::sys::root::extent::ReleaseExtents<'_>,
) -> Result<(), SiftError> {
    with_dv_extents(rel, d, |exts| release.append(exts))
}
pub use crate::f2::storage::l0::delvec::consolidate::dv_settle_part_impl;
pub unsafe fn sift_r3_dv_read_stream<'a>(
    rel: &'a HostRel,
    desc: &CPartDesc,
    granule_rows: &[u16],
    stream_len: &mut u32,
) -> Result<sift_pg_base::pg::PgBox<'a, CDv>, SiftError> {
    unsafe { dv_read_stream_impl(rel, &*ptr::from_ref(desc).cast(), granule_rows, stream_len) }
}
pub unsafe fn sift_r3_dv_gran_bits(g: &CDvGran) -> Result<crate::storage::granule::ScopeSlice<u64>, SiftError> {
    unsafe {
        let g = &*g;
        let words = (g.granule_rows as usize).div_ceil(64);
        let mut bits = crate::storage::granule::ScopeSlice::<u64>::zeroed(words.max(1))?;
        for &r in opt_slice(g.rows, g.ndead.max(0) as usize) {
            bits[(r >> 6) as usize] |= 1u64 << (r & 63);
        }
        Ok(bits)
    }
}
sift_pg_base::from_zeros!(CDvMask);
pub unsafe fn sift_r3_dv_read_masks<'a>(
    rel: &sift_abi::HostRel,
    desc: &CPartDesc,
    dir: &'a [CGranuleDesc],
) -> Result<sift_pg_base::pg::PgSlice<'a, CDvMask>, SiftError> {
    unsafe {
        let caller = sift_r3_mcxt_current();
        use sift_pg_base::pg::McxtOps as _;
        let mut masks = (&*caller).zeroed_slice(dir.len())?;
        let _scratch = super::super::consolidate::ScratchCxGuard::enter(c"sift vacuum dv walk")?;
        let rows: Vec<_> = dir.iter().map(|gd| gd.nrows).collect();
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        sift_r3_dv_horizon_init_try(&mut hc, 0)?;
        let mut walk = DvWalk::begin(rel, &*ptr::from_ref(desc).cast(), &rows)?;
        let mut g = <CDvGran as FromZeros>::new_zeroed();
        while walk.next(&mut g)? {
            let _ = gran_unabort(&mut g, &mut hc)?;
            if g.ndead > 0 {
                let _caller_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(caller);
                let bits = sift_r3_dv_gran_bits(&g)?;
                masks[g.granule_id as usize] = CDvMask { bits: bits.leak().as_mut_ptr(), ndead: g.ndead, _pad: 0 };
            }
            sift_dv_gran_free(&mut g);
        }
        Ok(masks)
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
        let buf = alloc_huge(cap * size_of::<ImageGran>(), false)?.into_raw().cast::<ImageGran>();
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
                        if let Some(why) = why {
                            let msg = why.to_string_lossy();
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
        Ok(CDvStream::from_bytes(dv_gen, dvb_finish_impl(&mut b, &[])?))
    }
}
