use crate::abi::pg_sys::sift_gpu_mode;
use crate::abi::spec::CSiftAggSpec;
use crate::consts::{SVX_ADD, SVX_DIV, SVX_MUL, SVX_SUB};
use crate::gpu::dict::CSiftVkTopk;
use crate::gpu::query_compile::GpuQueryBox;
use crate::gpu::scan::sift_rs_gpu_explain;
use crate::gpu::scan_api::{
    CSiftAggGpu, CSiftAggTopNDevice, CSiftGpuQueryFull, CSiftScanRowMask, SIFT_GPU_OFF, gpu_agg_run, gpu_topn_run,
    pg_alloc_cx,
};
use crate::host::{explain_int, explain_text};
use crate::shared::col_f2_gpu_plan::CSiftGpuPlan;
use crate::shared::externs::vector;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::vexpr::compile::sift_vexpr_compile;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_TEXT, SVEC_I64};
use sift_abi::pg::INT8OID;
use sift_abi::{HostMemCtx, HostRel};
use sift_agg_vexpr::gpu::{
    CpuGranule, DeviceShapeOkArgs, TopkItemInput, bin_shift_base, build_device_topk, dedup_covered_gens,
    device_shape_ok, partition_covered_rows, topn_forced, topn_shape_ok, vec_type_of,
};
use sift_gpu::vk_types::SIFT_VK_RETRY_WORDS;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_col::f2::gpu_plan::GpuPlanPriv;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_DEVICE_READ: c_int = 147;
#[cfg(feature = "testing")]
const SIFT_F2_GATE_DEVICE_PLAN: c_int = 148;
unsafe fn gpu_format(q: &mut CSiftGpuQueryFull, is_table: bool) -> Result<bool, SiftError> {
    let mut supported = false;
    crate::guard::call_host(|eb| unsafe {
        crate::shared::externs::sift_gpu_pg_format(
            q.rel,
            is_table,
            (&raw mut q.sch).cast(),
            &mut supported,
            (&raw mut q.ops).cast(),
            &mut q.live_rows,
            eb,
        )
    })?;
    Ok(supported)
}
unsafe fn granule_location(plan: *const CSiftGpuPlan, index: u32) -> Result<(u64, u32), SiftError> {
    let (mut pid, mut generation, mut group) = (0, 0, 0);
    crate::guard::call_host(|eb| unsafe {
        crate::shared::externs::sift_gpu_pg_locate(plan.cast(), index.into(), &mut pid, &mut generation, &mut group, eb)
    })?;
    Ok((generation, group as u32))
}
unsafe fn part_list(plan: *const CSiftGpuPlan) -> *const sift_abi::handles::SiftPlanSnapshot {
    unsafe { (*(*plan).priv_.cast::<GpuPlanPriv>()).view }
}
unsafe fn covered_rows(gpu: &mut CSiftAggGpu, cx: *mut HostMemCtx) -> Result<(), SiftError> {
    unsafe {
        let (p, retry) = ((*gpu.run).plan.cast::<CSiftGpuPlan>(), (*gpu.run).retry);
        let ngran = (*p).ngran;
        let mut grans = Vec::with_capacity(ngran as usize);
        let masks = sift_pg_base::guard::opt_slice(retry, ngran as usize);
        for i in 0..ngran {
            let (gen_id, granule) = granule_location(p, i)?;
            // The scan copies each present mask into this run's memory context.
            let mask = masks.get(i as usize).and_then(|&m| m.cast::<[u64; SIFT_VK_RETRY_WORDS]>().as_ref());
            grans.push(CpuGranule { gen_id, granule, mask: mask.map(|m| m.as_slice()) });
        }
        let (skip, partial) = partition_covered_rows(grans);
        let context = McxtRef::from_raw(cx);
        gpu.skip = context.alloc_slice(if skip.is_empty() { &[0] } else { &skip })?.as_mut_ptr();
        gpu.nskip = skip.len() as c_int;
        let (handle, _) = sift_pg_base::pg::mcxt::pg_own_box(cx, partial)?;
        let filter = context.alloc(CSiftScanRowMask {
            rows: crate::host::sift_rs_gpu_cpu_rows_cb,
            arg: handle.cast_const().cast(),
            plan: part_list(p),
        })?;
        gpu.cpu_rows = ptr::from_mut(filter).cast();
        Ok(())
    }
}
unsafe fn agg_gpu_agg_inner(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    est_groups: f64,
    having: bool,
    gcx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    gpu: *mut CSiftAggGpu,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let (sp, gr) = {
            sift_pg_base::guard::opt_slice_mut(gpu.cast::<u8>(), size_of::<CSiftAggGpu>()).fill(0);
            (&*spec, &mut *gpu)
        };
        let mut keys_plain = true;
        for k in &*sp.keys {
            keys_plain &= k.derive == 0 && k.jleaf == 0;
        }
        let mut aggs_plain = true;
        for a in &*sp.calls {
            aggs_plain &= a.nxcols == 0 && a.arg.derive == 0 && a.arg.jleaf == 0;
        }
        if !device_shape_ok(DeviceShapeOkArgs {
            gpu_mode: sift_gpu_mode,
            nderive: sp.nderive,
            has_vqual: !sp.vqual.is_null(),
            nsets: sp.sets.count(),
            nfuncs: sp.funcs.count(),
            naggs: sp.calls.count(),
            has_jsonqual: !sp.jsonqual.is_null(),
            all_keys_plain: keys_plain,
            all_aggs_plain: aggs_plain,
        }) {
            return Ok(ptr::null_mut());
        }
        let g_ptr = pg_alloc_cx(gcx, size_of::<GpuQueryBox>(), true)?.cast::<GpuQueryBox>();
        let g = &mut *g_ptr;
        g.cx = gcx;
        g.index = index;
        g.q.r#in = g.in_arr.as_ptr();
        g.q.rel = if !index.is_null() { index } else { heap };
        g.q.heap = if !index.is_null() { heap } else { ptr::null_mut() };
        g.q.snap = snap;
        g.q.spec = spec;
        g.q.est_groups = if sp.keys.count() == 0 {
            1.0
        } else if sp.groups_est > 0 {
            f64::from(sp.groups_est)
        } else {
            est_groups
        };
        let mut has = false;
        let w_ptr = &raw mut g.r#where;
        if !{ gpu_format(&mut g.q, index.is_null()) }?
            || !{ g.compile_conj(sp.indexqual.cast(), w_ptr, true, &mut has) }?
        {
            return Ok(ptr::null_mut());
        }
        if has {
            g.q.r#where = &g.r#where;
        }
        for j in 0..sp.calls.len() {
            let fc = sp.calls[j].fclause;
            if fc == 0 {
                continue;
            }
            let mut qual = ptr::null_mut();
            crate::guard::call_host(|_| vector::sift_vx_nth(sp.filter.cast(), i64::from(fc - 1), &mut qual))?;
            let f_ptr = &raw mut g.filter[j];
            if !{ g.compile_conj(qual.cast(), f_ptr, false, &mut has) }? {
                return Ok(ptr::null_mut());
            }
            g.q.filter[j] = &g.filter[j];
        }
        for i in 0..sp.nbins.max(0) as usize {
            let b = sp.bin[i];
            let k = &sp.keys[b.key as usize];
            let Some(base) = bin_shift_base(b.date_source, b.stride_us, b.origin) else {
                return Ok(ptr::null_mut());
            };
            let col = g.node_column(c_int::from(k.attno), k.typid, SVEC_I64)?;
            if col.is_null() {
                return Ok(ptr::null_mut());
            }
            let cbase = g.node_const(INT8OID, SVEC_I64, base as u64)?;
            let cstr = g.node_const(INT8OID, SVEC_I64, b.stride_us as u64)?;
            let sub = g.node_new(SVX_SUB, SVEC_I64, col, cbase.cast_const())?;
            let div = g.node_new(SVX_DIV, SVEC_I64, sub.cast_const(), cstr.cast_const())?;
            let mul = g.node_new(SVX_MUL, SVEC_I64, div.cast_const(), cstr.cast_const())?;
            let add = g.node_new(SVX_ADD, SVEC_I64, mul.cast_const(), cbase.cast_const())?;
            if !{ sift_vexpr_compile(add.cast_const(), &mut g.key[b.key as usize]) } {
                return Ok(ptr::null_mut());
            }
            g.q.key[b.key as usize] = &g.key[b.key as usize];
        }
        for i in 0..g.q.nin.max(0) as usize {
            let sl = g.slot_of_attno(g.in_attno[i]);
            if sl < 0 {
                return Ok(ptr::null_mut());
            }
            g.in_arr[i].col = sl;
        }
        for i in 0..sp.keys.len() {
            let att = sp.keys[i].attno;
            if g.slot_of_attno(c_int::from(att)) < 0 {
                return Ok(ptr::null_mut());
            }
        }
        for a in &*sp.calls {
            if a.kind != 0 && a.kind != 10 {
                if g.slot_of_attno(c_int::from(a.arg.attno)) < 0 {
                    return Ok(ptr::null_mut());
                }
            }
        }
        let ntk = sp.ntopk.clamp(0, 2) as usize;
        let mut items = [TopkItemInput::default(); 2];
        for (i, item) in items.iter_mut().enumerate().take(ntk) {
            let it = sp.topk_item[i];
            let agg = it.pos - sp.keys.count();
            let (mut ordering_ok, mut collid_valid_c, mut strategy) = (false, false, 0);
            crate::guard::call_host(|eb| {
                crate::shared::externs::sift_gpu_pg_order(
                    it.sortop.into(),
                    it.collid.into(),
                    &mut ordering_ok,
                    &mut collid_valid_c,
                    &mut strategy,
                    eb,
                )
            })?;
            let key_is_text = agg < 0
                && it.pos >= 0
                && sift_agg_vexpr::vexpr_plan::agg_class_of(sp.keys[it.pos as usize].typid) == SAGG_C_TEXT;
            *item = TopkItemInput {
                pos: it.pos,
                agg_kind: if agg >= 0 && agg < sp.calls.count() { sp.calls[agg as usize].kind } else { 0 },
                key_is_text,
                collid_valid_c,
                ordering_ok,
                cmptype: strategy as c_int,
                nulls_first: it.nulls_first,
            };
        }
        let tk = build_device_topk(having, sp.topk, sp.ntopk, sp.keys.count(), sp.calls.count(), &items[..ntk]);
        let mut comp_bytes = [0u8; 8];
        comp_bytes[..4].copy_from_slice(&tk.comp[0].to_ne_bytes());
        comp_bytes[4..8].copy_from_slice(&tk.comp[1].to_ne_bytes());
        g.q.topk = CSiftVkTopk { k: tk.k, ncomp: tk.ncomp, comp: comp_bytes, cover: u32::from(tk.cover) };
        g.q.dict = if g.dict.n > 0 { &g.dict } else { ptr::null() };
        let groups = gpu_agg_run(&g.q, gcx, desc, &mut gr.run)?;
        if !groups.is_null() {
            covered_rows(gr, gcx)?;
            #[cfg(feature = "testing")]
            crate::abi::pg_leaves::c_try(|| sift_pg_base::pg::externs::sift_test_phase_wait(SIFT_F2_GATE_DEVICE_READ))?;
        }
        Ok(groups)
    }
}
pub unsafe fn sift_agg_gpu_agg(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    est_groups: f64,
    having: bool,
    gcx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    gpu: *mut CSiftAggGpu,
) -> *mut c_void {
    crate::common::pg_run(ptr::null_mut(), || unsafe {
        agg_gpu_agg_inner(spec, heap, index, snap, est_groups, having, gcx, desc, gpu)
    })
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
unsafe fn top_order(spec: *const sift_abi::handles::SiftAggSpec) -> TopOrder {
    let mut order = TopOrder::default();
    unsafe {
        crate::shared::externs::sift_gpu_pg_topn(
            spec.cast(),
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
pub unsafe fn sift_agg_gpu_topn_forced(spec: *const sift_abi::handles::SiftAggSpec) -> bool {
    unsafe {
        let order = top_order(spec);
        topn_forced(sift_gpu_mode, order.keys as c_int, order.ties, order.typid as u32)
    }
}
unsafe fn agg_gpu_topn_inner(
    spec: *const sift_abi::handles::SiftAggSpec,
    inp: *mut CSiftAggInput,
    quals: *const sift_abi::PgList,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    prunable: bool,
    cx: *mut HostMemCtx,
    gpu: *mut CSiftAggGpu,
    dev: &mut CSiftAggTopNDevice,
) -> Result<bool, SiftError> {
    unsafe {
        let gr = {
            sift_pg_base::guard::opt_slice_mut(gpu.cast::<u8>(), size_of::<CSiftAggGpu>()).fill(0);
            &mut *gpu
        };
        let order = top_order(spec);
        let nkeys = order.keys as c_int;
        let with_ties = order.ties;
        let key0_typid = order.typid as u32;
        let key0_attno = order.att as c_int;
        let rows = order.rows as u32;
        let ord_desc = order.desc;
        let ord_nf = order.nulls;
        if sift_gpu_mode == SIFT_GPU_OFF || !topn_shape_ok(nkeys, with_ties, key0_typid) {
            return Ok(false);
        }
        #[cfg(feature = "testing")]
        crate::abi::pg_leaves::c_try(|| sift_pg_base::pg::externs::sift_test_phase_wait(SIFT_F2_GATE_DEVICE_PLAN))?;
        let g_ptr = pg_alloc_cx(cx, size_of::<GpuQueryBox>(), true)?.cast::<GpuQueryBox>();
        let g = &mut *g_ptr;
        g.cx = cx;
        g.index = index;
        g.tin = inp;
        g.q.r#in = g.in_arr.as_ptr();
        g.q.rel = index;
        g.q.heap = heap;
        g.q.snap = snap;
        let mut has = false;
        let w_ptr = &raw mut g.r#where;
        if !{ gpu_format(&mut g.q, false) }? || !{ g.compile_conj(quals, w_ptr, true, &mut has) }? || g.dict.n > 0 {
            return Ok(false);
        }
        if has {
            g.q.r#where = &g.r#where;
        }
        let col = g.node_column(key0_attno, key0_typid, vec_type_of(key0_typid))?;
        if col.is_null() || !{ sift_vexpr_compile(col, &mut g.sort) } {
            return Ok(false);
        }
        g.q.sort = &g.sort;
        for i in 0..g.q.nin.max(0) as usize {
            let sl = g.slot_of_attno(g.in_attno[i]);
            if sl < 0 {
                return Ok(false);
            }
            g.in_arr[i].col = sl;
        }
        let mut cand = ptr::null_mut();
        let mut ncand: u32 = 0;
        if !{ gpu_topn_run(&g.q, rows, ord_desc, ord_nf, prunable, cx, &mut gr.run, &mut cand, &mut ncand) }? {
            return Ok(false);
        }
        let plan = (*gr.run).plan.cast::<CSiftGpuPlan>();
        let mut generations = Vec::with_capacity((*plan).ngran as usize);
        for i in 0..(*plan).ngran {
            generations.push(granule_location(plan, i)?.0);
        }
        dedup_covered_gens(&mut generations);
        gr.skip =
            McxtRef::from_raw(cx).alloc_slice(if generations.is_empty() { &[0] } else { &generations })?.as_mut_ptr();
        gr.nskip = generations.len() as c_int;

        *dev = CSiftAggTopNDevice {
            cand: cand.cast_const(),
            ncand,
            skip: gr.skip.cast_const(),
            nskip: gr.nskip,
            plan: part_list(plan),
        };

        Ok(true)
    }
}
pub unsafe fn sift_agg_gpu_topn(
    spec: *const sift_abi::handles::SiftAggSpec,
    inp: *mut CSiftAggInput,
    quals: *const sift_abi::PgList,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    prunable: bool,
    cx: *mut HostMemCtx,
    gpu: *mut CSiftAggGpu,
    dev: &mut CSiftAggTopNDevice,
) -> bool {
    crate::common::pg_run(false, || unsafe {
        agg_gpu_topn_inner(spec, inp, quals, heap, index, snap, prunable, cx, gpu, dev)
    })
}
unsafe fn gpu_explain_emit_cb(
    a: *mut sift_abi::PgExplainState,
    label: *const c_char,
    val: *const c_char,
) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { explain_text(a, label, val, err) })
}
pub unsafe extern "C" fn sift_agg_gpu_explain(gpu: *const CSiftAggGpu, es: *mut sift_abi::PgExplainState) {
    unsafe {
        if gpu.is_null() {
            return;
        }
        let run = (*gpu).run;
        if run.is_null() {
            return;
        }
        let run = &*run;
        if !run.used && run.why[0] == 0 {
            return;
        }
        crate::common::pg_run_void(|| {
            let mut analyze = false;
            crate::guard::call_host(|_| vector::sift_vx_explain(es, &mut analyze, &mut false, &mut false))?;
            sift_rs_gpu_explain(run, analyze, es, gpu_explain_emit_cb)?;
            if analyze && run.used && run.partial_jobs != 0 {
                crate::guard::call_host(|eb| {
                    explain_int(es, c"GPU Partial Hash Jobs".as_ptr(), ptr::null(), i64::from(run.partial_jobs), eb)
                })?;
            }
            Ok(())
        });
    }
}
pub unsafe fn sift_agg_gpu_end(gpu: *mut CSiftAggGpu) {
    if gpu.is_null() {
        return;
    }
    unsafe {
        let run = (*gpu).run;
        if !run.is_null() && !(*run).plan.is_null() {
            let _ = crate::shared::externs::sift_gpu_pg_free((*run).plan.cast(), ptr::null_mut());
            (*run).plan = ptr::null_mut();
        }
    }
}
