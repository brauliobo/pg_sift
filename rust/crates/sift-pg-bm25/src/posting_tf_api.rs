use crate::bitmap_api::{
    cur_next as sift_next, sift_cur_blob, sift_cur_gid_span, sift_cur_gids, sift_cur_tids,
    sift_cur_window,
};
use crate::bmw128::sift_post_bmw128_ub_scan;
use crate::chunk::sift_grp_count;
use crate::host::{
    host_alloc_arr_checked, pg_alloc, pg_mcxt_current, pg_pfree, pg_repalloc, sift_codec_corrupt,
};
use crate::kernels::sift_kern;
use crate::pos_driver::RsPosCache;
use crate::post_stream::{
    sift_rs_ps_bmw128_ub, sift_rs_ps_group_all_tf1, sift_rs_ps_is_list, sift_rs_ps_list_seek,
    sift_rs_ps_plen, sift_rs_ps_rewind_list, sift_rs_ps_tf_range,
};
use crate::posting::{
    sift_rs_list_restart_seek, sift_rs_post_check_mem, sift_rs_post_expand_bounds,
    sift_rs_post_fill_uniform_bounds, sift_rs_tf_check_bounds, sift_rs_tf_grouped_block_seek,
    sift_rs_tf_list_seek,
};
use crate::posting_api::{
    BOUNDS_CACHE_MIN_NG, CSiftPostingCursor, PostCursorHost, SIFT_GS_ALL_TF1, SIFT_SEGCACHE_BOUNDS,
    SIFT_SPAN_MIN_DF, SIFT_TERM_ALL_TF1, SIFT_TERM_INLINE, cur_seek_ext_try, cursor_from_cur,
    pg_post_phase, pg_post_stat, pg_segcache_get_sr, post_group_peek, post_group_read, post_locate,
    raise_corrupt_blob, segcache_ready,
};
use crate::query_api::check_r3;
use crate::walk_post::{sift_rs_post_bmw128_ub_params, sift_rs_post_bounds_span_plan};
use crate::{SIFT_GROUP_SHIFT, SIFT_LIST, SiftCur};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::tf::{CGroupBounds, CTfPos};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::bm25::simd::SiftGrp;
pub unsafe fn sift_post_bmw128_ub(
    c: *mut CSiftPostingCursor,
    rank_lo: u32,
    rank_hi: u32,
    k1: f32,
    b: f32,
    avgdl: f32,
    w_scale: f32,
) -> f32 {
    unsafe {
        if !(*c).stream.is_null() {
            let mut out: f32 = -1.0;
            let mut host = PostCursorHost::new(c);
            crate::query_api::checked_result(|| {
                out = sift_rs_ps_bmw128_ub(
                    &*(*c).stream,
                    &mut host,
                    rank_lo,
                    rank_hi,
                    k1,
                    b,
                    avgdl,
                    w_scale,
                )?;
                Ok(())
            });
            return out;
        }
        let (mut blo, mut cnt) = (0u32, 0u32);
        let mut k1_1mb: f32 = 0.0;
        let mut k1_b_inv: f32 = 0.0;
        if !sift_rs_post_bmw128_ub_params(
            rank_lo,
            rank_hi,
            (*c).info.df,
            (*c).nbmw,
            k1,
            b,
            avgdl,
            &mut blo,
            &mut cnt,
            &mut k1_1mb,
            &mut k1_b_inv,
        ) {
            return -1.0;
        }
        let best =
            sift_post_bmw128_ub_scan((*c).bmw.add(blo as usize), cnt, k1_1mb, k1_b_inv, w_scale);
        if best > 0.0 { best * (1.0 + 1e-5) } else { 0.0 }
    }
}
unsafe extern "C" fn list_restart_seek(cur: *mut SiftCur, target: u32) -> *const SiftGrp {
    unsafe {
        let c = cursor_from_cur(cur);
        if (*cur).state == 2 {
            return ptr::null();
        }
        if (*cur).state == 1 && (*cur).g.gid >= target {
            return &raw const (*cur).g;
        }
        if (*c).nlist_restart > 0 {
            let (mut off, mut prev, mut rr) = (0u64, 0u64, 0u32);
            let tkey = (u64::from(target) << SIFT_GROUP_SHIFT) << (*cur).u.ls.ob;
            let rc = sift_rs_list_restart_seek(
                opt_slice((*c).list_restarts, ((*c).nlist_restart as usize) * 24),
                (*c).nlist_restart,
                tkey,
                (*cur).u.ls.i,
                (*c).info.codec_len,
                &mut off,
                &mut prev,
                &mut rr,
            );
            if rc < 0 {
                raise_corrupt_blob(&raw const (*c).info);
            }
            if rc > 0 {
                (*cur).u.ls.p = (*c).blob.add(off as usize);
                (*cur).u.ls.prev = prev;
                (*cur).u.ls.i = rr;
                (*cur).u.ls.bi = rr;
                (*cur).u.ls.cstart = rr;
                (*cur).u.ls.bn = 0;
                (*cur).u.ls.ck = 0;
                (*cur).u.ls.cb.cnt = 0;
            }
        }
        if let Some(f) = (*c).ls_seek {
            f(cur, target)
        } else {
            ptr::null()
        }
    }
}
unsafe extern "C" fn list_stream_seek(cur: *mut SiftCur, target: u32) -> *const SiftGrp {
    let mut g = ptr::null();
    // SAFETY: `cur` is embedded inside a valid `CSiftPostingCursor`.
    unsafe {
        let c = cursor_from_cur(cur);
        let mut host = PostCursorHost::new(c);
        crate::query_api::checked_result(|| {
            g = sift_rs_ps_list_seek(&mut *(*c).stream, cur, &mut host, target, |cur, tgt| {
                let saved = (*cur).seek;
                (*cur).seek = (*c).ls_seek;
                let mut out = ptr::null();
                let mut eb = SiftErrBuf::default();
                let st = cur_seek_ext_try(cur, tgt, &mut out, &mut eb);
                (*cur).seek = saved;
                if st != SiftStatus::Ok {
                    return Err(sift_host::SiftError::from_err_buf(st, &eb));
                }
                Ok(out)
            })?;
            Ok(())
        });
    }
    g
}
static EMPTY_LIST: [u8; 3] = [SIFT_LIST as u8, 0, 0];
pub unsafe extern "C" fn sift_post_rewind(c: *mut CSiftPostingCursor) {
    unsafe {
        if !(*c).stream.is_null() && sift_rs_ps_is_list(&*(*c).stream) {
            let (ob, w) = sift_rs_ps_rewind_list(&mut *(*c).stream);
            sift_cur_blob(
                &raw mut (*c).cur,
                EMPTY_LIST.as_ptr(),
                EMPTY_LIST.len(),
                (*c).curbuf,
            );
            (*c).ls_seek = (*c).cur.seek;
            (*c).cur.seek = Some(list_stream_seek);
            (*c).cur.u.ls.ob = u32::from(ob);
            (*c).cur.u.ls.w = w;
            (*c).cur.u.ls.lim = 1u64 << (32 + u32::from(ob));
        } else if !(*c).stream.is_null() {
            sift_cur_window(
                &raw mut (*c).cur,
                (*c).ng,
                (*c).info.df,
                sift_rs_ps_plen(&*(*c).stream),
                (*c).curbuf,
                Some(post_locate),
                Some(post_group_read),
            );
            (*c).cur.group_peek = Some(post_group_peek);
        } else if !(*c).blob.is_null() {
            sift_cur_blob(
                &raw mut (*c).cur,
                (*c).blob,
                (*c).info.codec_len as usize,
                (*c).curbuf,
            );
            if (*c).nlist_restart > 0 {
                (*c).ls_seek = (*c).cur.seek;
                (*c).cur.seek = Some(list_restart_seek);
            }
        } else {
            sift_cur_tids(
                &raw mut (*c).cur,
                (*c).info.inline_keys.as_ptr(),
                (*c).info.df,
                (*c).curbuf,
            );
        }
        (*c).next = CTfPos {
            rank: 0,
            nib: 0,
            esc: 0,
        };
    }
}
unsafe fn fill_uniform_bounds_free(c: &mut CSiftPostingCursor, gids: *mut u32, lo: u32, cnt: u32) {
    unsafe {
        c.nbounds = cnt as i32;
        let mut braw = ptr::null_mut();
        let bytes = (cnt.max(1) as usize) * core::mem::size_of::<CGroupBounds>();
        let mut eb = SiftErrBuf::default();
        let st = pg_alloc(c.mcxt, bytes, false, true, &mut braw, &mut eb);
        if st != SiftStatus::Ok {
            if !gids.is_null() {
                pg_pfree(gids);
            }
            check_r3(st, &eb);
        }
        c.bounds = braw.cast::<CGroupBounds>();
        sift_rs_post_fill_uniform_bounds(
            opt_slice_mut(c.bounds, cnt as usize),
            gids,
            lo,
            cnt,
            c.info.max_bound,
        );
        if !gids.is_null() {
            pg_pfree(gids);
        }
    }
}
pub unsafe extern "C" fn sift_post_bounds(
    c: *mut CSiftPostingCursor,
    n: *mut c_int,
) -> *const CGroupBounds {
    unsafe {
        pg_post_phase(6);
        if !(*c).stream.is_null() && !sift_rs_ps_is_list(&*(*c).stream) {
            *n = (*c).ng as i32;
            return ptr::null();
        }
        let mut eb = SiftErrBuf::default();
        if (*c).bounds.is_null() && !(*c).stream.is_null() {
            let (mut cap, mut ng) = (0u32, 0u32);
            let mut gids: *mut u32 = ptr::null_mut();
            sift_post_rewind(c);
            loop {
                let g = sift_next(&raw mut (*c).cur);
                if g.is_null() {
                    break;
                }
                if ng == cap {
                    cap = 64u32.max(cap.saturating_mul(2));
                    let bytes = (cap as usize) * core::mem::size_of::<u32>();
                    let mut nb = ptr::null_mut();
                    let st = if gids.is_null() {
                        pg_alloc(pg_mcxt_current(), bytes, false, true, &mut nb, &mut eb)
                    } else {
                        pg_repalloc(gids.cast(), bytes, true, &mut nb, &mut eb)
                    };
                    if st != SiftStatus::Ok {
                        pg_pfree(gids);
                        check_r3(st, &eb);
                    }
                    gids = nb.cast::<u32>();
                }
                *gids.add(ng as usize) = (*g).gid;
                ng += 1;
            }
            fill_uniform_bounds_free(&mut *(c), gids, 0, ng);
            sift_post_rewind(c);
            *n = (*c).nbounds;
            return (*c).bounds;
        }
        if (*c).bounds.is_null() && !(*c).gs.is_null() {
            let (mut handle, mut obj) = (ptr::null_mut(), ptr::null_mut());
            let bytes = ((*c).ng.max(1) as usize) * core::mem::size_of::<CGroupBounds>();
            let kept = !(*c).sr.is_null() && !(*c).uncached && (*c).ng >= BOUNDS_CACHE_MIN_NG;
            if kept {
                let mut hit = false;
                let st = pg_segcache_get_sr(
                    (*c).sr,
                    SIFT_SEGCACHE_BOUNDS,
                    (*c).info.post_off,
                    bytes,
                    (*c).mcxt,
                    &mut obj,
                    &mut handle,
                    &mut hit,
                    &mut eb,
                );
                check_r3(st, &eb);
                if hit {
                    (*c).bounds = obj.cast::<CGroupBounds>();
                    (*c).nbounds = (*c).ng as i32;
                    *n = (*c).nbounds;
                    return (*c).bounds;
                }
                (*c).bounds = obj.cast::<CGroupBounds>();
            } else {
                let mut braw = ptr::null_mut();
                let st = pg_alloc((*c).mcxt, bytes, false, true, &mut braw, &mut eb);
                check_r3(st, &eb);
                (*c).bounds = braw.cast::<CGroupBounds>();
            }
            pg_post_phase(3);
            let keys_ptr = (*c).blob.add(12).cast::<u32>();
            sift_rs_post_expand_bounds(
                (*c).bounds,
                opt_slice(keys_ptr, (*c).ng as usize),
                (*c).gs,
                (*c).blkrows,
                (*c).ng,
            );
            if !handle.is_null() {
                segcache_ready(handle);
            }
            (*c).nbounds = (*c).ng as i32;
        } else if (*c).bounds.is_null() {
            let (mut lo, mut hi, mut cnt) = (0u32, 0u32, 0usize);
            sift_post_rewind(c);
            if !(*c).blob.is_null() && (*c).info.df > SIFT_SPAN_MIN_DF {
                sift_cur_gid_span(&raw mut (*c).cur, &mut lo, &mut hi);
            }
            let mode =
                sift_rs_post_bounds_span_plan(!(*c).blob.is_null(), (*c).info.df, lo, hi, &mut cnt);
            if mode < 0 {
                raise_corrupt_blob(&raw const (*c).info);
            }
            if mode > 0 {
                fill_uniform_bounds_free(&mut *(c), ptr::null_mut(), lo, cnt as u32);
            } else {
                let gid = host_alloc_arr_checked::<u32>(pg_mcxt_current(), cnt, false, true);
                let got = sift_cur_gids(&raw mut (*c).cur, gid);
                fill_uniform_bounds_free(&mut *(c), gid, 0, got);
            }
            sift_post_rewind(c);
        }
        *n = (*c).nbounds;
        (*c).bounds
    }
}
pub unsafe fn sift_post_group_all_tf1(c: *mut CSiftPostingCursor) -> bool {
    unsafe {
        if ((*c).info.flags & SIFT_TERM_INLINE) != 0 {
            return false;
        }
        if ((*c).info.flags & SIFT_TERM_ALL_TF1) != 0 {
            return true;
        }
        if !(*c).stream.is_null() && !sift_rs_ps_is_list(&*(*c).stream) {
            let mut out = false;
            let mut host = PostCursorHost::new(c);
            crate::query_api::checked_result(|| {
                out = sift_rs_ps_group_all_tf1(&mut *(*c).stream, &mut host, (*c).cur.u.gr.i)?;
                Ok(())
            });
            return out;
        }
        !(*c).gs.is_null()
            && ((*(*c).gs.add((*c).cur.u.gr.i as usize)).flags & SIFT_GS_ALL_TF1) != 0
    }
}
/* ---- TF decoding & verification (`bm25/posting/tf.h`) ---- */
unsafe fn list_tf_seek(c: *const CSiftPostingCursor, r: u32) -> CTfPos {
    unsafe {
        let mut pos = (*c).next;
        if !sift_rs_tf_list_seek(
            &mut pos,
            r,
            opt_slice((*c).list_restarts, ((*c).nlist_restart as usize) * 24),
            (*c).nlist_restart,
            (*c).l1,
            (*c).nib,
            (*c).info.nnib,
        ) {
            sift_codec_corrupt(
                c"tf stream: the L1 bits count more nibbles than the stream holds".as_ptr(),
            );
        }
        pos
    }
}
unsafe fn tf_check_bounds(c: *const CSiftPostingCursor, pos: CTfPos, n: u32) {
    unsafe {
        let elen = (*c).blob.add((*c).bloblen).offset_from((*c).esc) as u64;
        let rc = sift_rs_tf_check_bounds((*c).l1, (*c).nib, (*c).info.nnib, elen, pos, n);
        if rc == 1 {
            sift_codec_corrupt(c"tf stream: a group starts past the nibbles".as_ptr());
        }
        if rc == 2 {
            sift_codec_corrupt(
                c"tf stream: the nibbles of a group are not inside the stream".as_ptr(),
            );
        }
        if rc == 3 {
            sift_codec_corrupt(
                c"tf stream: the escape bytes of a group are not inside the stream".as_ptr(),
            );
        }
    }
}
unsafe fn post_tf_fast(
    c: *mut CSiftPostingCursor,
    g: &SiftGrp,
    n: u32,
    off: u32,
    cnt: u32,
    tf: *mut u8,
    is_block: bool,
) -> bool {
    unsafe {
        if ((*c).info.flags & SIFT_TERM_INLINE) != 0 {
            sift_pg_base::guard::copy_opt(
                (*c).info.inline_tf.as_ptr().add((g.base + off) as usize),
                tf,
                cnt as usize,
            );
            return true;
        }
        if sift_post_group_all_tf1(c) {
            sift_pg_base::guard::opt_slice_mut(tf, cnt as usize).fill(1);
            return true;
        }
        if u64::from(g.base) + u64::from(n) > u64::from((*c).info.df) {
            sift_codec_corrupt(c"tf stream: a group lies past the last posting".as_ptr());
        }
        if !(*c).stream.is_null() {
            let mut host = PostCursorHost::with_tf(c, tf);
            crate::query_api::checked_result(|| {
                sift_rs_ps_tf_range(
                    &mut *(*c).stream,
                    &mut host,
                    (*c).cur.u.gr.i,
                    g.base,
                    n,
                    off,
                    cnt,
                    is_block,
                )
            });
            return true;
        }
        false
    }
}
unsafe fn decode_tf_and_note(
    c: *const CSiftPostingCursor,
    pos: &mut CTfPos,
    cnt: u32,
    stat_kind: c_int,
    tf: *mut u8,
) {
    unsafe {
        tf_check_bounds(c, *pos, cnt);
        pg_post_stat(stat_kind, 1);
        pg_post_stat(12, u64::from(cnt));
        let k = &*sift_kern.load(Ordering::Relaxed);
        (k.tf_decode)(
            tf,
            (*c).l1,
            (*c).nib,
            (*c).esc,
            core::ptr::from_mut(pos).cast(),
            cnt,
        );
    }
}
pub unsafe extern "C" fn sift_post_group_tf(c: *mut CSiftPostingCursor, tf: *mut u8) {
    unsafe {
        let g = &raw const (*c).cur.g;
        let n = if (*g).n != 0 {
            (*g).n
        } else {
            sift_grp_count(g) as u32
        };
        if post_tf_fast(c, &*(g), n, 0, n, tf, false) {
            return;
        }
        let mut pos = if !(*c).gs.is_null() {
            let gs = &*(*c).gs.add((*c).cur.u.gr.i as usize);
            CTfPos {
                rank: (*g).base,
                nib: gs.nib_base,
                esc: gs.esc_base,
            }
        } else {
            list_tf_seek(c, (*g).base)
        };
        decode_tf_and_note(c, &mut pos, n, 11, tf);
        (*c).next = pos;
    }
}
pub(crate) unsafe fn sift_post_block_tf(
    c: *mut CSiftPostingCursor,
    blk_rank: u32,
    blk_cnt: u32,
    tf: *mut u8,
) {
    if blk_cnt == 0 {
        return;
    }
    unsafe {
        let g = &raw const (*c).cur.g;
        let n = if (*g).n != 0 {
            (*g).n
        } else {
            sift_grp_count(g) as u32
        };
        if u64::from(blk_rank) + u64::from(blk_cnt) > u64::from(n) {
            sift_codec_corrupt(c"tf stream: a block lies past its group".as_ptr());
        }
        if post_tf_fast(c, &*(g), n, blk_rank, blk_cnt, tf, true) {
            return;
        }
        let mut pos = if !(*c).gs.is_null() {
            let mut p = CTfPos {
                rank: 0,
                nib: 0,
                esc: 0,
            };
            if !sift_rs_tf_grouped_block_seek(
                (*g).base,
                n,
                blk_rank,
                (*c).gs.add((*c).cur.u.gr.i as usize),
                (*c).cur.u.gr.i,
                opt_slice((*c).tf_ckpts, (*c).ntf_ckpts as usize),
                (*c).l1,
                (*c).nib,
                (*c).info.nnib,
                &mut p,
            ) {
                sift_codec_corrupt(
                    c"tf stream: the nibbles before a block are not inside the stream".as_ptr(),
                );
            }
            p
        } else {
            list_tf_seek(c, (*g).base + blk_rank)
        };
        decode_tf_and_note(c, &mut pos, blk_cnt, 10, tf);
        if (*c).gs.is_null() {
            (*c).next = pos;
        }
    }
}
pub unsafe extern "C" fn sift_post_check(c: *mut CSiftPostingCursor) {
    unsafe {
        if !sift_rs_post_check_mem(
            &raw const (*c).info,
            (*c).blob,
            (*c).bloblen,
            (*c).ng,
            (*c).gs,
            (*c).blkrows,
            opt_slice((*c).tf_ckpts, (*c).ntf_ckpts as usize),
            opt_slice((*c).windir, (*c).nwin as usize),
            opt_slice((*c).list_restarts, ((*c).nlist_restart as usize) * 24),
            (*c).nlist_restart,
            (*c).l1,
            (*c).nib,
            (*c).esc,
        ) {
            raise_corrupt_blob(&raw const (*c).info);
        }
    }
}
#[inline]
pub(crate) fn pos_cursor_poslen(c: &CSiftPostingCursor) -> u64 {
    c.poslen
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pos_cursor_view(
    c: *mut CSiftPostingCursor,
    post_off: &mut u64,
    poslen: &mut u64,
    df: &mut u32,
    nck: &mut u32,
    flags: &mut u8,
    inline_pos: &mut *const u8,
    sr: &mut *mut c_void,
    posoff: &mut u64,
    cache_slot: *mut *mut *mut RsPosCache,
    mcxt: &mut *mut sift_abi::HostMemCtx,
) {
    unsafe {
        *post_off = (*c).info.post_off;
        *poslen = (*c).poslen;
        *df = (*c).info.df;
        *nck = (*c).nck;
        *flags = (*c).info.flags;
        *inline_pos = (*c).info.inline_pos;
        *sr = (*c).sr.cast();
        *posoff = (*c).posoff;
        *cache_slot = &raw mut (*c).pos_cache;
        *mcxt = (*c).mcxt;
    }
}
