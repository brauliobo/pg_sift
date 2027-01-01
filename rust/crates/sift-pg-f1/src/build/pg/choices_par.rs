//! `SIFT_HOST_TRY`-guarded Format 1 index choices derivation ops, same-layout
//! advisory, `sift_col_index_choices`, `sift_help`, and build peak memory tracking
//! (`host_pg/f1_pg_parallel_build.c` op 0 + `f1_pg_root_hooks.c`).
use crate::abi::pg_req::{ParallelWorker, RootArgument, RootDescriptor, RootFormat, RootOptions, RootRelation};
use crate::leaf::pg;
use crate::seg::SiftColLeafStatsC;
#[cfg(feature = "testing")]
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{LockMode, OpenRel, TableRel};
use sift_pg_base::pg_leaf;
use std::ffi::CString;

use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;

use crate::build::choices::{sift_rs_col_choices_say, sift_rs_col_index_choices, sift_rs_help};
use crate::build::choices_orch::SiftMsgRowC;
use crate::build::pg::spill::colb_scope_say_rollup;

use crate::col::scope::decl::sift_rs_scope_coded;
use crate::col::scope::journal::sift_rs_scope_two_paths;
use crate::col::track::swap::sift_col_ric_origin;
use crate::pagg::opt::sift_cpagg_auto_list;
use crate::root::pg_callbacks::{opt_cstr, pg_notice, rel_meta_info};
use crate::root::rel_cache::leaf_cache_entry;
use crate::root::rel_cache_api::col_gorder_chunks_impl;
use crate::root::rowkey::{row_key_on_impl, row_key_why_impl, sift_col_track_on};
use crate::table::col::api::SiftColDef;
use crate::track::sift_col_track_ctid;
use crate::track::track::sift_rs_col_track_incomplete;
use sift_pg_col::types::sift_flip7_types_is_array;

#[cfg(feature = "testing")]
use sift_pg_col::test::gucs;

fn ch_str_op(
    which: i32,
    index: Option<&HostRel>,
    text: Option<&CStr>,
    arg: Option<&CStr>,
    oid: u32,
) -> Result<CString, SiftError> {
    let text = text.map_or(ptr::null_mut(), |t| t.as_ptr().cast_mut().cast::<c_void>());
    let p0 = index.map_or(text, |i| i.as_ptr().cast());
    let p2 = arg.map_or(ptr::null_mut(), |a| a.as_ptr().cast_mut().cast::<c_void>());
    // SAFETY: the operation reads the relation and the strings, and returns a string of the current context.
    unsafe {
        let r = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: which, p0: p0, p2: p2, u32s_0: oid).try_run()?;
        Ok(sift_pg_base::cstr::cstring_lossy(sift_pg_base::cstr::cstr_bytes(r.p1.cast())))
    }
}

/// An option of the index, empty when it is not set.
pub(crate) fn index_option(index: &HostRel, which: c_int) -> &CStr {
    opt_cstr(index, which).unwrap_or_default()
}

pub(crate) fn col_final_name_impl(index: &HostRel) -> Result<CString, SiftError> {
    let orig = unsafe { sift_col_ric_origin(index.as_ptr()) };
    if orig != 0 { ch_str_op(0, None, None, None, orig) } else { Ok(rel_meta_info(index)?.name.to_owned()) }
}

pub(crate) fn col_index_ref_impl(index: &HostRel) -> Result<CString, SiftError> {
    ch_str_op(1, None, Some(&col_final_name_impl(index)?), None, 0)
}

/// Public C entrypoint `sift_col_final_name`.
pub unsafe extern "C" fn sift_col_final_name(index: *mut HostRel) -> *const c_char {
    let mut out = ptr::null();
    unsafe {
        pg_global::result(|| {
            out = sift_pg_base::pg::pstrdup_bytes_in_checked(
                core::ptr::null_mut(),
                (&col_final_name_impl(&*index)?).to_bytes(),
            )?;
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
            out = sift_pg_base::pg::pstrdup_bytes_in_checked(
                core::ptr::null_mut(),
                (&col_index_ref_impl(&*index)?).to_bytes(),
            )?;
            Ok(())
        });
    }
    out
}

