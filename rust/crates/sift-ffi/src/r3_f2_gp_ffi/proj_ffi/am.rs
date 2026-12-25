//! Submodule `am` of `proj_ffi`: projection build, run spill, k-way merge heap,
//! and carried-lineage merge (`src/col/f2/proj/am.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::proj_algo::{
    ProjRunMergeHeap, proj_carried_sort_unique, proj_cell_hdr, proj_cell_hdr_decode,
    proj_merge_lineage_ok, proj_part_reusable,
};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
use sift_host::SiftError;

use super::{
    R3ProjCursor, sift_proj_cursor_close, sift_r3_proj_rowbuf_free, sift_rs_proj_cursor_next,
};
use crate::ffi_guard;
use crate::r3_f2_gp_ffi::granule_abi::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CCell, FROZEN_TRANSACTION_ID};
use crate::r3_f2_gp_ffi::{err_from_buf, raw_slice, scope_free, write_opt};

const PROJ_PART_ID: u32 = 1;

unsafe fn sift_r3_pa_rowbuf_new_try(
    layout: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // `SiftProjPartSpec::spec` is at offset 0.
    let mut rb = ptr::null_mut();
    let st = unsafe {
        crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rowbuf_new_named(
            layout.cast(),
            c"sift f2 rowbuf".as_ptr(),
            &mut rb,
            err,
        )
    };
    unsafe { *out = rb.cast() };
    st
}

unsafe fn sift_r3_pa_rowbuf_sort_try(
    rb: *mut c_void,
    layout: *const c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2_part_l0_ffi::rowbuf_sort::sift_rowbuf_sort(rb.cast(), layout.cast()) };
    SiftStatus::Ok
}

unsafe fn sift_r3_pa_rowbuf_info(rb: *const c_void, n_out: *mut c_int, mem_out: *mut u64) {
    let r = unsafe { &*rb.cast::<crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf>() };
    unsafe {
        *n_out = r.n;
        *mem_out = r.mem_bytes;
    }
}

unsafe fn sift_r3_pa_rowbuf_row(
    rb: *const c_void,
    r: c_int,
    ncols: c_int,
    tid_out: *mut u64,
    key_out: *mut u8,
    cells_out: *mut CCell,
) {
    let rbuf = unsafe { &*rb.cast::<crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf>() };
    unsafe {
        *tid_out = *rbuf.tid.add(r as usize);
        ptr::copy_nonoverlapping(
            (*rbuf.keys.add(r as usize)).as_ptr(),
            key_out,
            SIFT_BOUND_BYTES,
        );
        for c in 0..ncols {
            *cells_out.add(c as usize) =
                crate::r3_f2_gp_ffi::rowbuf_ffi::sift_rowbuf_cell(rbuf, c, r);
        }
    }
}

unsafe fn sift_r3_pa_rowbuf_add_try(
    rb: *mut c_void,
    tid: u64,
    xmin: u32,
    key: *const u8,
    cells: *const CCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rowbuf_add(
            rb.cast(),
            tid,
            xmin,
            0,
            0,
            key,
            cells,
            ptr::null(),
            err,
        )
    }
}

unsafe fn sift_r3_pa_mem_release(bytes: u64) {
    crate::r3_core_ffi::memtrack::sift_mem_release_os(bytes as usize);
}

use crate::f2d_storage_ffi::stor_pg::{
    sift_r3_pa_eval_row_try, sift_r3_pa_flush_rows_try, sift_r3_pa_merge_emit_try,
    sift_r3_pa_merge_setup_try, sift_r3_pa_spool_close, sift_r3_pa_spool_new_try,
    sift_r3_pa_spool_read_try, sift_r3_pa_spool_rewind_try, sift_r3_pa_spool_write_try,
    sift_r3_pa_write_finish_try, sift_r3_pa_write_setup_try,
};

struct SpilledRun {
    spool: *mut c_void,
    nrows: u64,
    pos: u64,
    tid: u64,
    key: [u8; SIFT_BOUND_BYTES],
    cells: Vec<CCell>,
    str_bufs: Vec<Vec<u8>>,
}

impl SpilledRun {
    fn close(&mut self) {
        if !self.spool.is_null() {
            // SAFETY: `self.spool` was created by `sift_r3_pa_spool_new_try`.
            unsafe { sift_r3_pa_spool_close(self.spool) };
            self.spool = ptr::null_mut();
        }
        self.str_bufs.clear();
    }
}

