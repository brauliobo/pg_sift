//! Rust migration of `src/col/f2/agg/bridge.c` (part 2):
//! partition/run opening, granule reading, sorted heap merge, parallel morsels, and source callbacks.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SVEC_DATUM, SVEC_STRVIEW};
use sift_abi::pg::{NUMERICOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_vec::{VEC_LEN, VEC_WORDS};

use super::bridge::{
    CF2AggGran, CF2Src, CSiftVexprMaskIn, F2Run, SIFT_PAR_PART_L0_SLAB, SIFT_VET_VM, agg_in_vec,
    eval_entry_meets_keys, eval_part_meets_keys, eval_slab_wanted, granule_skipped, load_run_zones,
    morsel_next_impl, par_part_entry,
};
use super::{source_cmp_rows_rust, source_cover_rust, source_fill_col_rust, source_fill_mask_rust};
use crate::agg_exec_f2_ffi::CSiftStrView;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2d_storage_ffi::abi_structs::CSiftPartTailView;
use crate::f2d_storage_ffi::prune_ffi::sift_rs_f2_granule_spans;
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{
    CF2ScanRelMeta, mcxt_switch, set_inv_err, sift_f2agg_mcxt_create, sift_host_pg_mcxt_delete,
    sift_host_pg_mcxt_reset, sift_pg_scan_rel_meta, sift_pg_src_store_op,
};
use crate::f2e_f2agg_ffi::{host_alloc_in, host_free_ptr};
use crate::flip7_core_root::zoneoff::zone_cover;
use crate::r3_aex_ffi::win_partsort::{CSiftAggBatch, CSiftAggSource};
use crate::r3_core_ffi::errctx_extlock::{sift_errctx_pop, sift_errctx_push};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::agg_datum_sink::sift_r3_rs_f2_index_datum;
use crate::r3_f2as_ffi::agg_table_arms::{
    f2agg_part_why, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time,
    sift_r3_rs_f2agg_fetch, sift_r3_rs_f2agg_granule, sift_r3_rs_f2agg_part_close,
    sift_r3_rs_f2agg_part_meets_time, sift_r3_rs_f2agg_part_open, sift_r3_rs_f2agg_pending,
    sift_r3_rs_f2agg_slab, sift_r3_rs_f2agg_vet,
};
use crate::r3_f2as_ffi::{err_failed, err_status};

unsafe fn read_run_granule(
    s: *mut CF2Src,
    r: *mut F2Run,
    cx: *mut c_void,
    g: u32,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `s`, `r.part`, `cx` are valid.
    unsafe {
        let old = mcxt_switch(cx, err);
        let _ = sift_r3_rs_f2agg_granule(
            (*s).c.cast(),
            (*r).part.cast_const().cast(),
            g,
            (*s).leaves.as_ptr(),
            (*s).nleaves,
            ptr::addr_of_mut!((*r).cur).cast(),
            err,
        );
        let _ = mcxt_switch(old, err);
        !err_failed(err)
    }
}

unsafe fn run_next_granule(s: *mut CF2Src, r: *mut F2Run, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `s` and `r` are valid.
    unsafe {
        let _ = sift_host_pg_mcxt_reset((*r).cx, err);
        if err_failed(err) {
            return false;
        }
        (*r).pos = 0;
        if (*r).part.is_null() {
            let old = mcxt_switch((*r).cx, err);
            let prev_g = (*r).g;
            (*r).g += 1;
            if prev_g > 0 {
                let _ = mcxt_switch(old, err);
                (*r).live = false;
                return false;
            }
            let _ = sift_r3_rs_f2agg_slab(
                (*s).c.cast(),
                (*r).e.cast(),
                (*r).l0_head,
                ptr::null(),
                (*s).sorted,
                (*s).leaves.as_ptr(),
                (*s).nleaves,
                ptr::addr_of_mut!((*r).cur).cast(),
                err,
            );
            let _ = mcxt_switch(old, err);
            (*r).live = !err_failed(err) && (*r).cur.n > 0;
            return (*r).live;
        }
        while (*r).span < (*r).nspans {
            let sp = *(*r).spans.items.add((*r).span as usize);
            (*r).g = (*r).g.max(sp[0]);
            if (*r).g >= sp[1] {
                (*r).span += 1;
                continue;
            }
            let g = (*r).g;
            (*r).g += 1;
            if granule_skipped(s, r, g) {
                (*s).skips.granules += 1;
                continue;
            }
            (*r).live = read_run_granule(s, r, (*r).cx, g, err);
            return (*r).live;
        }
        (*r).live = false;
        false
    }
}

pub(super) unsafe fn run_close(s: *mut CF2Src, r: *mut F2Run, err: *mut SiftErrBuf) {
    // SAFETY: `s` and `r` are valid.
    unsafe {
        if !(*r).part.is_null() {
            let _ = sift_r3_rs_f2agg_part_close((*r).part.cast(), err);
            (*r).part = ptr::null_mut();
        }
        if !(*r).spans.items.is_null() {
            let inline_ptr = ptr::addr_of!((*r).spans.local) as usize;
            let items_ptr = (*r).spans.items as usize;
            if items_ptr < inline_ptr || items_ptr >= inline_ptr + 128 {
                host_free_ptr((*r).spans.items.cast());
            }
            (*r).spans.items = ptr::null_mut();
        }
        (*r).nspans = 0;
        if !(*r).zones.is_null() {
            host_free_ptr((*r).zones.cast());
            (*r).zones = ptr::null_mut();
        }
        (*r).sip_zones = ptr::null_mut();
        if !(*r).cx.is_null() {
            if (*r).cx == (*s).gran_cx {
                let _ = sift_host_pg_mcxt_reset((*s).gran_cx, err);
            } else {
                let _ = sift_host_pg_mcxt_delete((*r).cx, err);
            }
            (*r).cx = ptr::null_mut();
        }
        (*r).live = false;
        (*r).opened = false;
    }
}

unsafe fn run_open(
    s: *mut CF2Src,
    r: *mut F2Run,
    owner: *mut c_void,
    gran_cx: *mut c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s`, `r`, `owner`, `gran_cx` are valid.
    unsafe {
        let old = mcxt_switch(owner, err);
        if !(*r).d.is_null() {
            let mut part_out = ptr::null_mut();
            let _ = sift_r3_rs_f2agg_part_open(
                (*s).c.cast(),
                (*r).e.cast(),
                (*r).d.cast(),
                (*r).px,
                &mut part_out,
                err,
            );
            (*r).part = part_out.cast();
            if !err_failed(err) {
                load_run_zones(s, r, owner, err);
            }
            if !err_failed(err) {
                let mut nsp: c_int = 0;
                let _ = sift_rs_f2_granule_spans(
                    (*(*s).c).index,
                    (*(*r).part).part,
                    (*(*s).c).f.cast(),
                    (*s).keys.as_ptr().cast(),
                    (*s).keyplan.as_ptr().cast(),
                    ptr::addr_of_mut!((*r).spans).cast(),
                    owner.cast::<HostMemCtx>(),
                    &mut nsp,
                    err,
                );
                (*r).nspans = nsp;
            }
        }
        (*r).cx = gran_cx;
        (*r).opened = true;
        let _ = mcxt_switch(old, err);
    }
}

unsafe fn partition_open(s: *mut CF2Src, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `s.c.plan` is valid.
    unsafe {
        let plan = &*(*(*s).c).plan;
        while (*s).pi < plan.npartitions {
            let pi = (*s).pi as usize;
            (*s).pi += 1;
            let e = plan.partitions.add(pi);
            let list = &*plan.partlists.add(pi);
            let tv = plan.tails.cast::<CSiftPartTailView>().add(pi);
            let slab_ok = eval_slab_wanted(s, tv);
            let mut meets_t = false;
            if !slab_ok {
                let _ = sift_r3_rs_f2agg_entry_meets_time(
                    (*s).c.cast(),
                    e.cast(),
                    ptr::addr_of!((*s).win).cast(),
                    &mut meets_t,
                    err,
                );
                if err_failed(err) {
                    return false;
                }
            }
            if !eval_entry_meets_keys(s, e) || (!slab_ok && !meets_t) {
                (*s).skips.partitions += 1;
                continue;
            }
            let _ = sift_host_pg_mcxt_reset((*s).part_cx, err);
            if !(*s).run_cx.is_null() {
                let _ = sift_host_pg_mcxt_reset((*s).run_cx, err);
            }
            if !(*s).gran_cx.is_null() {
                let _ = sift_host_pg_mcxt_reset((*s).gran_cx, err);
            }
            if err_failed(err) {
                return false;
            }
            (*s).nruns = 0;
            (*s).heap_ready = false;
            let old = mcxt_switch((*s).part_cx, err);
            let cap = (list.nparts.max(0) as usize) + 1;
            (*s).runs = host_alloc_in(
                (*s).part_cx.cast::<HostMemCtx>(),
                cap * size_of::<F2Run>(),
                8,
                true,
            )
            .cast::<F2Run>();
            (*s).heap = host_alloc_in(
                (*s).part_cx.cast::<HostMemCtx>(),
                cap * size_of::<c_int>(),
                4,
                false,
            )
            .cast::<c_int>();
            let mut px = ptr::null();
            let _ =
                sift_r3_rs_f2agg_pending((*s).c.cast(), (*e).part_id, (*tv).pd_head, &mut px, err);
            if err_failed(err) {
                let _ = mcxt_switch(old, err);
                return false;
            }
            if slab_ok {
                let r0 = &mut *(*s).runs.add((*s).nruns as usize);
                *r0 = core::mem::zeroed();
                r0.e = e;
                r0.px = px;
                r0.l0_head = (*tv).l0_head;
                (*s).nruns += 1;
            }
            for j in 0..(list.nparts.max(0) as usize) {
                let dj = list.parts.add(j);
                let mut pm = false;
                let _ = sift_r3_rs_f2agg_part_meets_time(
                    (*s).c.cast(),
                    e.cast(),
                    dj.cast(),
                    ptr::addr_of!((*s).win).cast(),
                    &mut pm,
                    err,
                );
                if err_failed(err) {
                    let _ = mcxt_switch(old, err);
                    return false;
                }
                if pm && eval_part_meets_keys(s, dj.cast_const()) {
                    let rj = &mut *(*s).runs.add((*s).nruns as usize);
                    *rj = core::mem::zeroed();
                    rj.e = e;
                    rj.d = dj.cast_const();
                    rj.px = px;
                    (*s).nruns += 1;
                } else {
                    (*s).skips.parts += 1;
                }
            }
            let _ = mcxt_switch(old, err);
            (*s).cur_run = 0;
            if (*s).sorted && (*s).nruns > 1 {
                for i in 0..((*s).nruns as usize) {
                    let rcx = sift_f2agg_mcxt_create((*s).part_cx, c"sift f2 run".as_ptr(), err);
                    if err_failed(err) {
                        return false;
                    }
                    run_open(s, (*s).runs.add(i), (*s).part_cx, rcx, err);
                    if err_failed(err) {
                        return false;
                    }
                    if !run_next_granule(s, (*s).runs.add(i), err) {
                        if err_failed(err) {
                            return false;
                        }
                        run_close(s, (*s).runs.add(i), err);
                    }
                }
            }
            if (*s).nruns > 0 {
                return true;
            }
        }
        false
    }
}

unsafe fn own_strings(cx: *mut c_void, views: *mut CSiftStrView, n: usize) {
    // SAFETY: `views` covers `n` entries.
    unsafe {
        for k in 0..n {
            let v = &mut *views.add(k);
            if v.len > 12 {
                let dst = host_alloc_in(cx.cast::<HostMemCtx>(), v.len as usize, 1, false)
                    .cast::<c_char>();
                if !dst.is_null() {
                    ptr::copy_nonoverlapping(v.u.ptr, dst, v.len as usize);
                    v.u.ptr = dst;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn fill_rows(
    s: *mut CF2Src,
    g: &CF2AggGran,
    r0: c_int,
    n: c_int,
    k0: c_int,
    own_strs: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s`, `g` are valid.
    unsafe {
        let defs = (*(*(*s).c).schema).cols.cast::<SiftColDef>();
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            let v = g.views.add((*s).leaf[i] as usize);
            let ic = &(*s).in_r.col[i];
            if ic.r#type == SVEC_DATUM {
                for j in 0..(n as usize) {
                    let mut d = 0usize;
                    let mut ok = false;
                    let _ = sift_r3_rs_f2_index_datum(
                        defs.add((*s).leaf[i] as usize),
                        ic.typid,
                        (*s).typlen[i],
                        (*s).typbyval[i],
                        v,
                        r0 + j as c_int,
                        (*s).batch_cx.cast::<HostMemCtx>(),
                        &mut d,
                        &mut ok,
                        err,
                    );
                    if err_failed(err) {
                        return;
                    }
                    let idx = (k0 as usize) + j;
                    if ok {
                        *(*s).valid[i].add(idx >> 6) |= 1u64 << (idx & 63);
                    }
                    *(*s).data[i].cast::<u64>().add(idx) = d as u64;
                }
                continue;
            }
            let scaled = source_fill_col_rust(
                v,
                r0,
                n,
                k0,
                ic.r#type,
                ic.typid == NUMERICOID,
                (*s).data[i],
                (*s).valid[i],
                (*s).nan[i],
                ptr::addr_of_mut!((*s).has_nan[i]),
            );
            if !scaled {
                set_inv_err(
                    err,
                    "a numeric read as a scaled integer holds no number outside its typmod",
                );
                return;
            }
            if own_strs && ic.r#type == SVEC_STRVIEW {
                own_strings(
                    (*s).batch_cx,
                    (*s).data[i].cast::<CSiftStrView>().add(k0 as usize),
                    n as usize,
                );
            }
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            source_fill_mask_rust(
                g.views.add((*s).mleaf[m] as usize),
                r0,
                n,
                k0,
                !(*s).in_r.mask[m].key.is_null(),
                (*s).mbits[m],
                (*s).mvalid[m],
            );
        }
        if !g.tid.is_null() {
            ptr::copy_nonoverlapping(
                g.tid.add(r0 as usize),
                (*s).tag.as_mut_ptr().add(k0 as usize),
                n as usize,
            );
        }
    }
}

