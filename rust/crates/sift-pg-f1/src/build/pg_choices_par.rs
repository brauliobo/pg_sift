//! `SIFT_HOST_TRY`-guarded Format 1 index choices derivation ops, same-layout
//! advisory, `sift_col_index_choices`, `sift_help`, and build peak memory tracking
//! (`src/host_pg/f1_pg_parallel_build.c` op 0 + `f1_pg_root_hooks.c`).

use crate::abi::pg_req::{
    ParallelWorker, RootArgument, RootDescriptor, RootFormat, RootOpen, RootOptions, RootRelation,
};
use crate::leaf::pg;
#[cfg(feature = "testing")]
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::{HostCallInfo, HostRel, SiftErrBuf};
use sift_host::SiftError;

use crate::build::choices::{sift_rs_col_choices_say, sift_rs_col_index_choices, sift_rs_help};
use crate::build::choices_orch::SiftMsgRowC;
use crate::build::pg_build_spill::colb_scope_say_rollup;

use crate::col::scope::decl::sift_rs_scope_coded;
use crate::col::scope::journal::sift_rs_scope_two_paths;
use crate::col::track::swap::sift_col_ric_origin;
use crate::keycols::point_auto::sift_rs_col_group_reason;
use crate::keycols::sift_rs_col_scope_key;
use crate::pagg::opt::sift_cpagg_auto_list;
use crate::root::cluster::col_key_cut_note_impl;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, cstr_of, cur_mcxt, index_close, list_len, list_nth_oid, opt_str, palloc_cur,
    pg_notice, pstrdup, rel_meta_info, table_close, table_open,
};
use crate::root::rel_cache::leaf_cache_entry;
use crate::root::rel_cache_api::col_gorder_chunks_impl;
use crate::root::rowkey::{row_key_on_impl, row_key_why_impl, sift_col_track_on};
use crate::table::am::col_opts::sift_col_paths_auto;
use crate::table::col::api::SiftColDef;
use crate::track::sift_col_track_ctid;
use crate::track::track::sift_rs_col_track_incomplete;
use sift_pg_col::types_host::sift_flip7_types_is_array;

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_col_spool_used_rows: core::sync::atomic::AtomicI32;
    static sift_test_col_spool_est_bytes: core::sync::atomic::AtomicI32;
    static sift_test_col_spool_ranges: core::sync::atomic::AtomicI32;
}

unsafe fn ch_str_op(
    which: i32,
    p0: *mut c_void,
    p2: *mut c_void,
    u0: u32,
) -> Result<*const c_char, SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let r = unsafe {
        pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 0, i32s_2: which, p0, p2, u32s_0: u0)
            .try_run()?
    };
    Ok(r.p1.cast())
}

pub(crate) unsafe fn col_final_name_impl(index: *mut HostRel) -> Result<*const c_char, SiftError> {
    let orig = unsafe { sift_col_ric_origin(index) };
    if orig != 0 {
        unsafe { ch_str_op(0, ptr::null_mut(), ptr::null_mut(), orig) }
    } else {
        Ok(unsafe { rel_meta_info(index)? }.name)
    }
}

pub(crate) unsafe fn col_index_ref_impl(index: *mut HostRel) -> Result<*const c_char, SiftError> {
    let nm = unsafe { col_final_name_impl(index)? };
    unsafe { ch_str_op(1, nm.cast_mut().cast(), ptr::null_mut(), 0) }
}

/// Public C entrypoint `sift_col_final_name`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_final_name(index: *mut HostRel) -> *const c_char {
    let mut out = ptr::null();
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = col_final_name_impl(index)?;
            Ok(())
        });
    }
    out
}

