use super::bridge::{
    CF2AggGran, CF2Src, CSiftVexprMaskIn, F2Run, SIFT_PAR_PART_L0_SLAB, SIFT_VET_VM, agg_in_vec_parts,
    eval_entry_meets_keys, eval_part_meets_keys, eval_slab_wanted, granule_skipped, load_run_zones, morsel_next_impl,
    par_part_entry,
};
use super::{source_cmp_rows_rust, source_fill_col_rust, source_fill_mask_rust};
use crate::common::{call_eb, host_free_ptr, result_to_status};
use crate::preagg::ord::f2_index_datum_err;
use crate::scan::fill::pg_scan::{CF2ScanRelMeta, sift_f2agg_mcxt_create, sift_pg_scan_rel_meta};
use crate::source::table_arms::{
    f2agg_part_why, sift_r3_rs_f2agg_end, sift_r3_rs_f2agg_entry_meets_time, sift_r3_rs_f2agg_fetch,
    sift_r3_rs_f2agg_granule, sift_r3_rs_f2agg_part_close, sift_r3_rs_f2agg_part_meets_time,
    sift_r3_rs_f2agg_part_open, sift_r3_rs_f2agg_pending, sift_r3_rs_f2agg_slab, sift_r3_rs_f2agg_vet,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SVEC_DATUM, SVEC_STRVIEW};
