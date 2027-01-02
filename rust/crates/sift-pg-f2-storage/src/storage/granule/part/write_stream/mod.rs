pub mod finish;
pub(crate) use self::finish::{add_nonnull_sec, part_rows_writer_finish_impl};
use crate::f2::storage::abi::base::sift_f2d_alloc_huge;
use crate::f2::storage::abi::base::{CColIn, CGranuleDesc, CPartBuf, CPartDesc};
use crate::f2::storage::abi::granule::CGranuleIn;
use crate::f2::storage::abi::granule_gp::CR3DictEnc;
use crate::f2::storage::common::{invalid_err, scope_alloc, scope_free};
use crate::f2::storage::granule::part::join::inline_sec_bytes;
use crate::f2::storage::granule::part::write::{
    granule_summarize_impl, part_add_tstride_section_impl, part_encode_schema_impl, rows_granule_len_impl,
    sift_granule_xid_bounds, sift_part_add_section, sift_part_compressible_bytes,
};
use crate::f2::storage::granule::part::write_abi::*;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{PgBox, PgMcxtGuard, PgMemCtx};
pub use sift_pg_col::host::types::CPartRowsWriter;
fn source_granules_match(ordered: bool, srcs: &[CGranuleSource], starts: &[c_int]) -> bool {
    unsafe {
        sift_r3_gpw_phase_visit(1);
        if !ordered {
            return false;
        }
        let mut lengths = starts.windows(2);
        for s in srcs {
            for &rows in opt_slice(s.rows, s.count as usize) {
                if lengths.next().map(|pair| pair[1] - pair[0]) != Some(i32::from(rows)) {
                    return false;
                }
            }
        }
        lengths.next().is_none()
    }
}
fn stream_grow(w: &mut CPartRowsWriter, need: c_int) -> Result<(), SiftError> {
    unsafe {
        if need <= w.gcap {
            return Ok(());
        }
        let ncap = (need.max(w.gcap.max(16)) as u32).next_power_of_two() as i32;
        let reserve =
            |buf: &mut CPartBuf, bytes: u64| sift_pg_base::host_result!(sift_r3_gpw_buf_reserve_try(buf, bytes));
        reserve(&mut w.dir_buf, (ncap as u64) * core::mem::size_of::<CGranuleDesc>() as u64)?;
        reserve(&mut w.tix_buf, (ncap as u64) * core::mem::size_of::<CTidIndexEntry>() as u64)?;
        reserve(&mut w.tid_end_buf, (ncap as u64) * 4)?;
        reserve(&mut w.tstride_off_buf, (ncap as u64 + 1) * 4)?;
        if w.nc > 0 {
            reserve(&mut w.zones_rm_buf, (ncap as u64) * (w.nc as u64) * core::mem::size_of::<CZone>() as u64)?;
        }
        w.dir = w.dir_buf.data.cast();
        w.tix = w.tix_buf.data.cast();
        w.tid_end = w.tid_end_buf.data.cast();
        w.tstride_off = w.tstride_off_buf.data.cast();
        w.zones_rm = w.zones_rm_buf.data.cast();
        sift_pg_base::guard::opt_slice_mut(w.tix, ncap as usize)[w.gcap as usize..].fill(Default::default());
        if w.nc > 0 {
            let nc = w.nc.max(0) as usize;
            sift_pg_base::guard::opt_slice_mut(w.zones_rm, ncap as usize * nc)[(w.gcap as usize) * nc..]
                .fill(Default::default());
        }
        w.gcap = ncap;
        Ok(())
    }
}
fn stream_init(w: &mut CPartRowsWriter, rows: &CRows) -> Result<(), SiftError> {
    unsafe {
        let _mcxt = PgMcxtGuard::switch(w.cx.cast());
        w.nc = rows.ncols;
        w.col_tmpl =
            scope_alloc((w.nc.max(1) as usize) * core::mem::size_of::<CColIn>(), true)?.leak().as_mut_ptr().cast();
        let cols = opt_slice(rows.cols, w.nc as usize);
        let template = sift_pg_base::guard::opt_slice_mut(w.col_tmpl, cols.len());
        for (s, d) in cols.iter().zip(template) {
            d.kind = s.kind;
            d.hint = s.hint;
            d._pad1 = s._pad1;
            d.scale = s.scale;
            d.group1 = s.group1;
            d.astext = s.astext;
        }
        w.nsort = rows.nsort;
        let nsort = w.nsort as usize;
        w.sort_cols[..nsort].copy_from_slice(opt_slice(rows.sort_cols, nsort));
        w.sort_flags[..nsort].copy_from_slice(opt_slice(rows.sort_flags, nsort));
        w.time_cols = rows.time_cols;
        w.time_col = rows.time_col;
        w.part_flags = rows.part_flags;
        w.bulk_tail = rows.bulk_tail;
        w.compress_alg = rows.compress_alg as u8;
        let adm = rows.admission.cast::<CPartAdmission>();
        if !adm.is_null() {
            w.admission = *adm;
            w.has_admission = true;
        }
        sift_pg_base::host_result!(sift_r3_gpw_range_zone_types_try(
            w.rel,
            ptr::from_ref(rows).cast(),
            &mut w.range_types
        ))?;
        w.kmin = [0xFF; SIFT_BOUND_BYTES];
        w.kmax = [0; SIFT_BOUND_BYTES];
        w.sum = CGranuleSummaryState {
            pmin: 0,
            pmax: 0,
            unfrozen: false,
            _pad0: [0; 7],
            range_zones: &raw mut w.range_zones,
            tstride: &raw mut w.tstride,
            excs: &raw mut w.excs,
            vers: &raw mut w.vers,
            col_stats: ptr::null_mut(),
            mstats: ptr::null_mut(),
            agg_totals: ptr::null_mut(),
            comp_bytes: 0,
        };
        sift_pg_base::host_result!(sift_r3_gpw_col_stats_begin_try(w.nc as u16, (&raw mut w.sum.col_stats).cast()))?;
        sift_pg_base::host_result!(sift_r3_gpw_key_marks_begin_try(
            rows.cols,
            w.sort_cols.as_ptr(),
            w.sort_flags.as_ptr(),
            w.nsort,
            w.rel,
            !w.single_memory.is_null(),
            w.time_cols[0],
            &mut w.marks
        ))?;
        let mut minor = 0u16;
        if !w.rel.is_null() && w.single_memory.is_null() {
            sift_pg_base::host_result!(sift_r3_gpw_meta_minor_try(&*w.rel, &mut minor))?;
        }
        if !w.single_rows.is_null()
            && !w.rel.is_null()
            && w.single_memory.is_null()
            && minor >= SIFT_F2_FMT_2_4
            && rows.nrows >= 64
        {
            sift_pg_base::host_result!(sift_r3_gpw_mstats_begin_try(w.nc as u16, &mut w.sum.mstats))?;
        }
        if !w.rel.is_null() && w.single_memory.is_null() && minor >= SIFT_F2_FMT_2_4 && w.time_cols[0] > 0 {
            sift_pg_base::host_result!(sift_r3_gpw_daymask_begin_try(w.rel, w.time_cols[0], &mut w.daymask))?;
        }
        let mut wver = SIFT_PARTHDR_VERSION_2_3;
        if !w.rel.is_null() {
            wver = crate::f2::storage::part::base::format_exports::sift_r3_part_write_version(w.rel.as_ref(), 0)?;
        }
        if w.rel.is_null() || wver >= SIFT_PARTHDR_VERSION_2_3 {
            sift_pg_base::host_result!(sift_r3_gpw_agg_totals_begin_try(w.nc, rows.cols, &mut w.sum.agg_totals))?;
        }
        w.inited = true;
        Ok(())
    }
}
pub(crate) struct PartRowsWriter<'a> {
    pub(crate) state: PgBox<'a, CPartRowsWriter>,
    _context: PgMemCtx<'a>,
}

