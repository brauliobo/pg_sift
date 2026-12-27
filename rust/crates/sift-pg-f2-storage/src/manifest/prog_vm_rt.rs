//! Format 2 build progress, census/UX, XLog/RMGR orchestration, and `SIFT_TESTING`
//! SQL helpers migrated out of `core_f2_prog_vm_pg.c`, `core_f2_mf_xlog_pg.c`,
//! `core_f2_io_leaf_pg.c`, and `core_f2_prim_sweep_pg.c`.

use crate::manifest::core_f2::Cf2Allocset;
use crate::manifest::core_f2::Cf2MetaRead;
use crate::manifest::core_f2::Cf2OpenDesc;
use crate::manifest::core_f2::Cf2Options;
use crate::manifest::core_f2::Cf2QualifiedName;
use crate::manifest::core_f2::Cf2ReadGranule;
use crate::manifest::core_f2::Cf2ScopeCount;
use crate::manifest::core_f2::PeekReport;
use crate::manifest::core_f2::PeekSwitchContext;
use core::cell::Cell;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_base::pg_leaf;

use sift_abi::{HostRel, SIFT_RS_BLCKSZ};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;

use super::core_walk_meta::sift_rs_f2_codec_class;
use super::pg_io::{pg_call_res, rel_nblocks};
use crate::f2::storage::meta::ux::{
    SiftF2Census, SiftF2Choices, SiftF2IndexFacts, SiftF2TableFacts, SiftUxOp,
    sift_f2_ux_build_extra, sift_f2_ux_choices, sift_f2_ux_chose, sift_f2_ux_log_due,
    sift_f2_ux_maintain_op, sift_f2_ux_table_vacuum_line, sift_f2_ux_vacuum_op,
};
use crate::host::sift_mem_maint_kb;
use crate::host::{
    sift_progress_begin, sift_progress_build_phase, sift_progress_build_rows, sift_progress_end,
    sift_progress_phase, sift_progress_phase_total, sift_progress_step,
};
use crate::manifest::core_f2::GetCurrentTimestamp;
use crate::manifest::core_f2::MemoryContextDelete;
use crate::manifest::core_f2::cf2_env_flags;
use crate::manifest::core_f2::cf2_rel_flags;
use crate::manifest::core_f2::is_parallel_worker;
use crate::manifest::core_f2::pgstat_progress_end_command;
use crate::manifest::core_f2::pgstat_progress_parallel_incr_param;
use crate::manifest::core_f2::pgstat_progress_start_command;
use crate::manifest::core_f2::pgstat_progress_update_multi_param;
use crate::manifest::core_f2::pgstat_progress_update_param;
use crate::manifest::core_f2::sift_build_heap_total;
use sift_pg_core::sys::root::format_ux::{
    sift_ux_build_line, sift_ux_maintain_line, sift_ux_should_emit_build,
    sift_ux_should_emit_timing, sift_ux_vacuum_line,
};

const CENSUS_SAMPLE_PARTS: u64 = 16;
const SIFT_UX_LINE: usize = 256;
use crate::abi::consts::SIFT_JOB_NONE;
use crate::f2::consts::{SIFT_F2_PHASE_SAMPLE, SIFT_F2_PHASE_SCAN, SIFT_F2_PHASE_SCOPE};
use sift_pg_base::abi::consts::QUANTITY_BUFFER_BYTES;

/* PG commands/progress.h constants */
use crate::abi::consts::{
    PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_DONE, PROGRESS_CREATEIDX_TUPLES_TOTAL,
};
const PROGRESS_COMMAND_VACUUM: c_int = 1;
const PROGRESS_CREATEIDX_PARTITIONS_TOTAL: c_int = 13;
const PROGRESS_CREATEIDX_PARTITIONS_DONE: c_int = 14;
const PROGRESS_VACUUM_PHASE: c_int = 0;
const PROGRESS_VACUUM_TOTAL_HEAP_BLKS: c_int = 1;
const PROGRESS_VACUUM_HEAP_BLKS_SCANNED: c_int = 2;
const PROGRESS_VACUUM_NUM_INDEX_VACUUMS: c_int = 4;
const PROGRESS_VACUUM_MAX_DEAD_TUPLE_BYTES: c_int = 5;
const PROGRESS_VACUUM_DEAD_TUPLE_BYTES: c_int = 6;
const PROGRESS_VACUUM_NUM_DEAD_ITEM_IDS: c_int = 7;
const PROGRESS_VACUUM_INDEXES_TOTAL: c_int = 8;
const PROGRESS_VACUUM_INDEXES_PROCESSED: c_int = 9;
const PROGRESS_VACUUM_PHASE_SCAN_HEAP: i64 = 1;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2RowTicker {
    pub pending: u32,
}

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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2TableTrace {
    pub start: i64,
    pub parts_before: u64,
    pub bytes_before: u64,
}