use sift_abi::heap::{heapify, sift_down};
use sift_abi::pg::{NUMERICOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_agg_exec::compat::execution_kernels::win_partsort::{CSiftAggBatch, CSiftAggSource};
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::part::prune::{SiftRsF2GranuleSpansArgs, sift_rs_f2_granule_spans};
use sift_vec::{VEC_LEN, VEC_WORDS};
crate::scan::pg_safe_fns! {
    read_run_granule(s: &mut CF2Src, r: &mut F2Run, cx: &HostMemCtx, g: u32) -> Result<(), SiftError> => {
    {
        let _old_mcxt = PgMcxtGuard::switch(cx.as_ptr());
        r.cur = sift_r3_rs_f2agg_granule(&mut *s.c, &*r.part, g, &s.leaves[..s.nleaves as usize])?;
        Ok(())
    }
    };
}
fn run_next_granule(s: &mut CF2Src, r: &mut F2Run) -> Result<bool, SiftError> {
    unsafe {
        host_mcxt_reset(r.cx)?;
        r.pos = 0;
        if r.part.is_null() {
            let prev_g = r.g;
            r.g += 1;
            if prev_g > 0 {
                r.live = false;
                return Ok(false);
            }
            let _old_mcxt = PgMcxtGuard::switch(r.cx);
            if let Some(gran) = sift_r3_rs_f2agg_slab(
                &mut *s.c,
                &*r.e,
                r.l0_head,
                ptr::null(),
                s.sorted,
                &s.leaves[..s.nleaves.max(0) as usize],
            )? {
                r.cur = gran;
            }
            r.live = r.cur.n > 0;
            return Ok(r.live);
        }
        let spans = opt_slice(r.spans.items, r.nspans.max(0) as usize);
        while let Some(&sp) = spans.get(r.span as usize) {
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
            read_run_granule(s, r, McxtRef::from_raw(r.cx), g)?;
            r.live = true;
            return Ok(true);
        }
        r.live = false;
        Ok(false)
    }
}
crate::scan::pg_safe_fns! {
    par_run_close(s: &mut CF2Src) -> Result<(), SiftError> => {
    let r_ptr = &raw mut s.par_run;
    { run_close(s, &mut *r_ptr) }
    };
}
pub(super) fn run_close(s: &CF2Src, r: &mut F2Run) -> Result<(), SiftError> {
    unsafe {
        let mut res = Ok(());
        if !r.part.is_null() {
            res = sift_r3_rs_f2agg_part_close(r.part.as_mut());
            r.part = ptr::null_mut();
        }
        if !r.spans.items.is_null() {
            let (inline_ptr, items_ptr) = ((&raw const r.spans.local) as usize, r.spans.items as usize);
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
            let cx_res = if r.cx == s.gran_cx {
                sift_pg_base::pg::mcxt::host_mcxt_reset(s.gran_cx)
            } else {
                sift_pg_base::pg::mcxt::host_mcxt_delete(r.cx)
            };
            r.cx = ptr::null_mut();
            res = res.and(cx_res);
        }
        r.live = false;
        r.opened = false;
        res
    }
}
crate::scan::pg_safe_fns! {
    run_open(s: &mut CF2Src, r: &mut F2Run, owner: &HostMemCtx, gran_cx: &HostMemCtx) -> Result<(), SiftError> => {
    {
        let _old_mcxt = PgMcxtGuard::switch(owner.as_ptr());
        if !r.d.is_null() {
            r.part = sift_r3_rs_f2agg_part_open(&mut *s.c, r.e, r.d, r.px.as_ref())?.as_ptr();
            load_run_zones(s, r, owner)?;
            let mut nsp: c_int = 0;
            let (c, rp) = (&*s.c, &*r.part);
            pg_try(|eb| {
                sift_rs_f2_granule_spans(SiftRsF2GranuleSpansArgs {
                    rel: c.index,
                    part: rp.part.cast(),
                    f: c.f.cast(),
                    ks: s.keys.as_ptr().cast(),
                    plan: s.keyplan.as_ptr().cast(),
                    out: (&raw mut r.spans).cast(),
                    cx: owner.as_ptr(),
                    n_out: &mut nsp,
                    err: eb,
                })
            })?;
            r.nspans = nsp;
        }
        r.cx = gran_cx.as_ptr();
        r.opened = true;
        Ok(())
    }
    };
}
fn partition_open(s: &mut CF2Src) -> Result<bool, SiftError> {
    unsafe {
        let Some(plan) = crate::views::PlanView::from_optional((&*s.c).plan.as_ref()) else {
            return Ok(false);
        };
        let nparts = plan.npartitions() as c_int;
        while s.pi < nparts {
            let pi = s.pi as usize;
            s.pi += 1;
            let (Some(e_ref), Some(tv_ref)) = (plan.partition(pi), plan.tail(pi)) else {
                continue;
            };
            let (e, tv) = (ptr::from_ref(e_ref), ptr::from_ref(tv_ref));
            let slab_ok = eval_slab_wanted(s, &*tv);
            let mut meets_t = false;
            if !slab_ok {
                meets_t = sift_r3_rs_f2agg_entry_meets_time(&*s.c, &*e, &*(&raw const s.win).cast())?;
            }
            if !eval_entry_meets_keys(s, &*e) || (!slab_ok && !meets_t) {
                s.skips.partitions += 1;
                continue;
            }
            host_mcxt_reset(s.part_cx)?;
            if !s.run_cx.is_null() {
                host_mcxt_reset(s.run_cx)?;
            }
            if !s.gran_cx.is_null() {
                host_mcxt_reset(s.gran_cx)?;
            }
            s.nruns = 0;
            s.heap_ready = false;
            {
                let _old_mcxt = PgMcxtGuard::switch(s.part_cx);
                let pvec = plan.parts_vec(&*(&*s.c).index, pi)?;
                let cap = pvec.len() + 1;
                s.runs = alloc_typed_in::<F2Run>(s.part_cx, cap, true)?.cast();
                s.heap = alloc_typed_in::<c_int>(s.part_cx, cap, false)?.cast();
                let descs_ptr: *mut sift_pg_base::abi::sift_types::CSiftPartDesc = if pvec.is_empty() {
                    ptr::null_mut()
                } else {
                    let p =
                        alloc_typed_in::<sift_pg_base::abi::sift_types::CSiftPartDesc>(s.part_cx, pvec.len(), false)?;
                    sift_pg_base::guard::copy_opt(pvec.as_ptr(), p, pvec.len());
                    p
                };
                let px = sift_r3_rs_f2agg_pending(&*s.c, e_ref.part_id, tv_ref.pd_head)?;
                let runs = opt_slice_mut(s.runs, cap);
                if slab_ok && let Some(r0) = runs.get_mut(s.nruns as usize) {
                    *r0 = FromZeros::new_zeroed();
                    r0.e = e;
                    r0.px = px;
                    r0.l0_head = tv_ref.l0_head;
                    s.nruns += 1;
                }
                for dj_ref in opt_slice_mut(descs_ptr, pvec.len()) {
                    let dj = ptr::from_mut(dj_ref);

                    let pm = sift_r3_rs_f2agg_part_meets_time(&*s.c, &*e, &*dj, &*(&raw const s.win).cast())?;
                    if pm && eval_part_meets_keys(s, &*dj) {
                        if let Some(rj) = runs.get_mut(s.nruns as usize) {
                            *rj = FromZeros::new_zeroed();
                            rj.e = e;
                            rj.d = dj.cast_const();
                            rj.px = px;
                            s.nruns += 1;
                        }
                    } else {
                        s.skips.parts += 1;
                    }
                }
            }
            s.cur_run = 0;
            if s.sorted && s.nruns > 1 {
                for r in opt_slice_mut(s.runs, s.nruns as usize) {
                    let rcx = call_eb(|eb| sift_f2agg_mcxt_create(s.part_cx, c"sift f2 run".as_ptr(), eb))?;
                    run_open(s, r, &*s.part_cx, &*rcx)?;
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
crate::scan::pg_safe_fns! {
    own_strings(cx: &HostMemCtx, views: &mut [CSiftStrView]) -> Result<(), SiftError> => {
    {
        for v in views {
            if v.len > 12 {
                let dst = palloc_aligned_in_checked(cx.as_ptr(), v.len as usize, 1, false)?.cast::<c_char>();

                copy_opt(v.u.ptr, dst, v.len as usize);
                v.u.ptr = dst;
            }
        }
    };
    Ok(())
    };
}
pub(super) fn fill_rows(
    s: &mut CF2Src,
    g: &CF2AggGran,
    r0: c_int,
    n: c_int,
    k0: c_int,
    own_strs: bool,
) -> Result<(), SiftError> {
    unsafe {
        let c = &*s.c;
        let schema = &*c.schema;
        let defs = schema.cols_ptr();
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            let v = g.views.add(s.leaf[i] as usize);
            let ic = &s.in_r.col[i];
            if ic.r#type == SVEC_DATUM {
                let valid_s = opt_slice_mut(s.valid[i], VEC_WORDS);
                let def = &*defs.add(s.leaf[i] as usize).cast();
                let cols = opt_slice(v, crate::preagg::ord::sift_col_def_value_lanes_rs(def).min(8));
                for j in 0..(n as usize) {
                    let datum = f2_index_datum_err(
                        def,
                        ic.typid,
                        s.typlen[i],
                        s.typbyval[i],
                        cols,
                        r0 + j as i32,
                        s.batch_cx.as_ref(),
                    )?;
                    let ok = datum.is_some();
                    let d = datum.unwrap_or(0);
                    let idx = (k0 as usize) + j;
                    if ok && let Some(w) = valid_s.get_mut(idx >> 6) {
                        *w |= 1u64 << (idx & 63);
                    }
                    ptr::write_unaligned(s.data[i].cast::<u64>().add(idx), d as u64);
                }
                continue;
            }
            let scaled = source_fill_col_rust(
                &*v,
                r0,
                n,
                k0,
                sift_pg_agg_abi::svec_typed::SvecMut::from_raw(ic.r#type, s.data[i].cast(), (k0 + n) as usize)?,
                ic.typid == NUMERICOID,
                opt_slice_mut(s.valid[i], VEC_WORDS),
                opt_slice_mut(s.nan[i], VEC_WORDS),
                &mut s.has_nan[i],
            )?;
            if !scaled {
                return Err(SiftError::invariant(
                    "a numeric read as a scaled integer holds no number outside its typmod",
                ));
            }
            if own_strs && ic.r#type == SVEC_STRVIEW {
                own_strings(
                    McxtRef::from_raw(s.batch_cx),
                    crate::common::slice_from_raw_mut_opt(
                        s.data[i].cast::<CSiftStrView>().add(k0 as usize),
                        n as usize,
                    ),
                )?;
            }
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            source_fill_mask_rust(
                &*g.views.add(s.mleaf[m] as usize),
                r0,
                n,
                k0,
                !s.in_r.mask[m].key.is_null(),
                opt_slice_mut(s.mbits[m], VEC_WORDS),
                opt_slice_mut(s.mvalid[m], VEC_WORDS),
            );
        }
        if !g.tid.is_null() {
            s.tag[k0 as usize..][..n as usize]
                .copy_from_slice(crate::common::slice_from_raw_opt(g.tid.add(r0 as usize), n as usize));
        }
        Ok(())
    }
}
crate::scan::pg_safe_fns! {
    pub(super) batch_reset(s: &mut CF2Src) -> Result<(), SiftError> => {
    {
        host_mcxt_reset(s.batch_cx)?;
        s.batch_why = SIFT_VET_VM;
        s.batch_vet = true;
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            opt_slice_mut(s.valid[i], VEC_WORDS).fill(0);
            opt_slice_mut(s.nan[i], VEC_WORDS).fill(0);
            s.has_nan[i] = false;
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            opt_slice_mut(s.mbits[m], VEC_WORDS).fill(0);
            opt_slice_mut(s.mvalid[m], VEC_WORDS).fill(0);
        }
        Ok(())
    }
    };
}
pub(super) fn batch_finish(s: &mut CF2Src, n: c_int, out: &mut CSiftAggBatch) -> Result<bool, SiftError> {
    unsafe {
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            let parts = agg_in_vec_parts(
                &s.in_r.col[i],
                sift_pg_agg_exec::CSiftVecParts {
                    data: s.data[i].cast(),
                    valid: s.valid[i],
                    nan: if s.has_nan[i] { s.nan[i] } else { ptr::null() },
                    ..Default::default()
                },
                n as u16,
                s.typlen[i],
                s.typbyval[i],
            );
            s.vec[i] = sift_pg_agg_exec::CSiftVec::from_parts(parts)?;
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            s.masks[m] = CSiftVexprMaskIn { bits: s.mbits[m], valid: s.mvalid[m] };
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
            let mut range = None;
            for i in 0..(s.in_r.ncols.max(0) as usize) {
                if s.in_r.col[i].typid == TIMESTAMPTZOID {
                    sift_f2_agg::scan::source_batch::cover_valid(
                        opt_slice(s.data[i].cast(), n as usize),
                        opt_slice(s.valid[i], VEC_WORDS),
                        &mut range,
                    );
                }
            }
            if let Some((lo, hi)) = range {
                (crate::host().zone_cover)(
                    s.quals.zone.cast::<sift_pg_agg_exec::shared::sys::root_zoneoff::ZoneOff>().as_mut(),
                    lo,
                    hi,
                );
            }
        }
        let mut vf = leaf::preaggregate::AggVexprFilter::new(
            s.vctx.cast(),
            if s.has_quals { (&raw mut s.quals).cast() } else { ptr::null_mut() },
            ptr::from_mut(out).cast(),
            s.mask.as_mut_ptr().cast(),
        );
        sift_pg_base::pg::error::pg_try(|eb| vf.call(eb))?;
        let mut left = vf.value0 as u16;
        if left > 0 && s.batch_vet {
            left = sift_r3_rs_f2agg_vet(&mut *s.c, s.tag.as_ptr(), n, s.batch_why, s.mask.as_mut_ptr())?;
        }
        out.mask = s.mask.as_ptr();
        Ok(left > 0)
    }
}
crate::scan::pg_safe_fns! {
    slice_granule(s: &mut CF2Src, r: &mut F2Run) -> Result<c_int, SiftError> => {
    {
        let n = (VEC_LEN as i32).min(r.cur.n - r.pos);
        batch_reset(s)?;
        s.batch_why = f2agg_part_why(&mut *s.c, r.part.as_ref());
        let cur = r.cur;
        fill_rows(s, &cur, r.pos, n, 0, false)?;
        s.live_mask.fill(0);
        let words = (n as usize).div_ceil(64);
        sift_pg_base::guard::copy_opt(r.cur.live.add((r.pos as usize) / 64), s.live_mask.as_mut_ptr(), words);
        if (n & 63) != 0 {
            s.live_mask[(n as usize) / 64] &= (1u64 << (n & 63)) - 1;
        }
        r.pos += n;
        Ok(n)
    }
    };
}
crate::scan::pg_safe_fns! {
    ensure_run_gran_cx(s: &mut CF2Src, run_name: &core::ffi::CStr, gran_name: &core::ffi::CStr,) -> Result<(), SiftError> => {
    {
        if s.run_cx.is_null() {
            s.run_cx = call_eb(|eb| sift_f2agg_mcxt_create(s.cx, run_name.as_ptr(), eb))?;
        }
        if s.gran_cx.is_null() {
            s.gran_cx = call_eb(|eb| sift_f2agg_mcxt_create(s.cx, gran_name.as_ptr(), eb))?;
        }
        Ok(())
    }
    };
}
crate::scan::pg_safe_fns! {
    slice_next(s: &mut CF2Src) -> Result<c_int, SiftError> => {
    {
        loop {
            let Some(r) = (s.cur_run < s.nruns)
                .then(|| opt_slice_mut(s.runs, s.nruns.max(0) as usize).get_mut(s.cur_run as usize))
                .flatten()
            else {
                s.nruns = 0;
                return Ok(0);
            };
            if !r.opened {
                ensure_run_gran_cx(s, c"sift f2 agg run", c"sift f2 agg granule")?;
                host_mcxt_reset(s.gran_cx)?;
                host_mcxt_reset(s.run_cx)?;
                run_open(s, r, &*s.run_cx, &*s.gran_cx)?;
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
    };
}
fn par_next_granule(s: &mut CF2Src) -> Result<bool, SiftError> {
    unsafe {
        ensure_run_gran_cx(s, c"sift f2 agg par run", c"sift f2 agg par gran")?;
        loop {
            let Some((pr, unit)) = morsel_next_impl(&mut s.par_cur, &*s.par) else {
                par_run_close(s)?;
                return Ok(false);
            };
            let e = par_part_entry(pr);
            if !s.par_have_px || s.par_px_part != pr.part_id {
                par_run_close(s)?;
                host_mcxt_reset(s.part_cx)?;
                let _old_mcxt = PgMcxtGuard::switch(s.part_cx);
                let px = sift_r3_rs_f2agg_pending(&*s.c, pr.part_id, pr.pd_head)?;
                s.par_px = px;
                s.par_px_part = pr.part_id;
                s.par_have_px = true;
            }
            if (pr.hdr.flags & SIFT_PAR_PART_L0_SLAB) != 0 {
                par_run_close(s)?;
                host_mcxt_reset(s.gran_cx)?;
                {
                    let _old_mcxt = PgMcxtGuard::switch(s.gran_cx);
                    s.par_e = e;
                    if let Some(gran) = sift_r3_rs_f2agg_slab(
                        &mut *s.c,
                        &s.par_e,
                        pr.l0_head,
                        s.par_px,
                        false,
                        &s.leaves[..s.nleaves.max(0) as usize],
                    )? {
                        s.par_run.cur = gran;
                    }
                }
                s.par_run.pos = 0;
                s.par_run.live = s.par_run.cur.n > 0;
                if s.par_run.live {
                    return Ok(true);
                }
                continue;
            }
            if !s.par_run.opened || s.par_d.part_gen != pr.desc.part_gen || s.par_e.part_id != pr.part_id {
                par_run_close(s)?;
                host_mcxt_reset(s.run_cx)?;
                s.par_e = e;
                s.par_d = *(&raw const pr.desc).cast();
                let _old_mcxt = PgMcxtGuard::switch(s.run_cx);
                s.par_run.part =
                    sift_r3_rs_f2agg_part_open(&mut *s.c, &raw const s.par_e, &raw const s.par_d, s.par_px.as_ref())?
                        .as_ptr();
                let r_ptr = &raw mut s.par_run;
                load_run_zones(s, &mut *r_ptr, McxtRef::from_raw(s.run_cx))?;
                s.par_run.cx = s.gran_cx;
                s.par_run.opened = true;
            }
            let g = pr.g_base + unit;
            if granule_skipped(s, &s.par_run, g) {
                s.skips.granules += 1;
                continue;
            }
            host_mcxt_reset(s.gran_cx)?;
            let r_ptr = &raw mut s.par_run;
            read_run_granule(s, &mut *r_ptr, McxtRef::from_raw(s.gran_cx), g)?;
            s.par_run.pos = 0;
            s.par_run.live = s.par_run.cur.n > 0;
            if s.par_run.live {
                return Ok(true);
            }
        }
    }
}
crate::scan::pg_safe_fns! {
    cmp_runs(s: &CF2Src, a: c_int, b: c_int) -> bool => {
    {
        let runs = opt_slice(s.runs, s.nruns.max(0) as usize);
        let (Some(ra), Some(rb)) = (runs.get(a as usize), runs.get(b as usize)) else {
            return a < b;
        };
        let f = &*(&*s.c).f;
        let mut c = source_cmp_rows_rust(
            opt_slice(ra.cur.views, f.ncols() as usize),
            ra.pos,
            opt_slice(rb.cur.views, f.ncols() as usize),
            rb.pos,
            f.key_cols(),
        );
        if c == 0 {
            let ta = opt_slice(ra.cur.tid, ra.cur.n.max(0) as usize).get(ra.pos as usize).copied().unwrap_or(0);
            let tb = opt_slice(rb.cur.tid, rb.cur.n.max(0) as usize).get(rb.pos as usize).copied().unwrap_or(0);
            c = ta.cmp(&tb) as i32;
        }
        c < 0 || (c == 0 && a < b)
    }
    };
}
crate::scan::pg_safe_fns! {
    run_live_row(s: &mut CF2Src, r: &mut F2Run) -> Result<bool, SiftError> => {
    {
        loop {
            let live = opt_slice(r.cur.live, (r.cur.n.max(0) as usize).div_ceil(64));
            while r.live && r.pos < r.cur.n {
                let pos = r.pos as usize;
                if ((live.get(pos >> 6).copied().unwrap_or(0) >> (pos & 63)) & 1) != 0 {
                    return Ok(true);
                }
                r.pos += 1;
            }
            if !r.live || !run_next_granule(s, r)? {
                return Ok(false);
            }
        }
    }
    };
}
fn merge_next(s: &mut CF2Src) -> Result<c_int, SiftError> {
    unsafe {
        let mut n: c_int = 0;
        batch_reset(s)?;
        s.live_mask.fill(0);
        if !s.heap_ready {
            s.nheap = 0;
            let nruns = s.nruns.max(0) as usize;
            let heap_buf = opt_slice_mut(s.heap, nruns);
            {
                for (i, r) in opt_slice_mut(s.runs, nruns).iter_mut().enumerate() {
                    if run_live_row(s, r)? {
                        let nh = s.nheap as usize;
                        if let Some(slot) = heap_buf.get_mut(nh) {
                            *slot = i as i32;
                        }
                        s.nheap += 1;
                    } else {
                        run_close(s, r)?;
                    }
                }
            }
            let nh = s.nheap as usize;
            let heap = &mut heap_buf[..nh];
            heapify(heap, |&a, &b| cmp_runs(s, a, b));
            s.heap_ready = true;
        }
        while (n as usize) < VEC_LEN && s.nheap > 0 {
            let heap = opt_slice_mut(s.heap, s.nheap as usize);
            let Some(&best_i) = heap.first() else {
                break;
            };
            let closed = {
                let Some(best) = opt_slice_mut(s.runs, s.nruns.max(0) as usize).get_mut(best_i as usize) else {
                    break;
                };
                let cur = best.cur;
                let pos = best.pos;
                best.pos += 1;
                fill_rows(s, &cur, pos, 1, n, true)?;
                let nu = n as usize;
                s.live_mask[nu >> 6] |= 1u64 << (nu & 63);
                n += 1;
                if !run_live_row(s, best)? {
                    run_close(s, best)?;
                    true
                } else {
                    false
                }
            };
            if closed {
                s.nheap -= 1;
                heap[0] = heap[s.nheap as usize];
            }
            sift_down(&mut heap[..s.nheap as usize], 0, |&a, &b| cmp_runs(s, a, b));
        }
        if s.nheap == 0 {
            s.nruns = 0;
            s.heap_ready = false;
        }
        Ok(n)
    }
}
crate::scan::pg_safe_fns! {
    src_batch(s: &mut CF2Src, out: &mut CSiftAggBatch) -> Result<bool, SiftError> => {
    {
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
            let n = if s.sorted && s.nruns > 1 { merge_next(s)? } else { slice_next(s)? };
            if n > 0 && batch_finish(s, n, out)? {
                return Ok(true);
            }
        }
    }
    };
}
pub(super) unsafe extern "C" fn bridge_next_cb(base: *mut CSiftAggSource, out: *mut CSiftAggBatch) -> bool {
    let mut got = false;
    unsafe {
        let s = &mut *base.cast::<CF2Src>();
        let mut ctx = [0u64; 25];
        let mut meta = CF2ScanRelMeta::default();
        pg_global::call(|eb| {
            let res = (|| -> Result<(), SiftError> {
                let c = &*s.c;
                meta = sift_pg_scan_rel_meta(c.index, false)?;
                (crate::host().sift_errctx_push)(ctx.as_mut_ptr().cast(), meta.relid);
                let batch_res = src_batch(s, &mut *out);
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
        let s = &*base.cast::<CF2Src>();
        pg_global::result(|| {
            ok = sift_r3_rs_f2agg_fetch(&mut *s.c.cast(), tag, attnos, n, values, isnull)?;
            Ok(())
        });
    }
    ok
}
pub(super) unsafe extern "C" fn bridge_close_cb(base: *mut CSiftAggSource) {
    unsafe {
        let s = &mut *base.cast::<CF2Src>();
        crate::preagg::core::host::run_pg_res((), || {
            let run = if s.par.is_null() { Ok(()) } else { par_run_close(s) };
            let ended = sift_r3_rs_f2agg_end(&mut *s.c.cast());
            let deleted = host_mcxt_delete(s.cx);
            run.and(ended.map(drop)).and(deleted)
        });
    }
}
