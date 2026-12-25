//! Rust orchestration for Format 1 index build page flush, scope report, from-index wbuf
//! conversion, and spill start (`f1_pg_build.c` / `f1_pg_build_btree.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::Ordering;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{
    SiftColRowC, SiftColRowRefC, sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset,
};
use crate::flip2_f1::batch_copy::{
    sift_cbatch_kinds_exact, sift_cbatch_row, sift_cbatch_row_free, sift_rs_cbatch_add_ver,
};
use crate::flip2_f1::order_bound::sift_colk_unit_rows;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip7_core_root::extent::SiftExtent;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_check_interrupts, sift_cpg_ereport_msg, sift_cpg_mcxt_create,
    sift_cpg_mcxt_mem_alloc_rec, sift_cpg_mcxt_switch, sift_cpg_mem_assert, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_store_imm_extents, sift_cpg_store_new_gen, sift_cpg_strinfo_init,
    sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset,
};
use crate::r3_f1_bm_ffi::build::ColRangesC;
use crate::r3_f1_bm_ffi::build::open_orch::{
    BuildWriterEnvC, ColOpenRs, open_take_inner, sift_rs_colb_open_forced, sift_rs_colb_open_plan,
    sift_rs_colb_range_of_row,
};
use crate::r3_f1_bm_ffi::build::orch::{sift_rs_colb_spill_batch, sift_rs_colb_spill_row_bytes};
use crate::r3_f1_bm_ffi::build::ranges::{sift_rs_bld_count_text, sift_rs_colb_ranges_cut};
use crate::r3_f1_bm_ffi::build::run::sift_rs_colb_budget;
use crate::r3_f1_bm_ffi::order::sift_rs_colk_write;
use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;
use crate::r3_f1_bm_ffi::root::rowfile_driver_ffi::sift_rs_rowfile_create;
use crate::r3_f1_bm_ffi::root::spool_driver_ffi::{
    sift_rs_chunkplan_layer, sift_rs_chunkplan_make, sift_rs_chunkplan_row_bytes,
    sift_rs_chunkplan_rows,
};
use crate::r3_f1_bm_ffi::seg_write::begin::sift_rs_colw_begin;
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::sift_colw_set_index_rows;
use crate::r3_f1_bm_ffi::seg_write::{
    sift_rs_colw_add, sift_rs_colw_set_fill, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};
use crate::r3_f1_ws_ffi::wbuf::batches::sift_rs_cwbuf_batches;

const SIFT_ROWFILE_BLOCK_MIN: usize = 1024;
const SIFT_ROWFILE_BLOCK_MAX: usize = 32768;
const SIFT_ROWS_FILE: c_int = 1;
const SIFT_SEG_ROOTS: u16 = 0x0004;
const SIFT_COL_FORMAT_TAGS: c_int = 4;
const SIFT_CHUNKPLAN_ROWS: usize = 65536;
const PG_NOTICE: c_int = 18;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_test_col_spool_est_bytes: c_int;
    static mut sift_test_col_spool_ranges: c_int;
}

fn emit_notice(msg: &str) -> Result<(), SiftError> {
    let cmsg = CString::new(msg).unwrap_or_default();
    host_try(|eb| unsafe {
        sift_cpg_ereport_msg(PG_NOTICE, cmsg.as_ptr(), ptr::null(), ptr::null(), eb)
    })
}

