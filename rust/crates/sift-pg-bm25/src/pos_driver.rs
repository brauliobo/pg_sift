use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::c_int;
use sift_bm25::posting::pos_driver::{
    KeySpoolHost, KeySpoolReader, PosCache, PosIoHost, PosMeta, PosReaderState,
    filter_phrase_group, keyspool_add_all, keyspool_encode_list,
};
use sift_host::SiftError;
use sift_pg_core::bm25::simd::SiftGrp;

#[derive(Debug)]
pub struct RsKeySpoolRead(pub(crate) KeySpoolReader);

#[derive(Debug)]
pub struct RsPosCache(pub(crate) PosCache);

#[derive(Debug)]
pub struct RsPosReader(pub(crate) PosReaderState);

/* ---- KeySpool ---- */

pub fn sift_rs_ks_add(
    host: &mut impl KeySpoolHost,
    keys: &[u64],
    last_io: &mut u64,
    maxoff_io: &mut u32,
) -> Result<(), SiftError> {
    keyspool_add_all(host, keys, last_io, maxoff_io)
}

pub fn sift_rs_ks_read_open(
    host: &mut impl KeySpoolHost,
    n: u32,
) -> Result<*mut RsKeySpoolRead, SiftError> {
    let r = KeySpoolReader::open(host, n)?;
    Ok(Box::into_raw(Box::new(RsKeySpoolRead(r))))
}

pub unsafe fn sift_rs_ks_read_drop(r: *mut RsKeySpoolRead) {
    if !r.is_null() {
        // SAFETY: `r` was allocated via `Box::into_raw` in `sift_rs_ks_read_open`.
        drop(unsafe { Box::from_raw(r) });
    }
}

pub fn sift_rs_ks_read_group(
    r: &mut RsKeySpoolRead,
    host: &mut impl KeySpoolHost,
    keys_out: &mut [u64],
) -> Result<u32, SiftError> {
    let k = r.0.next_group(host, keys_out)?;
    Ok(k as u32)
}

pub fn sift_rs_ks_encode_list(
    host: &mut impl KeySpoolHost,
    n: u32,
    maxoff: u32,
    write_sw: bool,
    has_tf_restarts: bool,
    has_out_restarts: bool,
) -> Result<u64, SiftError> {
    keyspool_encode_list(host, n, maxoff, write_sw, has_tf_restarts, has_out_restarts)
}

/* ---- PosCache & PosReader ---- */

pub fn sift_rs_pos_cache_new() -> *mut RsPosCache {
    Box::into_raw(Box::new(RsPosCache(PosCache::default())))
}

pub unsafe fn sift_rs_pos_cache_drop(c: *mut RsPosCache) {
    if !c.is_null() {
        // SAFETY: `c` was allocated via `Box::into_raw` in `sift_rs_pos_cache_new`.
        drop(unsafe { Box::from_raw(c) });
    }
}

pub unsafe fn sift_rs_pos_get(
    cache: &mut RsPosCache,
    host: &mut impl PosIoHost,
    meta: PosMeta,
    inline_pos: *const u8,
    rank: u32,
    reserve_cb: impl FnOnce(u32) -> *mut u32,
) -> Result<(), SiftError> {
    let inl = if (meta.flags & 0x02) != 0 {
        // SAFETY: inline positions occupy `meta.poslen` bytes.
        unsafe { opt_slice(inline_pos, meta.poslen as usize) }
    } else {
        &[]
    };
    let mut tmp = Vec::new();
    cache.0.positions(host, meta, inl, rank, &mut tmp)?;
    let dst = reserve_cb(tmp.len() as u32);
    if !tmp.is_empty() && !dst.is_null() {
        // SAFETY: `reserve_cb` allocated space for at least `tmp.len()` elements.
        unsafe { sift_pg_base::guard::write_slice(dst, tmp.as_ref()) };
    }
    Ok(())
}

pub unsafe fn sift_rs_pr_open(meta: PosMeta, inline_pos: *const u8) -> *mut RsPosReader {
    let inl = if (meta.flags & 0x02) != 0 {
        // SAFETY: inline positions occupy `meta.poslen` bytes.
        unsafe { opt_slice(inline_pos, meta.poslen as usize) }
    } else {
        &[]
    };
    Box::into_raw(Box::new(RsPosReader(PosReaderState::open(meta, inl))))
}

pub unsafe fn sift_rs_pr_drop(r: *mut RsPosReader) {
    if !r.is_null() {
        // SAFETY: `r` was allocated via `Box::into_raw` in `sift_rs_pr_open`.
        drop(unsafe { Box::from_raw(r) });
    }
}