pub(super) unsafe fn batch_reset(s: *mut CF2Src, err: *mut SiftErrBuf) {
    // SAFETY: `s` is valid.
    unsafe {
        let _ = sift_host_pg_mcxt_reset((*s).batch_cx, err);
        (*s).batch_why = SIFT_VET_VM;
        (*s).batch_vet = true;
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            ptr::write_bytes((*s).valid[i], 0, VEC_WORDS);
            ptr::write_bytes((*s).nan[i], 0, VEC_WORDS);
            (*s).has_nan[i] = false;
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            ptr::write_bytes((*s).mbits[m], 0, VEC_WORDS);
            ptr::write_bytes((*s).mvalid[m], 0, VEC_WORDS);
        }
    }
}

pub(super) unsafe fn batch_finish(
    s: *mut CF2Src,
    n: c_int,
    out: *mut CSiftAggBatch,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `s` and `out` are valid.
    unsafe {
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            (*s).vec[i] = agg_in_vec(
                &(*s).in_r.col[i],
                (*s).data[i],
                (*s).valid[i],
                if (*s).has_nan[i] {
                    (*s).nan[i]
                } else {
                    ptr::null()
                },
                n as u16,
                (*s).typlen[i],
                (*s).typbyval[i],
            );
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            (*s).masks[m] = CSiftVexprMaskIn {
                bits: (*s).mbits[m],
                valid: (*s).mvalid[m],
            };
        }
        *out = CSiftAggBatch {
            n: n as u16,
            col: (*s).vec.as_ptr(),
            masks: (*s).masks.as_ptr().cast(),
            mask: (*s).live_mask.as_ptr(),
            tag: (*s).tag.as_ptr(),
            raises: ptr::null(),
        };
        if !(*s).quals.zone.is_null() {
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for i in 0..((*s).in_r.ncols.max(0) as usize) {
                if (*s).in_r.col[i].typid == TIMESTAMPTZOID {
                    source_cover_rust((*s).data[i].cast(), (*s).valid[i], n, &mut lo, &mut hi);
                }
            }
            if lo <= hi {
                zone_cover((*s).quals.zone.cast(), lo, hi);
            }
        }
        let mut left = sift_pg_src_store_op(
            10,
            (*s).vctx,
            false,
            if (*s).has_quals {
                ptr::addr_of_mut!((*s).quals).cast()
            } else {
                ptr::null_mut()
            },
            0,
            0,
            out.cast(),
            (*s).mask.as_mut_ptr().cast(),
            err,
        ) as usize as u16;
        if err_failed(err) {
            return false;
        }
        if left > 0 && (*s).batch_vet {
            let _ = sift_r3_rs_f2agg_vet(
                (*s).c.cast(),
                (*s).tag.as_ptr(),
                n,
                (*s).batch_why,
                (*s).mask.as_mut_ptr(),
                &mut left,
                err,
            );
            if err_failed(err) {
                return false;
            }
        }
        (*out).mask = (*s).mask.as_ptr();
        left > 0
    }
}