impl Drop for SpilledRun {
    fn drop(&mut self) {
        self.close();
    }
}

fn spool_write(sp: *mut c_void, data: &[u8]) -> Result<(), SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: `data` is a valid readable slice.
        unsafe { sift_r3_pa_spool_write_try(sp, data.as_ptr().cast(), data.len(), eb) }
    })
}

fn spool_read(sp: *mut c_void, dst: &mut [u8]) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: `dst` is a valid writable slice.
        unsafe { sift_r3_pa_spool_read_try(sp, dst.as_mut_ptr().cast(), dst.len(), eb) }
    })
}

fn spool_write_cell(sp: *mut c_void, kind: c_int, cell: &CCell) -> Result<(), SiftError> {
    let hdr = proj_cell_hdr(cell.isnull, cell.tag);
    spool_write(sp, &[hdr])?;
    if cell.tag != 0 {
        let xplen = if cell.xp.is_null() { 0 } else { cell.xplen };
        spool_write(sp, &xplen.to_ne_bytes())?;
        if xplen > 0 {
            // SAFETY: non-null `cell.xp` holds `xplen` bytes.
            spool_write(sp, unsafe {
                raw_slice(cell.xp.cast::<u8>(), xplen as usize)
            })?;
        }
        return Ok(());
    }
    if cell.isnull {
        return Ok(());
    }
    if kind == SIFT_CELL_INT as c_int {
        spool_write(sp, &cell.i.to_ne_bytes())?;
    } else if kind == SIFT_CELL_F8 as c_int {
        spool_write(sp, &cell.f.to_ne_bytes())?;
    } else if kind == SIFT_CELL_STR as c_int {
        spool_write(sp, &cell.slen.to_ne_bytes())?;
        if cell.slen > 0 && !cell.s.is_null() {
            // SAFETY: non-null `cell.s` holds `cell.slen` bytes.
            spool_write(sp, unsafe {
                raw_slice(cell.s.cast::<u8>(), cell.slen as usize)
            })?;
        }
    }
    Ok(())
}

fn spool_read_bytes(
    sp: *mut c_void,
    buf: &mut Vec<u8>,
    empty_ptr: *const c_char,
) -> Result<(*const c_char, u32), SiftError> {
    let mut lb = [0u8; 4];
    spool_read(sp, &mut lb)?;
    let len = u32::from_ne_bytes(lb);
    if len == 0 {
        return Ok((empty_ptr, 0));
    }
    buf.resize(len as usize, 0);
    spool_read(sp, buf)?;
    Ok((buf.as_ptr().cast::<c_char>(), len))
}

fn run_read_row(run: &mut SpilledRun, kinds: &[c_int]) -> Result<bool, SiftError> {
    if run.pos >= run.nrows {
        return Ok(false);
    }
    let mut tb = [0u8; 8];
    spool_read(run.spool, &mut tb)?;
    run.tid = u64::from_ne_bytes(tb);
    spool_read(run.spool, &mut run.key)?;
    for (c, &kind) in kinds.iter().enumerate() {
        let mut cell = CCell::default();
        let mut hb = [0u8; 1];
        spool_read(run.spool, &mut hb)?;
        let (isnull, tag) = proj_cell_hdr_decode(hb[0]);
        cell.isnull = isnull;
        cell.tag = tag;
        if tag != 0 {
            let (xp, xplen) = spool_read_bytes(run.spool, &mut run.str_bufs[c], ptr::null())?;
            cell.xp = xp;
            cell.xplen = xplen;
        } else if !isnull {
            if kind == SIFT_CELL_INT as c_int {
                let mut ib = [0u8; 8];
                spool_read(run.spool, &mut ib)?;
                cell.i = i64::from_ne_bytes(ib);
            } else if kind == SIFT_CELL_F8 as c_int {
                let mut fb = [0u8; 8];
                spool_read(run.spool, &mut fb)?;
                cell.f = f64::from_ne_bytes(fb);
            } else if kind == SIFT_CELL_STR as c_int {
                let (s, slen) = spool_read_bytes(run.spool, &mut run.str_bufs[c], c"".as_ptr())?;
                cell.s = s;
                cell.slen = slen;
            }
        }
        run.cells[c] = cell;
    }
    run.pos += 1;
    Ok(true)
}