/// Public C entrypoint `sift_col_index_ref`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_index_ref(index: *mut HostRel) -> *const c_char {
    let mut out = ptr::null();
    unsafe {
        pg_result(ptr::null_mut(), || {
            out = col_index_ref_impl(index)?;
            Ok(())
        });
    }
    out
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_leaf_name(
    idx: *mut HostRel,
    def: *const SiftColDef,
) -> *const c_char {
    let mut r = pg_leaf!(RootFormat; i32s_0: 6, p0: idx, p2: def.cast_mut());
    // SAFETY: calls `sift_col_leaf_name` via `f1_pg_root_hooks.c` op 2, k=6.
    unsafe {
        let _ = r.try_call();
    };
    r.p1.cast()
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_chunks(
    idx: *mut HostRel,
    col: c_int,
    flags: u32,
    any: bool,
) -> u64 {
    // SAFETY: calls `col_gorder_chunks_impl` directly in Rust.
    unsafe { col_gorder_chunks_impl(idx, col, flags, any) }
        .map(|v| v as u64)
        .unwrap_or(0)
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_grp_reason(
    heap: *mut HostRel,
    idx: *mut HostRel,
    col: *const c_char,
) -> *const c_char {
    let mut out = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: calls `sift_rs_col_group_reason` directly in Rust.
    let _ = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            sift_rs_col_group_reason(heap, idx, col, &mut out)
        })
    };
    out
}

pub(crate) unsafe extern "C" fn sift_cpg_ch_help_row(
    rsi: *mut c_void,
    cells: *const *const c_char,
    n: c_int,
) {
    let mut r =
        pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 3, p0: rsi, p1: cells.cast_mut(), i32s_2: n);
    // SAFETY: calls `tuplestore_putvalues` via `f1_pg_parallel_build.c` op 0, k=1, m=3.
    let _ = unsafe { r.try_call() };
}

unsafe fn same_opt(a: *const c_char, b: *const c_char) -> bool {
    if a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    unsafe { CStr::from_ptr(a).to_bytes() == CStr::from_ptr(b).to_bytes() }
}

unsafe fn is_rebuilding(index: *mut HostRel) -> Result<bool, SiftError> {
    let r1 =
        unsafe { pg::reindex_is_processing_index(index.cast(), false, core::ptr::null_mut()) }?;
    if r1.0 {
        return Ok(true);
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let r2 = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 4).try_run()? };
    Ok(r2.b0)
}

