//! Rust orchestration for Format 1 index build open units, spill planning, run compaction,
//! page flush, scope segment gathering, and from-index write-buffer conversion
//! (eliminating non-shim C logic from `f1_pg_build.c`, `f1_pg_build_ext.c`, `f1_pg_build_btree.c`).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::col::{
    SIFT_COLD_SHAPE, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_VARLENA,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::am_table_ffi::f1_gorder::StringInfoDataC;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{SiftColRowC, sift_cbatch_create, sift_cbatch_release};
use crate::flip2_f1::batch_copy::{sift_cbatch_row, sift_cbatch_row_free, sift_rs_cbatch_add_ver};
use crate::flip2_f1::order_bound::sift_colk_unit_rows;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip7_core_root::extent::SiftExtent;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_mcxt_create, sift_cpg_mcxt_mem_alloc, sift_cpg_mcxt_mem_alloc_rec,
    sift_cpg_mcxt_switch, sift_cpg_mem_assert, sift_cpg_palloc, sift_cpg_store_imm_extents,
    sift_cpg_store_new_gen, sift_cpg_strinfo_init, sift_cpg_wt_release, sift_host_pg_mcxt_delete,
    sift_host_pg_mcxt_reset,
};
use crate::r3_f1_bm_ffi::build::ranges::{sift_rs_colb_range_of_key, sift_rs_colb_ranges_isolate};
use crate::r3_f1_bm_ffi::build::run::{
    sift_rs_colb_budget, sift_rs_colb_compact_pick, sift_rs_colb_open_victim,
};
use crate::r3_f1_bm_ffi::build::{ColRangesC, SIFT_BUILD_SOURCE_HEAP, sift_col_build_source};
use crate::r3_f1_bm_ffi::maint::merge_orch::begin_colw_gen;
use crate::r3_f1_bm_ffi::order::merge::sift_rs_colk_merge;
use crate::r3_f1_bm_ffi::order::sift_rs_colk_write;
use crate::r3_f1_bm_ffi::order::streams::sift_rs_colk_streams;
use crate::r3_f1_bm_ffi::root::am::sift_col_format_minor;
use crate::r3_f1_bm_ffi::root::rowfile_driver_ffi::{
    sift_rs_rowfile_create, sift_rs_rowfile_get, sift_rs_rowfile_put, sift_rs_rowfile_seal,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::r3_f1_bm_ffi::seg_write::finish::sift_rs_colw_finish;
use crate::r3_f1_bm_ffi::seg_write::types::{
    ColSegWriter, sift_colw_full, sift_colw_set_index_rows,
};
use crate::r3_f1_bm_ffi::seg_write::{
    sift_rs_colw_set_arrival, sift_rs_colw_set_keyed, sift_rs_colw_set_preagg,
};

const SIFT_ROWFILE_BLOCK_MIN: usize = 1024;
const SIFT_ROWFILE_BLOCK_MAX: usize = 32768;
const SIFT_ROWS_MEMORY: c_int = 2;
const SIFT_BLKSZ: u64 = 8192;

#[cfg(feature = "testing")]
fn open_mut(which: c_int) -> bool {
    crate::r3_f1_bm_ffi::build::sift_test_col_open_mutant.load(Ordering::Relaxed) == which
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

#[inline]
fn crun_key(def: &SiftColDef, raw: i64) -> i64 {
    if def.store == SIFT_COLS_INT {
        raw
    } else {
        (raw as u64 ^ (1u64 << 63)) as i64
    }
}

/// Computes the key-cut integer key of a `SiftColValue`.
///
/// # Safety
/// `def` and `v` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_key_of(
    def: *const SiftColDef,
    v: *const SiftColValueC,
) -> i64 {
    let (d, vr) = unsafe { (&*def, &*v) };
    if d.store == SIFT_COLS_INT {
        vr.v as i64
    } else {
        crun_key(d, f8_key(f64::from_bits(vr.v as u64)))
    }
}

/// Returns the range index of a `SiftColValue` in `g`.
///
/// # Safety
/// `g` and `v` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_range_of_val(
    g: *const ColRangesC,
    v: *const SiftColValueC,
) -> c_int {
    let (gr, vr) = unsafe { (&*g, &*v) };
    if vr.isnull || vr.overflow {
        gr.n - 1
    } else {
        let k = unsafe { sift_rs_colb_key_of(gr.def.cast(), v) };
        unsafe { sift_rs_colb_range_of_key(g, k) }
    }
}

