//! Direct Rust implementations of Sift Streaming Aggregate execution
//! (`sift_stream_{begin,next,end,rescan,explain}_rs`, `sift_stream_feed_next_rs`,
//! `sift_stream_emit_rs`), owning `StreamStateRs` and `FeedRs` in Rust.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::ast::PgAstHost;
use sift_agg_vexpr::stream::StreamDatumPlan;
use sift_agg_vexpr::stream::StreamKeyWidth;
use sift_agg_vexpr::stream::fill_stream_batch_sel;
use sift_agg_vexpr::stream::plan_stream_datum;
use sift_agg_vexpr::stream::stream_key_width;
use sift_host::SiftError;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::abi::pg_leaves::check_interrupts;
use crate::abi::vec::CSiftBatchSel;
use crate::guard::opt_slice;
use crate::host::sift_agg_input_bind;
use crate::host::sift_col_nan_numeric;
use crate::host::sift_rs_stream_build_spec;
use crate::pipe::stream_step::{
    CSiftStreamBatch, CSiftStreamExec, CSiftStreamGroup, sift_stream_free,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan::bridge_ast::PgAstBridge;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::shared::plan::node_stream::CStreamAggSpec;
use crate::shared::plan::node_stream::CStreamBinSpec;
use crate::shared::plan::node_stream::CStreamValSpec;
use crate::win::datebin::{CSiftNumAvg, sift_datebin_batch, sift_numavg_exact};
use crate::win::partsort::CSiftAggBatch;
use crate::win::tseries::CSiftDateBin;

use crate::abi::core_args::{SiftCoreBArgs, cb_sql_stream};
use crate::common::{pg_alloc_in, pg_run_void};
use crate::pg::externs::sift_host_pg_mcxt_delete;
use crate::pipe::stream_plan::StreamPlanCxRs;

pub const PRIV_INTS: usize = 0;
pub const PRIV_TLIST: usize = 1;
pub const PRIV_KEYS: usize = 2;
pub const PRIV_AGGS: usize = 3;
pub const PRIV_QUALS: usize = 5;

const VEC_ALIGN: usize = 64;
use crate::consts::VEC_PAD;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum StreamExecOp {
    ExecBeginStart = 59,
    ExecStepFifo = 60,
    ExecEndRescanExplain = 61,
    FeedNextFilter = 62,
    EmitAndDatum = 63,
}

/// C-ABI mirror of `SiftAggStreamSpec` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggStreamSpec {
    pub indexoid: u32,
    pub rti: u32,
    pub nkeys: c_int,
    pub key_slot: *mut c_int,
    pub key_typid: *mut u32,
    pub nbins: c_int,
    pub bin: *mut CStreamBinSpec,
    pub nfilters: c_int,
    pub filter: *mut *const c_void,
    pub nvals: c_int,
    pub val: *mut CStreamValSpec,
    pub naggs: c_int,
    pub agg: *mut CStreamAggSpec,
}

/// C-ABI mirror of `SiftAggFifo` (`src/agg/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFifo {
    pub row_cx: *mut sift_abi::HostMemCtx,
    pub store: *mut c_void,
}

#[repr(C)]
struct FeedRs {
    src: *mut c_void,
    spec: *const CSiftAggStreamSpec,
    filters: *mut c_void,
    vctx: *mut c_void,
    b: CSiftAggBatch,
    bs: CSiftBatchSel,
    bin: *mut CSiftDateBin,
    binvec: *mut CSiftVec,
    binout: *mut *mut i64,
    keyvec: *mut *const CSiftVec,
    fbits: *mut [u64; VEC_WORDS],
    valvec: *mut *const CSiftVec,
    valfilter: *mut *const u64,
}

#[repr(C)]
struct StreamRunRs {
    fd: *mut FeedRs,
    se: CSiftStreamExec,
}

/// Rust-managed state stored in `StreamState.rs` (allocated in PG `es_query_cxt`, POD).
#[repr(C)]
struct StreamStateRs {
    node: *mut c_void,
    priv_list: *mut c_void,
    spec: CSiftAggStreamSpec,
    cx: *mut c_void,
    src: *mut c_void,
    run: *mut StreamRunRs,
    fifo: CSiftAggFifo,
    entry: *mut c_int,
    vals: *mut u64,
    nulls: *mut bool,
    n_tlist: c_int,
    groups: u64,
    started: bool,
    done: bool,
}

