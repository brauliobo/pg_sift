use crate::abi::pg_sys::sift_gpu_mode;
use crate::abi::spec::CSiftAggSpec;
use crate::consts::{SVX_ADD, SVX_DIV, SVX_MUL, SVX_SUB};
use crate::gpu::dict::CSiftVkTopk;
use crate::gpu::query_compile::GpuQueryBox;
use crate::gpu::scan::sift_rs_gpu_explain;
use crate::gpu::scan_api::{
    CSiftAggGpu, CSiftAggTopNDevice, CSiftGpuQueryFull, CSiftScanRowMask, GpuTopnRunArgs,
    SIFT_GPU_OFF, gpu_agg_run, gpu_topn_run, pg_alloc_cx,
};
use crate::host::{
    explain_int, explain_text, sift_rs_gpu_bin_base, sift_rs_gpu_build_cpu_rows,
    sift_rs_gpu_cpu_rows_cb, sift_rs_gpu_dedup_gens, sift_rs_gpu_device_shape,
    sift_rs_gpu_device_topk, sift_rs_gpu_drop_cpu_rows, sift_rs_gpu_topn_forced,
    sift_rs_gpu_topn_shape, sift_rs_gpu_vec_type,
};
use crate::shared::col_f2_gpu_plan::CSiftGpuPlan;
use crate::shared::externs::vector;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::shared::plan::node_gpu::{CGpuRawGranule, CGpuTopkItem, CGpuVkTopk};
use crate::try_status;
use crate::vexpr::compile::sift_vexpr_compile;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_C_TEXT, SVEC_I64};
use sift_abi::pg::INT8OID;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::global as pg_global;
unsafe fn gpu_format(
    q: &mut CSiftGpuQueryFull,
    is_table: bool,
    eb: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut supported = false;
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
    st.into_result()?;
    Ok(supported)
}
unsafe fn granule_location(
    plan: *const CSiftGpuPlan,
    index: u32,
    eb: &mut SiftErrBuf,
) -> Result<(u64, u32), SiftStatus> {
    let (mut pid, mut generation, mut group) = (0, 0, 0);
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
    st.into_result()?;
    Ok((generation, group as u32))
}
unsafe fn covered_gens(
    plan: *const CSiftGpuPlan,
    cx: *mut HostMemCtx,
    n_out: &mut c_int,
    eb: &mut SiftErrBuf,
) -> Result<*mut u64, SiftStatus> {
    unsafe {
        let ngran = { (*plan).ngran };
        let gens = { pg_alloc_cx(cx, (ngran.max(1) as usize) * size_of::<u64>(), false, eb) }?
            .cast::<u64>();
        for i in 0..ngran {
            {
                *gens.add(i as usize) = granule_location(plan, i, eb)?.0
            };
        }
        *n_out = sift_rs_gpu_dedup_gens(gens, ngran);
        Ok(gens)
    }
}
unsafe fn covered_rows(
    gpu: &mut CSiftAggGpu,
    cx: *mut HostMemCtx,
    eb: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let (p, retry) = { ((*gpu.run).plan.cast::<CSiftGpuPlan>(), (*gpu.run).retry) };
        gpu.skip = { covered_gens(p, cx, &mut gpu.nskip, eb) }?;
        if retry.is_null() {
            return Ok(());
        }
        let ngran = { (*p).ngran };
        let mut raw = Vec::with_capacity(ngran as usize);
        for i in 0..ngran {
            let (gen_id, granule) = { granule_location(p, i, eb)? };
            raw.push(CGpuRawGranule {
                gen_id,
                granule,
                mask: { *retry.add(i as usize) },
            });
        }
        let filter = { pg_alloc_cx(cx, size_of::<CSiftScanRowMask>(), false, eb) }?
            .cast::<CSiftScanRowMask>();
        let handle = { sift_rs_gpu_build_cpu_rows(raw.as_ptr(), ngran, gpu.skip, &mut gpu.nskip) };
        let ost = {
            crate::shared::externs::sift_gpu_pg_own(
                cx.cast(),
                handle.cast(),
                (sift_rs_gpu_drop_cpu_rows as *mut u8).cast(),
                eb,
            )
        };
        if ost != SiftStatus::Ok {
            {
                sift_rs_gpu_drop_cpu_rows(handle)
            };
            return Err(ost);
        }
        {
            *filter = CSiftScanRowMask {
                rows: sift_rs_gpu_cpu_rows_cb,
                arg: handle.cast_const(),
            };
        }
        gpu.cpu_rows = filter.cast();
        Ok(())
    }
}
struct AggGpuAggInnerArgs<'a0> {
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    est_groups: f64,
    having: bool,
    gcx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    gpu: *mut CSiftAggGpu,
    eb: &'a0 mut SiftErrBuf,
}
unsafe fn agg_gpu_agg_inner(
    AggGpuAggInnerArgs {
        spec,
        heap,
        index,
        snap,
        est_groups,
        having,
        gcx,
        desc,
        gpu,
        eb,
    }: AggGpuAggInnerArgs<'_>,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let (sp, gr) = {
            ptr::write_bytes(gpu, 0, 1);
            (&*spec, &mut *gpu)
        };
        let mut keys_plain = true;
        for k in { sift_pg_base::guard::opt_slice(sp.key, sp.nkeys.max(0) as usize) } {
            keys_plain &= k.derive == 0 && k.jleaf == 0;
        }
        let mut aggs_plain = true;
        for a in { sift_pg_base::guard::opt_slice(sp.agg, sp.naggs.max(0) as usize) } {
            aggs_plain &= a.nxcols == 0 && a.arg.derive == 0 && a.arg.jleaf == 0;
        }
        if !sift_rs_gpu_device_shape(
            sift_gpu_mode,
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
        let g_ptr = { pg_alloc_cx(gcx, size_of::<GpuQueryBox>(), true, eb) }?.cast::<GpuQueryBox>();
        let g = { &mut *g_ptr };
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
        if !{ gpu_format(&mut g.q, index.is_null(), eb) }?
            || !{ g.compile_conj(sp.indexqual.cast(), w_ptr, true, &mut has, eb) }?
        {
            return Ok(ptr::null_mut());
        }
        if has {
            g.q.r#where = &g.r#where;
        }
        for j in 0..sp.naggs.max(0) as usize {
            let fc = { (*sp.agg.add(j)).fclause };
            if fc == 0 {
                continue;
            }
            let mut qual = ptr::null_mut();
            let nst = vector::sift_vx_nth(sp.filter.cast(), i64::from(fc - 1), &mut qual);
            nst.into_result()?;
            let f_ptr = &raw mut g.filter[j];
            if !{ g.compile_conj(qual.cast(), f_ptr, false, &mut has, eb) }? {
                return Ok(ptr::null_mut());
            }
            g.q.filter[j] = &g.filter[j];
        }
        for i in 0..sp.nbins.max(0) as usize {
            let b = sp.bin[i];
            let k = { &*sp.key.add(b.key as usize) };
            let mut base = 0i64;
            if !{ sift_rs_gpu_bin_base(b.date_source, b.stride_us, b.origin, &mut base) } {
                return Ok(ptr::null_mut());
            }
            let col = { g.node_column(c_int::from(k.attno), k.typid, SVEC_I64, eb) }?;
            if col.is_null() {
                return Ok(ptr::null_mut());
            }
            let cbase = { g.node_const(INT8OID, SVEC_I64, base as u64, eb) }?;
            let cstr = { g.node_const(INT8OID, SVEC_I64, b.stride_us as u64, eb) }?;
            let sub = { g.node_new(SVX_SUB, SVEC_I64, col, cbase.cast_const(), eb) }?;
            let div = { g.node_new(SVX_DIV, SVEC_I64, sub.cast_const(), cstr.cast_const(), eb) }?;
            let mul = { g.node_new(SVX_MUL, SVEC_I64, div.cast_const(), cstr.cast_const(), eb) }?;
            let add = { g.node_new(SVX_ADD, SVEC_I64, mul.cast_const(), cbase.cast_const(), eb) }?;
            if !{ sift_vexpr_compile(add.cast_const(), &mut g.key[b.key as usize]) } {
                return Ok(ptr::null_mut());
            }
            g.q.key[b.key as usize] = &g.key[b.key as usize];
        }
        for i in 0..g.q.nin.max(0) as usize {
            let sl = { g.slot_of_attno(g.in_attno[i]) };
            if sl < 0 {
                return Ok(ptr::null_mut());
            }
            g.in_arr[i].col = sl;
        }
        for i in 0..sp.nkeys.max(0) as usize {
            let att = { (*sp.key.add(i)).attno };
            if { g.slot_of_attno(c_int::from(att)) } < 0 {
                return Ok(ptr::null_mut());
            }
        }
        for a in { sift_pg_base::guard::opt_slice(sp.agg, sp.naggs.max(0) as usize) } {
            if a.kind != 0 && a.kind != 10 {
                if { g.slot_of_attno(c_int::from(a.arg.attno)) } < 0 {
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
            let ost = crate::shared::externs::sift_gpu_pg_order(
                it.sortop.into(),
                it.collid.into(),
                &mut ordering_ok,
                &mut collid_valid_c,
                &mut strategy,
                eb,
            );
            ost.into_result()?;
            let key_is_text = agg < 0
                && it.pos >= 0
                && sift_agg_vexpr::vexpr_plan::agg_class_of({
                    (*sp.key.add(it.pos as usize)).typid
                }) == SAGG_C_TEXT;
            *item = CGpuTopkItem {
                pos: it.pos,
                agg_kind: if agg >= 0 && agg < sp.naggs {
                    (*sp.agg.add(agg as usize)).kind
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
        {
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
        let groups = { gpu_agg_run(&g.q, gcx, desc, &mut gr.run, eb) }?;
        if !groups.is_null() {
            { covered_rows(gr, gcx, eb) }?;
        }
        Ok(groups)
    }
}
#[derive(Debug)]
pub struct SiftAggGpuAggArgs {
    pub spec: *const CSiftAggSpec,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub snap: *mut sift_abi::HostSnap,
    pub est_groups: f64,
    pub having: bool,
    pub gcx: *mut HostMemCtx,
    pub desc: *mut sift_abi::PgTupleDesc,
    pub gpu: *mut CSiftAggGpu,
}
pub unsafe fn sift_agg_gpu_agg(
    SiftAggGpuAggArgs {
        spec,
        heap,
        index,
        snap,
        est_groups,
        having,
        gcx,
        desc,
        gpu,
    }: SiftAggGpuAggArgs,
) -> *mut c_void {
    let mut out: *mut c_void = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            match agg_gpu_agg_inner(AggGpuAggInnerArgs {
                spec,
                heap,
                index,
                snap,
                est_groups,
                having,
                gcx,
                desc,
                gpu,
                eb,
            }) {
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
unsafe fn top_order(spec: *const sift_abi::handles::SiftAggSpec) -> TopOrder {
    let mut order = TopOrder::default();
    unsafe {
        crate::shared::externs::sift_gpu_pg_topn(
            spec.cast_mut().cast(),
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
        sift_rs_gpu_topn_forced(
            sift_gpu_mode,
            order.keys as c_int,
            order.ties,
            order.typid as u32,
        )
    }
}
struct AggGpuTopnInnerArgs<'a0, 'a1> {
    spec: *const sift_abi::handles::SiftAggSpec,
    inp: *mut CSiftAggInput,
    quals: *const sift_abi::PgList,
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    prunable: bool,
    cx: *mut HostMemCtx,
    gpu: *mut CSiftAggGpu,
    dev: &'a0 mut CSiftAggTopNDevice,
    eb: &'a1 mut SiftErrBuf,
}
unsafe fn agg_gpu_topn_inner(
    AggGpuTopnInnerArgs {
        spec,
        inp,
        quals,
        heap,
        index,
        snap,
        prunable,
        cx,
        gpu,
        dev,
        eb,
    }: AggGpuTopnInnerArgs<'_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let gr = {
            ptr::write_bytes(gpu, 0, 1);
            &mut *gpu
        };
        let order = { top_order(spec) };
        let nkeys = order.keys as c_int;
        let with_ties = order.ties;
        let key0_typid = order.typid as u32;
        let key0_attno = order.att as c_int;
        let rows = order.rows as u32;
        let ord_desc = order.desc;
        let ord_nf = order.nulls;
        if { sift_gpu_mode } == SIFT_GPU_OFF
            || !sift_rs_gpu_topn_shape(nkeys, with_ties, key0_typid)
        {
            return Ok(false);
        }
        let g_ptr = { pg_alloc_cx(cx, size_of::<GpuQueryBox>(), true, eb) }?.cast::<GpuQueryBox>();
        let g = { &mut *g_ptr };
        g.cx = cx;
        g.index = index;
        g.tin = inp;
        g.q.r#in = g.in_arr.as_ptr();
        g.q.rel = index;
        g.q.heap = heap;
        g.q.snap = snap;
        let mut has = false;
        let w_ptr = &raw mut g.r#where;
        if !{ gpu_format(&mut g.q, false, eb) }?
            || !{ g.compile_conj(quals, w_ptr, true, &mut has, eb) }?
            || g.dict.n > 0
        {
            return Ok(false);
        }
        if has {
            g.q.r#where = &g.r#where;
        }
        let col = { g.node_column(key0_attno, key0_typid, sift_rs_gpu_vec_type(key0_typid), eb) }?;
        if col.is_null() || !{ sift_vexpr_compile(col, &mut g.sort) } {
            return Ok(false);
        }
        g.q.sort = &g.sort;
        for i in 0..g.q.nin.max(0) as usize {
            let sl = { g.slot_of_attno(g.in_attno[i]) };
            if sl < 0 {
                return Ok(false);
            }
            g.in_arr[i].col = sl;
        }
        let mut cand = ptr::null_mut();
        let mut ncand: u32 = 0;
        if !{
            gpu_topn_run(GpuTopnRunArgs {
                q: &g.q,
                k: rows,
                desc: ord_desc,
                nulls_first: ord_nf,
                prunable,
                cx,
                runp: &mut gr.run,
                cand_out: &mut cand,
                ncand_out: &mut ncand,
                eb,
            })
        }? {
            return Ok(false);
        }
        let plan = { (*gr.run).plan.cast::<CSiftGpuPlan>() };
        gr.skip = { covered_gens(plan, cx, &mut gr.nskip, eb) }?;
        {
            *dev = CSiftAggTopNDevice {
                cand: cand.cast_const(),
                ncand,
                skip: gr.skip.cast_const(),
                nskip: gr.nskip,
            };
        }
        Ok(true)
    }
}
#[derive(Debug)]
pub struct SiftAggGpuTopnArgs<'a0> {
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub inp: *mut CSiftAggInput,
    pub quals: *const sift_abi::PgList,
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub snap: *mut sift_abi::HostSnap,
    pub prunable: bool,
    pub cx: *mut HostMemCtx,
    pub gpu: *mut CSiftAggGpu,
    pub dev: &'a0 mut CSiftAggTopNDevice,
}
pub unsafe fn sift_agg_gpu_topn(
    SiftAggGpuTopnArgs {
        spec,
        inp,
        quals,
        heap,
        index,
        snap,
        prunable,
        cx,
        gpu,
        dev,
    }: SiftAggGpuTopnArgs<'_>,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::call(|eb| {
            match agg_gpu_topn_inner(AggGpuTopnInnerArgs {
                spec,
                inp,
                quals,
                heap,
                index,
                snap,
                prunable,
                cx,
                gpu,
                dev,
                eb,
            }) {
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
unsafe fn gpu_explain_emit_cb(
    a: *mut sift_abi::PgExplainState,
    label: *const c_char,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { explain_text(a, label, val, err) }
}
pub unsafe extern "C" fn sift_agg_gpu_explain(
    gpu: *const CSiftAggGpu,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        if gpu.is_null() {
            return;
        }
        let run = { (*gpu).run };
        if run.is_null() {
            return;
        }
        if !(*run).used && (*run).why[0] == 0 {
            return;
        }
        {
            pg_global::call(|eb| {
                let mut analyze = false;
                try_status!(vector::sift_vx_explain(
                    es,
                    &mut analyze,
                    &mut false,
                    &mut false
                ));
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