unsafe fn slice_granule(s: *mut CF2Src, r: *mut F2Run, err: *mut SiftErrBuf) -> c_int {
    // SAFETY: `s` and `r` are valid.
    unsafe {
        let n = (VEC_LEN as c_int).min((*r).cur.n - (*r).pos);
        batch_reset(s, err);
        if err_failed(err) {
            return 0;
        }
        (*s).batch_why = f2agg_part_why((*s).c.cast(), (*r).part.cast());
        let cur = (*r).cur;
        fill_rows(s, &cur, (*r).pos, n, 0, false, err);
        if err_failed(err) {
            return 0;
        }
        (*s).live_mask.fill(0);
        let words = (n as usize).div_ceil(64);
        ptr::copy_nonoverlapping(
            (*r).cur.live.add(((*r).pos as usize) / 64),
            (*s).live_mask.as_mut_ptr(),
            words,
        );
        if (n & 63) != 0 {
            (*s).live_mask[(n as usize) / 64] &= (1u64 << (n & 63)) - 1;
        }
        (*r).pos += n;
        n
    }
}

unsafe fn ensure_run_gran_cx(
    s: *mut CF2Src,
    run_name: *const c_char,
    gran_name: *const c_char,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `s` is valid.
    unsafe {
        if (*s).run_cx.is_null() {
            (*s).run_cx = sift_f2agg_mcxt_create((*s).cx, run_name, err);
            if err_failed(err) {
                return false;
            }
        }
        if (*s).gran_cx.is_null() {
            (*s).gran_cx = sift_f2agg_mcxt_create((*s).cx, gran_name, err);
            if err_failed(err) {
                return false;
            }
        }
        true
    }
}

