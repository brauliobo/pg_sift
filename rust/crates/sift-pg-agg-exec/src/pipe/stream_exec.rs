use crate::abi::agg::CSiftAggVexpr;
use crate::abi::pg_leaves::{check_interrupts, p_u64, u64_p};
use crate::abi::vec::{CSiftBatchSel, SVEC_I64};
use crate::common::{pg_alloc_in, pg_run_void};
use crate::consts::VEC_PAD;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::{sift_agg_input_bind, sift_col_nan_numeric};
use crate::pipe::stream_host::{
    PgRawList, StreamNode, stream_advance, stream_average_datum, stream_begin_fifo, stream_begin_run,
    stream_close_source, stream_end_fifo, stream_explain, stream_fifo_next, stream_filter_batch, stream_key_datum,
    stream_next_batch, stream_numeric_average_datum, stream_open_context, stream_open_source, stream_private_list,
    stream_put_row, stream_raise_date_bin, stream_rescan_fifo, stream_scaled_sum_datum, stream_state,
    stream_target_entry, stream_wide_sum_datum,
};
use crate::pipe::stream_plan::build_stream_spec;
use crate::pipe::stream_step::{CSiftStreamBatch, CSiftStreamExec, CSiftStreamGroup, CSiftStreamVal, sift_stream_free};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use crate::shared::plan::bridge_ast::PgAstBridge;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::shared::plan::node_stream::{CStreamAggSpec, CStreamBinSpec, CStreamValSpec};
use crate::vexpr::eval::CSiftVexprCtx;
use crate::win::datebin::{CSiftNumAvg, sift_datebin_batch, sift_numavg_exact};
use crate::win::partsort::CSiftAggBatch;
use crate::win::tseries::CSiftDateBin;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_vexpr::ast::PgAstHost;
use sift_agg_vexpr::stream::{StreamDatumPlan, fill_stream_batch_sel, plan_stream_datum};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_vec::{VEC_LEN, VEC_WORDS};
pub const PRIV_INTS: usize = 0;
pub const PRIV_TLIST: usize = 1;
pub const PRIV_KEYS: usize = 2;
pub const PRIV_AGGS: usize = 3;
pub const PRIV_QUALS: usize = 5;
const VEC_ALIGN: usize = 64;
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
sift_pg_base::from_zeros!(CSiftAggStreamSpec);
/// C-ABI mirror of `SiftAggFifo` (`src/agg/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFifo {
    pub row_cx: *mut HostMemCtx,
    pub store: *mut c_void,
}
#[repr(C)]
pub(super) struct FeedRs {
    src: *mut c_void,
    spec: *const CSiftAggStreamSpec,
    filters: *mut CSiftAggVexpr,
    vctx: *mut CSiftVexprCtx,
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
pub(super) struct StreamStateRs {
    node: *mut sift_abi::PgCustomScanState,
    priv_list: *mut c_void,
    spec: CSiftAggStreamSpec,
    cx: *mut HostMemCtx,
    src: *mut c_void,
    run: *mut StreamRunRs,
    pub(super) fifo: CSiftAggFifo,
    entry: *mut c_int,
    vals: *mut u64,
    nulls: *mut bool,
    n_tlist: c_int,
    groups: u64,
    started: bool,
    done: bool,
}
pub unsafe extern "C" fn sift_stream_feed_next_rs(p: *mut c_void, out: *mut CSiftStreamBatch) -> bool {
    let mut got = false;
    pg_run_void(|| unsafe {
        let fd = &mut *p.cast::<FeedRs>();
        let Some(src_ref) = PgRef::from_raw(fd.src.cast()) else {
            return Ok(());
        };
        if !stream_next_batch(src_ref, &mut fd.b)? {
            return Ok(());
        }
        check_interrupts()?;
        let sp = &*fd.spec;
        let (nkeys, nbins, nfilters, nvals) =
            (sp.nkeys.max(0) as usize, sp.nbins.max(0) as usize, sp.nfilters.max(0) as usize, sp.nvals.max(0) as usize);
        let (key_slots, val_specs) = (opt_slice(sp.key_slot, nkeys), opt_slice(sp.val, nvals));
        let ncols = key_slots
            .iter()
            .copied()
            .chain(val_specs.iter().map(|v| v.slot))
            .max()
            .map_or(0, |m| (m + 1).max(0) as usize);
        let cols = opt_slice(fd.b.col, ncols);
        let keyvec = opt_slice_mut(fd.keyvec, nkeys);
        for (dst, &slot) in keyvec.iter_mut().zip(key_slots) {
            *dst = &raw const cols[slot as usize];
        }
        fd.bs.n_raw = fd.b.n;
        let src_mask = (!fd.b.mask.is_null()).then(|| opt_slice(fd.b.mask, VEC_WORDS));
        let (active, all) = fill_stream_batch_sel(&mut fd.bs.mask, src_mask, fd.b.n);
        fd.bs.n_active = active;
        fd.bs.all_active = all;
        fd.bs.has_sel = false;
        let bins = opt_slice_mut(fd.bin, nbins);
        let binouts = opt_slice(fd.binout, nbins);
        let binvecs = opt_slice_mut(fd.binvec, nbins);
        for (k, bspec) in opt_slice(sp.bin, nbins).iter().enumerate() {
            let key_i = bspec.key as usize;
            let src_v = &cols[key_slots[key_i] as usize];
            let mut err_row = 0u32;
            let st = sift_datebin_batch(&raw mut bins[k], &fd.bs, src_v, binouts[k], &mut err_row);
            if st != 0 {
                stream_raise_date_bin(st)?;
            }
            binvecs[k] =
                CSiftVec::from_parts(CSiftVecParts { data: binouts[k].cast(), r#type: SVEC_I64, ..src_v.parts() })?;
            keyvec[key_i] = &raw const binvecs[k];
        }
        let fbits = opt_slice_mut(fd.fbits, nfilters);
        if nfilters > 0 {
            let vctx = &mut *fd.vctx;
            let filters = opt_slice(fd.filters, nfilters);
            for (flt, out_bits) in filters.iter().zip(fbits.iter_mut()) {
                stream_filter_batch(vctx, flt, &fd.b, out_bits)?;
            }
        }
        *out = CSiftStreamBatch {
            n: fd.b.n,
            keys: fd.keyvec.cast_const(),
            nvals: sp.nvals,
            val: fd.valvec.cast_const(),
            filter: fd.valfilter.cast_const(),
            mask: fd.b.mask,
        };
        let (valvec, valfilter) = (opt_slice_mut(fd.valvec, nvals), opt_slice_mut(fd.valfilter, nvals));
        for (j, sv) in val_specs.iter().enumerate() {
            valvec[j] = if sv.slot >= 0 { &raw const cols[sv.slot as usize] } else { ptr::null() };
            valfilter[j] = if sv.filter >= 0 { fbits[sv.filter as usize].as_ptr() } else { ptr::null() };
        }
        got = true;
        Ok(())
    });
    got
}
fn stream_agg_datum_rs(
    a: &CStreamAggSpec,
    vals: &[CStreamValSpec],
    group_rows: u64,
    group_vals: &[CSiftStreamVal],
) -> Result<Option<u64>, SiftError> {
    let idx = (a.val >= 0).then_some(a.val as usize);
    let c = idx.map(|k| &vals[k]);
    let v = idx.map(|k| &group_vals[k]);
    let plan = plan_stream_datum(
        a.kind,
        a.restype,
        c.is_some_and(|cv| cv.is_f64),
        v.is_some(),
        group_rows,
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
        StreamDatumPlan::OverflowFloat8 => Err(SiftError::range("value out of range: overflow")),
        StreamDatumPlan::OverflowBigint => Err(SiftError::range("bigint out of range")),
        StreamDatumPlan::NumericSum => match (c, v) {
            (Some(cv), Some(vv)) => Ok(Some(stream_wide_sum_datum(vv.sum.lo, vv.sum.hi, i32::from(cv.scale))?)),
            _ => Ok(None),
        },
        StreamDatumPlan::NumericAvg => match (c, v) {
            (Some(cv), Some(vv)) => {
                let mut avg = CSiftNumAvg { ok: false, neg: false, _pad0: [0; 6], mag: [0; 2], scale: 0, _pad1: 0 };
                if sift_numavg_exact(vv.sum, vv.n, cv.scale, &mut avg) && avg.ok {
                    Ok(Some(stream_numeric_average_datum(&avg)?))
                } else {
                    Ok(Some(stream_average_datum(vv.sum.lo, vv.sum.hi, i32::from(cv.scale), vv.n)?))
                }
            }
            _ => Ok(None),
        },
        StreamDatumPlan::NumericMinMax(iv) => match c {
            Some(cv) => Ok(Some(stream_scaled_sum_datum(iv, i32::from(cv.scale))?)),
            None => Ok(None),
        },
        StreamDatumPlan::IntKeyMinMax(iv) => match c {
            Some(cv) => Ok(Some(stream_key_datum(cv.typid, iv)?)),
            None => Ok(None),
        },
    }
}
pub unsafe extern "C" fn sift_stream_emit_rs(arg: *mut c_void, g: *const CSiftStreamGroup) {
    pg_run_void(|| unsafe {
        let st = &mut *arg.cast::<StreamStateRs>();
        let old_mcxt = sift_pg_base::pg::mcxt_current();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.fifo.row_cx);
        let gr = &*g;
        let (n, nkeys, nvals, naggs) = (
            st.n_tlist.max(0) as usize,
            st.spec.nkeys.max(0) as usize,
            st.spec.nvals.max(0) as usize,
            st.spec.naggs.max(0) as usize,
        );
        let (entries, out_vals, out_nulls) =
            (opt_slice(st.entry, n), opt_slice_mut(st.vals, n), opt_slice_mut(st.nulls, n));
        let (gkeys, gnulls, ktypes) =
            (opt_slice(gr.key, nkeys), opt_slice(gr.key_nulls, nkeys), opt_slice(st.spec.key_typid, nkeys));
        let (aggs, vspecs, gvals) =
            (opt_slice(st.spec.agg, naggs), opt_slice(st.spec.val, nvals), opt_slice(gr.v, nvals));
        let build_res: Result<(), SiftError> = (|| {
            for (i, &e) in entries.iter().enumerate() {
                if e >= 0 {
                    let ei = e as usize;
                    out_nulls[i] = gnulls[ei];
                    out_vals[i] = if gnulls[ei] { 0 } else { sift_abi::datum::from_int(ktypes[ei], gkeys[ei]) as u64 };
                } else {
                    match stream_agg_datum_rs(&aggs[(-1 - e) as usize], vspecs, gr.rows, gvals)? {
                        Some(d) => {
                            out_nulls[i] = false;
                            out_vals[i] = d;
                        }
                        None => out_nulls[i] = true,
                    }
                }
            }
            Ok(())
        })();
        let node = PgRef::from_raw(st.node).ok_or_else(|| SiftError::invariant("missing stream node"))?;
        let put_res =
            stream_put_row(node, McxtRef::from_raw(old_mcxt), &mut st.fifo, out_vals, out_nulls, build_res.is_ok());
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
    pg_run_void(|| unsafe {
        let node_ref = PgRef::from_raw(node).ok_or_else(|| SiftError::invariant("missing stream node"))?;
        let estate_ref = PgRef::from_raw(estate).ok_or_else(|| SiftError::invariant("missing executor state"))?;
        let (qcx, priv_list) = stream_private_list(node_ref, estate_ref)?;
        let st = pg_alloc_in::<StreamStateRs>(qcx.as_ptr(), 1, 0, true)?;
        let sr = &mut *st;
        sr.node = node;
        sr.priv_list = priv_list.as_ptr().cast();
        let mut ast = PgAstBridge;
        let priv_u = priv_list.as_ptr() as usize as u64;
        let (tlist, keys, aggs) =
            (ast.list_nth(priv_u, PRIV_TLIST)?, ast.list_nth(priv_u, PRIV_KEYS)?, ast.list_nth(priv_u, PRIV_AGGS)?);
        let nt = ast.list_len(tlist)?;
        sr.n_tlist = nt as c_int;
        sr.entry = pg_alloc_in::<c_int>(ptr::null_mut(), nt, 0, true)?;
        sr.vals = pg_alloc_in::<u64>(ptr::null_mut(), nt, 0, false)?;
        sr.nulls = pg_alloc_in::<bool>(ptr::null_mut(), nt, 0, false)?;
        stream_begin_fifo(node_ref, sr, qcx)?;
        let entries = opt_slice_mut(sr.entry, nt);
        let tlist_ref: PgRawList<'_> = PgListRef::from_raw(u64_p(tlist));
        let keys_ref: PgRawList<'_> = PgListRef::from_raw(u64_p(keys));
        let aggs_ref: PgRawList<'_> = PgListRef::from_raw(u64_p(aggs));
        for (i, te) in tlist_ref.iter().take(nt).enumerate() {
            let Some(te) = te else { continue };
            let (expr, is_agg) = stream_target_entry(te);
            let expr_u = expr.map_or(0, |e| p_u64(e.as_ptr()));
            let list = if is_agg { aggs_ref } else { keys_ref };
            for (j, item) in list.iter().enumerate() {
                let Some(item) = item else { continue };
                if ast.equal_nodes(p_u64(item.as_ptr()), expr_u)? {
                    entries[i] = if is_agg { -1 - (j as c_int) } else { j as c_int };
                    break;
                }
            }
        }
        Ok(())
    });
}
fn stream_start_rs(st: &mut StreamStateRs) -> Result<(), SiftError> {
    unsafe {
        let mut ast = PgAstBridge;
        let priv_u = st.priv_list as usize as u64;
        let ints = ast.list_nth(priv_u, PRIV_INTS)?;
        let oid = ast.list_nth_int(ints, 0)? as u32;
        let is_tbl = ast.list_nth_int(ints, 2)? != 0;
        let where_list: PgRawList<'_> = PgListRef::from_raw(u64_p(ast.list_nth(priv_u, PRIV_QUALS)?));
        let mut in_data: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
        let node = PgRef::from_raw(st.node).ok_or_else(|| SiftError::invariant("missing stream node"))?;
        let (cx, estate) = stream_open_context(node, &mut in_data, oid, is_tbl)?;
        st.cx = cx.as_ptr();
        let old_mcxt = McxtRef::from_raw(sift_pg_base::pg::mcxt_current());
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        sift_agg_input_bind(&mut in_data, estate.as_ptr());
        let private = PgListRef::from_raw(st.priv_list.cast());
        if !build_stream_spec(private, &mut in_data, &mut st.spec)? {
            return Err(SiftError::invariant(format!("the stream spec of relation {} is invalid", st.spec.indexoid)));
        }
        let (src, filters) = stream_open_source(cx, estate, &mut st.spec, &mut in_data, where_list, old_mcxt)?;
        drop(_mcxt);
        st.src = src.map_or(ptr::null_mut(), |src| src.as_ptr().cast());
        let r = pg_alloc_in::<StreamRunRs>(cx.as_ptr(), 1, core::mem::align_of::<StreamRunRs>(), true)?;
        let fd = pg_alloc_in::<FeedRs>(cx.as_ptr(), 1, core::mem::align_of::<FeedRs>(), true)?;
        let f = &mut *fd;
        f.src = st.src;
        f.spec = &raw const st.spec;
        f.filters = filters.as_ptr().cast_mut();
        f.vctx = crate::vexpr::eval::new_context(cx)?;
        let (nb, nk, nf, nv) = (
            st.spec.nbins.max(0) as usize,
            st.spec.nkeys.max(0) as usize,
            st.spec.nfilters.max(0) as usize,
            st.spec.nvals.max(0) as usize,
        );
        f.bin = pg_alloc_in::<CSiftDateBin>(cx.as_ptr(), nb, 0, false)?;
        f.binvec = pg_alloc_in::<CSiftVec>(cx.as_ptr(), nb, 0, false)?;
        f.binout = pg_alloc_in::<*mut i64>(cx.as_ptr(), nb, 0, false)?;
        f.keyvec = pg_alloc_in::<*const CSiftVec>(cx.as_ptr(), nk, 0, false)?;
        f.fbits = pg_alloc_in::<[u64; VEC_WORDS]>(cx.as_ptr(), nf, 0, false)?;
        f.valvec = pg_alloc_in::<*const CSiftVec>(cx.as_ptr(), nv, 0, false)?;
        f.valfilter = pg_alloc_in::<*const u64>(cx.as_ptr(), nv, 0, false)?;
        let (bins, binouts) = (opt_slice_mut(f.bin, nb), opt_slice_mut(f.binout, nb));
        for (k, b) in opt_slice(st.spec.bin, nb).iter().enumerate() {
            bins[k] = CSiftDateBin {
                stride_us: b.stride_us,
                origin: b.origin,
                date_source: false,
                out_date: false,
                stride_status: 0,
            };
            binouts[k] = pg_alloc_in::<i64>(cx.as_ptr(), VEC_LEN + VEC_PAD / 8, VEC_ALIGN, false)?;
        }
        (*r).fd = fd;
        let (nkeys, nvals) = (st.spec.nkeys, st.spec.nvals);
        stream_begin_run(&mut (*r).se, st, f, nkeys, nvals)?;
        st.run = r;
        st.groups = 0;
        st.started = true;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_stream_next_rs(ss: *mut sift_pg_base::sys::pg::ScanState) -> *mut sift_abi::HostSlot {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let ss_ref = PgRef::from_raw(ss.cast()).ok_or_else(|| SiftError::invariant("missing scan state"))?;
        let state = stream_state(ss_ref).ok_or_else(|| SiftError::invariant("missing stream state"))?;
        let st = &mut *state.as_ptr();
        if !st.started {
            stream_start_rs(st)?;
        }
        loop {
            let slot = stream_fifo_next(ss_ref, &mut st.fifo)?;
            if slot.is_some() || st.done {
                out = slot.map_or(ptr::null_mut(), PgRef::as_ptr);
                return Ok(());
            }
            check_interrupts()?;
            st.done = !stream_advance(&mut (*st.run).se)?;
        }
    });
    out.cast()
}
fn stream_release_rs(node: Option<StreamNode<'_>>, rescan: bool) -> Result<(), SiftError> {
    unsafe {
        let Some(node) = node else { return Ok(()) };
        let Some(state) = stream_state(node) else { return Ok(()) };
        let st = &mut *state.as_ptr();
        st.started = false;
        st.done = false;
        if !st.run.is_null() {
            let run = st.run;
            st.run = ptr::null_mut();
            sift_stream_free(Some(&mut (*run).se));
            crate::c::sift_host_free(run);
        }
        if let Some(src_ref) = PgRef::from_raw(st.src.cast()) {
            st.src = ptr::null_mut();
            stream_close_source(src_ref)?;
        }
        if !st.cx.is_null() {
            let cx = st.cx;
            st.cx = ptr::null_mut();
            host_mcxt_delete(cx)?;
        }
        if rescan { stream_rescan_fifo(node, &mut st.fifo) } else { stream_end_fifo(&mut st.fifo) }
    }
}
pub unsafe extern "C" fn sift_stream_end_rs(node: *mut sift_abi::PgCustomScanState) {
    pg_run_void(|| unsafe { stream_release_rs(PgRef::from_raw(node), false) });
}
pub unsafe extern "C" fn sift_stream_rescan_rs(node: *mut sift_abi::PgCustomScanState) {
    pg_run_void(|| unsafe { stream_release_rs(PgRef::from_raw(node), true) });
}
pub unsafe extern "C" fn sift_stream_explain_rs(
    node: *mut sift_abi::PgCustomScanState,
    _ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
) {
    pg_run_void(|| unsafe {
        let node_ref = PgRef::from_raw(node).ok_or_else(|| SiftError::invariant("missing stream node"))?;
        let es_ref = PgRef::from_raw(es).ok_or_else(|| SiftError::invariant("missing explain state"))?;
        let st = &*stream_state(node_ref).ok_or_else(|| SiftError::invariant("missing stream state"))?.as_ptr();
        let priv_list: PgRawList<'_> = PgListRef::from_raw(st.priv_list.cast());
        stream_explain(priv_list, es_ref, st.started, st.groups)
    });
}
