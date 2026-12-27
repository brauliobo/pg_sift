//! Direct C-ABI entrypoints for `src/agg/ffi.h` (`sift_agg_gpu_*`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::pg::frame::pg_rs_call;

use sift_abi::agg::{SAGG_C_TEXT, SVEC_I64};
use sift_abi::pg::INT8OID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::abi::pg_sys::sift_gpu_mode;
use crate::abi::spec::CSiftAggSpec;
use crate::gpu::dict::CSiftVkTopk;
use crate::gpu::query_compile::GpuQueryBox;
use crate::gpu::scan::sift_rs_gpu_explain;
use crate::gpu::scan_api::{
    CSiftAggGpu, CSiftAggTopNDevice, CSiftGpuQueryFull, CSiftScanRowMask, SIFT_GPU_OFF,
    gpu_agg_run, gpu_topn_run, pg_alloc_cx,
};
use crate::host::{explain_int, explain_text};
use crate::host::{
    sift_rs_gpu_bin_base, sift_rs_gpu_build_cpu_rows, sift_rs_gpu_cpu_rows_cb,
    sift_rs_gpu_dedup_gens, sift_rs_gpu_device_shape, sift_rs_gpu_device_topk,
    sift_rs_gpu_drop_cpu_rows, sift_rs_gpu_topn_forced, sift_rs_gpu_topn_shape,
    sift_rs_gpu_vec_type,
};
use crate::shared::col_f2_gpu_plan::CSiftGpuPlan;
use crate::shared::externs::vector_leaf;
use crate::shared::pg_host::{CTgvIo, VX_OP_EXPLAIN_META, VX_OP_LIST_NTH};
use crate::shared::plan_expr_lower::CSiftAggInput;
use crate::shared::plan_node_gpu::{CGpuRawGranule, CGpuTopkItem, CGpuVkTopk};
use crate::try_status;
use crate::vexpr::compile::sift_vexpr_compile;

use crate::consts::SVX_ADD;
use crate::consts::SVX_DIV;
use crate::consts::SVX_MUL;
use crate::consts::SVX_SUB;

