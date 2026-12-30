use crate::hooks::{
    SiftRsUnPairsGatherArgs, SiftRsUnSlotRaisingArgs, sift_gather_width, sift_rs_un_late_elem_mask,
    sift_rs_un_non_attr_slot, sift_rs_un_pairs_gather, sift_rs_un_propagate_derive_on,
    sift_rs_un_slot_holds, sift_rs_un_slot_raising, sift_un_derive_clear,
};
use crate::plan::abi::unnest::{
    CSiftAggPgIn, CSiftUnArith, CSiftUnLayout, PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_DIM,
    SIFT_AGG_MAX_COLS, SIFT_DATEBIN_MONTH, SIFT_UN_BATCH, SIFT_UN_SLOTS, SIFT_VEC_ALIGN,
    SIFT_VEC_PAD, SVD_PG_EXPR, key_bin_idx, sift_vec_dense, spec_fvec, spec_nvec, xdim_key_is_col,
};
use crate::plan::common::{pg_call, pg_call_ret};
use crate::plan::consts::MONTH_CACHE_LEN;
use crate::plan::node::pipe::exports::{
    sift_agg_pipe_dim_slot, sift_agg_vec_col, sift_agg_vec_fclause,
};
use crate::plan::unnest::host::{
    cstr_to_text_datum, list_concat, list_copy, list_make2, list_nth, mcxt_alloc,
    mcxt_alloc_aligned, mcxt_current, node_inspect, pull_var_clause, requests,
};
use crate::plan::unnest::host_plan::{pgexpr_item, throw_errdata, xdim_key_col};
use crate::plan::views::UnnestPipeView;
use core::ffi::{CStr, c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_WORDS, SVEC_F64, SVEC_I64};
use sift_abi::handles::{SiftAggGroup, SiftAggStarRun};
use sift_abi::pg::{DATEOID, FLOAT8OID};
use sift_agg_exec::unnest::plan::{DATEBIN_DAY, DATEBIN_QUARTER, DATEBIN_WEEK, DATEBIN_YEAR};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggPipe, CSiftAggPipeGate, CSiftAggXElem};
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::exec_unnest_plan::{CSiftUnDeriveIns, CSiftUnEmit};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_planner::runtime_layout::{calendar_date_to_ts, calendar_trunc, unnest_month_hash_slot};
use sift_vec::VEC_LEN;
#[repr(C)]
struct SiftUnMonthVec {
    data: *mut i64,
    valid: *mut u64,
    stride: i64,
    typid: u32,
    date_source: bool,
    unit: u64,
}
#[repr(C)]
struct SiftUnMonths {
    key: [i32; MONTH_CACHE_LEN],
    value: [i32; MONTH_CACHE_LEN],
    cache_stride: i64,
    unit: u64,
}
impl SiftUnMonths {
    #[inline]
    unsafe fn col_ptr(this: *mut Self, i: usize) -> *mut SiftUnMonthVec {
        unsafe { this.add(1).cast::<SiftUnMonthVec>().add(i) }
    }
}
#[repr(C, align(64))]
#[derive(Debug)]
pub struct SiftUnPairs {
    pipe: *mut CSiftAggPipe,
    ncols: c_int,
    nel: c_int,
    eused: u32,
    bs: CSiftBatchSel,
    pidx: [u32; SIFT_UN_BATCH],
    eidx: [u32; SIFT_UN_BATCH],
    out: [*mut CSiftVec; SIFT_UN_SLOTS],
    outv: [CSiftVec; SIFT_UN_SLOTS],
    out_valid: [*mut u64; SIFT_UN_SLOTS],
    out_data: [*mut c_void; SIFT_UN_SLOTS],
}
fn calendar_unit_name(stride_us: i64) -> &'static CStr {
    match stride_us {
        DATEBIN_DAY => c"day",
        DATEBIN_WEEK => c"week",
        DATEBIN_QUARTER => c"quarter",
        DATEBIN_YEAR => c"year",
        _ => c"month",
    }
}
fn month_buffer(em: &mut CSiftUnEmit, i: usize) -> Result<(), SiftError> {
    unsafe {
        if em.months.is_null() {
            let sz = size_of::<SiftUnMonths>() + (em.ncols as usize) * size_of::<SiftUnMonthVec>();
            let m = &mut *mcxt_alloc(ptr::null_mut(), sz, true)?.cast::<SiftUnMonths>();
            m.unit = cstr_to_text_datum(c"month")?;
            m.cache_stride = SIFT_DATEBIN_MONTH;
            em.months = ptr::from_mut(m).cast();
        }
        let m = em.months.cast::<SiftUnMonths>();
        {
            let col = &mut *SiftUnMonths::col_ptr(m, i);
            col.data = mcxt_alloc_aligned(
                ptr::null_mut(),
                VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                0,
            )?
            .cast();
            col.valid =
                mcxt_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
            col.stride = SIFT_DATEBIN_MONTH;
            col.typid = DATEOID;
            col.date_source = true;
            col.unit = (&*m).unit;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_un_month_column(
    em: *mut CSiftUnEmit,
    i: c_int,
    src: *const CSiftVec,
    n: c_int,
    mask: *const u64,
    cx: *mut sift_abi::HostMemCtx,
) -> CSiftVec {
    let empty = CSiftVec {
        data: ptr::null_mut(),
        valid: ptr::null_mut(),
        sel: ptr::null_mut(),
        len: 0,
        all_valid: false,
        dense: true,
        r#type: SVEC_I64,
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    };
    pg_call_ret(empty, || unsafe {
        let m = (&*em).months.cast::<SiftUnMonths>();
        let v = &*SiftUnMonths::col_ptr(m, i as usize);
        let m = &mut *m;
        let src = &*src;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = (|| -> Result<CSiftVec, SiftError> {
            let valid = crate::guard::opt_slice_mut(v.valid, SIFT_VEC_WORDS);
            valid.fill(0);
            let data = crate::guard::opt_slice_mut(v.data, n as usize);
            let values = crate::guard::opt_slice::<i64>(src.data.cast(), n as usize);
            let nwords = ((n + 63) / 64).max(0) as usize;
            let src_valid = opt_slice(src.valid, nwords);
            for (w, &mw) in sift_pg_base::guard::opt_slice(mask, nwords)
                .iter()
                .enumerate()
            {
                let vw = if src.all_valid { mw } else { mw & src_valid[w] };
                valid[w] = vw;
                let mut bits = vw;
                while bits != 0 {
                    let r = (w * 64) + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let mut value = values[r];
                    if v.typid != DATEOID {
                        if v.date_source
                            && let Some(ts) = calendar_date_to_ts(value)
                        {
                            value = ts;
                        }
                        data[r] = calendar_trunc(value, v.stride).0;
                        continue;
                    }
                    let day = value as i32;
                    let at = unnest_month_hash_slot(day);
                    if m.cache_stride != v.stride {
                        m.key = [0; MONTH_CACHE_LEN];
                        m.key[0] = -1;
                        m.cache_stride = v.stride;
                    }
                    if m.key[at] != day {
                        let mut dr = requests::Datum::default();
                        dr.i32s[0] = 9;
                        dr.i32s[1] = day;
                        dr.u64s[0] = v.unit;
                        let d = dr.execute()?.i32s[0];
                        m.value[at] = d;
                        m.key[at] = day;
                    }
                    data[r] = i64::from(m.value[at]);
                }
            }
            Ok(sift_vec_dense(v.data.cast(), v.valid, n as u16, SVEC_I64))
        })();
        drop(_old_mcxt);
        res
    })
}
fn un_slot_of(
    em: &CSiftUnEmit,
    layout: &CSiftUnLayout,
    c: &CSiftAggCol,
    month: bool,
) -> Result<c_int, SiftError> {
    let view = UnnestPipeView::new(em);
    let nderive = view.spec().map_or(0, |s| s.nderive);
    unsafe {
        let s = sift_rs_un_non_attr_slot(c, em.ncols, em.nel, nderive, em.flag_used, em.eused);
        if s >= 0 {
            return Ok(s);
        }
        if c.src == SAGG_SRC_DIM {
            return Ok(sift_agg_pipe_dim_slot(em.pipe.cast(), c.dim, c.slot));
        }
        if let Some(idx_fn) = layout.index {
            Ok(idx_fn(layout.arg, c, month))
        } else {
            Ok(-1)
        }
    }
}
pub unsafe extern "C" fn sift_un_setup(
    em_ptr: *mut CSiftUnEmit,
    layout_ptr: *const CSiftUnLayout,
    group: *mut SiftAggGroup,
    star: *const SiftAggStarRun,
) {
    pg_call(|| unsafe {
        let em = &mut *em_ptr;
        let (layout, spec) = (&*layout_ptr, &*em.spec);
        let x = &*spec.ext;
        let derived = em.ncols + x.elem.ncols;
        let flags = derived + spec.nderive;
        let nslots = flags + x.ntests + i32::from(x.elem.semi) + i32::from(!em.rows.is_null());
        let cur_cx = mcxt_current()?;
        let mut types = vec![0u32; nslots as usize];
        em.x = spec.ext;
        em.nel = x.elem.ncols;
        em.ntests = x.ntests;
        em.row_slot = if x.elem.semi { flags + x.ntests } else { -1 };
        em.tid_slot = if !em.rows.is_null() { nslots - 1 } else { -1 };
        em.nan_refused = mcxt_alloc(
            ptr::null_mut(),
            (em.ncols as usize) * size_of::<bool>(),
            true,
        )?
        .cast();
        em.out_nan = mcxt_alloc(
            ptr::null_mut(),
            (em.ncols as usize) * size_of::<*mut u64>(),
            true,
        )?
        .cast();
        for (i, col) in opt_slice(layout.cols, em.ncols.max(0) as usize)
            .iter()
            .enumerate()
        {
            types[i] = col.r#type;
            opt_slice_mut(em.nan_refused, em.ncols as usize)[i] = col.nan_refused;
            opt_slice_mut(em.out_nan, em.ncols as usize)[i] =
                mcxt_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
            if col.month {
                month_buffer(em, i)?;
            }
        }
        types[em.ncols as usize..derived as usize]
            .copy_from_slice(opt_slice(layout.etype, em.nel as usize));
        for k in 0..spec.nderive as usize {
            let d = &spec.derive[k];
            types[derived as usize + k] = if d.kind == SVD_PG_EXPR {
                let mut r = requests::VectorExpr::default();
                r.i32s[0] = 0;
                r.arg0 = em.spec as *mut sift_abi::PgNode;
                r.arg1 = (d as *const CSiftAggDerive) as *mut sift_abi::PgNode;
                r.execute()?.u64s[0] as u32
            } else {
                SVEC_F64
            };
        }
        for s in flags as usize..nslots as usize {
            types[s] = SVEC_I64;
        }
        let mut pr = requests::PipeExec::default();
        pr.i32s[0] = 0;
        pr.i32s[1] = nslots;
        pr.arg0 = cur_cx.cast();
        pr.arg1 = em.spec as *mut sift_abi::PgNode;
        pr.arg2 = group.cast();
        pr.arg3 = em.rows.cast();
        pr.arg4 = types.as_ptr() as *mut sift_abi::PgNode;
        em.pipe = pr.execute()?.arg0.cast();
        if em.row_slot >= 0 {
            let mut sr = requests::PipeExec::default();
            sr.i32s[0] = 1;
            sr.i32s[1] = em.row_slot;
            sr.arg0 = em.pipe.cast();
            sr.execute()?;
        }
        if !star.is_null() {
            let mut ar = requests::PipeExec::default();
            ar.i32s[0] = 2;
            ar.arg0 = star as *mut sift_abi::PgNode;
            ar.arg1 = em.pipe.cast();
            ar.execute()?;
        }
        let pipe = &mut *em.pipe.cast::<CSiftAggPipe>();
        let keys = opt_slice(spec.key, spec.nkeys as usize);
        let key_slots = opt_slice_mut(pipe.key_slot, keys.len());
        for (i, slot) in key_slots.iter_mut().enumerate() {
            *slot = un_slot_of(
                em,
                layout,
                &keys[i],
                key_bin_idx(spec, i as c_int).is_some(),
            )?;
        }
        for i in 0..x.nrcol as usize {
            pipe.rslot[i] = un_slot_of(em, layout, &x.rcol[i], false)?;
        }
        for d in 0..layout.ndims as usize {
            let dim = &x.dim[d];
            for k in 0..dim.nkeys as usize {
                if !xdim_key_is_col(dim, k) {
                    continue;
                }
                let key = xdim_key_col(dim, k as i32)?;
                pipe.fslot[d][k] = un_slot_of(em, layout, &key, false)?;
            }
        }
        let arg_slots = opt_slice_mut(pipe.arg_slot, spec_nvec(spec) as usize);
        for (v, slot) in arg_slots.iter_mut().enumerate() {
            let c = sift_agg_vec_col(em.spec, v as c_int);
            *slot = if c.is_null() {
                -1
            } else {
                un_slot_of(em, layout, &*c, false)?
            };
        }
        if spec.nderive > 0 {
            let nd = spec.nderive as usize;
            em.arith = mcxt_alloc(ptr::null_mut(), nd * size_of::<CSiftUnArith>(), true)?.cast();
            em.pg = mcxt_alloc(
                ptr::null_mut(),
                nd * size_of::<*mut sift_abi::PgNode>(),
                true,
            )?
            .cast();
            em.pgslot = mcxt_alloc(ptr::null_mut(), nd * size_of::<*mut c_int>(), true)?.cast();
            em.pgout = mcxt_alloc(ptr::null_mut(), nd * size_of::<CSiftVxOut>(), true)?.cast();
            for k in 0..nd {
                let d = &spec.derive[k];
                if d.kind == SVD_PG_EXPR {
                    let mut pin = [CSiftAggPgIn::default(); SIFT_AGG_MAX_COLS];
                    let it = pgexpr_item(em.spec, d)?;
                    let slots = mcxt_alloc(
                        ptr::null_mut(),
                        (it.nin as usize) * size_of::<c_int>(),
                        false,
                    )?
                    .cast::<c_int>();
                    opt_slice_mut(em.pgslot, nd)[k] = slots;
                    let slots = opt_slice_mut(slots, it.nin as usize);
                    for (c, slot) in slots.iter_mut().enumerate() {
                        *slot = un_slot_of(em, layout, &it.col[c], false)?;
                        pin[c] = CSiftAggPgIn {
                            typid: it.col[c].typid,
                            scale: it.col[c].scale,
                        };
                    }
                    let mut ofr = requests::VectorExpr::default();
                    ofr.i32s[0] = 2;
                    ofr.arg0 = cur_cx.cast();
                    ofr.arg1 = em.spec as *mut sift_abi::PgNode;
                    ofr.arg2 = (d as *const CSiftAggDerive) as *mut sift_abi::PgNode;
                    ofr.arg3 = (&raw const it) as *mut sift_abi::PgNode;
                    ofr.arg4 = pin.as_ptr() as *mut sift_abi::PgNode;
                    opt_slice_mut(em.pg, nd)[k] = ofr.execute()?.arg0.cast();
                    crate::hooks::sift_vx_out_init(em.pgout.cast::<CSiftVxOut>().add(k), cur_cx);
                } else {
                    let ar = &mut opt_slice_mut::<CSiftUnArith>(em.arith.cast(), nd)[k];
                    ar.nin = d.ncond + 1;
                    for c in 0..ar.nin as usize {
                        let col = if c == 0 { &d.src } else { &d.cond[c - 1] };
                        ar.r#in[c] = un_slot_of(em, layout, col, false)?;
                        ar.f64[c] = col.typid == FLOAT8OID;
                    }
                }
            }
        }
        if !em.months.is_null() {
            let m = em.months.cast::<SiftUnMonths>();
            for b in 0..spec.nbins as usize {
                let k = spec.bin[b].key as usize;
                let slot = opt_slice(pipe.key_slot, spec.nkeys as usize)[k];
                if slot >= 0 && slot < em.ncols {
                    let col = &mut *SiftUnMonths::col_ptr(m, slot as usize);
                    if !col.data.is_null() {
                        col.stride = spec.bin[b].stride_us;
                        col.typid = keys[k].typid;
                        col.date_source = spec.bin[b].date_source;
                        if col.typid == DATEOID {
                            col.unit =
                                cstr_to_text_datum(calendar_unit_name(spec.bin[b].stride_us))?;
                        }
                    }
                }
            }
        }
        let ns = nslots as usize;
        em.out = mcxt_alloc(ptr::null_mut(), ns * size_of::<*mut CSiftVec>(), true)?.cast();
        em.out_valid = mcxt_alloc(ptr::null_mut(), ns * size_of::<*mut u64>(), true)?.cast();
        em.out_data = mcxt_alloc(
            ptr::null_mut(),
            ns * size_of::<*mut sift_abi::PgNode>(),
            true,
        )?
        .cast();
        em.outv = mcxt_alloc(ptr::null_mut(), ns * size_of::<CSiftVec>(), true)?.cast();
        for s in 0..ns {
            let w = sift_gather_width(types[s]);
            opt_slice_mut(em.out_data, ns)[s] = mcxt_alloc_aligned(
                ptr::null_mut(),
                VEC_LEN * w + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                0,
            )?
            .cast();
            opt_slice_mut(em.out_valid, ns)[s] =
                mcxt_alloc(ptr::null_mut(), SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
            opt_slice_mut(em.out, ns)[s] = em.outv.add(s);
        }
        Ok(())
    });
}
pub unsafe extern "C" fn sift_un_pairs_new(
    cx: *mut sift_abi::HostMemCtx,
    pipe: *mut CSiftAggPipe,
    ncols: c_int,
    nel: c_int,
    eused: u32,
) -> *mut sift_abi::handles::SiftUnPairs {
    pg_call_ret(ptr::null_mut(), || unsafe {
        let p = &mut *mcxt_alloc_aligned(
            cx,
            size_of::<SiftUnPairs>(),
            align_of::<SiftUnPairs>(),
            crate::plan::abi::unnest::MCXT_ALLOC_ZERO,
        )?
        .cast::<SiftUnPairs>();
        p.pipe = pipe;
        p.ncols = ncols;
        p.nel = nel;
        p.eused = eused;
        for (s, &typ) in opt_slice((*pipe).r#type, (ncols + nel) as usize)
            .iter()
            .enumerate()
        {
            let w = sift_gather_width(typ);
            p.out_data[s] =
                mcxt_alloc_aligned(cx, SIFT_UN_BATCH * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0)?.cast();
            p.out_valid[s] = mcxt_alloc(cx, SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
            p.out[s] = (&raw mut p.outv[s]);
        }
        Ok(ptr::from_mut(p).cast())
    })
}
pub unsafe fn un_pairs_emit(
    p: *mut sift_abi::PgNode,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
) {
    unsafe {
        let up = &mut *p.cast::<SiftUnPairs>();
        sift_rs_un_pairs_gather(SiftRsUnPairsGatherArgs {
            ncols: up.ncols,
            nel: up.nel,
            eused: up.eused,
            pipe_types: (*up.pipe).r#type,
            out: up.out.as_ptr(),
            out_valid: up.out_valid.as_ptr(),
            out_data: up.out_data.as_ptr(),
            fact,
            elems,
            pidx: up.pidx.as_ptr(),
            eidx: up.eidx.as_ptr(),
            bs: &mut up.bs,
            m,
        });
        crate::hooks::sift_agg_pipe_run(up.pipe, up.out.as_ptr(), (&raw mut up.bs));
    }
}
#[inline]
fn mark_slot(di: &CSiftUnDeriveIns, on: *mut bool, slot: c_int) {
    let k = slot - di.ncols - di.nel;
    if k >= 0 && k < di.nderive {
        unsafe { opt_slice_mut(on, di.nderive as usize)[k as usize] = true };
    }
}
unsafe fn vars_raising(
    pipe: &CSiftAggPipe,
    di: &CSiftUnDeriveIns,
    e: *const sift_abi::PgNode,
    read: *const *mut sift_abi::PgNode,
) -> Result<c_int, SiftError> {
    let vars = pull_var_clause(e.cast(), PVC_RECURSE_PLACEHOLDERS)?;
    for v in crate::plan::unnest::host::list_ptrs(vars.cast()) {
        let vn = node_inspect(v)?;
        let att = (vn.i32s[1] - 1) as usize;
        let col = unsafe { slot_raising(di, pipe.rslot[att], read) };
        if col >= 0 {
            return Ok(col);
        }
    }
    Ok(-1)
}
unsafe fn first_read(
    pipe: &CSiftAggPipe,
    di: &CSiftUnDeriveIns,
    conds: *const sift_abi::PgList,
    read: *const *mut sift_abi::PgNode,
    col_out: &mut c_int,
) -> Result<u32, SiftError> {
    for (i, e) in crate::plan::unnest::host::list_ptrs(conds.cast()).enumerate() {
        let c = unsafe { vars_raising(pipe, di, e, read)? };
        *col_out = c;
        if c >= 0 {
            return Ok((i + 1) as u32);
        }
    }
    Ok(0)
}
#[repr(C)]
struct PairsRaiseCtx {
    di: *const CSiftUnDeriveIns,
    read: *const *mut c_void,
}
unsafe extern "C" fn pairs_slot_raising_cb(arg: *mut c_void, slot: c_int) -> c_int {
    unsafe {
        let c = &*arg.cast::<PairsRaiseCtx>();
        slot_raising(&*c.di, slot, c.read.cast())
    }
}
pub unsafe fn join_reads(
    pipe: &CSiftAggPipe,
    di: &CSiftUnDeriveIns,
    read: *const *mut sift_abi::PgNode,
    g: &mut CSiftAggPipeGate,
) -> Result<(), SiftError> {
    unsafe {
        let Some(spec) = pipe.spec.as_ref() else {
            return Ok(());
        };
        let Some(x) = spec.ext.as_ref() else {
            return Ok(());
        };
        if x.series.lo > 0 {
            let pair = list_make2(
                list_nth(x.kexpr.cast(), x.series.lo - 1)?,
                list_nth(x.kexpr.cast(), x.series.hi - 1)?,
            )?;
            let col = vars_raising(pipe, di, pair, read)?;
            if col >= 0 {
                throw_errdata(opt_slice(read, di.ncols as usize + 1)[col as usize])?;
            }
        }
        for d in 0..x.ndims as usize {
            let xd = &x.dim[d];
            let mut kc = -1;
            for k in 0..xd.nkeys as usize {
                if kc >= 0 {
                    break;
                }
                kc = if xdim_key_is_col(xd, k) {
                    slot_raising(di, pipe.fslot[d][k], read)
                } else {
                    vars_raising(pipe, di, list_nth(x.kexpr.cast(), xd.kx[k] - 1)?, read)?
                };
            }
            g.key_col[d] = kc + 1;
        }
        for d in -1..x.ndims {
            let conds = if d < 0 {
                x.resid
            } else {
                (x.on[d as usize]).cast()
            };
            let idx = (d + 1) as usize;
            let mut fc = g.first_col[idx];
            g.first[idx] = first_read(pipe, di, conds.cast(), read, &mut fc)?;
            g.first_col[idx] = fc;
        }
        Ok(())
    }
}
pub unsafe fn late_row_gate_inner(
    pipe_ptr: *const CSiftAggPipe,
    di_ptr: *const CSiftUnDeriveIns,
    read: *const *mut sift_abi::PgNode,
    lazy: *const bool,
    on: *mut bool,
    lazy_out: *mut bool,
) -> Result<CSiftAggPipeGate, SiftError> {
    unsafe {
        let (pipe, di) = (&*pipe_ptr, &*di_ptr);
        let spec = &*pipe.spec;
        let x = &*spec.ext;
        let mut raise_req = requests::PipeExec::default();
        raise_req.i32s[0] = 11;
        let raise_fn = raise_req.execute()?.arg0;
        let mut g = CSiftAggPipeGate::zero();
        g.raise = raise_fn.cast_const().cast();
        g.raise_arg = read.cast();
        g.derive_on = on;
        sift_pg_base::guard::opt_slice_mut(on, di.nderive.max(1).max(0) as usize).fill(false);
        let mut conds = list_concat(list_copy(x.kexpr.cast())?, x.resid.cast())?;
        for d in 0..x.ndims as usize {
            conds = list_concat(conds, x.on[d].cast_const().cast())?;
            for k in 0..x.dim[d].nkeys as usize {
                if xdim_key_is_col(&x.dim[d], k) {
                    mark_slot(di, on, pipe.fslot[d][k]);
                }
            }
        }
        let cvars = pull_var_clause(conds.cast(), PVC_RECURSE_PLACEHOLDERS)?;
        for item in crate::plan::unnest::host::list_ptrs(cvars.cast()) {
            let vn = node_inspect(item)?;
            mark_slot(di, on, pipe.rslot[(vn.i32s[1] - 1) as usize]);
        }
        let fvec = spec_fvec(spec);
        let args = opt_slice(pipe.arg_slot, spec_nvec(spec) as usize);
        for i in 0..spec.nfcols {
            let sl = args[(fvec + i) as usize];
            if sl >= 0 {
                mark_slot(di, on, sl);
            }
        }
        sift_rs_un_propagate_derive_on(
            di.ncols,
            di.nel,
            di.nderive,
            opt_slice(di.nin.as_ptr(), di.nderive.max(0) as usize),
            opt_slice(di.r#in.as_ptr(), di.nderive.max(0) as usize),
            opt_slice_mut(on, di.nderive.max(0) as usize),
        );
        join_reads(pipe, di, read, &mut g)?;
        sift_un_derive_clear(di_ptr, read.cast(), on);
        let mut col = -1;
        let jvars = pull_var_clause(x.jexpr.cast(), PVC_RECURSE_PLACEHOLDERS)?;
        for item in crate::plan::unnest::host::list_ptrs(jvars.cast()) {
            let vn = node_inspect(item)?;
            let slot = pipe.rslot[(vn.i32s[1] - 1) as usize];
            let rc = slot_raising(di, slot, read);
            if rc < 0 {
                continue;
            }
            if lazy.is_null() || slot != rc || !opt_slice(lazy, di.ncols as usize)[rc as usize] {
                col = rc;
                break;
            }
            sift_pg_base::guard::write_opt(lazy_out, true);
        }
        for k in 0..spec.nkeys as usize {
            if col >= 0 {
                break;
            }
            col = slot_raising(di, opt_slice(pipe.key_slot, spec.nkeys as usize)[k], read);
        }
        for j in 0..fvec {
            if col >= 0 {
                break;
            }
            if sift_agg_vec_fclause(pipe.spec, j) == 0 && args[j as usize] >= 0 {
                col = slot_raising(di, args[j as usize], read);
            }
        }
        if !pipe.rows.is_null() {
            for c in 0..di.ncols {
                if col >= 0 {
                    break;
                }
                if !opt_slice(read, di.ncols as usize)[c as usize].is_null() {
                    col = c;
                }
            }
        }
        g.groups_col = col;
        g.raise_groups = col >= 0;
        if !g.raise_groups {
            let mut ctx = PairsRaiseCtx {
                di: di_ptr,
                read: read.cast(),
            };
            let mut fr = requests::PipeExec::default();
            fr.i32s[0] = 6;
            fr.arg0 = pipe_ptr as *mut sift_abi::PgNode;
            fr.arg1 = (pairs_slot_raising_cb as *mut u8).cast();
            fr.arg2 = (&raw mut ctx).cast();
            g.filter_col = fr.execute()?.arg0.cast();
        }
        Ok(g)
    }
}
pub unsafe fn un_pairs_pidx(p: *mut sift_abi::PgNode) -> *mut u32 {
    unsafe { (*p.cast::<SiftUnPairs>()).pidx.as_mut_ptr() }
}
pub unsafe fn un_pairs_eidx(p: *mut sift_abi::PgNode) -> *mut u32 {
    unsafe { (*p.cast::<SiftUnPairs>()).eidx.as_mut_ptr() }
}
unsafe fn slot_raising(
    di: &CSiftUnDeriveIns,
    slot: c_int,
    read: *const *mut sift_abi::PgNode,
) -> c_int {
    unsafe {
        sift_rs_un_slot_raising(SiftRsUnSlotRaisingArgs {
            ncols: di.ncols,
            nel: di.nel,
            nderive: di.nderive,
            late_elem_mask: sift_rs_un_late_elem_mask(di.late_elem),
            has_late_elem: !di.late_elem.is_null(),
            nin: di.nin.as_ptr(),
            ins: di.r#in.as_ptr(),
            read_ptrs: read.cast(),
            slot,
        })
    }
}
pub unsafe fn slot_holds(
    e: &CSiftAggXElem,
    di: &CSiftUnDeriveIns,
    on: &[bool],
    slot: c_int,
    below: c_int,
) -> bool {
    unsafe {
        sift_rs_un_slot_holds(
            di.ncols,
            di.nel,
            sift_rs_un_late_elem_mask(e),
            on,
            slot,
            below,
        )
    }
}
pub unsafe fn sift_un_late_row_gate(
    pipe: *const CSiftAggPipe,
    di: *const CSiftUnDeriveIns,
    read: *const *mut sift_abi::PgNode,
    lazy: *const bool,
    on: *mut bool,
    lazy_out: *mut bool,
) -> CSiftAggPipeGate {
    pg_call_ret(CSiftAggPipeGate::zero(), || unsafe {
        late_row_gate_inner(pipe, di, read, lazy, on, lazy_out)
    })
}
