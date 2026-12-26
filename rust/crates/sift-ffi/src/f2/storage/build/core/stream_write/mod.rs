//! Live C-ABI cutover replacing `src/col/f2/build/stream_write.c`.

mod exports;
pub use self::exports::{
    sift_r3_build_rowbuf_reset, sift_r3_part_stream_begin, sift_r3_part_stream_free,
    sift_r3_part_stream_push_cursor_row, sift_r3_part_stream_set_epoch,
    sift_r3_stream_flush_granule,
};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

pub(super) unsafe fn begin_preagg_with_plan(
    w: CStreamPtr,
    plan: *const c_void,
) -> Result<(), SiftError> {
    let mut pa = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: initializes preagg builder inside `SIFT_HOST_TRY`.
        unsafe { sift_r3_bs_preagg_begin_try(*w.rel(), plan, *w.pa_cap(), &mut pa, eb) }
    })?;
    // SAFETY: `w` is valid.
    unsafe { *w.pa() = pa };
    Ok(())
}

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_realloc;
use crate::f2d_storage_ffi::abi::{CColIn, CPartBuf, CPendDelRec};
use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CGranuleIn, sift_f2d_gran_part_buf_reset};
use crate::r3_f2_gp_ffi::build_ffi::stream_finish::{
    ensure_gran_arrays_impl, stream_write_bytes_impl,
};
use crate::r3_f2_gp_ffi::build_ffi::{
    CBuildPtr, CStageSliceCursor, CStreamPtr, INVALID_BLOCK_NUMBER, SIFT_AUX_KLL_FULL_ROWS,
    SIFT_AUX_KLL_MIN_ROWS, SIFT_AUX_KLL_SMALL_K, SIFT_AUX_SKIP_MIN_ROWS, SIFT_F2_FMT_2_4,
    SIFT_FRAME_ROWS, SIFT_KLL_COLS_SIZE, SIFT_MAX_PART_LEVEL, SIFT_PARTHDR_VERSION_2_3,
    SIFT_POINT_MIN_ROWS, SIFT_PREAGG_PLAN_SIZE, SIFT_SKIP_DECL_TRIGRAM, SIFT_SKIP_NKINDS,
    SIFT_TIER_COLD_L2, SIFT_TRIGRAM_SATURATE, SKIP_TAB_N, STREAM_KEEP_BUF_BYTES, col_in_set_promo,
    f2rel_spec, f2rel_time_unit0, shared_codecs_cdict, shared_codecs_fsst, shared_dict_count,
    shared_dicts, shared_has_preagg_plan, shared_int_card, shared_preagg_plan, shared_promos,
    sift_r3_bs_agg_totals_begin_try, sift_r3_bs_allocset_create_try, sift_r3_bs_build_part_gen_try,
    sift_r3_bs_bulk_end_try, sift_r3_bs_bulk_run_abort, sift_r3_bs_col_stats_begin_try,
    sift_r3_bs_cursor_emit_try, sift_r3_bs_daymask_add_try, sift_r3_bs_daymask_begin_try,
    sift_r3_bs_derived_abort, sift_r3_bs_derived_add_try, sift_r3_bs_derived_begin_try,
    sift_r3_bs_granule_assemble_buf_try, sift_r3_bs_granule_chunk_put_buf_try,
    sift_r3_bs_granule_rows, sift_r3_bs_granule_summarize_try, sift_r3_bs_granule_xid_bounds,
    sift_r3_bs_key_marks_begin_try, sift_r3_bs_key_marks_enable_subgran_try,
    sift_r3_bs_kll_add_col_try, sift_r3_bs_kll_begin_try, sift_r3_bs_mstats_begin_try,
    sift_r3_bs_part_write_version_try, sift_r3_bs_preagg_add_granule_try,
    sift_r3_bs_preagg_basic_plan, sift_r3_bs_preagg_begin_try, sift_r3_bs_preagg_grow_try,
    sift_r3_bs_range_zone_types_try, sift_r3_bs_rel_key_spec, sift_r3_bs_row_elems_fit_try,
    sift_r3_bs_rowbuf_cluster_gated_try, sift_r3_bs_rowbuf_free, sift_r3_bs_rowbuf_new_try,
    sift_r3_bs_rowbuf_reserve_child_try, sift_r3_bs_rowbuf_rows_try, sift_r3_bs_str_arena_copy_try,
    sift_r3_bs_str_arena_free, sift_r3_bs_uniq_filter_add_try, sift_r3_bs_uniq_filter_begin_try,
};
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::payload_pages;
use crate::r3_f2_gp_ffi::granule_abi::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, sift_r3_mcxt_current, sift_r3_mcxt_switch,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{
    CGranuleSummaryState, SIFT_GDESC_HAS_PREAGG, SIFT_GDESC_PREAGG_SKIP, SIFT_PROMO_NONE,
};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::wire::shared_dict_code_impl;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    CBuildSharedCodecs, rowbuf_values, sift_r3_p1_ctx_mem_allocated, sift_r3_p1_mem_release_os,
    sift_r3_p1_preagg_v2_plan_try,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{
    CRowBuf, CRows, FROZEN_TRANSACTION_ID, SIFT_BOUND_BYTES, rowbuf_is_child,
    sift_r3_rb_ctx_delete, sift_r3_rb_ctx_reset,
};
use crate::r3_f2_gp_ffi::stream_aux_ffi::{
    sift_r3_saux_meta_minor, sift_r3_saux_part_buf_reserve, sift_r3_stream_km_add,
    sift_r3_stream_point_add, sift_r3_stream_skip_add,
};
use crate::r3_f2_gp_ffi::{err_from_buf, scope_alloc, scope_free, status_from_eb};