/// Returns the range index of row `r` of `batch` in `g`.
///
/// # Safety
/// `g` and `batch` must be valid pointers with `r < batch.nrows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_range_of_row(
    g: *const ColRangesC,
    batch: *const SiftColBatchC,
    r: u32,
) -> c_int {
    let gr = unsafe { &*g };
    let kv = unsafe { &*(*batch).col.add(gr.leaf as usize) };
    let bit = |p: *const u64| -> bool {
        !p.is_null() && unsafe { ((*p.add((r >> 6) as usize)) >> (r & 63)) & 1 != 0 }
    };
    if bit(kv.nulls) || bit(kv.ovf) {
        gr.n - 1
    } else {
        let d = unsafe { &*gr.def.cast::<SiftColDef>() };
        let k = unsafe { *kv.key.add(r as usize) };
        unsafe { sift_rs_colb_range_of_key(g, crun_key(d, k)) }
    }
}

/// Returns the first key-cut leaf id if eligible for spill/ranges, or `-1`.
///
/// # Safety
/// `sc` and `cut[..ncut]` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_key_leaf(
    sc: *const SiftColSchema,
    cut: *const c_int,
    ncut: c_int,
) -> c_int {
    if ncut <= 0 || sc.is_null() || cut.is_null() {
        return -1;
    }
    let l = unsafe { *cut };
    let def = unsafe { &*(*sc).cols.add(l as usize) };
    if def.parent >= 0
        || (def.store != SIFT_COLS_INT && def.store != SIFT_COLS_F4 && def.store != SIFT_COLS_F8)
        || col_def_value_lanes(def) > 1
    {
        return -1;
    }
    l
}

/// Returns the spill leaf id if ranges are wanted and the table is large enough, else `-1`.
///
/// # Safety
/// `sc` and `cut[..ncut]` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_spill_leaf_of(
    sc: *const SiftColSchema,
    cut: *const c_int,
    ncut: c_int,
    nblocks: u64,
    total_rows: u64,
    budget: usize,
) -> c_int {
    #[cfg(feature = "testing")]
    if crate::r3_f1_bm_ffi::build::sift_test_col_build_runs_overlap.load(Ordering::Relaxed) {
        return -1;
    }
    if total_rows == 0 || nblocks.saturating_mul(SIFT_BLKSZ) < (budget as u64) / 2 {
        return -1;
    }
    unsafe { sift_rs_colb_key_leaf(sc, cut, ncut) }
}

/// Whether open-units mode is allowed for this build.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_colb_open_allowed(
    shared: bool,
    scope_leaf: c_int,
    has_btree: bool,
) -> bool {
    if shared
        || scope_leaf >= 0
        || has_btree
        || sift_col_build_source.load(Ordering::Relaxed) == SIFT_BUILD_SOURCE_HEAP
    {
        return false;
    }
    #[cfg(feature = "testing")]
    {
        crate::r3_f1_bm_ffi::build::sift_test_col_open.load(Ordering::Relaxed) >= 0
    }
    #[cfg(not(feature = "testing"))]
    {
        true
    }
}

/// Whether open-units mode is forced by testing GUC.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_colb_open_forced() -> bool {
    #[cfg(feature = "testing")]
    {
        crate::r3_f1_bm_ffi::build::sift_test_col_open.load(Ordering::Relaxed) == 1
    }
    #[cfg(not(feature = "testing"))]
    {
        false
    }
}

/// Flat context passed from C `ColBuild` into Rust build orchestration.
#[repr(C)]
#[derive(Debug)]
pub struct BuildWriterEnvC {
    pub index: *mut c_void,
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
    if env.shared_or_meta || !env.lvl.is_null() {
        let mut g = 0u64;
        host_try(|eb| unsafe { sift_cpg_store_new_gen(env.index, &mut g, eb) })?;
        Ok(g)
    } else {
        Ok(unsafe { *env.nsegs } as u64 + 1)
    }
}