unsafe fn say_same_layout(heap: *mut HostRel, index: *mut HostRel) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if is_rebuilding(index)? {
            return Ok(());
        }
        let nm_c = col_final_name_impl(index)?;
        let nm = CStr::from_ptr(nm_c).to_str().unwrap_or("");
        let im = rel_meta_info(index)?;
        let hm = rel_meta_info(heap)?;
        let rim = pg_leaf!(RootRelation; p0: index).try_run()?;
        let idx_pred = rim.p6;

        let ril = pg_leaf!(RootFormat; i32s_0: 7, p0: heap).try_run()?;
        let ilist = ril.p1;
        let nidx = list_len(ilist.cast());
        for idx_i in 0..nidx {
            let oid = list_nth_oid(ilist.cast(), idx_i);
            if oid == im.oid {
                continue;
            }
            let rpo = pg_leaf!(RootFormat; i32s_0: 4, u32s_0: oid).try_run()?;
            let o = rpo.p1;
            let mut found_cols: Option<(String, String)> = None;
            let check_res = (|| -> Result<(), SiftError> {
                let rom = pg_leaf!(RootRelation; p0: o).try_run()?;
                let om = rel_meta_info(o.cast())?;
                if om.relam == im.relam && om.indisvalid {
                    let onm = CStr::from_ptr(col_final_name_impl(o.cast())?)
                        .to_str()
                        .unwrap_or("");
                    if onm != nm {
                        let req = pg::scan_equal(rom.p6, idx_pred)?;
                        if req
                            && same_opt(opt_str(o.cast(), 2), opt_str(index, 2))
                            && same_opt(opt_str(o.cast(), 5), opt_str(index, 5))
                            && same_opt(opt_str(o.cast(), 8), opt_str(index, 8))
                            && same_opt(opt_str(o.cast(), 11), opt_str(index, 11))
                            && same_opt(opt_str(o.cast(), 13), opt_str(index, 13))
                            && same_opt(opt_str(o.cast(), 12), opt_str(index, 12))
                        {
                            let mut cols = String::new();
                            for &a in sift_pg_base::guard::opt_slice(om.indkey, om.natts as usize) {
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
                                    let name =
                                        crate::root::pg_callbacks::attribute_name(hm.oid, a)?;
                                    let qn = ch_str_op(1, name, ptr::null_mut(), 0)?;
                                    if !cols.is_empty() {
                                        cols.push_str(", ");
                                    }
                                    cols.push_str(CStr::from_ptr(qn).to_str().unwrap_or(""));
                                }
                            }
                            if !cols.is_empty() {
                                let o_relname = CStr::from_ptr(om.name).to_str().unwrap_or("");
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
            {
                let _ = rpc.try_call();
            };
            check_res?;
            if found_cols.is_some() {
                return Ok(());
            }
        }
        Ok(())
    }
}

crate::col::build_request!(ReadOptions {
    number0: i64, number1: i64, arg0: *mut c_void, arg1: *mut c_void,
    arg2: *mut c_void, arg3: *mut c_void
} |c| {
    // SAFETY: caller upholds PG leaf call invariants.
    let rd = unsafe { pg_leaf!(RootOptions; i32s_0: 4, p0: c.arg0).try_run()? };
    // SAFETY: caller upholds PG leaf call invariants.
    let rm = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1).try_run()? };
    c.arg1 = unsafe { cur_mcxt() }.cast();
    c.arg2 = rm.p1;
    c.number0 = i64::from(rm.i32s_3);
    c.arg3 = rd.p1;
    c.number1 = i64::from(rd.i32s_3);
});

crate::col::build_request!(Invalidate {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let idx = c.arg0;
    let _ = unsafe { pg::invalidate(idx) };
    let (ls, _, _, _) = leaf_cache_entry(idx.cast(), ptr::null())?;
    c.arg1 = ls.cast_mut().cast();
});

crate::col::build_request!(LayoutWidth {
    number0: i64, arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let w = match c.number0 {
        0 => 2,
        1 => 10,
        2 => 6,
        _ => 8,
    };
    c.arg1 = unsafe { opt_str(c.arg0.cast(), w) }.cast_mut().cast();
});

crate::col::build_request!(ScopeKind {
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let mut out = ptr::null();
    unsafe { sift_rs_col_scope_key(c.arg0.cast(), c.arg1.cast(), false, &mut out) }?;
    c.arg2 = out.cast_mut().cast();
});

crate::col::build_request!(LayoutOptions {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let idx = c.arg0;
    c.arg1 = ptr::null_mut();
    // SAFETY: caller upholds PG leaf call invariants.
    let ro = unsafe { pg_leaf!(RootOptions; i32s_0: 0, p0: idx).try_run()? };
    if ro.b3 {
        let im = unsafe { rel_meta_info(idx.cast())? };
        let mut nm = String::new();
        for i in 0..im.nkeyatts {
            // SAFETY: caller upholds PG leaf call invariants.
            let rtd = unsafe { pg_leaf!(RootDescriptor; i32s_0: i + 1, p0: idx).try_run()? };
            if unsafe { sift_flip7_types_is_array(rtd.u32s_0) } {
                if !nm.is_empty() {
                    nm.push_str(", ");
                }
                nm.push_str(
                    unsafe { CStr::from_ptr(rtd.p1.cast()) }
                        .to_str()
                        .unwrap_or(""),
                );
            }
        }
        if !nm.is_empty() {
            let cnm = cstr_of(&nm);
            c.arg1 = unsafe { pstrdup(cnm.as_ptr())? }.cast();
        }
    }
});

crate::col::build_request!(KeyOptions {
    flag0: bool, arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let idx = c.arg0;
    let raw = unsafe { ch_str_op(3, idx, ptr::null_mut(), 0)? };
    let is_auto = unsafe { sift_col_paths_auto(raw) }
        && !raw.is_null()
        && unsafe { CStr::from_ptr(raw).to_bytes().get(4) == Some(&b':') };
    c.flag0 = is_auto;
    if is_auto {
        c.arg1 = unsafe { ch_str_op(4, idx, ptr::null_mut(), 0)? }
            .cast_mut()
            .cast();
    }
});

crate::col::build_request!(FilterOptions {
    flag0: bool, flag1: bool, arg0: *mut c_void, arg1: *mut c_void,
    arg2: *mut c_void, arg3: *mut c_void
} |c| {
    let idx = c.arg0;
    let opt = unsafe { opt_str(idx.cast(), 1) };
    let mut al = false;
    c.arg1 = opt.cast_mut().cast();
    c.arg2 = unsafe { sift_cpagg_auto_list(opt, &mut al) }
        .cast_mut()
        .cast();
    c.arg3 = if row_key_on_impl(idx.cast()) {
        unsafe { opt_str(idx.cast(), 0) }.cast_mut().cast()
    } else {
        ptr::null_mut()
    };
    c.flag0 = al;
    let kc = unsafe { opt_str(idx.cast(), 5) };
    c.flag1 = !kc.is_null() && unsafe { *kc != 0 };
});

crate::col::build_request!(GroupOptions {
    flag0: bool, flag1: bool, flag2: bool, arg0: *mut c_void,
    arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let idx = c.arg0;
    let opt = unsafe { opt_str(idx.cast(), 11) };
    let mut al = false;
    let mut ga = false;
    let _ = unsafe { sift_cpagg_auto_list(opt, &mut al) };
    let grp = unsafe { sift_cpagg_auto_list(opt_str(idx.cast(), 13), &mut ga) };
    c.arg1 = opt.cast_mut().cast();
    c.arg2 = unsafe { pstrdup(grp)? }.cast();
    c.flag0 = al;
    c.flag1 = ga;
    let ol = unsafe { opt_str(idx.cast(), 12) };
    c.flag2 = !ol.is_null() && unsafe { *ol != 0 };
});

crate::col::build_request!(RowKey {
    flag0: bool, flag1: bool, flag2: bool, arg0: *mut c_void,
    arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void
} |c| {
    let (heap, idx) = (c.arg0, c.arg1);
    let rk = unsafe { pstrdup(opt_str(idx.cast(), 0))? };
    let on = unsafe { sift_col_track_on(idx.cast()) };
    let ctid = on && unsafe { sift_col_track_ctid(idx.cast()) };
    let mut inc = false;
    if on {
        unsafe { sift_rs_col_track_incomplete(idx.cast(), &mut inc) }?;
    }
    let why = if !on && !heap.is_null() && unsafe { CStr::from_ptr(rk).to_bytes() } == b"auto" {
        let mut pk = 0i16;
        row_key_why_impl(heap.cast(), idx.cast(), &mut pk)?
    } else {
        ptr::null()
    };
    c.arg2 = rk.cast();
    c.flag0 = on;
    c.flag1 = ctid;
    c.flag2 = inc;
    c.arg3 = why.cast_mut().cast();
});

crate::col::build_request!(KeyCut {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    c.arg1 = unsafe { col_key_cut_note_impl(c.arg0.cast())? }.cast();
});

crate::col::build_request!(HeapOptions {
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let (heap, idx) = (c.arg0, c.arg1);
    let hm = unsafe { rel_meta_info(heap.cast())? };
    let im = unsafe { rel_meta_info(idx.cast())? };
    // SAFETY: caller upholds PG leaf call invariants.
    let rfk = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 5, u32s_0: hm.oid).try_run()? };
    let mut fk = rfk.p1;
    for i in 0..im.natts as usize {
        let rdel = unsafe { pg::bms_del_member(fk, i32::from(*im.indkey.add(i))) }?;
        fk = rdel;
    }
    let mut nm = String::new();
    let mut an = -1;
    loop {
        let rnx = unsafe { pg::bms_next_member(fk, an) };
        an = rnx;
        if an < 0 {
            break;
        }
        // SAFETY: caller upholds PG leaf call invariants.
        let ran = unsafe { pg_leaf!(RootFormat; i32s_0: 1, u32s_0: hm.oid, i32s_2: an, b0: false).try_run()? };
        let qn = unsafe { ch_str_op(1, ran.p1, ptr::null_mut(), 0)? };
        if !nm.is_empty() {
            nm.push_str(", ");
        }
        nm.push_str(unsafe { CStr::from_ptr(qn) }.to_str().unwrap_or(""));
    }
    c.arg2 = if nm.is_empty() {
        ptr::null_mut()
    } else {
        let cnm = cstr_of(&nm);
        unsafe { pstrdup(cnm.as_ptr())? }.cast()
    };
});