unsafe fn slice_next(s: *mut CF2Src, err: *mut SiftErrBuf) -> c_int {
    // SAFETY: `s` is valid.
    unsafe {
        loop {
            if (*s).cur_run >= (*s).nruns {
                (*s).nruns = 0;
                return 0;
            }
            let r = (*s).runs.add((*s).cur_run as usize);
            if !(*r).opened {
                if !ensure_run_gran_cx(
                    s,
                    c"sift f2 agg run".as_ptr(),
                    c"sift f2 agg granule".as_ptr(),
                    err,
                ) {
                    return 0;
                }
                let _ = sift_host_pg_mcxt_reset((*s).gran_cx, err);
                let _ = sift_host_pg_mcxt_reset((*s).run_cx, err);
                if err_failed(err) {
                    return 0;
                }
                run_open(s, r, (*s).run_cx, (*s).gran_cx, err);
                if err_failed(err) {
                    return 0;
                }
                let _ = run_next_granule(s, r, err);
                if err_failed(err) {
                    return 0;
                }
            }
            if !(*r).live || (*r).pos >= (*r).cur.n {
                if !(*r).live || !run_next_granule(s, r, err) {
                    if err_failed(err) {
                        return 0;
                    }
                    run_close(s, r, err);
                    (*s).cur_run += 1;
                }
                continue;
            }
            return slice_granule(s, r, err);
        }
    }
}