/// Checks whether rollup bytes are non-zero and emits the rollup size NOTICE (`colb_scope_say_rollup`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_scope_say_rollup(
    index: *mut c_void,
    fname: *const c_char,
    opt: *const c_char,
    mcxt: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    total_bytes: f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let opt_s = unsafe { CStr::from_ptr(opt) }.to_str().unwrap_or("");
        if opt_s.is_empty()
            || opt_s.eq_ignore_ascii_case("off")
            || opt_s.eq_ignore_ascii_case("auto")
        {
            return Ok(());
        }
        let cols = opt_s
            .strip_prefix("auto:")
            .map(|r| r.trim_start_matches(' '))
            .unwrap_or(opt_s);
        let mut bytes = 0.0f64;
        host_try(|eb| unsafe {
            crate::r3_f1_bm_ffi::build::orch::sift_rs_colb_scope_rollup_bytes(
                index, mcxt, segs, nsegs, &mut bytes, eb,
            )
        })?;
        if bytes == 0.0 {
            return Ok(());
        }
        let nm = unsafe { CStr::from_ptr(fname) }.to_str().unwrap_or("");
        let msg = if total_bytes >= 1_000_000.0 {
            format!(
                "sift_col index \"{nm}\": the rollup of the rows ({cols}) takes {:.1} MB of the index (+{:.1}%)",
                bytes / 1e6,
                100.0 * bytes / (total_bytes - bytes)
            )
        } else {
            format!(
                "sift_col index \"{nm}\": the rollup of the rows ({cols}) is kept in the units and key groups"
            )
        };
        emit_notice(&msg)?;
        Ok(())
    })
}

/// Rust implementation of `r3_flush_page` (sorts page rows by TID and routes to open or batch).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_flush_page(
    rows: *mut SiftColRowC,
    nrows: c_int,
    sb_shift: u32,
    open_io: *mut *mut ColOpenRs,
    open_env: *const BuildWriterEnvC,
    batch_io: *mut *mut SiftColBatchC,
    flush_batch_cb: unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    flush_ctx: *mut c_void,
    pagecxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nrows <= 0 {
            return Ok(());
        }
        let slice = unsafe { core::slice::from_raw_parts_mut(rows, nrows as usize) };
        slice.sort_by_key(|r| {
            let blk = (u32::from(r.tid.bi_hi) << 16) | u32::from(r.tid.bi_lo);
            (blk, r.tid.ip_posid)
        });
        for row in slice.iter() {
            let open = if open_io.is_null() {
                ptr::null_mut()
            } else {
                unsafe { *open_io }
            };
            if !open.is_null() {
                unsafe { open_take_inner(&*open_env, &mut *open, row)? };
                continue;
            }
            let blk = (u32::from(row.tid.bi_hi) << 16) | u32::from(row.tid.bi_lo);
            let sb = blk >> sb_shift;
            let mut b = unsafe { *batch_io };
            if unsafe { (*b).nrows > 0 && (*b).sb != sb } {
                host_try(|eb| unsafe { flush_batch_cb(flush_ctx, eb) })?;
                b = unsafe { *batch_io };
            }
            if unsafe { (*b).nrows == 0 && (*b).sb != sb } {
                unsafe { sift_cbatch_reset(b, sb) };
            }
            host_try(|eb| unsafe { sift_rs_cbatch_add_ver(b, row, 0, 0, eb) })?;
        }
        host_try(|eb| unsafe { sift_host_pg_mcxt_reset(pagecxt, eb) })?;
        host_try(|eb| unsafe { sift_cpg_check_interrupts(eb) })?;
        Ok(())
    })
}

fn fmt_count(n: u64) -> String {
    let mut buf = [0u8; 32];
    unsafe { sift_rs_bld_count_text(n, buf.as_mut_ptr().cast(), buf.len()) };
    unsafe { CStr::from_ptr(buf.as_ptr().cast()) }
        .to_string_lossy()
        .into_owned()
}

/// Rust implementation of `sift_rs_scope_refuse` error formatting.
pub(crate) fn scope_refuse_err(
    what: &str,
    limit: f64,
    entries: u64,
    rows: u64,
    estimated: bool,
    before: f64,
    added: f64,
) -> SiftError {
    let eb1 = fmt_count(entries);
    let eb2 = fmt_count(rows);
    let about = if estimated { "about " } else { "" };
    let growth = if before >= 1_000_000.0 {
        format!(
            " and would grow the index from {:.1} MB to {:.1} MB (+{:.0}%)",
            before / 1e6,
            (before + added) / 1e6,
            100.0 * added / before
        )
    } else {
        String::new()
    };
    let per_row = (entries as f64) / (rows as f64);
    let est_s = if estimated { ", from a sample" } else { "" };
    SiftError::Limit {
        msg: format!(
            "scope \"{what}\": {about}{eb1} entries for {about}{eb2} rows ({per_row:.2} per row{est_s}) is over the limit of {limit} entries a row{growth}"
        ),
        detail: String::new(),
        hint: "Above it the join answers the scope reads (the entity path); a count or a sum by key is cheaper from a table of them (docs/INDEX-RECIPES.md). max_multiplicity(n) in the scope option raises the limit, as SET sift.scope_max_multiplicity does for the next declaration.".into(),
    }
}

