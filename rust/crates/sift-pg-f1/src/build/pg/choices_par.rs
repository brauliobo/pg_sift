//! `SIFT_HOST_TRY`-guarded Format 1 index choices derivation ops, same-layout
//! advisory, `sift_col_index_choices`, `sift_help`, and build peak memory tracking
//! (`host_pg/f1_pg_parallel_build.c` op 0 + `f1_pg_root_hooks.c`).
use crate::abi::pg_req::{ParallelWorker, RootArgument, RootDescriptor, RootFormat, RootOptions, RootRelation};
use crate::leaf::pg;
#[cfg(feature = "testing")]
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg_leaf;

use sift_abi::{HostCallInfo, HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::build::choices::{sift_rs_col_choices_say, sift_rs_col_index_choices, sift_rs_help};
use crate::build::choices_orch::SiftMsgRowC;
use crate::build::pg::spill::colb_scope_say_rollup;

use crate::col::scope::decl::sift_rs_scope_coded;
use crate::col::scope::journal::sift_rs_scope_two_paths;
use crate::col::track::swap::sift_col_ric_origin;
use crate::keycols::point_auto::sift_rs_col_group_reason;
use crate::pagg::opt::sift_cpagg_auto_list;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, cstr_of, cur_mcxt, opt_str, pg_notice, pstrdup, rel_meta_info, table_open,
};
use crate::root::rel_cache::leaf_cache_entry;
use crate::root::rel_cache_api::col_gorder_chunks_impl;
use crate::root::rowkey::{row_key_on_impl, row_key_why_impl, sift_col_track_on};
use crate::table::am::col_opts::sift_col_paths_auto;
use crate::table::col::api::SiftColDef;
use crate::track::sift_col_track_ctid;
use crate::track::track::sift_rs_col_track_incomplete;
use sift_pg_col::types::sift_flip7_types_is_array;

#[cfg(feature = "testing")]
use sift_pg_col::test::gucs;

unsafe fn ch_str_op(which: i32, p0: *const c_void, p2: *const c_void, u0: u32) -> Result<*const c_char, SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let r = unsafe {
        pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: which, p0: p0.cast_mut(), p2: p2.cast_mut(), u32s_0: u0)
            .try_run()?
    };
    Ok(r.p1.cast())
}

pub(crate) fn col_final_name_impl(index: &HostRel) -> Result<*const c_char, SiftError> {
    let orig = unsafe { sift_col_ric_origin(index.as_ptr()) };
    if orig != 0 {
        unsafe { ch_str_op(0, ptr::null(), ptr::null(), orig) }
    } else {
        Ok(unsafe { rel_meta_info(index.as_ptr())? }.name)
    }
}

pub(crate) fn col_index_ref_impl(index: &HostRel) -> Result<*const c_char, SiftError> {
    let nm = col_final_name_impl(index)?;
    unsafe { ch_str_op(1, nm.cast(), ptr::null(), 0) }
}