unsafe fn par_next_granule(s: *mut CF2Src, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `s` and `s.par` are valid.
    unsafe {
        let r = ptr::addr_of_mut!((*s).par_run);
        if !ensure_run_gran_cx(
            s,
            c"sift f2 agg par run".as_ptr(),
            c"sift f2 agg par gran".as_ptr(),
            err,
        ) {
            return false;
        }
        loop {
            let mut unit = 0u32;
            let pref = morsel_next_impl(ptr::addr_of_mut!((*s).par_cur), (*s).par, &mut unit);
            if pref.is_null() {
                run_close(s, r, err);
                return false;
            }
            let pr = &*pref;
            let e = par_part_entry(pr);
            if !(*s).par_have_px || (*s).par_px_part != pr.part_id {
                run_close(s, r, err);
                let _ = sift_host_pg_mcxt_reset((*s).part_cx, err);
                let old = mcxt_switch((*s).part_cx, err);
                let mut px = ptr::null();
                let _ =
                    sift_r3_rs_f2agg_pending((*s).c.cast(), pr.part_id, pr.pd_head, &mut px, err);
                let _ = mcxt_switch(old, err);
                if err_failed(err) {
                    return false;
                }
                (*s).par_px = px;
                (*s).par_px_part = pr.part_id;
                (*s).par_have_px = true;
            }
            if (pr.flags & SIFT_PAR_PART_L0_SLAB) != 0 {
                run_close(s, r, err);
                let _ = sift_host_pg_mcxt_reset((*s).gran_cx, err);
                let old = mcxt_switch((*s).gran_cx, err);
                (*s).par_e = e;
                let _ = sift_r3_rs_f2agg_slab(
                    (*s).c.cast(),
                    ptr::addr_of!((*s).par_e).cast(),
                    pr.l0_head,
                    (*s).par_px,
                    false,
                    (*s).leaves.as_ptr(),
                    (*s).nleaves,
                    ptr::addr_of_mut!((*r).cur).cast(),
                    err,
                );
                let _ = mcxt_switch(old, err);
                if err_failed(err) {
                    return false;
                }
                (*r).pos = 0;
                (*r).live = (*r).cur.n > 0;
                if (*r).live {
                    return true;
                }
                continue;
            }
            if !(*r).opened
                || (*s).par_d.part_gen != pr.desc.part_gen
                || (*s).par_e.part_id != pr.part_id
            {
                run_close(s, r, err);
                let _ = sift_host_pg_mcxt_reset((*s).run_cx, err);
                (*s).par_e = e;
                (*s).par_d = pr.desc;
                let old = mcxt_switch((*s).run_cx, err);
                let mut part_out = ptr::null_mut();
                let _ = sift_r3_rs_f2agg_part_open(
                    (*s).c.cast(),
                    ptr::addr_of!((*s).par_e).cast(),
                    ptr::addr_of!((*s).par_d).cast(),
                    (*s).par_px,
                    &mut part_out,
                    err,
                );
                (*r).part = part_out.cast();
                if !err_failed(err) {
                    load_run_zones(s, r, (*s).run_cx, err);
                }
                (*r).cx = (*s).gran_cx;
                (*r).opened = true;
                let _ = mcxt_switch(old, err);
                if err_failed(err) {
                    return false;
                }
            }
            let g = pr.g_base + unit;
            if granule_skipped(s, r, g) {
                (*s).skips.granules += 1;
                continue;
            }
            let _ = sift_host_pg_mcxt_reset((*s).gran_cx, err);
            if !read_run_granule(s, r, (*s).gran_cx, g, err) {
                return false;
            }
            (*r).pos = 0;
            (*r).live = (*r).cur.n > 0;
            if (*r).live {
                return true;
            }
        }
    }
}