unsafe fn open_writer(
    env: &BuildWriterEnvC,
    parent: *mut HostMemCtx,
    budget: usize,
    keyed: bool,
    format: c_int,
) -> Result<(*mut ColSegWriter, *mut HostMemCtx), SiftError> {
    let mut wcxt = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_cpg_mcxt_create(
            parent,
            c"sift_col build segment".as_ptr(),
            false,
            &mut wcxt,
            eb,
        )
    })?;
    let seg_gen = unsafe { next_gen(env)? };
    let w = begin_colw_gen(
        env.wt, seg_gen, env.schema, env.policy, format, wcxt, budget, env.fill,
    )?;
    unsafe { sift_colw_set_index_rows(w, env.total_rows) };
    host_try(|eb| unsafe { sift_rs_colw_set_preagg(w, env.pagg, eb) })?;
    if keyed {
        host_try(|eb| unsafe { sift_rs_colw_set_keyed(w, env.aim, env.cut, env.ncut, eb) })?;
    }
    Ok((w, wcxt))
}

unsafe fn finish_writer(
    env: &BuildWriterEnvC,
    w: *mut ColSegWriter,
    wcxt: *mut HostMemCtx,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { (env.room_cb)(env.room_ctx, 1, eb) })?;
    if let Some(cb) = env.peak_cb {
        unsafe { cb() };
    }
    let idx = unsafe { *env.nsegs };
    let dst = unsafe { (*env.segs).add(idx as usize) };
    host_try(|eb| unsafe { sift_rs_colw_finish(w, dst, eb) })?;
    unsafe { *env.nsegs = idx + 1 };
    if let Some(cb) = env.peak_cb {
        unsafe { cb() };
    }
    host_try(|eb| unsafe { sift_host_pg_mcxt_delete(wcxt, eb) })?;
    Ok(())
}

/// Rust implementation of `colb_make_room` (hierarchical run compaction during key-cut builds).
///
/// # Safety
/// `env` and all pointers inside it must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_make_room(
    env: *const BuildWriterEnvC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let e = unsafe { &*env };
        unsafe { make_room_inner(e) }
    })
}