#[inline]
fn run_status(err: *mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    crate::ffi_guard!(err, { f() })
}

#[inline]
fn check_host(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

unsafe fn cursor_row_str_bytes(cur: &CStageSliceCursor, r: usize) -> u64 {
    // SAFETY: `cur.spec` and `cur.cols` are valid for `spec.ncols` columns.
    unsafe {
        let spec = &*cur.spec;
        let mut bytes = 0u64;
        for c in 0..spec.ncols as usize {
            let cv = &*cur.cols.add(c);
            let parent = if !spec.parent.is_null() {
                *spec.parent.add(c)
            } else {
                -1
            };
            if parent >= 0 {
                let g = parent as usize;
                let e0 = *(*cur.cols.add(g)).estart.add(r) as usize;
                let e1 = *(*cur.cols.add(g)).estart.add(r + 1) as usize;
                if *spec.kinds.add(c) == SIFT_CELL_STR as c_int && !cv.all_null {
                    for j in e0..e1 {
                        if cv.isnull.is_null() || !*cv.isnull.add(j) {
                            bytes += *cv.slen.add(j) as u64;
                        }
                    }
                }
                if !cv.xpay.is_null() {
                    for j in e0..e1 {
                        bytes += *cv.xplen.add(j) as u64;
                    }
                }
            } else {
                if *spec.kinds.add(c) == SIFT_CELL_STR as c_int
                    && !cv.all_null
                    && (cv.isnull.is_null() || !*cv.isnull.add(r))
                {
                    bytes += *cv.slen.add(r) as u64;
                }
                if !cv.xpay.is_null() {
                    bytes += *cv.xplen.add(r) as u64;
                }
            }
        }
        bytes
    }
}

pub(crate) unsafe fn build_rowbuf_reset_impl(rb: *mut CRowBuf) {
    // SAFETY: `rb` is a valid `SiftRowBuf`.
    unsafe {
        let r = &mut *rb;
        sift_r3_bs_str_arena_free(r.strs.as_mut_ptr().cast());
        for c in 0..r.ncols as usize {
            let xp = *r.xpay.add(c);
            if !xp.is_null() {
                let nv = rowbuf_values(r, c) as usize;
                for i in 0..nv {
                    let p = *xp.add(i);
                    if !p.is_null() {
                        scope_free(p.cast_mut().cast());
                    }
                }
                scope_free(xp.cast());
                scope_free((*r.xplen.add(c)).cast());
                *r.xpay.add(c) = ptr::null_mut();
                *r.xplen.add(c) = ptr::null_mut();
            }
        }
        r.n = 0;
        for gi in 0..r.ngroups as usize {
            let g = *r.groups.add(gi) as usize;
            *(*r.estart.add(g)) = 0;
            *r.nelem.add(g) = 0;
        }
        r.mem_bytes = (r.max as u64) * (r.row_slot_bytes as u64);
    }
}

unsafe fn buf_recycle(b: *mut CPartBuf) -> Result<(), SiftError> {
    // SAFETY: `b` is a valid `SiftPartBuf`.
    unsafe {
        if (*b).cap > STREAM_KEEP_BUF_BYTES {
            scope_free((*b).data.cast());
            *b = CPartBuf {
                data: ptr::null_mut(),
                len: 0,
                cap: 0,
            };
        }
        sift_f2d_gran_part_buf_reset(b);
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_saux_part_buf_reserve(b, 1, &mut eb), &eb)
    }
}