unsafe fn cmp_runs(s: &CF2Src, a: c_int, b: c_int) -> bool {
    // SAFETY: `a` and `b` index `s.runs`.
    unsafe {
        let ra = &*s.runs.add(a as usize);
        let rb = &*s.runs.add(b as usize);
        let f = &*(*s.c).f;
        let mut c = source_cmp_rows_rust(
            ra.cur.views,
            ra.pos,
            rb.cur.views,
            rb.pos,
            f.key_cols.as_ptr(),
            f.nkey,
        );
        if c == 0 {
            let ta = *ra.cur.tid.add(ra.pos as usize);
            let tb = *rb.cur.tid.add(rb.pos as usize);
            c = if ta < tb { -1 } else { c_int::from(ta > tb) };
        }
        c < 0 || (c == 0 && a < b)
    }
}

unsafe fn run_live_row(s: *mut CF2Src, r: *mut F2Run, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `s` and `r` are valid.
    unsafe {
        loop {
            while (*r).live && (*r).pos < (*r).cur.n {
                let pos = (*r).pos as usize;
                if ((*(*r).cur.live.add(pos >> 6) >> (pos & 63)) & 1) != 0 {
                    return true;
                }
                (*r).pos += 1;
            }
            if !(*r).live || !run_next_granule(s, r, err) {
                return false;
            }
        }
    }
}

