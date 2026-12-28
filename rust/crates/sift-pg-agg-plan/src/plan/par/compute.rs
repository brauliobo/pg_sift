use crate::abi::consts::{SIFT_ERR_ARENA_FULL, SIFT_ERR_SERIAL};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::pg::externs::get_hash_memory_limit;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SVEC_I64;
use sift_pg_agg_abi::core_group_cmp::CSiftArena;
use sift_pg_agg_abi::core_par_tseries::CSiftErr;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
pub use sift_pg_agg_exec::shared::plan::par_compute::CParSizes;
use sift_vec::par_compute::{
    ParArenaSizes, ParDistinctSizesArgs, ParGroupSizesArgs, pack_valid_from_isnull,
    par_affine_holds, par_arenas_state_size, par_cmp_commute, par_distinct_sizes, par_group_sizes,
    par_rows_sizes, pin_arenas_fit, pin_fit_threads, slice_active_mask,
};
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
fn par_thread_hash_bytes(nthreads: c_int) -> u64 {
    let lim = unsafe { get_hash_memory_limit() } as u64;
    (lim / 4) * 3 / (nthreads as u64)
}
pub use sift_pg_agg_exec::par::tseries::CSiftParCol;
pub unsafe fn sift_rs_par_star_slice(
    nfact: c_int,
    fact: *const CSiftParCol,
    vec: *mut CSiftVec,
    data: *const *mut i64,
    valid_base: *mut u64,
    at: c_int,
    cnt: c_int,
) {
    unsafe {
        let nf = nfact.max(0) as usize;
        let a = at.max(0) as usize;
        let c = cnt.max(0) as usize;
        let (facts, vecs, dsts, valids) = (
            opt_slice(fact, nf),
            opt_slice_mut(vec, nf),
            opt_slice(data, nf),
            opt_slice_mut(valid_base, nf * VEC_WORDS),
        );
        for i in 0..nf {
            let (src_v, src_null, dst_v) = (
                opt_slice(facts[i].v.add(a), c),
                opt_slice(facts[i].isnull.add(a), c),
                opt_slice_mut(dsts[i], c),
            );
            dst_v.copy_from_slice(src_v);
            let valid_slice = &mut valids[i * VEC_WORDS..(i + 1) * VEC_WORDS];
            let nulls = pack_valid_from_isnull(src_null, valid_slice);
            vecs[i] = CSiftVec {
                data: dsts[i].cast(),
                valid: if nulls {
                    valid_slice.as_mut_ptr()
                } else {
                    ptr::null_mut()
                },
                sel: ptr::null_mut(),
                len: c as u16,
                all_valid: !nulls,
                dense: true,
                r#type: SVEC_I64,
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            };
        }
    }
}
pub unsafe fn sift_rs_par_star_sel(
    bs: *mut CSiftBatchSel,
    active: *const u64,
    at: c_int,
    cnt: c_int,
) -> u16 {
    let a = at.max(0) as usize;
    let c = (cnt.max(0) as usize).min(VEC_LEN);
    let total_words = (a / 64) + c.div_ceil(64);
    let (b, act_s) = unsafe { (&mut *bs, opt_slice(active, total_words)) };
    let na = slice_active_mask(act_s, a, c, &mut b.mask);
    b.n_raw = c as u16;
    b.n_active = na;
    b.all_active = false;
    b.has_sel = false;
    na
}
pub fn sift_rs_par_cmp_commute(op: u32) -> u32 {
    par_cmp_commute(op)
}
pub unsafe fn par_arena_full(a: *mut CSiftArena, err: *mut CSiftErr) -> bool {
    unsafe {
        let rem = (*a).cap.saturating_sub((*a).used) as u32;
        crate::hooks::sift_err_fill(
            err.cast(),
            SIFT_ERR_ARENA_FULL,
            0,
            rem,
            c"the arena of the thread has no room for a granule".as_ptr(),
        );
    }
    false
}
pub unsafe fn par_rows_array(
    scratch: *mut CSiftArena,
    n: u32,
    size: usize,
    err: *mut CSiftErr,
) -> *mut sift_abi::PgNode {
    unsafe {
        let p = (*scratch).alloc((n as usize) * size, 8, false);
        if p.is_null() {
            par_arena_full(scratch, err);
        }
        p.cast()
    }
}
pub unsafe fn par_serial(err: *mut CSiftErr, why: *const c_char) -> bool {
    unsafe { crate::hooks::sift_err_fill(err.cast(), SIFT_ERR_SERIAL, 0, 0, why) };
    false
}
pub fn sift_rs_pin_fit_threads(scratch_bytes: usize, max_threads: c_int) -> c_int {
    if max_threads < 2 {
        return 0;
    }
    pin_fit_threads(par_thread_hash_bytes(1), scratch_bytes, max_threads)
}
#[derive(Debug)]
pub struct SiftRsPinArenasFitArgs {
    pub has_strs: bool,
    pub words: u32,
    pub rows: u64,
    pub out_rec: u64,
    pub scratch_bytes: usize,
    pub nthreads: c_int,
    pub state_out: *mut usize,
    pub sink_out: *mut usize,
}
pub unsafe fn sift_rs_pin_arenas_fit(
    SiftRsPinArenasFitArgs {
        has_strs,
        words,
        rows,
        out_rec,
        scratch_bytes,
        nthreads,
        state_out,
        sink_out,
    }: SiftRsPinArenasFitArgs,
) -> bool {
    let Some((state, sink)) = pin_arenas_fit(
        par_thread_hash_bytes(nthreads),
        has_strs,
        words,
        rows,
        out_rec,
        scratch_bytes,
        nthreads,
    ) else {
        return false;
    };
    unsafe {
        *state_out = state;
        *sink_out = sink;
    }
    true
}
pub unsafe fn sift_rs_par_arenas_size(
    nthreads: c_int,
    sz: *const CParSizes,
    state_out: *mut usize,
) -> bool {
    unsafe {
        let s = &*sz;
        let Some(state) = par_arenas_state_size(
            par_thread_hash_bytes(nthreads),
            ParArenaSizes {
                scratch: s.scratch,
                work: s.work,
                state_min: s.state_min,
                state_want: s.state_want,
            },
        ) else {
            return false;
        };
        *state_out = state;
        true
    }
}
#[derive(Debug)]
pub struct SiftRsParGroupSizesArgs {
    pub nk: u32,
    pub nsum: u32,
    pub strs_mask: u64,
    pub nleaves: c_int,
    pub topk: u32,
    pub word_rec_size: u64,
    pub slot_words: u64,
    pub groups_est: u32,
    pub rows: u64,
    pub nthreads: c_int,
    pub sz: *mut CParSizes,
}
pub unsafe fn sift_rs_par_group_sizes(
    SiftRsParGroupSizesArgs {
        nk,
        nsum,
        strs_mask,
        nleaves,
        topk,
        word_rec_size,
        slot_words,
        groups_est,
        rows,
        nthreads,
        sz,
    }: SiftRsParGroupSizesArgs,
) {
    let res = par_group_sizes(ParGroupSizesArgs {
        each: par_thread_hash_bytes(nthreads),
        nk,
        nsum,
        strs_mask,
        nleaves,
        topk,
        word_rec_size,
        slot_words,
        groups_est,
        rows,
        nthreads,
    });
    unsafe { *sz = res.into() };
}
#[derive(Debug)]
pub struct SiftRsParDistinctSizesArgs {
    pub kw_raw: u32,
    pub kstr: bool,
    pub vstr: bool,
    pub nsum: u32,
    pub nmm: u32,
    pub groups_est: u32,
    pub rows: u64,
    pub nthreads: c_int,
    pub sz: *mut CParSizes,
}
pub unsafe fn sift_rs_par_distinct_sizes(
    SiftRsParDistinctSizesArgs {
        kw_raw,
        kstr,
        vstr,
        nsum,
        nmm,
        groups_est,
        rows,
        nthreads,
        sz,
    }: SiftRsParDistinctSizesArgs,
) {
    let res = par_distinct_sizes(ParDistinctSizesArgs {
        each: par_thread_hash_bytes(nthreads),
        kw_raw,
        kstr,
        vstr,
        nsum,
        nmm,
        groups_est,
        rows,
        nthreads,
    });
    unsafe { *sz = res.into() };
}
pub unsafe fn sift_rs_par_rows_sizes(
    k: u32,
    work_mem_kb: u64,
    nthreads: c_int,
    sz: *mut CParSizes,
) {
    let res = par_rows_sizes(
        k,
        work_mem_kb,
        nthreads,
        size_of::<*const sift_abi::PgNode>(),
    );
    unsafe { *sz = res.into() };
}
pub unsafe fn sift_rs_par_affine_holds(
    aff_lo: i64,
    aff_hi: i64,
    key: *const u64,
    knulls: *const u64,
    n: u32,
) -> bool {
    let len = n as usize;
    let (ks, kn) = unsafe {
        (
            opt_slice(key, len),
            (!knulls.is_null()).then(|| opt_slice(knulls, len)),
        )
    };
    par_affine_holds(aff_lo, aff_hi, ks, kn)
}
