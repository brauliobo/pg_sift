use crate::guard::opt_slice;
use core::ffi::c_int;
use sift_bm25::posting::pos_driver::{PosCache, PosIoHost, PosMeta, PosReaderState, filter_phrase_group};
use sift_host::SiftError;
use sift_pg_core::bm25::simd::SiftGrp;

#[derive(Debug)]
pub struct RsPosCache(pub(crate) PosCache);

#[derive(Debug)]
pub struct RsPosReader(pub(crate) PosReaderState);

/* ---- PosCache & PosReader ---- */

pub fn sift_rs_pos_cache_new() -> Box<RsPosCache> {
    Box::new(RsPosCache(PosCache::default()))
}

pub fn sift_rs_pos_get(
    cache: &mut RsPosCache,
    host: &mut impl PosIoHost,
    meta: PosMeta,
    inline_pos: Option<&[u8]>,
    rank: u32,
    mut reserve_cb: impl FnMut(u32, &[u32]),
) -> Result<(), SiftError> {
    let inl = if (meta.flags & 0x02) != 0 { inline_pos.unwrap_or(&[]) } else { &[] };
    let mut tmp = Vec::new();
    cache.0.positions(host, meta, inl, rank, &mut tmp)?;
    reserve_cb(tmp.len() as u32, &tmp);
    Ok(())
}

pub fn sift_rs_pr_open(meta: PosMeta, inline_pos: Option<&[u8]>) -> Box<RsPosReader> {
    let inl = if (meta.flags & 0x02) != 0 { inline_pos.unwrap_or(&[]) } else { &[] };
    Box::new(RsPosReader(PosReaderState::open(meta, inl)))
}

pub fn sift_rs_pr_next<'a>(r: &'a mut RsPosReader, host: &mut impl PosIoHost) -> Result<&'a [u8], SiftError> {
    r.0.next_record(host)
}

pub fn sift_rs_pr_record<'a>(
    r: &'a mut RsPosReader,
    host: &mut impl PosIoHost,
    rank: u32,
) -> Result<&'a [u8], SiftError> {
    r.0.record_at(host, rank)
}

pub fn sift_rs_pr_ckpt_ok(r: &RsPosReader, host: &mut impl PosIoHost, rank: u32) -> Result<bool, SiftError> {
    r.0.ckpt_ok(host, rank)
}

pub fn sift_rs_pr_rest(r: &RsPosReader) -> u64 {
    r.0.rest()
}

/* ---- Phrase Group Filter ---- */

pub(super) unsafe fn sift_rs_phrase_filter_group(
    g: &SiftGrp,
    dst: &mut [core::mem::MaybeUninit<u8>],
    pred: impl FnMut(c_int, c_int) -> Result<bool, SiftError>,
    out: &mut SiftGrp,
) -> Result<bool, SiftError> {
    let bytes = sift_bm25::bitmap::pages_count(&g.pages) as usize * g.w as usize;
    let src = unsafe { opt_slice(g.off, bytes) };
    let Some(pages) = filter_phrase_group(g.pages, g.w as usize, src, dst, pred)? else {
        return Ok(false);
    };
    *out = SiftGrp { gid: g.gid, w: g.w, base: 0, n: 0, pages, off: dst.as_ptr().cast() };
    Ok(true)
}

pub fn sift_rs_phrase_match_eval(
    order: &[c_int],
    leaves: &[c_int],
    offs: Option<&[c_int]>,
    mut fetch: impl FnMut(c_int) -> Result<Vec<u32>, SiftError>,
) -> Result<bool, SiftError> {
    let nt = order.len();
    if nt == 2 {
        let i0 = order[0] as usize;
        let i1 = order[1] as usize;
        let oa = offs.map_or(i0 as u32, |o| o[i0] as u32);
        let ob = offs.map_or(i1 as u32, |o| o[i1] as u32);
        return Ok(sift_bm25::posting::phrase::phrase_match2(&fetch(leaves[i0])?, oa, &fetch(leaves[i1])?, ob));
    }
    let mut fetched: Vec<Vec<u32>> = Vec::with_capacity(nt);
    let mut ovec = Vec::with_capacity(nt);
    for &oi in order {
        fetched.push(fetch(leaves[oi as usize])?);
        ovec.push(offs.map_or(oi as u32, |o| o[oi as usize] as u32));
    }
    let drive = if nt > 0 && fetched[0].len() > 64 {
        fetched.iter().enumerate().min_by_key(|(_, s)| s.len()).map_or(0, |(i, _)| i)
    } else {
        0
    };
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
        slices.push(&fetched[k]);
        doffs.push(ovec[k]);
    }
    let mut scratch = vec![0u32; slices.first().map_or(0, |s| s.len())];
    Ok(sift_bm25::posting::phrase::phrase_match_n(&slices, &doffs, &mut scratch))
}
