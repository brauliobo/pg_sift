//! Split companion module for `core_f1_live.rs`.

#[allow(unused_imports)]
use super::core_f1_live::prelude::*;
#[allow(unused_imports)]
use super::core_f1_live::{
    CSiftLive2Dead, CSiftLive2RegionRef, CSiftLiveBridge, LiveEdit, LiveEmit, SIFT_BLKS_PER_SB,
    SIFT_LIVE2_BOUND_ENTRY_SIZE, SIFT_MAX_FIELDS, SIFT_SEG_DIRTY, SIFT_SEGHEADER_EXTENTS_OFF,
    eb_msg, live_byte_kept_rs, live_byte_rs, live_clear_rs, live_copy_rs, live_set_dirty_cb,
    live_start, live_written_bytes_rs, live2_bounds_header_rs, live2_bounds_off, live2_bytes,
    live2_changed_pages_rs, live2_copy_into_edit, live2_dirty_start, live2_write_run_rs,
    payload_bytes, payload_off, payload_page, payload_pages, seg_read_header_used_rs,
    sift_dir_clear_order, sift_live_write, sift_seg_mark_dirty, sift_seg_read_header,
    sift_seg_read_header_used,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_check(l_ptr: *const CSiftLiveBridge) {
    let l = unsafe { *l_ptr };
    let mut local_eb = SiftErrBuf::zeroed();
    if !live_check_rs(l.npages, l.nsb, l.nbits, &mut local_eb).is_ok() {
        unsafe {
            pg_rs_call(l.index, |eb| {
                raise_seg_corrupt(l.index, l.generation, eb_msg(&local_eb), eb)
            })
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_byte(
    l_ptr: *const CSiftLiveBridge,
    b: u64,
    buf: *mut i32,
) -> u8 {
    let l = unsafe { *l_ptr };
    let mut out = 0u8;
    unsafe { pg_rs_call(l.index, |eb| live_byte_rs(&l, b, &mut *buf, &mut out, eb)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_byte_kept(
    l_ptr: *const CSiftLiveBridge,
    b: u64,
    pin: *mut i32,
) -> u8 {
    let l = unsafe { *l_ptr };
    let mut out = 0u8;
    unsafe {
        pg_rs_call(l.index, |eb| {
            live_byte_kept_rs(&l, b, &mut *pin, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_copy(
    l_ptr: *const CSiftLiveBridge,
    b: u64,
    len: u64,
    out: *mut u8,
) {
    let l = unsafe { *l_ptr };
    unsafe { pg_rs_call(l.index, |eb| live_copy_rs(&l, b, len, out, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_dirty(l_ptr: *const CSiftLiveBridge, out: *mut u8) {
    let l = unsafe { *l_ptr };
    unsafe {
        pg_rs_call(l.index, |eb| {
            live_copy_rs(&l, 8, u64::from(l.nsb).div_ceil(8), out, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_ndead(l_ptr: *const CSiftLiveBridge) -> u32 {
    let l = unsafe { *l_ptr };
    let mut lh = [0u32; 2];
    unsafe {
        pg_rs_call(l.index, |eb| {
            crate::r3_core_ffi::st_try!(live_copy_rs(&l, 0, 8, lh.as_mut_ptr().cast(), eb));
            if u64::from(lh[1]) > l.nbits {
                let msg = format!("Liveness header counts {} dead of {} rows.", lh[1], l.nbits);
                return raise_seg_corrupt(l.index, l.generation, &msg, eb);
            }
            SiftStatus::Ok
        });
    }
    lh[1]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_bits(
    l_ptr: *const CSiftLiveBridge,
    rank: u64,
    n: u32,
    out: *mut u64,
    nwords: u32,
) {
    if n == 0 {
        unsafe { ptr::write_bytes(out, 0, nwords as usize) };
        return;
    }
    let l = unsafe { *l_ptr };
    let sh = (rank % 8) as u32;
    let nin = (sh + n).div_ceil(8);
    let nw = (n as usize).div_ceil(64);
    let mut raw = vec![0u8; nw * 8 + 8];
    unsafe {
        pg_rs_call(l.index, |eb| {
            live_copy_rs(
                &l,
                live_start(l.nsb) + rank / 8,
                u64::from(nin),
                raw.as_mut_ptr(),
                eb,
            )
        });
        live_bits_unpack_rs(raw.as_ptr(), sh, n, out, nwords);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_clear(
    l_ptr: *const CSiftLiveBridge,
    sbidx: u32,
    dead: *const u64,
    nd: c_int,
) {
    let l = unsafe { *l_ptr };
    let bits = unsafe { core::slice::from_raw_parts(dead, nd.max(0) as usize) };
    unsafe {
        pg_rs_call(l.index, |eb| {
            live_clear_rs(
                &l,
                8 + u64::from(sbidx / 8),
                1u8 << (sbidx % 8),
                live_start(l.nsb) * 8,
                bits,
                None,
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_live2_write(
    wt: *mut c_void,
    generation: u64,
    nsb: u32,
    nslots: u32,
    regions: *mut c_void,
    rows: *mut c_void,
    fields: bool,
    first: *mut u32,
    npages: *mut u32,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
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
            let mut ra = SiftF1PgArgs::default();
            ra.n[0] = 5;
            ra.p[0] = wt;
            ra.n[2] = np;
            crate::r3_core_ffi::st_try!(pg_op(5, &mut ra, eb));
            *first = ra.n[1];
            let mut em = LiveEmit {
                wt,
                generation,
                first: ra.n[1],
                next: 0,
                used: 0,
                page: vec![0u8; SIFT_BLCKSZ],
            };
            let h_bytes = core::slice::from_raw_parts(
                ptr::from_ref(&h).cast::<u8>(),
                size_of::<SiftLive2HeaderDataC>(),
            );
            crate::r3_core_ffi::st_try!(em.emit(h_bytes, eb));
            crate::r3_core_ffi::st_try!(
                em.emit_zeros(h.reg_off - size_of::<SiftLive2HeaderDataC>() as u64, eb)
            );
            let mut rwa = SiftF1PgArgs::default();
            rwa.n[0] = 15;
            rwa.p[0] = regions;
            crate::r3_core_ffi::st_try!(pg_op(5, &mut rwa, eb));
            let mut rref = CSiftLive2RegionRef {
                after: u32::MAX,
                _pad: 0,
                end: 0,
            };
            if refs > 0 {
                let mut rda = SiftF1PgArgs::default();
                rda.n[0] = 16;
                rda.p[0] = regions;
                rda.p[1] = ptr::from_mut(&mut rref).cast();
                rda.u[0] = size_of::<CSiftLive2RegionRef>() as u64;
                crate::r3_core_ffi::st_try!(pg_op(5, &mut rda, eb));
                refs -= 1;
            }
            let mut end = 0u64;
            let mut i = 0u32;
            let mut offsets = [0u64; 256];
            while i <= nsb {
                let n = ((nsb + 1 - i) as usize).min(offsets.len());
                for slot in offsets.iter_mut().take(n) {
                    if rref.after == i {
                        end = rref.end;
                        rref.after = u32::MAX;
                        if refs > 0 {
                            let mut rda = SiftF1PgArgs::default();
                            rda.n[0] = 16;
                            rda.p[0] = regions;
                            rda.p[1] = ptr::from_mut(&mut rref).cast();
                            rda.u[0] = size_of::<CSiftLive2RegionRef>() as u64;
                            crate::r3_core_ffi::st_try!(pg_op(5, &mut rda, eb));
                            refs -= 1;
                        }
                    }
                    *slot = end;
                    i += 1;
                }
                let ob = core::slice::from_raw_parts(offsets.as_ptr().cast::<u8>(), n * 8);
                crate::r3_core_ffi::st_try!(em.emit(ob, eb));
            }
            sift_spool_close(regions);
            rwa.p[0] = rows;
            crate::r3_core_ffi::st_try!(pg_op(5, &mut rwa, eb));
            let mut buf = vec![0u8; SIFT_PAGE_PAYLOAD];
            let mut left = rowbytes;
            while left > 0 {
                let n = (left as usize).min(SIFT_PAGE_PAYLOAD);
                let mut rda = SiftF1PgArgs::default();
                rda.n[0] = 16;
                rda.p[0] = rows;
                rda.p[1] = buf.as_mut_ptr().cast();
                rda.u[0] = n as u64;
                crate::r3_core_ffi::st_try!(pg_op(5, &mut rda, eb));
                crate::r3_core_ffi::st_try!(em.emit(&buf[..n], eb));
                left -= n as u64;
            }
            sift_spool_close(rows);
            crate::r3_core_ffi::st_try!(em.emit_zeros(u64::from(nslots) * 4, eb));
            if bcap > 0 {
                let bh = SiftLive2BoundsHdrC {
                    magic: SIFT_LIVE2_BOUNDS_MAGIC,
                    cap: bcap,
                    ..Default::default()
                };
                crate::r3_core_ffi::st_try!(em.emit_zeros(bnd_off - base_bytes, eb));
                let bhb = core::slice::from_raw_parts(
                    ptr::from_ref(&bh).cast::<u8>(),
                    size_of::<SiftLive2BoundsHdrC>(),
                );
                crate::r3_core_ffi::st_try!(em.emit(bhb, eb));
                crate::r3_core_ffi::st_try!(
                    em.emit_zeros(u64::from(bcap) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64, eb)
                );
            }
            if em.used > 0 {
                crate::r3_core_ffi::st_try!(em.flush(eb));
            }
            SiftStatus::Ok
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_header(
    l_ptr: *const CSiftLiveBridge,
    h: *mut SiftLive2HeaderDataC,
) {
    let l = unsafe { *l_ptr };
    unsafe {
        pg_rs_call(l.index, |eb| {
            crate::r3_core_ffi::st_try!(live_copy_rs(
                &l,
                0,
                size_of::<SiftLive2HeaderDataC>() as u64,
                h.cast(),
                eb,
            ));
            let mut local_eb = SiftErrBuf::zeroed();
            if !live2_header_check_rs(&*h, l.nsb, l.npages, l.nbits, &mut local_eb).is_ok() {
                return raise_seg_corrupt(l.index, l.generation, eb_msg(&local_eb), eb);
            }
            SiftStatus::Ok
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_dirty(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut u8,
) {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    unsafe {
        pg_rs_call(l.index, |eb| {
            live_copy_rs(
                &l,
                live2_dirty_start(&hr),
                u64::from(hr.nsb).div_ceil(8),
                out,
                eb,
            )
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_region(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    sbidx: u32,
    len: *mut u64,
) -> u64 {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    let mut start = 0u64;
    unsafe {
        pg_rs_call(l.index, |eb| {
            let mut reg = [0u64; 2];
            crate::r3_core_ffi::st_try!(live_copy_rs(
                &l,
                hr.reg_off + u64::from(sbidx) * 8,
                16,
                reg.as_mut_ptr().cast(),
                eb,
            ));
            let mut local_eb = SiftErrBuf::zeroed();
            if !live2_region_check_rs(
                &hr,
                sbidx,
                reg[0],
                reg[1],
                &mut start,
                &mut *len,
                &mut local_eb,
            )
            .is_ok()
            {
                return raise_seg_corrupt(l.index, l.generation, eb_msg(&local_eb), eb);
            }
            SiftStatus::Ok
        });
    }
    start
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_dead_fields(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut u64,
) -> bool {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    if live2_dirty_start(&hr) == size_of::<SiftLive2HeaderDataC>() as u64 {
        return false;
    }
    unsafe {
        pg_rs_call(l.index, |eb| {
            live_copy_rs(
                &l,
                size_of::<SiftLive2HeaderDataC>() as u64,
                (SIFT_MAX_FIELDS * 8) as u64,
                out.cast(),
                eb,
            )
        })
    };
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_clear(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    sbidx: u32,
    bits: *const u64,
    nd: c_int,
    dead: *mut CSiftLive2Dead,
) {
    let (l, hr, d) = unsafe { (*l_ptr, *h, *dead) };
    let bsl = unsafe { core::slice::from_raw_parts(bits, nd.max(0) as usize) };
    unsafe {
        pg_rs_call(l.index, |eb| {
            live_clear_rs(
                &l,
                live2_dirty_start(&hr) + u64::from(sbidx / 8),
                1u8 << (sbidx % 8),
                0,
                bsl,
                Some(&d),
                eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_dead(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    slot: u32,
) -> u32 {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    let mut v = 0u32;
    unsafe {
        pg_rs_call(l.index, |eb| {
            if slot >= hr.nslots {
                let msg = format!("Slot {slot} of a table of {}.", hr.nslots);
                return raise_seg_corrupt(l.index, l.generation, &msg, eb);
            }
            live_copy_rs(
                &l,
                hr.tbl_off + u64::from(slot) * 4,
                4,
                ptr::from_mut(&mut v).cast(),
                eb,
            )
        });
    }
    v
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_dead_all(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut u32,
) {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    unsafe {
        pg_rs_call(l.index, |eb| {
            live_copy_rs(&l, hr.tbl_off, u64::from(hr.nslots) * 4, out.cast(), eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_set_dead(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    slot: u32,
    nslots: u32,
    dead: *const u32,
) {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    let lo = hr.tbl_off + u64::from(slot) * 4;
    let hi = lo + u64::from(nslots) * 4;
    let is_final = slot + nslots == hr.nslots;
    let p0 = payload_page(lo);
    let p1 = if lo == hi { p0 } else { payload_page(hi - 1) };
    let src = if lo < hi {
        unsafe { core::slice::from_raw_parts(dead.cast::<u8>(), (hi - lo) as usize) }
    } else {
        &[]
    };
    unsafe {
        pg_rs_call(l.index, |eb| {
            let mut changed = vec![false; (p1 - p0 + 1) as usize];
            if lo < hi {
                crate::r3_core_ffi::st_try!(live2_changed_pages_rs(
                    &l,
                    lo,
                    hi,
                    src,
                    &mut changed,
                    eb
                ));
            }
            let mut p = p0;
            let mut header_done = false;
            while p <= p1 && lo < hi {
                if !changed[(p - p0) as usize] {
                    p += 1;
                    continue;
                }
                let mut q = p;
                while q < p1
                    && changed[(q + 1 - p0) as usize]
                    && ((q + 1 - p) as usize) < MAX_GENERIC_XLOG_PAGES
                {
                    q += 1;
                }
                let mut more = ((q + 1)..=p1).any(|r| changed[(r - p0) as usize]);
                if is_final && !more && p > 0 && (q - p + 1) as usize == MAX_GENERIC_XLOG_PAGES {
                    q -= 1;
                    more = true;
                }
                let tail = is_final && !more;
                crate::r3_core_ffi::st_try!(live2_write_run_rs(&l, lo, hi, src, p, q, tail, eb));
                header_done = tail;
                if header_done {
                    break;
                }
                p = q + 1;
            }
            if is_final && !header_done {
                let e = match LiveEdit::begin(&l, 0, 0, false, eb) {
                    Ok(e) => e,
                    Err(st) => return st,
                };
                let hh = &mut *(e.at(0).cast::<SiftLive2HeaderDataC>());
                hh.tbl_ndead = hh.ndead;
                return e.end(true, eb);
            }
            SiftStatus::Ok
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_bounds_header(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    bh: *mut SiftLive2BoundsHdrC,
) -> bool {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    let mut has = false;
    unsafe {
        pg_rs_call(l.index, |eb| {
            live2_bounds_header_rs(&l, &hr, &mut *bh, &mut has, eb)
        })
    };
    has
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_bounds_read(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    out: *mut *mut c_void,
    mcxt: *mut c_void,
) -> u32 {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    let off = live2_bounds_off(&hr);
    unsafe { *out = ptr::null_mut() };
    let mut res_n = 0u32;
    unsafe {
        pg_rs_call(l.index, |eb| {
            for _ in 0..2 {
                let mut bh1 = SiftLive2BoundsHdrC::default();
                let mut has1 = false;
                crate::r3_core_ffi::st_try!(live2_bounds_header_rs(
                    &l, &hr, &mut bh1, &mut has1, eb
                ));
                if !has1
                    || bh1.nentries == 0
                    || bh1.nentries > sift_f1_store::live::SIFT_LIVE2_BOUNDS_MAX
                {
                    return SiftStatus::Ok;
                }
                let n = bh1.nentries;
                let bytes = n as usize * SIFT_LIVE2_BOUND_ENTRY_SIZE;
                let entries = sift_host_alloc(mcxt.cast(), ptr::null_mut(), bytes, 8, false, eb);
                if entries.is_null() {
                    return SiftStatus::ErrOom;
                }
                let st = live_copy_rs(
                    &l,
                    off + size_of::<SiftLive2BoundsHdrC>() as u64,
                    bytes as u64,
                    entries.cast(),
                    eb,
                );
                if !st.is_ok() {
                    sift_host_free(entries);
                    return st;
                }
                let mut bh2 = SiftLive2BoundsHdrC::default();
                let mut has2 = false;
                let st = live2_bounds_header_rs(&l, &hr, &mut bh2, &mut has2, eb);
                if !st.is_ok() {
                    sift_host_free(entries);
                    return st;
                }
                let same = has2
                    && bh1.magic == bh2.magic
                    && bh1.cap == bh2.cap
                    && bh1.nentries == bh2.nentries
                    && bh1.ndead == bh2.ndead
                    && bh1.checksum == bh2.checksum
                    && bh1.pad == bh2.pad;
                if same && sift_live2_bounds_checksum(entries.cast(), n) == bh1.checksum {
                    *out = entries;
                    res_n = n;
                    return SiftStatus::Ok;
                }
                sift_host_free(entries);
            }
            SiftStatus::Ok
        });
    }
    res_n
}

fn live2_write_bhdr(
    l: &CSiftLiveBridge,
    off: u64,
    bytes: &[u8],
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let e = match LiveEdit::begin(
        l,
        off,
        off + size_of::<SiftLive2BoundsHdrC>() as u64 - 1,
        false,
        eb,
    ) {
        Ok(e) => e,
        Err(st) => return st,
    };
    live2_copy_into_edit(&e, off, bytes);
    e.end(true, eb)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live2_set_bounds(
    l_ptr: *const CSiftLiveBridge,
    h: *const SiftLive2HeaderDataC,
    entries: *const c_void,
    nentries: u32,
    ndead: u32,
) {
    let (l, hr) = unsafe { (*l_ptr, *h) };
    let off = live2_bounds_off(&hr);
    let ent_lo = off + size_of::<SiftLive2BoundsHdrC>() as u64;
    let ent_bytes = u64::from(nentries) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64;
    let ent_hi = ent_lo + ent_bytes;
    let span_end = ent_lo.max(ent_hi);
    let p_hdr0 = payload_page(off);
    let p_end = payload_page(span_end - 1);
    let ent_slice = if ent_bytes > 0 {
        unsafe { core::slice::from_raw_parts(entries.cast::<u8>(), ent_bytes as usize) }
    } else {
        &[]
    };
    unsafe {
        pg_rs_call(l.index, |eb| {
            let mut cur = SiftLive2BoundsHdrC::default();
            let mut has = false;
            let st = live2_bounds_header_rs(&l, &hr, &mut cur, &mut has, eb);
            if !st.is_ok() || !has {
                return st;
            }
            let next = SiftLive2BoundsHdrC {
                magic: SIFT_LIVE2_BOUNDS_MAGIC,
                cap: cur.cap,
                nentries,
                ndead,
                checksum: sift_live2_bounds_checksum(entries.cast(), nentries),
                pad: 0,
            };
            let next_bytes = core::slice::from_raw_parts(
                ptr::from_ref(&next).cast::<u8>(),
                size_of::<SiftLive2BoundsHdrC>(),
            );
            if ((p_end - p_hdr0 + 1) as usize) <= MAX_GENERIC_XLOG_PAGES {
                let e = match LiveEdit::begin(&l, off, span_end - 1, false, eb) {
                    Ok(e) => e,
                    Err(st) => return st,
                };
                live2_copy_into_edit(&e, off, next_bytes);
                if ent_bytes > 0 {
                    live2_copy_into_edit(&e, ent_lo, ent_slice);
                }
                return e.end(true, eb);
            }
            if cur.nentries > 0 {
                let mut empty = cur;
                empty.nentries = 0;
                empty.checksum = 0;
                let emp_b = core::slice::from_raw_parts(
                    ptr::from_ref(&empty).cast::<u8>(),
                    size_of::<SiftLive2BoundsHdrC>(),
                );
                crate::r3_core_ffi::st_try!(live2_write_bhdr(&l, off, emp_b, eb));
            }
            if ent_bytes > 0 {
                let p0 = payload_page(ent_lo);
                let p1 = payload_page(ent_hi - 1);
                let mut changed = vec![false; (p1 - p0 + 1) as usize];
                crate::r3_core_ffi::st_try!(live2_changed_pages_rs(
                    &l,
                    ent_lo,
                    ent_hi,
                    ent_slice,
                    &mut changed,
                    eb
                ));
                let mut p = p0;
                while p <= p1 {
                    if !changed[(p - p0) as usize] {
                        p += 1;
                        continue;
                    }
                    let mut q = p;
                    while q < p1
                        && changed[(q + 1 - p0) as usize]
                        && ((q + 1 - p) as usize) < MAX_GENERIC_XLOG_PAGES
                    {
                        q += 1;
                    }
                    crate::r3_core_ffi::st_try!(live2_write_run_rs(
                        &l, ent_lo, ent_hi, ent_slice, p, q, false, eb
                    ));
                    p = q + 1;
                }
            }
            live2_write_bhdr(&l, off, next_bytes, eb)
        });
    }
}
