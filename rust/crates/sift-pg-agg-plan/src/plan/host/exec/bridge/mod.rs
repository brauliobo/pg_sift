use crate::pg::NodeOpt;
use crate::plan::fields::child;
use crate::plan::host::invoke::caught;
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg::pnstrdup;
#[cfg(feature = "host-pg")]
pub mod tail;
use super::u2p;
use crate::plan::host::client::{arr_rw, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use core::ffi::{c_int, c_void};
use core::ptr;
pub use sift_agg_exec::win_datebin_wire_types::CSiftNumAvg as SiftNumAvg;
pub use sift_agg_exec::win_topn_abi_types::CSiftWinFrameSpec as SiftWinFrameSpec;
use sift_host::SiftError;
#[repr(C)]
#[derive(Debug)]
pub struct SiftScopeMembers {
    n: u32,
    member: *mut u64,
    nkeys: *mut u32,
}
use crate::hooks::{sift_agg_scaled_numeric_export as sift_agg_scaled_numeric, zone_cover, zone_offset_at};
use crate::plan::qual::exports::sift_agg_qual_scankeys;
use crate::plan::star::run_exports::sift_agg_star_attr_pushes;
use sift_pg_agg_abi::externs::{ExecIndexEvalRuntimeKeys, cstring_to_text_with_len, numeric_int8};
unsafe extern "C" {
    pub fn ScanKeyEntryInitialize(sk: *mut c_void, fl: c_int, att: i16, st: u16, sub: u32, col: u32, pr: u32, arg: u64);
    pub fn float4in(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn float8in(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn int2in(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn int4in(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn int8in(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn boolin(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn jsonb_int2(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn jsonb_int4(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn jsonb_int8(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn jsonb_bool(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn jsonb_float4(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn jsonb_float8(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_int2(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_int4(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn float8_numeric(fc: *mut sift_abi::HostCallInfo) -> u64;
    pub fn numeric_out(fc: *mut sift_abi::HostCallInfo) -> u64;
}
#[repr(C)]
#[derive(Debug, Default)]
pub struct SiftAggJsonValue {
    pub text: *const c_void,
    pub tlen: u32,
    pub value: u64,
}
#[inline]
pub fn text_in_fn(ty: u32) -> crate::plan::host::pg::InputFunction {
    match ty {
        700 => float4in,
        701 => float8in,
        21 => int2in,
        23 => int4in,
        20 => int8in,
        _ => boolin,
    }
}
fn jb_exc_text<'pg>(payload: &[u8]) -> Result<Option<PgRef<'pg, core::ffi::c_char>>, SiftError> {
    let scalar = pg::json_scalar(payload, true)?;
    let raw = if !scalar.scalar {
        scalar.data
    } else {
        match scalar.kind {
            1 => (caught!(pnstrdup, (scalar.data).cast(), scalar.length as usize)?).cast::<PgNode>(),
            2 => u2p(pg::direct_function(numeric_out, scalar.data as usize as u64)?),
            3 => {
                let s = if scalar.boolean { c"true".as_ptr() } else { c"false".as_ptr() };
                caught!(
                    sift_pg_base::pg::externs::MemoryContextStrdup,
                    sift_pg_base::pg::externs::CurrentMemoryContext,
                    s.cast_mut(),
                )?
                .cast::<PgNode>()
            }
            _ => ptr::null_mut(),
        }
    };
    Ok(crate::plan::host::invoke::opt_ref!(raw))
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftStarPush {
    kind: u32,
    keys: *const i64,
    rows: *const u32,
    nkeys: u32,
    lo: i64,
    hi: i64,
    nranges: c_int,
    ranges: *mut c_void,
    empty: bool,
}

use sift_pg_agg_abi::crt_expr_eval::CSiftAggStep;
use sift_pg_agg_exec::views::{SelView, VecView};
use sift_plan_ir::{StepRunsGroupArgs, step_runs_group};

pub(crate) fn step_runs(
    step: &CSiftAggStep,
    vector: VecView<'_>,
    selection: SelView<'_>,
    heads_mask: &mut [u64],
    head_of: &mut [u16],
) -> Result<u16, SiftError> {
    let data = vector.i64s();
    let zone = step.zone;
    let offsets = if zone.is_null() {
        None
    } else {
        let active = selection.iter_active().filter(|&r| vector.is_valid(r) && !matches!(data[r], i64::MIN | i64::MAX));
        let (lo, hi) = active.clone().fold((i64::MAX, i64::MIN), |(lo, hi), r| (lo.min(data[r]), hi.max(data[r])));
        if lo <= hi {
            crate::plan::host::invoke::caught!(zone_cover, zone.cast(), lo, hi)?;
        }
        let mut offsets = vec![0; selection.n_raw()];
        for r in active {
            offsets[r] = crate::plan::host::invoke::raw!(zone_offset_at(zone.cast(), data[r]));
        }
        Some(offsets)
    };
    Ok(step_runs_group(StepRunsGroupArgs {
        n_raw: selection.raw().n_raw,
        us: step.us,
        data,
        valid: vector.valid(),
        in_mask: selection.mask(),
        offsets: offsets.as_deref(),
        heads_mask,
        head_of,
    }))
}
pub fn extract_json(payload: &[u8], ty: u32, jc: bool) -> Result<(u32, SiftAggJsonValue), SiftError> {
    let mut out = SiftAggJsonValue::default();
    let cls = crate::plan::host::inlines::sift_agg_class(u64::from(ty));
    if jc && cls != 3 {
        let scalar = pg::json_scalar(payload, false)?;
        let want = if ty == 16 { 3 } else { 2 };
        if !scalar.scalar || (scalar.kind != want && scalar.kind != 0) {
            return Ok((2, out));
        } else if scalar.kind == 0 {
            return Ok((0, out));
        } else if ty == 16 {
            out.value = u64::from(scalar.boolean);
            return Ok((1, out));
        } else {
            let (v, err) =
                crate::plan::host::inlines::sift_numeric_int8(crate::plan::host::invoke::opt_ref!(scalar.data))?;
            if err
                || (ty == 23 && (v < i64::from(i32::MIN) || v > i64::from(i32::MAX)))
                || (ty == 21 && (v < i64::from(i16::MIN) || v > i64::from(i16::MAX)))
            {
                return Ok((2, out));
            } else {
                out.value = sift_abi::datum::from_int(ty, v) as u64;
                return Ok((1, out));
            }
        }
    }
    let (s, rz) = if jc {
        let scalar = pg::json_scalar(payload, false)?;
        let bad = !scalar.scalar || (scalar.kind != 2 && scalar.kind != 0);
        let sp = if scalar.scalar && scalar.kind == 2 {
            u2p(pg::direct_function(numeric_out, scalar.data as usize as u64)?)
        } else {
            ptr::null_mut()
        };
        (sp, bad)
    } else {
        (jb_exc_text(payload)?.as_ptr().cast(), false)
    };
    let mut res = if rz {
        2
    } else if s.is_null() {
        0
    } else {
        1
    };
    if res == 1 && cls == 5 {
        let slen = crate::plan::host::invoke::cstr_bytes!(s).len() as u32;
        out = SiftAggJsonValue { text: s.cast_const().cast(), tlen: slen, value: 0 };
    } else if res == 1 {
        let parsed = pg::parse_input(text_in_fn(ty), s)?;
        if parsed.valid == 0 {
            res = 2;
        } else {
            out.value = parsed.value;
        }
    }
    Ok((res, out))
}
pub fn check_json_cast(payload: &[u8], ty: u32, json_cast: bool) -> Result<(), SiftError> {
    if json_cast {
        let jb = pg::alloc(payload.len() as u64)?;
        crate::plan::host::invoke::copy_bytes!(payload.as_ptr(), jb.cast::<u8>(), payload.len());
        let f = match ty {
            21 => jsonb_int2,
            23 => jsonb_int4,
            20 => jsonb_int8,
            16 => jsonb_bool,
            700 => jsonb_float4,
            _ => jsonb_float8,
        };
        pg::direct_function(f, jb as usize as u64)?;
    } else {
        if let Some(s) = jb_exc_text(payload)? {
            pg::direct_function(text_in_fn(ty), s.as_ptr() as usize as u64)?;
        }
    }
    Ok(())
}
pub fn check_numeric_cast(type_id: u64, value: f64) -> Result<(), SiftError> {
    let ty = type_id as u32;
    let num = pg::direct_function(float8_numeric, value.to_bits())?;
    let f = match ty {
        21 => numeric_int2,
        23 => numeric_int4,
        _ => numeric_int8,
    };
    pg::direct_function(f, num)?;
    Ok(())
}
pub fn make_clause(
    context: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    clause: PgListRef<'_, sift_pg_sys::Node>,
    spec: Option<PgRef<'_, sift_pg_agg_abi::agg::CSiftAggSpec>>,
) -> Result<u64, SiftError> {
    let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
    let sp = pg::alloc(ssz as u64)?;
    let gt = pg::alloc_zero(struct_size(SZ_SIFTCLAUSE))?;
    // SAFETY: `sp` and `gt` are freshly allocated buffers sized for `CSiftAggSpec` and `CSiftClause`.
    unsafe {
        sift_pg_base::guard::copy_opt(spec.as_ptr().cast::<u8>(), sp.cast::<u8>(), ssz);
        crate::plan::qual::clause::bind_clause(
            crate::plan::qual::clause::ParamSource::None { canon: None },
            sift_pg_base::pg::McxtRef::from_raw(context.as_ptr().cast()),
            PgListRef::from_raw(clause.as_ptr().cast()),
            &mut *sp.cast(),
            &mut *gt.cast(),
        )
    }
    .map(u64::from)
}
pub fn scan_keys(
    state: *mut PgNode,
    context: *mut PgNode,
    source: *mut PgNode,
    quals: *mut PgList,
    count: *mut PgNode,
    reuse: u64,
) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let ps = state;
        let sr = &*source.cast::<sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc>();
        let nk_p = count.cast::<c_int>();
        let ix = sr.index;
        let mut ks: *mut PgNode = ptr::null_mut();
        if !ix.is_null() {
            if reuse != 0 {
                *nk_p = sr.nkeys;
                return Ok(sr.keys.cast());
            }
            let mut rt: *mut PgNode = ptr::null_mut();
            let mut nrt: c_int = 0;
            pg_try_call(|| {
                sift_agg_qual_scankeys(
                    ps.cast(),
                    (*sr.spec).jsonqual.cast(),
                    ix.cast(),
                    quals.cast(),
                    0,
                    (&raw mut ks).cast(),
                    count.cast(),
                    (&raw mut rt).cast(),
                    (&raw mut nrt).cast(),
                )
            })?;
            if nrt > 0 {
                let ec = child!(&ps, PlanState, ps_expr_context).as_ptr();
                pg_try_call(|| ExecIndexEvalRuntimeKeys(ec.cast(), rt.cast(), nrt))?;
            }
        } else {
            let Some(zone) = sr.ops.as_ref().and_then(|ops| ops.zone.as_ref()).filter(|zone| zone.table_json) else {
                *nk_p = 0;
                return Ok(ks);
            };
            let zn = ptr::from_ref(zone).cast_mut().cast();
            let sq = if reuse != 0 {
                sr.quals.cast()
            } else {
                let sq = pg::zone_compile(zn, sr.heap.cast(), quals.cast(), (*sr.spec).jsonqual.cast(), context)?;
                pg::zone_bind(zn, sr.heap.cast(), sq, child!(&ps, PlanState, ps_expr_context).as_ptr())?;
                sq
            };
            if !pg::quals_keys(zn, sq, (&raw mut ks).cast(), count)? {
                *nk_p = -1;
            }
        }
        Ok(ks)
    }
}
pub fn set_arm_gate(
    context: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    arms: Option<PgRef<'_, sift_pg_agg_exec::abi::spec::CSiftAggScanArm>>,
    clause: PgListRef<'_, sift_pg_sys::Node>,
    index: i64,
) -> Result<(), SiftError> {
    // SAFETY: `arms` has at least `index + 1` elements and `context` is a live PG memory context.
    unsafe {
        let idx = index as usize;
        let ar = &mut sift_pg_base::guard::opt_slice_mut::<sift_pg_agg_exec::abi::spec::CSiftAggScanArm>(
            arms.as_ptr().cast(),
            idx + 1,
        )[idx];
        ar.gate = ptr::null();
        if !clause.as_ptr().is_null() {
            let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
            let ps = pg::context_alloc(context.as_ptr().cast::<PgNode>(), ssz as u64)?;
            let gt = pg::context_alloc(context.as_ptr().cast::<PgNode>(), struct_size(SZ_SIFTCLAUSE))?;
            let old_sp = ar.spec;
            sift_pg_base::guard::copy_opt(old_sp.cast::<u8>(), ps.cast::<u8>(), ssz);
            crate::plan::qual::clause::bind_clause(
                crate::plan::qual::clause::ParamSource::None { canon: None },
                sift_pg_base::pg::McxtRef::from_raw(context.as_ptr().cast()),
                PgListRef::from_raw(clause.as_ptr().cast()),
                &mut *ps.cast(),
                &mut *gt.cast(),
            )?;
            ar.spec = ps.cast();
            ar.gate = gt.cast();
        }
        Ok(())
    }
}
pub fn set_frame(frame: NodeOpt<'_>, range: i64, start: i64, end: i64, rows: u64) -> Result<(), SiftError> {
    let wf = SiftWinFrameSpec {
        range: range != 0,
        rows_frame: rows != 0,
        _pad: [0; 2],
        frame_start: start as i32,
        frame_end: end as i32,
    };
    crate::plan::host::invoke::raw!(*frame.as_ptr().cast::<SiftWinFrameSpec>() = wf);
    Ok(())
}
pub fn allocate_window(spec: NodeOpt<'_>, partitions: i64, orders: i64, functions: i64) -> Result<(), SiftError> {
    let s = crate::plan::host::invoke::need_mut!(
        spec.as_ptr().cast::<sift_pg_agg_exec::unnest::leaf::CSiftAggWindowSpec>(),
        "missing CSiftAggWindowSpec"
    )?;
    let (np, no, nf) = (partitions as usize, orders as usize, functions as usize);
    let pa = |n: usize| pg::alloc(n as u64);
    s.part_slot = pa(np.max(1) * 4)?.cast();
    s.ord_slot = pa(no * 4)?.cast();
    s.part_collid = pa(np * 4)?.cast();
    s.ord_collid = pa(no * 4)?.cast();
    if s.partsort {
        let ord_p = pa(no * struct_size(SZ_SIFTWINPSKEY) as usize)?;
        let ps_p = pa(np * 4)?;
        s.ps.ord = ord_p.cast();
        s.ps.part_slot = ps_p.cast();
    }
    if !s.winx.is_null() {
        return Ok(());
    }
    let funcs = caught!(
        sift_pg_base::pg::server::MemoryContextAllocAligned,
        sift_pg_base::pg::mcxt_current(),
        ((nf as u64) * struct_size(SZ_SIFTWINFUNCSPEC)) as usize,
        16,
        0,
    )?
    .cast::<PgNode>();
    s.win.funcs = funcs.cast();
    s.arg_slot = pa(nf * 4)?.cast();
    s.arg2_slot = pa(nf * 4)?.cast();
    s.arg_typid = pa(nf * 4)?.cast();
    s.res_typid = pa(nf * 4)?.cast();
    s.arg_scale = pa(nf * 2)?.cast();
    Ok(())
}
pub fn scaled_numeric(low: u64, high: i64, scale: i64) -> Result<u64, SiftError> {
    let result =
        (caught!(sift_agg_scaled_numeric, sift_abi::ffi::CSiftI128 { lo: low, hi: high }, scale as i32)?) as u64;
    Ok(result)
}
pub fn window_step(run: NodeOpt<'_>) -> Result<u64, SiftError> {
    crate::plan::host::invoke::raw!(sift_pg_agg_exec::win::stream_step::sift_rs_window_step(
        &mut **run.as_ptr().cast::<*mut _>()
    ))
    .map(u64::from)
}
pub fn average_numeric(average: NodeOpt<'_>) -> Result<u64, SiftError> {
    let na = crate::plan::host::invoke::need(
        crate::plan::host::invoke::live!(average.as_ptr().cast::<SiftNumAvg>()),
        "missing SiftNumAvg",
    )?;
    Ok(crate::plan::node::datum::numeric_from_words(&na.mag, na.neg, na.scale)? as u64)
}
pub fn init_equal_key(
    key: NodeOpt<'_>,
    attribute: i64,
    collation: u64,
    procedure: u64,
    datum: u64,
) -> Result<(), SiftError> {
    caught!(
        ScanKeyEntryInitialize,
        key.as_ptr().cast(),
        (0) as i32,
        (attribute as u64) as i16,
        (3) as u16,
        (0) as u32,
        (collation) as u32,
        (procedure) as u32,
        datum,
    )?;
    Ok(())
}
