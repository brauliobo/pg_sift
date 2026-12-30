use super::SiftCur;
use core::ffi::c_int;
use sift_bm25::posting::stream_driver::{PostStreamHost, PostStreamState, StreamOpenMeta};
use sift_bm25::posting::tf::CGroupBounds;
use sift_host::SiftError;
use sift_pg_core::bm25::simd::SiftGrp;

#[derive(Debug)]
pub struct RsPostStream(pub(crate) PostStreamState);

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_ps_open(
    host: &mut impl PostStreamHost,
    post_off: u64,
    blob_len: u64,
    codec_len: u64,
    df: u32,
    nnib: u32,
    pos_len: u64,
    flags: u8,
) -> Result<(*mut RsPostStream, StreamOpenMeta), SiftError> {
    let (st, meta) = PostStreamState::open(
        host, post_off, blob_len, codec_len, df, nnib, pos_len, flags,
    )?;
    Ok((Box::into_raw(Box::new(RsPostStream(st))), meta))
}

pub unsafe fn sift_rs_ps_clone(src: *const RsPostStream) -> *mut RsPostStream {
    // SAFETY: `src` is a valid `RsPostStream`.
    let cloned = unsafe { (*src).0.clone_fresh() };
    Box::into_raw(Box::new(RsPostStream(cloned)))
}

pub unsafe fn sift_rs_ps_drop(s: *mut RsPostStream) {
    // SAFETY: `s` was allocated via `Box::into_raw` in `sift_rs_ps_open`/`sift_rs_ps_clone`.
    unsafe { sift_pg_base::guard::drop_raw_box(s) };
}

pub fn sift_rs_ps_is_list(s: &RsPostStream) -> bool {
    s.0.is_list
}

pub fn sift_rs_ps_nwin(s: &RsPostStream) -> u32 {
    s.0.nwin
}

pub fn sift_rs_ps_nrows(s: &RsPostStream) -> u32 {
    s.0.nrows
}

pub fn sift_rs_ps_groups_off(s: &RsPostStream) -> u64 {
    s.0.groups
}

pub fn sift_rs_ps_plen(s: &RsPostStream) -> u64 {
    s.0.plen
}

pub fn sift_rs_ps_fmt11_bytes(s: &RsPostStream) -> u64 {
    s.0.fmt11_bytes()
}

pub fn sift_rs_ps_rewind_list(s: &mut RsPostStream) -> (u8, u32) {
    s.0.list_span_idx = 0;
    (s.0.list_ob, s.0.list_w)
}

pub fn sift_rs_ps_window_bound(
    s: &mut RsPostStream,
    host: &mut impl PostStreamHost,
    i: u32,
) -> Result<*const CGroupBounds, SiftError> {
    let st = &mut s.0;
    let slot = st.ensure_window(host, i)?;
    let w = &st.win[slot];
    Ok(&raw const w.bounds[(i - w.first) as usize])
}

pub fn sift_rs_ps_window_max_bound(
    s: &RsPostStream,
    host: &mut impl PostStreamHost,
    win: u32,
) -> Result<c_int, SiftError> {
    s.0.window_max_bound(host, win)
}

pub fn sift_rs_ps_window_seek(
    s: &mut RsPostStream,
    host: &mut impl PostStreamHost,
    start: u32,
    gid: u32,
) -> Result<u32, SiftError> {
    s.0.window_seek_gid(host, start, gid)
}

pub unsafe fn sift_rs_ps_locate(
    s: &mut RsPostStream,
    cur: *mut SiftCur,
    host: &mut impl PostStreamHost,
    start: u32,
    gid: u32,
) -> Result<u32, SiftError> {
    let st = &mut s.0;
    let idx = st.window_seek_gid(host, start, gid)?;
    if idx < st.ng {
        let slot = st.ensure_window(host, idx)?;
        let w = &st.win[slot];
        let wide = st.wide;
        // SAFETY: `cur` is a valid grouped cursor.
        unsafe {
            let gr = &mut (*cur).u.gr;
            gr.first = w.first;
            gr.key = w.key.as_ptr();
            gr.base = w.base.as_ptr();
            gr.poff_is_64 = u8::from(wide);
            gr.poff = w.poff32.as_ptr();
            gr.poff64 = w.poff64.as_ptr().cast::<u8>();
        }
    }
    Ok(idx)
}