pub(crate) fn sift_cpg_ch_leaf_name(idx: &HostRel, def: &SiftColDef) -> Result<CString, SiftError> {
    let mut r = pg_leaf!(RootFormat; i32s_0: 6, p0: idx.as_ptr(), p2: ptr::from_ref(def).cast_mut());
    // SAFETY: calls `sift_col_leaf_name` via `f1_pg_root_hooks.c` op 2, k=6.
    unsafe {
        r.try_call()?;
        Ok(sift_pg_base::cstr::cstring_lossy(sift_pg_base::cstr::cstr_bytes(r.p1.cast())))
    }
}

pub(crate) fn sift_cpg_ch_chunks(idx: &HostRel, col: c_int, flags: u32, any: bool) -> Result<f64, SiftError> {
    // SAFETY: calls `col_gorder_chunks_impl` directly in Rust.
    unsafe { col_gorder_chunks_impl(idx, col, flags, any) }
}

pub(crate) fn sift_cpg_ch_help_row(
    rsi: Option<PgRef<'_, sift_pg_base::sys::pg::ReturnSetInfo>>,
    cells: [&CStr; 10],
) -> Result<(), SiftError> {
    let mut ptrs = cells.map(CStr::as_ptr);
    let mut r = pg_leaf!(ParallelWorker;i32s_0:1,i32s_1:3,p0:rsi.map_or(ptr::null_mut(),PgRef::as_ptr),p1:ptrs.as_mut_ptr(),i32s_2:ptrs.len() as i32);
    unsafe { r.try_call() }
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
        let nm = col_final_name_impl(index)?;
        let nm = nm.to_str().unwrap_or("");
        let im = rel_meta_info(index)?;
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
            let check_res = (|| -> Result<(), SiftError> {
                let rom = pg_leaf!(RootRelation; p0: o).try_run()?;
                let om = rel_meta_info(&*o.cast())?;
                if om.relam == im.relam && om.indisvalid {
                    let onm = col_final_name_impl(&*o.cast())?;
                    if onm.to_str().unwrap_or("") != nm {
                        let req = sift_pg_base::pg::pg_try_call(|| {
                            sift_pg_base::pg::server::equal(rom.p6.cast(), idx_pred.cast())
                        })?;
                        if req
                            && index_option(&*o.cast(), 2) == index_option(index, 2)
                            && index_option(&*o.cast(), 5) == index_option(index, 5)
                            && index_option(&*o.cast(), 8) == index_option(index, 8)
                            && index_option(&*o.cast(), 11) == index_option(index, 11)
                            && index_option(&*o.cast(), 13) == index_option(index, 13)
                            && index_option(&*o.cast(), 12) == index_option(index, 12)
                        {
                            let mut cols = String::new();
                            for &a in om.indkey {
                                if a <= 0 {
                                    continue;
                                }
                                let mut has = false;
                                for j in 0..im.natts as usize {
                                    if im.indkey[j] == a {
                                        has = true;
                                        break;
                                    }
                                }
                                if has {
                                    let name = crate::col::pg_prim::sift_cpg_get_attname(heap.oid(), a)?;
                                    let qn = ch_str_op(1, None, Some(&name), None, 0)?;
                                    if !cols.is_empty() {
                                        cols.push_str(", ");
                                    }
                                    cols.push_str(qn.to_str().unwrap_or(""));
                                }
                            }
                            if !cols.is_empty() {
                                let o_relname = om.name.to_str().unwrap_or("");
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

            check_res.and(rpc.try_call())?;
            if found_cols.is_some() {
                return Ok(());
            }
        }
        Ok(())
    }
}

pub(crate) fn read_choices_init(index: &HostRel) -> Result<(&[SiftMsgRowC], &[SiftColDef]), SiftError> {
    // SAFETY: the rows are static and the definitions live as long as the open index.
    unsafe {
        let rd = pg_leaf!(RootOptions; i32s_0: 4, p0: index.as_ptr()).try_run()?;
        let rm = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1).try_run()?;
        let (rows, defs): (*const SiftMsgRowC, *const SiftColDef) = (rm.p1.cast(), rd.p1.cast());
        Ok((opt_slice(rows, rm.i32s_3.max(0) as usize), opt_slice(defs, rd.i32s_3.max(0) as usize)))
    }
}
pub(crate) fn invalidate_and_stats(index: &HostRel, leaves: usize) -> Result<Vec<SiftColLeafStatsC>, SiftError> {
    let _ = unsafe { pg::invalidate(index.as_ptr()) };
    let (stats, _, _, _) = leaf_cache_entry(index, None)?;
    // SAFETY: the cache entry has one record for each leaf.
    Ok(unsafe { opt_slice(stats, leaves) }.to_vec())
}
pub(crate) fn array_lengths_names(index: &HostRel) -> Result<String, SiftError> {
    let index_p = index.as_ptr();
    let mut nm = String::new();
    if !unsafe { pg_leaf!(RootOptions; i32s_0: 0, p0: index_p).try_run()? }.b3 {
        return Ok(nm);
    }
    let im = rel_meta_info(index)?;
    for i in 0..im.nkeyatts {
        let rtd = unsafe { pg_leaf!(RootDescriptor; i32s_0: i + 1, p0: index_p).try_run()? };
        if unsafe { sift_flip7_types_is_array(rtd.u32s_0) } {
            if !nm.is_empty() {
                nm.push_str(", ");
            }
            nm.push_str(unsafe { sift_pg_base::guard::cstr_or_empty(rtd.p1.cast()) });
        }
    }
    Ok(nm)
}
pub(crate) fn auto_paths_opt(index: &HostRel) -> Result<Option<CString>, SiftError> {
    let raw = ch_str_op(3, Some(index), None, None, 0)?;
    let is_auto = raw.to_bytes().starts_with(b"auto:");
    is_auto.then(|| ch_str_op(4, Some(index), None, None, 0)).transpose()
}
pub(crate) fn point_tid_options(index: &HostRel) -> (&CStr, &CStr, Option<&CStr>, bool, bool) {
    let opt = index_option(index, 1);
    let (list, al) = sift_cpagg_auto_list(Some(opt));
    let rk = row_key_on_impl(index).then(|| index_option(index, 0)).filter(|rk| !rk.is_empty());
    (opt, list, rk, al, !index_option(index, 5).is_empty())
}
pub(crate) fn order_array_options(index: &HostRel) -> (&CStr, &CStr, bool, bool, bool) {
    let opt = index_option(index, 11);
    let (_, al) = sift_cpagg_auto_list(Some(opt));
    let (grouped, ga) = sift_cpagg_auto_list(Some(index_option(index, 13)));
    (opt, grouped, al, ga, !index_option(index, 12).is_empty())
}
type RowKeyChoice<'a> = (&'a CStr, bool, bool, bool, Option<&'a CStr>);
pub(crate) fn row_key_choice<'a>(heap: Option<&HostRel>, index: &'a HostRel) -> Result<RowKeyChoice<'a>, SiftError> {
    let index_p = index.as_ptr();
    let rk = index_option(index, 0);
    let on = unsafe { sift_col_track_on(index_p) };
    let ctid = on && unsafe { sift_col_track_ctid(index_p) };
    let inc = if on { sift_rs_col_track_incomplete(index)? } else { false };
    let mut why = None;
    if !on
        && let Some(heap) = heap
        && rk.to_bytes() == b"auto"
    {
        let mut pk = 0i16;
        why = row_key_why_impl(heap, index, &mut pk)?;
    }
    Ok((rk, on, ctid, inc, why))
}
pub(crate) fn unindexed_fk_names(heap: &HostRel, index: &HostRel) -> Result<String, SiftError> {
    let im = rel_meta_info(index)?;
    let rfk = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 5, u32s_0: heap.oid()).try_run()? };
    let mut fk = rfk.p1;
    for i in 0..im.natts as usize {
        fk = unsafe {
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_exec::shared::externs::bms_del_member(fk.cast(), i32::from(im.indkey[i]))
            })
        }?
        .cast();
    }
    let mut nm = String::new();
    for an in unsafe { sift_pg_base::pg::ast::bms_iter(fk.cast()) } {
        let ran = unsafe { pg_leaf!(RootFormat; i32s_0: 1, u32s_0: heap.oid(), i32s_2: an, b0: false).try_run()? };
        let qn = ch_str_op(
            1,
            None,
            Some(&unsafe { sift_pg_base::cstr::cstring_lossy(sift_pg_base::cstr::cstr_bytes(ran.p1.cast())) }),
            None,
            0,
        )?;
        if !nm.is_empty() {
            nm.push_str(", ");
        }
        nm.push_str(qn.to_str().unwrap_or(""));
    }
    Ok(nm)
}
pub(crate) fn indexed_att_names(heap: &HostRel, index: &HostRel) -> Result<Vec<CString>, SiftError> {
    let im = rel_meta_info(index)?;
    let mut out = Vec::with_capacity(im.natts as usize);
    for &a in im.indkey {
        if a > 0 {
            let mut ran = pg_leaf!(RootFormat; i32s_0: 1, u32s_0: heap.oid(), i32s_2: i32::from(a), b0: true);
            unsafe {
                ran.try_call()?;
                out.push(sift_pg_base::cstr::cstring_lossy(sift_pg_base::cstr::cstr_bytes(ran.p1.cast())));
            }
        }
    }
    Ok(out)
}
type CapAdd<'a> = &'a mut dyn FnMut(&CStr, CString);
unsafe extern "C" fn caps_add_cb(ctx: *mut c_void, id: *const c_char, val: *const c_char) {
    if ctx.is_null() || id.is_null() {
        return;
    }
    // SAFETY: `run_col_caps` passes its closure, and the leaf passes strings.
    unsafe {
        (*ctx.cast::<CapAdd<'_>>())(
            CStr::from_ptr(id),
            sift_pg_base::cstr::cstring_lossy(sift_pg_base::cstr::cstr_bytes(val)),
        )
    };
}
pub(crate) fn run_col_caps(index: &HostRel, mut add: CapAdd<'_>) -> Result<(), SiftError> {
    let cb = (caps_add_cb as *const ()).cast::<c_void>().cast_mut();
    let ctx = ptr::from_mut(&mut add).cast::<c_void>();
    let _rc = unsafe {
        pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1, p0: index.as_ptr(), p2: cb, p3: ctx, b0: true).try_run()?
    };
    Ok(())
}
pub(crate) fn scope_minor_flags(index: &HostRel) -> Result<(bool, bool, bool), SiftError> {
    let has = !unsafe { pg::scan_scope_specs(index.as_ptr()) }?.is_null();
    let (mut coded, mut two) = (false, false);
    if has {
        coded = unsafe { sift_rs_scope_coded(index) }?;
        if !coded {
            two = sift_rs_scope_two_paths(index)?;
        }
    }
    Ok((has, coded, two))
}
pub(crate) fn scope_layout_info(index: &HostRel) -> Result<(CString, bool, i32), SiftError> {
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
    let qlit = ch_str_op(2, None, Some(&col_index_ref_impl(index)?), None, 0)?;
    let qlit = qlit.to_str().unwrap_or("");
    pg_notice(
        &format!("sift_col index \"{name}\": {head}"),
        Some(detail),
        Some(&format!("Reasons, costs and how to turn each off: SELECT * FROM sift.index_choices({qlit});")),
    )?;
    if say_scope_rollup {
        colb_scope_say_rollup(index)?;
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
pub(crate) fn open_choices_srf(fcinfo: &HostCallInfo) -> Result<(OpenRel, OpenRel<TableRel>, CString), SiftError> {
    let ra = unsafe { pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.as_ptr(), b0: true, b5: true).try_run()? };
    let idx = crate::root::pg_callbacks::col_open_inspect(ra.u32s_0)?;
    let im = rel_meta_info(&idx)?;
    let heap = OpenRel::<TableRel>::open(im.indrelid, LockMode::ACCESS_SHARE)?;
    let qn = ch_str_op(1, None, Some(&im.name.to_owned()), None, 0)?;
    Ok((idx, heap, qn))
}
pub(crate) fn write_choice_row(
    fcinfo: &HostCallInfo,
    row: &SiftMsgRowC,
    val: &CStr,
    cost: Option<&CStr>,
    qname: &CStr,
) -> Result<(), SiftError> {
    let off_s = ch_str_op(5, None, Some(row.off.get()), Some(qname), 0)?;
    let cost = cost.map_or(ptr::null(), CStr::as_ptr);
    let cells: [*const c_char; 9] = [
        row.choice.get().as_ptr(),
        row.kind.get().as_ptr(),
        val.as_ptr(),
        cost,
        row.typical.get().as_ptr(),
        row.why.get().as_ptr(),
        off_s.as_ptr(),
        row.id.get().as_ptr(),
        row.doc.get().as_ptr(),
    ];
    let rf = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 2, p0: fcinfo.as_ptr(), b1: true).try_run()? };
    let _rp = unsafe {
        pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 3, p0: rf.p2, p1: cells.as_ptr().cast_mut(), i32s_2: 9).try_run()?
    };
    Ok(())
}
pub(crate) struct ExplainCall<'a> {
    pub rsi: Option<PgRef<'a, sift_pg_base::sys::pg::ReturnSetInfo>>,
    pub rows: &'a [SiftMsgRowC],
    pub all: bool,
    pub slug: &'a CStr,
}
pub(crate) fn explain_options_srf(fcinfo: &HostCallInfo) -> Result<ExplainCall<'_>, SiftError> {
    // SAFETY: the result set, the rows and the argument live as long as the call.
    unsafe {
        let rarg = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 2, p0: fcinfo.as_ptr()).try_run()?;
        let rsrf = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo.as_ptr(), b5: true).try_run()?;
        let rm = pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1).try_run()?;
        let slug = if rarg.b0 || rarg.p1.is_null() { c"" } else { CStr::from_ptr(rarg.p1.cast()) };
        let rows: *const SiftMsgRowC = rm.p1.cast();
        let rows = opt_slice(rows, rm.i32s_3.max(0) as usize);
        Ok(ExplainCall { rsi: PgRef::from_raw(rsrf.p1.cast()), rows, all: rarg.b0, slug })
    }
}