pub use crate::abi::sift_types::SiftChunkRef as CSiftChunkRef;

thread_local! {
    static VACUUM_TOTAL_BLOCKS: Cell<u32> = const { Cell::new(0) };
}

fn pg_ereport(lvl: u32, msg: *const c_char, detail: *const c_char, hint: *const c_char) {
    let mut a = PeekReport {
        n0: lvl,
        p2: hint.cast_mut().cast(),
        p1: detail.cast_mut().cast(),
        p0: msg.cast_mut().cast(),
    };
    unsafe { a.read() };
}

/* ---- Progress, Census & UX exports ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_choices(index: *mut HostRel) -> SiftF2Choices {
    pg_call_res(index, || {
        let mut a = pg_leaf!(Cf2Options; p0: index);
        unsafe { a.try_call() }?;
        Ok(SiftF2Choices {
            key_order: a.b0,
            paths: a.b1,
            scope: a.b2,
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_codec_class(ref_ptr: *const CSiftChunkRef) -> u32 {
    unsafe { sift_rs_f2_codec_class((*ref_ptr).enc) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_progress_phase(phase: c_int) {
    unsafe {
        if !is_parallel_worker() {
            if phase == SIFT_F2_PHASE_SAMPLE {
                sift_progress_build_phase(c"sample".as_ptr(), 0);
            }
            pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, i64::from(phase));
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_progress_heap(heap: *mut HostRel) {
    unsafe {
        if sift_build_heap_total(heap) {
            let rf = cf2_rel_flags(heap);
            sift_progress_build_phase(c"scan".as_ptr(), rf.i0.max(0) as u64);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_progress_parts(index: *mut HostRel, rows: u64, parts: c_int) {
    unsafe {
        if rows != 0 {
            sift_progress_build_phase(c"scan".as_ptr(), rows);
        }
        let is_part = (cf2_rel_flags(index).n0 & 256) != 0;
        let idx = [
            PROGRESS_CREATEIDX_SUBPHASE,
            PROGRESS_CREATEIDX_TUPLES_TOTAL,
            PROGRESS_CREATEIDX_TUPLES_DONE,
            PROGRESS_CREATEIDX_PARTITIONS_TOTAL,
            PROGRESS_CREATEIDX_PARTITIONS_DONE,
        ];
        let val = [
            i64::from(SIFT_F2_PHASE_SCAN),
            rows as i64,
            0,
            i64::from(parts),
            0,
        ];
        pgstat_progress_update_multi_param(if is_part { 3 } else { 5 }, idx.as_ptr(), val.as_ptr());
    }
}

pub unsafe fn sift_f2_progress_part_done(index: *mut HostRel, rows: u64) {
    unsafe {
        sift_progress_build_rows(rows as u32);
        pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, rows as i64);
        if (cf2_rel_flags(index).n0 & 256) == 0 {
            pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, 1);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_progress_rows_flush(t: *mut CSiftF2RowTicker) {
    unsafe {
        let p = (*t).pending;
        pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, i64::from(p));
        sift_progress_build_rows(p);
        (*t).pending = 0;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_progress_scopes(heap: *mut HostRel, index: *mut HostRel) {
    sift_f2_progress_phase(SIFT_F2_PHASE_SCOPE);
    if (unsafe { cf2_rel_flags(heap) }.n0 & 256) == 0 {
        pg_call_res(index, || {
            let mut a = pg_leaf!(Cf2ScopeCount; p0: index);
            unsafe { a.try_call() }?;
            let idx = [
                PROGRESS_CREATEIDX_PARTITIONS_TOTAL,
                PROGRESS_CREATEIDX_PARTITIONS_DONE,
            ];
            let val = [i64::from(a.n0), 0];
            unsafe { pgstat_progress_update_multi_param(2, idx.as_ptr(), val.as_ptr()) };
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_progress_scopes_done(heap: *mut HostRel, index: *mut HostRel) {
    if (unsafe { cf2_rel_flags(heap) }.n0 & 256) == 0 {
        pg_call_res(index, || {
            let mut a = pg_leaf!(Cf2ScopeCount; p0: index);
            unsafe { a.try_call() }?;
            unsafe {
                pgstat_progress_update_param(PROGRESS_CREATEIDX_PARTITIONS_DONE, i64::from(a.n0))
            };
            Ok(())
        });
    }
}

unsafe fn f2_census(rel: *mut HostRel, deep: bool) -> Result<SiftF2Census, SiftError> {
    let mut c = SiftF2Census::default();
    let mut ma = pg_leaf!(Cf2Allocset; p0: c"sift f2 census".as_ptr().cast_mut());
    unsafe { ma.try_call() }?;
    let old = ma.p1;
    let cx = ma.p2;
    let res = (|| -> Result<(), SiftError> {
        let read_guard = crate::manifest::mf::rt_read::StructReadGuard::begin(rel)?;
        let (mr, _meta) =
            crate::manifest::mf::rt_read::read_range_inner(read_guard.as_ref(), None, None, false)?;
        for ent in unsafe { sift_pg_base::guard::opt_slice(mr.entries, mr.n.max(0) as usize) } {
            let parts = crate::manifest::mf::rt_parts::read_parts_vec(
                rel,
                unsafe { &*(ent as *const _ as *const sift_f2_manifest::SiftPartitionEntry) },
                None,
                None,
                None,
                None,
            )?
            .unwrap_or_default();
            if deep {
                for (p, pd) in parts.iter().enumerate() {
                    let mut pa = pg_leaf!(Cf2OpenDesc; p0: rel);
                    pa.p1 = (pd as *const sift_f2_manifest::wire::SiftPartDesc)
                        .cast_mut()
                        .cast();
                    pa.n0 = ent.part_id as u32;
                    unsafe { pa.try_call() }?;
                    let ng = pa.n1;
                    c.granules += u64::from(ng);
                    if c.parts + (p as u64) < CENSUS_SAMPLE_PARTS && ng > 0 {
                        let mut slots = [0u64; 5];
                        let mut ta = Cf2ReadGranule {
                            p2: slots.as_mut_ptr().cast(),
                            p1: pa.p2,
                            p0: rel.cast(),
                        };
                        unsafe { ta.try_call() }?;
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
    let mut sa = pg_leaf!(PeekSwitchContext; p0: old);
    unsafe {
        sa.read();
        MemoryContextDelete(cx.cast());
    }
    res?;
    Ok(c)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_say_build(
    heap: *mut HostRel,
    index: *mut HostRel,
    start: i64,
    rows: u64,
    choices: SiftF2Choices,
) {
    pg_call_res(index, || unsafe {
        let us = GetCurrentTimestamp() - start;
        let env = cf2_env_flags();
        let notice_on = (env.n0 & 4) != 0;
        let async_on = (env.n0 & 8) != 0;
        let log_min = env.i1 as c_int;
        let irf = cf2_rel_flags(index);
        let is_temp = (irf.n0 & 1024) != 0;
        if async_on && !is_temp && notice_on {
            let diag = crate::host::sift_maint_diag();
            let reason = crate::host::sift_maint_worker_blocker(&diag);
            if !reason.is_null() {
                let rname = core::ffi::CStr::from_ptr(irf.p2.cast()).to_string_lossy();
                let msg =
                    format!("sift_col index \"{rname}\": background maintenance is unavailable\0");
                pg_ereport(4, msg.as_ptr().cast(), reason, ptr::null());
            }
        }
        let chose = sift_f2_ux_chose(&choices);
        let client = notice_on && sift_ux_should_emit_build(us, rows, chose, false);
        let server = sift_f2_ux_log_due(us, log_min);
        if !client && !server {
            return Ok(());
        }
        let census = f2_census(index, true)?;
        let mut extra = [0; SIFT_UX_LINE];
        let mut line = [0; SIFT_UX_LINE];
        let mut chosen = [0; QUANTITY_BUFFER_BYTES];
        let extra_p = sift_f2_ux_build_extra(extra.as_mut_ptr(), extra.len(), &census);
        let mut op: SiftUxOp = core::mem::zeroed();
        op.am = c"sift_col".as_ptr();
        op.name = irf.p2.cast();
        op.extra = extra_p;
        op.elapsed_us = us;
        op.rows = rows;
        op.bytes = u64::from(rel_nblocks(index)?) * (SIFT_RS_BLCKSZ as u64);
        op.heap_bytes = u64::from(rel_nblocks(heap)?) * (SIFT_RS_BLCKSZ as u64);
        let _ = sift_ux_build_line(line.as_mut_ptr(), line.len(), (&raw const op));
        if server {
            pg_ereport(2, line.as_ptr(), ptr::null(), ptr::null());
        }
        if client {
            let _ = sift_f2_ux_choices(chosen.as_mut_ptr(), chosen.len(), &choices);
            let qa = pg_leaf!(Cf2QualifiedName; p0: index).try_run()?;
            let qname = core::ffi::CStr::from_ptr(qa.p1.cast()).to_string_lossy();
            let detail = if chose {
                let cs = core::ffi::CStr::from_ptr(chosen.as_ptr()).to_string_lossy();
                Some(format!("Chosen from the data: {cs}.\0"))
            } else {
                None
            };
            let hint = format!("Inspect layout with SELECT * FROM sift.status('{qname}');\0");
            pg_ereport(
                4,
                line.as_ptr(),
                detail.as_ref().map_or(ptr::null(), |s| s.as_ptr().cast()),
                hint.as_ptr().cast(),
            );
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_trace_begin(
    t: *mut CSiftF2Trace,
    index: *mut HostRel,
    job: c_int,
    census: bool,
) {
    pg_call_res(index, || unsafe {
        let pages_before = u64::from(rel_nblocks(index)?);
        let before = if census {
            f2_census(index, true)?
        } else {
            SiftF2Census::default()
        };
        *t = CSiftF2Trace {
            index,
            start: GetCurrentTimestamp(),
            pages_before,
            before,
            began: job != SIFT_JOB_NONE && sift_progress_begin(index, job),
            census,
            _pad: [0; 6],
        };
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_trace_phase(t: *const CSiftF2Trace, phase: *const c_char) {
    unsafe { sift_progress_phase((*t).index, phase) };
}

pub unsafe fn sift_f2_trace_phase_total(t: *const CSiftF2Trace, phase: *const c_char, total: u64) {
    unsafe { sift_progress_phase_total((*t).index.cast(), phase, total) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_trace_step(done: i64, bytes: u64) {
    sift_progress_step(done, bytes);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_trace_end(t: *mut CSiftF2Trace) {
    unsafe {
        sift_progress_end((*t).began);
        (*t).began = false;
    }
}

fn index_facts(
    t: &CSiftF2Trace,
    dead_rows: u64,
    shrink_deferred: bool,
) -> Result<SiftF2IndexFacts, SiftError> {
    let pages = rel_nblocks(t.index)?;
    let mut meta = SiftColMetaPageData::default();
    let mut ma = pg_leaf!(Cf2MetaRead; p1: (&raw mut meta), p0: t.index);
    unsafe { ma.try_call() }?;
    let high = meta.high_water;
    let irf = unsafe { cf2_rel_flags(t.index) };
    Ok(SiftF2IndexFacts {
        name: irf.p2.cast(),
        elapsed_us: unsafe { GetCurrentTimestamp() } - t.start,
        dead_rows,
        block_size: SIFT_RS_BLCKSZ as u32,
        pages_before: t.pages_before,
        pages_after: u64::from(pages),
        before: t.before,
        after: unsafe { f2_census(t.index, true)? },
        shrink_deferred,
        free_blocks: u64::from(pages.saturating_sub(high)),
    })
}

pub unsafe fn sift_f2_say_vacuum(
    t: *const CSiftF2Trace,
    elevel: c_int,
    tuples_removed: f64,
    shrink_deferred: bool,
) {
    if elevel != 17 {
        return;
    }
    let tr = unsafe { &*t };
    pg_call_res(tr.index, || unsafe {
        let v = index_facts(tr, tuples_removed as u64, shrink_deferred)?;
        let mut op: SiftUxOp = core::mem::zeroed();
        let mut line = [0; SIFT_UX_LINE];
        sift_f2_ux_vacuum_op(&mut op, &v);
        let s = sift_ux_vacuum_line(line.as_mut_ptr(), line.len(), (&raw const op));
        pg_ereport(3, s, ptr::null(), ptr::null());
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_say_maintain(t: *const CSiftF2Trace) {
    let tr = unsafe { &*t };
    pg_call_res(tr.index, || unsafe {
        let v = index_facts(tr, 0, false)?;
        let log_min = cf2_env_flags().i1 as c_int;
        let client = sift_ux_should_emit_timing(v.elapsed_us);
        let server = sift_f2_ux_log_due(v.elapsed_us, log_min);
        if !client && !server {
            return Ok(());
        }
        let mut op: SiftUxOp = core::mem::zeroed();
        let mut line = [0; SIFT_UX_LINE];
        sift_f2_ux_maintain_op(&mut op, &v);
        let _ = sift_ux_maintain_line(line.as_mut_ptr(), line.len(), (&raw const op));
        if server {
            pg_ereport(2, line.as_ptr(), ptr::null(), ptr::null());
        }
        if client {
            pg_ereport(4, line.as_ptr(), ptr::null(), ptr::null());
        }
        Ok(())
    });
}

pub unsafe extern "C" fn sift_f2_vacuum_progress_begin(rel: *mut HostRel) {
    unsafe {
        let relid = cf2_rel_flags(rel).n1;
        pgstat_progress_start_command(PROGRESS_COMMAND_VACUUM, relid);
        let idx = [PROGRESS_VACUUM_PHASE, PROGRESS_VACUUM_MAX_DEAD_TUPLE_BYTES];
        let val = [
            PROGRESS_VACUUM_PHASE_SCAN_HEAP,
            i64::from(sift_mem_maint_kb()) * 1024,
        ];
        pgstat_progress_update_multi_param(2, idx.as_ptr(), val.as_ptr());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_vacuum_progress_total(rel: *mut HostRel) {
    pg_call_res(rel, || {
        let n = rel_nblocks(rel)?;
        VACUUM_TOTAL_BLOCKS.with(|c| c.set(n));
        unsafe { pgstat_progress_update_param(PROGRESS_VACUUM_TOTAL_HEAP_BLKS, i64::from(n)) };
        Ok(())
    });
}

pub extern "C" fn sift_f2_vacuum_progress_scanned(done: c_int, nunits: c_int) {
    let tot = i64::from(VACUUM_TOTAL_BLOCKS.with(Cell::get));
    let val = tot * i64::from(done) / i64::from(nunits.max(1));
    unsafe { pgstat_progress_update_param(PROGRESS_VACUUM_HEAP_BLKS_SCANNED, val) };
}

pub extern "C" fn sift_f2_vacuum_progress_phase(phase: c_int) {
    unsafe { pgstat_progress_update_param(PROGRESS_VACUUM_PHASE, i64::from(phase)) };
}

pub extern "C" fn sift_f2_vacuum_progress_dead(ids: u64, bytes: u64, max_bytes: u64, cycles: u32) {
    let idx = [
        PROGRESS_VACUUM_NUM_DEAD_ITEM_IDS,
        PROGRESS_VACUUM_DEAD_TUPLE_BYTES,
        PROGRESS_VACUUM_MAX_DEAD_TUPLE_BYTES,
        PROGRESS_VACUUM_NUM_INDEX_VACUUMS,
    ];
    let val = [
        ids as i64,
        bytes as i64,
        max_bytes as i64,
        i64::from(cycles),
    ];
    unsafe { pgstat_progress_update_multi_param(4, idx.as_ptr(), val.as_ptr()) };
}

pub extern "C" fn sift_f2_vacuum_progress_indexes(nindexes: c_int, processed: c_int) {
    let idx = [
        PROGRESS_VACUUM_INDEXES_TOTAL,
        PROGRESS_VACUUM_INDEXES_PROCESSED,
    ];
    let val = [i64::from(nindexes), i64::from(processed)];
    unsafe { pgstat_progress_update_multi_param(2, idx.as_ptr(), val.as_ptr()) };
}

pub extern "C" fn sift_f2_vacuum_progress_end() {
    unsafe { pgstat_progress_end_command() };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_table_trace_begin(t: *mut CSiftF2TableTrace, rel: *mut HostRel) {
    pg_call_res(rel, || unsafe {
        *t = CSiftF2TableTrace {
            start: GetCurrentTimestamp(),
            parts_before: f2_census(rel, false)?.parts,
            bytes_before: u64::from(rel_nblocks(rel)?) * (SIFT_RS_BLCKSZ as u64),
        };
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_say_table_vacuum(
    t: *const CSiftF2TableTrace,
    rel: *mut HostRel,
    elevel: c_int,
    removed: u64,
    batches: u32,
    live: f64,
    dead: f64,
) {
    if elevel != 17 {
        return;
    }
    pg_call_res(rel, || unsafe {
        let tr = &*t;
        let rf = cf2_rel_flags(rel);
        let f = SiftF2TableFacts {
            name: rf.p2.cast(),
            elapsed_us: GetCurrentTimestamp() - tr.start,
            removed,
            batches,
            live: live as u64,
            dead_not_removable: dead as u64,
            parts_before: tr.parts_before,
            parts_after: f2_census(rel, false)?.parts,
            bytes_before: tr.bytes_before,
            bytes_after: u64::from(rel_nblocks(rel)?) * (SIFT_RS_BLCKSZ as u64),
        };
        let mut line = [0; SIFT_UX_LINE];
        let s = sift_f2_ux_table_vacuum_line(line.as_mut_ptr(), line.len(), &f);
        pg_ereport(3, s, ptr::null(), ptr::null());
        Ok(())
    });
}