unsafe fn make_room_inner(env: &BuildWriterEnvC) -> Result<(), SiftError> {
    while unsafe { *env.nsegs } + 1 >= env.maxruns {
        let mut pick = [0i32; 32];
        let mut level: c_int = 0;
        let cur_nsegs = unsafe { *env.nsegs };
        let n = unsafe {
            sift_rs_colb_compact_pick(
                *env.segs,
                env.lvl,
                cur_nsegs,
                env.maxruns,
                env.budget,
                pick.as_mut_ptr(),
                &mut level,
            )
        } as usize;
        let mut cx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(
                env.cxt,
                c"sift_col build merge".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        })?;
        let old = unsafe { sift_cpg_mcxt_switch(cx) };
        let mut in_ents = [MaybeUninit::<SiftSegEntry>::zeroed(); 32];
        let mut segs = [ptr::null_mut::<SiftColSegmentC>(); 32];
        let mut stream = [false; 32];
        let mut rel_ext: Vec<SiftExtent> = Vec::new();
        let mut neu = MaybeUninit::<SiftSegEntry>::zeroed();
        let mut opened = 0usize;
        let step = (|| -> Result<(), SiftError> {
            for i in 0..n {
                let ent = unsafe { *(*env.segs).add(pick[i] as usize) };
                in_ents[i].write(ent);
                let mut sp = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_rs_cseg_open(env.index, in_ents[i].as_ptr(), cx, &mut sp, eb)
                })?;
                segs[i] = sp;
                opened = i + 1;
                let mut next: c_int = 0;
                let mut exts = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_cpg_store_imm_extents(
                        env.index,
                        in_ents[i].as_ptr(),
                        &mut next,
                        &mut exts,
                        eb,
                    )
                })?;
                if next > 0 {
                    rel_ext.extend_from_slice(unsafe {
                        core::slice::from_raw_parts(exts, next as usize)
                    });
                }
            }
            let fmt = sift_col_format_minor.load(Ordering::Relaxed);
            let seg_gen = unsafe { next_gen(env)? };
            let w = begin_colw_gen(
                env.wt, seg_gen, env.schema, env.policy, fmt, cx, env.budget, env.fill,
            )?;
            host_try(|eb| unsafe { sift_rs_colw_set_preagg(w, env.pagg, eb) })?;
            unsafe { sift_colw_set_index_rows(w, env.total_rows) };
            host_try(|eb| unsafe { sift_rs_colw_set_keyed(w, env.aim, env.cut, env.ncut, eb) })?;
            let mut ok_s = false;
            host_try(|eb| unsafe {
                sift_rs_colk_streams(
                    stream.as_mut_ptr(),
                    segs.as_ptr(),
                    n as c_int,
                    env.cut,
                    env.ncut,
                    cx,
                    &mut ok_s,
                    eb,
                )
            })?;
            let mut written = 0i32;
            let urows = sift_colk_unit_rows(env.aim);
            host_try(|eb| unsafe {
                sift_rs_colk_merge(
                    w.cast(),
                    in_ents[0].as_ptr(),
                    segs.as_ptr(),
                    n as c_int,
                    ptr::null(),
                    ptr::null_mut(),
                    env.schema,
                    env.cut,
                    env.ncut,
                    urows,
                    (env.budget / 1024) as u64,
                    cx,
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                    1,
                    0,
                    stream.as_ptr(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut written,
                    eb,
                )
            })?;
            host_try(|eb| unsafe { sift_rs_colw_finish(w, neu.as_mut_ptr(), eb) })?;
            Ok(())
        })();
        unsafe { sift_cpg_mcxt_switch(old) };
        let mut close_err = Ok(());
        for s in segs.iter().take(opened) {
            let r = host_try(|eb| unsafe { sift_rs_cseg_close(*s, eb) });
            if close_err.is_ok() {
                close_err = r;
            }
        }
        if step.is_ok() && close_err.is_ok() {
            host_try(|eb| unsafe {
                sift_cpg_wt_release(env.wt, rel_ext.as_ptr(), rel_ext.len() as c_int, eb)
            })?;
            let mut keep = 0usize;
            let mut j = 0usize;
            for i in 0..(cur_nsegs as usize) {
                if j < n && pick[j] as usize == i {
                    j += 1;
                } else {
                    unsafe {
                        *(*env.segs).add(keep) = *(*env.segs).add(i);
                        *env.lvl.add(keep) = *env.lvl.add(i);
                    }
                    keep += 1;
                }
            }
            unsafe {
                *(*env.segs).add(keep) = neu.assume_init();
                *env.lvl.add(keep) = (level + 1) as u8;
                *env.nsegs = (keep + 1) as c_int;
            }
        }
        let del = host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx, eb) });
        step?;
        close_err?;
        del?;
    }
    Ok(())
}

/// Opaque Rust state for Format 1 open-unit build (`ColOpen`).
#[derive(Debug)]
#[allow(dead_code)]
pub struct ColOpenRs {
    g: ColRangesC,
    unit_rows: u32,
    raw_unit: usize,
    packed_unit: usize,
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
    nsingle: c_int,
    rows: u64,
    units: u64,
    evictions: u64,
}

