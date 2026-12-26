//! Direct Rust replacements for ping-pong and duplicate C hooks formerly in
//! `src/host_pg/f2_storage_pg_hooks.c` (re-exported from `f2d_storage_ffi::abi`
//! so every existing caller compiles unchanged without touching other shards).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{
    CDv, CDvGran, CGranuleDesc, CPartBuf, CPartDesc, CRowVer, CSecDirEntry,
};

#[inline]
pub(crate) unsafe fn sift_r3_host_read_next_fxid() -> u64 {
    unsafe { crate::pg::externs::sift_r3_host_read_next_fxid() }
}

#[inline]
pub unsafe fn sift_f2d_hash_bytes_ext(data: *const u8, len: c_int, seed: u64) -> u64 {
    unsafe { crate::c_host::sift_host_hash_bytes_ext(data, len.max(0) as usize, seed) }
}

#[inline]
pub unsafe fn sift_f2d_read_next_fxid() -> u64 {
    unsafe { sift_r3_host_read_next_fxid() }
}

#[inline]
pub unsafe fn sift_f2d_part_read_sec_try(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len_out: *mut u64,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_read_section(
            rel, part, tag, len_out, out_ptr, err,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_part_read_sec_bytes_try(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_read_section_bytes(
            rel,
            part,
            sec.cast(),
            off,
            len,
            dst,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub unsafe fn sift_f2d_part_read_sec_kept_try(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    cx: *mut HostMemCtx,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_read_section_kept(
            rel,
            part,
            sec.cast(),
            off,
            len,
            cx.cast(),
            out_ptr,
            err,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_part_read_bytes_try(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_read_bytes(rel, part, off, len, dst, err)
    }
}

#[inline]
pub unsafe fn sift_f2d_part_open_desc_try(
    rel: *mut c_void,
    desc: *const CPartDesc,
    part_id: u32,
    out_part: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::base::sift_r3_part_open_desc(rel, desc, part_id, out_part, err)
    }
}

#[inline]
pub unsafe fn sift_f2d_part_section(part: *const c_void, tag: u16) -> *const CSecDirEntry {
    unsafe { crate::f2::storage::part::base::read::sift_part_section(part, tag).cast() }
}

#[inline]
pub unsafe fn sift_f2d_page_init_packed(page: *mut u8) {
    // `SIFT_PT_PACKED_PART == 43` (`src/core/page.h`).
    unsafe {
        crate::f2::storage::part::base::format_abi::sift_r3_pf_page_init_part(
            page.cast(),
            43,
            0,
            0,
        );
    }
}

#[inline]
pub unsafe fn sift_f2d_page_seal_used(page: *mut u8, used: u32) {
    unsafe {
        crate::f2::storage::part::base::format_abi::sift_r3_pf_page_set_used(page.cast(), used);
        crate::f2::storage::part::base::format_abi::sift_r3_pf_page_seal(page.cast());
    }
}

#[inline]
pub unsafe fn sift_f2d_colz_available(alg: c_int) -> bool {
    crate::col::compress::sift_colz_available(alg)
}

#[inline]
pub unsafe fn sift_f2d_colz_bound(alg: c_int, raw_len: usize) -> usize {
    crate::col::compress::sift_colz_bound(alg, raw_len)
}

#[inline]
pub unsafe fn sift_f2d_colz_compress(
    alg: c_int,
    level: c_int,
    src: *const u8,
    slen: usize,
    dst: *mut u8,
    cap: usize,
) -> usize {
    unsafe {
        crate::col::compress::sift_colz_compress(alg, level, src.cast(), slen, dst.cast(), cap)
    }
}

#[inline]
pub unsafe fn sift_f2d_colz_decompress(
    alg: c_int,
    src: *const u8,
    slen: usize,
    dst: *mut u8,
    raw_len: usize,
) -> bool {
    unsafe {
        crate::col::compress::sift_colz_decompress(alg, src.cast(), slen, dst.cast(), raw_len)
    }
}

#[inline]
pub unsafe fn sift_f2d_colz_decompress_prefix(
    alg: c_int,
    src: *const u8,
    slen: usize,
    dst: *mut u8,
    want_len: usize,
) -> bool {
    unsafe {
        crate::col::compress::sift_colz_decompress_prefix(
            alg,
            src.cast(),
            slen,
            dst.cast(),
            want_len,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_limit_skip_off_max() -> u64 {
    unsafe {
        crate::c_host::sift_host_limit_get(c"skip_off_max".as_ptr(), i64::from(u32::MAX)) as u64
    }
}

#[inline]
pub unsafe fn sift_f2d_part_buf_append_try(
    buf: *mut CPartBuf,
    src: *const u8,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 {
        return SiftStatus::Ok;
    }
    let st = unsafe {
        crate::f2::storage::build::stream_aux::sift_r3_saux_part_buf_reserve(buf, len, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        ptr::copy_nonoverlapping(src, (*buf).data.add((*buf).len as usize), len as usize);
        (*buf).len += len;
    }
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_f2d_undecided(def: *const c_void, pred: *const c_void) -> bool {
    unsafe { crate::f2::agg::source::pred::eval::sift_f2_undecided(def.cast(), pred.cast()) }
}

#[inline]
pub unsafe fn sift_f2d_collation_undecided(pred: *const c_void) -> bool {
    unsafe { crate::f2::agg::source::pred::eval::sift_f2_collation_undecided(pred.cast()) }
}

#[inline]
pub unsafe fn sift_f2d_aux_skip_budget(aux: *const c_void) -> u64 {
    unsafe { crate::f2::storage::meta::aux_budget::sift_aux_skip_budget(aux.cast()) }
}

#[inline]
pub unsafe fn sift_f2d_aux_skip_caps(
    budget: u64,
    off_max: u64,
    auto_cap: *mut u64,
    exp_cap: *mut u64,
) {
    unsafe {
        crate::f2::storage::build::stream_aux::sift_r3_saux_skip_caps(
            budget, off_max, auto_cap, exp_cap,
        );
    }
}

#[inline]
pub unsafe fn sift_f2d_aux_bloom_ok(aux: *const c_void, ndict: u64) -> bool {
    unsafe { crate::f2::storage::meta::aux_budget::sift_aux_bloom_ok(aux.cast(), ndict) }
}

#[inline]
pub unsafe fn sift_f2d_aux_trigram_ok(
    aux: *const c_void,
    is_str: bool,
    avg_len: u64,
    promoted: bool,
) -> bool {
    unsafe {
        crate::f2::storage::meta::aux_budget::sift_aux_trigram_ok(
            aux.cast(),
            is_str,
            avg_len,
            promoted,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_part_read_tids_try(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    g: u32,
    out_ptr: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids(
            rel,
            part,
            dir.cast(),
            g,
            out_ptr,
            err,
        )
    }
}

#[inline]
pub unsafe fn sift_f2d_part_granule_dir_try(
    rel: *mut c_void,
    part: *const c_void,
    out_ptr: *mut *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut gdir = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir(
            rel, part, &mut gdir, err,
        )
    };
    unsafe { *out_ptr = gdir.cast() };
    st
}

#[inline]
pub unsafe fn sift_f2d_part_read_vers_try(
    rel: *mut c_void,
    part: *const c_void,
    dir: *const CGranuleDesc,
    g: u32,
    out_ptr: *mut *mut CRowVer,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut vers = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::granule::part::read_exports::sift_r3_part_read_vers(
            rel,
            part,
            dir.cast(),
            g,
            &mut vers,
            err,
        )
    };
    unsafe { *out_ptr = vers.cast() };
    st
}

#[inline]
pub unsafe fn sift_f2d_pin_granule_tids_try(
    rel: *mut c_void,
    pin: *mut c_void,
    g: u32,
    tids: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_granule_tids(rel, pin, g, tids, err) }
}

#[inline]
pub unsafe fn sift_f2d_cache_room(bytes: u64) -> bool {
    unsafe { crate::f2::storage::l0::gbuf::sift_cache_room(bytes as usize) }
}

#[inline]
pub unsafe fn sift_f2d_point_dir_open_try(
    rel: *mut c_void,
    part: *const c_void,
    cx: *mut HostMemCtx,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pd = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::part::point_dir::sift_rs_point_dir_open(rel, part, cx, &mut pd, err)
    };
    unsafe { *out_ptr = pd.cast() };
    st
}

#[inline]
pub unsafe fn sift_f2d_xid_fxid_at(next_fxid: u64, xid: u32) -> u64 {
    unsafe { crate::f2::storage::l0::ops::href::sift_r3_l0h_xid_fxid_at(next_fxid, xid) }
}

#[inline]
pub unsafe fn sift_f2d_xid_cache_init(cache: *mut c_void, snap: *const c_void) {
    unsafe { crate::sys::crt::xid_cache::sift_xid_cache_init(cache.cast(), snap.cast_mut()) };
}

#[inline]
pub unsafe fn sift_f2d_xid_horizon_status(hc: *mut c_void, xid: u32) -> c_int {
    unsafe { crate::sys::crt::xid_cache::sift_xid_horizon_status(hc.cast(), xid) }
}

#[inline]
pub unsafe fn sift_f2d_pdel_idx_build(tids: *const u64, n: c_int) -> *mut c_void {
    unsafe { crate::f2::storage::l0::del_ops::pend::stamp::sift_pdel_idx_build(tids, n).cast() }
}

#[inline]
pub unsafe fn sift_f2d_dv_read_try(
    rel: *mut c_void,
    desc: *const CPartDesc,
    _part_id: u32,
    grows: *const u16,
    out_dv: *mut *mut CDv,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut slen = 0u32;
    let mut dv = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::l0::delvec::sift_r3_dv_read_stream(
            rel, desc, grows, &mut slen, &mut dv, err,
        )
    };
    unsafe { *out_dv = dv.cast() };
    st
}

#[inline]
pub unsafe fn sift_f2d_dv_granule(dv: *const CDv, g: u32) -> *const CDvGran {
    unsafe { crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule(dv.cast(), g).cast() }
}

/* ---- xform / marks / l0 / root / point_dir / prune / build_tier_anchor direct-Rust hooks ---- */

#[inline]
unsafe fn sift_r3_host_now_us() -> i64 {
    unsafe { crate::pg::externs::sift_r3_host_now_us() }
}

#[inline]
pub unsafe fn sift_f2d_key_tuple_cmp(
    spec: *const crate::f2::storage::part::marks::CKeySpec,
    a: *const crate::f2::storage::part::marks::CKeyVal,
    b: *const crate::f2::storage::part::marks::CKeyVal,
) -> c_int {
    unsafe {
        crate::f2::storage::meta::key_enc::sift_key_tuple_cmp(spec.cast(), a.cast(), b.cast())
    }
}
#[inline]
pub unsafe fn sift_f2d_key_marks_begin(
    spec: *const crate::f2::storage::part::marks::CKeySpec,
    exact: bool,
) -> *mut c_void {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_begin(spec.cast(), exact).cast() }
}
#[inline]
pub unsafe fn sift_f2d_key_marks_enable_subgran(b: *mut c_void, time_col: u16) {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_enable_subgran(b.cast(), time_col)
    };
}
#[inline]
pub unsafe fn sift_f2d_key_marks_cap_subgran(b: *mut c_void, max_sub_bytes: u64) {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_cap_subgran(b.cast(), max_sub_bytes)
    };
}
#[inline]
pub unsafe fn sift_f2d_key_marks_add_sub(
    b: *mut c_void,
    first: *const crate::f2::storage::part::marks::CKeyVal,
    last: *const crate::f2::storage::part::marks::CKeyVal,
    tmin: i64,
    tmax: i64,
) {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_add_sub(
            b.cast(),
            first.cast(),
            last.cast(),
            tmin,
            tmax,
        );
    }
}
#[inline]
pub unsafe fn sift_f2d_key_marks_add(
    b: *mut c_void,
    first: *const crate::f2::storage::part::marks::CKeyVal,
    last: *const crate::f2::storage::part::marks::CKeyVal,
) {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_add(b.cast(), first.cast(), last.cast())
    };
}
#[inline]
pub unsafe fn sift_f2d_key_marks_finish(b: *mut c_void, len: *mut u64) -> *mut c_void {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_finish(b.cast(), len).cast() }
}
#[inline]
pub unsafe fn sift_f2d_key_marks_sound(
    blob: *mut c_void,
    len: u64,
    spec: *const crate::f2::storage::part::marks::CKeySpec,
    ng: c_int,
) -> *mut c_void {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_sound(blob, len, spec.cast(), ng as u32)
    }
}
#[inline]
pub unsafe fn sift_f2d_key_plan_build(
    spec: *const crate::f2::storage::part::marks::CKeySpec,
    kp: *const c_void,
    nkp: c_int,
    in_vals: *const i64,
    n_in_vals: u32,
    plan: *mut c_void,
) {
    unsafe {
        if n_in_vals > 0 {
            crate::f2::storage::meta::key_plan::sift_key_plan_build_in(
                spec.cast(),
                kp.cast(),
                nkp,
                in_vals,
                n_in_vals,
                plan.cast(),
            );
        } else {
            crate::f2::storage::meta::key_plan::sift_key_plan_build(
                spec.cast(),
                kp.cast(),
                nkp,
                plan.cast(),
            );
        }
    }
}
#[inline]
pub unsafe fn sift_f2d_spec_int_keys(spec: *const c_void) -> c_int {
    unsafe { crate::f2::storage::l0::rowbuf::spec_int_keys(&*spec.cast()) }
}
#[inline]
pub unsafe fn sift_f2d_col_stats_ndv(b: *mut c_void, c: c_int) -> *mut c_void {
    unsafe { crate::f2::storage::meta::stats::sift_col_stats_ndv(b.cast(), c).cast() }
}
#[inline]
pub unsafe fn sift_f2d_ndv_add_bytes(ndv: *mut c_void, p: *const u8, len: u32) {
    unsafe { crate::f2::storage::meta::stats::sift_ndv_add_bytes(ndv.cast(), p.cast(), len) };
}
#[inline]
pub unsafe fn sift_f2d_ndv_add_i64(ndv: *mut c_void, v: i64) {
    unsafe { crate::f2::storage::meta::stats::sift_ndv_add_i64(ndv.cast(), v) };
}
#[inline]
pub unsafe fn sift_f2d_col_stats_set_ndv_exact(b: *mut c_void, c: c_int, n: u32) {
    unsafe { crate::f2::storage::meta::stats::sift_col_stats_set_ndv_exact(b.cast(), c, n) };
}
#[inline]
pub unsafe fn sift_f2d_col_stats_finish(b: *mut c_void, ng: u32, len: *mut u64) -> *mut c_void {
    unsafe { crate::f2::storage::meta::stats::sift_col_stats_finish(b.cast(), ng, len).cast() }
}
#[inline]
pub unsafe fn sift_f2d_col_stats_open(
    blob: *const c_void,
    len: u64,
    ncols: u16,
    ngranules: u32,
    cs: *mut c_void,
) -> *const c_char {
    unsafe {
        crate::f2::storage::meta::stats::sift_col_stats_open(blob, len, ncols, ngranules, cs.cast())
    }
}
#[inline]
pub unsafe fn sift_f2d_marks_join_merge(
    kind: c_int,
    blobs: *const *const c_void,
    lens: *const u64,
    mblobs: *const *const c_void,
    mlens: *const u64,
    n: c_int,
    len_out: *mut u64,
) -> *mut c_void {
    unsafe {
        match kind {
            0 => {
                crate::f2::storage::meta::key_marks::sift_key_marks_concat(blobs, lens, n, len_out)
                    .cast()
            }
            1 => crate::f2::storage::meta::stats::sift_col_stats_merge_with_mstats(
                blobs, lens, mblobs, mlens, n, len_out,
            )
            .cast(),
            _ => crate::f2::storage::meta::daymask::sift_daymask_concat(blobs, lens, n, len_out)
                .cast(),
        }
    }
}
#[inline]
pub unsafe fn sift_f2d_part_add_section(
    secs: *mut crate::f2::storage::abi::base::CCrcSecInput,
    nsec: *mut c_int,
    tag: u16,
    flags: u16,
    data: *const c_void,
    len: u64,
    inline: bool,
) {
    unsafe {
        crate::f2::storage::granule::part::sift_part_add_section(
            secs.cast(),
            nsec,
            tag,
            flags,
            data,
            len,
            inline,
        );
    }
}
#[inline]
pub unsafe fn sift_f2d_row_key(
    spec: *const c_void,
    cells: *const c_void,
    tid: u64,
    key_out: *mut u8,
) {
    unsafe {
        crate::f2::storage::l0::rowbuf::api::sift_row_key(spec.cast(), cells.cast(), tid, key_out);
    }
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub unsafe fn sift_f2d_rowbuf_add_try(
    rb: *mut c_void,
    tid: u64,
    xmin: u32,
    cmin: u32,
    key: *const u8,
    cells: *const c_void,
    elem: *const *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_add(
            rb.cast(),
            tid,
            xmin,
            cmin,
            0,
            key,
            cells.cast(),
            elem.cast(),
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_l0_gc_init(gc: *mut c_void) {
    unsafe { crate::sys::shm::shm_combiner::sift_comb_pool_init(gc.cast()) };
}
#[inline]
pub unsafe fn sift_f2d_part_shard_stripe(
    loc: *const crate::f2::storage::abi::base::CRelFileLocator,
    part_id: u64,
    shard: u32,
) -> u32 {
    unsafe { crate::sys::crt::part_lock::sift_part_shard_stripe(loc.cast(), part_id, shard) }
}
#[inline]
pub unsafe fn sift_f2d_l0_dir_read_try(
    io: *const c_void,
    blk: u32,
    dir_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::l0::ops::shard_dir::sift_r3_l0_dir_read(
            io.cast(),
            blk,
            dir_out.cast(),
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_dv_settle(in_: *const CDv, horizon: u64, settled_out: *mut u64) -> *mut CDv {
    unsafe {
        crate::f2::storage::l0::delvec::api::sift_dv_settle(in_.cast(), horizon, settled_out).cast()
    }
}
#[inline]
pub unsafe fn sift_f2d_granule_rows() -> u64 {
    unsafe { crate::f2::storage::l0::rowbuf::sift_r3_rb_granule_rows() as u64 }
}
#[inline]
pub unsafe fn sift_f2d_hash_bytes_u32(data: *const u8, len: c_int) -> u32 {
    unsafe { crate::c_host::sift_host_hash_bytes(data, len.max(0) as usize) }
}
#[inline]
pub unsafe fn sift_f2d_pend_del_read_live_try(
    rel: *mut c_void,
    part_id: u64,
    pd_head: u32,
    nrecs_out: *mut c_int,
    recs_out: *mut *mut crate::f2::storage::abi::base::CPendDelRec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut s = sift_abi::pg::INVALID_BLOCK_NUMBER;
    let mut r = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::l0::del_ops::pend::sift_r3_pend_del_read_chain(
            rel,
            part_id,
            pd_head,
            &mut s,
            nrecs_out,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut r,
            err,
        )
    };
    unsafe { *recs_out = r.cast() };
    st
}
#[inline]
pub unsafe fn sift_f2d_pdel_idx_chain(
    tids: *const u64,
    n: c_int,
    base: *const c_void,
) -> *mut c_void {
    unsafe {
        crate::f2::storage::l0::del_ops::pend::stamp::sift_pdel_idx_chain(tids, n, base.cast())
            .cast()
    }
}
#[inline]
pub unsafe fn sift_f2d_part_secdir_of(part: *const c_void) -> *const CSecDirEntry {
    unsafe { (*part.cast::<crate::f2::storage::abi::structs::CSiftPart>()).secdir }
}
#[inline]
pub unsafe fn sift_f2d_part_sec_len_try(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut len = 0u64;
    unsafe {
        crate::f2::storage::part::base::read::sift_r3_part_section_length(
            rel,
            part,
            sec.cast(),
            &mut len,
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_main_nblocks_try(
    rel: *mut c_void,
    out_n: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_n = crate::f2::storage::abi::base::sift_f2d_rel_nblocks(rel) };
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_f2d_strinfo_len(out: *const c_void) -> c_int {
    unsafe { crate::c_host::sift_host_stringinfo_len(out) }
}
#[inline]
pub unsafe fn sift_f2d_strinfo_data(out: *mut c_void) -> *mut u8 {
    // `StringInfoData::data` is the first field (`*mut c_char`).
    unsafe { *out.cast::<*mut u8>() }
}
#[inline]
pub unsafe fn sift_f2d_strinfo_append_try(
    out: *mut c_void,
    data: *const u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::c_host::sift_host_stringinfo_append(out, data, len.max(0) as usize, err) }
}
#[inline]
pub unsafe fn sift_f2d_str_cmp(a: *const c_char, alen: u32, b: *const c_char, blen: u32) -> c_int {
    unsafe { crate::f2::storage::common::sift_f2_str_cmp(a, alen, b, blen) }
}
#[inline]
pub unsafe fn sift_f2d_key_plan_overlaps(
    plan: *const c_void,
    first: *const u8,
    last: *const u8,
    len: u32,
) -> bool {
    unsafe {
        crate::f2::storage::meta::key_plan_probe::sift_key_plan_overlaps(
            plan.cast(),
            first,
            last,
            len as u8,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_manifest_overlaps(
    a_lo: *const u8,
    a_hi: *const u8,
    b_lo: *const u8,
    b_hi: *const u8,
) -> bool {
    unsafe { crate::f2::manifest::core::sift_manifest_overlaps(a_lo, a_hi, b_lo, b_hi) }
}
#[inline]
pub unsafe fn sift_f2d_part_key_marks_try(
    rel: *mut c_void,
    part: *const c_void,
    f: *const c_void,
    km_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::part::marks::sift_rs_part_key_marks(
            rel,
            part.cast_mut(),
            f,
            km_out,
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_key_span_capacity(plan: *const c_void, ng: u32) -> u32 {
    unsafe { crate::f2::storage::meta::key_plan_probe::sift_key_span_capacity(plan.cast(), ng) }
}
#[inline]
pub unsafe fn sift_f2d_key_marks_spans(
    km: *const c_void,
    plan: *const c_void,
    spans: *mut [u32; 2],
    is_list: bool,
) -> c_int {
    unsafe {
        if is_list {
            crate::f2::storage::meta::key_plan_probe::sift_key_marks_list_spans(
                km.cast(),
                plan.cast(),
                spans,
            )
        } else {
            crate::f2::storage::meta::key_plan_probe::sift_key_marks_spans(
                km.cast(),
                plan.cast(),
                spans,
            )
        }
    }
}
#[inline]
pub unsafe fn sift_f2d_get_current_timestamp() -> i64 {
    unsafe { sift_r3_host_now_us() }
}
#[inline]
pub unsafe fn sift_f2d_stage_cursor_cmp_tail(
    a: *const c_void,
    b: *const c_void,
    keys_cover_order: bool,
) -> c_int {
    unsafe {
        crate::f2::storage::build::core::stage::stage_exports::sift_f2_stage_cursor_cmp_tail(
            a.cast(),
            b.cast(),
            keys_cover_order,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_stage_cursor_advance_try(
    cur: *mut c_void,
    has_next: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::build::core::stage_cursor::stage_cursor_exports::sift_r3_f2_stage_cursor_advance(
            cur.cast(),
            has_next,
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_epoch_of(cut: *const c_void, ts: i64) -> i64 {
    unsafe { crate::f2::storage::compact::epoch::sift_epoch_of(cut.cast(), ts) }
}
#[inline]
pub unsafe fn sift_f2d_tier_refs_find(refs: *const u8, nrefs: c_int, part_gen: u64) -> *const u8 {
    unsafe {
        crate::f2::storage::tier::page::sift_tier_refs_find(refs.cast(), nrefs, part_gen).cast()
    }
}
#[inline]
pub unsafe fn sift_f2d_part_lock_release(rel: *mut c_void, part_id: u64, kind: c_int) {
    let lock_kind = if kind == 0 { 0x51FC } else { 0x51FA };
    unsafe {
        crate::sys::crt::part_lock::sift_part_lock_release(rel, part_id as u32, lock_kind, 7);
    }
}
#[inline]
pub unsafe fn sift_f2d_mf_read_parts_try(
    rel: *mut c_void,
    entry: *const c_void,
    np_out: *mut c_int,
    parts_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut out = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::root::pg_prims::sift_f2_pg_mf_read_parts_try(
            rel,
            entry.cast(),
            &mut out,
            np_out,
            err,
        )
    };
    unsafe { *parts_out = out.cast() };
    st
}