crate::col::build_request!(IndexOptions {
    number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    let (heap, idx) = (c.arg0, c.arg1);
    let hm = unsafe { rel_meta_info(heap.cast())? };
    let im = unsafe { rel_meta_info(idx.cast())? };
    let n = im.natts as usize;
    let names = unsafe { palloc_cur(n.max(1) * size_of::<*const c_char>(), false)? }
        .cast::<*const c_char>();
    for (i, &a) in unsafe { sift_pg_base::guard::opt_slice(im.indkey, n) }
        .iter()
        .enumerate()
    {
        let p = if a > 0 {
            let mut ran =
                pg_leaf!(RootFormat; i32s_0: 1, u32s_0: hm.oid, i32s_2: i32::from(a), b0: true);
            unsafe { ran.try_call()? };
            ran.p1.cast()
        } else {
            ptr::null()
        };
        unsafe { *names.add(i) = p };
    }
    c.arg2 = names.cast();
    c.number0 = i64::from(im.natts);
});

crate::col::build_request!(ParallelInfo {
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void
} |c| {
    // SAFETY: caller upholds PG leaf call invariants.
    let _rc = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1, p0: c.arg0, p2: c.arg1, p3: c.arg2, b0: true).try_run()? };
});

crate::col::build_request!(ScopeSpecs {
    flag0: bool, flag1: bool, flag2: bool, arg0: *mut c_void
} |c| {
    let idx = c.arg0;
    let rsp = unsafe { pg::scan_scope_specs(idx.cast()) }?;
    let has = !rsp.is_null();
    let mut coded = false;
    let mut two = false;
    if has {
        unsafe { sift_rs_scope_coded(idx.cast(), &mut coded) }?;
        if !coded {
            unsafe { sift_rs_scope_two_paths(idx.cast(), &mut two) }?;
        }
    }
    c.flag0 = has;
    c.flag1 = coded;
    c.flag2 = two;
});