fn flush_rows_buf(
    index: *mut c_void,
    layout: *const c_void,
    source: *const c_void,
    rows: &mut *mut c_void,
    part_writer: &mut *mut c_void,
    part_gen: &mut u64,
    budget: u64,
) -> Result<(), SiftError> {
    let mut next_rows = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: flushes sorted/clustered `*rows` into `part_writer` and returns fresh rowbuf.
        unsafe {
            sift_r3_pa_flush_rows_try(
                index,
                layout,
                source,
                *rows,
                part_writer,
                part_gen,
                budget,
                &mut next_rows,
                eb,
            )
        }
    })?;
    *rows = next_rows;
    Ok(())
}

fn spill_run_impl(
    rows: &mut *mut c_void,
    layout: *const c_void,
    kinds: &[c_int],
    budget: u64,
    runs: &mut Vec<SpilledRun>,
) -> Result<(), SiftError> {
    let mut sp = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: allocates a spill spool via host hook.
        unsafe { sift_r3_pa_spool_new_try(0, &mut sp, eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: sorts `rows` before spilling.
        unsafe { sift_r3_pa_rowbuf_sort_try(*rows, layout, eb) }
    })?;
    let mut n = 0;
    let mut _mem = 0u64;
    // SAFETY: queries row count of `*rows`.
    unsafe { sift_r3_pa_rowbuf_info(*rows, &mut n, &mut _mem) };
    let ncols = kinds.len();
    let mut cells = vec![CCell::default(); ncols];
    let mut key = [0u8; SIFT_BOUND_BYTES];
    for r in 0..n {
        let mut tid = 0u64;
        // SAFETY: extracts row `r` from `*rows`.
        unsafe {
            sift_r3_pa_rowbuf_row(
                *rows,
                r,
                ncols as c_int,
                &mut tid,
                key.as_mut_ptr(),
                cells.as_mut_ptr(),
            );
        }
        spool_write(sp, &tid.to_ne_bytes())?;
        spool_write(sp, &key)?;
        for (c, &kind) in kinds.iter().enumerate() {
            spool_write_cell(sp, kind, &cells[c])?;
        }
    }
    runs.push(SpilledRun {
        spool: sp,
        nrows: n.max(0) as u64,
        pos: 0,
        tid: 0,
        key: [0u8; SIFT_BOUND_BYTES],
        cells: Vec::new(),
        str_bufs: Vec::new(),
    });
    // SAFETY: frees old rowbuf and allocates a fresh one.
    unsafe { sift_r3_proj_rowbuf_free(*rows) };
    *rows = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates fresh `SiftRowBuf` for `layout`.
        unsafe { sift_r3_pa_rowbuf_new_try(layout, rows, eb) }
    })?;
    // SAFETY: advises OS memory release for spilled budget.
    unsafe { sift_r3_pa_mem_release(budget) };
    Ok(())
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime contracts for `proj_write_part`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_proj_write_part(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    spec: *const c_void,
    layout: *const c_void,
    part: *const c_void,
    part_id: u32,
    build: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut cursor = ptr::null_mut();
        let mut pred = ptr::null_mut();
        let mut source = ptr::null_mut();
        let mut want = ptr::null_mut();
        let mut ncols: c_int = 0;
        let mut kinds_ptr: *const c_int = ptr::null();
        let mut budget = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: initializes cursor, predicate, source desc, and column want mask.
            unsafe {
                sift_r3_pa_write_setup_try(
                    heap,
                    index,
                    base,
                    layout,
                    part,
                    part_id,
                    build,
                    &mut cursor,
                    &mut pred,
                    &mut source,
                    &mut want,
                    &mut ncols,
                    &mut kinds_ptr,
                    &mut budget,
                    eb,
                )
            }
        })?;
        // SAFETY: `kinds_ptr` holds `ncols` column kinds.
        let kinds: Vec<c_int> = unsafe { raw_slice(kinds_ptr, ncols.max(0) as usize) }.to_vec();
        let mut rows = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: allocates output `SiftRowBuf`.
            unsafe { sift_r3_pa_rowbuf_new_try(layout, &mut rows, eb) }
        })?;
        let mut runs: Vec<SpilledRun> = Vec::new();
        let mut part_writer = ptr::null_mut();
        let mut part_gen = 0u64;
        let mut where_exc = false;
        let mut cells = vec![CCell::default(); kinds.len().max(1)];
        let mut key = [0u8; SIFT_BOUND_BYTES];

        let run_res: Result<(), SiftError> = (|| {
            loop {
                let mut src_rb: *const c_void = ptr::null();
                let mut r: c_int = 0;
                let mut has = false;
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: advances Rust-owned `R3ProjCursor`.
                let st = unsafe {
                    sift_rs_proj_cursor_next(
                        cursor.cast::<R3ProjCursor>(),
                        &mut src_rb,
                        &mut r,
                        &mut has,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                if !has {
                    break;
                }
                let mut pass = false;
                let mut row_exc = false;
                let mut tid = 0u64;
                crate::guard::host_try(|eb| {
                    // SAFETY: evaluates predicate and builds key/cells for row `r`.
                    unsafe {
                        sift_r3_pa_eval_row_try(
                            pred,
                            base,
                            spec,
                            layout,
                            build,
                            src_rb,
                            r,
                            &mut pass,
                            &mut row_exc,
                            &mut tid,
                            key.as_mut_ptr(),
                            cells.as_mut_ptr(),
                            eb,
                        )
                    }
                })?;
                where_exc |= row_exc;
                if !pass {
                    continue;
                }
                let mut cur_n = 0;
                let mut cur_mem = 0u64;
                // SAFETY: reads `rows` count and memory bytes.
                unsafe { sift_r3_pa_rowbuf_info(rows, &mut cur_n, &mut cur_mem) };
                if cur_n > 0 && cur_mem >= budget {
                    spill_run_impl(&mut rows, layout, &kinds, budget, &mut runs)?;
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: appends row into `rows`.
                    unsafe {
                        sift_r3_pa_rowbuf_add_try(
                            rows,
                            tid,
                            FROZEN_TRANSACTION_ID,
                            key.as_ptr(),
                            cells.as_ptr(),
                            eb,
                        )
                    }
                })?;
            }
            // SAFETY: closes cursor after reading all rows.
            unsafe { sift_proj_cursor_close(cursor.cast::<R3ProjCursor>()) };
            cursor = ptr::null_mut();

            if !runs.is_empty() {
                let mut cur_n = 0;
                let mut _cur_mem = 0u64;
                // SAFETY: checks whether residual rows need spilling.
                unsafe { sift_r3_pa_rowbuf_info(rows, &mut cur_n, &mut _cur_mem) };
                if cur_n > 0 {
                    spill_run_impl(&mut rows, layout, &kinds, budget, &mut runs)?;
                }
                let nc = kinds.len();
                let mut heap_m = ProjRunMergeHeap::with_runs(runs.len());
                for (i, run) in runs.iter_mut().enumerate() {
                    run.cells = vec![CCell::default(); nc];
                    run.str_bufs = vec![Vec::new(); nc];
                    crate::guard::host_try(|eb| {
                        // SAFETY: rewinds spilled run spool.
                        unsafe { sift_r3_pa_spool_rewind_try(run.spool, eb) }
                    })?;
                    if run_read_row(run, &kinds)? {
                        heap_m.push_initial(i, run.key, run.tid);
                    } else {
                        run.close();
                    }
                }
                heap_m.build();
                while let Some(idx) = heap_m.peek_min() {
                    let mut cur_n = 0;
                    let mut cur_mem = 0u64;
                    // SAFETY: checks whether merged `rows` reached flush budget.
                    unsafe { sift_r3_pa_rowbuf_info(rows, &mut cur_n, &mut cur_mem) };
                    if cur_n > 0 && cur_mem >= budget {
                        flush_rows_buf(
                            index,
                            layout,
                            source,
                            &mut rows,
                            &mut part_writer,
                            &mut part_gen,
                            budget,
                        )?;
                    }
                    let run = &mut runs[idx];
                    crate::guard::host_try(|eb| {
                        // SAFETY: adds run head row into `rows`.
                        unsafe {
                            sift_r3_pa_rowbuf_add_try(
                                rows,
                                run.tid,
                                FROZEN_TRANSACTION_ID,
                                run.key.as_ptr(),
                                run.cells.as_ptr(),
                                eb,
                            )
                        }
                    })?;
                    if run_read_row(run, &kinds)? {
                        heap_m.update_head(run.key, run.tid);
                    } else {
                        run.close();
                        heap_m.pop_head();
                    }
                }
                runs.clear();
            }

            let mut cur_n = 0;
            let mut _cur_mem = 0u64;
            // SAFETY: checks whether final `rows` batch needs flushing.
            unsafe { sift_r3_pa_rowbuf_info(rows, &mut cur_n, &mut _cur_mem) };
            if cur_n > 0 {
                flush_rows_buf(
                    index,
                    layout,
                    source,
                    &mut rows,
                    &mut part_writer,
                    &mut part_gen,
                    budget,
                )?;
            }
            crate::guard::host_try(|eb| {
                // SAFETY: closes `part_writer`, records derived links, and frees predicate/want.
                unsafe {
                    sift_r3_pa_write_finish_try(
                        build,
                        part,
                        source,
                        part_writer,
                        part_gen,
                        PROJ_PART_ID,
                        where_exc,
                        pred,
                        want,
                        eb,
                    )
                }
            })
        })();

        if !cursor.is_null() {
            // SAFETY: closes cursor on error path.
            unsafe { sift_proj_cursor_close(cursor.cast::<R3ProjCursor>()) };
        }
        if !rows.is_null() {
            // SAFETY: frees final `rows`.
            unsafe { sift_r3_proj_rowbuf_free(rows) };
        }
        run_res
    })
}