/// Checks multiplicity limit and emits scope build NOTICE (`sift_scope_report`).
///
/// # Safety
/// `what` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_scope_report_msg(
    what: *const c_char,
    limit: f64,
    rows: u64,
    entries: u64,
    before: u64,
    added: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ws = unsafe { CStr::from_ptr(what) }.to_str().unwrap_or("");
        let per_row = if rows > 0 {
            (entries as f64) / (rows as f64)
        } else {
            0.0
        };
        if per_row > limit {
            return Err(scope_refuse_err(
                ws,
                limit,
                entries,
                rows,
                false,
                before as f64,
                added as f64,
            ));
        }
        let eb1 = fmt_count(entries);
        let eb2 = fmt_count(rows);
        let msg = if before >= 1_000_000 {
            format!(
                "scope \"{ws}\": {eb1} entries for {eb2} rows ({per_row:.2} per row); the index grows from {:.1} MB to {:.1} MB (+{:.0}%)",
                (before as f64) / 1e6,
                ((before + added) as f64) / 1e6,
                100.0 * (added as f64) / (before as f64)
            )
        } else {
            format!("scope \"{ws}\": {eb1} entries for {eb2} rows ({per_row:.2} per row)")
        };
        emit_notice(&msg)?;
        Ok(())
    })
}