crate::col::build_request!(ExplainLayout {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    unsafe { say_same_layout(c.arg0.cast(), c.arg1.cast())? }
});

crate::col::build_request!(ScopeLayout {
    flag0: bool, number0: i64, arg0: *mut c_void, arg1: *mut c_void
} |c| {
    let idx = c.arg0;
    let rsp = unsafe { pg::scan_scope_specs(idx.cast()) }?;
    c.arg1 = unsafe { col_final_name_impl(idx.cast())? }
        .cast_mut()
        .cast();
    c.flag0 = !rsp.is_null();
    c.number0 = i64::from(
        crate::root::am::sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed),
    );
});

crate::col::build_request!(FinalLayout {
    flag0: bool, flag1: bool, number0: i64, number1: i64,
    number2: i64, number3: i64, arg0: *mut c_void, arg1: *mut c_void,
    arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void
} |c| {
    let idx = c.arg0;
    let s_of = |p: *mut c_void| {
        if p.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(p.cast()) }.to_str().unwrap_or("")
        }
    };
    let (name, head, detail, mc, lib) = (
        s_of(c.arg1),
        s_of(c.arg2),
        s_of(c.arg3),
        s_of(c.arg4),
        s_of(c.arg5),
    );
    let iref = unsafe { col_index_ref_impl(idx.cast())? };
    let qlit_c = unsafe { ch_str_op(2, iref.cast_mut().cast(), ptr::null_mut(), 0)? };
    let qlit = unsafe { CStr::from_ptr(qlit_c) }.to_str().unwrap_or("");
    let minor = c.number0 as c_int;

        pg_notice(
            &format!("sift_col index \"{name}\": {head}"),
            Some(detail),
            Some(&format!(
                "Reasons, costs and how to turn each off: SELECT * FROM sift.index_choices({qlit});"
            )),
        )?;

    if c.flag0 {
        unsafe { colb_scope_say_rollup(idx.cast())? };
    }
    if minor >= c.number3 as c_int && c.flag1 {

            pg_notice(
                &format!(
                    "sift_col index \"{name}\" has a scope: column format minor {minor}, which a library before {lib} cannot read"
                ),
                None,
                Some(
                    "The scope option needs this format: build the index without it for the older library.",
                ),
            )?;

    } else if minor > 0 && c.flag1 {

            pg_notice(
                &format!(
                    "sift_col index \"{name}\" is column format minor {minor}, which a library before {lib} cannot read"
                ),
                Some(&format!(
                    "The choice {mc} writes it; sift.col_format_minor ({}) numbers the formats of 3.x only, up to {}. sift.index_choices({qlit}) says how to turn each choice off.",
                    c.number1, c.number2
                )),
                Some(
                    "A superuser can SET sift.col_format_minor = 14 before the build to skip the choices that need it.",
                ),
            )?;

    }
});