/// # Safety
/// Caller upholds C-ABI pointer and lifetime contracts for `proj_merge_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_merge_part(
    base: *const c_void,
    opaque: *const c_void,
    src: *const c_void,
    previous: *const c_void,
    build: *mut c_void,
    merged_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ok = false;
        let mut gens_ptr: *mut u64 = ptr::null_mut();
        let mut recs_ptr: *mut c_void = ptr::null_mut();
        let mut ncarried: c_int = 0;
        let mut nrows: u64 = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: reads lineage and collects candidate carried records.
            unsafe {
                sift_r3_pa_merge_setup_try(
                    base,
                    opaque,
                    src,
                    previous,
                    &mut ok,
                    &mut gens_ptr,
                    &mut recs_ptr,
                    &mut ncarried,
                    &mut nrows,
                    eb,
                )
            }
        })?;
        let mut merged = false;
        if ok {
            let nc = ncarried.max(0) as usize;
            // SAFETY: `gens_ptr` holds `nc` generation numbers when `nc > 0`.
            let gens = unsafe { raw_slice(gens_ptr, nc) };
            let mut pairs: Vec<(u64, usize)> = gens
                .iter()
                .copied()
                .enumerate()
                .map(|(i, g)| (g, i))
                .collect();
            if proj_carried_sort_unique(&mut pairs) {
                let order: Vec<c_int> = pairs.iter().map(|&(_, orig)| orig as c_int).collect();
                crate::guard::host_try(|eb| {
                    // SAFETY: emits sorted carried records and advances progress.
                    unsafe {
                        sift_r3_pa_merge_emit_try(
                            build,
                            src,
                            recs_ptr,
                            order.as_ptr(),
                            ncarried,
                            nrows,
                            eb,
                        )
                    }
                })?;
                merged = true;
            }
            if !gens_ptr.is_null() {
                // SAFETY: `gens_ptr` was `palloc`'d by `sift_r3_pa_merge_setup_try`.
                unsafe { scope_free(gens_ptr.cast()) };
            }
            if !recs_ptr.is_null() {
                // SAFETY: `recs_ptr` was `palloc`'d by `sift_r3_pa_merge_setup_try`.
                unsafe { scope_free(recs_ptr) };
            }
        }
        // SAFETY: `merged_out` is null-checked by `write_opt`.
        unsafe { write_opt(merged_out, merged) };
        Ok(())
    })
}

