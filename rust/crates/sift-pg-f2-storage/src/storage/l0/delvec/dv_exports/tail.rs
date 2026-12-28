use super::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_r3_dv_extents(
    rel: *mut sift_abi::HostRel,
    d: *const CPartDesc,
    out: *mut *mut CExtent,
    out_n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    let n = dv_extents_impl(rel, d, out)?;
    unsafe { *out_n = n };
    Ok(())
}
pub unsafe fn sift_r3_dv_release(
    rel: *mut sift_abi::HostRel,
    d: *const CPartDesc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut exts = ptr::null_mut();
        let n = dv_extents_impl(rel, d, &mut exts)?;
        if n > 0 {
            let mut eb = SiftErrBuf::default();
            let st = sift_r3_dv_fsm_release_try(rel, opt_slice(exts, n as usize), n, &mut eb);
            scope_free(exts);
            sift_pg_base::pg::error::check_status(st, &eb)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_extents_push(
    rel: *mut sift_abi::HostRel,
    d: *const CPartDesc,
    v: *mut *mut CExtent,
    n: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut exts = ptr::null_mut();
        let ne = dv_extents_impl(rel, d, &mut exts)?;
        if ne <= 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let st = sift_r3_dv_ext_append_try(v, n, exts, ne, &mut eb);
        scope_free(exts);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_settle_part(
    rel: *mut sift_abi::HostRel,
    part_id: u32,
    d: *mut CPartDesc,
    horizon: u64,
    release: *mut *mut CExtent,
    nrelease: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::l0::delvec::consolidate::dv_settle_part_impl(
            rel, part_id, d, horizon, release, nrelease,
        )
    }
}
pub unsafe fn sift_r3_dv_read_stream(
    rel: *mut sift_abi::HostRel,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    stream_len: *mut u32,
    out: *mut *mut CDv,
) -> Result<(), sift_host::SiftError> {
    let dv = dv_read_stream_impl(rel, desc, granule_rows, stream_len)?;
    unsafe { *out = dv };
    Ok(())
}
pub unsafe fn sift_r3_dv_gran_bits(
    g: &CDvGran,
    out: &mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = &*g;
        let words = (g.granule_rows as usize).div_ceil(64);
        let bits = scope_alloc(words.max(1) * 8, true)?.cast::<u64>();
        for &r in opt_slice(g.rows, g.ndead as usize) {
            *bits.add((r >> 6) as usize) |= 1u64 << (r & 63);
        }
        *out = bits;
        Ok(())
    }
}
pub fn sift_r3_dv_walk_begin(
    w: &mut CDvWalk,
    rel: *mut sift_abi::HostRel,
    desc: *const CPartDesc,
    granule_rows: *const u16,
) -> Result<(), sift_host::SiftError> {
    dv_walk_begin_impl(w, rel, desc, granule_rows)
}
pub unsafe fn sift_r3_dv_walk_next(
    w: &mut CDvWalk,
    g: &mut CDvGran,
    out_more: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let more = dv_walk_next_impl(w, g)?;
        *out_more = more;
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_read_masks(
    rel: *mut sift_abi::HostRel,
    desc: *const CPartDesc,
    dir: *const CGranuleDesc,
    ngranules: u32,
    out: &mut *mut CDvMask,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let caller = sift_r3_mcxt_current();
        let mut eb = SiftErrBuf::default();
        let scratch = sift_r3_dv_alloc_scratch_cx(caller, c"sift vacuum dv walk".as_ptr(), &mut eb);
        if scratch.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        let masks = scope_alloc(
            (ngranules.max(1) as usize) * core::mem::size_of::<CDvMask>(),
            true,
        )?
        .cast::<CDvMask>();
        {
            let _ = sift_r3_mcxt_switch(scratch.cast());
        }
        let res = (|| -> Result<(), SiftError> {
            let rows = scope_alloc((ngranules.max(1) as usize) * 2, false)?.cast::<u16>();
            for i in 0..ngranules as usize {
                let nr = *dir.byte_add(i * 64 + 12).cast::<u16>();
                *rows.add(i) = nr;
            }
            let mut hc = CXidHorizonCacheBuf([0; 528]);
            sift_r3_dv_horizon_init_try(&mut hc, 0)?;
            let mut walk = <CDvWalk as FromZeros>::new_zeroed();
            dv_walk_begin_impl(&mut walk, rel, desc, rows)?;
            let mut g = <CDvGran as FromZeros>::new_zeroed();
            while dv_walk_next_impl(&mut walk, &mut g)? {
                let _ = gran_unabort(&mut g, &mut hc)?;
                if g.ndead > 0 {
                    {
                        let _ = sift_r3_mcxt_switch(caller);
                    }
                    let words = (g.granule_rows as usize).div_ceil(64);
                    let bits = scope_alloc(words.max(1) * 8, true)?.cast::<u64>();
                    for &r in opt_slice(g.rows, g.ndead as usize) {
                        *bits.add((r >> 6) as usize) |= 1u64 << (r & 63);
                    }
                    {
                        *masks.add(g.granule_id as usize) = CDvMask {
                            bits,
                            ndead: g.ndead,
                            _pad: 0,
                        };
                        let _ = sift_r3_mcxt_switch(scratch.cast());
                    }
                }
                sift_dv_gran_free(&mut g);
            }
            sift_dv_walk_end(&mut walk);
            Ok(())
        })();
        {
            let _ = sift_r3_mcxt_switch(caller);
            sift_r3_dv_delete_release_cx(scratch.cast());
        }
        res?;
        *out = masks;
        Ok(())
    }
}
pub unsafe fn sift_r3_dv_image_read(
    rel: *mut sift_abi::HostRel,
    desc: *const CPartDesc,
    granule_rows: *const u16,
    unaborted: &mut bool,
    out: *mut *mut CDvImage,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_dv_count_image_walk();
        let img = scope_alloc(core::mem::size_of::<CDvImage>(), true)?.cast::<CDvImage>();
        let mut w = <CDvWalk as FromZeros>::new_zeroed();
        dv_walk_begin_impl(&mut w, rel, desc, granule_rows)?;
        let mut hc = CXidHorizonCacheBuf([0; 528]);
        sift_r3_dv_horizon_init_try(&mut hc, 0)?;
        let h = &*w.bytes.cast::<CDvHeaderData>();
        let cap = (h.ndirty_granules as usize) + ((*w.tail).ndirty as usize) + 1;
        (*img).bytes = w.bytes;
        (*img).base_len = w.base_len;
        (*img).g = alloc_huge(cap * core::mem::size_of::<ImageGran>(), false)?.cast();
        *unaborted = false;
        let mut g = <CDvGran as FromZeros>::new_zeroed();
        while dv_walk_next_impl(&mut w, &mut g)? {
            let dropped = gran_unabort(&mut g, &mut hc)?;
            let whole = !w.patched && !dropped;
            *unaborted |= dropped;
            if g.ndead > 0 {
                let idx = (*img).n as usize;
                (*img).n += 1;
                *(*img).g.add(idx) = if whole {
                    ImageGran {
                        granule_id: g.granule_id,
                        _pad: 0,
                        ent: w.ent,
                        patch: FromZeros::new_zeroed(),
                    }
                } else {
                    ImageGran {
                        granule_id: g.granule_id,
                        _pad: 0,
                        ent: ptr::null(),
                        patch: g,
                    }
                };
            }
            if g.ndead == 0 || whole {
                sift_dv_gran_free(&mut g);
            }
        }
        w.bytes = ptr::null();
        sift_dv_walk_end(&mut w);
        *out = img;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftR3DvImageMergeArgs<'a0> {
    pub img: *const CDvImage,
    pub marks: *const CDvMark,
    pub n: c_int,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub granule_rows: *const u16,
    pub len: &'a0 mut u32,
    pub out: *mut *mut c_char,
}
pub unsafe fn sift_r3_dv_image_merge(
    SiftR3DvImageMergeArgs {
        img,
        marks,
        n,
        part_gen,
        dv_gen,
        ngranules,
        granule_rows,
        len,
        out,
    }: SiftR3DvImageMergeArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let nimg = if !img.is_null() { (*img).n } else { 0 };
        let mut t = marks_sorted(marks, n, ngranules, granule_rows)?;
        let hz = dv_horizon_open()?;
        let b = sift_dvb_new(&hz.ops, ngranules, part_gen, dv_gen);
        let mut a = 0u32;
        let mut i = 0usize;
        while a < nimg || i < t.len() {
            let gid = if a == nimg {
                t[i].granule
            } else if i == t.len() {
                (*(*img).g.add(a as usize)).granule_id
            } else {
                (*(*img).g.add(a as usize)).granule_id.min(t[i].granule)
            };
            let s = if a < nimg && (*(*img).g.add(a as usize)).granule_id == gid {
                let p = (*img).g.add(a as usize);
                a += 1;
                Some(&*p)
            } else {
                None
            };
            let (run_start, m) = marks_run(&mut t, &mut i, gid);
            if m > 0 {
                let mut base = <CDvGran as FromZeros>::new_zeroed();
                let mut g = CDvGran {
                    granule_id: gid,
                    granule_rows: *granule_rows.add(gid as usize),
                    _pad0: 0,
                    ndead: 0,
                    _pad1: 0,
                    rows: ptr::null_mut(),
                    xmax: ptr::null_mut(),
                    xid_max: 0,
                };
                let bg = if let Some(ig) = s {
                    if !ig.ent.is_null() {
                        let im = &*img;
                        let why = dvd_read_granule_impl(
                            &mut base,
                            &*ig.ent,
                            ptr::null(),
                            &*im.bytes.cast::<CDvHeaderData>(),
                            im.bytes,
                            im.base_len,
                            granule_rows,
                        )?;
                        if !why.is_null() {
                            let msg = CStr::from_ptr(why).to_string_lossy();
                            return Err(corrupt_err(format!(
                                "the granule of a deletion vector read before does not read: {msg}"
                            )));
                        }
                        Some(&base)
                    } else {
                        Some(&ig.patch)
                    }
                } else {
                    None
                };
                merge_rows(&mut g, bg, &t[run_start..run_start + m])?;
                dvb_gran_impl(&mut *b, &g)?;
                sift_dv_gran_free(&mut g);
                if !base.rows.is_null() {
                    sift_dv_gran_free(&mut base);
                }
            } else if let Some(ig) = s {
                if !ig.ent.is_null() {
                    dvb_raw_impl(&mut *b, &*ig.ent, (*img).bytes)?;
                } else {
                    dvb_gran_impl(&mut *b, &ig.patch)?;
                }
            }
        }
        let mut bx = Box::from_raw(b);
        let (ptr, out_len) = dvb_finish_impl(&mut bx, ptr::null())?;
        *len = out_len;
        *out = ptr;
        Ok(())
    }
}