unsafe fn shared_dict_col(w: CStreamPtr, c: usize) -> *const c_void {
    // SAFETY: `w` is a valid `SiftPartStreamWriter` and `c < ncols`.
    unsafe {
        let sh = *w.shared();
        if sh.is_null() {
            return ptr::null();
        }
        let col = &*(*w.gcols()).add(c);
        if col.kind == SIFT_CELL_STR as i32 && !col.s.is_null() {
            *shared_dicts(sh).add(c)
        } else {
            ptr::null()
        }
    }
}

unsafe fn dict_codes(w: CStreamPtr, c: usize, cnt: c_int) -> Result<*mut u32, SiftError> {
    // SAFETY: `w` is a valid `SiftPartStreamWriter` with non-null `shared` and dict for column `c`.
    unsafe {
        let col = &*(*w.gcols()).add(c);
        let nv = if col.group1 > 0 {
            *(*(*w.gcols()).add(col.group1 as usize - 1))
                .eoff
                .add(cnt as usize) as usize
        } else {
            cnt as usize
        };
        let sh = *w.shared();
        if (*(*w.dict_seen()).add(c)).is_null() {
            let nwords = (shared_dict_count(sh, c) as usize).div_ceil(64);
            *(*w.dict_seen()).add(c) = scope_alloc(nwords * 8, true)?.cast::<u64>();
        }
        let seen = *(*w.dict_seen()).add(c);
        let dcbuf = (*w.dcodes()).add(c);
        sift_f2d_gran_part_buf_reset(dcbuf);
        crate::guard::host_try(|eb| {
            sift_r3_saux_part_buf_reserve(dcbuf, (nv.max(1) as u64) * 4, eb)
        })?;
        let dc = (*dcbuf).data.cast::<u32>();
        for i in 0..nv {
            let is_null = !col.isnull.is_null() && *col.isnull.add(i);
            let code = if is_null {
                0
            } else {
                shared_dict_code_impl(&*sh, c, *col.s.add(i), *col.slen.add(i))?
            };
            *dc.add(i) = code;
            if !is_null {
                *seen.add((code >> 6) as usize) |= 1u64 << (code & 63);
            }
        }
        Ok(dc)
    }
}

