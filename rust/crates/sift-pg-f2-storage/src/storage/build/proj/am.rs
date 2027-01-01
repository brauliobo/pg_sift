use super::{
    sift_proj_cursor_at_granule_end, sift_proj_cursor_max_window, sift_proj_cursor_release_buf,
    sift_r3_proj_rowbuf_free, sift_rs_proj_cursor_next,
};
use crate::abi::sift_types::{CSiftCell, CSiftPartSpec};
use crate::f2::storage::abi::granule_gp::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use crate::f2::storage::common::{raw_slice, write_opt};
use crate::f2::storage::l0::ops::pg::calls::test_fails;
use crate::f2::storage::l0::rowbuf::{CRowBuf, FROZEN_TRANSACTION_ID};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::heap::{heapify, sift_down};
use sift_f2_l0::proj_algo::{proj_cell_hdr, proj_cell_hdr_decode, proj_part_reusable};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
use sift_host::SiftError;

fn new_rows(layout: &CSiftPartSpec) -> Result<*mut CRowBuf, SiftError> {
    unsafe { CRowBuf::create(layout, c"sift f2 rowbuf").map(core::ptr::NonNull::as_ptr) }
}
unsafe fn sift_r3_pa_rowbuf_row(
    rb: *const CRowBuf,
    r: c_int,
    ncols: c_int,
    tid_out: &mut u64,
    key_out: *mut u8,
    cells_out: *mut CSiftCell,
) {
    let rbuf = unsafe { &*rb.cast::<crate::f2::storage::l0::rowbuf::CRowBuf>() };
    unsafe {
        *tid_out = *rbuf.tid.add(r as usize);
        sift_pg_base::guard::copy_opt((*rbuf.keys.add(r as usize)).as_ptr(), key_out, SIFT_BOUND_BYTES);
        for c in 0..ncols {
            *cells_out.add(c as usize) = crate::f2::storage::l0::rowbuf::sift_rowbuf_cell(rbuf, c, r);
        }
    }
}
unsafe fn sift_r3_pa_rowbuf_add_try(
    rb: &mut CRowBuf,
    tid: u64,
    xmin: u32,
    key: *const u8,
    cells: *const CSiftCell,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nc = (*rb).columns();
        crate::storage::l0::rowbuf::sift_r3_rowbuf_add(
            rb,
            tid,
            xmin,
            0,
            0,
            key.cast::<[u8; sift_abi::format::SIFT_BOUND_BYTES]>().as_ref(),
            sift_pg_base::guard::opt_slice(cells.cast(), nc),
            &[],
        )
    }
}
fn sift_r3_pa_mem_release(bytes: u64) {
    (crate::host::bindings().crt.sift_mem_release_os)(bytes as usize);
}
use crate::f2::storage::root::stor::{ProjectionSpool, ProjectionWrite};
struct SpilledRun {
    spool: ProjectionSpool,
    nrows: u64,
    pos: u64,
    tid: u64,
    key: [u8; SIFT_BOUND_BYTES],
    cells: Vec<CSiftCell>,
    str_bufs: Vec<Vec<u8>>,
}
fn spool_write_cell(sp: &mut ProjectionSpool, kind: c_int, cell: &CSiftCell) -> Result<(), SiftError> {
    unsafe {
        let hdr = proj_cell_hdr(cell.isnull, cell.tag);
        sp.write(&[hdr])?;
        if cell.tag != 0 {
            let xplen = if cell.xp.is_null() { 0 } else { cell.xplen };
            sp.write(&xplen.to_ne_bytes())?;
            if xplen > 0 {
                sp.write(raw_slice(cell.xp.cast::<u8>(), xplen as usize))?;
            }
            return Ok(());
        }
        if cell.isnull {
            return Ok(());
        }
        if kind == SIFT_CELL_INT as c_int {
            sp.write(&cell.i.to_ne_bytes())?;
        } else if kind == SIFT_CELL_F8 as c_int {
            sp.write(&cell.f.to_ne_bytes())?;
        } else if kind == SIFT_CELL_STR as c_int {
            sp.write(&cell.slen.to_ne_bytes())?;
            if cell.slen > 0 && !cell.s.is_null() {
                sp.write(raw_slice(cell.s.cast::<u8>(), cell.slen as usize))?;
            }
        }
        Ok(())
    }
}
fn spool_read_bytes(
    sp: &mut ProjectionSpool,
    buf: &mut Vec<u8>,
    empty_ptr: *const c_char,
) -> Result<(*const c_char, u32), SiftError> {
    let mut lb = [0u8; 4];
    sp.read(&mut lb)?;
    let len = u32::from_ne_bytes(lb);
    if len == 0 {
        return Ok((empty_ptr, 0));
    }
    buf.resize(len as usize, 0);
    sp.read(buf)?;
    Ok((buf.as_ptr().cast::<c_char>(), len))
}
fn run_before(a: &SpilledRun, b: &SpilledRun) -> bool {
    (&a.key, a.tid) < (&b.key, b.tid)
}
fn run_read_row(run: &mut SpilledRun, kinds: &[c_int]) -> Result<bool, SiftError> {
    if run.pos >= run.nrows {
        return Ok(false);
    }
    let sp = &mut run.spool;
    let mut tb = [0u8; 8];
    sp.read(&mut tb)?;
    run.tid = u64::from_ne_bytes(tb);
    sp.read(&mut run.key)?;
    for (c, &kind) in kinds.iter().enumerate() {
        let mut cell = CSiftCell::default();
        let mut hb = [0u8; 1];
        sp.read(&mut hb)?;
        let (isnull, tag) = proj_cell_hdr_decode(hb[0]);
        cell.isnull = isnull;
        cell.tag = tag;
        if tag != 0 {
            let (xp, xplen) = spool_read_bytes(sp, &mut run.str_bufs[c], ptr::null())?;
            cell.xp = xp;
            cell.xplen = xplen;
        } else if !isnull {
            if kind == SIFT_CELL_INT as c_int {
                let mut ib = [0u8; 8];
                sp.read(&mut ib)?;
                cell.i = i64::from_ne_bytes(ib);
            } else if kind == SIFT_CELL_F8 as c_int {
                let mut fb = [0u8; 8];
                sp.read(&mut fb)?;
                cell.f = f64::from_ne_bytes(fb);
            } else if kind == SIFT_CELL_STR as c_int {
                let (s, slen) = spool_read_bytes(sp, &mut run.str_bufs[c], c"".as_ptr())?;
                cell.s = s;
                cell.slen = slen;
            }
        }
        run.cells[c] = cell;
    }
    run.pos += 1;
    Ok(true)
}
fn renew_rows(rows: &mut *mut CRowBuf, layout: &CSiftPartSpec, budget: u64) -> Result<(), SiftError> {
    unsafe { sift_r3_proj_rowbuf_free((*rows).cast()) };
    *rows = ptr::null_mut();
    sift_r3_pa_mem_release(budget);
    if test_fails(c"proj_rows_renew") {
        return Err(SiftError::invariant("sift test: proj_rows_renew"));
    }
    *rows = new_rows(layout)?;
    Ok(())
}
fn spill_run_impl(
    rows: &mut *mut CRowBuf,
    layout: *const c_void,
    kinds: &[c_int],
    budget: u64,
    runs: &mut Vec<SpilledRun>,
) -> Result<(), SiftError> {
    unsafe {
        let mut sp = ProjectionSpool::open()?;
        crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort((*rows).cast(), layout.cast());
        let n = (&**rows).n;
        let ncols = kinds.len();
        let mut cells = vec![CSiftCell::default(); ncols];
        let mut key = [0u8; SIFT_BOUND_BYTES];
        for r in 0..n {
            let mut tid = 0u64;
            sift_r3_pa_rowbuf_row((*rows).cast(), r, ncols as c_int, &mut tid, key.as_mut_ptr(), cells.as_mut_ptr());
            sp.write(&tid.to_ne_bytes())?;
            sp.write(&key)?;
            for (c, &kind) in kinds.iter().enumerate() {
                spool_write_cell(&mut sp, kind, &cells[c])?;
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
        renew_rows(rows, &*layout.cast(), budget)
    }
}

pub(crate) unsafe fn sift_rs_proj_write_part(
    heap: &HostRel,
    index: &HostRel,
    base: *const u8,
    spec: *const sift_abi::handles::SiftAggSpec,
    layout: *const c_void,
    part: *const sift_pg_col::host::types::CSiftPart,
    part_id: u32,
    build: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let base = &*base.cast();
        let spec = &*spec.cast();
        let layout_ref = &*layout.cast::<crate::host::CSiftProjPartSpec>();
        let build = &mut *build.cast::<crate::host::SiftDerivedBuild<'_>>();
        let mut write = ProjectionWrite::open(heap, index, base, layout_ref, &*part.cast(), part_id)?;
        let cursor = write.cursor;
        let budget = (build.budget / 2).max(65_536);
        let kinds = raw_slice(layout_ref.spec.kinds, layout_ref.spec.ncols.max(0) as usize);
        let tight_mem = budget <= 2 * 1024 * 1024;
        if tight_mem {
            sift_proj_cursor_max_window(cursor, 1024);
        }
        let mut rows = new_rows(&*layout.cast())?;
        let mut runs: Vec<SpilledRun> = Vec::new();
        let mut cells = vec![CSiftCell::default(); kinds.len().max(1)];
        let run_res: Result<(), SiftError> = (|| {
            loop {
                let mut src_rb = ptr::null();
                let mut r: c_int = 0;
                let mut has = false;
                sift_rs_proj_cursor_next(cursor, &mut src_rb, &mut r, &mut has)?;
                if !has {
                    break;
                }
                let Some((tid, key)) = write.eval(base, spec, layout_ref, build, &*src_rb.cast(), r, &mut cells)?
                else {
                    continue;
                };
                let rowbuf = &*rows;
                let run_mem = (runs.len() as u64).saturating_mul(8192);
                let base_scan = if tight_mem { budget / 2 } else { budget };
                let min_scan = if tight_mem { (budget * 3) / 8 } else { budget / 2 };
                let scan_budget = base_scan.saturating_sub(run_mem).max(min_scan);
                if rowbuf.n > 0 && rowbuf.mem_bytes >= scan_budget {
                    spill_run_impl(&mut rows, layout, kinds, budget, &mut runs)?;
                }
                sift_r3_pa_rowbuf_add_try(&mut *rows, tid, FROZEN_TRANSACTION_ID, key.as_ptr(), cells.as_ptr())?;
                if sift_proj_cursor_at_granule_end(cursor) {
                    let rowbuf = &*rows;
                    if rowbuf.n > 0 && rowbuf.mem_bytes >= (scan_budget * 3) / 4 {
                        sift_proj_cursor_release_buf(cursor);
                        sift_r3_pa_mem_release(budget);
                        spill_run_impl(&mut rows, layout, kinds, budget, &mut runs)?;
                    }
                }
            }
            write.close_cursor();
            sift_r3_pa_mem_release(budget);
            if !runs.is_empty() {
                let rowbuf = &*rows;
                if rowbuf.n > 0 {
                    spill_run_impl(&mut rows, layout, kinds, budget, &mut runs)?;
                }
                let nc = kinds.len();
                runs.retain(|run| run.nrows > 0);
                for run in &mut runs {
                    run.cells = vec![CSiftCell::default(); nc];
                    run.str_bufs = vec![Vec::new(); nc];
                    run.spool.rewind()?;
                    run_read_row(run, kinds)?;
                }
                heapify(&mut runs, run_before);
                let run_mem = (runs.len() as u64).saturating_mul(8192);
                let base_merge = if tight_mem { budget / 3 } else { budget };
                let merge_budget = base_merge.saturating_sub(run_mem).max(budget / 4);
                while let Some(run) = runs.first_mut() {
                    let rowbuf = &*rows;
                    if rowbuf.n > 0 && rowbuf.mem_bytes >= merge_budget {
                        write.flush(index, &layout_ref.spec, &mut *rows)?;
                        renew_rows(&mut rows, &*layout.cast(), budget)?;
                    }

                    sift_r3_pa_rowbuf_add_try(
                        &mut *rows,
                        run.tid,
                        FROZEN_TRANSACTION_ID,
                        run.key.as_ptr(),
                        run.cells.as_ptr(),
                    )?;
                    if !run_read_row(run, kinds)? {
                        runs.swap_remove(0);
                    }
                    sift_down(&mut runs, 0, run_before);
                }

                sift_r3_pa_mem_release(budget);
            }
            let rowbuf = &*rows;
            if rowbuf.n > 0 {
                write.flush(index, &layout_ref.spec, &mut *rows)?;
                renew_rows(&mut rows, &*layout.cast(), budget)?;
            }
            if !rows.is_null() {
                sift_r3_proj_rowbuf_free(rows.cast());
                rows = ptr::null_mut();
                sift_r3_pa_mem_release(budget);
            }
            Ok(())
        })();

        if !rows.is_null() {
            sift_r3_proj_rowbuf_free(rows.cast());
        }
        run_res?;
        write.finish(build)
    }
}
pub(crate) fn sift_rs_proj_part_reusable(
    has_old: bool,
    patched: bool,
    dv_settled: bool,
    sort_sparse: bool,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { write_opt(out, proj_part_reusable(has_old, patched, dv_settled, sort_sparse)) };
    Ok(())
}