/// Rust implementation of `colb_old_build` write-buffer-to-segment conversion loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_old_build_bufs(
    index: *mut c_void,
    view: *mut c_void,
    wt: *mut c_void,
    cx: *mut HostMemCtx,
    sc: *const SiftColSchema,
    pol: *const c_void,
    pagg: *const SiftCPaggSpecC,
    cut: *const c_int,
    ncut: c_int,
    key_cut: bool,
    track: bool,
    buffers: *const SiftSegEntry,
    nbuffers: c_int,
    in_segs: *mut SiftSegEntry,
    nin_io: *mut c_int,
    fill_begin_cb: unsafe extern "C" fn(
        *mut c_void,
        *mut HostMemCtx,
        u64,
        *mut *mut c_void,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    fill_end_cb: unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    run_rows_cb: unsafe extern "C" fn(*mut c_void, *const *mut SiftColBatchC, c_int) -> u32,
    set_xstamp_cb: unsafe extern "C" fn(*mut SiftSegEntry, *const c_void),
    rel_out: *mut *mut SiftExtent,
    nrel_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut rel: Vec<SiftExtent> = Vec::new();
        let b1 = unsafe { sift_rs_colb_budget(1) };
        for i in 0..(nbuffers.max(0) as usize) {
            let mut run = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_cpg_mcxt_create(
                    cx,
                    c"sift_col from-index buffer".as_ptr(),
                    false,
                    &mut run,
                    eb,
                )
            })?;
            let step = (|| -> Result<(), SiftError> {
                let mut xw = [0u32; 4];
                let mut nb: c_int = 0;
                let mut bs: *mut *mut SiftColBatchC = ptr::null_mut();
                let be = unsafe { buffers.add(i) };
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_batches(
                        view,
                        be.cast(),
                        sc,
                        run,
                        &mut nb,
                        xw.as_mut_ptr().cast(),
                        &mut bs,
                        eb,
                    )
                })?;
                if nb > 0 {
                    let mut fmt = sift_col_format_minor.load(Ordering::Relaxed);
                    let mut br = 0u64;
                    for j in 0..(nb as usize) {
                        let bj = unsafe { *bs.add(j) };
                        br += u64::from(unsafe { (*bj).nrows });
                        if !unsafe { sift_cbatch_kinds_exact(bj) } {
                            fmt = fmt.min(SIFT_COL_FORMAT_TAGS);
                        }
                    }
                    let mut seg_gen = 0u64;
                    host_try(|eb| unsafe { sift_cpg_store_new_gen(index, &mut seg_gen, eb) })?;
                    let mut w = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_rs_colw_begin(wt, seg_gen, sc, pol.cast(), fmt, run, b1, &mut w, eb)
                    })?;
                    let mut fl = ptr::null_mut();
                    host_try(|eb| unsafe { fill_begin_cb(index, run, br, &mut fl, eb) })?;
                    if !fl.is_null() {
                        host_try(|eb| unsafe { sift_rs_colw_set_fill(w, fl.cast(), eb) })?;
                    }
                    unsafe { sift_colw_set_index_rows(w, br) };
                    host_try(|eb| unsafe { sift_rs_colw_set_preagg(w, pagg, eb) })?;
                    if key_cut {
                        let aim = unsafe { run_rows_cb(index, bs, nb) };
                        host_try(|eb| unsafe { sift_rs_colw_set_keyed(w, aim, cut, ncut, eb) })?;
                        let mut wr = 0i32;
                        host_try(|eb| unsafe {
                            sift_rs_colk_write(
                                w.cast(),
                                bs,
                                nb,
                                sc,
                                cut,
                                ncut,
                                sift_colk_unit_rows(aim),
                                run,
                                0,
                                &mut wr,
                                eb,
                            )
                        })?;
                    } else {
                        for j in 0..(nb as usize) {
                            let bj = unsafe { *bs.add(j) };
                            host_try(|eb| unsafe { sift_rs_colw_add(w, bj, eb) })?;
                        }
                    }
                    let idx = unsafe { *nin_io };
                    let dst = unsafe { in_segs.add(idx as usize) };
                    host_try(|eb| unsafe { sift_rs_colw_finish(w, dst, eb) })?;
                    unsafe { (*dst).flags |= (*be).flags & SIFT_SEG_ROOTS };
                    host_try(|eb| unsafe { fill_end_cb(fl, eb) })?;
                    if track {
                        unsafe { set_xstamp_cb(dst, xw.as_ptr().cast()) };
                    }
                    let mut k: c_int = 0;
                    let mut exts = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_cpg_store_imm_extents(index, dst, &mut k, &mut exts, eb)
                    })?;
                    if k > 0 {
                        rel.extend_from_slice(unsafe {
                            core::slice::from_raw_parts(exts, k as usize)
                        });
                    }
                    unsafe { *nin_io = idx + 1 };
                }
                Ok(())
            })();
            let del = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(run, eb) });
            step?;
            del?;
        }
        if !rel.is_empty() {
            let mut p = ptr::null_mut();
            let sz = rel.len() * size_of::<SiftExtent>();
            host_try(|eb| unsafe { sift_cpg_palloc(cx, sz, false, &mut p, eb) })?;
            unsafe { ptr::copy_nonoverlapping(rel.as_ptr(), p.cast(), rel.len()) };
            unsafe {
                *rel_out = p.cast();
                *nrel_out = rel.len() as c_int;
            }
        } else {
            unsafe {
                *rel_out = ptr::null_mut();
                *nrel_out = 0;
            }
        }
        Ok(())
    })
}

