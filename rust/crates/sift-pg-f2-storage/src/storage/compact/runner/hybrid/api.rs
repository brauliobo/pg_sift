use crate::f2::storage::abi::base::{
    CColIn, pg_free, sift_f2d_alloc_huge, sift_f2d_current_mcxt, sift_f2d_mcxt_delete, sift_f2d_mcxt_reset,
    sift_f2d_repalloc_huge,
};
use crate::f2::storage::abi::consts::{SIFT_KEY_BYTES_MAX, SIFT_TIER_COLD_L2};
use crate::f2::storage::abi::structs::{
    CSiftCompactCut, CSiftHybridCtx, CSiftHybridOutGran, CSiftPartSpec, CSiftRowBuf, CSiftRows,
};
use sift_pg_base::pg::mem::alloc_typed;

use crate::f2::storage::compact::corr_row::{CorrRows, capture_before_fold, sift_corr_row_diff_after_fold};
use crate::f2::storage::compact::digest::{
    sift_col_digest_rowbuf, sift_col_lineage_write_allowed, sift_hybrid_match_col_lineage,
};
use crate::f2::storage::compact::epoch::{RowEpochs, cut_splits};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::fold_rows::fold_rows;
use crate::f2::storage::compact::hybrid::dict::{HybridDicts, HybridEpochs};
use crate::f2::storage::compact::hybrid::exec::{classify_granules, mark_copied};
use crate::f2::storage::compact::hybrid::ops::sift_rs_hyb_match_rew_lineage;
use crate::f2::storage::compact::runner::part_io::sift_compact_release_outputs_quiet;
use crate::f2::storage::compact::sink::CompactRowFilter;
use crate::f2::storage::compact::walk::sift_compact_filter_row;
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::l0::rowbuf::api::{sift_rowbuf_cluster_compact, sift_rowbuf_copy_row};
use crate::f2::storage::l0::rowbuf::buf_granule::RowBufGuard;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_r3_rowbuf_add_granule_ex;
use crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_drop_if;
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort;
use crate::f2::storage::root::pg_prims::{pace_pay, vac_delay_point};
use crate::storage::abi::granule::sift_f2d_gran_range_zone_types;
use crate::storage::compact::CompactFold;
use crate::storage::compact::hybrid::dict::sift_hybrid_build_dict_plan;
use crate::storage::compact::hybrid::exec::sift_hybrid_remap_pass_granule;
use crate::storage::compact::runner::hybrid::emit_api::sift_hybrid_emit_side;
use crate::storage::compact::runner::hybrid::encode_api::{sift_hybrid_encode_slice, sift_hybrid_row_key_bytes};
use crate::storage::compact::runner::hybrid::init_api::{
    init_inputs, read_granule, sift_f2c_mem_cx_allocated, sift_granule_open_part, sift_mem_allocset_create,
    sift_part_read_vers,
};
use crate::storage::compact::runner::hybrid::write_api::sift_hybrid_pass_freeze_gd;
use crate::storage::compact::runner::pg_try::{
    SIFT_MAX_PART_LEVEL, pg_try, pg_try_void, run_pg_call_out, sift_f2c_compact_visit,
};
use crate::storage::compact::runner::pg_try::{rowbuf_elem_cap, rowbuf_row_cap};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_f2_compact::hybrid::HybClassItem;
use sift_f2_compact::hybrid_ops::{HybridRemapStore, hybrid_remap_store_policy};
use sift_f2_wire::key_marks::SiftKeySpec;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgSlice;
use sift_pg_base::pg::xact;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::extent::SiftExtVec;
fn decode_rewrites(
    h: &mut CSiftHybridCtx<'_>,
    items: &mut [HybClassItem],
    res: &mut CSiftCompactResult,
    epochs: &mut HybridEpochs,
) -> Result<bool, SiftError> {
    unsafe {
        let caller = sift_f2d_current_mcxt();
        let gcx = pg_try(move || {
            sift_mem_allocset_create(sift_pg_base::pg::context(caller), c"sift hybrid rewrite").as_ptr()
        })?;
        let _gcx_guard = sift_pg_base::pg::PgMemCtx::from_owned(gcx);
        let row_cap = rowbuf_row_cap();
        let elem_cap = u64::from(rowbuf_elem_cap());
        let budget = h.mem.budget;
        let mut seen = 0u64;
        for it in items {
            if !it.rewrite {
                continue;
            }
            seen += 1;
            if (seen & 3) == 0
                && (crate::host::bindings().crt.sift_mem_used)(h.mem).saturating_add(h.corr_buf.mem_bytes())
                    >= (budget * 3) / 4
            {
                return Ok(false);
            }
            vac_delay_point()?;
            pace_pay()?;
            let mut one = {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                RowBufGuard::new(h.spec, c"sift row buffer")?
            };
            let rb = ptr::from_mut(&mut *one);
            let inp = &h.in_parts[usize::from(it.part_idx)];
            let mut csnap = None;
            let dead = if inp.dead.settled.is_null() {
                &[]
            } else {
                opt_slice(
                    *inp.dead.settled.add(it.granule as usize),
                    usize::from(inp.dir[it.granule as usize].nrows).div_ceil(64),
                )
            };
            pg_try_void(|| {
                let gd = &inp.dir[it.granule as usize];
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
                let rec = sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
                    Ok(read_granule(h.rel, inp.part, it.granule, gd)?.leak())
                });
                let v = sift_granule_open_part(h.rel, inp.part.open().raw().as_ref(), rec, gd);
                let vers = sift_part_read_vers(
                    h.rel.as_ptr(),
                    inp.part.open().raw().as_ptr().cast(),
                    inp.dir.as_ptr().cast(),
                    it.granule,
                );
                let nrows = i32::from((*v.hdr).nrows);
                sift_pg_base::pg::frame::global::result(|| {
                    sift_r3_rowbuf_add_granule_ex(
                        &mut *rb,
                        &v,
                        sift_pg_base::guard::opt_slice(vers.cast(), nrows as usize),
                        &*core::ptr::from_ref(h.spec).cast(),
                        &[],
                        None,
                        0,
                        nrows,
                        None,
                    )
                });
                drop(_mcxt);
                if h.has_draft && inp.d.level > 0 && sift_col_lineage_write_allowed(h.rel) {
                    it.src_nrows = (&*rb).n as u32;
                    sift_pg_base::pg::frame::global::result(|| {
                        it.src_col_digests = sift_col_digest_rowbuf(h.rel, &mut *rb, h.spec)?;
                        Ok(())
                    });
                }
                csnap = capture_before_fold(&mut h.corr_buf, &*rb, inp.d.part_gen, it.granule, 0, dead, h.fold);
            })?;
            let of_granule = (inp.d.part_gen, it.granule, 0);
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gcx);
            let mut rows = fold_rows(h.fold, of_granule, one, h.spec, &mut h.fold_release)?;
            drop(_mcxt);
            let one = ptr::from_mut(&mut *rows);
            sift_corr_row_diff_after_fold(&mut h.corr_buf, csnap.as_ref(), &*one, inp.d.part_gen, it.granule, 0, dead);
            let ok_gran = pg_try(|| {
                let mut rf = CompactRowFilter {
                    dead,
                    settled: None,
                    part_gen: 0,
                    granule: it.granule,
                    row0: 0,
                    hc: h.hc,
                    res,
                    rel: h.rel,
                    wide: &mut h.wide,
                    fold_buf: None,
                    keep_dead: false,
                };
                sift_rowbuf_drop_if(&mut *one, |rows, r| sift_compact_filter_row(rows, r, &mut rf));
                let one_ref = &*one;
                it.live_rows = one_ref.n as u32;
                it.rows_in_epoch = true;
                let row_epochs = RowEpochs::new(h.cut, h.spec, one_ref);
                for r in 0..one_ref.n {
                    let ep = if h.split { row_epochs.of(r as usize) } else { 0 };
                    it.rows_in_epoch &= ep == it.epoch_id;
                    let item = epochs.ensure(ep);
                    let dst = item.rows.get_or_insert_with(|| {
                        sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
                            Ok(RowBufGuard::new(h.spec, c"sift row buffer")?)
                        })
                    });
                    let mut over = dst.n >= row_cap || dst.mem_bytes as usize >= budget / 2;
                    let (nc, nr) = (dst.ncols.max(0) as usize, one_ref.n.max(0) as usize);
                    let estarts = opt_slice(one_ref.estart, nc);
                    let nelems = opt_slice(dst.nelem, nc);
                    for &gcol_i16 in opt_slice(dst.groups, dst.ngroups.max(0) as usize) {
                        if over {
                            break;
                        }
                        let gcol = gcol_i16 as usize;
                        let est = opt_slice(estarts[gcol], nr + 1);
                        let add = est[(r + 1) as usize] - est[r as usize];
                        over = u64::from(nelems[gcol]) + u64::from(add) > elem_cap;
                    }
                    if over {
                        return false;
                    }
                    sift_rowbuf_copy_row(dst, one_ref, r, one_ref.xmins()[r as usize], one_ref.cmins()[r as usize], 0);
                }
                true
            })?;
            drop(rows);
            sift_f2d_mcxt_reset(gcx);
            if !ok_gran {
                return Ok(false);
            }
        }
        drop(_gcx_guard);
        if (crate::host::bindings().crt.sift_mem_used)(h.mem).saturating_add(h.corr_buf.mem_bytes()) >= (budget * 3) / 4
        {
            return Ok(false);
        }
        pg_try_void(|| {
            for (_, it) in epochs.iter_mut() {
                if let Some(rows) = it.rows.as_deref_mut()
                    && rows.n > 0
                {
                    let _ = sift_rowbuf_sort(ptr::from_mut(rows).cast(), core::ptr::from_ref(h.spec).cast());
                    let _ = sift_rowbuf_cluster_compact(
                        rows,
                        &*core::ptr::from_ref(h.spec).cast(),
                        SIFT_TIER_COLD_L2,
                        None,
                        Some(&mut it.cross_granule),
                    );
                }
            }
        })?;
        Ok(true)
    }
}
fn close_hybrid_spill(hx: &mut CSiftHybridCtx<'_>) {
    let f = hx.spill_file;
    if !f.is_null() {
        hx.spill_file = ptr::null_mut();
        hx.spill_pos = 0;
        sift_pg_base::c::buffile_close_file(ptr::NonNull::new(f));
    }
}

