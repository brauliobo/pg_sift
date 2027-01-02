mod exports;
pub(crate) use self::exports::{
    sift_r3_part_stream_begin, sift_r3_part_stream_free, sift_r3_part_stream_push_cursor_row,
};
use crate::f2::storage::common::{pg_mcxt_delete, pg_mcxt_reset};
use core::ffi::c_int;
use core::ptr;
pub(super) fn begin_preagg_with_plan(
    w: &mut StreamWriter<'_>,
    plan: &crate::host::SiftPreaggPlan,
) -> Result<(), SiftError> {
    w.pa = sift_r3_bs_preagg_begin_try(unsafe { &*w.rel }, plan, w.pa_cap)?;
    Ok(())
}
use crate::f2::storage::abi::base::{CColIn, CPartBuf, CPendDelRec};
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleIn, sift_f2d_gran_part_buf_reset};
use crate::f2::storage::abi::granule_gp::{SIFT_CELL_STR, sift_r3_mcxt_current};
use crate::f2::storage::build::core::build::Build;
use crate::f2::storage::build::core::staging::Estimate;
use crate::f2::storage::build::core::stream_finish::{ensure_gran_arrays_impl, stream_write_bytes_impl};
use crate::f2::storage::build::core::{
    GRANULE_FRAME_ROWS, INVALID_BLOCK_NUMBER, SIFT_AUX_KLL_FULL_ROWS, SIFT_AUX_KLL_MIN_ROWS, SIFT_AUX_KLL_SMALL_K,
    SIFT_AUX_SKIP_MIN_ROWS, SIFT_F2_FMT_2_4, SIFT_KLL_COLS_SIZE, SIFT_MAX_PART_LEVEL, SIFT_PARTHDR_VERSION_2_3,
    SIFT_POINT_MIN_ROWS, SIFT_SKIP_DECL_TRIGRAM, SIFT_SKIP_NKINDS, SIFT_TIER_COLD_L2, SIFT_TRIGRAM_SATURATE,
    SKIP_TAB_N, STREAM_KEEP_BUF_BYTES, StreamWriter, bs_allocset_create, sift_r3_bs_derived_add_try,
    sift_r3_bs_derived_begin_try, sift_r3_bs_granule_rows, sift_r3_bs_granule_xid_bounds,
    sift_r3_bs_preagg_add_granule_try, sift_r3_bs_preagg_begin_try,
};
use crate::f2::storage::build::stream::{
    sift_r3_saux_meta_minor, sift_r3_saux_part_buf_reserve, sift_r3_stream_km_add, sift_r3_stream_point_add,
    sift_r3_stream_skip_add,
};
use crate::f2::storage::codec::p1::wire::shared_dict_code_impl;
use crate::f2::storage::codec::p1::{CBuildSharedCodecs, sift_r3_p1_ctx_mem_allocated};
use crate::f2::storage::common::{scope_alloc, scope_free};
use crate::f2::storage::granule::part::write_abi::{
    CGranuleSummaryState, SIFT_GDESC_HAS_PREAGG, SIFT_GDESC_PREAGG_SKIP, SIFT_PROMO_NONE,
};
use crate::f2::storage::l0::rows::{cluster, lend};
use crate::f2::storage::part::base::format_abi::payload_pages;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_table::rows::new_rows;
fn buf_recycle(b: &mut CPartBuf) -> Result<(), SiftError> {
    unsafe {
        if b.cap > STREAM_KEEP_BUF_BYTES {
            scope_free(b.data.cast());
            *b = CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
        }
        sift_f2d_gran_part_buf_reset(Some(b));
        sift_r3_saux_part_buf_reserve(b, 1)
    }
}
fn dict_codes(
    sh: &CBuildSharedCodecs,
    w: &mut StreamWriter<'_>,
    cols: &[CColIn],
    c: usize,
    cnt: c_int,
) -> Result<*mut u32, SiftError> {
    unsafe {
        let nc = cols.len();
        let col = &cols[c];
        let nv = if col.group1 > 0 {
            opt_slice(cols[col.group1 as usize - 1].eoff, cnt as usize + 1)[cnt as usize] as usize
        } else {
            cnt as usize
        };
        let dicts = opt_slice(sh.dicts, nc);
        let nwords = ((*dicts[c]).n as usize).div_ceil(64);
        let dict_seen = opt_slice_mut(w.dict_seen, nc);
        if dict_seen[c].is_null() {
            dict_seen[c] = scope_alloc(nwords * 8, true)?.leak().as_mut_ptr().cast::<u64>();
        }
        let seen = opt_slice_mut(dict_seen[c], nwords);
        let dcbuf = &mut opt_slice_mut(w.dcodes, nc)[c];
        sift_f2d_gran_part_buf_reset(Some(dcbuf));
        sift_r3_saux_part_buf_reserve(dcbuf, (nv.max(1) as u64) * 4)?;
        let dc_ptr = dcbuf.data.cast::<u32>();
        let dc = opt_slice_mut(dc_ptr, nv);
        let isnull = opt_slice(col.isnull, nv);
        let strs = opt_slice(col.s, nv);
        let slens = opt_slice(col.slen, nv);
        for i in 0..nv {
            let is_null = isnull.get(i).copied().unwrap_or(false);
            let code =
                if is_null { 0 } else { shared_dict_code_impl(sh, c, opt_slice(strs[i].cast(), slens[i] as usize))? };
            dc[i] = code;
            if !is_null {
                seen[(code >> 6) as usize] |= 1u64 << (code & 63);
            }
        }
        Ok(dc_ptr)
    }
}
pub(crate) fn stream_flush_granule_impl(w: &mut StreamWriter<'_>) -> Result<(), SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(w.cx);
        let res = (|| -> Result<(), SiftError> {
            let rows = &mut *w.gbuf;
            let (Some(first), Some(last)) = (rows.keys().first(), rows.keys().last()) else {
                return Ok(());
            };
            if !w.has_kmin {
                w.kmin = *first;
                w.has_kmin = true;
            }
            w.kmax = *last;
            let cnt = rows.len() as c_int;
            let f = w.rel_info;
            let nc = (*f).ncols;
            let spec = &(*f).spec;
            let g = w.ngranules;
            if cnt >= 64 {
                cluster(rows, spec, w.tier, None, false, Some(&mut w.cluster_gate))?;
            }
            ensure_gran_arrays_impl(w, g)?;
            let mut lent = lend(&*rows, spec)?;
            let gcols = lent.cols.as_mut_ptr();
            let sh = w.shared;
            let promos = sh.map(|s| opt_slice(s.promos, nc as usize));
            let sh_dicts = sh.map(|s| opt_slice(s.dicts, nc as usize));
            for c in 0..nc as usize {
                let promo = promos.and_then(|ps| (ps[c].kind != SIFT_PROMO_NONE).then_some(&ps[c]));
                crate::storage::granule::part::write_abi::col_set_promo(&mut lent.cols[c], promo);
                let col = &lent.cols[c];
                if let Some(sh) = sh
                    && col.kind == SIFT_CELL_STR as i32
                    && !col.s.is_null()
                    && sh_dicts.is_some_and(|ds| !ds[c].is_null())
                {
                    lent.cols[c].dcode = dict_codes(sh, w, &lent.cols, c, cnt)?;
                }
            }
            if w.agg_totals.is_null() && g == 0 {
                let ver =
                    crate::f2::storage::part::base::format_exports::sift_r3_part_write_version(w.rel.as_ref(), 0)?;
                if ver >= SIFT_PARTHDR_VERSION_2_3 {
                    w.agg_totals =
                        crate::f2::storage::part::agg_totals::sift_part_agg_totals_begin(nc, gcols, 16).cast();
                }
            }
            let mut sum = CGranuleSummaryState {
                pmin: w.pmin,
                pmax: w.pmax,
                unfrozen: w.unfrozen,
                _pad0: [0; 7],
                range_zones: &mut w.range_zones,
                tstride: &mut w.tstride,
                excs: &mut w.excs,
                vers: ptr::from_mut(&mut w.vers),
                col_stats: w.col_stats,
                mstats: w.mstats,
                agg_totals: w.agg_totals,
                comp_bytes: w.gdata_comp_bytes,
            };
            if w.want_preagg && w.pa.is_null() && g == 0 {
                let mut plan = Box::new(<crate::host::SiftPreaggPlan as sift_pg_base::zero::FromZeros>::new_zeroed());
                let gs0 = [0, cnt];
                let dicts = sh.map_or(ptr::null(), |s| s.dicts.cast_const().cast());
                if (crate::host::bindings().preagg.sift_preagg_v2_plan)(
                    ptr::from_ref(&*lent).cast(),
                    dicts,
                    gs0.as_ptr(),
                    1,
                    &mut *plan,
                ) {
                    begin_preagg_with_plan(w, &plan)?;
                }
            }
            let is_cold = w.tier >= crate::f2::storage::abi::granule_gp::SIFT_TIER_WARM_L1;
            let mut framed_large = false;
            if spec.ncol_ids == 0 && is_cold && !w.rel.is_null() && cnt >= GRANULE_FRAME_ROWS as i32 * 2 {
                let minor = sift_r3_saux_meta_minor(sift_pg_base::pg::held(w.rel))?;
                framed_large = minor >= u32::from(SIFT_F2_FMT_2_4);
            }
            let mut gi = CGranuleIn {
                nrows: cnt,
                ncols: nc,
                tid: lent.tid,
                cols: gcols,
                min_xid: 0,
                max_xid: 0,
                row_base: w.total_rows,
                all_frozen: false,
                _pad0: [0; 3],
                compress_alg: spec.compress_alg,
                tier: w.tier,
                _pad1: 0,
                dicts: sh.map_or(ptr::null(), |s| s.dicts.cast_const().cast()),
                part_fsst: sh.map_or(ptr::null(), |s| (*s.codecs).fsst.cast()),
                part_cdict: sh.map_or(ptr::null(), |s| (*s.codecs).cdict.cast()),
                framed: spec.ncol_ids > 0 && is_cold,
                framed_large,
                _pad2: [0; 6],
            };
            sift_r3_bs_granule_xid_bounds(rows.xmins(), &mut gi);
            {
                let _g_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(w.granule_cx);
                let gres = (|| -> Result<(), SiftError> {
                    let nchunks = nc + 1;
                    let bodies = opt_slice_mut(w.chunk_bodies, nchunks as usize);
                    let refs = opt_slice_mut(w.chunk_refs, nchunks as usize);
                    for c in 0..nchunks as usize {
                        crate::f2::storage::granule::put::sift_rs_granule_chunk_put_buf(
                            &mut bodies[c],
                            &mut refs[c],
                            &gi,
                            c as c_int,
                        )?;
                    }
                    sift_f2d_gran_part_buf_reset(Some(&mut w.granule_enc));
                    opt_slice_mut(w.dir, g as usize + 1)[g as usize] =
                        crate::f2::storage::granule::put::sift_rs_granule_assemble_buf(
                            &mut w.granule_enc,
                            &gi,
                            bodies,
                            refs,
                        )?;
                    Ok(())
                })();
                drop(_g_mcxt);
                gres?;
            }
            let enc = w.granule_enc;
            let gu = g as usize;
            let dir_sl = opt_slice_mut(w.dir, gu + 1);
            dir_sl[gu].data_off = w.gdata_bytes;
            w.gdata_bytes += enc.len;
            stream_write_bytes_impl(w, opt_slice(enc.data.cast(), enc.len as usize), false, 0)?;
            if !w.pa.is_null() {
                if g >= w.pa_cap {
                    let old_cap = w.pa_cap;
                    let new_cap = if old_cap > u32::MAX / 2 { (g + 1).max(old_cap) } else { (old_cap * 2).max(g + 1) };
                    crate::f2::storage::preagg::v2_add::sift_rs_preagg_v2_grow(&mut *w.pa.cast(), new_cap)?;
                    w.pa_cap = new_cap;
                }
                let gcols_sl = opt_slice(gcols, cnt.max(0) as usize);
                let dicts_sl = (!gi.dicts.is_null())
                    .then(|| opt_slice(gi.dicts.cast::<*const core::ffi::c_void>(), cnt.max(0) as usize));
                let added = sift_r3_bs_preagg_add_granule_try(&mut *w.pa.cast(), g, gcols_sl, dicts_sl, enc.len)?;
                opt_slice_mut(w.dir, gu + 1)[gu].flags |=
                    SIFT_GDESC_HAS_PREAGG | if added { 0 } else { SIFT_GDESC_PREAGG_SKIP };
            }
            let gcols_sl = opt_slice(gcols, cnt.max(0) as usize);
            let dicts_sl = (!gi.dicts.is_null())
                .then(|| opt_slice(gi.dicts.cast::<*const core::ffi::c_void>(), cnt.max(0) as usize));
            sift_r3_bs_derived_add_try(
                w.derived.cast::<crate::f2::storage::lookup::build_read::SiftDerivedListBuild>().as_mut(),
                g,
                gcols_sl,
                dicts_sl,
                enc.len,
            )?;
            let gdesc = &mut opt_slice_mut(w.dir, gu + 1)[gu];
            w.tid_min = if g == 0 { gdesc.tid_min } else { w.tid_min.min(gdesc.tid_min) };
            w.tid_max = if g == 0 { gdesc.tid_max } else { w.tid_max.max(gdesc.tid_max) };
            let zones_all = opt_slice_mut(w.zones, (gu + 1) * (nc as usize));
            crate::f2::storage::granule::part::write::sift_r3_granule_summarize(
                g,
                cnt,
                &gi,
                opt_slice(gcols, nc as usize),
                opt_slice(enc.data.cast(), enc.len as usize),
                gdesc,
                &mut opt_slice_mut(w.tix, gu + 1)[gu],
                &mut opt_slice_mut(w.tid_end, gu + 1)[gu],
                &mut zones_all[gu * (nc as usize)..],
                opt_slice(w.range_types, nc as usize),
                spec.time_col,
                &mut opt_slice_mut(w.tstride_off, gu + 1)[gu],
                opt_slice(lent.xmin, cnt as usize),
                opt_slice(lent.cmin, cnt as usize),
                opt_slice(gi.dicts.cast(), nc as usize),
                &mut sum,
            )?;
            w.pmin = sum.pmin;
            w.pmax = sum.pmax;
            w.unfrozen = sum.unfrozen;
            w.gdata_comp_bytes = sum.comp_bytes;
            sift_r3_stream_km_add(w, &lent.cols, cnt)?;
            if !w.daymask.is_null() {
                let tc = (spec.time_cols[0] - 1) as usize;
                crate::f2::storage::meta::daymask::sift_daymask_add_granule(
                    w.daymask.cast(),
                    ptr::from_ref(&lent.cols[tc]).cast(),
                    cnt,
                );
            }
            sift_r3_stream_skip_add(w, g, &lent.cols, cnt)?;
            sift_r3_stream_point_add(w, g, &lent.cols, cnt)?;
            if w.has_kll {
                for s in 0..w.kll_cols[0] as c_int {
                    let su = s as usize;
                    let col_i = ((w.kll_cols[1 + su / 2] >> ((su & 1) * 16)) & 0xFFFF) as usize;
                    crate::host::sift_f2_kll_add_col(
                        w.kll.cast(),
                        s,
                        ptr::from_ref(&lent.cols[col_i]).cast(),
                        cnt as u32,
                    );
                }
            }
            if let Some(filter) = &mut w.uniq_filter {
                filter.add_cols(opt_slice(gcols.cast(), nc as usize), cnt as u32)?;
            }
            w.ngranules += 1;
            w.total_rows += cnt as u64;
            pg_mcxt_reset(w.granule_cx);
            for b in opt_slice_mut(w.chunk_bodies, nc as usize + 1) {
                buf_recycle(b)?;
            }
            buf_recycle(&mut w.granule_enc)?;
            drop(lent);
            rows.clear();
            w.gbuf_str_bytes = 0;
            Ok(())
        })();
        drop(_mcxt);
        res
    }
}