unsafe fn heap_sift_down(s: &CF2Src, heap: *mut c_int, mut idx: usize, len: usize) {
    // SAFETY: `heap` covers `len` indices into `s.runs`.
    unsafe {
        loop {
            let l = 2 * idx + 1;
            if l >= len {
                break;
            }
            let r = l + 1;
            let best = if r < len && cmp_runs(s, *heap.add(r), *heap.add(l)) {
                r
            } else {
                l
            };
            if cmp_runs(s, *heap.add(best), *heap.add(idx)) {
                ptr::swap(heap.add(idx), heap.add(best));
                idx = best;
            } else {
                break;
            }
        }
    }
}

unsafe fn merge_next(s: *mut CF2Src, err: *mut SiftErrBuf) -> c_int {
    // SAFETY: `s` is valid.
    unsafe {
        let mut n: c_int = 0;
        batch_reset(s, err);
        if err_failed(err) {
            return 0;
        }
        (*s).live_mask.fill(0);
        if !(*s).heap_ready {
            (*s).nheap = 0;
            for i in 0..((*s).nruns as usize) {
                if run_live_row(s, (*s).runs.add(i), err) {
                    let nh = (*s).nheap as usize;
                    *(*s).heap.add(nh) = i as c_int;
                    (*s).nheap += 1;
                } else {
                    if err_failed(err) {
                        return 0;
                    }
                    run_close(s, (*s).runs.add(i), err);
                }
            }
            let nh = (*s).nheap as usize;
            for idx in (0..(nh / 2)).rev() {
                heap_sift_down(&*s, (*s).heap, idx, nh);
            }
            (*s).heap_ready = true;
        }
        while (n as usize) < VEC_LEN && (*s).nheap > 0 {
            let best_idx = *(*s).heap as usize;
            let best = (*s).runs.add(best_idx);
            let cur = (*best).cur;
            let pos = (*best).pos;
            (*best).pos += 1;
            fill_rows(s, &cur, pos, 1, n, true, err);
            if err_failed(err) {
                return 0;
            }
            let nu = n as usize;
            (*s).live_mask[nu >> 6] |= 1u64 << (nu & 63);
            n += 1;
            if !run_live_row(s, best, err) {
                if err_failed(err) {
                    return 0;
                }
                run_close(s, best, err);
                (*s).nheap -= 1;
                *(*s).heap = *(*s).heap.add((*s).nheap as usize);
            }
            if (*s).nheap > 0 {
                heap_sift_down(&*s, (*s).heap, 0, (*s).nheap as usize);
            }
        }
        if (*s).nheap == 0 {
            (*s).nruns = 0;
            (*s).heap_ready = false;
        }
        n
    }
}

