use crate::abi::bm::SIFT_SEG_IMMUTABLE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_arg_bool, sift_cpg_arg_oid, sift_cpg_cstr_to_text, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_pfree, sift_cpg_srf_init, sift_cpg_tuple_form_datum,
};
use crate::common::host_out;
use crate::core::SiftColBatchC;
use crate::core::order_bound::sift_colk_unit_rows;
use crate::maint::inspect_orch::{
    ExtRowC, SiftIndexStatsC, SiftRsMaintIndexInfoScanArgs, SiftRsMaintLeavesScanArgs,
    sift_rs_maint_extents_emit, sift_rs_maint_index_info_scan, sift_rs_maint_leaves_emit,
    sift_rs_maint_leaves_scan, sift_rs_maint_repair_scan, sift_rs_maint_segments_sql,
    sift_rs_maint_stats_scan,
};
use crate::maint::merge::orch::{
    BeginColwWithFillArgs, begin_colw_with_fill, sift_rs_maint_set_unordered,
};
use crate::maint::ops::{
    sift_cpg_mnt_is_ov_cb, sift_cpg_mnt_leaves_unit_cb, sift_cpg_mnt_pagg_rewrite_cb,
    sift_cpg_mnt_repair_gate_cb,
};
use crate::maint::{
    maint_after_build, maint_merge_workers, sift_rs_maint_overlay_rows,
    sift_rs_maint_reindex_wanted, sift_rs_maint_unit_floor_applies,
};
use crate::order::{SiftRsColkWriteArgs, sift_rs_colk_write};
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::host_mcxt_delete;
use crate::root::am::sift_col_format_minor;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{sift_colw_rows, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_add, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::table::col::api::SiftColSchema;
use crate::wbuf::SIFT_SEG_WBUF_SEALED;
use crate::wbuf::stream::{
    SiftCWbufStreamC, sift_cwbuf_stream_batches, sift_cwbuf_stream_kinds_exact,
    sift_cwbuf_stream_rows, sift_rs_cwbuf_stream_collect, sift_rs_cwbuf_stream_next,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use std::ffi::CString;
static WORKER_WORKED: AtomicBool = AtomicBool::new(false);
use crate::abi::consts::{SIFT_DIR_POLICY_MAX, SIFT_STEP_DONE};
use crate::abi::consts_shared::SIFT_SHRINK_OPEN;
use crate::bm25::pg_b::maint::SIFT_STEP_FAILED;
use crate::consts::{SIFT_SEG_ROOTS, SIFT_SEG_XPENDING, SIFT_STEP_IDLE};
#[inline]
fn cstr_datum(s: *const c_char) -> Result<usize, SiftError> {
    unsafe {
        let bytes = if s.is_null() {
            b"" as &[u8]
        } else {
            CStr::from_ptr(s).to_bytes()
        };
        host_out(0, |output, err| {
            sift_cpg_cstr_to_text(bytes.as_ptr().cast(), bytes.len() as c_int, output, err)
        })
    }
}
#[inline]
fn str_datum(s: &str) -> Result<usize, SiftError> {
    host_out(0, |output, err| unsafe {
        sift_cpg_cstr_to_text(s.as_ptr().cast(), s.len() as c_int, output, err)
    })
}
#[inline]
fn form_row(fcinfo: *mut HostCallInfo, vals: &[usize], nulls: &[bool]) -> Result<usize, SiftError> {
    host_out(0, |output, err| unsafe {
        sift_cpg_tuple_form_datum(fcinfo, vals.as_ptr(), nulls.as_ptr(), output, err)
    })
}
use super::worker_dispatch as worker;
use crate::col::pg_prim::sift_cpg_dir_free;
fn init_srf(fcinfo: *mut HostCallInfo) -> Result<*mut sift_abi::handles::ReturnSetInfo, SiftError> {
    host_out(ptr::null_mut(), |output, err| unsafe {
        sift_cpg_srf_init(fcinfo, output, err)
    })
}
fn open_inspect(relid: u32, usage: *const c_char) -> Result<*mut HostRel, SiftError> {
    host_out(ptr::null_mut(), |out, err| unsafe {
        worker::open_inspect(relid, usage, out, err)
    })
}
fn dir_read(index: *mut HostRel, col_dir: bool) -> Result<worker::Directory, SiftError> {
    host_out(worker::Directory::default(), |out, err| unsafe {
        worker::read_directory(index, col_dir, out, err)
    })
}
pub(crate) fn maint_sql_impl(which: c_int, fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let relid = sift_cpg_arg_oid(fcinfo, 0);
        match which {
            0 => {
                let index = open_inspect(relid, ptr::null())?;
                let mut sc = crate::maint::worker_dispatch::SqlStatusAux {
                    arg0: (index).cast(),
                    flag0: true,
                    ..Default::default()
                };
                let res = sc.execute();
                worker::close_inspection(index);
                res?;
                let why = sc.arg0.cast::<c_char>();
                if why.is_null() {
                    let mut nc = crate::maint::worker_dispatch::SqlMaintain {
                        arg0: (fcinfo).cast(),
                        number1: 1,
                        ..Default::default()
                    };
                    nc.execute()?;
                    Ok(0)
                } else {
                    cstr_datum(why)
                }
            }
            1 => {
                let index = open_inspect(relid, ptr::null())?;
                let mut sc = crate::maint::worker_dispatch::SqlStatusAux {
                    arg0: (index).cast(),
                    flag0: false,
                    ..Default::default()
                };
                let res = (|| -> Result<usize, SiftError> {
                    sc.execute()?;
                    let (why, idx_ref) = (sc.arg0.cast::<c_char>(), sc.arg1.cast::<c_char>());
                    let [last_vac, ch, th, maint_req_at] =
                        [sc.number0, sc.number1, sc.number2, sc.number3];
                    let [has_ch, async_on, recovery, is_temp] =
                        [sc.flag0, sc.flag1, sc.flag2, sc.flag3];
                    let heap_oid = sc.value0 as u32;
                    let mut bl: Vec<usize> = Vec::with_capacity(4);
                    if !async_on {
                        bl.push(str_datum("sift.async_maintenance is off")?);
                    }
                    if recovery {
                        bl.push(str_datum("standby")?);
                    }
                    if is_temp {
                        bl.push(str_datum("temporary table")?);
                    }
                    if !why.is_null() && sift_rs_maint_reindex_wanted(why) {
                        let ws = CStr::from_ptr(why).to_string_lossy();
                        let rs = if idx_ref.is_null() {
                            String::new()
                        } else {
                            CStr::from_ptr(idx_ref).to_string_lossy().into_owned()
                        };
                        let msg = format!(
                            "REINDEX recommended ({ws}): the server does not rewrite an index by itself, REINDEX INDEX CONCURRENTLY {rs} does"
                        );
                        bl.push(str_datum(&msg)?);
                    }
                    let mut ac = crate::maint::worker_dispatch::SqlMaintain {
                        arg0: (bl.as_ptr().cast_mut()).cast(),
                        number0: bl.len() as i64,
                        number1: 2,
                        ..Default::default()
                    };
                    ac.execute()?;
                    let vals: [usize; 7] = [
                        heap_oid as usize,
                        last_vac as usize,
                        ch as usize,
                        th as usize,
                        if why.is_null() { 0 } else { cstr_datum(why)? },
                        maint_req_at as usize,
                        ac.value0 as usize,
                    ];
                    let nulls: [bool; 7] = [
                        false,
                        !has_ch || last_vac == 0,
                        !has_ch,
                        !has_ch,
                        why.is_null(),
                        maint_req_at == 0,
                        false,
                    ];
                    form_row(fcinfo, &vals, &nulls)
                })();
                worker::close_inspection(index);
                res
            }
            2 => {
                let mut mc = crate::maint::worker_dispatch::SqlMaintain {
                    value0: u64::from(relid),
                    number0: 0,
                    ..Default::default()
                };
                mc.execute()?;
                Ok(usize::from(mc.flag0))
            }
            3 => {
                let dry = sift_cpg_arg_bool(fcinfo, 1);
                let mut rsi = ptr::null_mut();
                let mut lc = crate::maint::worker_dispatch::SqlRepairLock {
                    value0: u64::from(relid),
                    flag0: true,
                    ..Default::default()
                };
                lc.execute()?;
                let index = lc.arg0.cast::<HostRel>();
                let res = (|| -> Result<(), SiftError> {
                    host_result!(sift_cpg_srf_init(fcinfo, &mut rsi))?;
                    let dc = dir_read(index, false)?;
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_maint_repair_scan(
                        index,
                        mcxt,
                        opt_slice(dc.segments, dc.nsegs.max(0) as usize),
                        dry,
                        sift_cpg_mnt_repair_gate_cb,
                        rsi.cast(),
                    )
                })();
                let mut uc = crate::maint::worker_dispatch::SqlRepairLock {
                    arg0: (index).cast(),
                    flag0: false,
                    ..Default::default()
                };
                let _ = uc.execute();
                res?;
                Ok(0)
            }
            4 => {
                let index = open_inspect(relid, c"index_info".as_ptr())?;
                let res = (|| -> Result<usize, SiftError> {
                    let dc = dir_read(index, true)?;
                    let (segs, nsegs, nblocks) = (dc.segments, dc.nsegs, dc.nblocks);
                    let high_water = dc.high_water;
                    let mut ic = crate::maint::worker_dispatch::SqlInfoAux {
                        arg0: (index).cast(),
                        number0: i64::from(nsegs),
                        flag0: false,
                        ..Default::default()
                    };
                    ic.execute()?;
                    let [plain, plain_segs_p, nplain_p, simd_p] =
                        [ic.arg0, ic.arg1, ic.arg2, ic.arg3];
                    let [fs_blocks, fs_reusable, fs_records, ncols] =
                        [ic.number0, ic.number1, ic.number2, ic.number3];
                    let [rec, busy] = [ic.flag0, ic.flag1];
                    let (plain_segs, nplain_ptr, simd_name) = (
                        plain_segs_p.cast::<SiftSegEntry>(),
                        nplain_p.cast::<c_int>(),
                        simd_p.cast::<c_char>(),
                    );
                    let (mut rows, mut bytes, mut units, mut pb, mut pu) =
                        (0i64, 0i64, 0i64, 0i64, 0i64);
                    let mut nwbuf: c_int = 0;
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_maint_index_info_scan(SiftRsMaintIndexInfoScanArgs {
                        index,
                        mcxt,
                        segs: opt_slice(segs, nsegs.max(0) as usize),
                        plain_segs,
                        nplain_out: nplain_ptr,
                        rows_out: &mut rows,
                        bytes_out: &mut bytes,
                        units_out: &mut units,
                        pb_out: &mut pb,
                        pu_out: &mut pu,
                        nwbuf_out: &mut nwbuf,
                    })?;
                    let mut fc = crate::maint::worker_dispatch::SqlInfoAux {
                        arg0: (plain),
                        flag0: true,
                        ..Default::default()
                    };
                    fc.execute()?;
                    units += fc.number0;
                    let vals: [usize; 16] = [
                        nblocks as usize,
                        high_water as usize,
                        fs_blocks as usize,
                        fs_reusable as usize,
                        fs_records as usize,
                        nsegs as usize,
                        SIFT_DIR_POLICY_MAX as usize,
                        rows as usize,
                        bytes as usize,
                        units as usize,
                        nwbuf as usize,
                        ncols as usize,
                        usize::from(!rec && busy),
                        cstr_datum(simd_name)?,
                        pb as usize,
                        pu as usize,
                    ];
                    let mut nulls = [false; 16];
                    nulls[12] = rec;
                    form_row(fcinfo, &vals, &nulls)
                })();
                worker::close_inspection(index);
                res
            }
            5 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<(), SiftError> {
                    let rsi = init_srf(fcinfo)?;
                    let mut ec = crate::maint::worker_dispatch::SqlExtents {
                        arg0: (index).cast(),
                        ..Default::default()
                    };
                    ec.execute()?;
                    sift_rs_maint_extents_emit(
                        rsi.cast(),
                        ec.arg1.cast::<ExtRowC>(),
                        ec.number0 as c_int,
                    )
                })();
                worker::close_inspection(index);
                res?;
                Ok(0)
            }
            6 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<usize, SiftError> {
                    let dc = dir_read(index, false)?;
                    let mut sc = crate::maint::worker_dispatch::SqlSpace {
                        arg0: (index).cast(),
                        ..Default::default()
                    };
                    sc.execute()?;
                    let tail_what = sc.arg1.cast::<c_char>();
                    let (tail_gen, tail_end, to_blk) = (sc.value0, sc.value1, sc.value2);
                    let vals: [usize; 12] = [
                        dc.nblocks as usize,
                        dc.high_water as usize,
                        sc.number0 as usize,
                        sc.number1 as usize,
                        sc.number2 as usize,
                        sc.number3 as usize,
                        sc.number4 as usize,
                        if tail_what.is_null() {
                            str_datum("none")?
                        } else {
                            cstr_datum(tail_what)?
                        },
                        tail_gen as usize,
                        tail_end as usize,
                        to_blk as usize,
                        sc.number5 as usize,
                    ];
                    let mut nulls = [false; 12];
                    nulls[8] = tail_gen == 0;
                    form_row(fcinfo, &vals, &nulls)
                })();
                worker::close_inspection(index);
                res
            }
            7 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<usize, SiftError> {
                    let dc = dir_read(index, false)?;
                    let (blocked_name, blocked_code) = (dc.blocked_name, dc.blocked_code);
                    let last_shrink = dc.last_shrink;
                    let vals: [usize; 2] = [cstr_datum(blocked_name)?, last_shrink as usize];
                    let nulls: [bool; 2] =
                        [blocked_code == SIFT_SHRINK_OPEN as i64, last_shrink == 0];
                    form_row(fcinfo, &vals, &nulls)
                })();
                worker::close_inspection(index);
                res
            }
            8 => {
                let index = open_inspect(relid, c"segments".as_ptr())?;
                let res = (|| -> Result<(), SiftError> {
                    let rsi = init_srf(fcinfo)?;
                    let dc = dir_read(index, false)?;
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_maint_segments_sql(
                        rsi.cast(),
                        index,
                        mcxt,
                        opt_slice(dc.segments, dc.nsegs.max(0) as usize),
                        dc.tomb_segment,
                    )
                })();
                worker::close_inspection(index);
                res?;
                Ok(0)
            }
            9 => {
                let index = open_inspect(relid, ptr::null())?;
                let res = (|| -> Result<(), SiftError> {
                    let rsi = init_srf(fcinfo)?;
                    let dc = dir_read(index, false)?;
                    let (sc, nsegs) = (dc.schema, dc.nsegs);
                    let ncols = dc.ncols.max(1);
                    let mut ch = vec![0i64; ncols * 5];
                    let mut by = vec![0i64; ncols];
                    let mut dn = vec![0i64; ncols];
                    let mut db = vec![0i64; ncols];
                    let mut paths: Vec<*const c_char> = vec![ptr::null(); ncols];
                    let mut types: Vec<*const c_char> = vec![ptr::null(); ncols];
                    let mcxt = sift_cpg_mcxt_current();
                    sift_rs_maint_leaves_scan(SiftRsMaintLeavesScanArgs {
                        index,
                        mcxt,
                        sc,
                        segs: opt_slice(dc.segments, nsegs.max(0) as usize),
                        unit_tally_cb: sift_cpg_mnt_leaves_unit_cb,
                        ch: ch.as_mut_ptr(),
                        by: by.as_mut_ptr(),
                        dn: dn.as_mut_ptr(),
                        db: db.as_mut_ptr(),
                    })?;
                    let mut nc = crate::maint::worker_dispatch::SqlLeavesNames {
                        arg0: (index).cast(),
                        arg1: (sc).cast(),
                        arg2: (paths.as_mut_ptr()).cast(),
                        arg3: (types.as_mut_ptr()).cast(),
                        ..Default::default()
                    };
                    nc.execute()?;
                    sift_rs_maint_leaves_emit(
                        rsi.cast(),
                        sc,
                        paths.as_ptr(),
                        types.as_ptr(),
                        ch.as_ptr(),
                        by.as_ptr(),
                        db.as_ptr(),
                    )
                })();
                worker::close_inspection(index);
                res?;
                Ok(0)
            }
            _ => Ok(0),
        }
    }
}
pub(crate) fn col_stats_impl(
    index: *mut HostRel,
    st: *mut SiftIndexStatsC,
) -> Result<(), SiftError> {
    let dc = dir_read(index, false)?;
    let mcxt = unsafe { sift_cpg_mcxt_current() };
    unsafe {
        sift_rs_maint_stats_scan(
            index,
            mcxt,
            opt_slice(dc.segments, dc.nsegs.max(0) as usize),
            &mut *st.cast::<SiftIndexStatsC>(),
        )
    }
}
pub(crate) fn roots_verify_impl(index: *mut HostRel, heap: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        let dc = dir_read(index, false)?;
        if dc.recovery {
            sift_cpg_dir_free(dc.snapshot);
            return Ok(());
        }
        let (segs, nsegs) = (dc.segments, dc.nsegs as usize);
        let mut gens: Vec<u64> = Vec::new();
        let mut nd = 0u64;
        for e in opt_slice(segs, nsegs) {
            if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_ROOTS) == 0 {
                gens.push(e.seg_gen);
                nd += e.ndocs;
            }
        }
        sift_cpg_dir_free(dc.snapshot);
        if gens.is_empty() {
            return Ok(());
        }
        let mut rc = crate::maint::maintenance_dispatch::RootsCheckCommit {
            arg0: (index).cast(),
            arg1: (heap).cast(),
            arg2: (gens.as_mut_ptr()).cast(),
            number0: gens.len() as i64,
            value0: nd,
            ..Default::default()
        };
        rc.execute()
    }
}
#[repr(C)]
pub(crate) struct PromotePrepC {
    pub cx: *mut HostMemCtx,
    pub old_cx: *mut HostMemCtx,
    pub wt: *mut c_void,
    pub st: *mut SiftCWbufStreamC,
    pub schema: *const SiftColSchema,
    pub policy: *const c_void,
    pub pagg: *mut SiftCPaggSpecC,
    pub fill: *mut c_void,
    pub s_flags: u16,
    pub is_index: bool,
    pub key_cut: bool,
    pub cut: *const c_int,
    pub ncut: c_int,
    pub unit_floor: u32,
    pub aim: u32,
    pub budget: usize,
    pub ba: *mut SiftColBatchC,
    pub neu0: *mut SiftSegEntry,
    pub nb: c_int,
    pub fmt: c_int,
    pub ctx_state: *mut c_void,
}
pub(crate) fn promote_next_impl(index: *mut HostRel) -> Result<c_int, SiftError> {
    unsafe {
        let dc = dir_read(index, true)?;
        let snap = dc.snapshot;
        let segs = dc.segments;
        let nsegs = dc.nsegs as usize;
        let mut sealed_idx: Option<usize> = None;
        let mut imm: Vec<SiftSegEntry> = Vec::new();
        let mut xpend: Vec<usize> = Vec::new();
        for (i, &e) in opt_slice(segs, nsegs).iter().enumerate() {
            if e.kind == SIFT_SEG_IMMUTABLE {
                imm.push(e);
                if (e.flags & SIFT_SEG_XPENDING) != 0 {
                    xpend.push(i);
                }
            } else if e.kind == SIFT_SEG_WBUF_SEALED && sealed_idx.is_none() {
                sealed_idx = Some(i);
            }
        }
        let mut prep = core::mem::MaybeUninit::<PromotePrepC>::zeroed();
        let prep_res = host_result!(worker::prepare_promotion(
            index,
            snap.cast(),
            &xpend,
            sealed_idx,
            prep.as_mut_ptr()
        ));
        if prep_res.is_err() || sealed_idx.is_none() {
            sift_cpg_dir_free(snap);
            prep_res?;
            return Ok(SIFT_STEP_IDLE);
        }
        let p = prep.assume_init();
        let mut rows = 0u64;
        let mut fmt = p.fmt;
        let mut idx_rows = 0u64;
        let write_res = (|| -> Result<(), SiftError> {
            if p.nb > 0 {
                let (r_out, f_out, ir_out) = promote_write_impl(index, &p, &imm)?;
                rows = r_out;
                fmt = f_out;
                idx_rows = ir_out;
                host_result!(worker::finish_write(p.ctx_state.cast(), fmt, idx_rows))?;
            }
            Ok(())
        })();
        let commit_res = sift_pg_base::host_result!(worker::commit_promotion(
            p.ctx_state.cast(),
            rows,
            write_res.is_ok()
        ));
        sift_cpg_mcxt_switch(p.old_cx);
        sift_cpg_dir_free(snap);
        let _ = host_mcxt_delete(p.cx);
        write_res?;
        commit_res?;
        Ok(SIFT_STEP_DONE)
    }
}
fn promote_write_impl(
    index: *mut HostRel,
    p: &PromotePrepC,
    imm: &[SiftSegEntry],
) -> Result<(u64, c_int, u64), SiftError> {
    unsafe {
        use crate::consts::SIFT_COL_FORMAT_TAGS;
        let mut fmt = sift_col_format_minor.load(Ordering::Relaxed);
        let nbr = sift_cwbuf_stream_rows(&*p.st);
        let nb = sift_cwbuf_stream_batches(&*p.st);
        if !sift_cwbuf_stream_kinds_exact(&*p.st) {
            fmt = fmt.min(SIFT_COL_FORMAT_TAGS);
        }
        let w = begin_colw_with_fill(BeginColwWithFillArgs {
            index,
            wt: p.wt,
            schema: p.schema,
            policy: p.policy,
            fmt,
            cx: p.cx,
            budget: p.budget,
            fill: p.fill,
        })?;
        let (mut idx_rows, mut largest) = (nbr, 0u64);
        for e in imm {
            idx_rows += e.ndocs;
            largest = largest.max(e.ndocs);
        }
        sift_colw_set_index_rows(w, idx_rows);
        if p.is_index {
            sift_pg_base::host_result!(sift_cpg_mnt_pagg_rewrite_cb(
                index,
                imm.as_ptr(),
                imm.len() as c_int,
                p.pagg
            ))?;
        }
        (*p.pagg).lean = p.is_index && sift_cpg_mnt_is_ov_cb(nbr, largest);
        let ovr = sift_rs_maint_overlay_rows(
            opt_slice(imm.as_ptr(), (imm.len() as c_int) as usize),
            imm.len() as c_int,
            &[],
            0,
        );
        sift_rs_maint_set_unordered(&mut *p.pagg, &*p.schema, nbr + ovr, idx_rows);
        sift_rs_colw_set_preagg(w, p.pagg)?;
        let use_floor =
            !p.key_cut && sift_rs_maint_unit_floor_applies(p.unit_floor, nbr, nb.max(0) as u64);
        if p.key_cut || use_floor {
            let (c_ptr, c_n, u_rows) = if p.key_cut {
                (p.cut, p.ncut, sift_colk_unit_rows(p.aim))
            } else {
                (ptr::null(), 0, p.unit_floor)
            };
            sift_rs_colw_set_keyed(w, p.aim, c_ptr, c_n)?;
            let mut bs = ptr::null_mut();
            sift_rs_cwbuf_stream_collect(&mut *p.st, p.cx, &mut bs)?;
            sift_pg_base::guard::result_out(0i32, |output| {
                sift_rs_colk_write(SiftRsColkWriteArgs {
                    w,
                    in_batches: bs,
                    nin: nb,
                    schema: p.schema,
                    leaf: c_ptr,
                    nleaf: c_n,
                    unit_rows: u_rows,
                    cx: p.cx,
                    unit_base: 0,
                    out: output,
                })
            })?;
        } else {
            loop {
                let got = sift_pg_base::guard::result_out(false, |output| {
                    sift_rs_cwbuf_stream_next(p.st, p.ba, output)
                })?;
                if !got {
                    break;
                }
                sift_rs_colw_add(w, p.ba)?;
            }
        }
        let rows = sift_colw_rows(&*w);
        sift_rs_colw_finish(w, p.neu0)?;
        (*p.neu0).flags |= p.s_flags & SIFT_SEG_ROOTS;
        Ok((rows, fmt, idx_rows))
    }
}
pub(crate) fn build_merge_impl(
    index: *mut HostRel,
    gap: u32,
    gapn: u32,
    workers: c_int,
) -> Result<(), SiftError> {
    let res = unsafe { host_result!(worker::build_merge(index, gap, gapn, workers)) };
    maint_merge_workers.store(0, Ordering::Relaxed);
    maint_after_build.store(false, Ordering::Relaxed);
    res
}
pub(crate) fn track_step_impl(index: *mut HostRel) -> Result<c_int, SiftError> {
    host_out(0, |out, err| unsafe { worker::track_step(index, out, err) })
}
pub(crate) fn worker_main_impl(main_arg: usize, kind: c_int) -> Result<(), SiftError> {
    unsafe { host_result!(worker::run_worker(main_arg, kind)) }
}
pub(crate) fn worker_step_impl(indexoid: u32, last: bool) -> Result<c_int, SiftError> {
    let mut c = crate::maint::worker_dispatch::WorkerStepTx {
        value0: u64::from(indexoid),
        flag0: last,
        flag1: WORKER_WORKED.load(Ordering::Relaxed),
        ..Default::default()
    };
    c.execute()?;
    let r = c.number0 as c_int;
    if r == SIFT_STEP_DONE {
        WORKER_WORKED.store(true, Ordering::Relaxed);
    } else if r == SIFT_STEP_FAILED {
        for cut in 0..2 {
            let mut sc = crate::maint::worker_dispatch::WorkerFailSweep {
                value0: u64::from(indexoid),
                number0: cut,
                ..Default::default()
            };
            sc.execute()?;
            if cut == 0 && sc.number1 <= 0 {
                break;
            }
        }
    }
    let _ = (CString::default, sift_cpg_pfree);
    Ok(r)
}