/// Plans an open-unit build (`colb_open_plan`), returning null if infeasible.
///
/// # Safety
/// `cxt`, `sc`, `ksample[..nksample]`, `out`, and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colb_open_plan(
    cxt: *mut HostMemCtx,
    sc: *const SiftColSchema,
    budget: usize,
    entries: u64,
    ksample: *const i64,
    nksample: u32,
    leaf: c_int,
    unit_rows: u32,
    raw_unit: f64,
    packed_unit: f64,
    nranges: c_int,
    out: *mut *mut ColOpenRs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { *out = ptr::null_mut() };
        if ksample.is_null() || entries == 0 {
            return Ok(());
        }
        let mem = budget;
        let raw_u = raw_unit as usize;
        let pk_u = packed_unit as usize;
        #[allow(unused_mut)]
        let mut cap = mem / 4;
        #[cfg(feature = "testing")]
        {
            let okb = crate::r3_f1_bm_ffi::build::sift_test_col_open_kb.load(Ordering::Relaxed);
            if okb > 0 {
                cap = (okb as usize) * 1024;
            }
        }
        #[allow(unused_mut)]
        let mut max_single = ((cap as f64) / (1.75 * (pk_u as f64))).max(1.0) as c_int;
        #[cfg(feature = "testing")]
        {
            let os = crate::r3_f1_bm_ffi::build::sift_test_col_open_single.load(Ordering::Relaxed);
            if os >= 0 {
                max_single = os;
            }
        }
        let mut g = ColRangesC {
            n: 0,
            leaf: 0,
            def: ptr::null(),
            bound: ptr::null_mut(),
            single: ptr::null_mut(),
        };
        let mut nsingle: c_int = 0;
        let def_ptr = unsafe { (*sc).cols.add(leaf as usize) }.cast();
        host_try(|eb| unsafe {
            sift_rs_colb_ranges_isolate(
                cxt,
                &mut g,
                leaf,
                def_ptr,
                nranges,
                entries,
                ksample,
                nksample,
                u64::from(unit_rows) * 8,
                max_single / 2,
                &mut nsingle,
                eb,
            )
        })?;
        if (mem / 4) < 4 * raw_u {
            return Ok(());
        }
        let gn = g.n.max(0) as usize;
        let mut pcx = ptr::null_mut();
        let mut ucx = ptr::null_mut();
        let mut xcx = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(
                cxt,
                c"sift_col build open units".as_ptr(),
                true,
                &mut pcx,
                eb,
            )
        })?;
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(
                cxt,
                c"sift_col build unit cut".as_ptr(),
                false,
                &mut ucx,
                eb,
            )
        })?;
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(
                cxt,
                c"sift_col build open unit decoded".as_ptr(),
                true,
                &mut xcx,
                eb,
            )
        })?;
        let mut scratch = StringInfoDataC {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
        };
        let old = unsafe { sift_cpg_mcxt_switch(cxt) };
        let si_res = host_try(|eb| unsafe { sift_cpg_strinfo_init((&raw mut scratch).cast(), eb) });
        unsafe { sift_cpg_mcxt_switch(old) };
        si_res?;
        let ncols = unsafe { (*sc).ncols.max(0) as usize };
        let mut rval = ptr::null_mut();
        let mut relem = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_palloc(
                cxt,
                ncols * size_of::<SiftColValueC>(),
                false,
                &mut rval,
                eb,
            )
        })?;
        host_try(|eb| unsafe {
            sift_cpg_palloc(
                cxt,
                (ncols + 1) * size_of::<*mut SiftColValueC>(),
                true,
                &mut relem,
                eb,
            )
        })?;
        let block = (cap / (gn.max(1) * 2)).clamp(SIFT_ROWFILE_BLOCK_MIN, SIFT_ROWFILE_BLOCK_MAX);
        let o = Box::new(ColOpenRs {
            g,
            unit_rows,
            raw_unit: raw_u,
            packed_unit: pk_u,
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
                ncols: ncols as c_int,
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
            nsingle,
            rows: 0,
            units: 0,
            evictions: 0,
        });
        unsafe { *out = Box::into_raw(o) };
        Ok(())
    })
}