pub fn sift_rs_ps_group_read(
    s: &mut RsPostStream,
    host: &mut impl PostStreamHost,
    off: u64,
    len: u32,
) -> Result<*const u8, SiftError> {
    let slice = s.0.read_group_payload(host, off, len)?;
    Ok(slice.as_ptr())
}

pub fn sift_rs_ps_group_all_tf1(
    s: &mut RsPostStream,
    host: &mut impl PostStreamHost,
    gr_i: u32,
) -> Result<bool, SiftError> {
    s.0.group_all_tf1(host, gr_i)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sift_rs_ps_tf_range(
    s: &mut RsPostStream,
    host: &mut impl PostStreamHost,
    gr_i: u32,
    base: u32,
    n: u32,
    blk_rank: u32,
    blk_cnt: u32,
    is_block: bool,
) -> Result<(), SiftError> {
    s.0.decode_tf_range(host, gr_i, base, n, blk_rank, blk_cnt, is_block)
}

#[allow(clippy::too_many_arguments)]
pub fn sift_rs_ps_bmw128_ub(
    s: &RsPostStream,
    host: &mut impl PostStreamHost,
    rank_lo: u32,
    rank_hi: u32,
    k1: f32,
    b: f32,
    avgdl: f32,
    w_scale: f32,
) -> Result<f32, SiftError> {
    s.0.bmw128_ub(host, rank_lo, rank_hi, k1, b, avgdl, w_scale)
}

pub(crate) unsafe fn sift_rs_ps_list_seek(
    s: &mut RsPostStream,
    cur: *mut SiftCur,
    host: &mut impl PostStreamHost,
    target: u32,
    mut ls_seek: impl FnMut(*mut SiftCur, u32) -> Result<*const SiftGrp, SiftError>,
) -> Result<*const SiftGrp, SiftError> {
    // SAFETY: `cur` is a valid list cursor.
    unsafe {
        let st = &mut s.0;
        let cursor = &*cur;
        if cursor.state == 2 {
            return Ok(core::ptr::null());
        }
        if cursor.state == 1 && cursor.g.gid >= target {
            return Ok(&cursor.g);
        }
        loop {
            let cur_sp = st.list_span_idx.saturating_sub(1);
            let sp = st.list_seek_target_span(host, target)?;
            if st.list_span_idx == 0 || sp > cur_sp {
                let slice = st.load_list_spans(host, sp, sp)?;
                bind_list_span(&mut *cur, &st.payload, slice.len, slice.prev, slice.n);
            }
            let g = ls_seek(cur, target)?;
            if g.is_null() {
                if st.list_span_hi < st.df {
                    let next_sp = st.list_span_idx;
                    let slice = st.load_list_spans(host, next_sp, next_sp)?;
                    bind_list_span(&mut *cur, &st.payload, slice.len, slice.prev, slice.n);
                    continue;
                }
                (*cur).state = 2;
                return Ok(core::ptr::null());
            }
            let ls = &(*cur).u.ls;
            let (at_end, gid) = (ls.i == ls.n, (*g).gid);
            if at_end
                && st.list_span_hi < st.df
                && let Some(slice) = st.list_extend_spans_for_gid(host, gid)?
            {
                bind_list_span(&mut *cur, &st.payload, slice.len, slice.prev, slice.n);
                let g2 = ls_seek(cur, gid)?;
                if g2.is_null() {
                    return Err(SiftError::corrupt_index(format!(
                        "sift: term blob at {} does not match its dictionary entry",
                        st.post_off
                    )));
                }
            }
            let group = &mut (*cur).g;
            group.base += st.list_span_lo;
            return Ok(group);
        }
    }
}

fn bind_list_span(cur: &mut SiftCur, payload: &[u8], len: usize, prev: u64, n: u32) {
    // SAFETY: `len <= payload.len()`.
    unsafe {
        let p = payload.as_ptr();
        cur.u.ls.p = p;
        cur.u.ls.end = p.add(len);
        cur.u.ls.prev = prev;
        cur.u.ls.n = n;
        cur.u.ls.i = 0;
        cur.u.ls.bi = 0;
        cur.u.ls.cstart = 0;
        cur.u.ls.bn = 0;
        cur.u.ls.ck = 0;
        cur.u.ls.cb.cnt = 0;
        cur.state = 0;
    }
}