unsafe fn gpu_format(
    q: &mut CSiftGpuQueryFull,
    is_table: bool,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut supported = false;
    // SAFETY: q owns the schema and output fields.
    let st = unsafe {
        crate::shared::externs::sift_gpu_pg_format(
            q.rel,
            is_table,
            (&raw mut q.sch).cast(),
            &mut supported,
            (&raw mut q.ops).cast(),
            &mut q.live_rows,
            eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(supported)
}

unsafe fn granule_location(
    plan: *const CSiftGpuPlan,
    index: u32,
    eb: *mut SiftErrBuf,
) -> Result<(u64, u32), SiftStatus> {
    let (mut pid, mut generation, mut group) = (0, 0, 0);
    // SAFETY: index is bounded by the plan's granule count.
    let st = unsafe {
        crate::shared::externs::sift_gpu_pg_locate(
            plan.cast_mut().cast(),
            index.into(),
            &mut pid,
            &mut generation,
            &mut group,
            eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((generation, group as u32))
}

unsafe fn covered_gens(
    plan: *const CSiftGpuPlan,
    cx: *mut HostMemCtx,
    n_out: &mut c_int,
    eb: *mut SiftErrBuf,
) -> Result<*mut u64, SiftStatus> {
    // SAFETY: reads `plan->ngran`.
    let ngran = unsafe { (*plan).ngran };
    let gens = unsafe { pg_alloc_cx(cx, (ngran.max(1) as usize) * size_of::<u64>(), false, eb) }?
        .cast::<u64>();
    for i in 0..ngran {
        // SAFETY: The allocated array and plan both cover ngran entries.
        unsafe { *gens.add(i as usize) = granule_location(plan, i, eb)?.0 };
    }
    // SAFETY: sorts and deduplicates `gens[..ngran]`.
    *n_out = unsafe { sift_rs_gpu_dedup_gens(gens, ngran) };
    Ok(gens)
}

unsafe fn covered_rows(
    gpu: &mut CSiftAggGpu,
    cx: *mut HostMemCtx,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `gpu.run` and `gpu.run->plan` are valid.
    let (p, retry) = unsafe { ((*gpu.run).plan.cast::<CSiftGpuPlan>(), (*gpu.run).retry) };
    gpu.skip = unsafe { covered_gens(p, cx, &mut gpu.nskip, eb) }?;
    if retry.is_null() {
        return Ok(());
    }
    let ngran = unsafe { (*p).ngran };
    let mut raw = Vec::with_capacity(ngran as usize);
    for i in 0..ngran {
        // SAFETY: i is below ngran.
        let (gen_id, granule) = unsafe { granule_location(p, i, eb)? };
        raw.push(CGpuRawGranule {
            gen_id,
            granule,
            // SAFETY: `retry` covers `ngran` entries.
            mask: unsafe { *retry.add(i as usize) },
        });
    }
    let filter = unsafe { pg_alloc_cx(cx, size_of::<CSiftScanRowMask>(), false, eb) }?
        .cast::<CSiftScanRowMask>();
    // SAFETY: builds owned `Vec<CpuGranule>` handle.
    let handle =
        unsafe { sift_rs_gpu_build_cpu_rows(raw.as_ptr(), ngran, gpu.skip, &mut gpu.nskip) };
    let own = CTgvIo::default().ptrs((cx, handle, sift_rs_gpu_drop_cpu_rows as *mut c_void));
    // SAFETY: registers `sift_rs_own` callback on `cx`.
    let ost = unsafe { crate::shared::externs::sift_gpu_pg_own(own.p[0], own.p[1], own.p[2], eb) };
    if ost != SiftStatus::Ok {
        // SAFETY: drops handle on registration failure.
        unsafe { sift_rs_gpu_drop_cpu_rows(handle) };
        return Err(ost);
    }
    // SAFETY: writes `SiftScanRowMask`.
    unsafe {
        *filter = CSiftScanRowMask {
            rows: sift_rs_gpu_cpu_rows_cb,
            arg: handle.cast_const(),
        };
    }
    gpu.cpu_rows = filter.cast();
    Ok(())
}

unsafe fn agg_gpu_agg_inner(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    est_groups: f64,
    having: bool,
    gcx: *mut HostMemCtx,
    desc: *mut c_void,
    gpu: *mut CSiftAggGpu,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: zeroes `*gpu` and reads `spec`.
    let (sp, gr) = unsafe {
        ptr::write_bytes(gpu, 0, 1);
        (&*spec, &mut *gpu)
    };
    let mut keys_plain = true;
    for k in unsafe { sift_pg_base::guard::opt_slice(sp.key, sp.nkeys.max(0) as usize) } {
        keys_plain &= k.derive == 0 && k.jleaf == 0;
    }
    let mut aggs_plain = true;
    for a in unsafe { sift_pg_base::guard::opt_slice(sp.agg, sp.naggs.max(0) as usize) } {
        aggs_plain &= a.nxcols == 0 && a.arg.derive == 0 && a.arg.jleaf == 0;
    }
    if !sift_rs_gpu_device_shape(
        unsafe { sift_gpu_mode },
        sp.nderive,
        !sp.vqual.is_null(),
        sp.nsets,
        sp.nfuncs,
        sp.naggs,
        !sp.jsonqual.is_null(),
        keys_plain,
        aggs_plain,
    ) {
        return Ok(ptr::null_mut());
    }
    let g_ptr =
        unsafe { pg_alloc_cx(gcx, size_of::<GpuQueryBox>(), true, eb) }?.cast::<GpuQueryBox>();
    // SAFETY: `g_ptr` was zero-allocated in `gcx`.
    let g = unsafe { &mut *g_ptr };
    g.cx = gcx;
    g.index = index;
    g.q.r#in = g.in_arr.as_ptr();
    g.q.rel = if !index.is_null() { index } else { heap };
    g.q.heap = if !index.is_null() {
        heap
    } else {
        ptr::null_mut()
    };
    g.q.snap = snap;
    g.q.spec = spec;
    g.q.est_groups = if sp.nkeys == 0 {
        1.0
    } else if sp.groups_est > 0 {
        f64::from(sp.groups_est)
    } else {
        est_groups
    };
    let mut has = false;
    let w_ptr = &raw mut g.r#where;
    if !unsafe { gpu_format(&mut g.q, index.is_null(), eb) }?
        || !unsafe { g.compile_conj(sp.indexqual.cast(), w_ptr, true, &mut has, eb) }?
    {
        return Ok(ptr::null_mut());
    }
    if has {
        g.q.r#where = &g.r#where;
    }
    for j in 0..sp.naggs.max(0) as usize {
        // SAFETY: `sp.agg` covers `sp.naggs`.
        let fc = unsafe { (*sp.agg.add(j)).fclause };
        if fc == 0 {
            continue;
        }
        let mut ni = CTgvIo::default()
            .ptrs((sp.filter,))
            .integers(&[i64::from(fc - 1)]);
        // SAFETY: fetches `list_nth(spec->filter, fclause - 1)`.
        let nst = unsafe { vector_leaf(VX_OP_LIST_NTH, &mut ni, eb) };
        if nst != SiftStatus::Ok {
            return Err(nst);
        }
        let f_ptr = &raw mut g.filter[j];
        if !unsafe {
            let [_, qual_node, ..] = ni.p;
            g.compile_conj(qual_node.cast(), f_ptr, false, &mut has, eb)
        }? {
            return Ok(ptr::null_mut());
        }
        g.q.filter[j] = &g.filter[j];
    }
    for i in 0..sp.nbins.max(0) as usize {
        let b = sp.bin[i];
        // SAFETY: `b.key` indexes `sp.key`.
        let k = unsafe { &*sp.key.add(b.key as usize) };
        let mut base = 0i64;
        if !unsafe { sift_rs_gpu_bin_base(b.date_source, b.stride_us, b.origin, &mut base) } {
            return Ok(ptr::null_mut());
        }
        let col = unsafe { g.node_column(c_int::from(k.attno), k.typid, SVEC_I64, eb) }?;
        if col.is_null() {
            return Ok(ptr::null_mut());
        }
        let cbase = unsafe { g.node_const(INT8OID, SVEC_I64, base as u64, eb) }?;
        let cstr = unsafe { g.node_const(INT8OID, SVEC_I64, b.stride_us as u64, eb) }?;
        let sub = unsafe { g.node_new(SVX_SUB, SVEC_I64, col, cbase.cast_const(), eb) }?;
        let div =
            unsafe { g.node_new(SVX_DIV, SVEC_I64, sub.cast_const(), cstr.cast_const(), eb) }?;
        let mul =
            unsafe { g.node_new(SVX_MUL, SVEC_I64, div.cast_const(), cstr.cast_const(), eb) }?;
        let add =
            unsafe { g.node_new(SVX_ADD, SVEC_I64, mul.cast_const(), cbase.cast_const(), eb) }?;
        if !unsafe { sift_vexpr_compile(add.cast_const(), &mut g.key[b.key as usize]) } {
            return Ok(ptr::null_mut());
        }
        g.q.key[b.key as usize] = &g.key[b.key as usize];
    }
    for i in 0..g.q.nin.max(0) as usize {
        let sl = unsafe { g.slot_of_attno(g.in_attno[i]) };
        if sl < 0 {
            return Ok(ptr::null_mut());
        }
        g.in_arr[i].col = sl;
    }
    for i in 0..sp.nkeys.max(0) as usize {
        let att = unsafe { (*sp.key.add(i)).attno };
        if unsafe { g.slot_of_attno(c_int::from(att)) } < 0 {
            return Ok(ptr::null_mut());
        }
    }
    for a in unsafe { sift_pg_base::guard::opt_slice(sp.agg, sp.naggs.max(0) as usize) } {
        if a.kind != 0 && a.kind != 10 {
            // sift_agg_kind_reads_column: anything other than SAGG_COUNT_STAR (0) and SAGG_GROUPING (10)
            if unsafe { g.slot_of_attno(c_int::from(a.arg.attno)) } < 0 {
                return Ok(ptr::null_mut());
            }
        }
    }
    let ntk = sp.ntopk.clamp(0, 2) as usize;
    let mut items = [CGpuTopkItem::default(); 2];
    for (i, item) in items.iter_mut().enumerate().take(ntk) {
        let it = sp.topk_item[i];
        let agg = it.pos - sp.nkeys;
        let (mut ordering_ok, mut collid_valid_c, mut strategy) = (false, false, 0);
        // SAFETY: The catalog lookup fills the ordering properties.
        let ost = unsafe {
            crate::shared::externs::sift_gpu_pg_order(
                it.sortop.into(),
                it.collid.into(),
                &mut ordering_ok,
                &mut collid_valid_c,
                &mut strategy,
                eb,
            )
        };
        if ost != SiftStatus::Ok {
            return Err(ost);
        }
        let key_is_text = agg < 0
            && it.pos >= 0
            && sift_agg_vexpr::vexpr_plan::agg_class_of(unsafe {
                (*sp.key.add(it.pos as usize)).typid
            }) == SAGG_C_TEXT;
        *item = CGpuTopkItem {
            pos: it.pos,
            agg_kind: if agg >= 0 && agg < sp.naggs {
                unsafe { (*sp.agg.add(agg as usize)).kind }
            } else {
                0
            },
            key_is_text,
            collid_valid_c,
            ordering_ok,
            cmptype: strategy as c_int,
            nulls_first: it.nulls_first,
        };
    }
    let mut tk = CGpuVkTopk::default();
    // SAFETY: builds device top-K descriptor.
    unsafe {
        sift_rs_gpu_device_topk(
            having,
            sp.topk,
            sp.ntopk,
            sp.nkeys,
            sp.naggs,
            items.as_ptr(),
            ntk as c_int,
            &mut tk,
        );
    }
    let mut comp_bytes = [0u8; 8];
    comp_bytes[..4].copy_from_slice(&tk.comp[0].to_ne_bytes());
    comp_bytes[4..8].copy_from_slice(&tk.comp[1].to_ne_bytes());
    g.q.topk = CSiftVkTopk {
        k: tk.k,
        ncomp: tk.ncomp,
        comp: comp_bytes,
        cover: u32::from(tk.cover),
    };
    g.q.dict = if g.dict.n > 0 { &g.dict } else { ptr::null() };
    let groups = unsafe { gpu_agg_run(&g.q, gcx, desc, &mut gr.run, eb) }?;
    if !groups.is_null() {
        unsafe { covered_rows(gr, gcx, eb) }?;
    }
    Ok(groups)
}

/// Direct C-ABI export of `sift_agg_gpu_agg` (`src/agg/ffi.h`).
///
/// # Safety
/// All PostgreSQL pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_agg_gpu_agg(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    est_groups: f64,
    having: bool,
    gcx: *mut HostMemCtx,
    desc: *mut c_void,
    gpu: *mut CSiftAggGpu,
) -> *mut c_void {
    let mut out: *mut c_void = ptr::null_mut();
    // SAFETY: executes inside `pg_rs_call` with zero live `Drop` locals.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match agg_gpu_agg_inner(
                spec, heap, index, snap, est_groups, having, gcx, desc, gpu, eb,
            ) {
                Ok(g) => {
                    out = g;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    out
}

#[derive(Default)]
struct TopOrder {
    keys: i64,
    att: i64,
    ties: bool,
    desc: bool,
    nulls: bool,
    typid: u64,
    rows: u64,
}
unsafe fn top_order(spec: *const c_void) -> TopOrder {
    let mut order = TopOrder::default();
    // SAFETY: spec points to a live top-N descriptor.
    unsafe {
        crate::shared::externs::sift_gpu_pg_topn(
            spec.cast_mut(),
            &mut order.keys,
            &mut order.att,
            &mut order.ties,
            &mut order.desc,
            &mut order.nulls,
            &mut order.typid,
            &mut order.rows,
        )
    };
    order
}

/// Direct C-ABI export of `sift_agg_gpu_topn_forced`.
///
/// # Safety
/// `spec` must be a valid `SiftAggTopNSpec *`.
pub unsafe fn sift_agg_gpu_topn_forced(spec: *const c_void) -> bool {
    // SAFETY: spec is valid for the duration of this call.
    let order = unsafe { top_order(spec) };
    sift_rs_gpu_topn_forced(
        unsafe { sift_gpu_mode },
        order.keys as c_int,
        order.ties,
        order.typid as u32,
    )
}

unsafe fn agg_gpu_topn_inner(
    spec: *const c_void,
    inp: *mut CSiftAggInput,
    quals: *const sift_abi::PgList,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    prunable: bool,
    cx: *mut HostMemCtx,
    gpu: *mut CSiftAggGpu,
    dev: *mut CSiftAggTopNDevice,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: zeroes `*gpu`.
    let gr = unsafe {
        ptr::write_bytes(gpu, 0, 1);
        &mut *gpu
    };
    // SAFETY: spec is valid for the duration of this call.
    let order = unsafe { top_order(spec) };
    let nkeys = order.keys as c_int;
    let with_ties = order.ties;
    let key0_typid = order.typid as u32;
    let key0_attno = order.att as c_int;
    let rows = order.rows as u32;
    let ord_desc = order.desc;
    let ord_nf = order.nulls;
    if unsafe { sift_gpu_mode } == SIFT_GPU_OFF
        || !sift_rs_gpu_topn_shape(nkeys, with_ties, key0_typid)
    {
        return Ok(false);
    }
    let g_ptr =
        unsafe { pg_alloc_cx(cx, size_of::<GpuQueryBox>(), true, eb) }?.cast::<GpuQueryBox>();
    // SAFETY: `g_ptr` was zero-allocated in `cx`.
    let g = unsafe { &mut *g_ptr };
    g.cx = cx;
    g.index = index;
    g.tin = inp;
    g.q.r#in = g.in_arr.as_ptr();
    g.q.rel = index;
    g.q.heap = heap;
    g.q.snap = snap;
    let mut has = false;
    let w_ptr = &raw mut g.r#where;
    if !unsafe { gpu_format(&mut g.q, false, eb) }?
        || !unsafe { g.compile_conj(quals, w_ptr, true, &mut has, eb) }?
        || g.dict.n > 0
    {
        return Ok(false);
    }
    if has {
        g.q.r#where = &g.r#where;
    }
    let col =
        unsafe { g.node_column(key0_attno, key0_typid, sift_rs_gpu_vec_type(key0_typid), eb) }?;
    if col.is_null() || !unsafe { sift_vexpr_compile(col, &mut g.sort) } {
        return Ok(false);
    }
    g.q.sort = &g.sort;
    for i in 0..g.q.nin.max(0) as usize {
        let sl = unsafe { g.slot_of_attno(g.in_attno[i]) };
        if sl < 0 {
            return Ok(false);
        }
        g.in_arr[i].col = sl;
    }
    let mut cand = ptr::null_mut();
    let mut ncand: u32 = 0;
    if !unsafe {
        gpu_topn_run(
            &g.q,
            rows,
            ord_desc,
            ord_nf,
            prunable,
            cx,
            &mut gr.run,
            &mut cand,
            &mut ncand,
            eb,
        )
    }? {
        return Ok(false);
    }
    // SAFETY: populates covered gens and `*dev`.
    let plan = unsafe { (*gr.run).plan.cast::<CSiftGpuPlan>() };
    gr.skip = unsafe { covered_gens(plan, cx, &mut gr.nskip, eb) }?;
    unsafe {
        *dev = CSiftAggTopNDevice {
            cand: cand.cast_const(),
            ncand,
            skip: gr.skip.cast_const(),
            nskip: gr.nskip,
        };
    }
    Ok(true)
}

/// Direct C-ABI export of `sift_agg_gpu_topn` (`src/agg/ffi.h`).
///
/// # Safety
/// All PostgreSQL pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_agg_gpu_topn(
    spec: *const c_void,
    inp: *mut CSiftAggInput,
    quals: *const sift_abi::PgList,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    prunable: bool,
    cx: *mut HostMemCtx,
    gpu: *mut CSiftAggGpu,
    dev: *mut CSiftAggTopNDevice,
) -> bool {
    let mut ok = false;
    // SAFETY: executes inside `pg_rs_call` with zero live `Drop` locals.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match agg_gpu_topn_inner(
                spec, inp, quals, heap, index, snap, prunable, cx, gpu, dev, eb,
            ) {
                Ok(v) => {
                    ok = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    ok
}

unsafe extern "C" fn gpu_explain_emit_cb(
    a: *mut sift_abi::PgExplainState,
    label: *const c_char,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: emits EXPLAIN text property via shared `explain_text`.
    unsafe { explain_text(a, label, val, err) }
}

/// Direct C-ABI export of `sift_agg_gpu_explain` (`src/agg/ffi.h`).
///
/// # Safety
/// `gpu` and `es` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gpu_explain(
    gpu: *const CSiftAggGpu,
    es: *mut sift_abi::PgExplainState,
) {
    if gpu.is_null() {
        return;
    }
    // SAFETY: `gpu` is non-null.
    let run = unsafe { (*gpu).run };
    if run.is_null() {
        return;
    }
    // SAFETY: inspects `run->used` and `run->why[0]`.
    if unsafe { !(*run).used && (*run).why[0] == 0 } {
        return;
    }
    // SAFETY: emits EXPLAIN lines inside `pg_rs_call` with zero live `Drop` locals.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut em = CTgvIo::default();
            em.p[0] = es.cast();
            try_status!(vector_leaf(VX_OP_EXPLAIN_META, &mut em, eb));
            let analyze = em.b[0];
            try_status!(sift_rs_gpu_explain(
                run,
                analyze,
                es,
                gpu_explain_emit_cb,
                eb
            ));
            if analyze && (*run).used && (*run).partial_jobs != 0 {
                return explain_int(
                    es,
                    c"GPU Partial Hash Jobs".as_ptr(),
                    ptr::null(),
                    i64::from((*run).partial_jobs),
                    eb,
                );
            }
            SiftStatus::Ok
        });
    }
}

/// Direct C-ABI export of `sift_agg_gpu_end` (`src/agg/ffi.h`).
///
/// # Safety
/// `gpu` must be valid.
pub unsafe fn sift_agg_gpu_end(gpu: *mut CSiftAggGpu) {
    if gpu.is_null() {
        return;
    }
    // SAFETY: releases pinned GPU plan if present.
    unsafe {
        let run = (*gpu).run;
        if !run.is_null() && !(*run).plan.is_null() {
            let mut io = CTgvIo::default();
            io.i[0] = 1; // free
            io.p[0] = (*run).plan;
            let _ = crate::shared::externs::sift_gpu_pg_free(io.p[0], ptr::null_mut());
            (*run).plan = ptr::null_mut();
        }
    }
}