/// # Safety
/// Pure scalar check exported for `proj_reuse_part`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_proj_part_reusable(
    has_old: bool,
    patched: bool,
    dv_settled: bool,
    sort_sparse: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out` is null-checked by `write_opt`.
        unsafe {
            write_opt(
                out,
                proj_part_reusable(has_old, patched, dv_settled, sort_sparse),
            )
        };
        Ok(())
    })
}

/// # Safety
/// Pure scalar check exported for `proj_merge_part` lineage eligibility.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_proj_merge_lineage_ok(
    has_prev: bool,
    prev_n: c_int,
    patched: bool,
    has_dv: bool,
    ndead: u64,
    cd_nblocks: u32,
    whole_parts: bool,
    nsources: u32,
    out_nrows: u64,
    desc_nrows: u64,
    delta_folded: bool,
    proj_bloom: u64,
    folded_att_bloom: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ok = proj_merge_lineage_ok(
            has_prev,
            prev_n,
            patched,
            has_dv,
            ndead,
            cd_nblocks,
            whole_parts,
            nsources,
            out_nrows,
            desc_nrows,
            delta_folded,
            proj_bloom,
            folded_att_bloom,
        );
        // SAFETY: `out` is null-checked by `write_opt`.
        unsafe { write_opt(out, ok) };
        Ok(())
    })
}