pub(crate) unsafe fn sift_col_choices_say(index: &HostRel) {
    unsafe {
        pg_global::result(|| sift_rs_col_choices_say(None, index, crate::build::SIFT_CHOICE_CAP));
    }
}

/// Public PG SQL entrypoint `sift_col_index_choices`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_index_choices(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { pg_global::result(|| sift_rs_col_index_choices(&*fcinfo)) };
    // `PG_RETURN_NULL()` sets `fcinfo->isnull = true` and returns 0; materialized SRF ignores return value.
    0
}

/// Public PG SQL entrypoint `sift_help`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_help(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { pg_global::result(|| sift_rs_help(&*fcinfo)) };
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
unsafe fn peak_walk(cx: &sift_abi::HostMemCtx, top: &mut [(CString, usize); 8]) {
    let r = unsafe { pg::memory_context_mem_allocated(cx.as_ptr().cast()) };
    let self_b = r.3 as usize;
    if let Some(i) = top.iter().position(|slot| self_b > slot.1) {
        top[i..].rotate_right(1);
        top[i] = (unsafe { sift_pg_base::cstr::cstring_lossy(sift_pg_base::cstr::cstr_bytes(r.0.cast())) }, self_b);
    }
    let mut k = r.1;
    while !k.is_null() {
        unsafe { peak_walk(sift_pg_base::pg::context(k.cast()), top) };
        let rk = unsafe { pg::memory_context_mem_allocated(k) };
        k = rk.2;
    }
}

#[cfg(feature = "testing")]
pub(crate) fn peak_begin() {
    let r = unsafe { pg::scan_get_current_statement_start_timestamp() };
    let stmt = r.0;
    let now = r.1;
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
        let now = r.1;
        let top_cx = unsafe { sift_pg_base::pg::externs::TopMemoryContext };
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
            let mut top: [(CString, usize); 8] = Default::default();
            unsafe { peak_walk(sift_pg_base::pg::context(top_cx.cast()), &mut top) };
            let mut buf = String::new();
            for (i, (nm, sz)) in top.iter().enumerate() {
                if nm.is_empty() {
                    break;
                }
                if i > 0 {
                    buf.push_str(", ");
                }
                let s = nm.to_str().unwrap_or("");
                buf.push_str(&format!("{s}={}", sz / 1024));
            }
            let kb = now.saturating_sub(base) / 1024;
            let cm = crate::root::pg_callbacks::cstr_of(&format!("sift_col build peak {kb} kB: {buf}"));

            let _ = unsafe { pg::build_log(true, cm.as_ptr().cast()) };
        }
    }
}

pub(crate) use crate::build::pg::par_build::sift_colp_build_impl;
