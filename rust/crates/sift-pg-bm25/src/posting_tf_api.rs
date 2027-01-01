use crate::bitmap_api::{cur_next as sift_next, gr_seek, sift_cur_gid_span, sift_cur_gids};
use crate::bmw128::sift_post_bmw128_ub_scan;
use crate::chunk::sift_grp_count;
use crate::dispatch::live::Cached;
use crate::host::unwrap_or_raise;
use crate::host::{host_alloc_arr_checked, sift_codec_corrupt};
use crate::kernels::sift_kern;
use crate::posting::PostingSlice;
use crate::posting_api::{
    BOUNDS_CACHE_MIN_NG, CSiftPostingCursor, SIFT_GS_ALL_TF1, SIFT_SEGCACHE_BOUNDS, SIFT_SPAN_MIN_DF,
    SIFT_TERM_ALL_TF1, SIFT_TERM_INLINE, pg_post_phase, pg_post_stat, pg_segcache_get_sr, raise_corrupt_blob,
};
use core::ffi::c_int;
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_bm25::posting::tf::{CGroupBounds, CTfPos, grouped_block_tf_seek, post_bmw128_ub_params};
use sift_bm25::posting::tf::{expand_bounds, fill_uniform_bounds, post_bounds_span_plan};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_simd::bm25::TF_BLOCK;
pub fn sift_post_bmw128_ub(
    c_ref: &CSiftPostingCursor,
    rank_lo: u32,
    rank_hi: u32,
    k1: f32,
    b: f32,
    avgdl: f32,
    w_scale: f32,
) -> f32 {
    if let Some(stream) = c_ref.cur.stream.get() {
        return unwrap_or_raise(stream.state.bmw128_ub(&mut stream.host(), rank_lo, rank_hi, k1, b, avgdl, w_scale));
    }
    let params = post_bmw128_ub_params(rank_lo, rank_hi, c_ref.info.df, c_ref.nbmw, k1, b, avgdl);
    let Some((blo, cnt, k1_1mb, k1_b_inv)) = params else {
        return -1.0;
    };
    let raw = &c_ref.resident.bmw[blo as usize * 4..][..cnt as usize * 4];
    let mut buf = [sift_bm25::posting::SiftBmw128::default(); 64];
    let mut best = 0.0f32;
    let mut i = 0usize;
    while i < cnt as usize {
        let n = (cnt as usize - i).min(64);
        for j in 0..n {
            let b = &raw[(i + j) * 4..][..4];
            buf[j] = sift_bm25::posting::SiftBmw128::from_le_bytes([b[0], b[1], b[2], b[3]]);
        }
        let s = sift_post_bmw128_ub_scan(&buf[..n], k1_1mb, k1_b_inv, w_scale);
        if s > best {
            best = s;
        }
        i += n;
    }
    if best > 0.0 { best * (1.0 + 1e-5) } else { 0.0 }
}
pub(super) fn post_rewind(c: &mut CSiftPostingCursor) {
    unsafe {
        let mut slot = core::mem::take(&mut c.cur.stream);
        if let Some(stream) = slot.get_mut().filter(|s| s.state.is_list) {
            stream.state.list_span_idx = 0;
            c.cur.init_list(0, u32::from(stream.state.list_ob), stream.state.list_w);
        } else if let Some(stream) = slot.get() {
            c.cur.reset();
            c.cur.seek = Some(gr_seek);
            c.cur.cur_kind = 1;
            c.cur.u.gr = crate::SiftCurGr {
                ng: c.ng,
                total: c.info.df,
                plen: stream.state.plen,
                wide: stream.state.wide,
                ..Default::default()
            };
        } else if !c.resident.blob.is_empty() {
            if let Err(msg) =
                crate::cursor_list::sift_rs_cur_blob_init(&mut c.cur, &c.resident.blob[..c.info.codec_len as usize])
            {
                sift_codec_corrupt(msg.as_ptr());
            }
            if !c.resident.restarts.is_empty() {
                c.cur.u.ls.restarts = c.resident.restarts;
                c.cur.u.ls.post_off = c.info.post_off;
            }
        } else {
            crate::cursor_list::sift_rs_cur_tids_init(&mut c.cur, &c.info.inline_keys[..c.info.df as usize]);
        }
        c.cur.stream = slot;
        c.next = CTfPos { rank: 0, nib: 0, esc: 0 };
    }
}
pub unsafe extern "C" fn sift_post_rewind(c: *mut CSiftPostingCursor) {
    unsafe { post_rewind(&mut *c) }
}
unsafe fn uniform_bounds(c: &mut CSiftPostingCursor, gids: Option<&[u32]>, lo: u32, count: usize) {
    unsafe {
        let raw = host_alloc_arr_checked::<CGroupBounds>(c.mcxt.as_ref(), count, false, true)
            .as_mut_ptr()
            .cast::<CGroupBounds>();
        let bounds = opt_slice_mut(raw, count);
        fill_uniform_bounds(bounds, gids, lo, c.info.max_bound);
        c.bounds = PostingSlice::bind(bounds);
    }
}
pub unsafe extern "C" fn sift_post_bounds(c: *mut CSiftPostingCursor, n: *mut c_int) -> *const CGroupBounds {
    unsafe {
        let c = &mut *c;
        match post_bounds(c) {
            Some(bounds) => {
                *n = bounds.len() as i32;
                bounds.as_ptr()
            }
            None => {
                *n = c.ng as i32;
                ptr::null()
            }
        }
    }
}
pub(super) unsafe fn post_bounds(c: &mut CSiftPostingCursor) -> Option<PostingSlice<CGroupBounds>> {
    unsafe {
        pg_post_phase(6);
        if c.bounds.bound() {
            return Some(c.bounds);
        }
        if let Some(stream) = c.cur.stream.get() {
            if !stream.state.is_list {
                return None;
            }
            let mut gids = Vec::new();
            post_rewind(c);
            while let Some(g) = sift_next(&mut c.cur) {
                gids.push(g.gid);
            }
            uniform_bounds(c, Some(&gids), 0, gids.len());
            post_rewind(c);
        } else if c.resident.score_count() != 0 {
            let mut handle = None;
            let bytes = (c.ng.max(1) as usize) * core::mem::size_of::<CGroupBounds>();
            let kept = !c.sr.is_null() && !c.uncached && c.ng >= BOUNDS_CACHE_MIN_NG;
            let bounds = if kept {
                let Cached { hit, obj, handle: pin } = crate::host::unwrap_or_raise(pg_segcache_get_sr(
                    &mut *c.sr,
                    SIFT_SEGCACHE_BOUNDS,
                    c.info.post_off,
                    bytes,
                    c.mcxt.as_ref(),
                ));
                let bounds = obj.cast::<CGroupBounds>();
                handle = pin;
                if hit {
                    c.bounds = PostingSlice::bind(opt_slice(bounds, c.ng as usize));
                    return Some(c.bounds);
                }
                bounds
            } else {
                host_alloc_arr_checked::<CGroupBounds>(c.mcxt.as_ref(), c.ng as usize, false, true)
                    .as_mut_ptr()
                    .cast::<CGroupBounds>()
            };
            let bounds = opt_slice_mut(bounds, c.ng as usize);
            pg_post_phase(3);
            let keys_bytes = &c.resident.blob[12..];
            let keys_ptr = keys_bytes.as_ptr().cast::<u32>();
            expand_bounds(opt_slice(keys_ptr, c.ng as usize), &c.resident.scores_decoded(), &c.resident.rows, bounds);
            if let Some(pin) = handle {
                pin.ready();
            }
            c.bounds = PostingSlice::bind(bounds);
        } else {
            let (mut lo, mut hi) = (0u32, 0u32);
            post_rewind(c);
            if !c.resident.blob.is_empty() && c.info.df > SIFT_SPAN_MIN_DF {
                (lo, hi) = sift_cur_gid_span(&c.cur);
            }
            let (mode, cnt) = post_bounds_span_plan(!c.resident.blob.is_empty(), c.info.df, lo, hi);
            if mode < 0 {
                raise_corrupt_blob(&c.info);
            }
            if mode > 0 {
                uniform_bounds(c, None, lo, cnt);
            } else {
                let gids = sift_cur_gids(&c.cur, cnt);
                uniform_bounds(c, Some(&gids), 0, gids.len());
            }
            post_rewind(c);
        }
        Some(c.bounds)
    }
}
pub unsafe fn sift_post_group_all_tf1(c_ref: &mut CSiftPostingCursor) -> bool {
    unsafe {
        if (c_ref.info.flags & SIFT_TERM_INLINE) != 0 {
            return false;
        }
        if (c_ref.info.flags & SIFT_TERM_ALL_TF1) != 0 {
            return true;
        }
        if let Some(stream) = c_ref.cur.stream.get_mut().filter(|s| !s.state.is_list) {
            let (st, mut host) = stream.parts();
            return unwrap_or_raise(st.group_all_tf1(&mut host, c_ref.cur.u.gr.i));
        }
        c_ref.resident.score_count() != 0
            && (c_ref.resident.score(c_ref.cur.u.gr.i as usize).flags & SIFT_GS_ALL_TF1) != 0
    }
}
/* ---- TF decoding & verification (`bm25/posting/tf.h`) ---- */
fn list_tf_seek(c: &CSiftPostingCursor, r: u32) -> CTfPos {
    unsafe {
        let data = &c.resident;
        let Ok(pos) =
            sift_bm25::posting::tf::list_tf_seek(c.next, r, &data.restarts, data.l1(), data.nibbles(), c.info.nnib)
        else {
            sift_codec_corrupt(c"tf stream: the L1 bits count more nibbles than the stream holds".as_ptr());
        };
        pos
    }
}
fn tf_check_bounds(c: &CSiftPostingCursor, pos: CTfPos, n: u32) {
    unsafe {
        let data = &c.resident;
        let rc = sift_bm25::posting::tf::tf_check_bounds(
            data.l1(),
            data.nibbles(),
            c.info.nnib,
            data.escapes().len() as u64,
            pos,
            n,
        );
        if rc == 1 {
            sift_codec_corrupt(c"tf stream: a group starts past the nibbles".as_ptr());
        }
        if rc == 2 {
            sift_codec_corrupt(c"tf stream: the nibbles of a group are not inside the stream".as_ptr());
        }
        if rc == 3 {
            sift_codec_corrupt(c"tf stream: the escape bytes of a group are not inside the stream".as_ptr());
        }
    }
}
unsafe fn decode_frequencies(
    c: &mut CSiftPostingCursor,
    n: u32,
    off: u32,
    cnt: u32,
    tf: &mut [MaybeUninit<u8>],
    is_block: bool,
) {
    unsafe {
        let base = c.cur.g.base;
        if c.info.flags & SIFT_TERM_INLINE != 0 {
            tf[..cnt as usize].write_copy_of_slice(&c.info.inline_tf[(base + off) as usize..][..cnt as usize]);
            return;
        }
        if sift_post_group_all_tf1(c) {
            tf[..cnt as usize].fill(MaybeUninit::new(1));
            return;
        }
        if u64::from(base) + u64::from(n) > u64::from(c.info.df) {
            sift_codec_corrupt(c"tf stream: a group lies past the last posting".as_ptr());
        }
        if let Some(stream) = c.cur.stream.get_mut() {
            let (st, mut host) = stream.parts();
            host.tf = tf;
            unwrap_or_raise(st.decode_tf_range(
                &mut host,
                if st.is_list { 0 } else { c.cur.u.gr.i },
                base,
                n,
                off,
                cnt,
                is_block,
            ));
            return;
        }
        let mut pos = if c.resident.score_count() == 0 {
            list_tf_seek(c, base + off)
        } else {
            let place = c.cur.u.gr.i;
            let gs = c.resident.score(place as usize);
            if is_block {
                let data = &c.resident;
                let Ok(pos) = grouped_block_tf_seek(
                    base,
                    n,
                    off,
                    &gs,
                    place,
                    &data.checkpoints_decoded(),
                    data.l1(),
                    data.nibbles(),
                    c.info.nnib,
                ) else {
                    sift_codec_corrupt(c"tf stream: the nibbles before a block are not inside the stream".as_ptr());
                };
                pos
            } else {
                CTfPos { rank: base, nib: gs.nib_base, esc: gs.esc_base }
            }
        };
        tf_check_bounds(c, pos, cnt);
        pg_post_stat(if is_block { 10 } else { 11 }, 1);
        pg_post_stat(12, u64::from(cnt));
        let k = &*sift_kern.load(Ordering::Relaxed);
        (k.tf_decode)(
            tf.as_mut_ptr().cast(),
            c.resident.l1().as_ptr(),
            c.resident.nibbles().as_ptr(),
            c.resident.escapes().as_ptr(),
            ptr::from_mut(&mut pos).cast(),
            cnt,
        );
        if !is_block || c.resident.score_count() == 0 {
            c.next = pos;
        }
    }
}
pub unsafe extern "C" fn sift_post_group_tf(c: *mut CSiftPostingCursor, tf: *mut u8) {
    unsafe {
        let n = sift_grp_count(&(*c).cur.g) as u32;
        let output = opt_slice_mut(tf.cast(), (n as usize).next_multiple_of(TF_BLOCK));
        decode_frequencies(&mut *c, n, 0, n, output, false);
    }
}
pub(crate) unsafe fn sift_post_block_tf(c: &mut CSiftPostingCursor, rank: u32, cnt: u32, tf: &mut [MaybeUninit<u8>]) {
    if cnt == 0 {
        return;
    }
    unsafe {
        let n = sift_grp_count(&c.cur.g) as u32;
        if u64::from(rank) + u64::from(cnt) > u64::from(n) {
            sift_codec_corrupt(c"tf stream: a block lies past its group".as_ptr());
        }
        decode_frequencies(c, n, rank, cnt, &mut tf[..(cnt as usize).next_multiple_of(TF_BLOCK)], true);
    }
}
pub unsafe extern "C" fn sift_post_check(c: *mut CSiftPostingCursor) {
    unsafe {
        let c = &*c;
        if !c.resident.check(&c.info) {
            raise_corrupt_blob(&c.info);
        }
    }
}
