use super::{
    ProjCursor, sift_proj_cursor_close, sift_r3_proj_rowbuf_free, sift_rs_proj_cursor_next,
};
use crate::f2::storage::abi::granule_gp::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use crate::f2::storage::common::{raw_slice, scope_free, write_opt};
use crate::f2::storage::l0::rowbuf::{CCell, FROZEN_TRANSACTION_ID};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::proj_algo::{
    ProjMergeLineageOkArgs, ProjRunMergeHeap, proj_carried_sort_unique, proj_cell_hdr,
    proj_cell_hdr_decode, proj_merge_lineage_ok, proj_part_reusable,
};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_table::types::CRowBuf;
const PROJ_PART_ID: u32 = 1;
unsafe fn sift_r3_pa_rowbuf_new_try(
    layout: *const c_void,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut rb = ptr::null_mut();
        let st = crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_new_named(
            layout.cast(),
            c"sift f2 rowbuf".as_ptr(),
            &mut rb,
            err,
        );
        *out = rb.cast();
        st
    }
}
unsafe fn sift_r3_pa_rowbuf_sort_try(
    rb: *mut c_void,
    layout: *const c_void,
) -> Result<(), SiftError> {
    unsafe { crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort(rb.cast(), layout.cast()) };
    Ok(())
}
unsafe fn sift_r3_pa_rowbuf_info(rb: *const CRowBuf, n_out: &mut c_int, mem_out: &mut u64) {
    let r = unsafe { &*rb.cast::<crate::f2::storage::l0::rowbuf::CRowBuf>() };
    *n_out = r.n;
    *mem_out = r.mem_bytes;
}
unsafe fn sift_r3_pa_rowbuf_row(
    rb: *const CRowBuf,
    r: c_int,
    ncols: c_int,
    tid_out: &mut u64,
    key_out: *mut u8,
    cells_out: *mut CCell,
) {
    let rbuf = unsafe { &*rb.cast::<crate::f2::storage::l0::rowbuf::CRowBuf>() };
    unsafe {
        *tid_out = *rbuf.tid.add(r as usize);
        ptr::copy_nonoverlapping(
            (*rbuf.keys.add(r as usize)).as_ptr(),
            key_out,
            SIFT_BOUND_BYTES,
        );
        for c in 0..ncols {
            *cells_out.add(c as usize) =
                crate::f2::storage::l0::rowbuf::sift_rowbuf_cell(rbuf, c, r);
        }
    }
}
unsafe fn sift_r3_pa_rowbuf_add_try(
    rb: *mut c_void,
    tid: u64,
    xmin: u32,
    key: *const u8,
    cells: *const CCell,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_add(
            crate::f2::storage::l0::rowbuf::SiftR3RowbufAddArgs {
                rb: rb.cast(),
                tid,
                xmin,
                cmin: 0,
                subxid: 0,
                key,
                cells,
                elem: ptr::null(),
            },
        )
    }
}
fn sift_r3_pa_mem_release(bytes: u64) {
    crate::host::sift_mem_release_os(bytes as usize);
}
use crate::f2::storage::root::stor::{
    SiftR3PaEvalRowTryArgs, SiftR3PaFlushRowsTryArgs, SiftR3PaMergeSetupTryArgs,
    SiftR3PaWriteFinishTryArgs, SiftR3PaWriteSetupTryArgs, sift_r3_pa_eval_row_try,
    sift_r3_pa_flush_rows_try, sift_r3_pa_merge_emit_try, sift_r3_pa_merge_setup_try,
    sift_r3_pa_spool_close, sift_r3_pa_spool_new_try, sift_r3_pa_spool_read_try,
    sift_r3_pa_spool_rewind_try, sift_r3_pa_spool_write_try, sift_r3_pa_write_finish_try,
    sift_r3_pa_write_setup_try,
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
            unsafe { sift_r3_pa_spool_close(self.spool.cast()) };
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
fn spool_write(sp: *mut sift_abi::handles::SiftAggSpec, data: &[u8]) -> Result<(), SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    unsafe { sift_r3_pa_spool_write_try(sp, data.as_ptr().cast(), data.len()) }
}
fn spool_read(sp: *mut sift_abi::handles::SiftAggSpec, dst: &mut [u8]) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    unsafe { sift_r3_pa_spool_read_try(sp, dst.as_mut_ptr().cast(), dst.len()) }
}
fn spool_write_cell(
    sp: *mut sift_abi::handles::SiftAggSpec,
    kind: c_int,
    cell: &CCell,
) -> Result<(), SiftError> {
    unsafe {
        let hdr = proj_cell_hdr(cell.isnull, cell.tag);
        spool_write(sp, &[hdr])?;
        if cell.tag != 0 {
            let xplen = if cell.xp.is_null() { 0 } else { cell.xplen };
            spool_write(sp, &xplen.to_ne_bytes())?;
            if xplen > 0 {
                spool_write(sp, raw_slice(cell.xp.cast::<u8>(), xplen as usize))?;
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
                spool_write(sp, raw_slice(cell.s.cast::<u8>(), cell.slen as usize))?;
            }
        }
        Ok(())
    }
}
fn spool_read_bytes(
    sp: *mut sift_abi::handles::SiftAggSpec,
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
    spool_read(run.spool.cast(), &mut tb)?;
    run.tid = u64::from_ne_bytes(tb);
    spool_read(run.spool.cast(), &mut run.key)?;
    for (c, &kind) in kinds.iter().enumerate() {
        let mut cell = CCell::default();
        let mut hb = [0u8; 1];
        spool_read(run.spool.cast(), &mut hb)?;
        let (isnull, tag) = proj_cell_hdr_decode(hb[0]);
        cell.isnull = isnull;
        cell.tag = tag;
        if tag != 0 {
            let (xp, xplen) =
                spool_read_bytes(run.spool.cast(), &mut run.str_bufs[c], ptr::null())?;
            cell.xp = xp;
            cell.xplen = xplen;
        } else if !isnull {
            if kind == SIFT_CELL_INT as c_int {
                let mut ib = [0u8; 8];
                spool_read(run.spool.cast(), &mut ib)?;
                cell.i = i64::from_ne_bytes(ib);
            } else if kind == SIFT_CELL_F8 as c_int {
                let mut fb = [0u8; 8];
                spool_read(run.spool.cast(), &mut fb)?;
                cell.f = f64::from_ne_bytes(fb);
            } else if kind == SIFT_CELL_STR as c_int {
                let (s, slen) =
                    spool_read_bytes(run.spool.cast(), &mut run.str_bufs[c], c"".as_ptr())?;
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
    index: *mut HostRel,
    layout: *const c_void,
    source: *const c_void,
    rows: &mut *mut c_void,
    part_writer: &mut *mut c_void,
    part_gen: &mut u64,
    budget: u64,
) -> Result<(), SiftError> {
    let mut next_rows = ptr::null_mut();
    unsafe {
        sift_r3_pa_flush_rows_try(SiftR3PaFlushRowsTryArgs {
            index,
            layout_ptr: layout,
            source_ptr: source,
            rows: *rows,
            writer_slot: part_writer,
            part_gen_slot: part_gen,
            budget,
            new_rows_out: &mut next_rows,
        })
    }?;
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
    unsafe {
        let mut sp = ptr::null_mut();
        sift_r3_pa_spool_new_try(0, &mut sp)?;
        sift_r3_pa_rowbuf_sort_try(*rows, layout)?;
        let mut n = 0;
        let mut _mem = 0u64;
        sift_r3_pa_rowbuf_info((*rows).cast(), &mut n, &mut _mem);
        let ncols = kinds.len();
        let mut cells = vec![CCell::default(); ncols];
        let mut key = [0u8; SIFT_BOUND_BYTES];
        for r in 0..n {
            let mut tid = 0u64;
            sift_r3_pa_rowbuf_row(
                (*rows).cast(),
                r,
                ncols as c_int,
                &mut tid,
                key.as_mut_ptr(),
                cells.as_mut_ptr(),
            );
            spool_write(sp.cast(), &tid.to_ne_bytes())?;
            spool_write(sp.cast(), &key)?;
            for (c, &kind) in kinds.iter().enumerate() {
                spool_write_cell(sp.cast(), kind, &cells[c])?;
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
        sift_r3_proj_rowbuf_free(*rows);
        *rows = ptr::null_mut();
        host_result!(sift_r3_pa_rowbuf_new_try(layout, rows))?;
        sift_r3_pa_mem_release(budget);
        Ok(())
    }
}
pub(crate) struct SiftRsProjWritePartArgs {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) base: *const u8,
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) layout: *const c_void,
    pub(crate) part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) part_id: u32,
    pub(crate) build: *mut c_void,
}
pub(crate) unsafe fn sift_rs_proj_write_part(
    SiftRsProjWritePartArgs {
        heap,
        index,
        base,
        spec,
        layout,
        part,
        part_id,
        build,
    }: SiftRsProjWritePartArgs,
) -> Result<(), SiftError> {
    unsafe {
        let mut cursor = ptr::null_mut();
        let mut pred = ptr::null_mut();
        let mut source = ptr::null_mut();
        let mut want = ptr::null_mut();
        let mut ncols: c_int = 0;
        let mut kinds_ptr = ptr::null();
        let mut budget = 0u64;
        sift_r3_pa_write_setup_try(SiftR3PaWriteSetupTryArgs {
            heap,
            index,
            base_ptr: base.cast(),
            layout_ptr: layout,
            part_ptr: part,
            part_id,
            build_ptr: build,
            cursor_out: &mut cursor,
            pred_out: &mut pred,
            source_out: &mut source,
            want_out: &mut want,
            ncols_out: &mut ncols,
            kinds_out: &mut kinds_ptr,
            budget_out: &mut budget,
        })?;
        let kinds: Vec<c_int> = raw_slice(kinds_ptr, ncols.max(0) as usize).to_vec();
        let mut rows = sift_pg_base::guard::host_out(ptr::null_mut(), |rows, eb| {
            sift_r3_pa_rowbuf_new_try(layout, rows, eb)
        })?;
        let mut runs: Vec<SpilledRun> = Vec::new();
        let mut part_writer = ptr::null_mut();
        let mut part_gen = 0u64;
        let mut where_exc = false;
        let mut cells = vec![CCell::default(); kinds.len().max(1)];
        let mut key = [0u8; SIFT_BOUND_BYTES];
        let run_res: Result<(), SiftError> = (|| {
            loop {
                let mut src_rb = ptr::null();
                let mut r: c_int = 0;
                let mut has = false;
                sift_rs_proj_cursor_next(
                    cursor.cast::<ProjCursor>(),
                    &mut src_rb,
                    &mut r,
                    &mut has,
                )?;
                if !has {
                    break;
                }
                let mut pass = false;
                let mut row_exc = false;
                let mut tid = 0u64;
                sift_r3_pa_eval_row_try(SiftR3PaEvalRowTryArgs {
                    pred,
                    base,
                    spec_ptr: spec.cast(),
                    layout_ptr: layout,
                    build_ptr: build,
                    rb_ptr: src_rb,
                    row: r,
                    pass_out: &mut pass,
                    where_exc_out: &mut row_exc,
                    tid_out: &mut tid,
                    key_out: key.as_mut_ptr(),
                    cells_out: cells.as_mut_ptr(),
                })?;
                where_exc |= row_exc;
                if !pass {
                    continue;
                }
                let mut cur_n = 0;
                let mut cur_mem = 0u64;
                sift_r3_pa_rowbuf_info(rows.cast(), &mut cur_n, &mut cur_mem);
                let run_mem = (runs.len() as u64).saturating_mul(65536);
                let scan_budget = budget.saturating_sub(run_mem).max(budget / 2);
                if cur_n > 0 && cur_mem >= scan_budget {
                    spill_run_impl(&mut rows, layout, &kinds, budget, &mut runs)?;
                }
                sift_r3_pa_rowbuf_add_try(
                    rows,
                    tid,
                    FROZEN_TRANSACTION_ID,
                    key.as_ptr(),
                    cells.as_ptr(),
                )?;
            }
            sift_proj_cursor_close(cursor.cast::<ProjCursor>());
            cursor = ptr::null_mut();
            if !runs.is_empty() {
                let mut cur_n = 0;
                let mut _cur_mem = 0u64;
                sift_r3_pa_rowbuf_info(rows.cast(), &mut cur_n, &mut _cur_mem);
                if cur_n > 0 {
                    spill_run_impl(&mut rows, layout, &kinds, budget, &mut runs)?;
                }
                let nc = kinds.len();
                let mut heap_m = ProjRunMergeHeap::with_runs(runs.len());
                for (i, run) in runs.iter_mut().enumerate() {
                    run.cells = vec![CCell::default(); nc];
                    run.str_bufs = vec![Vec::new(); nc];
                    sift_r3_pa_spool_rewind_try(run.spool.cast())?;
                    if run_read_row(run, &kinds)? {
                        heap_m.push_initial(i, run.key, run.tid);
                    } else {
                        run.close();
                    }
                }
                heap_m.build();
                let run_mem = (runs.len() as u64).saturating_mul(65536);
                let merge_budget = budget.saturating_sub(run_mem).max(budget / 4);
                while let Some(idx) = heap_m.peek_min() {
                    let mut cur_n = 0;
                    let mut cur_mem = 0u64;
                    sift_r3_pa_rowbuf_info(rows.cast(), &mut cur_n, &mut cur_mem);
                    if cur_n > 0 && cur_mem >= merge_budget {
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
                    sift_r3_pa_rowbuf_add_try(
                        rows,
                        run.tid,
                        FROZEN_TRANSACTION_ID,
                        run.key.as_ptr(),
                        run.cells.as_ptr(),
                    )?;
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
            sift_r3_pa_rowbuf_info(rows.cast(), &mut cur_n, &mut _cur_mem);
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
            sift_r3_pa_write_finish_try(SiftR3PaWriteFinishTryArgs {
                build_ptr: build,
                part_ptr: part,
                source_ptr: source,
                part_writer,
                part_gen,
                part_id: PROJ_PART_ID,
                where_exc,
                pred,
                want,
            })
        })();
        if !cursor.is_null() {
            sift_proj_cursor_close(cursor.cast::<ProjCursor>());
        }
        if !rows.is_null() {
            sift_r3_proj_rowbuf_free(rows);
        }
        run_res
    }
}
pub(crate) unsafe fn sift_rs_proj_merge_part(
    base: *const u8,
    opaque: *const c_void,
    src: *const u8,
    previous: *const c_void,
    build: *mut c_void,
    merged_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut ok = false;
        let mut gens_ptr = ptr::null_mut();
        let mut recs_ptr = ptr::null_mut();
        let mut ncarried: c_int = 0;
        let mut nrows: u64 = 0;
        sift_r3_pa_merge_setup_try(SiftR3PaMergeSetupTryArgs {
            base_ptr: base.cast(),
            opaque,
            src_ptr: src.cast(),
            prev_ptr: previous,
            ok_out: &mut ok,
            gens_out: &mut gens_ptr,
            recs_out: &mut recs_ptr,
            ncarried_out: &mut ncarried,
            nrows_out: &mut nrows,
        })?;
        let mut merged = false;
        if ok {
            let nc = ncarried.max(0) as usize;
            let gens = raw_slice(gens_ptr, nc);
            let mut pairs: Vec<(u64, usize)> = gens
                .iter()
                .copied()
                .enumerate()
                .map(|(i, g)| (g, i))
                .collect();
            if proj_carried_sort_unique(&mut pairs) {
                let order: Vec<c_int> = pairs.iter().map(|&(_, orig)| orig as c_int).collect();
                sift_r3_pa_merge_emit_try(
                    build,
                    src.cast(),
                    recs_ptr,
                    order.as_ptr(),
                    ncarried,
                    nrows,
                )?;
                merged = true;
            }
            if !gens_ptr.is_null() {
                scope_free(gens_ptr);
            }
            if !recs_ptr.is_null() {
                scope_free(recs_ptr);
            }
        }
        write_opt(merged_out, merged);
        Ok(())
    }
}
pub(crate) fn sift_rs_proj_part_reusable(
    has_old: bool,
    patched: bool,
    dv_settled: bool,
    sort_sparse: bool,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        write_opt(
            out,
            proj_part_reusable(has_old, patched, dv_settled, sort_sparse),
        )
    };
    Ok(())
}
pub(crate) struct SiftRsProjMergeLineageOkArgs<'a0> {
    pub(crate) has_prev: bool,
    pub(crate) prev_n: c_int,
    pub(crate) patched: bool,
    pub(crate) has_dv: bool,
    pub(crate) ndead: u64,
    pub(crate) cd_nblocks: u32,
    pub(crate) whole_parts: bool,
    pub(crate) nsources: u32,
    pub(crate) out_nrows: u64,
    pub(crate) desc_nrows: u64,
    pub(crate) delta_folded: bool,
    pub(crate) proj_bloom: u64,
    pub(crate) folded_att_bloom: u64,
    pub(crate) out: &'a0 mut bool,
}
pub(crate) fn sift_rs_proj_merge_lineage_ok(
    SiftRsProjMergeLineageOkArgs {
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
        out,
    }: SiftRsProjMergeLineageOkArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    let ok = proj_merge_lineage_ok(ProjMergeLineageOkArgs {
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
    });
    unsafe { write_opt(out, ok) };
    Ok(())
}