/// Public C entrypoint `sift_col_final_name`.
pub unsafe extern "C" fn sift_col_final_name(index: *mut HostRel) -> *const c_char {
    let mut out = ptr::null();
    unsafe {
        pg_global::result(|| {
            out = col_final_name_impl(&*index)?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_col_index_ref`.
pub unsafe extern "C" fn sift_col_index_ref(index: *mut HostRel) -> *const c_char {
    let mut out = ptr::null();
    unsafe {
        pg_global::result(|| {
            out = col_index_ref_impl(&*index)?;
            Ok(())
        });
    }
    out
}

pub(crate) unsafe fn sift_cpg_ch_leaf_name(idx: *mut HostRel, def: *const SiftColDef) -> *const c_char {
    let mut r = pg_leaf!(RootFormat; i32s_0: 6, p0: idx, p2: def.cast_mut());
    // SAFETY: calls `sift_col_leaf_name` via `f1_pg_root_hooks.c` op 2, k=6.
    unsafe {
        let _ = r.try_call();
    };
    r.p1.cast()
}

pub(crate) unsafe fn sift_cpg_ch_chunks(idx: *mut HostRel, col: c_int, flags: u32, any: bool) -> u64 {
    // SAFETY: calls `col_gorder_chunks_impl` directly in Rust.
    unsafe { col_gorder_chunks_impl(idx, col, flags, any) }.map(|v| v as u64).unwrap_or(0)
}

pub(crate) unsafe fn sift_cpg_ch_grp_reason(
    heap: *mut HostRel,
    idx: *mut HostRel,
    col: *const c_char,
) -> *const c_char {
    let mut out = ptr::null();
    let mut eb = SiftErrBuf::default();
    // SAFETY: calls `sift_rs_col_group_reason` directly in Rust.
    let _ = unsafe { crate::guard::run_ffi(&mut eb, || sift_rs_col_group_reason(heap, idx, col, &mut out)) };
    out
}

pub(crate) unsafe fn sift_cpg_ch_help_row(
    rsi: *mut sift_pg_base::sys::pg::ReturnSetInfo,
    cells: *const *const c_char,
    n: c_int,
) {
    let mut r = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 3, p0: rsi, p1: cells.cast_mut(), i32s_2: n);
    // SAFETY: calls `tuplestore_putvalues` via `f1_pg_parallel_build.c` op 0, k=1, m=3.
    let _ = unsafe { r.try_call() };
}

fn same_opt(a: Option<&CStr>, b: Option<&CStr>) -> bool {
    a.map(CStr::to_bytes) == b.map(CStr::to_bytes)
}

fn is_rebuilding(index: &HostRel) -> Result<bool, SiftError> {
    let r1 = unsafe { pg::reindex_is_processing_index(index.as_ptr().cast(), false, core::ptr::null_mut()) }?;
    if r1.0 {
        return Ok(true);
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let r2 = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 4).try_run()? };
    Ok(r2.b0)
}

pub(crate) fn say_same_layout(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `heap` and `index` are valid open relations.
    unsafe {
        let (heap_p, index_p) = (heap.as_ptr(), index.as_ptr());
        if is_rebuilding(index)? {
            return Ok(());
        }
        let nm_c = col_final_name_impl(index)?;
        let nm = sift_pg_base::guard::cstr_or_empty(nm_c);
        let im = rel_meta_info(index_p)?;
        let hm = rel_meta_info(heap_p)?;
        let rim = pg_leaf!(RootRelation; p0: index_p).try_run()?;
        let idx_pred = rim.p6;

        let ril = pg_leaf!(RootFormat; i32s_0: 7, p0: heap_p).try_run()?;
        for oid in sift_pg_base::pg::ast::list_iter_oid(ril.p1.cast()) {
            if oid == im.oid {
                continue;
            }
            let rpo = pg_leaf!(RootFormat; i32s_0: 4, u32s_0: oid).try_run()?;
            let o = rpo.p1;
            let mut found_cols: Option<(String, String)> = None;
            let opt_c = |p: *const c_char| (!p.is_null()).then(|| CStr::from_ptr(p));
            let check_res = (|| -> Result<(), SiftError> {
                let rom = pg_leaf!(RootRelation; p0: o).try_run()?;
                let om = rel_meta_info(o.cast())?;
                if om.relam == im.relam && om.indisvalid {
                    let onm = sift_pg_base::guard::cstr_or_empty(col_final_name_impl(&*o.cast())?);
                    if onm != nm {
                        let req = pg::scan_equal(rom.p6.cast(), idx_pred.cast())?;
                        if req
                            && same_opt(opt_c(opt_str(o.cast(), 2)), opt_c(opt_str(index_p, 2)))
                            && same_opt(opt_c(opt_str(o.cast(), 5)), opt_c(opt_str(index_p, 5)))
                            && same_opt(opt_c(opt_str(o.cast(), 8)), opt_c(opt_str(index_p, 8)))
                            && same_opt(opt_c(opt_str(o.cast(), 11)), opt_c(opt_str(index_p, 11)))
                            && same_opt(opt_c(opt_str(o.cast(), 13)), opt_c(opt_str(index_p, 13)))
                            && same_opt(opt_c(opt_str(o.cast(), 12)), opt_c(opt_str(index_p, 12)))
                        {
                            let mut cols = String::new();
                            for &a in sift_pg_base::guard::opt_slice(om.indkey, om.natts.max(0) as usize) {
                                if a <= 0 {
                                    continue;
                                }
                                let mut has = false;
                                for j in 0..im.natts as usize {
                                    if *im.indkey.add(j) == a {
                                        has = true;
                                        break;
                                    }
                                }
                                if has {
                                    let name = crate::root::pg_callbacks::attribute_name(hm.oid, a)?;
                                    let qn = ch_str_op(1, name, ptr::null_mut(), 0)?;
                                    if !cols.is_empty() {
                                        cols.push_str(", ");
                                    }
                                    cols.push_str(sift_pg_base::guard::cstr_or_empty(qn));
                                }
                            }
                            if !cols.is_empty() {
                                let o_relname = sift_pg_base::guard::cstr_or_empty(om.name);
                                found_cols = Some((cols, o_relname.to_owned()));
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Some((ref cols, ref oname)) = found_cols {
                let _ = pg_notice(
                    &format!(
                        "sift_col index \"{nm}\" stores columns {cols} of index \"{oname}\", which has the same layout"
                    ),
                    None,
                    Some(
                        "One index over the union of their columns is smaller at the same read cost: create it, drop both.",
                    ),
                );
            }
            let mut rpc = pg_leaf!(RootFormat; i32s_0: 17, p0: o);

            let _ = rpc.try_call();

            check_res?;
            if found_cols.is_some() {
                return Ok(());
            }
        }
        Ok(())
    }
}

pub(crate) fn read_choices_init(
    index: &HostRel,
) -> Result<(*mut sift_abi::HostMemCtx, *const SiftMsgRowC, c_int, *const SiftColDef, c_int), SiftError> {
    let rd = unsafe { pg_leaf!(RootOptions; i32s_0: 4, p0: index.as_ptr()).try_run()? };
    let rm = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1).try_run()? };
    Ok((unsafe { cur_mcxt() }, rm.p1.cast(), rm.i32s_3, rd.p1.cast(), rd.i32s_3))
}
pub(crate) fn invalidate_and_stats(index: &HostRel) -> Result<*const crate::seg::SiftColLeafStatsC, SiftError> {
    let _ = unsafe { pg::invalidate(index.as_ptr()) };
    let (ls, _, _, _) = leaf_cache_entry(index.as_ptr(), ptr::null())?;
    Ok(ls)
}
pub(crate) fn array_lengths_names(index: &HostRel) -> Result<*const c_char, SiftError> {
    let index_p = index.as_ptr();
    let ro = unsafe { pg_leaf!(RootOptions; i32s_0: 0, p0: index_p).try_run()? };
    if !ro.b3 {
        return Ok(ptr::null());
    }
    let im = unsafe { rel_meta_info(index_p)? };
    let mut nm = String::new();
    for i in 0..im.nkeyatts {
        let rtd = unsafe { pg_leaf!(RootDescriptor; i32s_0: i + 1, p0: index_p).try_run()? };
        if unsafe { sift_flip7_types_is_array(rtd.u32s_0) } {
            if !nm.is_empty() {
                nm.push_str(", ");
            }
            nm.push_str(unsafe { sift_pg_base::guard::cstr_or_empty(rtd.p1.cast()) });
        }
    }
    if nm.is_empty() {
        return Ok(ptr::null());
    }
    let cnm = cstr_of(&nm);
    Ok(unsafe { pstrdup(cnm.as_ptr())? }.cast_const())
}
pub(crate) fn auto_paths_opt(index: &HostRel) -> Result<Option<*const c_char>, SiftError> {
    let index_p = index.as_ptr();
    let raw = unsafe { ch_str_op(3, index_p.cast(), ptr::null_mut(), 0)? };
    let is_auto = unsafe { sift_col_paths_auto(raw) }
        && !raw.is_null()
        && unsafe { CStr::from_ptr(raw).to_bytes().get(4) == Some(&b':') };
    if is_auto { Ok(Some(unsafe { ch_str_op(4, index_p.cast(), ptr::null_mut(), 0)? })) } else { Ok(None) }
}
pub(crate) fn point_tid_options(index: &HostRel) -> (*const c_char, *const c_char, *const c_char, bool, bool) {
    let index_p = index.as_ptr();
    let opt = unsafe { opt_str(index_p, 1) };
    let mut al = false;
    let list = unsafe { sift_cpagg_auto_list(opt, &mut al) };
    let rk = if row_key_on_impl(index_p) { unsafe { opt_str(index_p, 0) } } else { ptr::null() };
    let kc = unsafe { opt_str(index_p, 5) };
    let has_kc = !kc.is_null() && unsafe { *kc != 0 };
    (opt, list, rk, al, has_kc)
}
pub(crate) fn order_array_options(
    index: &HostRel,
) -> Result<(*const c_char, *const c_char, bool, bool, bool), SiftError> {
    let index_p = index.as_ptr();
    let opt = unsafe { opt_str(index_p, 11) };
    let (mut al, mut ga) = (false, false);
    let _ = unsafe { sift_cpagg_auto_list(opt, &mut al) };
    let grp = unsafe { sift_cpagg_auto_list(opt_str(index_p, 13), &mut ga) };
    let ol = unsafe { opt_str(index_p, 12) };
    let explicit_layout = !ol.is_null() && unsafe { *ol != 0 };
    Ok((opt, unsafe { pstrdup(grp)? }.cast_const(), al, ga, explicit_layout))
}
pub(crate) fn row_key_choice(
    heap: Option<&HostRel>,
    index: &HostRel,
) -> Result<(*const c_char, bool, bool, bool, *const c_char), SiftError> {
    let index_p = index.as_ptr();
    let rk = unsafe { pstrdup(opt_str(index_p, 0))? };
    let on = unsafe { sift_col_track_on(index_p) };
    let ctid = on && unsafe { sift_col_track_ctid(index_p) };
    let mut inc = false;
    if on {
        unsafe { sift_rs_col_track_incomplete(index_p, &mut inc) }?;
    }
    let why = if !on
        && let Some(heap) = heap
        && unsafe { sift_pg_base::cstr::cstr_bytes(rk) } == b"auto"
    {
        let mut pk = 0i16;
        row_key_why_impl(heap.as_ptr(), index_p, &mut pk)?
    } else {
        ptr::null()
    };
    Ok((rk.cast_const(), on, ctid, inc, why))
}
pub(crate) fn unindexed_fk_names(heap: &HostRel, index: &HostRel) -> Result<*const c_char, SiftError> {
    let hm = unsafe { rel_meta_info(heap.as_ptr())? };
    let im = unsafe { rel_meta_info(index.as_ptr())? };
    let rfk = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 5, u32s_0: hm.oid).try_run()? };
    let mut fk = rfk.p1;
    for i in 0..im.natts as usize {
        fk = unsafe { pg::bms_del_member(fk.cast(), i32::from(*im.indkey.add(i))) }?.cast();
    }
    let mut nm = String::new();
    for an in unsafe { sift_pg_base::pg::ast::bms_iter(fk.cast()) } {
        let ran = unsafe { pg_leaf!(RootFormat; i32s_0: 1, u32s_0: hm.oid, i32s_2: an, b0: false).try_run()? };
        let qn = unsafe { ch_str_op(1, ran.p1, ptr::null_mut(), 0)? };
        if !nm.is_empty() {
            nm.push_str(", ");
        }
        nm.push_str(unsafe { sift_pg_base::guard::cstr_or_empty(qn) });
    }
    if nm.is_empty() {
        return Ok(ptr::null());
    }
    let cnm = cstr_of(&nm);
    Ok(unsafe { pstrdup(cnm.as_ptr())? }.cast_const())
}
pub(crate) fn indexed_att_names(heap: &HostRel, index: &HostRel) -> Result<Vec<*const c_char>, SiftError> {
    let hm = unsafe { rel_meta_info(heap.as_ptr())? };
    let im = unsafe { rel_meta_info(index.as_ptr())? };
    let n = im.natts as usize;
    let mut out = Vec::with_capacity(n);
    for &a in unsafe { sift_pg_base::guard::opt_slice(im.indkey, n) } {
        let p = if a > 0 {
            let mut ran = pg_leaf!(RootFormat; i32s_0: 1, u32s_0: hm.oid, i32s_2: i32::from(a), b0: true);
            unsafe { ran.try_call()? };
            ran.p1.cast()
        } else {
            ptr::null()
        };
        out.push(p);
    }
    Ok(out)
}
pub(crate) unsafe fn run_col_caps(index: &HostRel, cb: *mut c_void, ctx: *mut c_void) -> Result<(), SiftError> {
    let _rc = unsafe {
        pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1, p0: index.as_ptr(), p2: cb, p3: ctx, b0: true).try_run()?
    };
    Ok(())
}
pub(crate) fn scope_minor_flags(index: &HostRel) -> Result<(bool, bool, bool), SiftError> {
    let has = !unsafe { pg::scan_scope_specs(index.as_ptr()) }?.is_null();
    let (mut coded, mut two) = (false, false);
    if has {
        unsafe { sift_rs_scope_coded(index, &mut coded) }?;
        if !coded {
            unsafe { sift_rs_scope_two_paths(index, &mut two) }?;
        }
    }
    Ok((has, coded, two))
}
pub(crate) fn scope_layout_info(index: &HostRel) -> Result<(*const c_char, bool, i32), SiftError> {
    let has_scope = !unsafe { pg::scan_scope_specs(index.as_ptr()) }?.is_null();
    let name = col_final_name_impl(index)?;
    let minor = crate::root::am::sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed);
    Ok((name, has_scope, minor))
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn say_final_layout(
    index: &HostRel,
    name: &str,
    head: &str,
    detail: &str,
    mc: &str,
    lib: &str,
    minor: i32,
    cur_minor: i32,
    max_minor: i32,
    scope_minor: i32,
    say_scope_rollup: bool,
    say_auto: bool,
) -> Result<(), SiftError> {
    let iref = col_index_ref_impl(index)?;
    let qlit_c = unsafe { ch_str_op(2, iref.cast(), ptr::null(), 0)? };
    let qlit = unsafe { sift_pg_base::guard::cstr_or_empty(qlit_c) };
    pg_notice(
        &format!("sift_col index \"{name}\": {head}"),
        Some(detail),
        Some(&format!("Reasons, costs and how to turn each off: SELECT * FROM sift.index_choices({qlit});")),
    )?;
    if say_scope_rollup {
        unsafe { colb_scope_say_rollup(index.as_ptr())? };
    }
    if minor >= scope_minor && say_auto {
        pg_notice(
            &format!(
                "sift_col index \"{name}\" has a scope: column format minor {minor}, which a library before {lib} cannot read"
            ),
            None,
            Some("The scope option needs this format: build the index without it for the older library."),
        )?;
    } else if minor > 0 && say_auto {
        pg_notice(
            &format!(
                "sift_col index \"{name}\" is column format minor {minor}, which a library before {lib} cannot read"
            ),
            Some(&format!(
                "The choice {mc} writes it; sift.col_format_minor ({cur_minor}) numbers the formats of 3.x only, up to {max_minor}. sift.index_choices({qlit}) says how to turn each choice off."
            )),
            Some("A superuser can SET sift.col_format_minor = 14 before the build to skip the choices that need it."),
        )?;
    }
    Ok(())
}
pub(crate) fn open_choices_srf(
    fcinfo: &HostCallInfo,
) -> Result<(*mut HostRel, *mut HostRel, *const c_char), SiftError> {
    let ra = unsafe { pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.as_ptr(), b0: true, b5: true).try_run()? };
    let idx = unsafe { crate::root::pg_callbacks::col_open_inspect(ra.u32s_0)? };
    let im = unsafe { rel_meta_info(idx)? };
    let heap = unsafe { table_open(im.indrelid, ACCESS_SHARE_LOCK)? };
    let qn = unsafe { ch_str_op(1, im.name.cast(), ptr::null(), 0)? };
    Ok((idx, heap, qn))
}
pub(crate) unsafe fn write_choice_row(
    fcinfo: &HostCallInfo,
    row: &SiftMsgRowC,
    val: *const c_char,
    cost: *const c_char,
    qname: *const c_char,
) -> Result<(), SiftError> {
    let off_s = unsafe { ch_str_op(5, row.off.cast(), qname.cast(), 0)? };
    let cells: [*const c_char; 9] = [row.choice, row.kind, val, cost, row.typical, row.why, off_s, row.id, row.doc];
    let rf = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 2, p0: fcinfo.as_ptr(), b1: true).try_run()? };
    let _rp = unsafe {
        pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 3, p0: rf.p2, p1: cells.as_ptr().cast_mut(), i32s_2: 9).try_run()?
    };
    Ok(())
}
pub(crate) fn explain_options_srf(
    fcinfo: &HostCallInfo,
) -> Result<(*mut c_void, *const SiftMsgRowC, c_int, bool, *const c_char), SiftError> {
    let rarg = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 2, p0: fcinfo.as_ptr()).try_run()? };
    let rsrf = unsafe { pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.as_ptr(), b5: true).try_run()? };
    let rm = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1).try_run()? };
    let slug = if rarg.b0 { c"".as_ptr() } else { rarg.p1.cast() };
    Ok((rsrf.p1, rm.p1.cast(), rm.i32s_3, rarg.b0, slug))
}

/// Public C entrypoint `sift_col_choices_say`.
pub unsafe fn sift_col_choices_say(heap: *mut HostRel, index: *mut HostRel, kinds: c_int, build: bool) {
    unsafe {
        pg_global::result(|| sift_rs_col_choices_say(heap, index, kinds, build));
    }
}

/// Public PG SQL entrypoint `sift_col_index_choices`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_index_choices(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { pg_global::result(|| sift_rs_col_index_choices(fcinfo)) };
    // `PG_RETURN_NULL()` sets `fcinfo->isnull = true` and returns 0; materialized SRF ignores return value.
    0
}

/// Public PG SQL entrypoint `sift_help`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_help(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { pg_global::result(|| sift_rs_help(fcinfo)) };
    0
}

#[cfg(feature = "testing")]
thread_local! {
    static PEAK_STMT: Cell<i64> = const { Cell::new(0) };
    static PEAK_BASE: Cell<usize> = const { Cell::new(0) };
    static PEAK_MAX: Cell<usize> = const { Cell::new(0) };
    static PEAK_LOGGED: Cell<usize> = const { Cell::new(0) };
}

#[cfg(feature = "testing")]
unsafe fn peak_walk(cx: *mut sift_abi::HostMemCtx, top: &mut [(*const c_char, usize); 8]) {
    let r = unsafe { pg::memory_context_mem_allocated(cx.cast()) };
    let self_b = r.3 as usize;
    let nm: *const c_char = r.0.cast();
    for i in 0..8 {
        if self_b > top[i].1 {
            for j in (i + 1..8).rev() {
                top[j] = top[j - 1];
            }
            top[i] = (nm, self_b);
            break;
        }
    }
    let mut k = r.1;
    while !k.is_null() {
        unsafe { peak_walk(k.cast(), top) };
        let rk = unsafe { pg::memory_context_mem_allocated(k) };
        k = rk.2;
    }
}

#[cfg(feature = "testing")]
pub(crate) fn peak_begin() {
    let r = unsafe { pg::scan_get_current_statement_start_timestamp() };
    let stmt = r.0;
    let now = r.2 as usize;
    let same = PEAK_STMT.with(|s| {
        if s.get() == stmt {
            true
        } else {
            s.set(stmt);
            false
        }
    });
    if same {
        return;
    }
    PEAK_BASE.with(|c| c.set(now));
    PEAK_MAX.with(|c| c.set(now));
    PEAK_LOGGED.with(|c| c.set(now));
    crate::build::SIFT_TEST_COL_BUILD_PEAK_KB.store(0, Ordering::Relaxed);
    crate::build::SIFT_TEST_COL_SPILL_BYTES.store(0, Ordering::Relaxed);
    crate::build::SIFT_TEST_COL_SPILL_ROWS.store(0, Ordering::Relaxed);
    crate::build::sift_test_col_open_stats[0].store(0, Ordering::Relaxed);
    gucs::SIFT_TEST_COL_SPOOL_USED_ROWS.store(0, Ordering::Relaxed);
    gucs::SIFT_TEST_COL_SPOOL_EST_BYTES.store(0, Ordering::Relaxed);
    gucs::SIFT_TEST_COL_SPOOL_RANGES.store(0, Ordering::Relaxed);
}

/// Public C/Rust helper `sift_colb_peak_note`.
pub unsafe fn sift_colb_peak_note() {
    #[cfg(feature = "testing")]
    {
        let r = unsafe { pg::scan_get_current_statement_start_timestamp() };
        let now = r.2 as usize;
        let top_cx = r.1;
        let max_prev = PEAK_MAX.with(Cell::get);
        if now <= max_prev {
            return;
        }
        PEAK_MAX.with(|c| c.set(now));
        let base = PEAK_BASE.with(Cell::get);
        crate::build::SIFT_TEST_COL_BUILD_PEAK_KB.store(((now.saturating_sub(base)) / 1024) as i32, Ordering::Relaxed);
        if crate::build::SIFT_TEST_COL_BUILD_PEAK_LOG.load(Ordering::Relaxed)
            && now > PEAK_LOGGED.with(Cell::get) + 1024 * 1024
        {
            PEAK_LOGGED.with(|c| c.set(now));
            let mut top = [(ptr::null(), 0usize); 8];
            unsafe { peak_walk(top_cx.cast(), &mut top) };
            let mut buf = String::new();
            for (i, &(nm, sz)) in top.iter().enumerate() {
                if nm.is_null() {
                    break;
                }
                if i > 0 {
                    buf.push_str(", ");
                }
                let s = unsafe { sift_pg_base::guard::cstr_or_empty(nm) };
                buf.push_str(&format!("{s}={}", sz / 1024));
            }
            let cm = cstr_of(&format!("sift_col build peak {} kB: {buf}", now.saturating_sub(base) / 1024));

            let _ = unsafe { pg::build_log(true, cm.as_ptr().cast()) };
        }
    }
}

pub(crate) use crate::build::pg::par_build::sift_colp_build_impl;