unsafe fn open_append(env: &BuildWriterEnvC, o: &mut ColOpenRs, i: usize) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_rs_rowfile_seal(o.pk[i], eb) })?;
    let cur = unsafe { sift_cpg_mcxt_mem_alloc(o.cx[i]) };
    o.total = o.total.wrapping_add(cur).wrapping_sub(o.bytes[i]);
    o.bytes[i] = cur;
    if o.w.is_null() {
        let fmt = sift_col_format_minor.load(Ordering::Relaxed);
        let (w, wcxt) = unsafe { open_writer(env, env.cxt, o.wbudget, true, fmt)? };
        host_try(|eb| unsafe { sift_rs_colw_set_arrival(w, eb) })?;
        o.w = w;
        o.wcxt = wcxt;
    }
    let x = unsafe { sift_cbatch_create(o.xcx, env.schema) };
    unsafe {
        (*x).keyed = true;
        (*x).unsorted = true;
    }
    let old = unsafe { sift_cpg_mcxt_switch(o.xcx) };
    let mut xmin = 0u32;
    let mut cmin = 0u32;
    let mut got = false;
    let fill_res = (|| -> Result<(), SiftError> {
        loop {
            host_try(|eb| unsafe {
                sift_rs_rowfile_get(o.pk[i], &mut o.row, &mut xmin, &mut cmin, &mut got, eb)
            })?;
            if !got {
                break;
            }
            host_try(|eb| unsafe { sift_rs_cbatch_add_ver(x, &o.row, 0, 0, eb) })?;
        }
        Ok(())
    })();
    unsafe { sift_cpg_mcxt_switch(old) };
    fill_res?;
    o.units += 1;
    let old2 = unsafe { sift_cpg_mcxt_switch(o.wcxt) };
    let urows = o.unit_rows.max(o.nrows[i]);
    let write_res = (|| -> Result<(), SiftError> {
        let mut written = 0i32;
        let x_arr = [x];
        let passes = 1 + usize::from(open_mut(3));
        for _ in 0..passes {
            let ub = unsafe { *env.unit_base };
            host_try(|eb| unsafe {
                sift_rs_colk_write(
                    o.w.cast(),
                    x_arr.as_ptr(),
                    1,
                    env.schema,
                    env.cut,
                    env.ncut,
                    urows,
                    o.ucx,
                    ub,
                    &mut written,
                    eb,
                )
            })?;
            unsafe { *env.unit_base = (*env.unit_base).wrapping_add(written as u32) };
        }
        Ok(())
    })();
    unsafe { sift_cpg_mcxt_switch(old2) };
    write_res?;
    o.wpeak = o
        .wpeak
        .max(unsafe { sift_cpg_mcxt_mem_alloc_rec(o.wcxt, true) });
    o.upeak = o
        .upeak
        .max(unsafe { sift_cpg_mcxt_mem_alloc_rec(o.ucx, true) });
    o.xpeak = o
        .xpeak
        .max(unsafe { sift_cpg_mcxt_mem_alloc_rec(o.xcx, true) });
    host_try(|eb| unsafe { sift_host_pg_mcxt_reset(o.ucx, eb) })?;
    host_try(|eb| unsafe { sift_host_pg_mcxt_reset(o.xcx, eb) })?;
    if let Some(cb) = env.peak_cb {
        unsafe { cb() };
    }
    host_try(|eb| unsafe { sift_host_pg_mcxt_delete(o.cx[i], eb) })?;
    o.total = o.total.wrapping_sub(o.bytes[i]);
    o.bytes[i] = 0;
    o.pk[i] = ptr::null_mut();
    o.cx[i] = ptr::null_mut();
    o.nrows[i] = 0;
    if unsafe { sift_colw_full(o.w) } {
        unsafe { finish_writer(env, o.w, o.wcxt)? };
        unsafe { *env.lvl.add((*env.nsegs - 1) as usize) = 0 };
        o.w = ptr::null_mut();
        unsafe { make_room_inner(env)? };
    }
    Ok(())
}

pub(crate) unsafe fn open_take_inner(
    env: &BuildWriterEnvC,
    o: &mut ColOpenRs,
    row: *const SiftColRowC,
) -> Result<(), SiftError> {
    let mut i = unsafe { sift_rs_colb_range_of_val(&o.g, (*row).val.add(o.g.leaf as usize)) }.max(0)
        as usize;
    if open_mut(1) && (o.rows & 1) != 0 {
        i = 0;
        while !unsafe { *o.g.single.add(i) } {
            i += 1;
        }
    }
    let b1 = unsafe { sift_rs_colb_budget(1) };
    if o.cx[i].is_null() {
        let mut cxi = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(
                o.pcx,
                c"sift_col build open unit".as_ptr(),
                true,
                &mut cxi,
                eb,
            )
        })?;
        o.cx[i] = cxi;
        o.nrows[i] = 0;
        let old = unsafe { sift_cpg_mcxt_switch(cxi) };
        let mut rf = ptr::null_mut();
        let cr = host_try(|eb| unsafe {
            sift_rs_rowfile_create(
                env.schema,
                &mut o.scratch,
                SIFT_ROWS_MEMORY,
                o.block,
                false,
                &mut rf,
                eb,
            )
        });
        unsafe { sift_cpg_mcxt_switch(old) };
        cr?;
        o.pk[i] = rf;
    }
    let old = unsafe { sift_cpg_mcxt_switch(o.cx[i]) };
    let pr = host_try(|eb| unsafe { sift_rs_rowfile_put(o.pk[i], row, 0, 0, eb) });
    unsafe { sift_cpg_mcxt_switch(old) };
    pr?;
    o.nrows[i] += 1;
    let now = unsafe { sift_cpg_mcxt_mem_alloc(o.cx[i]) };
    o.total = o.total.wrapping_add(now).wrapping_sub(o.bytes[i]);
    o.bytes[i] = now;
    o.peak = o.peak.max(o.total);
    o.rows += 1;
    if o.nrows[i] >= o.unit_rows {
        unsafe { open_append(env, o, i)? };
    }
    let lim = if open_mut(4) { 8 * o.cap } else { o.cap };
    while o.total > lim {
        o.evictions += 1;
        let vic = unsafe { sift_rs_colb_open_victim(o.cx.as_ptr().cast(), o.bytes.as_ptr(), o.g.n) }
            as usize;
        unsafe { open_append(env, o, vic)? };
    }
    host_try(|eb| unsafe { sift_cpg_mem_assert(c"col_build_open".as_ptr(), o.pcx, b1, eb) })?;
    Ok(())
}

