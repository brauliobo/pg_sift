use crate::f2::storage::abi::base::{
    CColIn, CExtent, pg_alloc, pg_free, sift_f2d_alloc_huge, sift_f2d_current_mcxt,
    sift_f2d_mcxt_delete, sift_f2d_mcxt_reset, sift_f2d_repalloc_huge,
};
use crate::f2::storage::abi::consts::{SIFT_KEY_BYTES_MAX, SIFT_TIER_COLD_L2};
use crate::f2::storage::abi::structs::{
    CSiftColRemap, CSiftCompactCut, CSiftHybClassItem, CSiftHybridCtx, CSiftHybridOutGran,
    CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftRowBuf, CSiftRows,
};
use crate::f2::storage::codec::p1::part_codecs::sift_part_codecs_free;
use crate::f2::storage::common::err_from_buf;
use crate::f2::storage::compact::corr_row::{
    CCorrRowBuf, sift_corr_row_capture_dead, sift_corr_row_diff_after_fold, sift_corr_row_init,
    sift_corr_row_snapshot_before_fold,
};
use crate::f2::storage::compact::digest::{
    sift_col_digest_rowbuf, sift_col_lineage_write_allowed, sift_hybrid_match_col_lineage,
};
use crate::f2::storage::compact::epoch::{
    SiftHybEpochs, sift_epoch_cut_splits, sift_epoch_of_row, sift_hyb_epochs_ensure,
    sift_hyb_epochs_init,
};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::exec::{
    sift_rs_hyb_classify_granules, sift_rs_hyb_mark_pass_epochs,
};
use crate::f2::storage::compact::hybrid::ops::sift_rs_hyb_match_rew_lineage;
use crate::f2::storage::compact::runner::part_io::{
    sift_compact_release_outputs_quiet, sift_compact_release_part,
};
use crate::f2::storage::compact::sink::{CSiftCompactRowFilter, sift_f2c_fold_apply};
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::granule::put::sift_range_zone_types;
use crate::f2::storage::l0::rowbuf::api::{
    sift_rowbuf_add_granule, sift_rowbuf_cluster_compact, sift_rowbuf_copy_row, sift_rowbuf_new,
};
use crate::f2::storage::l0::rowbuf::buf_granule::{sift_rowbuf_free, sift_rowbuf_rows};
use crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_drop_if;
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort;
use crate::f2::storage::root::pg_prims::{pace_pay, vac_delay_point};
use crate::host::{sift_mem_delete_release, sift_mem_release_os, sift_mem_used};
use crate::storage::compact::runner::hybrid::dict_api::{
    sift_hybrid_build_dict_plan, sift_hybrid_remap_pass_granule,
};
use crate::storage::compact::runner::hybrid::emit_api::sift_hybrid_emit_side;
use crate::storage::compact::runner::hybrid::encode_api::{
    sift_hybrid_encode_slice, sift_hybrid_row_key_bytes,
};
use crate::storage::compact::runner::hybrid::write_api::sift_hybrid_pass_freeze_gd;
use crate::storage::compact::runner::pg_try::{
    CSiftCompactDead, SIFT_MAX_PART_LEVEL, compact_filter_row_tramp, pg_try, pg_try_void,
    run_pg_call_out, sift_f2c_compact_visit, sift_f2c_interrupts_hold,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_compact::hybrid_ops::{HybridRemapStore, hybrid_remap_store_policy};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::extent::{sift_ext_append, sift_ext_vec_drain};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHybEpochItem {
    pub epoch_id: i64,
    pub rb: *mut CSiftRowBuf,
    pub has_pass: bool,
    pub has_rew: bool,
    pub cross_granule: bool,
    pub _pad: [u8; 5],
}
const _: () = assert!(size_of::<CHybEpochItem>() == 24);
pub(crate) use crate::storage::compact::runner::hybrid::init_api::hyb_class_helper_try;
use crate::storage::compact::runner::hybrid::init_api::{
    init_inputs, sift_f2c_mem_cx_allocated, sift_granule_open_part, sift_mem_allocset_create,
    sift_part_read_granule_into, sift_part_read_vers, sift_rows_granule_len,
};
use crate::storage::compact::runner::pg_try::{rowbuf_elem_cap, rowbuf_row_cap};
unsafe fn decode_rewrites(
    hx: *mut CSiftHybridCtx,
    items: *mut CSiftHybClassItem,
    total: u32,
    res: *mut CSiftCompactResult,
    he: *mut SiftHybEpochs,
) -> Result<bool, SiftError> {
    unsafe {
        let h = &mut *hx;
        let caller = sift_f2d_current_mcxt();
        let gcx =
            pg_try(move || sift_mem_allocset_create(caller, c"sift hybrid rewrite".as_ptr()))?;
        let _gcx_guard = crate::storage::compact::runner::pg_try::McxtOwnedGuard::new(gcx, false);
        let row_cap = rowbuf_row_cap();
        let elem_cap = u64::from(rowbuf_elem_cap());
        let budget = (*h.mem.cast::<CMemTracker>()).budget;
        let mut seen = 0u64;
        for i in 0..total as usize {
            let it = items.add(i);
            if !(*it).rewrite {
                continue;
            }
            seen += 1;
            if (seen & 3) == 0 && sift_mem_used(h.mem.cast()) >= (budget * 3) / 4 {
                return Ok(false);
            }
            vac_delay_point()?;
            pace_pay()?;
            let ok_gran = pg_try(move || {
                let h = &mut *hx;
                let it = &mut *items.add(i);
                let inp = &*h.in_parts.add(usize::from(it.p));
                let gd = &*inp.dir.add(it.g as usize);
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                let mut eb = sift_abi::SiftErrBuf::default();
                let rec =
                    sift_f2d_alloc_huge(ptr::null_mut(), gd.data_len as usize, false, &mut eb)
                        .cast::<c_char>();
                sift_part_read_granule_into(h.rel, inp.part, it.g, ptr::null(), gd, rec);
                let v = sift_granule_open_part(h.rel, inp.part, rec, gd.data_len, gd);
                let vers = sift_part_read_vers(h.rel, inp.part, inp.dir, it.g);
                let one = sift_rowbuf_new(h.spec.cast()).cast::<CSiftRowBuf>();
                sift_rowbuf_add_granule(
                    one.cast(),
                    (&raw const v),
                    vers.cast(),
                    h.spec.cast(),
                    ptr::null(),
                );
                drop(_mcxt);
                if !h.draft.is_null() && inp.d.level > 0 && sift_col_lineage_write_allowed(h.rel) {
                    it.src_nrows = (*one).n as u32;
                    it.src_col_digests =
                        sift_col_digest_rowbuf(h.rel, one.cast(), h.spec.cast()).cast();
                }
                let settled_ptr = inp.dead.settled.cast::<*const u64>();
                sift_corr_row_capture_dead(
                    h.corr_buf.cast(),
                    one.cast(),
                    inp.d.part_gen,
                    it.g,
                    0,
                    settled_ptr,
                );
                let csnap = sift_corr_row_snapshot_before_fold(
                    h.corr_buf.cast(),
                    one.cast(),
                    inp.d.part_gen,
                    it.g,
                    h.fold,
                );
                if !h.fold.is_null() {
                    let fr_ptr: *mut *mut CExtent = (&raw mut h.fold_release).cast();
                    sift_f2c_fold_apply(
                        h.fold,
                        inp.d.part_gen,
                        it.g,
                        0,
                        one,
                        fr_ptr,
                        &mut h.nfold_release,
                    );
                }
                sift_corr_row_diff_after_fold(
                    h.corr_buf.cast(),
                    csnap,
                    one.cast(),
                    inp.d.part_gen,
                    it.g,
                    0,
                    settled_ptr,
                );
                let mut rf = CSiftCompactRowFilter {
                    dead: inp.dead.settled,
                    settled: ptr::null_mut(),
                    part_gen: 0,
                    granule: it.g,
                    row0: 0,
                    hc: h.hc,
                    res,
                    rel: h.rel,
                    wide: (&raw mut h.wide).cast(),
                    fold_buf: ptr::null_mut(),
                    keep_dead: false,
                    _pad: [0; 7],
                };
                let _ = sift_rowbuf_drop_if(
                    one.cast(),
                    Some(compact_filter_row_tramp),
                    (&raw mut rf).cast(),
                );
                it.live_rows = (*one).n as u32;
                it.rows_in_epoch = true;
                for r in 0..(*one).n {
                    let ep = if h.split {
                        sift_epoch_of_row(h.cut.cast(), h.spec.cast(), one.cast(), r)
                    } else {
                        0
                    };
                    let eidx = sift_hyb_epochs_ensure(he, ep) as usize;
                    it.rows_in_epoch &= ep == it.epoch_id;
                    let item = &mut *(*he).items.cast::<CHybEpochItem>().add(eidx);
                    if item.rb.is_null() {
                        item.rb = sift_rowbuf_new(h.spec.cast()).cast();
                    }
                    item.has_rew = true;
                    let dst = &mut *item.rb;
                    let mut over = dst.n >= row_cap || dst.mem_bytes as usize >= budget / 2;
                    let mut gi = 0isize;
                    while !over && gi < isize::from(dst.ngroups) {
                        let gcol = *dst.groups.offset(gi) as usize;
                        let est = *(*one).estart.add(gcol);
                        let add = (*est.add((r + 1) as usize)) - (*est.add(r as usize));
                        over = u64::from(*dst.nelem.add(gcol)) + u64::from(add) > elem_cap;
                        gi += 1;
                    }
                    if over {
                        sift_rowbuf_free(one.cast());
                        return false;
                    }
                    sift_rowbuf_copy_row(
                        item.rb.cast(),
                        one.cast(),
                        r,
                        *(*one).xmin.add(r as usize),
                        *(*one).cmin.add(r as usize),
                        0,
                    );
                }
                sift_rowbuf_free(one.cast());
                sift_f2d_mcxt_reset(gcx);
                true
            })?;
            if !ok_gran {
                return Ok(false);
            }
        }
        drop(_gcx_guard);
        if sift_mem_used(h.mem.cast()) >= (budget * 3) / 4 {
            return Ok(false);
        }
        pg_try_void(move || {
            let h = &*hx;
            let items_ep = (*he).items.cast::<CHybEpochItem>();
            for e in 0..(*he).nbuckets.max(0) as usize {
                let it = &mut *items_ep.add(e);
                if !it.rb.is_null() && (*it.rb).n > 0 {
                    let _ = sift_rowbuf_sort(it.rb.cast(), h.spec.cast());
                    let _ = sift_rowbuf_cluster_compact(
                        it.rb.cast(),
                        h.spec.cast(),
                        SIFT_TIER_COLD_L2,
                        ptr::null(),
                        &mut it.cross_granule,
                    );
                }
            }
        })?;
        Ok(true)
    }
}
unsafe fn close_hybrid_spill(hx: *mut CSiftHybridCtx) {
    unsafe {
        let f = (*hx).spill_file;
        if !f.is_null() {
            (*hx).spill_file = ptr::null_mut();
            (*hx).spill_pos = 0;
            sift_pg_base::c::sift_host_buffile_close(f);
        }
    }
}

unsafe fn grow_out_grans(
    out: *mut CSiftHybridOutGran,
    cap: &mut u32,
    ng: u32,
) -> *mut CSiftHybridOutGran {
    if ng < *cap {
        return out;
    }
    *cap *= 2;
    let mut eb = sift_abi::SiftErrBuf::default();
    unsafe {
        sift_f2d_repalloc_huge(
            out.cast(),
            (*cap as usize) * size_of::<CSiftHybridOutGran>(),
            &mut eb,
        )
        .cast()
    }
}

unsafe fn emit_rew_range(
    hx: *mut CSiftHybridCtx,
    rb: *mut CSiftRowBuf,
    rows: &mut CSiftRows,
    rpos: &mut c_int,
    rto: c_int,
    epoch_id: i64,
    out: &mut *mut CSiftHybridOutGran,
    cap: &mut u32,
    ng: &mut u32,
) {
    unsafe {
        while *rpos < rto {
            (*rows).nrows = rto;
            let step = sift_rows_granule_len(rows, *rpos);
            *out = grow_out_grans(*out, cap, *ng);
            sift_hybrid_encode_slice(
                hx,
                rb,
                *rpos,
                *rpos + step,
                epoch_id,
                (*out).add(*ng as usize),
            );
            *ng += 1;
            *rpos += step;
        }
    }
}

unsafe fn interleave_side(
    hx: *mut CSiftHybridCtx,
    items: *const CSiftHybClassItem,
    total: u32,
    rb: *mut CSiftRowBuf,
    epoch_id: i64,
    cross_granule: bool,
    res: *mut CSiftCompactResult,
    ng_out: &mut u32,
) -> Result<*mut CSiftHybridOutGran, SiftError> {
    unsafe {
        sift_f2c_compact_visit(43);
        let h = &*hx;
        let kb = usize::from(h.km_spec_key_bytes);
        let (out, ng) = pg_try(move || {
            let h = &*hx;
            let mut cap = 64u32;
            let mut ng = 0u32;
            let mut eb = sift_abi::SiftErrBuf::default();
            let mut out = sift_f2d_alloc_huge(
                ptr::null_mut(),
                (cap as usize) * size_of::<CSiftHybridOutGran>(),
                false,
                &mut eb,
            )
            .cast::<CSiftHybridOutGran>();
            let rn = if !rb.is_null() { (*rb).n } else { 0 };
            let mut rpos = 0;
            let cols = if !rb.is_null() && rn > 0 {
                pg_alloc(
                    ptr::null_mut(),
                    ((*h.spec).ncols.max(1) as usize) * size_of::<CColIn>(),
                    false,
                )
                .cast::<CColIn>()
            } else {
                ptr::null_mut()
            };
            let mut rows: CSiftRows = FromZeros::new_zeroed();
            if !cols.is_null() {
                let r_tmp = sift_rowbuf_rows(rb.cast(), cols, h.spec.cast());
                sift_pg_base::guard::copy_opt(
                    (&raw const r_tmp).cast::<u8>(),
                    (&raw mut rows).cast::<u8>(),
                    size_of::<CSiftRows>(),
                );
            }
            let mut rk = [0u8; SIFT_KEY_BYTES_MAX];
            for it in opt_slice(items, total as usize) {
                if it.rewrite || it.epoch_id != epoch_id {
                    continue;
                }
                while rn > rpos {
                    sift_hybrid_row_key_bytes(hx, rb, rpos, rk.as_mut_ptr(), ptr::null_mut());
                    if &rk[..kb] >= &it.lo[..kb] {
                        break;
                    }
                    let mut rto = rpos + 1;
                    for j in (rpos + 1)..rn {
                        sift_hybrid_row_key_bytes(hx, rb, j, rk.as_mut_ptr(), ptr::null_mut());
                        if &rk[..kb] >= &it.lo[..kb] {
                            break;
                        }
                        rto = j + 1;
                    }
                    emit_rew_range(
                        hx, rb, &mut rows, &mut rpos, rto, epoch_id, &mut out, &mut cap, &mut ng,
                    );
                }
                out = grow_out_grans(out, &mut cap, ng);
                let inp = &*h.in_parts.add(usize::from(it.p));
                let og = &mut *out.add(ng as usize);
                ng += 1;
                *og = FromZeros::new_zeroed();
                og.is_pass = true;
                og.src_part = it.p;
                og.src_g = it.g;
                og.epoch_id = epoch_id;
                og.gd = *inp.dir.add(it.g as usize);
                sift_hybrid_pass_freeze_gd(&*hx, &mut og.gd, res);
                let tix_src = inp.tix.cast::<u8>().add((it.g as usize) * 24);
                sift_pg_base::guard::copy_opt(tix_src, (&raw mut og.tix).cast::<u8>(), 24);
                og.key_lo[..kb].copy_from_slice(&it.lo[..kb]);
                og.key_hi[..kb].copy_from_slice(&it.hi[..kb]);
                let (has_mem, mem_used, budget) = if !h.mem.is_null() {
                    (
                        true,
                        sift_mem_used(h.mem.cast()),
                        (*h.mem.cast::<CMemTracker>()).budget,
                    )
                } else {
                    (false, 0, 0)
                };
                let store = hybrid_remap_store_policy(has_mem, mem_used, budget);
                let mut tmp_rec: *mut c_char = ptr::null_mut();
                let rec_out = match store {
                    HybridRemapStore::CacheInMem => &raw mut og.rec,
                    HybridRemapStore::SpillToFile => &raw mut tmp_rec,
                };
                og.remapped = sift_hybrid_remap_pass_granule(
                    hx,
                    c_int::from(it.p),
                    it.g,
                    &mut og.gd,
                    &mut og.tid_end,
                    rec_out,
                    res,
                );
                if og.remapped && store == HybridRemapStore::SpillToFile && !tmp_rec.is_null() {
                    if (*hx).spill_file.is_null() {
                        (*hx).spill_file = sift_pg_base::pg::server::BufFileCreateTemp(false);
                        (*hx).spill_pos = 0;
                    }
                    let off = (*hx).spill_pos;
                    let data_len = og.gd.data_len as usize;
                    if data_len > 0 {
                        sift_pg_base::pg::server::BufFileWrite(
                            (*hx).spill_file,
                            tmp_rec.cast(),
                            data_len,
                        );
                    }
                    (*hx).spill_pos = off + u64::from(og.gd.data_len);
                    og.spilled = true;
                    og.spill_off = off;
                    pg_free(tmp_rec);
                }
                if !og.remapped {
                    og.tid_end = *inp.tid_end.add(it.g as usize);
                }
                (*res).rows_in += u64::from(og.gd.nrows);
                (*res).granules_copied += 1;
            }
            emit_rew_range(
                hx, rb, &mut rows, &mut rpos, rn, epoch_id, &mut out, &mut cap, &mut ng,
            );
            if !cols.is_null() {
                pg_free(cols);
            }
            (out, ng)
        })?;
        sift_f2c_compact_visit(44);
        sift_rs_hyb_match_rew_lineage(
            opt_slice(items, total as usize),
            epoch_id,
            kb as u8,
            opt_slice_mut(out, ng as usize),
            (*res).aborted_dropped,
            cross_granule,
        )?;
        if !h.draft.is_null() && sift_col_lineage_write_allowed(h.rel) {
            pg_try_void(move || {
                sift_hybrid_match_col_lineage(
                    hx.cast(),
                    items.cast(),
                    total,
                    epoch_id,
                    out.cast(),
                    ng,
                );
            })?;
        }
        *ng_out = ng;
        Ok(out)
    }
}

pub unsafe fn sift_compact_hybrid_write(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    at: *const *const CSiftPartDesc,
    parts_in: *const *mut CSiftPart,
    remaps: *const *const CSiftColRemap,
    deads: *const CSiftCompactDead,
    ngens: c_int,
    spec: *const CSiftPartSpec,
    cut: *const CSiftCompactCut,
    bounds_hold: bool,
    hc: *mut c_void,
    slack: u64,
    mem: *mut CMemTracker,
    fold: *mut c_void,
    derived: *mut c_void,
    copy_only: bool,
    draft: *mut CSiftTransformDraft,
    res: *mut CSiftCompactResult,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    out: *mut *mut CSiftPartDesc,
    nout: *mut c_int,
) -> bool {
    unsafe {
        run_pg_call_out(rel, false, || {
            let split = sift_epoch_cut_splits(cut.cast(), spec.cast());
            if ngens < 1 || (*spec).nsort == 0 || (split && !bounds_hold) {
                return Ok(false);
            }
            let mut max_lvl = 0u8;
            for i in 0..ngens as usize {
                if !remaps.is_null() && !(*remaps.add(i)).is_null() {
                    return Ok(false);
                }
                max_lvl = max_lvl.max((**at.add(i)).level);
            }
            if max_lvl + 1 < SIFT_MAX_PART_LEVEL as u8 {
                return Ok(false);
            }
            let old = sift_f2d_current_mcxt();
            let hcx =
                pg_try(move || sift_mem_allocset_create(old, c"sift compact hybrid".as_ptr()))?;
            let mut hcx_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(hcx));
            let mut hx = Box::new(<CSiftHybridCtx as FromZeros>::new_zeroed());
            hx.rel = rel;
            hx.part_id = part_id;
            hx.spec = spec;
            hx.cut = cut;
            hx.split = split;
            hx.bounds_hold = bounds_hold;
            hx.hc = hc;
            hx.mem = mem.cast();
            hx.slack = slack;
            hx.ngens = ngens;
            hx.fold = fold;
            hx.derived = derived;
            hx.draft = draft.cast();
            let hx_ptr: *mut CSiftHybridCtx = &mut *hx;
            let mut cleanup_hcx = |he_opt: Option<&SiftHybEpochs>| {
                if let Some(he) = he_opt {
                    let ep_items = he.items.cast::<CHybEpochItem>();
                    for e in 0..he.nbuckets.max(0) as usize {
                        let rb = (*ep_items.add(e)).rb;
                        if !rb.is_null() {
                            sift_rowbuf_free(rb.cast());
                        }
                    }
                }
                hcx_mcxt.take();
                sift_mem_delete_release(hcx);
            };
            let init_ok = match init_inputs(hx_ptr, at, parts_in, deads) {
                Ok(ok) => ok,
                Err(e) => {
                    cleanup_hcx(None);
                    return Err(e);
                }
            };
            if !init_ok {
                cleanup_hcx(None);
                return Ok(false);
            }
            let mut items = ptr::null_mut();
            let (mut total_g, mut n_pass) = (0u32, 0u32);
            let mut eb = sift_abi::SiftErrBuf::default();
            let kb = (*hx_ptr).km_spec_key_bytes;
            let st = crate::guard::run_ffi(&mut eb, || {
                sift_rs_hyb_classify_granules(
                    hx_ptr.cast(),
                    rel,
                    opt_slice((*hx_ptr).in_parts, ngens.max(0) as usize),
                    ngens,
                    (*hx_ptr).dp.dominant,
                    spec,
                    hc,
                    kb,
                    (*hx_ptr).has_tstride,
                    !fold.is_null(),
                    &mut items,
                    &mut total_g,
                    &mut n_pass,
                )
            });
            if st != sift_abi::SiftStatus::Ok {
                cleanup_hcx(None);
                return Err(err_from_buf(st, &eb));
            }
            if n_pass == 0 || (copy_only && n_pass != total_g) {
                cleanup_hcx(None);
                return Ok(false);
            }
            let part_has_pass =
                pg_alloc(ptr::null_mut(), ngens.max(1) as usize, true).cast::<bool>();
            let mut he: SiftHybEpochs = FromZeros::new_zeroed();
            sift_hyb_epochs_init(&mut he);
            let mut dom_has_pass = false;
            let st = crate::guard::run_ffi(&mut eb, || {
                sift_rs_hyb_mark_pass_epochs(
                    opt_slice(items, total_g as usize),
                    (*hx_ptr).dp.dominant,
                    (&raw mut he).cast(),
                    opt_slice_mut(part_has_pass, ngens.max(0) as usize),
                    &mut dom_has_pass,
                )
            });
            if st != sift_abi::SiftStatus::Ok {
                cleanup_hcx(Some(&he));
                return Err(err_from_buf(st, &eb));
            }
            let rtypes = pg_try(move || {
                let tmp_rb = sift_rowbuf_new(spec.cast());
                let tmp_c = pg_alloc(
                    ptr::null_mut(),
                    ((*spec).ncols.max(1) as usize) * size_of::<CColIn>(),
                    false,
                )
                .cast::<CColIn>();
                let tmp_r = sift_rowbuf_rows(tmp_rb, tmp_c, spec.cast());
                let rt = sift_range_zone_types(rel, (&raw const tmp_r).cast());
                sift_rowbuf_free(tmp_rb);
                pg_free(tmp_c);
                rt
            });
            match rtypes {
                Ok(rt) => (*hx_ptr).range_types = rt,
                Err(e) => {
                    cleanup_hcx(Some(&he));
                    return Err(e);
                }
            }
            let mut corr_buf: CCorrRowBuf = FromZeros::new_zeroed();
            let corr_ptr = &raw mut corr_buf;
            if let Err(e) = pg_try_void(move || sift_corr_row_init(corr_ptr, rel.cast(), hcx)) {
                cleanup_hcx(Some(&he));
                return Err(e);
            }
            (*hx_ptr).corr_buf = corr_ptr.cast();
            let mut hres = CSiftCompactResult {
                nparts_in: (*res).nparts_in,
                ..Default::default()
            };
            let rew_ok = match decode_rewrites(hx_ptr, items, total_g, &mut hres, &mut he) {
                Ok(ok) => ok,
                Err(e) => {
                    cleanup_hcx(Some(&he));
                    return Err(e);
                }
            };
            if !rew_ok {
                cleanup_hcx(Some(&he));
                return Ok(false);
            }
            let he_ptr = &raw const he;
            let dict_ok = match pg_try(move || {
                sift_hybrid_build_dict_plan(hx_ptr, he_ptr.cast(), dom_has_pass, part_has_pass)
            }) {
                Ok(ok) => ok,
                Err(e) => {
                    cleanup_hcx(Some(&he));
                    return Err(e);
                }
            };
            if !dict_ok {
                cleanup_hcx(Some(&he));
                return Ok(false);
            }
            (*hx_ptr).out_cx = old;
            (*hx_ptr).single_out = he.nbuckets == 1;
            (*hx_ptr).out_cap = he.nbuckets.max(1) * 4;
            let mut made_parts = pg_alloc(
                old,
                ((*hx_ptr).out_cap as usize) * size_of::<CSiftPartDesc>(),
                false,
            )
            .cast::<CSiftPartDesc>();
            let mut made_n: c_int = 0;
            let emit_res: Result<(), SiftError> = (|| {
                let ep_items = he.items.cast::<CHybEpochItem>();
                for e in 0..he.nbuckets.max(0) as usize {
                    let it = &mut *ep_items.add(e);
                    let mut ng_s = 0u32;
                    let grans = interleave_side(
                        hx_ptr,
                        items,
                        total_g,
                        it.rb,
                        it.epoch_id,
                        it.cross_granule,
                        &mut hres,
                        &mut ng_s,
                    )?;
                    if !it.rb.is_null() {
                        let rb_bytes = (*it.rb).mem_bytes as usize;
                        sift_rowbuf_free(it.rb.cast());
                        it.rb = ptr::null_mut();
                        sift_mem_release_os(rb_bytes);
                    }
                    if ng_s > 0 {
                        let ep_id = it.epoch_id;
                        let hres_ptr = &raw mut hres;
                        let mp_ptr = &raw mut made_parts;
                        let mn_ptr = &raw mut made_n;
                        pg_try_void(move || {
                            sift_hybrid_emit_side(
                                hx_ptr, grans, ng_s, ep_id, hres_ptr, mp_ptr, mn_ptr,
                            );
                        })?;
                    }
                    close_hybrid_spill(hx_ptr);
                }
                Ok(())
            })();
            close_hybrid_spill(hx_ptr);
            if let Err(err) = emit_res {
                hcx_mcxt.take();
                sift_f2c_interrupts_hold(true);
                sift_compact_release_outputs_quiet(rel, part_id, made_parts.cast(), made_n);
                sift_f2c_interrupts_hold(false);
                sift_mem_delete_release(hcx);
                return Err(err);
            }
            for i in 0..ngens as usize {
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(old);
                let part = (*(*hx_ptr).in_parts.add(i)).part;
                pg_try_void(move || sift_compact_release_part(part, rel_ext, nrel))?;
                hres.stripped = hres.stripped.max((*deads.add(i)).stripped);
            }
            sift_ext_vec_drain((&raw mut (*hx_ptr).wide).cast(), rel_ext.cast(), nrel);
            sift_ext_append(
                rel_ext.cast(),
                nrel,
                (*hx_ptr).fold_release.cast(),
                (*hx_ptr).nfold_release,
            );
            if !(*hx_ptr).dp.codecs.is_null() {
                sift_part_codecs_free((*hx_ptr).dp.codecs.cast());
            }
            let freed = sift_f2c_mem_cx_allocated(hcx, true);
            hcx_mcxt.take();
            sift_f2d_mcxt_delete(hcx);
            sift_mem_release_os(freed);
            *res = hres;
            *out = made_parts;
            *nout = made_n;
            Ok(true)
        })
    }
}
