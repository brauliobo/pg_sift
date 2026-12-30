use super::bridge::{
    CF2AggGran, CF2Src, CSiftVexprMaskIn, F2Run, SIFT_PAR_PART_L0_SLAB, SIFT_VET_VM, agg_in_vec,
    eval_entry_meets_keys, eval_part_meets_keys, eval_slab_wanted, granule_skipped, load_run_zones,
    morsel_next_impl, par_part_entry,
};
use super::{source_cmp_rows_rust, source_cover_rust, source_fill_col_rust, source_fill_mask_rust};
use crate::common::{call_eb, err_status, host_alloc_in, host_free_ptr, result_to_status};
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, sift_f2agg_mcxt_create, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
    sift_pg_scan_rel_meta,
};
use crate::source::datum_sink::sift_r3_rs_f2_index_datum;
use crate::source::table_arms::{
    f2agg_part_why, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time,
    sift_r3_rs_f2agg_fetch, sift_r3_rs_f2agg_granule, sift_r3_rs_f2agg_part_close,
    sift_r3_rs_f2agg_part_meets_time, sift_r3_rs_f2agg_part_open, sift_r3_rs_f2agg_pending,
    sift_r3_rs_f2agg_slab, sift_r3_rs_f2agg_vet,
};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SVEC_DATUM, SVEC_STRVIEW};
use sift_abi::pg::{NUMERICOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_agg_exec::compat::execution_kernels::win_partsort::{CSiftAggBatch, CSiftAggSource};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::part::prune::{
    SiftRsF2GranuleSpansArgs, sift_rs_f2_granule_spans,
};
use sift_vec::{VEC_LEN, VEC_WORDS};
unsafe fn read_run_granule(
    s: &mut CF2Src,
    r: &mut F2Run,
    cx: *mut HostMemCtx,
    g: u32,
) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        call_eb(|eb| {
            sift_r3_rs_f2agg_granule(
                s.c.cast(),
                r.part.cast_const().cast(),
                g,
                s.leaves.as_ptr(),
                s.nleaves,
                &raw mut r.cur,
                &mut *eb,
            );
        })
    }
}
unsafe fn run_next_granule(s: &mut CF2Src, r: &mut F2Run) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(r.cx, eb))?;
        r.pos = 0;
        if r.part.is_null() {
            let prev_g = r.g;
            r.g += 1;
            if prev_g > 0 {
                r.live = false;
                return Ok(false);
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(r.cx);
            sift_pg_base::pg::error::pg_try(|eb| {
                sift_r3_rs_f2agg_slab(
                    s.c.cast(),
                    r.e,
                    r.l0_head,
                    ptr::null(),
                    s.sorted,
                    s.leaves.as_ptr(),
                    s.nleaves,
                    &raw mut r.cur,
                    eb,
                )
            })?;
            r.live = r.cur.n > 0;
            return Ok(r.live);
        }
        while r.span < r.nspans {
            let sp = *r.spans.items.add(r.span as usize);
            r.g = r.g.max(sp[0]);
            if r.g >= sp[1] {
                r.span += 1;
                continue;
            }
            let g = r.g;
            r.g += 1;
            if granule_skipped(s, r, g) {
                s.skips.granules += 1;
                continue;
            }
            read_run_granule(s, r, r.cx, g)?;
            r.live = true;
            return Ok(true);
        }
        r.live = false;
        Ok(false)
    }
}
pub(super) unsafe fn run_close(s: &CF2Src, r: &mut F2Run) -> Result<(), SiftError> {
    unsafe {
        let mut res = Ok(());
        if !r.part.is_null() {
            res = call_eb(|eb| sift_r3_rs_f2agg_part_close(r.part.cast(), &mut *eb));
            r.part = ptr::null_mut();
        }
        if !r.spans.items.is_null() {
            let inline_ptr = (&raw const r.spans.local) as usize;
            let items_ptr = r.spans.items as usize;
            if items_ptr < inline_ptr || items_ptr >= inline_ptr + 128 {
                host_free_ptr(r.spans.items);
            }
            r.spans.items = ptr::null_mut();
        }
        r.nspans = 0;
        if !r.zones.is_null() {
            host_free_ptr(r.zones);
            r.zones = ptr::null_mut();
        }
        r.sip_zones = ptr::null_mut();
        if !r.cx.is_null() {
            let cx_res = sift_pg_base::pg::error::pg_try(|eb| {
                if r.cx == s.gran_cx {
                    sift_host_pg_mcxt_reset(s.gran_cx, eb)
                } else {
                    sift_host_pg_mcxt_delete(r.cx, eb)
                }
            });
            r.cx = ptr::null_mut();
            res = res.and(cx_res);
        }
        r.live = false;
        r.opened = false;
        res
    }
}
unsafe fn run_open(
    s: &mut CF2Src,
    r: &mut F2Run,
    owner: *mut HostMemCtx,
    gran_cx: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(owner);
        if !r.d.is_null() {
            let mut part_out = ptr::null_mut();
            sift_pg_base::pg::error::pg_try(|eb| {
                sift_r3_rs_f2agg_part_open(s.c.cast(), r.e, r.d, r.px, &mut part_out, eb)
            })?;
            r.part = part_out.cast();
            load_run_zones(s, r, owner)?;
            let mut nsp: c_int = 0;
            sift_pg_base::pg::error::pg_try(|eb| {
                sift_rs_f2_granule_spans(SiftRsF2GranuleSpansArgs {
                    rel: (*s.c).index,
                    part: (*r.part).part.cast(),
                    f: (*s.c).f.cast(),
                    ks: s.keys.as_ptr().cast(),
                    plan: s.keyplan.as_ptr().cast(),
                    out: (&raw mut r.spans).cast(),
                    cx: owner,
                    n_out: &mut nsp,
                    err: eb,
                })
            })?;
            r.nspans = nsp;
        }
        r.cx = gran_cx;
        r.opened = true;
        Ok(())
    }
}
unsafe fn partition_open(s: &mut CF2Src) -> Result<bool, SiftError> {
    unsafe {
        let Some(plan) = crate::views::PlanView::from_raw((*s.c).plan) else {
            return Ok(false);
        };
        let nparts = plan.npartitions() as c_int;
        while s.pi < nparts {
            let pi = s.pi as usize;
            s.pi += 1;
            let (Some(e_ref), Some(list), Some(tv_ref)) =
                (plan.partition(pi), plan.partlist(pi), plan.tail(pi))
            else {
                continue;
            };
            let e = core::ptr::from_ref(e_ref);
            let tv = core::ptr::from_ref(tv_ref);
            let slab_ok = eval_slab_wanted(s, tv);
            let mut meets_t = false;
            if !slab_ok {
                call_eb(|eb| {
                    sift_r3_rs_f2agg_entry_meets_time(
                        s.c.cast(),
                        e,
                        (&raw const s.win).cast(),
                        &mut meets_t,
                        &mut *eb,
                    );
                })?;
            }
            if !eval_entry_meets_keys(s, e) || (!slab_ok && !meets_t) {
                s.skips.partitions += 1;
                continue;
            }
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.part_cx, eb))?;
            if !s.run_cx.is_null() {
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.run_cx, eb))?;
            }
            if !s.gran_cx.is_null() {
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.gran_cx, eb))?;
            }
            s.nruns = 0;
            s.heap_ready = false;
            {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.part_cx);
                let cap = (list.nparts.max(0) as usize) + 1;
                s.runs =
                    host_alloc_in(s.part_cx, cap * size_of::<F2Run>(), 8, true).cast::<F2Run>();
                s.heap =
                    host_alloc_in(s.part_cx, cap * size_of::<c_int>(), 4, false).cast::<c_int>();
                let mut px = ptr::null();
                call_eb(|eb| {
                    sift_r3_rs_f2agg_pending(
                        s.c.cast(),
                        (*e).part_id,
                        (*tv).pd_head,
                        &mut px,
                        &mut *eb,
                    );
                })?;
                if slab_ok {
                    let r0 = &mut *s.runs.add(s.nruns as usize);
                    *r0 = FromZeros::new_zeroed();
                    r0.e = e;
                    r0.px = px;
                    r0.l0_head = (*tv).l0_head;
                    s.nruns += 1;
                }
                for j in 0..(list.nparts.max(0) as usize) {
                    let dj = list.parts.add(j);
                    let mut pm = false;
                    call_eb(|eb| {
                        sift_r3_rs_f2agg_part_meets_time(
                            s.c.cast(),
                            e,
                            dj,
                            (&raw const s.win).cast(),
                            &mut pm,
                            &mut *eb,
                        );
                    })?;
                    if pm && eval_part_meets_keys(s, dj.cast_const()) {
                        let rj = &mut *s.runs.add(s.nruns as usize);
                        *rj = FromZeros::new_zeroed();
                        rj.e = e;
                        rj.d = dj.cast_const();
                        rj.px = px;
                        s.nruns += 1;
                    } else {
                        s.skips.parts += 1;
                    }
                }
            }
            s.cur_run = 0;
            if s.sorted && s.nruns > 1 {
                for i in 0..(s.nruns as usize) {
                    let rcx = call_eb(|eb| {
                        sift_f2agg_mcxt_create(s.part_cx, c"sift f2 run".as_ptr(), eb)
                    })?;
                    let r = &mut *s.runs.add(i);
                    run_open(s, r, s.part_cx, rcx)?;
                    if !run_next_granule(s, r)? {
                        run_close(s, r)?;
                    }
                }
            }
            if s.nruns > 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
