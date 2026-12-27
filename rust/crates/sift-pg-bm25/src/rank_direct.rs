//! Direct Rust-to-Rust BM25 calls replacing the former `rank_host.c` C bounces.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::SiftCur;
use crate::bitmap_api::{sift_cur_peek_gid, sift_cur_peek_pages, sift_seek_eq};
use crate::caches_api::{
    deadkeys_live_block_status, deadkeys_tighten_bound_status, sift_deadkeys_apply_bounds,
    sift_deadkeys_clear, sift_deadkeys_has_bounds,
};
use crate::eval_abi::CSiftPlan;
use crate::host::{pg_alloc, pg_mcxt_current, pg_pfree, set_err};
use crate::livebounds_api::{sift_seg_apply_live_bounds, sift_seg_has_live_bounds};
use crate::par_api::{
    CSiftPar, par_merge_stream_status, par_stream_finish_status, sift_par_finish, sift_par_publish,
    sift_par_units_grow,
};
use crate::phrase_api::doc_pass;
use crate::posting_api::{
    CSiftPostingCursor, sift_post_clone, sift_post_cursor, sift_post_window_bound,
    sift_post_window_seek,
};
use crate::posting_tf_api::{sift_post_block_tf, sift_post_bounds, sift_post_group_tf};
use crate::rank_abi::{BlockMask, CSiftGroupBounds, CSiftParHit, CUnit};
use crate::seg_abi::{CSiftDocChunk, CSiftSegment};
use sift_pg_core::bm25::simd::SiftGrp;

use crate::consts::SIFT_KERN_PAD;

use crate::dispatch::io::pg_block_tf_check_on;
use crate::dispatch::stats::pg_post_stats_pop;
use crate::dispatch::stats::pg_post_stats_push;