/// Rust helper for `colb_spill_start` (probing open units, cutting ranges, making chunkplan/rowfiles,
/// draining held batches, and emitting the NOTICE or limit error).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_spill_start_run(
    index: *mut c_void,
    final_name: *const c_char,
    cxt: *mut HostMemCtx,
    heldcxt: *mut HostMemCtx,
    sc: *const SiftColSchema,
    leaf: c_int,
    scope_leaf: c_int,
    budget: usize,
    run_cap: usize,
    entries: u64,
    ksample: *const i64,
    nksample: u32,
    held: *const *mut SiftColBatchC,
    nheld: c_int,
    held_rows: u64,
    open_ok: bool,
    fits_cb: unsafe extern "C" fn(f64, *mut f64, *mut f64) -> bool,
    run_rows_cb: unsafe extern "C" fn(*mut c_void, *const *mut SiftColBatchC, c_int) -> u32,
    g_out: *mut ColRangesC,
    open_out: *mut *mut ColOpenRs,
    scx_out: *mut *mut HostMemCtx,
    plan_out: *mut *mut c_void,
    chunks_out: *mut *mut *mut c_void,
    files_out: *mut *mut *mut c_void,
    rows_out: *mut *mut u64,
    scratch_out: *mut StringInfoDataC,
    spill_aim_io: *mut u32,
    spill_run_rows_out: *mut u64,
    started_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { *started_out = false };
        let fname = unsafe { CStr::from_ptr(final_name) }.to_str().unwrap_or("");
        let held_bytes = unsafe { sift_cpg_mcxt_mem_alloc_rec(heldcxt, true) };
        let spill_row_bytes = |blk: usize| -> Result<f64, SiftError> {
            let mut scr = StringInfoDataC {
                data: ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
            };
            host_try(|eb| unsafe { sift_cpg_strinfo_init((&raw mut scr).cast(), eb) })?;
            let mut pr = 0.0f64;
            let res = host_try(|eb| unsafe {
                sift_rs_colb_spill_row_bytes(
                    sc,
                    held.cast(),
                    nheld,
                    held_rows,
                    blk,
                    &mut scr,
                    &mut pr,
                    eb,
                )
            });
            unsafe { sift_cpg_pfree(scr.data.cast()) };
            res?;
            Ok(pr)
        };
        if open_ok {
            let mut need = 0.0f64;
            let mut lim = 0.0f64;
            let mut rm = 0.0f64;
            let forced = sift_rs_colb_open_forced();
            let try_open = if forced {
                true
            } else {
                need = spill_row_bytes(SIFT_ROWFILE_BLOCK_MAX)? * (entries as f64);
                !unsafe { fits_cb(need, &mut lim, &mut rm) }
            };
            if try_open {
                let aim = unsafe { run_rows_cb(index, held, nheld) };
                unsafe { *spill_aim_io = aim };
                let urows = sift_colk_unit_rows(aim);
                let mut ocx = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_cpg_mcxt_create(
                        cxt,
                        c"sift_col build open unit probe".as_ptr(),
                        true,
                        &mut ocx,
                        eb,
                    )
                })?;
                let x = unsafe { sift_cbatch_create(ocx, sc) };
                unsafe {
                    (*x).keyed = true;
                    (*x).unsorted = true;
                }
                let mut row = MaybeUninit::<SiftColRowC>::zeroed();
                let mut probe_err = Ok(());
                'outer: for i in 0..(nheld.max(0) as usize) {
                    let src = unsafe { *held.add(i) };
                    let nr = unsafe { (*src).nrows };
                    for r in 0..nr {
                        if unsafe { (*x).nrows } >= urows {
                            break 'outer;
                        }
                        unsafe { sift_cbatch_row(src, r, row.as_mut_ptr()) };
                        if let Err(e) = host_try(|eb| unsafe {
                            sift_rs_cbatch_add_ver(x, row.as_ptr(), 0, 0, eb)
                        }) {
                            probe_err = Err(e);
                            break 'outer;
                        }
                    }
                }
                unsafe { sift_cbatch_row_free(row.as_mut_ptr()) };
                let raw_u = (unsafe { sift_cpg_mcxt_mem_alloc_rec(ocx, true) } as f64)
                    * f64::from(urows)
                    / f64::from(unsafe { (*x).nrows }.max(1));
                let del = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(ocx, eb) });
                probe_err?;
                del?;
                let pk_u = spill_row_bytes(SIFT_ROWFILE_BLOCK_MAX)? * f64::from(urows)
                    + (SIFT_ROWFILE_BLOCK_MAX as f64);
                let nr_open = (((budget / 4) as f64) / raw_u).max(1.0) as c_int;
                let mut op = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_rs_colb_open_plan(
                        cxt, sc, budget, entries, ksample, nksample, leaf, urows, raw_u, pk_u,
                        nr_open, &mut op, eb,
                    )
                })?;
                if !op.is_null() {
                    if !forced {
                        let allow = (if lim < 0.0 { rm } else { lim })
                            .min(if rm < 0.0 { lim } else { rm })
                            .max(0.0);
                        let msg = CString::new(format!(
                            "sift_col index \"{fname}\": no room for the key ranges' files, every key range is an open unit"
                        ))
                        .unwrap_or_default();
                        let det = CString::new(format!(
                            "The key ranges need about {:.0} MB of temporary files, {:.0} MB are allowed.",
                            need / 1_048_576.0,
                            allow / 1_048_576.0
                        ))
                        .unwrap_or_default();
                        let hint = c"SET sift.col_build_source = heap reads the heap, as releases before 5.1 did.";
                        host_try(|eb| unsafe {
                            sift_cpg_ereport_msg(
                                PG_NOTICE,
                                msg.as_ptr(),
                                det.as_ptr(),
                                hint.as_ptr(),
                                eb,
                            )
                        })?;
                    }
                    unsafe {
                        *open_out = op;
                        *started_out = true;
                    }
                    return Ok(());
                }
            }
        }
        let run_rows = ((held_rows as f64)
            * ((run_cap as f64) / (held_bytes.max(1) as f64)).min(1.0))
        .max(1.0) as u64;
        let nr_raw = ((4.0 * (entries as f64)) / (run_rows as f64)).ceil() as c_int;
        if nr_raw < 3 || nksample < (nr_raw as u32) * 8 {
            return Ok(());
        }
        let nr = nr_raw.min(512);
        let mut ok_cut = false;
        let def_ptr = unsafe { (*sc).cols.add(leaf as usize) }.cast();
        host_try(|eb| unsafe {
            sift_rs_colb_ranges_cut(
                cxt,
                g_out,
                leaf,
                def_ptr,
                nr,
                ksample,
                nksample,
                &mut ok_cut,
                eb,
            )
        })?;
        if !ok_cut {
            return Ok(());
        }
        let gn = unsafe { (*g_out).n.max(0) as usize };
        let mut plan: *mut c_void = ptr::null_mut();
        if scope_leaf < 0 {
            let mut cnt = vec![0u64; gn.max(1)];
            for i in 0..(nheld.max(0) as usize) {
                let ba = unsafe { *held.add(i) };
                for r in 0..unsafe { (*ba).nrows } {
                    let rg = unsafe { sift_rs_colb_range_of_row(g_out, ba, r) }.max(0) as usize;
                    cnt[rg] += 1;
                }
            }
            let mut most = 0usize;
            for i in 1..gn {
                if cnt[i] > cnt[most] {
                    most = i;
                }
            }
            let mut refs = Vec::with_capacity(SIFT_CHUNKPLAN_ROWS);
            'collect: for i in 0..(nheld.max(0) as usize) {
                let ba = unsafe { *held.add(i) };
                for r in 0..unsafe { (*ba).nrows } {
                    if refs.len() >= SIFT_CHUNKPLAN_ROWS {
                        break 'collect;
                    }
                    if unsafe { sift_rs_colb_range_of_row(g_out, ba, r) } as usize == most {
                        refs.push(SiftColRowRefC { b: ba, row: r });
                    }
                }
            }
            host_try(|eb| unsafe {
                sift_rs_chunkplan_make(
                    sc,
                    refs.as_ptr(),
                    refs.len() as u32,
                    gn as c_int,
                    budget,
                    &mut plan,
                    eb,
                )
            })?;
        }
        let block =
            (budget / (gn.max(1) * 2)).clamp(SIFT_ROWFILE_BLOCK_MIN, SIFT_ROWFILE_BLOCK_MAX);
        let row_b = if !plan.is_null() {
            unsafe { sift_rs_chunkplan_row_bytes(plan) }
        } else {
            spill_row_bytes(block)?
        };
        let need = row_b * (entries as f64);
        let mut lim = 0.0f64;
        let mut rm = 0.0f64;
        if !unsafe { fits_cb(need, &mut lim, &mut rm) } {
            let lim_s = if lim < 0.0 {
                "any size".to_string()
            } else {
                format!("{:.0} MB", lim / 1_048_576.0)
            };
            let rm_s = if rm < 0.0 {
                "any size".to_string()
            } else {
                format!("{:.0} MB", rm / 1_048_576.0)
            };
            return Err(SiftError::Limit {
                msg: format!(
                    "sift_col index \"{fname}\": the rows of the build need about {:.0} MB of temporary files",
                    need / 1_048_576.0
                ),
                detail: format!(
                    "temp_file_limit allows {lim_s}, and the temporary tablespaces have room for {rm_s} (half of what they have free)."
                ),
                hint: "Raise temp_file_limit, set temp_tablespaces to a disk with more room, or free space on it.".into(),
            });
        }
        unsafe {
            *spill_run_rows_out = run_rows;
            *spill_aim_io = run_rows_cb(index, held, nheld);
        }
        let mut scx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(cxt, c"sift_col build spool".as_ptr(), true, &mut scx, eb)
        })?;
        let mut rows_p = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_palloc(cxt, gn * size_of::<u64>(), true, &mut rows_p, eb)
        })?;
        let mut chunks_p = ptr::null_mut();
        let mut files_p = ptr::null_mut();
        if !plan.is_null() {
            host_try(|eb| unsafe {
                sift_cpg_palloc(cxt, gn * size_of::<*mut c_void>(), true, &mut chunks_p, eb)
            })?;
        } else {
            let old = unsafe { sift_cpg_mcxt_switch(cxt) };
            let f_res = (|| -> Result<(), SiftError> {
                host_try(|eb| unsafe {
                    sift_cpg_palloc(cxt, gn * size_of::<*mut c_void>(), false, &mut files_p, eb)
                })?;
                host_try(|eb| unsafe { sift_cpg_strinfo_init(scratch_out.cast(), eb) })?;
                let fp = files_p.cast::<*mut c_void>();
                for i in 0..gn {
                    let mut rf = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_rs_rowfile_create(
                            sc,
                            scratch_out,
                            SIFT_ROWS_FILE,
                            block,
                            false,
                            &mut rf,
                            eb,
                        )
                    })?;
                    unsafe { *fp.add(i) = rf };
                }
                Ok(())
            })();
            unsafe { sift_cpg_mcxt_switch(old) };
            f_res?;
        }
        let b1 = unsafe { sift_rs_colb_budget(1) };
        for i in 0..(nheld.max(0) as usize) {
            let ba = unsafe { *held.add(i) };
            host_try(|eb| unsafe {
                sift_rs_colb_spill_batch(
                    g_out,
                    scx,
                    plan,
                    chunks_p.cast(),
                    files_p.cast(),
                    rows_p.cast(),
                    ba,
                    eb,
                )
            })?;
            if !plan.is_null() {
                host_try(|eb| unsafe {
                    sift_cpg_mem_assert(c"col_build_spool".as_ptr(), scx, b1, eb)
                })?;
            }
            unsafe { sift_cbatch_release(ba) };
        }
        host_try(|eb| unsafe { sift_host_pg_mcxt_reset(heldcxt, eb) })?;
        #[cfg(feature = "testing")]
        unsafe {
            sift_test_col_spool_est_bytes = need.min(c_int::MAX as f64) as c_int;
            sift_test_col_spool_ranges = gn as c_int;
        }
        let msg = if !plan.is_null() {
            let layer = unsafe { CStr::from_ptr(sift_rs_chunkplan_layer(plan)) }
                .to_str()
                .unwrap_or("cascade");
            format!(
                "sift_col index \"{fname}\": {gn} key ranges, about {:.1} MB of temporary files, in chunks of {} rows ({layer})",
                need / 1_048_576.0,
                unsafe { sift_rs_chunkplan_rows(plan) }
            )
        } else {
            format!(
                "sift_col index \"{fname}\": {gn} key ranges, about {:.1} MB of temporary files, packed in blocks",
                need / 1_048_576.0
            )
        };
        emit_notice(&msg)?;
        unsafe {
            *scx_out = scx;
            *plan_out = plan;
            *chunks_out = chunks_p.cast();
            *files_out = files_p.cast();
            *rows_out = rows_p.cast();
            *started_out = true;
        }
        Ok(())
    })
}