unsafe fn src_batch(s: *mut CF2Src, out: *mut CSiftAggBatch, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `s` and `out` are valid.
    unsafe {
        if !(*s).par.is_null() {
            loop {
                if ((!(*s).par_run.live || (*s).par_run.pos >= (*s).par_run.cur.n)
                    && !par_next_granule(s, err))
                    || err_failed(err)
                {
                    return false;
                }
                let n = slice_granule(s, ptr::addr_of_mut!((*s).par_run), err);
                if err_failed(err) {
                    return false;
                }
                if batch_finish(s, n, out, err) {
                    return true;
                }
                if err_failed(err) {
                    return false;
                }
            }
        }
        loop {
            if (*s).nruns == 0 && (!partition_open(s, err) || err_failed(err)) {
                return false;
            }
            let n = if (*s).sorted && (*s).nruns > 1 {
                merge_next(s, err)
            } else {
                slice_next(s, err)
            };
            if err_failed(err) {
                return false;
            }
            if n > 0 && batch_finish(s, n, out, err) {
                return true;
            }
            if err_failed(err) {
                return false;
            }
        }
    }
}

pub(super) unsafe extern "C" fn bridge_next_cb(
    base: *mut CSiftAggSource,
    out: *mut CSiftAggBatch,
) -> bool {
    let mut got = false;
    // SAFETY: `base` is `CF2Src*`; pushes error context and `SiftFfiFrame`.
    unsafe {
        let s = base.cast::<CF2Src>();
        let mut ctx = [0u64; 25];
        let mut meta = CF2ScanRelMeta::default();
        pg_rs_call(ptr::null_mut(), |eb| {
            let _ = sift_pg_scan_rel_meta((*(*s).c).index, false, &mut meta, eb);
            if err_failed(eb) {
                return err_status(eb);
            }
            sift_errctx_push(ctx.as_mut_ptr().cast(), meta.relid);
            got = src_batch(s, out, eb);
            sift_errctx_pop(ctx.as_mut_ptr().cast());
            err_status(eb)
        });
    }
    got
}

pub(super) unsafe extern "C" fn bridge_fetch_cb(
    base: *mut CSiftAggSource,
    tag: u64,
    attnos: *const i16,
    n: i32,
    values: *mut u64,
    isnull: *mut bool,
) -> bool {
    let mut ok = false;
    // SAFETY: `base` is `CF2Src*`.
    unsafe {
        let s = base.cast::<CF2Src>();
        pg_rs_call(ptr::null_mut(), |eb| {
            let _ =
                sift_r3_rs_f2agg_fetch((*s).c.cast(), tag, attnos, n, values, isnull, &mut ok, eb);
            err_status(eb)
        });
    }
    ok
}

pub(super) unsafe extern "C" fn bridge_close_cb(base: *mut CSiftAggSource) {
    // SAFETY: `base` is `CF2Src*`.
    unsafe {
        let s = base.cast::<CF2Src>();
        pg_rs_call(ptr::null_mut(), |eb| {
            if !(*s).par.is_null() {
                run_close(s, ptr::addr_of_mut!((*s).par_run), eb);
            }
            let _ = sift_r3_rs_f2agg_end((*s).c.cast(), eb);
            let _ = sift_host_pg_mcxt_delete((*s).cx, eb);
            err_status(eb)
        });
    }
}