#[inline]
pub(crate) unsafe fn rank_post_bounds(
    pc: *mut c_void,
    n: *mut c_int,
    out: *mut *const CSiftGroupBounds,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call; `CGroupBounds` and `CSiftGroupBounds` have identical layout.
    unsafe { *out = sift_post_bounds(pc.cast(), n).cast() };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_post_window_bound(
    pc: *mut c_void,
    i: u32,
    out: *mut *const CSiftGroupBounds,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = sift_post_window_bound(pc.cast(), i).cast() };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_post_window_seek(
    pc: *mut c_void,
    start: u32,
    gid: u32,
    out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = sift_post_window_seek(pc.cast(), start, gid) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_post_block_tf(
    pc: *mut c_void,
    rank: u32,
    cnt: u32,
    total_n: u32,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: decodes block TFs directly in Rust; optionally cross-checks under `SIFT_TESTING`.
    unsafe {
        sift_post_block_tf(pc.cast(), rank, cnt, dst);
        if pg_block_tf_check_on() {
            let mut raw = ptr::null_mut();
            crate::try_status!(pg_alloc(
                pg_mcxt_current(),
                (total_n as usize) + SIFT_KERN_PAD,
                false,
                false,
                &mut raw,
                err,
            ));
            let all = raw.cast::<u8>();
            pg_post_stats_push();
            sift_post_group_tf(pc.cast(), all);
            pg_post_stats_pop();
            let eq = core::slice::from_raw_parts(all.add(rank as usize), cnt as usize)
                == core::slice::from_raw_parts(dst, cnt as usize);
            pg_pfree(raw);
            if !eq {
                let msg = format!("block tf differs from the group tf at rank {rank} of {cnt}");
                return set_err(err, SiftStatus::ErrInvariant, &msg);
            }
        }
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_post_clone(
    pc: *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
    out: *mut *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = sift_post_clone(pc.cast(), mcxt).cast() };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_cur_set_or_kids(orc: *mut c_void, kids: *const *mut c_void, k: c_int) {
    // SAFETY: updates OR cursor kids array.
    unsafe {
        let c = orc.cast::<SiftCur>();
        ptr::copy_nonoverlapping(kids.cast::<*mut SiftCur>(), (*c).u.op.kid, k as usize);
        (*c).u.op.k = k;
    }
}

#[inline]
pub(crate) unsafe fn rank_cur_is_at_gid(pc: *mut c_void, gid: u32) -> bool {
    // SAFETY: direct Rust cursor check.
    unsafe {
        let c = sift_post_cursor(pc.cast::<CSiftPostingCursor>());
        (*c).state == 1 && (*c).g.gid == gid
    }
}

unsafe fn cur_pages_match(c: *mut SiftCur, gid: u32, mask: *const u64) -> bool {
    // SAFETY: checks page-mask overlap before seeking cursor `c`.
    unsafe {
        if (*c).cur_kind != 1 {
            return true;
        }
        if sift_cur_peek_gid(c, gid) != gid {
            return false;
        }
        let m = core::slice::from_raw_parts(mask, 4);
        if (*c).state == 1 && (*c).g.gid == gid {
            let p = (*c).g.pages;
            return ((p[0] & m[0]) | (p[1] & m[1]) | (p[2] & m[2]) | (p[3] & m[3])) != 0;
        }
        let mut pbuf = [0u64; 4];
        sift_cur_peek_pages(c, pbuf.as_mut_ptr()) == 0
            || ((pbuf[0] & m[0]) | (pbuf[1] & m[1]) | (pbuf[2] & m[2]) | (pbuf[3] & m[3])) != 0
    }
}

#[inline]
pub(crate) unsafe fn rank_seek_eq_cand(
    c: *mut c_void,
    gid: u32,
    cmask: *const u64,
    out: *mut *const SiftGrp,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks candidate page mask before calling `sift_seek_eq`.
    unsafe {
        let cur = c.cast::<SiftCur>();
        let mut ok = true;
        if !cmask.is_null() {
            if (*cur).cur_kind == 1 && !cur_pages_match(cur, gid, cmask) {
                ok = false;
            } else if (*cur).cur_kind == 2 {
                for i in 0..((*cur).u.op.k as usize) {
                    if !cur_pages_match(*(*cur).u.op.kid.add(i), gid, cmask) {
                        ok = false;
                        break;
                    }
                }
            }
        }
        *out = if ok {
            sift_seek_eq(cur, gid)
        } else {
            ptr::null()
        };
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_has_live_bounds(seg: *mut CSiftSegment) -> bool {
    // SAFETY: direct Rust call.
    unsafe { sift_seg_has_live_bounds(seg) || sift_deadkeys_has_bounds(seg) }
}

#[inline]
pub(crate) unsafe fn rank_apply_live_bounds(
    seg: *mut CSiftSegment,
    post_off: u64,
    gid: u32,
    disk: *const u8,
    out: *mut u8,
) -> bool {
    // SAFETY: direct Rust call.
    unsafe {
        let persisted = sift_seg_apply_live_bounds(seg, post_off, gid, disk, out);
        if sift_deadkeys_apply_bounds(seg, post_off, gid, if persisted { out } else { disk }, out) {
            return true;
        }
        persisted
    }
}

#[inline]
pub(crate) unsafe fn rank_deadkeys_clear(
    seg: *mut CSiftSegment,
    sb: u32,
    b: c_int,
    res: *mut BlockMask,
) -> bool {
    // SAFETY: direct Rust call.
    unsafe { sift_deadkeys_clear(seg, sb, b, (*res).as_mut_ptr()) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rank_deadkeys_tighten(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    b: c_int,
    post_off: u64,
    k1: f32,
    bf: f32,
    field: c_int,
    cur_bound: u8,
    tm: *const BlockMask,
    tmc: *mut BlockMask,
    tf: *const u8,
    zero: *const u16,
    need_tf: *mut bool,
    out_bound: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut live_pages: u32 = 0;
    let mut changed = false;
    // SAFETY: computes live block mask and tightens bound directly in Rust.
    unsafe {
        sift_pg_base::guard::write_opt(need_tf, false);
        let st1 = deadkeys_live_block_status(
            seg,
            dc,
            b,
            (*tm).as_ptr(),
            (*tmc).as_mut_ptr(),
            &mut live_pages,
            &mut changed,
            err,
        );
        if st1 != SiftStatus::Ok || !changed {
            return st1;
        }
        if !need_tf.is_null() {
            if live_pages != 0 {
                *need_tf = true;
                return SiftStatus::Ok;
            }
            return deadkeys_tighten_bound_status(
                seg,
                dc,
                b,
                post_off,
                k1,
                bf,
                field as u8,
                cur_bound,
                (*tm).as_ptr(),
                (*tmc).as_mut_ptr(),
                0,
                ptr::null(),
                zero,
                out_bound,
                err,
            );
        }
        deadkeys_tighten_bound_status(
            seg,
            dc,
            b,
            post_off,
            k1,
            bf,
            field as u8,
            cur_bound,
            (*tm).as_ptr(),
            (*tmc).as_mut_ptr(),
            live_pages,
            if live_pages != 0 { tf } else { ptr::null() },
            zero,
            out_bound,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn rank_doc_pass_score(
    plan: *mut CSiftPlan,
    doc: *mut c_void,
    score: *mut f32,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out = doc_pass(plan, doc, score) };
    SiftStatus::Ok
}

/* ---- Direct Rust parallel coordination calls ---- */

#[inline]
pub(crate) unsafe fn rank_par_nplanned(par: *const c_void) -> c_int {
    // SAFETY: direct host read of `par->sh->nplanned`.
    unsafe { crate::dispatch::par::par_nplanned((*par.cast::<CSiftPar>()).sh) }
}

#[inline]
pub(crate) unsafe fn rank_par_units_grow(
    par: *mut c_void,
    cur_n: i64,
    new_cap: i64,
    out: *mut *mut CUnit,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe {
        *out = sift_par_units_grow(par.cast(), cur_n, new_cap, core::mem::size_of::<CUnit>()).cast()
    };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_par_publish(
    par: *mut c_void,
    hits: *const CSiftParHit,
    nhits: i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { sift_par_publish(par.cast(), hits, nhits) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_par_finish(
    par: *mut c_void,
    out_emitter: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { *out_emitter = sift_par_finish(par.cast()) };
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn rank_par_stream_finish(
    par: *mut c_void,
    next_cb: unsafe extern "C" fn(*mut c_void, *mut CSiftParHit, c_int) -> c_int,
    arg: *mut c_void,
    out_emitter: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { par_stream_finish_status(par.cast(), Some(next_cb), arg, out_emitter, err) }
}

#[inline]
pub(crate) unsafe fn rank_par_merge_stream(
    par: *mut c_void,
    next_cb: Option<unsafe extern "C" fn(*mut c_void, *mut CSiftParHit, c_int) -> c_int>,
    next_arg: *mut c_void,
    emit_cb: unsafe extern "C" fn(*mut c_void, *const CSiftParHit) -> bool,
    emit_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call.
    unsafe { par_merge_stream_status(par.cast(), next_cb, next_arg, Some(emit_cb), emit_arg, err) }
}