unsafe fn own_strings(cx: *mut HostMemCtx, views: &mut [CSiftStrView]) {
    unsafe {
        for v in views {
            if v.len > 12 {
                let dst = host_alloc_in(cx, v.len as usize, 1, false).cast::<c_char>();
                if !dst.is_null() {
                    sift_pg_base::guard::copy_opt(v.u.ptr, dst, v.len as usize);
                    v.u.ptr = dst;
                }
            }
        }
    }
}
pub(super) unsafe fn fill_rows(
    s: &mut CF2Src,
    g: &CF2AggGran,
    r0: c_int,
    n: c_int,
    k0: c_int,
    own_strs: bool,
) -> Result<(), SiftError> {
    unsafe {
        let defs = (*(*s.c).schema).cols;
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            let v = g.views.add(s.leaf[i] as usize);
            let ic = &s.in_r.col[i];
            if ic.r#type == SVEC_DATUM {
                for j in 0..(n as usize) {
                    let (mut d, mut ok) = (0usize, false);
                    call_eb(|eb| {
                        sift_r3_rs_f2_index_datum(
                            defs.add(s.leaf[i] as usize),
                            ic.typid,
                            s.typlen[i],
                            s.typbyval[i],
                            v,
                            r0 + j as i32,
                            s.batch_cx,
                            &mut d,
                            &mut ok,
                            &mut *eb,
                        );
                    })?;
                    let idx = (k0 as usize) + j;
                    if ok {
                        *s.valid[i].add(idx >> 6) |= 1u64 << (idx & 63);
                    }
                    ptr::write_unaligned(s.data[i].cast::<u64>().add(idx), d as u64);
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
                s.data[i].cast(),
                s.valid[i],
                s.nan[i],
                &raw mut s.has_nan[i],
            );
            if !scaled {
                return Err(SiftError::invariant(
                    "a numeric read as a scaled integer holds no number outside its typmod",
                ));
            }
            if own_strs && ic.r#type == SVEC_STRVIEW {
                own_strings(
                    s.batch_cx,
                    crate::common::slice_from_raw_mut_opt(
                        s.data[i].cast::<CSiftStrView>().add(k0 as usize),
                        n as usize,
                    ),
                );
            }
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            source_fill_mask_rust(
                g.views.add(s.mleaf[m] as usize),
                r0,
                n,
                k0,
                !s.in_r.mask[m].key.is_null(),
                s.mbits[m],
                s.mvalid[m],
            );
        }
        if !g.tid.is_null() {
            s.tag[k0 as usize..][..n as usize].copy_from_slice(crate::common::slice_from_raw_opt(
                g.tid.add(r0 as usize),
                n as usize,
            ));
        }
        Ok(())
    }
}
pub(super) unsafe fn batch_reset(s: &mut CF2Src) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.batch_cx, eb))?;
        s.batch_why = SIFT_VET_VM;
        s.batch_vet = true;
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            sift_pg_base::guard::opt_slice_mut(s.valid[i], VEC_WORDS).fill(0);
            sift_pg_base::guard::opt_slice_mut(s.nan[i], VEC_WORDS).fill(0);
            s.has_nan[i] = false;
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            sift_pg_base::guard::opt_slice_mut(s.mbits[m], VEC_WORDS).fill(0);
            sift_pg_base::guard::opt_slice_mut(s.mvalid[m], VEC_WORDS).fill(0);
        }
        Ok(())
    }
}
pub(super) unsafe fn batch_finish(
    s: &mut CF2Src,
    n: c_int,
    out: *mut CSiftAggBatch,
) -> Result<bool, SiftError> {
    unsafe {
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            s.vec[i] = agg_in_vec(
                &s.in_r.col[i],
                s.data[i].cast(),
                s.valid[i],
                if s.has_nan[i] { s.nan[i] } else { ptr::null() },
                n as u16,
                s.typlen[i],
                s.typbyval[i],
            );
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            s.masks[m] = CSiftVexprMaskIn {
                bits: s.mbits[m],
                valid: s.mvalid[m],
            };
        }
        *out = CSiftAggBatch {
            n: n as u16,
            col: s.vec.as_ptr(),
            masks: s.masks.as_ptr().cast(),
            mask: s.live_mask.as_ptr(),
            tag: s.tag.as_ptr(),
            raises: ptr::null(),
        };
        if !s.quals.zone.is_null() {
            let (mut lo, mut hi) = (i64::MAX, i64::MIN);
            for i in 0..(s.in_r.ncols.max(0) as usize) {
                if s.in_r.col[i].typid == TIMESTAMPTZOID {
                    source_cover_rust(s.data[i].cast(), s.valid[i], n, &mut lo, &mut hi);
                }
            }
            if lo <= hi {
                (crate::host().zone_cover)(s.quals.zone.cast(), lo, hi);
            }
        }
        let mut vf = leaf::preaggregate::AggVexprFilter::new(
            s.vctx.cast(),
            if s.has_quals {
                (&raw mut s.quals).cast()
            } else {
                ptr::null_mut()
            },
            out.cast(),
            s.mask.as_mut_ptr().cast(),
        );
        sift_pg_base::pg::error::pg_try(|eb| vf.call(eb))?;
        let mut left = vf.value0 as u16;
        if left > 0 && s.batch_vet {
            call_eb(|eb| {
                sift_r3_rs_f2agg_vet(
                    s.c.cast(),
                    s.tag.as_ptr(),
                    n,
                    s.batch_why,
                    s.mask.as_mut_ptr(),
                    &mut left,
                    &mut *eb,
                );
            })?;
        }
        (*out).mask = s.mask.as_ptr();
        Ok(left > 0)
    }
}
unsafe fn slice_granule(s: &mut CF2Src, r: &mut F2Run) -> Result<c_int, SiftError> {
    unsafe {
        let n = (VEC_LEN as i32).min(r.cur.n - r.pos);
        batch_reset(s)?;
        s.batch_why = f2agg_part_why(s.c.cast(), r.part.cast());
        let cur = r.cur;
        fill_rows(s, &cur, r.pos, n, 0, false)?;
        s.live_mask.fill(0);
        let words = (n as usize).div_ceil(64);
        sift_pg_base::guard::copy_opt(
            r.cur.live.add((r.pos as usize) / 64),
            s.live_mask.as_mut_ptr(),
            words,
        );
        if (n & 63) != 0 {
            s.live_mask[(n as usize) / 64] &= (1u64 << (n & 63)) - 1;
        }
        r.pos += n;
        Ok(n)
    }
}
unsafe fn ensure_run_gran_cx(
    s: &mut CF2Src,
    run_name: *const c_char,
    gran_name: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        if s.run_cx.is_null() {
            s.run_cx = call_eb(|eb| sift_f2agg_mcxt_create(s.cx, run_name, eb))?;
        }
        if s.gran_cx.is_null() {
            s.gran_cx = call_eb(|eb| sift_f2agg_mcxt_create(s.cx, gran_name, eb))?;
        }
        Ok(())
    }
}
unsafe fn slice_next(s: &mut CF2Src) -> Result<c_int, SiftError> {
    unsafe {
        loop {
            if s.cur_run >= s.nruns {
                s.nruns = 0;
                return Ok(0);
            }
            let r = &mut *s.runs.add(s.cur_run as usize);
            if !r.opened {
                ensure_run_gran_cx(
                    s,
                    c"sift f2 agg run".as_ptr(),
                    c"sift f2 agg granule".as_ptr(),
                )?;
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.gran_cx, eb))?;
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.run_cx, eb))?;
                run_open(s, r, s.run_cx, s.gran_cx)?;
                let _ = run_next_granule(s, r)?;
            }
            if !r.live || r.pos >= r.cur.n {
                if !r.live || !run_next_granule(s, r)? {
                    run_close(s, r)?;
                    s.cur_run += 1;
                }
                continue;
            }
            return slice_granule(s, r);
        }
    }
}
unsafe fn par_next_granule(s: &mut CF2Src) -> Result<bool, SiftError> {
    unsafe {
        let r_ptr = &raw mut s.par_run;
        ensure_run_gran_cx(
            s,
            c"sift f2 agg par run".as_ptr(),
            c"sift f2 agg par gran".as_ptr(),
        )?;
        loop {
            let mut unit = 0u32;
            let pref = morsel_next_impl(&raw mut s.par_cur, s.par, &mut unit);
            if pref.is_null() {
                run_close(s, &mut *r_ptr)?;
                return Ok(false);
            }
            let pr = &*pref;
            let e = par_part_entry(pr);
            if !s.par_have_px || s.par_px_part != pr.part_id {
                run_close(s, &mut *r_ptr)?;
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.part_cx, eb))?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.part_cx);
                let mut px = ptr::null();
                call_eb(|eb| {
                    sift_r3_rs_f2agg_pending(s.c.cast(), pr.part_id, pr.pd_head, &mut px, &mut *eb);
                })?;
                s.par_px = px;
                s.par_px_part = pr.part_id;
                s.par_have_px = true;
            }
            if (pr.hdr.flags & SIFT_PAR_PART_L0_SLAB) != 0 {
                run_close(s, &mut *r_ptr)?;
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.gran_cx, eb))?;
                {
                    let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.gran_cx);
                    s.par_e = e;
                    sift_pg_base::pg::error::pg_try(|eb| {
                        sift_r3_rs_f2agg_slab(
                            s.c.cast(),
                            &raw const s.par_e,
                            pr.l0_head,
                            s.par_px,
                            false,
                            s.leaves.as_ptr(),
                            s.nleaves,
                            &raw mut (*r_ptr).cur,
                            eb,
                        )
                    })?;
                }
                (*r_ptr).pos = 0;
                (*r_ptr).live = (*r_ptr).cur.n > 0;
                if (*r_ptr).live {
                    return Ok(true);
                }
                continue;
            }
            if !(*r_ptr).opened
                || s.par_d.part_gen != pr.desc.part_gen
                || s.par_e.part_id != pr.part_id
            {
                run_close(s, &mut *r_ptr)?;
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.run_cx, eb))?;
                s.par_e = e;
                s.par_d = *(&raw const pr.desc).cast();
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(s.run_cx);
                let mut part_out = ptr::null_mut();
                sift_pg_base::pg::error::pg_try(|eb| {
                    sift_r3_rs_f2agg_part_open(
                        s.c.cast(),
                        &raw const s.par_e,
                        &raw const s.par_d,
                        s.par_px,
                        &mut part_out,
                        eb,
                    )
                })?;
                (*r_ptr).part = part_out.cast();
                load_run_zones(s, &mut *r_ptr, s.run_cx)?;
                (*r_ptr).cx = s.gran_cx;
                (*r_ptr).opened = true;
            }
            let g = pr.g_base + unit;
            if granule_skipped(s, &*r_ptr, g) {
                s.skips.granules += 1;
                continue;
            }
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.gran_cx, eb))?;
            read_run_granule(s, &mut *r_ptr, s.gran_cx, g)?;
            (*r_ptr).pos = 0;
            (*r_ptr).live = (*r_ptr).cur.n > 0;
            if (*r_ptr).live {
                return Ok(true);
            }
        }
    }
}
fn cmp_runs(s: &CF2Src, a: c_int, b: c_int) -> bool {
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
            c = ta.cmp(&tb) as i32;
        }
        c < 0 || (c == 0 && a < b)
    }
}
unsafe fn run_live_row(s: &mut CF2Src, r: &mut F2Run) -> Result<bool, SiftError> {
    unsafe {
        loop {
            while r.live && r.pos < r.cur.n {
                let pos = r.pos as usize;
                if ((*r.cur.live.add(pos >> 6) >> (pos & 63)) & 1) != 0 {
                    return Ok(true);
                }
                r.pos += 1;
            }
            if !r.live || !run_next_granule(s, r)? {
                return Ok(false);
            }
        }
    }
}
fn heap_sift_down(s: &CF2Src, heap: &mut [c_int], mut idx: usize) {
    let len = heap.len();
    loop {
        let l = 2 * idx + 1;
        if l >= len {
            break;
        }
        let r = l + 1;
        let best = if r < len && cmp_runs(s, heap[r], heap[l]) {
            r
        } else {
            l
        };
        if cmp_runs(s, heap[best], heap[idx]) {
            heap.swap(idx, best);
            idx = best;
        } else {
            break;
        }
    }
}
unsafe fn merge_next(s: &mut CF2Src) -> Result<c_int, SiftError> {
    unsafe {
        let mut n: c_int = 0;
        batch_reset(s)?;
        s.live_mask.fill(0);
        if !s.heap_ready {
            s.nheap = 0;
            for i in 0..(s.nruns as usize) {
                let r = &mut *s.runs.add(i);
                if run_live_row(s, r)? {
                    let nh = s.nheap as usize;
                    *s.heap.add(nh) = i as i32;
                    s.nheap += 1;
                } else {
                    run_close(s, r)?;
                }
            }
            let nh = s.nheap as usize;
            let heap = crate::common::slice_from_raw_mut_opt(s.heap, nh);
            for idx in (0..(nh / 2)).rev() {
                heap_sift_down(s, heap, idx);
            }
            s.heap_ready = true;
        }
        while (n as usize) < VEC_LEN && s.nheap > 0 {
            let best_idx = *s.heap as usize;
            let best = &mut *s.runs.add(best_idx);
            let cur = best.cur;
            let pos = best.pos;
            best.pos += 1;
            fill_rows(s, &cur, pos, 1, n, true)?;
            let nu = n as usize;
            s.live_mask[nu >> 6] |= 1u64 << (nu & 63);
            n += 1;
            if !run_live_row(s, best)? {
                run_close(s, best)?;
                s.nheap -= 1;
                *s.heap = *s.heap.add(s.nheap as usize);
            }
            if s.nheap > 0 {
                heap_sift_down(
                    s,
                    crate::common::slice_from_raw_mut_opt(s.heap, s.nheap as usize),
                    0,
                );
            }
        }
        if s.nheap == 0 {
            s.nruns = 0;
            s.heap_ready = false;
        }
        Ok(n)
    }
}
unsafe fn src_batch(s: &mut CF2Src, out: *mut CSiftAggBatch) -> Result<bool, SiftError> {
    unsafe {
        if !s.par.is_null() {
            loop {
                if (!s.par_run.live || s.par_run.pos >= s.par_run.cur.n) && !par_next_granule(s)? {
                    return Ok(false);
                }
                let r_ptr = &raw mut s.par_run;
                let n = slice_granule(s, &mut *r_ptr)?;
                if batch_finish(s, n, out)? {
                    return Ok(true);
                }
            }
        }
        loop {
            if s.nruns == 0 && !partition_open(s)? {
                return Ok(false);
            }
            let n = if s.sorted && s.nruns > 1 {
                merge_next(s)?
            } else {
                slice_next(s)?
            };
            if n > 0 && batch_finish(s, n, out)? {
                return Ok(true);
            }
        }
    }
}
pub(super) unsafe extern "C" fn bridge_next_cb(
    base: *mut CSiftAggSource,
    out: *mut CSiftAggBatch,
) -> bool {
    let mut got = false;
    unsafe {
        let s = &mut *base.cast::<CF2Src>();
        let mut ctx = [0u64; 25];
        let mut meta = CF2ScanRelMeta::default();
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                call_eb(|e| sift_pg_scan_rel_meta((*s.c).index, false, &mut meta, e))?;
                (crate::host().sift_errctx_push)(ctx.as_mut_ptr().cast(), meta.relid);
                let batch_res = src_batch(s, out);
                (crate::host().sift_errctx_pop)(ctx.as_mut_ptr().cast());
                got = batch_res?;
                Ok(())
            })();
            result_to_status(eb, res)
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
    unsafe {
        let s = base.cast::<CF2Src>();
        pg_global::call(|eb| {
            sift_r3_rs_f2agg_fetch((*s).c.cast(), tag, attnos, n, values, isnull, &mut ok, eb);
            err_status(eb)
        });
    }
    ok
}
pub(super) unsafe extern "C" fn bridge_close_cb(base: *mut CSiftAggSource) {
    unsafe {
        let s = &mut *base.cast::<CF2Src>();
        pg_global::call(|eb| {
            if !s.par.is_null() {
                let r_ptr = &raw mut s.par_run;
                let _ = run_close(s, &mut *r_ptr);
            }
            sift_r3_rs_f2agg_end(s.c.cast(), eb);
            let _ = sift_host_pg_mcxt_delete(s.cx, eb);
            err_status(eb)
        });
    }
}