crate::col::build_request!(OpenChoices {
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void
} |c| {
    let fc = c.arg0;
    // SAFETY: caller upholds PG leaf call invariants.
    let ra = unsafe { pg_leaf!(RootArgument; i32s_0: 0, p0: fc, b0: true, b5: true).try_run()? };
    // SAFETY: caller upholds PG leaf call invariants.
    let rop = unsafe { pg_leaf!(RootOpen; i32s_0: 0, u32s_0: ra.u32s_0).try_run()? };
    let idx = rop.p0;
    let im = unsafe { rel_meta_info(idx.cast())? };
    let heap = unsafe { table_open(im.indrelid, ACCESS_SHARE_LOCK)? };
    let qn = unsafe { ch_str_op(1, im.name.cast_mut().cast(), ptr::null_mut(), 0)? };
    c.arg1 = idx;
    c.arg2 = heap.cast();
    c.arg3 = qn.cast_mut().cast();
});

crate::col::build_request!(WriteChoice {
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void,
    arg4: *mut c_void
} |c| {
    let fc = c.arg0;
    let row = unsafe { &*c.arg1.cast::<SiftMsgRowC>() };
    let (val, cost, name) = (c.arg2, c.arg3, c.arg4);
    let off_s = unsafe { ch_str_op(5, row.off.cast_mut().cast(), name, 0)? };
    let cells: [*const c_char; 9] = [
        row.choice,
        row.kind,
        val.cast(),
        cost.cast(),
        row.typical,
        row.why,
        off_s,
        row.id,
        row.doc,
    ];
    // SAFETY: caller upholds PG leaf call invariants.
    let rf = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 2, p0: fc, b1: true).try_run()? };
    // SAFETY: caller upholds PG leaf call invariants.
    let _rp = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 3, p0: rf.p2, p1: cells.as_ptr().cast_mut(), i32s_2: 9).try_run()? };
});

crate::col::build_request!(CloseChoices {
    arg0: *mut c_void, arg1: *mut c_void
} |c| {
    unsafe {
        table_close(c.arg0.cast(), ACCESS_SHARE_LOCK)?;
        index_close(c.arg1.cast(), ACCESS_SHARE_LOCK)?;
    }
});

