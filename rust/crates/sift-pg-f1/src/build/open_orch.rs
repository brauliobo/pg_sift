use crate::bm25::SiftSegEntry;
use crate::build::ranges::{
    SiftRsColbRangesIsolateArgs, sift_rs_colb_range_of_key, sift_rs_colb_ranges_isolate,
};
use crate::build::run::{sift_rs_colb_budget, sift_rs_colb_compact_pick, sift_rs_colb_open_victim};
use crate::build::{ColRangesC, SIFT_BUILD_SOURCE_HEAP, sift_col_build_source};
use crate::col::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_mem_alloc, sift_cpg_mcxt_mem_alloc_rec,
    sift_cpg_mcxt_switch, sift_cpg_mem_assert, sift_cpg_palloc, sift_cpg_store_imm_extents,
    sift_cpg_store_new_gen, sift_cpg_strinfo_init, sift_cpg_wt_release,
};
use crate::common::host_out;
use crate::consts::{SIFT_ROWFILE_BLOCK_MAX, SIFT_ROWFILE_BLOCK_MIN, SIFT_ROWS_MEMORY};
use crate::core::SiftColBatchC;
use crate::core::batch::{SiftColRowC, sift_cbatch_create, sift_cbatch_release};
use crate::core::batch_copy::{sift_cbatch_row, sift_cbatch_row_free, sift_rs_cbatch_add_ver};
use crate::core::order_bound::sift_colk_unit_rows;
use crate::leaf::helpers::create_context;
use crate::maint::merge::orch::{BeginColwGenArgs, begin_colw_gen};
use crate::order::merge::{SiftRsColkMergeArgs, sift_rs_colk_merge};
use crate::order::streams::sift_rs_colk_streams;
use crate::order::{SiftRsColkWriteArgs, sift_rs_colk_write};
use crate::pagg::types::SiftCPaggSpecC;
use crate::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use crate::root::am::sift_col_format_minor;
use crate::root::rowfile::{
    sift_rs_rowfile_create, sift_rs_rowfile_get, sift_rs_rowfile_put, sift_rs_rowfile_seal,
};
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl};
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::types::{ColSegWriter, sift_colw_full, sift_colw_set_index_rows};
use crate::seg_write::{sift_rs_colw_set_arrival, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::col::{
    SIFT_COLD_SHAPE, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_VARLENA,
};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::extent::SiftExtent;
const SIFT_BLKSZ: u64 = 8192;
#[cfg(feature = "testing")]
fn open_mut(which: c_int) -> bool {
    crate::build::SIFT_TEST_COL_OPEN_MUTANT.load(Ordering::Relaxed) == which
}
#[cfg(not(feature = "testing"))]
fn open_mut(_which: c_int) -> bool {
    false
}
fn col_def_value_lanes(def: &SiftColDef) -> c_int {
    let shape = (def.flags & SIFT_COLD_SHAPE) != 0;
    let arrlen_head = def.col_type == SIFT_COLT_VARLENA && def.lanes == 3 && !shape;
    if arrlen_head || shape || def.lanes < 2 {
        1
    } else {
        c_int::from(def.lanes)
    }
}
use crate::order::crun_key;
pub fn sift_rs_colb_key_of(def: &SiftColDef, v: &SiftColValueC) -> i64 {
    let (d, vr) = (def, v);
    if d.store == SIFT_COLS_INT {
        vr.v as i64
    } else {
        crun_key(d, f8_key(f64::from_bits(vr.v as u64)))
    }
}
pub(crate) unsafe fn sift_rs_colb_range_of_val(g: &ColRangesC, v: *const SiftColValueC) -> c_int {
    unsafe {
        let (gr, vr) = (&*g, &*v);
        if vr.isnull || vr.overflow {
            gr.n - 1
        } else {
            let k = sift_rs_colb_key_of(&*gr.def.cast::<SiftColDef>(), &*v);
            sift_rs_colb_range_of_key(g, k)
        }
    }
}
pub(crate) unsafe fn sift_rs_colb_range_of_row(
    g: *const ColRangesC,
    batch: *const SiftColBatchC,
    r: u32,
) -> c_int {
    unsafe {
        let gr = &*g;
        let kv = &*(*batch).col.add(gr.leaf as usize);
        let bit = |p: *const u64| -> bool {
            !p.is_null() && ((*p.add((r >> 6) as usize)) >> (r & 63)) & 1 != 0
        };
        if bit(kv.nulls) || bit(kv.ovf) {
            gr.n - 1
        } else {
            let (d, k) = (&*gr.def.cast::<SiftColDef>(), *kv.key.add(r as usize));
            sift_rs_colb_range_of_key(&*g, crun_key(d, k))
        }
    }
}
pub unsafe fn sift_rs_colb_key_leaf(
    sc: *const SiftColSchema,
    cut: *const c_int,
    ncut: c_int,
) -> c_int {
    unsafe {
        if ncut <= 0 || sc.is_null() || cut.is_null() {
            return -1;
        }
        let l = *cut;
        let def = &*(*sc).cols.add(l as usize);
        if def.parent >= 0
            || (def.store != SIFT_COLS_INT
                && def.store != SIFT_COLS_F4
                && def.store != SIFT_COLS_F8)
            || col_def_value_lanes(def) > 1
        {
            return -1;
        }
        l
    }
}
pub unsafe fn sift_rs_colb_spill_leaf_of(
    sc: *const SiftColSchema,
    cut: *const c_int,
    ncut: c_int,
    nblocks: u64,
    total_rows: u64,
    budget: usize,
) -> c_int {
    #[cfg(feature = "testing")]
    if crate::build::SIFT_TEST_COL_BUILD_RUNS_OVERLAP.load(Ordering::Relaxed) {
        return -1;
    }
    if total_rows == 0 || nblocks.saturating_mul(SIFT_BLKSZ) < (budget as u64) / 2 {
        return -1;
    }
    unsafe { sift_rs_colb_key_leaf(sc, cut, ncut) }
}
pub fn sift_rs_colb_open_allowed(shared: bool, scope_leaf: c_int, has_btree: bool) -> bool {
    if shared
        || scope_leaf >= 0
        || has_btree
        || sift_col_build_source.load(Ordering::Relaxed) == SIFT_BUILD_SOURCE_HEAP
    {
        return false;
    }
    #[cfg(feature = "testing")]
    {
        crate::build::SIFT_TEST_COL_OPEN.load(Ordering::Relaxed) >= 0
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}
pub fn sift_rs_colb_open_forced() -> bool {
    #[cfg(feature = "testing")]
    {
        crate::build::SIFT_TEST_COL_OPEN.load(Ordering::Relaxed) == 1
    }
    #[cfg(not(feature = "testing"))]
    {
        false
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct BuildWriterEnvC {
    pub index: *mut HostRel,
    pub wt: *mut c_void,
    pub cxt: *mut HostMemCtx,
    pub schema: *const SiftColSchema,
    pub policy: *const c_void,
    pub pagg: *const SiftCPaggSpecC,
    pub fill: *mut c_void,
    pub cut: *const c_int,
    pub ncut: c_int,
    pub shared_or_meta: bool,
    pub total_rows: u64,
    pub aim: u32,
    pub budget: usize,
    pub unit_base: *mut u32,
    pub segs: *mut *mut SiftSegEntry,
    pub lvl: *mut u8,
    pub nsegs: *mut c_int,
    pub segcap: *mut c_int,
    pub segs_fixed: bool,
    pub maxruns: c_int,
    pub peak_cb: Option<unsafe extern "C" fn()>,
    pub room_cb:
        unsafe extern "C" fn(ctx: *mut c_void, n: c_int, err: *mut SiftErrBuf) -> SiftStatus,
    pub room_ctx: *mut c_void,
}
unsafe fn next_gen(env: &BuildWriterEnvC) -> Result<u64, SiftError> {
    unsafe {
        if env.shared_or_meta || !env.lvl.is_null() {
            host_out(0u64, |output, err| {
                sift_cpg_store_new_gen(env.index, output, err)
            })
        } else {
            Ok((*env.nsegs) as u64 + 1)
        }
    }
}
unsafe fn open_writer(
    env: &BuildWriterEnvC,
    parent: *mut HostMemCtx,
    budget: usize,
    keyed: bool,
    format: c_int,
) -> Result<(*mut ColSegWriter, *mut HostMemCtx), SiftError> {
    unsafe {
        let wcxt = create_context(parent, c"sift_col build segment", false)?;
        let seg_gen = next_gen(env)?;
        let w = begin_colw_gen(BeginColwGenArgs {
            wt: env.wt,
            seg_gen,
            schema: env.schema,
            policy: env.policy,
            fmt: format,
            cx: wcxt,
            budget,
            fill: env.fill,
        })?;
        sift_colw_set_index_rows(w, env.total_rows);
        sift_rs_colw_set_preagg(w, env.pagg)?;
        if keyed {
            sift_rs_colw_set_keyed(w, env.aim, env.cut, env.ncut)?;
        }
        Ok((w, wcxt))
    }
}
unsafe fn finish_writer(
    env: &BuildWriterEnvC,
    w: *mut ColSegWriter,
    wcxt: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!((env.room_cb)(env.room_ctx, 1))?;
        if let Some(cb) = env.peak_cb {
            cb();
        }
        let idx = *env.nsegs;
        let dst = (*env.segs).add(idx as usize);
        sift_rs_colw_finish(w, dst)?;
        *env.nsegs = idx + 1;
        if let Some(cb) = env.peak_cb {
            cb();
        }
        host_mcxt_delete(wcxt)
    }
}
pub(crate) fn sift_rs_colb_make_room(env: &BuildWriterEnvC) -> Result<(), SiftError> {
    let e = &*env;
    make_room_inner(e)
}
fn make_room_inner(env: &BuildWriterEnvC) -> Result<(), SiftError> {
    unsafe {
        while (*env.nsegs) + 1 >= env.maxruns {
            let mut pick = [0i32; 32];
            let mut level: c_int = 0;
            let cur_nsegs = *env.nsegs;
            let n = sift_rs_colb_compact_pick(
                *env.segs,
                env.lvl,
                cur_nsegs,
                env.maxruns,
                env.budget,
                pick.as_mut_ptr(),
                &mut level,
            ) as usize;
            let cx = create_context(env.cxt, c"sift_col build merge", false)?;
            let old = sift_cpg_mcxt_switch(cx);
            let mut in_ents =
                [core::mem::MaybeUninit::new(<SiftSegEntry as FromZeros>::new_zeroed()); 32];
            let mut segs = [ptr::null_mut::<SiftColSegmentC>(); 32];
            let mut stream = [false; 32];
            let mut rel_ext: Vec<SiftExtent> = Vec::new();
            let mut neu = SiftSegEntry::default();
            let mut opened = 0usize;
            let step = (|| -> Result<(), SiftError> {
                for i in 0..n {
                    let ent = *(*env.segs).add(pick[i] as usize);
                    in_ents[i].write(ent);
                    let sp = cseg_open_impl(env.index, in_ents[i].as_ptr(), cx)?;
                    segs[i] = sp;
                    opened = i + 1;
                    let mut next: c_int = 0;
                    let exts = host_out(ptr::null_mut(), |output, err| {
                        sift_cpg_store_imm_extents(
                            env.index,
                            in_ents[i].as_ptr(),
                            &mut next,
                            output,
                            err,
                        )
                    })?;
                    if next > 0 {
                        rel_ext.extend_from_slice(core::slice::from_raw_parts(exts, next as usize));
                    }
                }
                let fmt = sift_col_format_minor.load(Ordering::Relaxed);
                let seg_gen = next_gen(env)?;
                let w = begin_colw_gen(BeginColwGenArgs {
                    wt: env.wt,
                    seg_gen,
                    schema: env.schema,
                    policy: env.policy,
                    fmt,
                    cx,
                    budget: env.budget,
                    fill: env.fill,
                })?;
                sift_rs_colw_set_preagg(w, env.pagg)?;
                sift_colw_set_index_rows(w, env.total_rows);
                sift_rs_colw_set_keyed(w, env.aim, env.cut, env.ncut)?;
                sift_rs_colk_streams(
                    stream.as_mut_ptr(),
                    segs.as_ptr(),
                    n as i32,
                    env.cut,
                    env.ncut,
                    cx,
                    &mut false,
                )?;
                let mut written = 0i32;
                let urows = sift_colk_unit_rows(env.aim);
                sift_rs_colk_merge(SiftRsColkMergeArgs {
                    w,
                    ent: in_ents[0].as_ptr(),
                    seg: segs.as_ptr(),
                    n: n as i32,
                    freeze: ptr::null(),
                    freeze_arg: ptr::null_mut(),
                    schema: env.schema,
                    leaf: env.cut,
                    nleaf: env.ncut,
                    unit_rows: urows,
                    memory_kb: (env.budget / 1024) as u64,
                    cx,
                    _cutfn: ptr::null(),
                    cutarg: ptr::null_mut(),
                    slice: 0,
                    nslices: 1,
                    unit_base: 0,
                    stream: stream.as_ptr(),
                    win: ptr::null(),
                    sorted: ptr::null_mut(),
                    inputs: ptr::null_mut(),
                    out: &mut written,
                })?;
                sift_rs_colw_finish(w, &raw mut neu)?;
                Ok(())
            })();
            sift_cpg_mcxt_switch(old);
            let mut close_err = Ok(());
            for s in segs.iter().take(opened) {
                let r = cseg_close_impl(*s);
                if close_err.is_ok() {
                    close_err = r;
                }
            }
            if step.is_ok() && close_err.is_ok() {
                sift_pg_base::host_result!(sift_cpg_wt_release(
                    env.wt,
                    rel_ext.as_ptr(),
                    rel_ext.len() as i32
                ))?;
                let (mut keep, mut j) = (0usize, 0usize);
                for i in 0..(cur_nsegs as usize) {
                    if j < n && pick[j] as usize == i {
                        j += 1;
                    } else {
                        *(*env.segs).add(keep) = *(*env.segs).add(i);
                        *env.lvl.add(keep) = *env.lvl.add(i);
                        keep += 1;
                    }
                }
                *(*env.segs).add(keep) = neu;
                *env.lvl.add(keep) = (level + 1) as u8;
                *env.nsegs = (keep + 1) as i32;
            }
            let del = host_mcxt_delete(cx);
            step?;
            close_err?;
            del?;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct ColOpenRs {
    g: ColRangesC,
    unit_rows: u32,
    #[cfg(feature = "testing")]
    raw_unit: usize,
    #[cfg(feature = "testing")]
    packed_unit: usize,
    #[cfg(feature = "testing")]
    mem: usize,
    cap: usize,
    wbudget: usize,
    total: usize,
    peak: usize,
    wpeak: usize,
    upeak: usize,
    xpeak: usize,
    block: usize,
    scratch: StringInfoDataC,
    row: SiftColRowC,
    pk: Vec<*mut c_void>,
    nrows: Vec<u32>,
    cx: Vec<*mut HostMemCtx>,
    bytes: Vec<usize>,
    pcx: *mut HostMemCtx,
    ucx: *mut HostMemCtx,
    xcx: *mut HostMemCtx,
    wcxt: *mut HostMemCtx,
    w: *mut ColSegWriter,
    #[cfg(feature = "testing")]
    nsingle: c_int,
    rows: u64,
    units: u64,
    evictions: u64,
}
pub(crate) struct SiftRsColbOpenPlanArgs<'a0> {
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) sc: *const SiftColSchema,
    pub(crate) budget: usize,
    pub(crate) entries: u64,
    pub(crate) ksample: *const i64,
    pub(crate) nksample: u32,
    pub(crate) leaf: c_int,
    pub(crate) unit_rows: u32,
    pub(crate) raw_unit: f64,
    pub(crate) packed_unit: f64,
    pub(crate) nranges: c_int,
    pub(crate) out: &'a0 mut *mut ColOpenRs,
}
pub(crate) unsafe fn sift_rs_colb_open_plan(
    SiftRsColbOpenPlanArgs {
        cxt,
        sc,
        budget,
        entries,
        ksample,
        nksample,
        leaf,
        unit_rows,
        raw_unit,
        packed_unit,
        nranges,
        out,
    }: SiftRsColbOpenPlanArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        *out = ptr::null_mut();
        if ksample.is_null() || entries == 0 {
            return Ok(());
        }
        let (mem, raw_u, pk_u) = (budget, raw_unit as usize, packed_unit as usize);
        let cap = mem / 4;
        #[cfg(feature = "testing")]
        let cap = {
            let okb = crate::build::SIFT_TEST_COL_OPEN_KB.load(Ordering::Relaxed);
            if okb > 0 { (okb as usize) * 1024 } else { cap }
        };
        let max_single = ((cap as f64) / (1.75 * (pk_u as f64))).max(1.0) as i32;
        #[cfg(feature = "testing")]
        let max_single = {
            let os = crate::build::SIFT_TEST_COL_OPEN_SINGLE.load(Ordering::Relaxed);
            if os >= 0 { os } else { max_single }
        };
        let mut g = ColRangesC {
            n: 0,
            leaf: 0,
            def: ptr::null(),
            bound: ptr::null_mut(),
            single: ptr::null_mut(),
        };
        let mut nsingle: c_int = 0;
        let def_ptr = ((*sc).cols.add(leaf as usize)).cast();
        (sift_rs_colb_ranges_isolate(SiftRsColbRangesIsolateArgs {
            cx: cxt,
            g: &mut g,
            leaf,
            def: def_ptr,
            nr: nranges,
            entries,
            ksample: opt_slice(ksample, nksample as usize),
            nksample,
            heavy_rows: u64::from(unit_rows) * 8,
            max_single: max_single / 2,
            out_nsingle: &mut nsingle,
        }))?;
        if (mem / 4) < 4 * raw_u {
            return Ok(());
        }
        let gn = g.n.max(0) as usize;
        let (mut ucx, mut xcx) = (ptr::null_mut(), ptr::null_mut());
        let pcx = host_out(ptr::null_mut(), |pcx, eb| {
            sift_cpg_mcxt_create(cxt, c"sift_col build open units".as_ptr(), true, pcx, eb)
        })?;
        (host_result!(sift_cpg_mcxt_create(
            cxt,
            c"sift_col build unit cut".as_ptr(),
            false,
            &mut ucx
        )))?;
        (host_result!(sift_cpg_mcxt_create(
            cxt,
            c"sift_col build open unit decoded".as_ptr(),
            true,
            &mut xcx
        )))?;
        let mut scratch = StringInfoDataC {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
        };
        let old = sift_cpg_mcxt_switch(cxt);
        let si_res = host_result!(sift_cpg_strinfo_init((&raw mut scratch).cast()));
        sift_cpg_mcxt_switch(old);
        si_res?;
        let ncols = (*sc).ncols.max(0) as usize;
        let mut relem = ptr::null_mut();
        let rval = host_out(ptr::null_mut(), |rval, eb| {
            sift_cpg_palloc(cxt, ncols * size_of::<SiftColValueC>(), false, rval, eb)
        })?;
        (host_result!(sift_cpg_palloc(
            cxt,
            (ncols + 1) * size_of::<*mut SiftColValueC>(),
            true,
            &mut relem
        )))?;
        let block = (cap / (gn.max(1) * 2)).clamp(SIFT_ROWFILE_BLOCK_MIN, SIFT_ROWFILE_BLOCK_MAX);
        let o = Box::new(ColOpenRs {
            g,
            unit_rows,
            #[cfg(feature = "testing")]
            raw_unit: raw_u,
            #[cfg(feature = "testing")]
            packed_unit: pk_u,
            #[cfg(feature = "testing")]
            mem,
            cap,
            wbudget: mem / 2,
            total: 0,
            peak: 0,
            wpeak: 0,
            upeak: 0,
            xpeak: 0,
            block,
            scratch,
            row: SiftColRowC {
                tid: sift_abi::ffi::CItemPointerData {
                    bi_hi: 0,
                    bi_lo: 0,
                    ip_posid: 0,
                },
                ncols: ncols as i32,
                val: rval.cast(),
                elem: relem.cast(),
            },
            pk: vec![ptr::null_mut(); gn],
            nrows: vec![0; gn],
            cx: vec![ptr::null_mut(); gn],
            bytes: vec![0; gn],
            pcx,
            ucx,
            xcx,
            wcxt: ptr::null_mut(),
            w: ptr::null_mut(),
            #[cfg(feature = "testing")]
            nsingle,
            rows: 0,
            units: 0,
            evictions: 0,
        });
        *out = Box::into_raw(o);
        Ok(())
    }
}
fn open_append(env: &BuildWriterEnvC, o: &mut ColOpenRs, i: usize) -> Result<(), SiftError> {
    unsafe {
        sift_rs_rowfile_seal(o.pk[i])?;
        let cur = sift_cpg_mcxt_mem_alloc(o.cx[i]);
        o.total = o.total.wrapping_add(cur).wrapping_sub(o.bytes[i]);
        o.bytes[i] = cur;
        if o.w.is_null() {
            let fmt = sift_col_format_minor.load(Ordering::Relaxed);
            let (w, wcxt) = open_writer(env, env.cxt, o.wbudget, true, fmt)?;
            sift_rs_colw_set_arrival(w)?;
            o.w = w;
            o.wcxt = wcxt;
        }
        let x = sift_cbatch_create(o.xcx, env.schema);
        (*x).keyed = true;
        (*x).unsorted = true;
        let old = sift_cpg_mcxt_switch(o.xcx);
        let (mut xmin, mut cmin, mut got) = (0u32, 0u32, false);
        let fill_res = (|| -> Result<(), SiftError> {
            loop {
                sift_rs_rowfile_get(o.pk[i], &mut o.row, &mut xmin, &mut cmin, &mut got)?;
                if !got {
                    break;
                }
                host_result!(sift_rs_cbatch_add_ver(x, &o.row, 0, 0))?;
            }
            Ok(())
        })();
        sift_cpg_mcxt_switch(old);
        fill_res?;
        o.units += 1;
        let old2 = sift_cpg_mcxt_switch(o.wcxt);
        let urows = o.unit_rows.max(o.nrows[i]);
        let write_res = (|| -> Result<(), SiftError> {
            let mut written = 0i32;
            let x_arr = [x];
            let passes = 1 + usize::from(open_mut(3));
            for _ in 0..passes {
                let ub = *env.unit_base;
                sift_rs_colk_write(SiftRsColkWriteArgs {
                    w: o.w,
                    in_batches: x_arr.as_ptr(),
                    nin: 1,
                    schema: env.schema,
                    leaf: env.cut,
                    nleaf: env.ncut,
                    unit_rows: urows,
                    cx: o.ucx,
                    unit_base: ub,
                    out: &mut written,
                })?;
                *env.unit_base = (*env.unit_base).wrapping_add(written as u32);
            }
            Ok(())
        })();
        sift_cpg_mcxt_switch(old2);
        write_res?;
        o.wpeak = o.wpeak.max(sift_cpg_mcxt_mem_alloc_rec(o.wcxt, true));
        o.upeak = o.upeak.max(sift_cpg_mcxt_mem_alloc_rec(o.ucx, true));
        o.xpeak = o.xpeak.max(sift_cpg_mcxt_mem_alloc_rec(o.xcx, true));
        host_mcxt_reset(o.ucx)?;
        host_mcxt_reset(o.xcx)?;
        if let Some(cb) = env.peak_cb {
            cb();
        }
        host_mcxt_delete(o.cx[i])?;
        o.total = o.total.wrapping_sub(o.bytes[i]);
        o.bytes[i] = 0;
        o.pk[i] = ptr::null_mut();
        o.cx[i] = ptr::null_mut();
        o.nrows[i] = 0;
        if sift_colw_full(o.w) {
            finish_writer(env, o.w, o.wcxt)?;
            *env.lvl.add((*env.nsegs - 1) as usize) = 0;
            o.w = ptr::null_mut();
            make_room_inner(env)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn open_take_inner(
    env: &BuildWriterEnvC,
    o: &mut ColOpenRs,
    row: *const SiftColRowC,
) -> Result<(), SiftError> {
    unsafe {
        let mut i =
            (sift_rs_colb_range_of_val(&o.g, (*row).val.add(o.g.leaf as usize))).max(0) as usize;
        if open_mut(1) && (o.rows & 1) != 0 {
            i = 0;
            while !(*o.g.single.add(i)) {
                i += 1;
            }
        }
        let b1 = sift_rs_colb_budget(1);
        if o.cx[i].is_null() {
            let cxi = create_context(o.pcx, c"sift_col build open unit", true)?;
            o.cx[i] = cxi;
            o.nrows[i] = 0;
            let old = sift_cpg_mcxt_switch(cxi);
            let mut rf = ptr::null_mut();
            let cr = sift_rs_rowfile_create(
                env.schema,
                &mut o.scratch,
                SIFT_ROWS_MEMORY,
                o.block,
                false,
                &mut rf,
            );
            sift_cpg_mcxt_switch(old);
            cr?;
            o.pk[i] = rf;
        }
        let old = sift_cpg_mcxt_switch(o.cx[i]);
        let pr = sift_rs_rowfile_put(o.pk[i], row, 0, 0);
        sift_cpg_mcxt_switch(old);
        pr?;
        o.nrows[i] += 1;
        let now = sift_cpg_mcxt_mem_alloc(o.cx[i]);
        o.total = o.total.wrapping_add(now).wrapping_sub(o.bytes[i]);
        o.bytes[i] = now;
        o.peak = o.peak.max(o.total);
        o.rows += 1;
        if o.nrows[i] >= o.unit_rows {
            open_append(env, o, i)?;
        }
        let lim = if open_mut(4) { 8 * o.cap } else { o.cap };
        while o.total > lim {
            o.evictions += 1;
            let vic = sift_rs_colb_open_victim(
                o.cx.as_ptr().cast(),
                opt_slice(o.bytes.as_ptr(), o.g.n.max(0) as usize),
                o.g.n,
            ) as usize;
            open_append(env, o, vic)?;
        }
        host_result!(sift_cpg_mem_assert(c"col_build_open".as_ptr(), o.pcx, b1))?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_colb_open_take_held(
    env: &BuildWriterEnvC,
    o: *mut ColOpenRs,
    batches: *const *mut SiftColBatchC,
    nbatches: c_int,
    heldcxt: *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        let (e, or) = (&*env, &mut *o);
        let mut row = SiftColRowC::default();
        let row_p = &raw mut row;
        let step = (|| -> Result<(), SiftError> {
            for &ba in opt_slice(batches, nbatches.max(0) as usize) {
                let nr = (*ba).nrows;
                for r in 0..nr {
                    sift_cbatch_row(ba, r, row_p);
                    open_take_inner(e, or, row_p)?;
                }
                sift_cbatch_release(ba);
            }
            Ok(())
        })();
        sift_cbatch_row_free(row_p);
        step?;
        host_mcxt_reset(heldcxt)
    }
}
pub(crate) unsafe fn sift_rs_colb_open_finish(
    env: &BuildWriterEnvC,
    o: *mut ColOpenRs,
) -> Result<(), SiftError> {
    unsafe {
        let e = &*env;
        let mut ob = Box::from_raw(o);
        for i in 0..(ob.g.n.max(0) as usize) {
            if !ob.cx[i].is_null() {
                if ob.nrows[i] == 0 || open_mut(2) {
                    host_mcxt_delete(ob.cx[i])?;
                    ob.cx[i] = ptr::null_mut();
                } else {
                    open_append(e, &mut ob, i)?;
                }
            }
        }
        if !ob.w.is_null() {
            finish_writer(e, ob.w, ob.wcxt)?;
            *e.lvl.add((*e.nsegs - 1) as usize) = 0;
        }
        #[cfg(feature = "testing")]
        {
            let s = format!(
                "ranges={} single={} rows={} units={} evictions={} raw_kb={} pk_kb={} mem_kb={} peak_kb={} w_kb={} u_kb={} x_kb={}",
                ob.g.n,
                ob.nsingle,
                ob.rows,
                ob.units,
                ob.evictions,
                ob.raw_unit / 1024,
                ob.packed_unit / 1024,
                ob.mem / 1024,
                ob.peak / 1024,
                ob.wpeak / 1024,
                ob.upeak / 1024,
                ob.xpeak / 1024,
            );
            let dst = &crate::build::sift_test_col_open_stats;
            let bytes = s.as_bytes();
            let n = bytes.len().min(dst.len() - 1);
            for (k, &b) in bytes[..n].iter().enumerate() {
                dst[k].store(b, Ordering::Relaxed);
            }
            dst[n].store(0, Ordering::Relaxed);
        }
        host_mcxt_delete(ob.pcx)?;
        host_mcxt_delete(ob.ucx)?;
        host_mcxt_delete(ob.xcx)
    }
}
