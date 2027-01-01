use super::pg_io::{pg_call_res, rel_nblocks};
use crate::abi::consts::SIFT_JOB_NONE;
use crate::f2::consts::{SIFT_F2_PHASE_SAMPLE, SIFT_F2_PHASE_SCAN, SIFT_F2_PHASE_SCOPE};
use crate::f2::storage::meta::ux::{
    SiftF2Census, SiftF2Choices, SiftF2IndexFacts, SiftF2TableFacts, SiftUxOp, sift_f2_ux_build_extra,
    sift_f2_ux_choices, sift_f2_ux_chose, sift_f2_ux_index_op, sift_f2_ux_log_due, sift_f2_ux_table_vacuum_line,
    sift_f2_ux_vacuum_op,
};
use crate::manifest::core_f2::{Cf2QualifiedName, Cf2ReadGranule, Cf2ScopeCount, PeekReport};
use crate::manifest::core_f2::{MemoryContextDelete, cf2_env_flags, is_parallel_worker, sift_build_heap_total};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostRel, SIFT_RS_BLCKSZ};
use sift_f2_manifest::manifest_prog_vm_rt_records::{
    CENSUS_SAMPLE_PARTS, PROGRESS_CREATEIDX_PARTITIONS_DONE, PROGRESS_CREATEIDX_PARTITIONS_TOTAL, SIFT_UX_LINE,
};
pub use sift_f2_manifest::manifest_prog_vm_rt_records::{CSiftF2RowTicker, CSiftF2TableTrace};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg_leaf;
use sift_pg_core::sys::root::format_ux::{
    sift_ux_build_line, sift_ux_maintain_line, sift_ux_should_emit_build, sift_ux_should_emit_timing,
    sift_ux_vacuum_line,
};
use sift_pg_sys::pg::GetCurrentTimestamp;
use sift_pg_sys::pg::{
    pgstat_progress_parallel_incr_param, pgstat_progress_update_multi_param, pgstat_progress_update_param,
};
use std::ffi::CString;
/* PG commands/progress.h constants */
use crate::abi::consts::{
    PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_DONE, PROGRESS_CREATEIDX_TUPLES_TOTAL,
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Trace {
    pub index: *mut HostRel,
    pub start: i64,
    pub pages_before: u64,
    pub before: SiftF2Census,
    pub began: bool,
    pub census: bool,
    pub _pad: [u8; 6],
}
pub use crate::abi::sift_types::SiftChunkRef as CSiftChunkRef;
const LOG_SERVER_ONLY: u32 = 2;
const SAY_INFO: u32 = 3;
const SAY_NOTICE: u32 = 4;

fn c_text(text: &str) -> CString {
    CString::new(text).unwrap_or_default()
}
fn report(level: u32, message: &str, detail: Option<&str>, hint: Option<&str>) {
    let (message, detail, hint) = (c_text(message), detail.map(c_text), hint.map(c_text));
    let or_null = |text: &Option<CString>| text.as_ref().map_or(ptr::null_mut(), |text| text.as_ptr().cast_mut());
    let mut a = PeekReport { n0: level, p0: message.as_ptr().cast_mut(), p1: or_null(&detail), p2: or_null(&hint) };
    // SAFETY: the texts live until the request returns, and it raises nothing below ERROR.
    unsafe { a.read() };
}
/* ---- Progress, Census & UX exports ---- */
pub unsafe fn sift_f2_choices(index: &HostRel) -> SiftF2Choices {
    pg_call_res(Some(index), || {
        let (key_order, paths, scope) = unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                (
                    sift_pg_col::am::tramps::sift_col_options_key_order_auto(index.as_ptr()),
                    sift_pg_col::am::tramps::sift_col_paths_redecide(index.as_ptr()),
                    (crate::host::bindings().scope.sift_f2_scoped)(index.as_ptr()),
                )
            })?
        };
        Ok(SiftF2Choices { key_order, paths, scope })
    })
}
pub extern "C" fn sift_f2_progress_phase(phase: c_int) {
    unsafe {
        if !is_parallel_worker() {
            if phase == SIFT_F2_PHASE_SAMPLE {
                (crate::host::bindings().crt.sift_progress_build_phase)(c"sample".as_ptr(), 0);
            }
            pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, i64::from(phase));
        }
    }
}
pub unsafe fn sift_f2_progress_heap(heap: &HostRel) {
    unsafe {
        if sift_build_heap_total(heap) {
            (crate::host::bindings().crt.sift_progress_build_phase)(c"scan".as_ptr(), heap.row_estimate() as u64);
        }
    }
}
pub unsafe fn sift_f2_progress_parts(index: &HostRel, rows: u64, parts: c_int) {
    unsafe {
        if rows != 0 {
            (crate::host::bindings().crt.sift_progress_build_phase)(c"scan".as_ptr(), rows);
        }
        let is_part = index.is_partition();
        let idx = [
            PROGRESS_CREATEIDX_SUBPHASE,
            PROGRESS_CREATEIDX_TUPLES_TOTAL,
            PROGRESS_CREATEIDX_TUPLES_DONE,
            PROGRESS_CREATEIDX_PARTITIONS_TOTAL,
            PROGRESS_CREATEIDX_PARTITIONS_DONE,
        ];
        let val = [i64::from(SIFT_F2_PHASE_SCAN), rows as i64, 0, i64::from(parts), 0];
        pgstat_progress_update_multi_param(if is_part { 3 } else { 5 }, idx.as_ptr(), val.as_ptr());
    }
}
pub unsafe fn sift_f2_progress_part_done(index: &HostRel, rows: u64) {
    unsafe {
        (crate::host::bindings().crt.sift_progress_build_rows)(rows as u32);
        pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, rows as i64);
        if !index.is_partition() {
            pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);
        }
    }
}
pub unsafe extern "C" fn sift_f2_progress_rows_flush(t: *mut CSiftF2RowTicker) {
    unsafe {
        let p = (*t).pending;
        pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, i64::from(p));
        (crate::host::bindings().crt.sift_progress_build_rows)(p);
        (*t).pending = 0;
    }
}
pub unsafe extern "C" fn sift_f2_progress_scopes(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        sift_f2_progress_phase(SIFT_F2_PHASE_SCOPE);
        if !(*heap).is_partition() {
            pg_call_res(index.as_ref(), || {
                let mut a = pg_leaf!(Cf2ScopeCount; p0: index);
                a.try_call()?;
                let idx = [PROGRESS_CREATEIDX_PARTITIONS_TOTAL, PROGRESS_CREATEIDX_PARTITIONS_DONE];
                let val = [i64::from(a.n0), 0];
                pgstat_progress_update_multi_param(2, idx.as_ptr(), val.as_ptr());
                Ok(())
            });
        }
    }
}
pub unsafe extern "C" fn sift_f2_progress_scopes_done(heap: *mut HostRel, index: *mut HostRel) {
    unsafe {
        if !(*heap).is_partition() {
            pg_call_res(index.as_ref(), || {
                let mut a = pg_leaf!(Cf2ScopeCount; p0: index);
                a.try_call()?;
                pgstat_progress_update_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, i64::from(a.n0));
                Ok(())
            });
        }
    }
}
fn f2_census(rel: &HostRel, deep: bool) -> Result<SiftF2Census, SiftError> {
    unsafe {
        let mut c = SiftF2Census::default();
        let cx = sift_pg_base::pg::pg_try_call(|| {
            (crate::host::bindings().crt.sift_mem_allocset_create)(
                sift_pg_base::pg::externs::CurrentMemoryContext,
                c"sift f2 census".as_ptr(),
            )
        })?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = (|| -> Result<(), SiftError> {
            let read_guard = crate::manifest::mf::rt_read::StructReadGuard::begin(rel)?;
            let (mr, _meta) = crate::manifest::mf::rt_read::read_range_inner(read_guard.as_ref(), None, None, false)?;
            for ent in sift_pg_base::guard::opt_slice(mr.entries, mr.n.max(0) as usize) {
                let parts = crate::manifest::mf::rt_parts::read_parts_vec(
                    rel,
                    &*(ent as *const _ as *const sift_f2_manifest::SiftPartitionEntry),
                    None,
                    None,
                    None,
                    None,
                )?
                .unwrap_or_default();
                if deep {
                    for (p, pd) in parts.iter().enumerate() {
                        let part = sift_pg_base::pg::pg_try_call(|| {
                            crate::f2::storage::part::base::api::sift_part_open_desc(
                                rel.as_ptr(),
                                (pd as *const sift_f2_manifest::wire::SiftPartDesc).cast(),
                                ent.part_id as u32,
                            )
                        })?;
                        let ng = (*part).hdr().ngranules;
                        c.granules += u64::from(ng);
                        if c.parts + (p as u64) < CENSUS_SAMPLE_PARTS && ng > 0 {
                            let mut slots = [0u64; 5];
                            let mut ta =
                                Cf2ReadGranule { p2: slots.as_mut_ptr().cast(), p1: part, p0: rel.as_ptr().cast() };
                            { ta.try_call() }?;
                            c.codecs.constant += slots[0];
                            c.codecs.delta += slots[1];
                            c.codecs.packed += slots[2];
                            c.codecs.inlined += slots[3];
                            c.codecs.coded += slots[4];
                        }
                    }
                }
                c.parts += parts.len() as u64;
            }
            Ok(())
        })();
        drop(_mcxt);
        MemoryContextDelete(cx.cast());
        res?;
        Ok(c)
    }
}
pub unsafe fn sift_f2_say_build(heap: &HostRel, index: &HostRel, start: i64, rows: u64, choices: SiftF2Choices) {
    pg_call_res(Some(index), || unsafe {
        let us = GetCurrentTimestamp() - start;
        let env = cf2_env_flags();
        let notice_on = (env.n0 & 4) != 0;
        let async_on = (env.n0 & 8) != 0;
        let log_min = env.i1 as i32;
        if async_on && !index.is_temporary() && notice_on {
            let diag = (crate::host::bindings().maint.sift_maint_diag)();
            let reason = (crate::host::bindings().maint.sift_maint_worker_blocker)(&diag);
            if let Some(reason) = reason {
                let msg = format!("sift_col index \"{}\": background maintenance is unavailable", index.name());
                report(SAY_NOTICE, &msg, Some(&reason.to_string_lossy()), None);
            }
        }
        let chose = sift_f2_ux_chose(&choices);
        let client = notice_on && sift_ux_should_emit_build(us, rows, chose, false);
        let server = sift_f2_ux_log_due(us, log_min);
        if !client && !server {
            return Ok(());
        }
        let census = f2_census(index, true)?;
        let (name, extra) = (c_text(&index.name()), c_text(&sift_f2_ux_build_extra(&census)));
        let mut line = [0; SIFT_UX_LINE];
        let op = SiftUxOp {
            am: c"sift_col".as_ptr(),
            name: name.as_ptr(),
            extra: extra.as_ptr(),
            elapsed_us: us,
            rows,
            bytes: u64::from(rel_nblocks(index)?) * (SIFT_RS_BLCKSZ as u64),
            heap_bytes: u64::from(rel_nblocks(heap)?) * (SIFT_RS_BLCKSZ as u64),
            ..Default::default()
        };
        let line = sift_pg_base::cstr::cstr_lossy(sift_ux_build_line(line.as_mut_ptr(), line.len(), (&raw const op)));
        if server {
            report(LOG_SERVER_ONLY, &line, None, None);
        }
        if client {
            let qa = pg_leaf!(Cf2QualifiedName; p0: index.as_ptr()).try_run()?;
            let qname = sift_pg_base::cstr::cstr_lossy(qa.p1.cast());
            let detail = chose.then(|| format!("Chosen from the data: {}.", sift_f2_ux_choices(&choices)));
            let hint = format!("Inspect layout with SELECT * FROM sift.status('{qname}');");
            report(SAY_NOTICE, &line, detail.as_deref(), Some(&hint));
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_f2_trace_begin(t: *mut CSiftF2Trace, index: *mut HostRel, job: c_int, census: bool) {
    pg_call_res(unsafe { index.as_ref() }, || unsafe {
        let pages_before = u64::from(rel_nblocks(&*index)?);
        let before = if census { f2_census(&*index, true)? } else { SiftF2Census::default() };
        *t = CSiftF2Trace {
            index,
            start: GetCurrentTimestamp(),
            pages_before,
            before,
            began: job != SIFT_JOB_NONE && (crate::host::bindings().crt.sift_progress_begin)(index, job),
            census,
            _pad: [0; 6],
        };
        Ok(())
    });
}
pub unsafe extern "C" fn sift_f2_trace_phase(t: *const CSiftF2Trace, phase: *const c_char) {
    unsafe { (crate::host::bindings().crt.sift_progress_phase)((*t).index, phase) };
}
pub unsafe fn sift_f2_trace_phase_total(t: &CSiftF2Trace, phase: &core::ffi::CStr, total: u64) {
    unsafe { (crate::host::bindings().crt.sift_progress_phase_total)(t.index.cast(), phase.as_ptr(), total) };
}
pub extern "C" fn sift_f2_trace_step(done: i64, bytes: u64) {
    (crate::host::bindings().crt.sift_progress_step)(done, bytes);
}
pub unsafe extern "C" fn sift_f2_trace_end(t: *mut CSiftF2Trace) {
    unsafe {
        (crate::host::bindings().crt.sift_progress_end)((*t).began);
        (*t).began = false;
    }
}
fn index_facts(t: &CSiftF2Trace, dead_rows: u64, shrink_deferred: bool) -> Result<SiftF2IndexFacts, SiftError> {
    unsafe {
        let pages = rel_nblocks(&*t.index)?;
        let meta =
            sift_pg_base::pg::pg_try_call(|| crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(t.index))?;
        let high = meta.high_water;
        Ok(SiftF2IndexFacts {
            name: c_text(&(*t.index).name()),
            elapsed_us: GetCurrentTimestamp() - t.start,
            dead_rows,
            block_size: SIFT_RS_BLCKSZ as u32,
            pages_before: t.pages_before,
            pages_after: u64::from(pages),
            before: t.before,
            after: f2_census(&*t.index, true)?,
            shrink_deferred,
            free_blocks: u64::from(pages.saturating_sub(high)),
        })
    }
}
pub unsafe fn sift_f2_say_vacuum(tr: &CSiftF2Trace, elevel: c_int, tuples_removed: f64, shrink_deferred: bool) {
    unsafe {
        if elevel != 17 {
            return;
        }
        pg_call_res(tr.index.as_ref(), || {
            let v = index_facts(tr, tuples_removed as u64, shrink_deferred)?;
            let mut line = [0; SIFT_UX_LINE];
            let line = sift_ux_vacuum_line(line.as_mut_ptr(), line.len(), &sift_f2_ux_vacuum_op(&v));
            report(SAY_INFO, &sift_pg_base::cstr::cstr_lossy(line), None, None);
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_f2_say_maintain(t: *const CSiftF2Trace) {
    unsafe {
        let tr = &*t;
        pg_call_res(tr.index.as_ref(), || {
            let v = index_facts(tr, 0, false)?;
            let log_min = cf2_env_flags().i1 as i32;
            let client = sift_ux_should_emit_timing(v.elapsed_us);
            let server = sift_f2_ux_log_due(v.elapsed_us, log_min);
            if !client && !server {
                return Ok(());
            }
            let mut line = [0; SIFT_UX_LINE];
            let line = sift_ux_maintain_line(line.as_mut_ptr(), line.len(), &sift_f2_ux_index_op(&v));
            let line = sift_pg_base::cstr::cstr_lossy(line);
            if server {
                report(LOG_SERVER_ONLY, &line, None, None);
            }
            if client {
                report(SAY_NOTICE, &line, None, None);
            }
            Ok(())
        });
    }
}
pub fn sift_f2_table_trace_begin(rel: &HostRel) -> Result<CSiftF2TableTrace, SiftError> {
    Ok(CSiftF2TableTrace {
        // SAFETY: reads the clock.
        start: GetCurrentTimestamp(),
        parts_before: f2_census(rel, false)?.parts,
        bytes_before: u64::from(rel_nblocks(rel)?) * (SIFT_RS_BLCKSZ as u64),
    })
}
pub fn sift_f2_say_table_vacuum(
    trace: &CSiftF2TableTrace,
    rel: &HostRel,
    removed: u64,
    batches: u32,
    live: u64,
    dead_not_removable: u64,
) -> Result<(), SiftError> {
    let facts = SiftF2TableFacts {
        name: rel.name(),
        // SAFETY: reads the clock.
        elapsed_us: GetCurrentTimestamp() - trace.start,
        removed,
        batches,
        live,
        dead_not_removable,
        parts_before: trace.parts_before,
        parts_after: f2_census(rel, false)?.parts,
        bytes_before: trace.bytes_before,
        bytes_after: u64::from(rel_nblocks(rel)?) * (SIFT_RS_BLCKSZ as u64),
    };
    report(SAY_INFO, &sift_f2_ux_table_vacuum_line(&facts), None, None);
    Ok(())
}