fn get_stream_rs(node: *mut c_void) -> Result<*mut StreamStateRs, SiftError> {
    let mut a = SiftCoreBArgs {
        p0: node,
        u0: 0,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamExecOp::ExecBeginStart as u32, &mut a)?;
    Ok(a.p1.cast::<StreamStateRs>())
}

pub unsafe extern "C" fn sift_stream_feed_next_rs(
    p: *mut c_void,
    out: *mut CSiftStreamBatch,
) -> bool {
    let mut got = false;
    pg_run_void(|| unsafe {
        let fd = &mut *p.cast::<FeedRs>();
        let mut na = SiftCoreBArgs {
            p0: fd.src,
            p1: (&raw mut fd.b).cast::<c_void>(),
            u0: 1,
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(StreamExecOp::FeedNextFilter as u32, &mut na)?;
        if !na.b0 {
            return Ok(());
        }
        check_interrupts()?;
        let sp = &*fd.spec;
        let nkeys = sp.nkeys.max(0) as usize;
        for i in 0..nkeys {
            *fd.keyvec.add(i) = fd.b.col.add(*sp.key_slot.add(i) as usize);
        }
        fd.bs.n_raw = fd.b.n;
        let src_mask = if fd.b.mask.is_null() {
            None
        } else {
            Some(opt_slice(fd.b.mask, VEC_WORDS))
        };
        let (active, all) = fill_stream_batch_sel(&mut fd.bs.mask, src_mask, fd.b.n);
        fd.bs.n_active = active;
        fd.bs.all_active = all;
        fd.bs.has_sel = false;

        let nbins = sp.nbins.max(0) as usize;
        for k in 0..nbins {
            let key_i = (*sp.bin.add(k)).key as usize;
            let src_v = fd.b.col.add(*sp.key_slot.add(key_i) as usize);
            let mut err_row = 0u32;
            let st = sift_datebin_batch(
                fd.bin.add(k),
                &fd.bs,
                src_v,
                *fd.binout.add(k),
                &mut err_row,
            );
            if st != 0 {
                let mut ra = SiftCoreBArgs {
                    u0: 2,
                    u1: u64::from(st),
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(StreamExecOp::FeedNextFilter as u32, &mut ra)?;
            }
            *fd.binvec.add(k) = *src_v;
            (*fd.binvec.add(k)).data = (*fd.binout.add(k)).cast::<c_void>();
            *fd.keyvec.add(key_i) = fd.binvec.add(k);
        }
        let nfilters = sp.nfilters.max(0) as usize;
        for f in 0..nfilters {
            let mut fa = SiftCoreBArgs {
                p0: fd.vctx,
                p1: fd.filters,
                p2: (&raw const fd.b).cast_mut().cast::<c_void>(),
                p3: fd.fbits.add(f).cast::<c_void>(),
                i0: f as i64,
                u0: 3,
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(StreamExecOp::FeedNextFilter as u32, &mut fa)?;
        }
        *out = CSiftStreamBatch {
            n: fd.b.n,
            keys: fd.keyvec.cast_const(),
            nvals: sp.nvals,
            val: fd.valvec.cast_const(),
            filter: fd.valfilter.cast_const(),
            mask: fd.b.mask,
        };
        let nvals = sp.nvals.max(0) as usize;
        for (j, sv) in sift_pg_base::guard::opt_slice(sp.val, nvals)
            .iter()
            .enumerate()
        {
            *fd.valvec.add(j) = if sv.slot >= 0 {
                fd.b.col.add(sv.slot as usize)
            } else {
                ptr::null()
            };
            *fd.valfilter.add(j) = if sv.filter >= 0 {
                fd.fbits.add(sv.filter as usize).cast::<u64>().cast_const()
            } else {
                ptr::null()
            };
        }
        got = true;
        Ok(())
    });
    got
}

fn stream_agg_datum_rs(
    sp: &CSiftAggStreamSpec,
    j: usize,
    g: &CSiftStreamGroup,
) -> Result<Option<u64>, SiftError> {
    unsafe {
        let a = &*sp.agg.add(j);
        let c = (a.val >= 0).then(|| &*sp.val.add(a.val as usize));
        let v = c.map(|_| &*g.v.add(a.val as usize));
        let plan = plan_stream_datum(
            a.kind,
            a.restype,
            c.is_some_and(|cv| cv.is_f64),
            v.is_some(),
            g.rows,
            v.map_or(0, |vv| vv.n),
            v.map_or(0, |vv| vv.n_nan),
            v.map_or(0, |vv| vv.sum.lo),
            v.map_or(0, |vv| vv.sum.hi),
            v.map_or(0, |vv| vv.min),
            v.map_or(0, |vv| vv.max),
            v.map_or(0.0, |vv| vv.fsum),
            v.is_some_and(|vv| vv.fsum_overflow),
            v.map_or(0.0, |vv| vv.fmin),
            v.map_or(0.0, |vv| vv.fmax),
        );
        match plan {
            StreamDatumPlan::Null => Ok(None),
            StreamDatumPlan::Count(iv) | StreamDatumPlan::Int64(iv) => Ok(Some(iv as u64)),
            StreamDatumPlan::Float8(fv) => Ok(Some(fv.to_bits())),
            StreamDatumPlan::NanNumeric => Ok(Some(sift_col_nan_numeric() as u64)),
            StreamDatumPlan::OverflowFloat8 => Err(SiftError::Range {
                msg: "value out of range: overflow".into(),
            }),
            StreamDatumPlan::OverflowBigint => Err(SiftError::Range {
                msg: "bigint out of range".into(),
            }),
            StreamDatumPlan::NumericSum => {
                let (Some(cv), Some(vv)) = (c, v) else {
                    return Ok(None);
                };
                let mut ca = SiftCoreBArgs {
                    u0: 3,
                    u1: vv.sum.lo,
                    i0: vv.sum.hi,
                    i1: i64::from(cv.scale),
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(StreamExecOp::EmitAndDatum as u32, &mut ca)?;
                Ok(Some(ca.u0))
            }
            StreamDatumPlan::NumericAvg => {
                let (Some(cv), Some(vv)) = (c, v) else {
                    return Ok(None);
                };
                let mut avg = CSiftNumAvg {
                    ok: false,
                    neg: false,
                    _pad0: [0; 6],
                    mag: [0; 2],
                    scale: 0,
                    _pad1: 0,
                };
                if sift_numavg_exact(vv.sum, vv.n, cv.scale, &mut avg) && avg.ok {
                    let mut ca = SiftCoreBArgs {
                        p0: (&raw const avg).cast_mut().cast::<c_void>(),
                        u0: 4,
                        ..SiftCoreBArgs::default()
                    };
                    cb_sql_stream(StreamExecOp::EmitAndDatum as u32, &mut ca)?;
                    Ok(Some(ca.u0))
                } else {
                    let mut ca = SiftCoreBArgs {
                        u0: 5,
                        u1: vv.sum.lo,
                        u2: vv.n,
                        i0: vv.sum.hi,
                        i1: i64::from(cv.scale),
                        ..SiftCoreBArgs::default()
                    };
                    cb_sql_stream(StreamExecOp::EmitAndDatum as u32, &mut ca)?;
                    Ok(Some(ca.u0))
                }
            }
            StreamDatumPlan::NumericMinMax(iv) => {
                let Some(cv) = c else {
                    return Ok(None);
                };
                let mut ca = SiftCoreBArgs {
                    u0: 6,
                    i0: iv,
                    i1: i64::from(cv.scale),
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(StreamExecOp::EmitAndDatum as u32, &mut ca)?;
                Ok(Some(ca.u0))
            }
            StreamDatumPlan::IntKeyMinMax(iv) => {
                let Some(cv) = c else {
                    return Ok(None);
                };
                let mut ca = SiftCoreBArgs {
                    u0: 7,
                    u1: u64::from(cv.typid),
                    i0: iv,
                    ..SiftCoreBArgs::default()
                };
                cb_sql_stream(StreamExecOp::EmitAndDatum as u32, &mut ca)?;
                Ok(Some(ca.u0))
            }
        }
    }
}

pub unsafe extern "C" fn sift_stream_emit_rs(arg: *mut c_void, g: *const CSiftStreamGroup) {
    pg_run_void(|| unsafe {
        let st = &mut *arg.cast::<StreamStateRs>();
        let mut sw = SiftCoreBArgs {
            p0: st.fifo.row_cx.cast(),
            u0: 1,
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(StreamExecOp::EmitAndDatum as u32, &mut sw)?;
        let old_mcxt = sw.p0;
        let gr = &*g;
        let n = st.n_tlist.max(0) as usize;
        let build_res: Result<(), SiftError> = (|| {
            for (i, &e) in sift_pg_base::guard::opt_slice(st.entry, n)
                .iter()
                .enumerate()
            {
                if e >= 0 {
                    let ei = e as usize;
                    let is_null = *gr.key_nulls.add(ei);
                    *st.nulls.add(i) = is_null;
                    *st.vals.add(i) = if is_null {
                        0
                    } else {
                        let kv = *gr.key.add(ei);
                        match stream_key_width(*st.spec.key_typid.add(ei)) {
                            StreamKeyWidth::I16 => u64::from(kv as i16 as u16),
                            StreamKeyWidth::I32 => u64::from(kv as i32 as u32),
                            StreamKeyWidth::I64 => kv as u64,
                        }
                    };
                } else {
                    match stream_agg_datum_rs(&st.spec, (-1 - e) as usize, gr)? {
                        Some(d) => {
                            *st.nulls.add(i) = false;
                            *st.vals.add(i) = d;
                        }
                        None => *st.nulls.add(i) = true,
                    }
                }
            }
            Ok(())
        })();
        let mut put = SiftCoreBArgs {
            p0: st.node,
            p1: old_mcxt,
            p2: (&raw mut st.fifo).cast::<c_void>(),
            p3: st.vals.cast::<c_void>(),
            p4: st.nulls.cast::<c_void>(),
            u0: 2,
            b0: build_res.is_ok(),
            ..SiftCoreBArgs::default()
        };
        let put_res = cb_sql_stream(StreamExecOp::EmitAndDatum as u32, &mut put);
        build_res?;
        put_res?;
        st.groups += 1;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_begin_rs(
    node: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    _eflags: c_int,
) {
    pg_run_void(|| unsafe {
        let mut info = SiftCoreBArgs {
            p0: node,
            p1: estate.cast(),
            u0: 1,
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(StreamExecOp::ExecBeginStart as u32, &mut info)?;
        // p0 = query_cxt, p1 = custom_private
        let qcx = info.p0;
        let priv_list = info.p1;
        let st = pg_alloc_in::<StreamStateRs>(qcx, 1, 0, true)?;
        let sr = &mut *st;
        sr.node = node;
        sr.priv_list = priv_list;
        let mut ast = PgAstBridge;
        let priv_u = priv_list as usize as u64;
        let tlist = ast.list_nth(priv_u, PRIV_TLIST)?;
        let keys = ast.list_nth(priv_u, PRIV_KEYS)?;
        let aggs = ast.list_nth(priv_u, PRIV_AGGS)?;
        let nt = ast.list_len(tlist)?;
        sr.n_tlist = nt as c_int;
        sr.entry = pg_alloc_in::<c_int>(ptr::null_mut(), nt, 0, true)?;
        sr.vals = pg_alloc_in::<u64>(ptr::null_mut(), nt, 0, false)?;
        sr.nulls = pg_alloc_in::<bool>(ptr::null_mut(), nt, 0, false)?;
        let mut set = SiftCoreBArgs {
            p0: node,
            p1: st.cast::<c_void>(),
            p2: (&raw mut sr.fifo).cast::<c_void>(),
            p3: qcx,
            u0: 2,
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(StreamExecOp::ExecBeginStart as u32, &mut set)?;

        let nkeys = ast.list_len(keys)?;
        let naggs = ast.list_len(aggs)?;
        for i in 0..nt {
            let te = ast.list_nth(tlist, i)?;
            let mut te_a = SiftCoreBArgs {
                p0: te as usize as *mut c_void,
                u0: 5,
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(StreamExecOp::ExecBeginStart as u32, &mut te_a)?;
            let expr = te_a.p0 as usize as u64;
            let is_agg = te_a.b0;
            let (list, len) = if is_agg { (aggs, naggs) } else { (keys, nkeys) };
            for j in 0..len {
                let item = ast.list_nth(list, j)?;
                if ast.equal_nodes(item, expr)? {
                    *sr.entry.add(i) = if is_agg {
                        -1 - (j as c_int)
                    } else {
                        j as c_int
                    };
                    break;
                }
            }
        }
        Ok(())
    });
}

fn stream_start_rs(st: &mut StreamStateRs) -> Result<(), SiftError> {
    let mut ast = PgAstBridge;
    let priv_u = st.priv_list as usize as u64;
    let ints = ast.list_nth(priv_u, PRIV_INTS)?;
    let oid = ast.list_nth_int(ints, 0)? as u32;
    let is_tbl = ast.list_nth_int(ints, 2)? != 0;
    let where_list = ast.list_nth(priv_u, PRIV_QUALS)? as usize as *mut c_void;

    let mut in_data: CSiftAggInput = unsafe { core::mem::zeroed() };
    let mut op_a = SiftCoreBArgs {
        p0: st.node,
        p1: (&raw mut in_data).cast::<c_void>(),
        u0: 3,
        u1: u64::from(oid),
        b0: is_tbl,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamExecOp::ExecBeginStart as u32, &mut op_a)?;
    // p0 = cx, p1 = estate, p2 = old_mcxt (switched to cx)
    st.cx = op_a.p0;
    let estate = op_a.p1;
    let old_mcxt = op_a.p2;
    unsafe { sift_agg_input_bind(&mut in_data, estate.cast()) };
    let mut spec_cx = StreamPlanCxRs {
        root: ptr::null_mut(),
        stage: 0,
        rel: ptr::null_mut(),
        out: ptr::null_mut(),
        extra: ptr::null_mut(),
        srcs: ptr::null_mut(),
        nsrc: 0,
        priv_list: st.priv_list,
        in_data: &raw mut in_data,
        spec: &raw mut st.spec,
    };
    let mut built = false;
    unsafe { sift_rs_stream_build_spec((&raw mut spec_cx).cast::<c_void>(), &mut built) }?;
    if !built {
        return Err(SiftError::Invariant {
            msg: format!(
                "the stream spec of relation {} is invalid",
                st.spec.indexoid
            ),
        });
    }
    let mut fin = SiftCoreBArgs {
        p0: st.cx,
        p1: estate,
        p2: (&raw mut st.spec).cast::<c_void>(),
        p3: (&raw mut in_data).cast::<c_void>(),
        p4: where_list,
        u0: 4,
        u1: old_mcxt as usize as u64,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamExecOp::ExecBeginStart as u32, &mut fin)?;
    // p0 = src, p1 = filters (CurrentMemoryContext is now st.cx)
    st.src = fin.p0;
    let filters = fin.p1;

    unsafe {
        let r = pg_alloc_in::<StreamRunRs>(st.cx, 1, core::mem::align_of::<StreamRunRs>(), true)?;
        let fd = pg_alloc_in::<FeedRs>(st.cx, 1, core::mem::align_of::<FeedRs>(), true)?;
        let f = &mut *fd;
        f.src = st.src;
        f.spec = &raw const st.spec;
        f.filters = filters;
        f.vctx = crate::vexpr::eval::new_context(st.cx.cast())?.cast();
        let nb = st.spec.nbins.max(0) as usize;
        let nk = st.spec.nkeys.max(0) as usize;
        let nf = st.spec.nfilters.max(0) as usize;
        let nv = st.spec.nvals.max(0) as usize;
        f.bin = pg_alloc_in::<CSiftDateBin>(st.cx, nb, 0, false)?;
        f.binvec = pg_alloc_in::<CSiftVec>(st.cx, nb, 0, false)?;
        f.binout = pg_alloc_in::<*mut i64>(st.cx, nb, 0, false)?;
        f.keyvec = pg_alloc_in::<*const CSiftVec>(st.cx, nk, 0, false)?;
        f.fbits = pg_alloc_in::<[u64; VEC_WORDS]>(st.cx, nf, 0, false)?;
        f.valvec = pg_alloc_in::<*const CSiftVec>(st.cx, nv, 0, false)?;
        f.valfilter = pg_alloc_in::<*const u64>(st.cx, nv, 0, false)?;
        for (k, b) in sift_pg_base::guard::opt_slice(st.spec.bin, nb)
            .iter()
            .enumerate()
        {
            *f.bin.add(k) = CSiftDateBin {
                stride_us: b.stride_us,
                origin: b.origin,
                date_source: false,
                out_date: false,
                stride_status: 0,
            };
            *f.binout.add(k) = pg_alloc_in::<i64>(st.cx, VEC_LEN + VEC_PAD / 8, VEC_ALIGN, false)?;
        }
        (*r).fd = fd;
        let mut init_se = SiftCoreBArgs {
            p0: (&raw mut (*r).se).cast::<c_void>(),
            p1: sift_stream_emit_rs as *const () as *mut c_void,
            p2: sift_stream_feed_next_rs as *const () as *mut c_void,
            p3: core::ptr::from_mut(st).cast::<c_void>(),
            p4: fd.cast::<c_void>(),
            i0: i64::from(st.spec.nkeys),
            i1: i64::from(st.spec.nvals),
            u0: 6,
            u1: old_mcxt as usize as u64,
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(StreamExecOp::ExecBeginStart as u32, &mut init_se)?;
        st.run = r;
        st.groups = 0;
        st.started = true;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_next_rs(ss: *mut c_void) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let st = &mut *get_stream_rs(ss)?;
        if !st.started {
            stream_start_rs(st)?;
        }
        loop {
            let mut ga = SiftCoreBArgs {
                p0: ss,
                p1: (&raw mut st.fifo).cast::<c_void>(),
                b0: false,
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(StreamExecOp::ExecStepFifo as u32, &mut ga)?;
            if !ga.p0.is_null() || st.done {
                out = ga.p0;
                return Ok(());
            }
            check_interrupts()?;
            let mut sa = SiftCoreBArgs {
                p0: (&raw mut (*st.run).se).cast::<c_void>(),
                b0: true,
                ..SiftCoreBArgs::default()
            };
            cb_sql_stream(StreamExecOp::ExecStepFifo as u32, &mut sa)?;
            st.done = !sa.b0;
        }
    });
    out
}

unsafe fn stream_release_rs(node: *mut c_void, kind: u64) -> Result<(), SiftError> {
    let st_ptr = get_stream_rs(node)?;
    if st_ptr.is_null() {
        return Ok(());
    }
    let st = unsafe { &mut *st_ptr };
    if !st.run.is_null() {
        unsafe {
            sift_stream_free(&raw mut (*st.run).se);
            crate::c::sift_host_free(st.run);
        }
    }
    if !st.src.is_null() {
        let mut ca = SiftCoreBArgs {
            p0: st.src,
            u0: 1,
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(StreamExecOp::ExecEndRescanExplain as u32, &mut ca)?;
    }
    if !st.cx.is_null() {
        unsafe { sift_pg_base::host_result!(sift_host_pg_mcxt_delete(st.cx.cast())) }?;
    }
    st.run = ptr::null_mut();
    st.src = ptr::null_mut();
    st.cx = ptr::null_mut();
    st.started = false;
    st.done = false;
    let mut a2 = SiftCoreBArgs {
        p0: node,
        p1: (&raw mut st.fifo).cast::<c_void>(),
        u0: kind,
        ..SiftCoreBArgs::default()
    };
    cb_sql_stream(StreamExecOp::ExecEndRescanExplain as u32, &mut a2)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_end_rs(node: *mut c_void) {
    pg_run_void(|| unsafe { stream_release_rs(node, 2) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_rescan_rs(node: *mut c_void) {
    pg_run_void(|| unsafe { stream_release_rs(node, 3) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_explain_rs(
    node: *mut c_void,
    _ancestors: *mut c_void,
    es: *mut sift_abi::PgExplainState,
) {
    pg_run_void(|| unsafe {
        let st = &*get_stream_rs(node)?;
        let mut a = SiftCoreBArgs {
            p0: st.priv_list,
            p1: es.cast(),
            u0: 4,
            u1: st.groups,
            b0: st.started,
            ..SiftCoreBArgs::default()
        };
        cb_sql_stream(StreamExecOp::ExecEndRescanExplain as u32, &mut a)
    });
}