pub(crate) unsafe fn stream_flush_granule_impl(w: CStreamPtr) -> Result<(), SiftError> {
    // SAFETY: `w` is a valid `SiftPartStreamWriter`.
    unsafe {
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(*w.cx());
        let res = (|| -> Result<(), SiftError> {
            let rb = *w.gbuf();
            let cnt = (*rb).n;
            if cnt == 0 {
                return Ok(());
            }
            let f = *w.rel_info();
            let nc = (*f).ncols;
            let spec = f2rel_spec(f);
            let g = *w.ngranules();
            let mut eb = SiftErrBuf::zeroed();

            if !*w.has_kmin() {
                ptr::copy_nonoverlapping(
                    (*rb).keys.cast::<u8>(),
                    (*w.kmin()).as_mut_ptr(),
                    SIFT_BOUND_BYTES,
                );
                *w.has_kmin() = true;
            }
            ptr::copy_nonoverlapping(
                (*rb).keys.add((cnt - 1) as usize).cast::<u8>(),
                (*w.kmax()).as_mut_ptr(),
                SIFT_BOUND_BYTES,
            );
            if cnt >= 64 {
                crate::guard::host_try(|eb| {
                    sift_r3_bs_rowbuf_cluster_gated_try(rb, spec, *w.tier(), w.cluster_gate(), eb)
                })?;
            }

            ensure_gran_arrays_impl(w, g)?;
            let mut rows0: CRows = core::mem::zeroed();
            crate::guard::host_try(|eb| {
                sift_r3_bs_rowbuf_rows_try(rb, *w.gcols(), spec, &mut rows0, eb)
            })?;

            let sh = *w.shared();
            for c in 0..nc as usize {
                let promo = if !sh.is_null() {
                    let p = shared_promos(sh).add(c);
                    if (*p).kind != SIFT_PROMO_NONE {
                        p
                    } else {
                        ptr::null()
                    }
                } else {
                    ptr::null()
                };
                col_in_set_promo((*w.gcols()).add(c), promo);
                if !shared_dict_col(w, c).is_null() {
                    (*(*w.gcols()).add(c)).dcode = dict_codes(w, c, cnt)?;
                }
            }

            if (*w.agg_totals()).is_null() && g == 0 {
                let mut ver = 0u16;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_part_write_version_try(*w.rel(), 0, &mut ver, eb)
                })?;
                if ver >= SIFT_PARTHDR_VERSION_2_3 {
                    let mut at = ptr::null_mut();
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_agg_totals_begin_try(nc, *w.gcols(), 16, &mut at, eb)
                    })?;
                    *w.agg_totals() = at;
                }
            }

            let mut sum = CGranuleSummaryState {
                pmin: *w.pmin(),
                pmax: *w.pmax(),
                unfrozen: *w.unfrozen(),
                _pad0: [0; 7],
                range_zones: w.range_zones(),
                tstride: w.tstride(),
                excs: w.excs(),
                vers: w.vers(),
                col_stats: *w.col_stats(),
                mstats: *w.mstats(),
                agg_totals: *w.agg_totals(),
                comp_bytes: *w.gdata_comp_bytes(),
            };

            if *w.want_preagg() && (*w.pa()).is_null() && g == 0 {
                let mut plan_buf = vec![0u8; SIFT_PREAGG_PLAN_SIZE];
                let gs0 = [0, cnt];
                let dicts_ptr = if !sh.is_null() {
                    shared_dicts(sh)
                } else {
                    ptr::null()
                };
                let mut ok = false;
                crate::guard::host_try(|eb| {
                    sift_r3_p1_preagg_v2_plan_try(
                        (&rows0 as *const CRows).cast(),
                        dicts_ptr.cast(),
                        gs0.as_ptr(),
                        1,
                        plan_buf.as_mut_ptr().cast(),
                        &mut ok,
                        eb,
                    )
                })?;
                if ok {
                    begin_preagg_with_plan(w, plan_buf.as_ptr().cast())?;
                }
            }

            let is_cold = *w.tier() >= crate::r3_f2_gp_ffi::granule_abi::SIFT_TIER_WARM_L1;
            let mut framed_large = false;
            if (*spec).ncol_ids == 0
                && is_cold
                && !(*w.rel()).is_null()
                && cnt >= SIFT_FRAME_ROWS * 2
            {
                let mut minor = 0u32;
                crate::guard::host_try(|eb| sift_r3_saux_meta_minor(*w.rel(), &mut minor, eb))?;
                framed_large = minor >= u32::from(SIFT_F2_FMT_2_4);
            }
            let mut gi = CGranuleIn {
                nrows: cnt,
                ncols: nc,
                tid: (*rb).tid,
                cols: *w.gcols(),
                min_xid: 0,
                max_xid: 0,
                row_base: *w.total_rows(),
                all_frozen: false,
                _pad0: [0; 3],
                compress_alg: (*spec).compress_alg,
                tier: *w.tier(),
                _pad1: 0,
                dicts: if !sh.is_null() {
                    shared_dicts(sh).cast()
                } else {
                    ptr::null()
                },
                part_fsst: if !sh.is_null() {
                    shared_codecs_fsst(sh)
                } else {
                    ptr::null()
                },
                part_cdict: if !sh.is_null() {
                    shared_codecs_cdict(sh)
                } else {
                    ptr::null()
                },
                framed: (*spec).ncol_ids > 0 && is_cold,
                framed_large,
                _pad2: [0; 6],
            };
            sift_r3_bs_granule_xid_bounds((*rb).xmin, cnt, &mut gi);

            {
                let g_old = sift_r3_mcxt_current();
                sift_r3_mcxt_switch(*w.granule_cx());
                let gres = (|| -> Result<(), SiftError> {
                    let nchunks = nc + 1;
                    for c in 0..nchunks as usize {
                        crate::guard::host_try(|eb| {
                            sift_r3_bs_granule_chunk_put_buf_try(
                                (*w.chunk_bodies()).add(c),
                                (*w.chunk_refs()).add(c),
                                &gi,
                                c as c_int,
                                eb,
                            )
                        })?;
                    }
                    sift_f2d_gran_part_buf_reset(w.granule_enc());
                    check_host(
                        sift_r3_bs_granule_assemble_buf_try(
                            w.granule_enc(),
                            &gi,
                            *w.chunk_bodies(),
                            *w.chunk_refs(),
                            (*w.dir()).add(g as usize),
                            &mut eb,
                        ),
                        &eb,
                    )
                })();
                sift_r3_mcxt_switch(g_old);
                gres?;
            }

            let enc = *w.granule_enc();
            let gdesc = (*w.dir()).add(g as usize);
            (*gdesc).data_off = *w.gdata_bytes();
            *w.gdata_bytes() += enc.len;
            stream_write_bytes_impl(w, enc.data, enc.len, false, 0)?;

            if !(*w.pa()).is_null() {
                if g >= *w.pa_cap() {
                    let old_cap = *w.pa_cap();
                    let new_cap = if old_cap > u32::MAX / 2 {
                        (g + 1).max(old_cap)
                    } else {
                        (old_cap * 2).max(g + 1)
                    };
                    crate::guard::host_try(|eb| sift_r3_bs_preagg_grow_try(*w.pa(), new_cap, eb))?;
                    *w.pa_cap() = new_cap;
                }
                let mut added = false;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_preagg_add_granule_try(
                        *w.pa(),
                        g,
                        *w.gcols(),
                        cnt,
                        gi.dicts.cast(),
                        enc.len,
                        &mut added,
                        eb,
                    )
                })?;
                (*gdesc).flags |=
                    SIFT_GDESC_HAS_PREAGG | if added { 0 } else { SIFT_GDESC_PREAGG_SKIP };
            }

            crate::guard::host_try(|eb| {
                sift_r3_bs_derived_add_try(
                    *w.derived(),
                    g,
                    *w.gcols(),
                    cnt,
                    gi.dicts.cast(),
                    enc.len,
                    eb,
                )
            })?;

            *w.tid_min() = if g == 0 {
                (*gdesc).tid_min
            } else {
                (*w.tid_min()).min((*gdesc).tid_min)
            };
            *w.tid_max() = if g == 0 {
                (*gdesc).tid_max
            } else {
                (*w.tid_max()).max((*gdesc).tid_max)
            };

            crate::guard::host_try(|eb| {
                sift_r3_bs_granule_summarize_try(
                    g,
                    cnt,
                    nc,
                    &gi,
                    *w.gcols(),
                    enc.data,
                    gdesc,
                    (*w.tix()).add(g as usize),
                    (*w.tid_end()).add(g as usize),
                    (*w.zones()).add((g as usize) * (nc as usize)),
                    1,
                    *w.range_types(),
                    (*spec).time_col,
                    (*w.tstride_off()).add(g as usize),
                    (*rb).xmin,
                    (*rb).cmin,
                    gi.dicts.cast(),
                    &mut sum,
                    eb,
                )
            })?;
            *w.pmin() = sum.pmin;
            *w.pmax() = sum.pmax;
            *w.unfrozen() = sum.unfrozen;
            *w.gdata_comp_bytes() = sum.comp_bytes;

            crate::guard::host_try(|eb| sift_r3_stream_km_add(w.0.cast(), *w.gcols(), cnt, eb))?;
            if !(*w.daymask()).is_null() {
                let tc = ((*spec).time_cols[0] - 1) as usize;
                crate::guard::host_try(|eb| {
                    sift_r3_bs_daymask_add_try(*w.daymask(), (*w.gcols()).add(tc), cnt, eb)
                })?;
            }
            crate::guard::host_try(|eb| {
                sift_r3_stream_skip_add(w.0.cast(), g, *w.gcols(), cnt, eb)
            })?;
            crate::guard::host_try(|eb| {
                sift_r3_stream_point_add(w.0.cast(), g, *w.gcols(), cnt, eb)
            })?;
            if *w.has_kll() {
                let kn = *w.kll_cols().cast::<c_int>();
                let kcol = w.kll_cols().add(4).cast::<u16>();
                for s in 0..kn {
                    let col_i = *kcol.add(s as usize) as usize;
                    crate::guard::host_try(|eb| {
                        sift_r3_bs_kll_add_col_try(
                            *w.kll(),
                            s,
                            (*w.gcols()).add(col_i),
                            cnt as u32,
                            eb,
                        )
                    })?;
                }
            }
            if !(*w.uniq_filter()).is_null() {
                crate::guard::host_try(|eb| {
                    sift_r3_bs_uniq_filter_add_try(*w.uniq_filter(), *w.gcols(), nc, cnt as u32, eb)
                })?;
            }

            *w.ngranules() += 1;
            *w.total_rows() += cnt as u64;
            sift_r3_rb_ctx_reset(*w.granule_cx());
            for c in 0..=(nc as usize) {
                buf_recycle((*w.chunk_bodies()).add(c))?;
            }
            buf_recycle(w.granule_enc())?;
            build_rowbuf_reset_impl(rb);
            *w.gbuf_str_bytes() = 0;
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        res
    }
}