pub(crate) fn part_rows_writer_open_impl(
    rel: &HostRel,
    part_id: u32,
    part_gen: u64,
    level: u16,
    tier: c_int,
) -> Result<PartRowsWriter<'_>, SiftError> {
    unsafe {
        let create_ctx = |parent: *mut HostMemCtx, name: &core::ffi::CStr| -> Result<*mut HostMemCtx, SiftError> {
            crate::f2::storage::root::stor::stor_mcxt_create(parent.as_ref(), name, 1)
                .map(sift_pg_base::pg::PgMemCtx::into_raw)
        };
        let cx = create_ctx(crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current(), c"sift part stream write")?;
        let owner = PgMemCtx::from_owned(cx).ok_or_else(|| SiftError::invariant("missing writer context"))?;
        let granule_cx = create_ctx(cx, c"sift part stream granule encode")?;
        let chunk = sift_f2d_alloc_huge(cx.as_ref(), size_of::<CPartRowsWriter>(), true)?
            .into_raw()
            .cast::<core::ffi::c_void>();
        let mut writer =
            PgBox::from_raw(chunk.cast::<CPartRowsWriter>()).ok_or_else(|| SiftError::invariant("missing writer"))?;
        writer.rel = rel.as_ptr();
        writer.part_id = part_id;
        writer.part_gen = part_gen;
        writer.level = level;
        writer.tier = tier;
        writer.cx = cx;
        writer.granule_cx = granule_cx;
        Ok(PartRowsWriter { state: writer, _context: owner })
    }
}
pub(crate) fn part_rows_writer_append_impl(w: &mut CPartRowsWriter, rows: &CRows) -> Result<(), SiftError> {
    unsafe {
        let n = rows.nrows;
        if n < 1 {
            return Ok(());
        }
        if !w.inited {
            stream_init(w, rows)?;
        }
        let _mcxt = PgMcxtGuard::switch(w.cx.cast());
        let gcols = scope_alloc((w.nc.max(1) as usize) * core::mem::size_of::<CColIn>(), false)?
            .leak()
            .as_mut_ptr()
            .cast::<CColIn>();
        let rcols = opt_slice(rows.cols, w.nc as usize);
        let ncol_ids = rows.ncol_ids;
        let cold = w.tier >= SIFT_TIER_WARM_L1;
        let mut minor = 0u16;
        if ncol_ids == 0 && cold && !w.rel.is_null() && w.single_memory.is_null() {
            sift_pg_base::host_result!(sift_r3_gpw_meta_minor_try(&*w.rel, &mut minor))?;
        }
        let tids = sift_pg_base::guard::some_slice(rows.tid, n as usize).unwrap_or(&[]);
        let xmins = sift_pg_base::guard::some_slice(rows.xmin, n as usize).unwrap_or(&[]);
        let mut from = 0;
        while n > from {
            let cnt = rows_granule_len_impl(rows, from)?;
            let g = w.ng;
            sift_pg_base::host_result!(crate::c::sift_host_check_interrupts())?;
            stream_grow(w, g + 1)?;
            let dicts = opt_slice(w.dicts, rcols.len());
            let promos = opt_slice(w.promos, rcols.len());
            let output =
                sift_pg_base::guard::opt_slice_mut(gcols.cast::<core::mem::MaybeUninit<CColIn>>(), rcols.len());
            for (c, mut col) in rcols.iter().copied().enumerate() {
                if col.dcode.is_null() && col.pdict.is_null() && !w.dicts.is_null() {
                    let dc = dicts[c];
                    if !dc.is_null() {
                        let rc_ptr = (*dc.cast::<CR3DictEnc>()).row_codes;
                        if !rc_ptr.is_null() {
                            col.dcode = rc_ptr;
                        }
                    }
                }
                let slice_from = if col.group1 > 0 {
                    opt_slice(rcols[col.group1 as usize - 1].eoff, n as usize + 1)[from as usize] as i32
                } else {
                    from
                };
                let mut gc = sift_colin_slice(&col, slice_from);
                col_set_promo(&mut gc, promos.get(c).filter(|p| p.kind != SIFT_PROMO_NONE));
                output[c].write(gc);
            }
            let mut gi = CGranuleIn {
                nrows: cnt,
                ncols: w.nc,
                tid: tids[from as usize..].as_ptr(),
                cols: gcols,
                min_xid: 0,
                max_xid: 0,
                row_base: w.nrows as u64,
                all_frozen: false,
                _pad0: [0; 3],
                compress_alg: i32::from(w.compress_alg),
                tier: w.tier,
                _pad1: 0,
                dicts: w.dicts.cast(),
                part_fsst: if !w.codecs.is_null() { (&*w.codecs).fsst.cast() } else { ptr::null() },
                part_cdict: if !w.codecs.is_null() { (&*w.codecs).cdict.cast() } else { ptr::null() },
                framed: ncol_ids > 0 && cold,
                framed_large: ncol_ids == 0
                    && cold
                    && !w.rel.is_null()
                    && w.single_memory.is_null()
                    && minor >= SIFT_F2_FMT_2_4
                    && cnt >= GRANULE_FRAME_ROWS as i32 * 2,
                _pad2: [0; 6],
            };
            sift_granule_xid_bounds(&xmins[from as usize..from as usize + cnt.max(0) as usize], &mut gi);
            let dir_sl = sift_pg_base::guard::opt_slice_mut(w.dir, w.gcap as usize);
            {
                let _gmcxt = PgMcxtGuard::switch(w.granule_cx);
                sift_r3_gpw_buf_reset(&mut w.granule);
                dir_sl[g as usize] = crate::f2::storage::granule::put::sift_rs_granule_encode_buf(&mut w.granule, &gi)?;
            }
            let gran_len = w.granule.len;
            let desc = &mut dir_sl[g as usize];
            desc.data_off = w.gdata.len;
            let data_off = desc.data_off;
            sift_pg_base::host_result!(sift_r3_gpw_buf_append_try(
                &mut w.gdata,
                opt_slice(w.granule.data, gran_len as usize)
            ))?;
            if let Some(pa) = w.pa.cast::<sift_abi::handles::SiftPreaggBuild>().as_ref() {
                (crate::host::bindings().maint.sift_maint_stage)(SIFT_PHASE_PREAGG as u32, g as u64, w.ng as u64);
                let ok = sift_r3_gpw_preagg_add_try(pa, g, &gi, gran_len)?;
                desc.flags |= SIFT_GDESC_HAS_PREAGG | if ok { 0 } else { SIFT_GDESC_PREAGG_SKIP };
            }
            crate::f2::storage::common::pg_mcxt_reset(w.granule_cx);
            w.granule = CPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
            if !w.dl.is_null() {
                (crate::host::bindings().maint.sift_maint_stage)(SIFT_PHASE_LOOKUP as u32, g as u64, w.ng as u64);
                sift_pg_base::host_result!(sift_r3_gpw_derived_add_try(w.dl, g, gcols, cnt, w.dicts.cast(), gran_len))?;
            }
            sift_pg_base::host_result!(sift_r3_gpw_key_marks_add_try(w.marks, gcols, cnt))?;
            if !w.daymask.is_null() {
                let gcols_sl = opt_slice(gcols, rcols.len());
                sift_pg_base::host_result!(sift_r3_gpw_daymask_add_try(
                    w.daymask,
                    &gcols_sl[w.time_cols[0] as usize - 1],
                    cnt
                ))?;
            }
            let gu = g as usize;
            let nc = w.nc as usize;
            let gcap = w.gcap as usize;
            let rec = &crate::f2::storage::common::raw_slice(w.gdata.data, w.gdata.len as usize)
                [data_off as usize..data_off as usize + gran_len as usize];
            granule_summarize_impl(
                g as u32,
                cnt,
                &gi,
                sift_pg_base::guard::opt_slice(gcols, nc),
                rec,
                &mut dir_sl[gu],
                &mut crate::f2::storage::common::raw_slice_mut(w.tix, gcap)[gu],
                &mut crate::f2::storage::common::raw_slice_mut(w.tid_end, gcap)[gu],
                &mut crate::f2::storage::common::raw_slice_mut(w.zones_rm, gcap * nc)[gu * nc..(gu + 1) * nc],
                sift_pg_base::guard::opt_slice(w.range_types, nc),
                w.time_col,
                &mut crate::f2::storage::common::raw_slice_mut(w.tstride_off, gcap + 1)[gu],
                sift_pg_base::guard::opt_slice(rows.xmin.wrapping_add(from as usize), cnt as usize),
                sift_pg_base::guard::opt_slice(rows.cmin.wrapping_add(from as usize), cnt as usize),
                sift_pg_base::guard::opt_slice(w.dicts.cast(), nc),
                &mut w.sum,
            )?;
            w.ng += 1;
            w.nrows += cnt;
            from += cnt;
        }
        let keys = rows.keys;
        if keys.is_null() {
            sift_pg_base::guard::copy_opt(rows.key_lo, w.kmin.as_mut_ptr(), SIFT_BOUND_BYTES);
            sift_pg_base::guard::copy_opt(rows.key_hi, w.kmax.as_mut_ptr(), SIFT_BOUND_BYTES);
        } else {
            for key in opt_slice(keys, n as usize) {
                let kr: &[u8] = key;
                if kr < &w.kmin {
                    w.kmin.copy_from_slice(kr);
                }
                if kr > &w.kmax {
                    w.kmax.copy_from_slice(kr);
                }
            }
        }
        scope_free(gcols.cast());
        Ok(())
    }
}