pub fn sift_rs_pr_next<'a>(
    r: &'a mut RsPosReader,
    host: &mut impl PosIoHost,
) -> Result<&'a [u8], SiftError> {
    r.0.next_record(host)
}

pub fn sift_rs_pr_record<'a>(
    r: &'a mut RsPosReader,
    host: &mut impl PosIoHost,
    rank: u32,
) -> Result<&'a [u8], SiftError> {
    r.0.record_at(host, rank)
}

pub fn sift_rs_pr_ckpt_ok(
    r: &RsPosReader,
    host: &mut impl PosIoHost,
    rank: u32,
) -> Result<bool, SiftError> {
    r.0.ckpt_ok(host, rank)
}

pub fn sift_rs_pr_rest(r: &RsPosReader) -> u64 {
    r.0.rest()
}

/* ---- Phrase Group Filter ---- */

pub unsafe fn sift_rs_phrase_filter_group(
    g: *const SiftGrp,
    dst_buf: *mut u8,
    mut pred: impl FnMut(c_int, c_int) -> Result<bool, SiftError>,
    out_grp: *mut SiftGrp,
) -> Result<bool, SiftError> {
    // SAFETY: `g` and `dst_buf` cover `np * gr.w` bytes and `out_grp` is valid.
    unsafe {
        let gr = &*g;
        let np: usize = gr.pages.iter().map(|w| w.count_ones() as usize).sum();
        let bytes = np * (gr.w as usize);
        let (src, dst) = (opt_slice(gr.off, bytes), opt_slice_mut(dst_buf, bytes));
        let res = filter_phrase_group(gr.pages, gr.w as usize, src, dst, |page, off| {
            pred(page, off)
        })?;
        match res {
            Some(pages) => {
                *out_grp = SiftGrp {
                    gid: gr.gid,
                    w: gr.w,
                    base: 0,
                    n: 0,
                    pages,
                    off: dst_buf,
                };
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

pub unsafe fn sift_rs_phrase_match_eval(
    nterms: c_int,
    order: *const c_int,
    leaves: *const c_int,
    offs: *const c_int,
    mut fetch: impl FnMut(c_int) -> Result<(*const u32, usize), SiftError>,
) -> Result<bool, SiftError> {
    // SAFETY: `order`, `leaves`, and optional `offs` cover `nterms` entries.
    unsafe {
        let nt = nterms.max(0) as usize;
        let ord = opt_slice(order, nt);
        if nt == 2 {
            let i0 = ord[0] as usize;
            let i1 = ord[1] as usize;
            let l0 = *leaves.add(i0);
            let l1 = *leaves.add(i1);
            let oa = if offs.is_null() {
                i0 as u32
            } else {
                *offs.add(i0) as u32
            };
            let ob = if offs.is_null() {
                i1 as u32
            } else {
                *offs.add(i1) as u32
            };
            let (p0, n0) = fetch(l0)?;
            let (p1, n1) = fetch(l1)?;
            return Ok(sift_bm25::posting::phrase::phrase_match2(
                opt_slice(p0, n0),
                oa,
                opt_slice(p1, n1),
                ob,
            ));
        }
        let mut ptrs = Vec::with_capacity(nt);
        let mut lens = Vec::with_capacity(nt);
        let mut ovec = Vec::with_capacity(nt);
        for &oi in ord {
            let i = oi as usize;
            let l = *leaves.add(i);
            let o = if offs.is_null() {
                i as u32
            } else {
                *offs.add(i) as u32
            };
            let (p, n) = fetch(l)?;
            ptrs.push(p);
            lens.push(n);
            ovec.push(o);
        }
        let mut drive = 0usize;
        if nt > 0 && lens[0] > 64 {
            for k in 1..nt {
                if lens[k] < lens[drive] {
                    drive = k;
                }
            }
        }
        let mut slices: Vec<&[u32]> = Vec::with_capacity(nt);
        let mut doffs: Vec<u32> = Vec::with_capacity(nt);
        for s in 0..nt {
            let k = if s == 0 {
                drive
            } else if s - 1 < drive {
                s - 1
            } else {
                s
            };
            slices.push(opt_slice(ptrs[k], lens[k]));
            doffs.push(ovec[k]);
        }
        let mut scratch = vec![0u32; slices.first().map_or(0, |s| s.len())];
        Ok(sift_bm25::posting::phrase::phrase_match_n(
            &slices,
            &doffs,
            &mut scratch,
        ))
    }
}