fn emit_rew_range(
    hx: &CSiftHybridCtx<'_>,
    rb: &mut CSiftRowBuf,
    rows: &mut CSiftRows,
    rpos: &mut c_int,
    rto: c_int,
    epoch_id: i64,
    push: &mut impl FnMut(CSiftHybridOutGran),
) {
    unsafe {
        while *rpos < rto {
            (*rows).nrows = rto;
            let step = sift_pg_base::pg::frame::global::result_out(0, |out| {
                *out =
                    crate::storage::granule::part::write::rows_granule_len_impl(&*ptr::from_mut(rows).cast(), *rpos)?;
                Ok(())
            });
            push(sift_hybrid_encode_slice(hx, &mut *rb, *rpos, *rpos + step, epoch_id));
            *rpos += step;
        }
    }
}

fn interleave_side<'a>(
    hx: &mut CSiftHybridCtx<'_>,
    items: &[HybClassItem],
    mut rb: Option<&mut CSiftRowBuf>,
    epoch_id: i64,
    cross_granule: bool,
    res: &mut CSiftCompactResult,
    cx: &'a sift_abi::HostMemCtx,
) -> Result<PgSlice<'a, CSiftHybridOutGran>, SiftError> {
    unsafe {
        sift_f2c_compact_visit(43);
        let kb = usize::from(hx.km.key_bytes);
        let mut cap = 64u32;
        let mut out = sift_f2d_alloc_huge(Some(cx), (cap as usize) * size_of::<CSiftHybridOutGran>(), false)?
            .into_raw()
            .cast::<core::ffi::c_void>()
            .cast::<CSiftHybridOutGran>();
        let ng = pg_try(|| {
            let mut ng = 0u32;
            let mut push = |gran| {
                if ng == cap {
                    out = sift_pg_base::pg::entry::run(hx.rel.as_ptr(), || {
                        cap = cap.checked_mul(2).ok_or_else(crate::f2::storage::common::oom_err)?;
                        let bytes = sift_pg_base::pg::checked_array_bytes::<CSiftHybridOutGran>(cap as usize)?;
                        Ok(sift_f2d_repalloc_huge(
                            sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(
                                out.cast(),
                                bytes / 2,
                            ))
                            .ok_or_else(crate::storage::common::oom_err)?,
                            bytes,
                        )?
                        .into_raw()
                        .cast())
                    });
                }
                out.add(ng as usize).write(gran);
                ng += 1;
            };
            let rn = rb.as_ref().map_or(0, |r| r.n);
            let mut rpos = 0;
            let cols = if rn > 0 {
                sift_pg_base::pg::error::callback_result(alloc_typed::<CColIn>(hx.spec.ncols.max(1) as usize, false))
            } else {
                ptr::null_mut()
            };
            let mut rows: CSiftRows = FromZeros::new_zeroed();
            if let Some(rb) = rb.as_deref_mut().filter(|_| rn > 0) {
                let r_tmp = crate::f2::storage::l0::rowbuf::api::sift_rowbuf_rows(
                    ptr::from_mut(rb),
                    cols,
                    core::ptr::from_ref(hx.spec),
                );
                sift_pg_base::guard::copy_opt(
                    (&raw const r_tmp).cast::<u8>(),
                    (&raw mut rows).cast::<u8>(),
                    size_of::<CSiftRows>(),
                );
            }
            let mut rk = [0u8; SIFT_KEY_BYTES_MAX];
            for it in items {
                if it.rewrite || it.epoch_id != epoch_id {
                    continue;
                }
                if let Some(rb) = rb.as_deref_mut() {
                    while rn > rpos {
                        sift_hybrid_row_key_bytes(hx, &*rb, rpos, &mut rk);
                        if &rk[..kb] >= &it.lo[..kb] {
                            break;
                        }
                        let mut rto = rpos + 1;
                        for j in (rpos + 1)..rn {
                            sift_hybrid_row_key_bytes(hx, &*rb, j, &mut rk);
                            if &rk[..kb] >= &it.lo[..kb] {
                                break;
                            }
                            rto = j + 1;
                        }
                        emit_rew_range(hx, rb, &mut rows, &mut rpos, rto, epoch_id, &mut push);
                    }
                }
                let inp = &hx.in_parts[usize::from(it.part_idx)];
                let mut og: CSiftHybridOutGran = FromZeros::new_zeroed();
                og.is_pass = true;
                og.src_part = it.part_idx;
                og.src_g = it.granule;
                og.epoch_id = epoch_id;
                og.gd = inp.dir[it.granule as usize];
                sift_hybrid_pass_freeze_gd(hx.hc, &mut og.gd, res);
                og.tix = inp.tix[it.granule as usize];
                og.key_lo[..kb].copy_from_slice(&it.lo[..kb]);
                og.key_hi[..kb].copy_from_slice(&it.hi[..kb]);
                let used = (crate::host::bindings().crt.sift_mem_used)(hx.mem).saturating_add(hx.corr_buf.mem_bytes());
                let store = hybrid_remap_store_policy(true, used, hx.mem.budget);
                if let Some((gd, end, record)) = sift_pg_base::pg::entry::run(hx.rel.as_ptr(), || {
                    Ok(sift_hybrid_remap_pass_granule(hx, usize::from(it.part_idx), it.granule, res)?)
                }) {
                    og.remapped = true;
                    og.gd = gd;
                    og.tid_end = end;
                    if store == HybridRemapStore::CacheInMem {
                        og.rec = record.into_raw().cast();
                    } else {
                        if hx.spill_file.is_null() {
                            hx.spill_file = sift_pg_base::pg::server::BufFileCreateTemp(false);
                            hx.spill_pos = 0;
                        }
                        let off = hx.spill_pos;
                        let data_len = og.gd.data_len as usize;
                        if data_len > 0 {
                            sift_pg_base::pg::server::BufFileWrite(
                                hx.spill_file,
                                record.as_ptr().cast_mut().cast(),
                                data_len,
                            );
                        }
                        hx.spill_pos = off + u64::from(og.gd.data_len);
                        og.spilled = true;
                        og.spill_off = off;
                    }
                }
                if !og.remapped {
                    og.tid_end = inp.tid_end[it.granule as usize];
                }
                res.rows_in += u64::from(og.gd.nrows);
                res.granules_copied += 1;
                push(og);
            }
            if let Some(rb) = rb {
                emit_rew_range(hx, rb, &mut rows, &mut rpos, rn, epoch_id, &mut push);
            }
            if !cols.is_null() {
                pg_free(cols);
            }
            ng
        })?;
        let mut grans = PgSlice::from_raw(ptr::slice_from_raw_parts_mut(out, ng as usize))
            .ok_or_else(|| SiftError::invariant("null hybrid output buffer"))?;
        sift_f2c_compact_visit(44);
        sift_rs_hyb_match_rew_lineage(items, epoch_id, kb as u8, &mut grans, res.aborted_dropped, cross_granule)?;
        if hx.has_draft && sift_col_lineage_write_allowed(hx.rel) {
            pg_try_void(|| {
                sift_hybrid_match_col_lineage(hx, items, epoch_id, &mut grans);
            })?;
        }
        Ok(grans)
    }
}