crate::col::build_request!(ExplainOptions {
    flag0: bool, number0: i64, arg0: *mut c_void, arg1: *mut c_void,
    arg2: *mut c_void, arg3: *mut c_void
} |c| {
    let fc = c.arg0;
    // SAFETY: caller upholds PG leaf call invariants.
    let rarg = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 2, p0: fc).try_run()? };
    // SAFETY: caller upholds PG leaf call invariants.
    let rsrf = unsafe { pg_leaf!(RootArgument; i32s_0: 0, p0: fc, b5: true).try_run()? };
    // SAFETY: caller upholds PG leaf call invariants.
    let rm = unsafe { pg_leaf!(ParallelWorker; i32s_0: 1, i32s_1: 1).try_run()? };
    c.arg1 = rsrf.p1;
    c.arg2 = rm.p1;
    c.number0 = i64::from(rm.i32s_3);
    c.flag0 = rarg.b0;
    c.arg3 = if rarg.b0 {
        c"".as_ptr().cast_mut().cast()
    } else {
        rarg.p1
    };
});

/// Public C entrypoint `sift_col_choices_say`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_choices_say(
    heap: *mut HostRel,
    index: *mut HostRel,
    kinds: c_int,
    build: bool,
) {
    unsafe {
        pg_result(ptr::null_mut(), || {
            sift_rs_col_choices_say(heap, index, kinds, build)
        });
    }
}

/// Public PG SQL entrypoint `sift_col_index_choices`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_col_index_choices(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { pg_result(ptr::null_mut(), || sift_rs_col_index_choices(fcinfo)) };
    // `PG_RETURN_NULL()` sets `fcinfo->isnull = true` and returns 0; materialized SRF ignores return value.
    0
}

/// Public PG SQL entrypoint `sift_help`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1a2_help(fcinfo: *mut HostCallInfo) -> usize {
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_help(fcinfo)) };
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
unsafe fn peak_walk(cx: *mut c_void, top: &mut [(*const c_char, usize); 8]) {
    let r = unsafe { pg::memory_context_mem_allocated(cx) };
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
        unsafe { peak_walk(k, top) };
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
    crate::build::sift_test_col_build_peak_kb.store(0, Ordering::Relaxed);
    crate::build::sift_test_col_spill_bytes.store(0, Ordering::Relaxed);
    crate::build::sift_test_col_spill_rows.store(0, Ordering::Relaxed);
    crate::build::sift_test_col_open_stats[0].store(0, Ordering::Relaxed);
    unsafe {
        sift_test_col_spool_used_rows.store(0, Ordering::Relaxed);
        sift_test_col_spool_est_bytes.store(0, Ordering::Relaxed);
        sift_test_col_spool_ranges.store(0, Ordering::Relaxed);
    }
}

/// Public C/Rust helper `sift_colb_peak_note`.
pub unsafe extern "C" fn sift_colb_peak_note() {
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
        crate::build::sift_test_col_build_peak_kb.store(
            ((now.saturating_sub(base)) / 1024) as i32,
            Ordering::Relaxed,
        );
        if crate::build::sift_test_col_build_peak_log.load(Ordering::Relaxed)
            && now > PEAK_LOGGED.with(Cell::get) + 1024 * 1024
        {
            PEAK_LOGGED.with(|c| c.set(now));
            let mut top = [(ptr::null(), 0usize); 8];
            unsafe { peak_walk(top_cx, &mut top) };
            let mut buf = String::new();
            for (i, &(nm, sz)) in top.iter().enumerate() {
                if nm.is_null() {
                    break;
                }
                if i > 0 {
                    buf.push_str(", ");
                }
                let s = unsafe { CStr::from_ptr(nm) }.to_str().unwrap_or("");
                buf.push_str(&format!("{s}={}", sz / 1024));
            }
            let cm = cstr_of(&format!(
                "sift_col build peak {} kB: {buf}",
                now.saturating_sub(base) / 1024
            ));

            {
                {
                    let _ = unsafe { pg::build_log(true, cm.as_ptr().cast_mut().cast()) };
                }
            };
        }
    }
}

pub(crate) use super::pg_par_build::sift_colp_build_impl;