/// Rust implementation of `colb_open_take`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_open_take(
    env: *const BuildWriterEnvC,
    o: *mut ColOpenRs,
    row: *const SiftColRowC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, { unsafe { open_take_inner(&*env, &mut *o, row) } })
}

/// Rust implementation of `colb_open_take_held`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_open_take_held(
    env: *const BuildWriterEnvC,
    o: *mut ColOpenRs,
    batches: *const *mut SiftColBatchC,
    nbatches: c_int,
    heldcxt: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (e, or) = unsafe { (&*env, &mut *o) };
        let mut row = MaybeUninit::<SiftColRowC>::zeroed();
        let row_p = row.as_mut_ptr();
        let step = (|| -> Result<(), SiftError> {
            for b in 0..(nbatches.max(0) as usize) {
                let ba = unsafe { *batches.add(b) };
                let nr = unsafe { (*ba).nrows };
                for r in 0..nr {
                    unsafe { sift_cbatch_row(ba, r, row_p) };
                    unsafe { open_take_inner(e, or, row_p)? };
                }
                unsafe { sift_cbatch_release(ba) };
            }
            Ok(())
        })();
        unsafe { sift_cbatch_row_free(row_p) };
        step?;
        host_try(|eb| unsafe { sift_host_pg_mcxt_reset(heldcxt, eb) })?;
        Ok(())
    })
}

/// Rust implementation of `colb_open_finish`.
///
/// # Safety
/// All pointers must be valid; `o` is consumed and freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_open_finish(
    env: *const BuildWriterEnvC,
    o: *mut ColOpenRs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let e = unsafe { &*env };
        let mut ob = unsafe { Box::from_raw(o) };
        for i in 0..(ob.g.n.max(0) as usize) {
            if !ob.cx[i].is_null() {
                if ob.nrows[i] == 0 || open_mut(2) {
                    host_try(|eb| unsafe { sift_host_pg_mcxt_delete(ob.cx[i], eb) })?;
                    ob.cx[i] = ptr::null_mut();
                } else {
                    unsafe { open_append(e, &mut ob, i)? };
                }
            }
        }
        if !ob.w.is_null() {
            unsafe { finish_writer(e, ob.w, ob.wcxt)? };
            unsafe { *e.lvl.add((*e.nsegs - 1) as usize) = 0 };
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
            let dst = &crate::r3_f1_bm_ffi::build::sift_test_col_open_stats;
            let bytes = s.as_bytes();
            let n = bytes.len().min(dst.len() - 1);
            for (k, &b) in bytes[..n].iter().enumerate() {
                dst[k].store(b, Ordering::Relaxed);
            }
            dst[n].store(0, Ordering::Relaxed);
        }
        host_try(|eb| unsafe { sift_host_pg_mcxt_delete(ob.pcx, eb) })?;
        host_try(|eb| unsafe { sift_host_pg_mcxt_delete(ob.ucx, eb) })?;
        host_try(|eb| unsafe { sift_host_pg_mcxt_delete(ob.xcx, eb) })?;
        Ok(())
    })
}