pub(crate) fn sift_compact_hybrid_write(
    rel: &sift_abi::HostRel,
    part_id: u64,
    inputs: &crate::storage::compact::job::Inputs<'_>,
    spec: &CSiftPartSpec,
    cut: &CSiftCompactCut,
    bounds_hold: bool,
    hc: &mut crate::host::CXidHorizonCache,
    slack: u64,
    mem: &mut CMemTracker,
    fold: CompactFold,
    derived: Option<&mut crate::storage::lookup::route::CDerivedListBuildView>,
    copy_only: bool,
    mut draft: Option<&mut CSiftTransformDraft>,
    res: &mut CSiftCompactResult,
    released: &mut SiftExtVec,
    outputs: &mut crate::storage::compact::job::Outputs,
) -> bool {
    unsafe {
        run_pg_call_out(rel, false, || {
            let split = cut_splits(cut, spec);
            if inputs.len() == 0 || spec.nsort == 0 || (split && !bounds_hold) {
                return Ok(false);
            }
            if (0..inputs.len()).any(|i| inputs.remap(i).is_some()) {
                return Ok(false);
            }
            let max_lvl = inputs.descs().map(|d| d.level).max().unwrap_or_default();
            if max_lvl + 1 < SIFT_MAX_PART_LEVEL as u8 {
                return Ok(false);
            }
            let old = sift_f2d_current_mcxt();
            let hcx = pg_try(move || {
                sift_mem_allocset_create(sift_pg_base::pg::context(old), c"sift compact hybrid").as_ptr()
            })?;
            let mut hcx_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(hcx));
            let mut hx = Box::new(CSiftHybridCtx {
                rel,
                part_id,
                spec,
                cut,
                split,
                single_out: false,
                bounds_hold,
                hc,
                mem,
                slack,
                km: SiftKeySpec::default(),
                in_parts: Vec::with_capacity(inputs.len()),
                dp: HybridDicts::default(),
                range_types: ptr::null(),
                pa_plan: FromZeros::new_zeroed(),
                has_preagg: false,
                derived: derived.as_deref(),
                derived_cubes: None,
                has_tstride: false,
                any_tid_hash: false,
                fold,
                fold_release: Default::default(),
                wide: Default::default(),
                out_cx: sift_pg_base::pg::context(old),
                has_draft: draft.is_some(),
                corr_buf: CorrRows::default(),
                spill_file: ptr::null_mut(),
                spill_pos: 0,
            });
            let mut he = HybridEpochs::default();
            let mut cleanup_hcx = |he: HybridEpochs| {
                drop(he);
                hcx_mcxt.take();
                (crate::host::bindings().crt.sift_mem_delete_release)(hcx);
            };
            let init_ok = match init_inputs(&mut hx, inputs) {
                Ok(ok) => ok,
                Err(e) => {
                    cleanup_hcx(he);
                    return Err(e);
                }
            };
            if !init_ok {
                cleanup_hcx(he);
                return Ok(false);
            }
            let mut items = match classify_granules(&mut hx) {
                Ok(items) => items,
                Err(e) => {
                    cleanup_hcx(he);
                    return Err(e);
                }
            };
            let n_pass = items.iter().filter(|it| !it.rewrite).count();
            if n_pass == 0 || (copy_only && n_pass != items.len()) {
                cleanup_hcx(he);
                return Ok(false);
            }
            let mut part_has_pass = vec![false; inputs.len()];
            let dom_has_pass = mark_copied(&items, hx.dp.dominant, &mut he, &mut part_has_pass);
            let rtypes = pg_try(move || {
                let ids = sift_pg_base::guard::opt_slice(spec.col_ids.cast(), spec.ncol_ids.max(0) as usize);
                sift_f2d_gran_range_zone_types(rel, ids)
            });
            match rtypes {
                Ok(rt) => hx.range_types = rt,
                Err(e) => {
                    cleanup_hcx(he);
                    return Err(e);
                }
            }
            hx.corr_buf = match crate::storage::compact::corr_row::corrections_for(rel) {
                Ok(rows) => rows,
                Err(e) => {
                    cleanup_hcx(he);
                    return Err(e);
                }
            };
            let mut hres = CSiftCompactResult { nparts_in: res.nparts_in, ..Default::default() };
            let rew_ok = match decode_rewrites(&mut hx, &mut items, &mut hres, &mut he) {
                Ok(ok) => ok,
                Err(e) => {
                    cleanup_hcx(he);
                    return Err(e);
                }
            };
            if !rew_ok {
                cleanup_hcx(he);
                return Ok(false);
            }
            let dict_ok = match sift_hybrid_build_dict_plan(&mut hx, &he, dom_has_pass, &part_has_pass) {
                Ok(ok) => ok,
                Err(e) => {
                    cleanup_hcx(he);
                    return Err(e);
                }
            };
            if !dict_ok {
                cleanup_hcx(he);
                return Ok(false);
            }
            hx.single_out = he.len() == 1;
            let mut made_parts = Vec::with_capacity(he.len() * 4);
            let emit_res: Result<(), SiftError> = (|| {
                for (ep_id, it) in he.iter_mut() {
                    let grans = interleave_side(
                        &mut hx,
                        &items,
                        it.rows.as_deref_mut(),
                        ep_id,
                        it.cross_granule,
                        &mut hres,
                        &*hcx,
                    )?;
                    if let Some(rows) = it.rows.take() {
                        let rb_bytes = rows.mem_bytes as usize;
                        drop(rows);
                        (crate::host::bindings().crt.sift_mem_release_os)(rb_bytes);
                    }
                    if !grans.is_empty() {
                        pg_try_void(|| {
                            sift_hybrid_emit_side(&hx, &grans, ep_id, &mut hres, &mut made_parts, draft.as_deref_mut())
                        })?;
                    }
                    close_hybrid_spill(&mut hx);
                }
                Ok(())
            })();
            close_hybrid_spill(&mut hx);
            let finish = emit_res.and_then(|()| {
                for input in &hx.in_parts {
                    let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(old);
                    released.release_list().append(&input.part.blocks())?;
                    hres.stripped = hres.stripped.max(input.dead.stripped);
                }
                released.release_list().drain(hx.wide.release_list())?;
                released.release_list().drain(hx.fold_release.release_list())?;

                Ok(())
            });
            if let Err(err) = finish {
                drop(he);
                hcx_mcxt.take();
                let held = xact::hold_interrupts();
                sift_compact_release_outputs_quiet(&*rel, part_id, &mut made_parts);
                drop(held);
                (crate::host::bindings().crt.sift_mem_delete_release)(hcx);
                return Err(err);
            }
            let freed = sift_f2c_mem_cx_allocated(hcx, true);
            hcx_mcxt.take();
            sift_f2d_mcxt_delete(hcx);
            (crate::host::bindings().crt.sift_mem_release_os)(freed);
            *res = hres;
            *outputs = made_parts;
            Ok(true)
        })
    }
}
