use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::pg_leaves::check_interrupts;
use crate::abi::vec::{CSiftBatchSel, SVEC_I64};
use crate::common::{pg_alloc_in, pg_run_void};
use crate::guard::opt_slice;
use crate::host::{sift_agg_input_bind, sift_col_nan_numeric, sift_rs_stream_build_spec};
use crate::pg::externs::sift_host_pg_mcxt_delete;
use crate::pipe::sql_host::{
    stream_advance, stream_average_datum, stream_begin_fifo, stream_begin_run, stream_close_source,
    stream_end_fifo, stream_explain, stream_fifo_next, stream_filter_batch, stream_key_datum,
    stream_next_batch, stream_numeric_average_datum, stream_open_context, stream_open_source,
    stream_private_list, stream_put_row, stream_raise_date_bin, stream_rescan_fifo,
    stream_scaled_sum_datum, stream_state, stream_target_entry, stream_wide_sum_datum,
};
use crate::pipe::stream_plan::StreamPlanCxRs;
use crate::pipe::stream_step::{
    CSiftStreamBatch, CSiftStreamExec, CSiftStreamGroup, sift_stream_free,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan::bridge_ast::PgAstBridge;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::shared::plan::node_stream::{CStreamAggSpec, CStreamBinSpec, CStreamValSpec};
use crate::win::datebin::{CSiftNumAvg, sift_datebin_batch, sift_numavg_exact};
use crate::win::partsort::CSiftAggBatch;
use crate::win::tseries::CSiftDateBin;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_vexpr::ast::PgAstHost;
use sift_agg_vexpr::stream::{
    StreamDatumPlan, StreamKeyWidth, fill_stream_batch_sel, plan_stream_datum, stream_key_width,
};
use sift_host::SiftError;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub const PRIV_INTS: usize = 0;
pub const PRIV_TLIST: usize = 1;
pub const PRIV_KEYS: usize = 2;
pub const PRIV_AGGS: usize = 3;
pub const PRIV_QUALS: usize = 5;
const VEC_ALIGN: usize = 64;
use crate::consts::VEC_PAD;
/// C-ABI mirror of `SiftAggStreamSpec` (`src/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
fn get_stream_rs(node: *mut u8) -> Result<*mut StreamStateRs, SiftError> {
    let mut a = SiftCoreBArgs {
        p0: node.cast(),
        u0: 0,
        ..SiftCoreBArgs::default()
    };
    stream_state(&mut a)?;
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
        stream_next_batch(&mut na)?;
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
                stream_raise_date_bin(&mut ra)?;
            }
            *fd.binvec.add(k) = *src_v;
            (*fd.binvec.add(k)).data = (*fd.binout.add(k)).cast();
            (*fd.binvec.add(k)).r#type = SVEC_I64;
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
            stream_filter_batch(&mut fa)?;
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
            StreamDatumPlan::OverflowFloat8 => {
                Err(SiftError::range("value out of range: overflow"))
            }
            StreamDatumPlan::OverflowBigint => Err(SiftError::range("bigint out of range")),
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
                stream_wide_sum_datum(&mut ca)?;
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
                    stream_numeric_average_datum(&mut ca)?;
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
                    stream_average_datum(&mut ca)?;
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
                stream_scaled_sum_datum(&mut ca)?;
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
                stream_key_datum(&mut ca)?;
                Ok(Some(ca.u0))
            }
        }
    }
}
pub unsafe extern "C" fn sift_stream_emit_rs(arg: *mut c_void, g: *const CSiftStreamGroup) {
    pg_run_void(|| unsafe {
        let st = &mut *arg.cast::<StreamStateRs>();
        let old_mcxt = sift_pg_base::pg::mcxt_current().cast();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.fifo.row_cx.cast());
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
        let put_res = stream_put_row(&mut put);
        build_res?;
        put_res?;
        st.groups += 1;
        Ok(())
    });
}
pub unsafe extern "C" fn sift_stream_begin_rs(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    _eflags: c_int,
) {
    let node = node.cast::<c_void>();
    pg_run_void(|| unsafe {
        let mut info = SiftCoreBArgs {
            p0: node,
            p1: estate.cast(),
            u0: 1,
            ..SiftCoreBArgs::default()
        };
        stream_private_list(&mut info)?;
        let qcx = info.p0;
        let priv_list = info.p1;
        let st = pg_alloc_in::<StreamStateRs>(qcx.cast(), 1, 0, true)?;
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
        stream_begin_fifo(&mut set)?;
        for (i, te) in
            crate::abi::pg_leaves::list_iter_ptr::<u8>(crate::abi::pg_leaves::u64_p(tlist))
                .take(nt)
                .enumerate()
        {
            let mut te_a = SiftCoreBArgs {
                p0: te.cast(),
                u0: 5,
                ..SiftCoreBArgs::default()
            };
            stream_target_entry(&mut te_a)?;
            let expr = te_a.p0 as usize as u64;
            let is_agg = te_a.b0;
            let list = if is_agg { aggs } else { keys };
            for (j, item) in
                crate::abi::pg_leaves::list_iter_ptr::<u8>(crate::abi::pg_leaves::u64_p(list))
                    .enumerate()
            {
                if ast.equal_nodes(crate::abi::pg_leaves::p_u64(item), expr)? {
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
unsafe fn stream_start_rs(st_ptr: *mut StreamStateRs) -> Result<(), SiftError> {
    unsafe {
        let mut ast = PgAstBridge;
        let priv_u = (*st_ptr).priv_list as usize as u64;
        let ints = ast.list_nth(priv_u, PRIV_INTS)?;
        let oid = ast.list_nth_int(ints, 0)? as u32;
        let is_tbl = ast.list_nth_int(ints, 2)? != 0;
        let where_list = crate::abi::pg_leaves::u64_p::<u8>(ast.list_nth(priv_u, PRIV_QUALS)?);
        let mut in_data: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut op_a = SiftCoreBArgs {
            p0: (*st_ptr).node,
            p1: (&raw mut in_data).cast::<c_void>(),
            u0: 3,
            u1: u64::from(oid),
            b0: is_tbl,
            ..SiftCoreBArgs::default()
        };
        stream_open_context(&mut op_a)?;
        (*st_ptr).cx = op_a.p0;
        let estate = op_a.p1;
        let old_mcxt = sift_pg_base::pg::mcxt_current();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*st_ptr).cx.cast());
        sift_agg_input_bind(&mut in_data, estate.cast());
        let mut spec_cx = StreamPlanCxRs {
            root: ptr::null_mut(),
            stage: 0,
            rel: ptr::null_mut(),
            out: ptr::null_mut(),
            extra: ptr::null_mut(),
            srcs: ptr::null_mut(),
            nsrc: 0,
            priv_list: (*st_ptr).priv_list,
            in_data: &raw mut in_data,
            spec: &raw mut (*st_ptr).spec,
        };
        let mut built = false;
        sift_rs_stream_build_spec((&raw mut spec_cx).cast::<c_void>(), &mut built)?;
        if !built {
            return Err(SiftError::invariant(format!(
                "the stream spec of relation {} is invalid",
                (*st_ptr).spec.indexoid
            )));
        }
        let mut fin = SiftCoreBArgs {
            p0: (*st_ptr).cx,
            p1: estate,
            p2: (&raw mut (*st_ptr).spec).cast::<c_void>(),
            p3: (&raw mut in_data).cast::<c_void>(),
            p4: where_list.cast(),
            u0: 4,
            u1: old_mcxt as usize as u64,
            ..SiftCoreBArgs::default()
        };
        stream_open_source(&mut fin)?;
        drop(_mcxt);
        (*st_ptr).src = fin.p0;
        let filters = fin.p1;
        let r = pg_alloc_in::<StreamRunRs>(
            (*st_ptr).cx.cast(),
            1,
            core::mem::align_of::<StreamRunRs>(),
            true,
        )?;
        let fd = pg_alloc_in::<FeedRs>(
            (*st_ptr).cx.cast(),
            1,
            core::mem::align_of::<FeedRs>(),
            true,
        )?;
        let f = &mut *fd;
        f.src = (*st_ptr).src;
        f.spec = &raw const (*st_ptr).spec;
        f.filters = filters;
        f.vctx = crate::vexpr::eval::new_context((*st_ptr).cx.cast())?.cast();
        let nb = (*st_ptr).spec.nbins.max(0) as usize;
        let nk = (*st_ptr).spec.nkeys.max(0) as usize;
        let nf = (*st_ptr).spec.nfilters.max(0) as usize;
        let nv = (*st_ptr).spec.nvals.max(0) as usize;
        f.bin = pg_alloc_in::<CSiftDateBin>((*st_ptr).cx.cast(), nb, 0, false)?;
        f.binvec = pg_alloc_in::<CSiftVec>((*st_ptr).cx.cast(), nb, 0, false)?;
        f.binout = pg_alloc_in::<*mut i64>((*st_ptr).cx.cast(), nb, 0, false)?;
        f.keyvec = pg_alloc_in::<*const CSiftVec>((*st_ptr).cx.cast(), nk, 0, false)?;
        f.fbits = pg_alloc_in::<[u64; VEC_WORDS]>((*st_ptr).cx.cast(), nf, 0, false)?;
        f.valvec = pg_alloc_in::<*const CSiftVec>((*st_ptr).cx.cast(), nv, 0, false)?;
        f.valfilter = pg_alloc_in::<*const u64>((*st_ptr).cx.cast(), nv, 0, false)?;
        for (k, b) in sift_pg_base::guard::opt_slice((*st_ptr).spec.bin, nb)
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
            *f.binout.add(k) =
                pg_alloc_in::<i64>((*st_ptr).cx.cast(), VEC_LEN + VEC_PAD / 8, VEC_ALIGN, false)?;
        }
        (*r).fd = fd;
        let mut init_se = SiftCoreBArgs {
            p0: (&raw mut (*r).se).cast::<c_void>(),
            p1: (sift_stream_emit_rs as *const () as *mut u8).cast(),
            p2: (sift_stream_feed_next_rs as *const () as *mut u8).cast(),
            p3: st_ptr.cast::<c_void>(),
            p4: fd.cast::<c_void>(),
            i0: i64::from((*st_ptr).spec.nkeys),
            i1: i64::from((*st_ptr).spec.nvals),
            u0: 6,
            u1: old_mcxt as usize as u64,
            ..SiftCoreBArgs::default()
        };
        stream_begin_run(&mut init_se)?;
        (*st_ptr).run = r;
        (*st_ptr).groups = 0;
        (*st_ptr).started = true;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_stream_next_rs(
    ss: *mut sift_abi::handles::ScanState,
) -> *mut sift_abi::HostSlot {
    let ss = ss.cast::<c_void>();
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let st = get_stream_rs(ss.cast())?;
        if !(*st).started {
            stream_start_rs(st)?;
        }
        loop {
            let mut ga = SiftCoreBArgs {
                p0: ss,
                p1: (&raw mut (*st).fifo).cast::<c_void>(),
                b0: false,
                ..SiftCoreBArgs::default()
            };
            stream_fifo_next(&mut ga)?;
            if !ga.p0.is_null() || (*st).done {
                out = ga.p0;
                return Ok(());
            }
            check_interrupts()?;
            let mut sa = SiftCoreBArgs {
                p0: (&raw mut (*(*st).run).se).cast::<c_void>(),
                b0: true,
                ..SiftCoreBArgs::default()
            };
            stream_advance(&mut sa)?;
            (*st).done = !sa.b0;
        }
    });
    out.cast()
}
unsafe fn stream_release_rs(
    node: *mut u8,
    finish: fn(&mut SiftCoreBArgs) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    unsafe {
        let st_ptr = get_stream_rs(node)?;
        if st_ptr.is_null() {
            return Ok(());
        }
        let st = &mut *st_ptr;
        st.started = false;
        st.done = false;
        if !st.run.is_null() {
            let run = st.run;
            st.run = ptr::null_mut();
            sift_stream_free(&raw mut (*run).se);
            crate::c::sift_host_free(run);
        }
        if !st.src.is_null() {
            let src = st.src;
            st.src = ptr::null_mut();
            let mut ca = SiftCoreBArgs {
                p0: src,
                u0: 1,
                ..SiftCoreBArgs::default()
            };
            stream_close_source(&mut ca)?;
        }
        if !st.cx.is_null() {
            let cx = st.cx;
            st.cx = ptr::null_mut();
            sift_pg_base::host_result!(sift_host_pg_mcxt_delete(cx.cast()))?;
        }
        let mut a2 = SiftCoreBArgs {
            p0: node.cast(),
            p1: (&raw mut st.fifo).cast::<c_void>(),
            ..SiftCoreBArgs::default()
        };
        finish(&mut a2)
    }
}
pub unsafe extern "C" fn sift_stream_end_rs(node: *mut sift_abi::PgCustomScanState) {
    let node = node.cast::<c_void>();
    pg_run_void(|| unsafe { stream_release_rs(node.cast(), |a| stream_end_fifo(a)) });
}
pub unsafe extern "C" fn sift_stream_rescan_rs(node: *mut sift_abi::PgCustomScanState) {
    let node = node.cast::<c_void>();
    pg_run_void(|| unsafe { stream_release_rs(node.cast(), |a| stream_rescan_fifo(a)) });
}
pub unsafe extern "C" fn sift_stream_explain_rs(
    node: *mut sift_abi::PgCustomScanState,
    _ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    let node = node.cast::<c_void>();
    pg_run_void(|| unsafe {
        let st = &*get_stream_rs(node.cast())?;
        let mut a = SiftCoreBArgs {
            p0: st.priv_list,
            p1: es.cast(),
            u0: 4,
            u1: st.groups,
            b0: st.started,
            ..SiftCoreBArgs::default()
        };
        stream_explain(&mut a)
    });
}

sift_pg_base::from_zeros!(CSiftAggStreamSpec);
