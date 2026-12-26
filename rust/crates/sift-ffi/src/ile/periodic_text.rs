//! Rust implementation of periodic calendar range extraction (`sift_agg_periodic_ranges`)
//! and BM25 text-index bridge (`sift_agg_text_*`, `sift_agg_search_key_first`)
//! migrated from `src/host_pg/agg_exec_inset_util.c`.

use crate::abi::consts::{ACCESS_SHARE_LOCK, PARAM_EXTERN, RELKIND_INDEX};
use crate::agg_core::plan::consts::F_DATE_PART_TEXT_TIMESTAMP;
use crate::agg_core::plan::consts::F_DATE_PART_TEXT_TIMESTAMPTZ;
use crate::agg_core::plan::consts::F_EXTRACT_TEXT_TIMESTAMP;
use crate::agg_core::plan::consts::F_EXTRACT_TEXT_TIMESTAMPTZ;
use crate::agg_core::plan::consts::OR_EXPR;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::{TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::ile_pg_entry;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_agv_ffi::periodic::{
    CSiftAggRange, CSiftAggRangeSet, PeriodicHostOps, sift_rs_periodic_field_window,
    sift_rs_periodic_span_ok, sift_rs_periodic_to_char_window, sift_rs_periodic_windows_ranges,
};
use crate::r3_agv_ffi::text::{
    CSiftPageMatch, sift_rs_agg_search_key_first_cmp, sift_rs_text_recheck_page,
    sift_rs_text_union_pick,
};
use crate::r3_core_ffi::host_cb::pg_op;
use crate::r3_f1_ws_ffi::abi_src::SiftAggInputC;

use super::pg_leaf::{
    TAG_BOOLEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_VAR,
    copy_object, expr_type, ile_op, ile_op_bool, ile_op_f64, ile_op_ptr, ile_op_raw, list_append,
    list_len, list_nth, mcxt_switch, node_tag, pg_alloc_in, pg_free, pg_globals, ptr_u64, u64_ptr,
};
use super::util::{sift_agg_rel_card_leaf, sift_agg_rel_card_view};

const F_TO_CHAR_TIMESTAMPTZ_TEXT: u32 = 1770;
const F_TO_CHAR_TIMESTAMP_TEXT: u32 = 2049;
#[allow(unused_imports)]
use crate::abi::consts::BT_EQUAL_STRATEGY;
const SIFT_BIND_SCORE: u64 = 0x01;

/* ---- 1. Periodic calendar ranges ---- */

struct PeriodicStep {
    f: *mut c_void,
    ttype: u32,
    operand: u64,
    calls: *mut c_void,
}

unsafe extern "C" fn per_step_cmp_cb(
    ctx: *mut c_void,
    x: i64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` points to live `PeriodicStep`; `out` and `err` are writable.
    let s = unsafe { &*ctx.cast::<PeriodicStep>() };
    let mut o = [0u64; 8];
    let inp = [ptr_u64(s.f), s.operand, x as u64, 0, 0, 0, 0, 0, 0, 0];
    // SAFETY: `sift_ile_pg_op` wraps PG call in `SIFT_HOST_TRY`.
    let st = unsafe { crate::ile::pg_leaf::ile_op_raw_err(316, &inp, &mut o, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = o[0] as i64 as c_int };
    }
    st
}

unsafe fn per_win_step(
    ctx: *mut c_void,
    win: c_int,
    val: i64,
    next: u64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ctx` points to live `PeriodicStep`.
    let s = unsafe { &*ctx.cast::<PeriodicStep>() };
    let mut o = [0u64; 8];
    let inp = [
        u64::from(s.ttype),
        win as i64 as u64,
        val as u64,
        next,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    // SAFETY: `sift_ile_pg_op` wraps PG call in `SIFT_HOST_TRY`.
    let st = unsafe { crate::ile::pg_leaf::ile_op_raw_err(317, &inp, &mut o, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `out` is writable.
        unsafe { *out = o[0] as i64 };
    }
    st
}

unsafe extern "C" fn per_wstart_cb(
    ctx: *mut c_void,
    win: c_int,
    x: i64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `per_win_step`.
    unsafe { per_win_step(ctx, win, x, 0, out, err) }
}

unsafe extern "C" fn per_wnext_cb(
    ctx: *mut c_void,
    win: c_int,
    ws: i64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `per_win_step`.
    unsafe { per_win_step(ctx, win, ws, 1, out, err) }
}

unsafe extern "C" fn per_reset_cb(ctx: *mut c_void) {
    // SAFETY: `ctx` points to live `PeriodicStep`.
    let s = unsafe { &*ctx.cast::<PeriodicStep>() };
    let _ = ile_op(405, &[2, ptr_u64(s.calls)]);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_periodic_ranges(
    keep: *mut c_void,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    inp: *mut SiftAggInputC,
    out: *mut CSiftAggRangeSet,
) -> bool {
    ile_pg_entry!(false, {
        if node_tag(clause)? != TAG_OPEXPR {
            return Ok(false);
        }
        let op_args = u64_ptr::<c_void>(pg_op(12, ptr_u64(clause), 0, 1)?);
        if list_len(op_args)? != 2 {
            return Ok(false);
        }
        let mut l = list_nth(op_args, 0)?;
        let mut r = list_nth(op_args, 1)?;
        if node_tag(l)? != TAG_FUNCEXPR {
            core::mem::swap(&mut l, &mut r);
        }
        if node_tag(l)? != TAG_FUNCEXPR {
            return Ok(false);
        }
        let f_args = u64_ptr::<c_void>(pg_op(13, ptr_u64(l), 0, 1)?);
        if list_len(f_args)? != 2 {
            return Ok(false);
        }
        let fid = pg_op(13, ptr_u64(l), 0, 0)? as u32;
        let (x, ttype, win, year4) = match fid {
            F_TO_CHAR_TIMESTAMP_TEXT | F_TO_CHAR_TIMESTAMPTZ_TEXT => {
                let k = list_nth(f_args, 1)?;
                if node_tag(k)? != TAG_CONST || (pg_op(11, ptr_u64(k), 0, 0)? >> 32) != 0 {
                    return Ok(false);
                }
                let s = ile_op_ptr(311, &[ptr_u64(k)])?.cast::<c_char>();
                let mut y4 = false;
                // SAFETY: `s` is a valid C string from `TextDatumGetCString`.
                let w = unsafe { sift_rs_periodic_to_char_window(s, &mut y4) };
                pg_free(s.cast())?;
                if w < 0 {
                    return Ok(false);
                }
                let tt = if fid == F_TO_CHAR_TIMESTAMP_TEXT {
                    TIMESTAMPOID
                } else {
                    TIMESTAMPTZOID
                };
                (0i32, tt, w, y4)
            }
            F_EXTRACT_TEXT_TIMESTAMP
            | F_EXTRACT_TEXT_TIMESTAMPTZ
            | F_DATE_PART_TEXT_TIMESTAMP
            | F_DATE_PART_TEXT_TIMESTAMPTZ => {
                let k = list_nth(f_args, 0)?;
                if node_tag(k)? != TAG_CONST || (pg_op(11, ptr_u64(k), 0, 0)? >> 32) != 0 {
                    return Ok(false);
                }
                let s = ile_op_ptr(311, &[ptr_u64(k)])?.cast::<c_char>();
                // SAFETY: `s` is a valid C string from `TextDatumGetCString`.
                let w = unsafe { sift_rs_periodic_field_window(s) };
                pg_free(s.cast())?;
                if w == 0 {
                    return Ok(false);
                }
                let tt = if fid == F_EXTRACT_TEXT_TIMESTAMP || fid == F_DATE_PART_TEXT_TIMESTAMP {
                    TIMESTAMPOID
                } else {
                    TIMESTAMPTZOID
                };
                (1i32, tt, w, false)
            }
            _ => return Ok(false),
        };
        let var = list_nth(f_args, x)?;
        if node_tag(var)? != TAG_VAR {
            return Ok(false);
        }
        let vv = pg_op(10, ptr_u64(var), 0, 0)?;
        let vno = (vv & 0xffff) as u32;
        let vlup = ((vv >> 32) & 0xffff) as u32;
        let vtype = pg_op(10, ptr_u64(var), 0, 1)? as u32;
        if vno != relid || vlup != 0 || vtype != ttype {
            return Ok(false);
        }

        let f_copy = copy_object(l)?;
        let fc_args = u64_ptr::<c_void>(pg_op(13, ptr_u64(f_copy), 0, 1)?);
        let zero_ts = ile_op_ptr(
            12,
            &[u64::from(ttype), (-1i32) as i64 as u64, 0, 8, 0, 0, 1],
        )?;
        ile_op(8, &[ptr_u64(fc_args), x as i64 as u64, ptr_u64(zero_ts)])?;
        let res_t = pg_op(13, ptr_u64(f_copy), 0, 3)? as u32;
        let opno = pg_op(12, ptr_u64(clause), 0, 0)? as u32;
        let icoll = pg_op(12, ptr_u64(clause), 0, 2)? as u32;
        if res_t == TEXTOID && pg_op(25, u64::from(icoll), 0, 8)? == 0 {
            return Ok(false);
        }
        let opf = ile_op(101, &[u64::from(res_t)])?;
        if pg_op(25, u64::from(opno), opf, 14)? != BT_EQUAL_STRATEGY {
            return Ok(false);
        }
        let (operand, isnull) = if node_tag(r)? == TAG_CONST {
            let kv = pg_op(11, ptr_u64(r), 0, 0)?;
            let nul = (kv >> 32) != 0;
            let val = if nul {
                0
            } else {
                ile_op_raw(300, &[ptr_u64(r)])?[2]
            };
            // For non-byval Const (TEXT/NUMERIC), we need raw `constvalue` Datum.
            let raw_val = ile_op(320, &[ptr_u64(r)])?;
            let _ = val;
            (raw_val, nul)
        } else if node_tag(r)? == TAG_PARAM {
            let pw = ile_op_raw(309, &[ptr_u64(r), ptr_u64(params), 0])?;
            if pw[0] != 2 && pw[0] != 3 {
                return Ok(false);
            }
            (pw[1], pw[0] == 2)
        } else {
            return Ok(false);
        };
        if expr_type(r)? != res_t || isnull {
            return Ok(false);
        }
        let slot = ile_op(410, &[0, ptr_u64(inp), ptr_u64(var)])? as i64 as c_int;
        if slot < 0 {
            return Ok(false);
        }
        // SAFETY: `inp` is valid and `slot >= 0`.
        let (is_table, indexoid, col_attno) = unsafe {
            let i = &*inp;
            (i.is_table, i.indexoid, i.col[slot as usize].attno)
        };
        if is_table {
            return Ok(false);
        }
        // SAFETY: calls our own `sift_agg_rel_card_view` / `sift_agg_rel_card_leaf`.
        let view = unsafe { sift_agg_rel_card_view(indexoid, false) };
        if view.is_null() {
            return Ok(false);
        }
        let leaf = unsafe { sift_agg_rel_card_leaf(indexoid, c_int::from(col_attno) - 1) };
        if leaf < 0 {
            return Ok(false);
        }
        let cw = ile_op_raw(408, &[ptr_u64(view), leaf as u64])?;
        if cw[0] == 0 {
            return Ok(false);
        }
        let (total_rows, null_rows, min_i64, max_i64) = (cw[1], cw[2], cw[3] as i64, cw[4] as i64);
        if total_rows <= null_rows
            || min_i64 > max_i64
            || !sift_rs_periodic_span_ok(win, min_i64, max_i64)
        {
            return Ok(false);
        }
        if year4 {
            let t0 = ile_op_raw(318, &[min_i64 as u64])?;
            let t1 = ile_op_raw(318, &[max_i64 as u64])?;
            let y0 = t0[1] as i64;
            let y1 = t1[1] as i64;
            if t0[0] == 0 || y0 < 1001 || t1[0] == 0 || y1 > 9998 {
                return Ok(false);
            }
        }
        let mut cuts: Vec<i64> = Vec::new();
        if ttype == TIMESTAMPTZOID {
            cuts.resize(4096, 0);
            let ncut = ile_op(
                319,
                &[
                    min_i64 as u64,
                    max_i64 as u64,
                    ptr_u64(cuts.as_mut_ptr()),
                    4096,
                ],
            )? as i64;
            if ncut < 0 {
                return Ok(false);
            }
            cuts.truncate(ncut as usize);
        }
        let ranges_ptr = pg_alloc_in(
            keep,
            (256 + 2) * core::mem::size_of::<CSiftAggRange>(),
            false,
        )?
        .cast::<CSiftAggRange>();
        // SAFETY: `out` is writable.
        unsafe {
            *out = CSiftAggRangeSet {
                nranges: 0,
                range: ranges_ptr,
                periodic: true,
            };
        }
        let calls_cx = ile_op_ptr(405, &[1, 0])?;
        let old = mcxt_switch(calls_cx)?;
        let mut step = PeriodicStep {
            f: f_copy,
            ttype,
            operand,
            calls: calls_cx,
        };
        let hops = PeriodicHostOps {
            ctx: (&raw mut step).cast::<c_void>(),
            step_cmp: per_step_cmp_cb,
            window_start: per_wstart_cb,
            window_next: per_wnext_cb,
            reset_calls: per_reset_cb,
        };
        let mut ok = false;
        let run_res = host_try(|eb| {
            // SAFETY: `hops`, `cuts`, `out`, `ok`, and `eb` are valid.
            unsafe {
                sift_rs_periodic_windows_ranges(
                    &hops,
                    win,
                    slot,
                    min_i64,
                    max_i64,
                    if cuts.is_empty() {
                        ptr::null()
                    } else {
                        cuts.as_ptr()
                    },
                    cuts.len() as c_int,
                    out,
                    &mut ok,
                    eb,
                )
            }
        });
        let _ = mcxt_switch(old);
        let _ = ile_op(405, &[3, ptr_u64(calls_cx)]);
        run_res?;
        Ok(ok)
    })
}

/* ---- 2. BM25 text bridge ---- */

fn text_index_ok(ix: *const c_void) -> Result<bool, SiftError> {
    let cat = ile_op_raw(107, &[])?;
    let w = ile_op_raw(203, &[ptr_u64(ix)])?;
    let flags = w[5];
    Ok(w[0] == cat[0] && (flags & 1) == 0 && ((flags & 2) == 0 || (flags & 4) != 0))
}

fn text_query_given(q: *const c_void) -> Result<bool, SiftError> {
    match node_tag(q)? {
        TAG_PARAM => {
            let pv = pg_op(19, ptr_u64(q), 0, 0)?;
            Ok((pv & 0xff) == u64::from(PARAM_EXTERN) && (pv >> 32) as u32 == TEXTOID)
        }
        TAG_CONST => {
            let kv = pg_op(11, ptr_u64(q), 0, 0)?;
            Ok((kv >> 32) == 0 && (kv as u32) == TEXTOID)
        }
        _ => Ok(false),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_text_index(ix: *const c_void) -> bool {
    ile_pg_entry!(false, { text_index_ok(ix) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_text_match(
    rel: *mut c_void,
    ri: *mut c_void,
    branches: *mut *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: caller provides writable `branches`.
        unsafe { *branches = ptr::null_mut() };
        let rw = ile_op_raw(205, &[ptr_u64(rel)])?;
        let ixs = u64_ptr::<c_void>(rw[0]);
        let nix = list_len(ixs)?;
        let mut has_text_idx = false;
        for i in 0..nix {
            if text_index_ok(list_nth(ixs, i)?)? {
                has_text_idx = true;
                break;
            }
        }
        if !has_text_idx {
            return Ok(ptr::null_mut());
        }
        let clause = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(ri)])?[0]);
        let is_or =
            node_tag(clause)? == TAG_BOOLEXPR && pg_op(14, ptr_u64(clause), 0, 0)? == OR_EXPR;
        let clauses = if is_or {
            u64_ptr::<c_void>(pg_op(14, ptr_u64(clause), 0, 1)?)
        } else {
            list_append(ptr::null_mut(), clause)?
        };
        let nc = list_len(clauses)?;
        let mut text: *mut c_void = ptr::null_mut();
        let mut out_br: *mut c_void = ptr::null_mut();
        for c in 0..nc {
            let branch = list_nth(clauses, c)?;
            let mut found: *mut c_void = ptr::null_mut();
            let mut q: *mut c_void = ptr::null_mut();
            for i in 0..nix {
                let ix = list_nth(ixs, i)?;
                let ixw = ile_op_raw(203, &[ptr_u64(ix)])?;
                if text_index_ok(ix)? && ile_op(103, &[ixw[1]])? == u64::from(RELKIND_INDEX) {
                    let mw = ile_op_raw(210, &[ptr_u64(branch), ptr_u64(ix)])?;
                    if mw[0] != 0 && text_query_given(u64_ptr(mw[1]))? {
                        found = ix;
                        q = u64_ptr(mw[1]);
                        break;
                    }
                }
            }
            if found.is_null() || (!text.is_null() && found != text) {
                return Ok(ptr::null_mut());
            }
            text = found;
            out_br = list_append(out_br, q)?;
        }
        // SAFETY: caller provides writable `branches`.
        unsafe { *branches = out_br };
        Ok(text)
    })
}

fn text_clause_impl(rel: *mut c_void, ri: *mut c_void) -> Result<bool, SiftError> {
    let cat = ile_op_raw(107, &[])?;
    let ixs = u64_ptr::<c_void>(ile_op_raw(205, &[ptr_u64(rel)])?[0]);
    let clause = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(ri)])?[0]);
    for i in 0..list_len(ixs)? {
        let ix = list_nth(ixs, i)?;
        let ixw = ile_op_raw(203, &[ptr_u64(ix)])?;
        if ixw[0] == cat[0]
            && (ixw[5] & 1) == 0
            && ile_op_raw(210, &[ptr_u64(clause), ptr_u64(ix)])?[0] != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_text_clause(rel: *mut c_void, ri: *mut c_void) -> bool {
    ile_pg_entry!(false, { text_clause_impl(rel, ri) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_search_key_first(
    root: *mut c_void,
    rel: *mut c_void,
    postings: f64,
) -> bool {
    ile_pg_entry!(false, {
        if crate::r3_agv_ffi::misc::sift_agg_force.load(core::sync::atomic::Ordering::Relaxed) {
            return Ok(false);
        }
        let rw = ile_op_raw(204, &[ptr_u64(rel)])?;
        let relid = rw[0] as u32;
        let tuples = f64::from_bits(rw[4]);
        let br = u64_ptr::<c_void>(rw[6]);
        let mut own: *mut c_void = ptr::null_mut();
        for i in 0..list_len(br)? {
            let ri = list_nth(br, i)?;
            if !text_clause_impl(rel, ri)? {
                own = list_append(own, ri)?;
            }
        }
        let g = pg_globals()?;
        if own.is_null() || (!g.enable_indexscan && !g.enable_bitmapscan) {
            return Ok(false);
        }
        let cat = ile_op_raw(107, &[])?;
        let ixs = u64_ptr::<c_void>(ile_op_raw(205, &[ptr_u64(rel)])?[0]);
        let mut by_key = false;
        'outer: for i in 0..list_len(ixs)? {
            let ix = list_nth(ixs, i)?;
            let ixw = ile_op_raw(203, &[ptr_u64(ix)])?;
            let key0 = ixw[3] as i64 as i16;
            let opf0 = ixw[4] as u32;
            let flags = ixw[5];
            if (flags & 1) != 0
                || (flags & 2) != 0
                || key0 == 0
                || ixw[0] == cat[0]
                || ixw[0] == cat[1]
            {
                continue;
            }
            for j in 0..list_len(own)? {
                let ri = list_nth(own, j)?;
                let cl = u64_ptr::<c_void>(ile_op_raw(19, &[ptr_u64(ri)])?[0]);
                let mut col: *mut c_void = ptr::null_mut();
                let mut other: *mut c_void = ptr::null_mut();
                match node_tag(cl)? {
                    TAG_NULLTEST => {
                        col = u64_ptr(pg_op(15, ptr_u64(cl), 0, 1)?);
                    }
                    TAG_OPEXPR => {
                        let oargs = u64_ptr::<c_void>(pg_op(12, ptr_u64(cl), 0, 1)?);
                        let opno = pg_op(12, ptr_u64(cl), 0, 0)? as u32;
                        if list_len(oargs)? == 2
                            && ile_op_bool(102, &[u64::from(opno), u64::from(opf0)])?
                        {
                            let a0 = list_nth(oargs, 0)?;
                            let a1 = list_nth(oargs, 1)?;
                            if node_tag(a0)? == TAG_VAR
                                && (pg_op(10, ptr_u64(a0), 0, 0)? & 0xffff) as u32 == relid
                            {
                                col = a0;
                                other = a1;
                            } else {
                                col = a1;
                                other = a0;
                            }
                        }
                    }
                    _ => {}
                }
                if !col.is_null() && node_tag(col)? == TAG_VAR {
                    let vv = pg_op(10, ptr_u64(col), 0, 0)?;
                    let vno = (vv & 0xffff) as u32;
                    let vatt = ((vv >> 16) & 0xffff) as i16;
                    if vno == relid && vatt == key0 {
                        let ok_other = if other.is_null() {
                            true
                        } else {
                            let vnos = ile_op_ptr(26, &[ptr_u64(root), ptr_u64(other)])?;
                            !ile_op_bool(23, &[ptr_u64(vnos), 1, u64::from(relid)])?
                        };
                        if ok_other {
                            by_key = true;
                            break 'outer;
                        }
                    }
                }
            }
        }
        if !by_key {
            return Ok(false);
        }
        let sel = ile_op_f64(208, &[ptr_u64(root), ptr_u64(own), u64::from(relid)])?;
        Ok(sift_rs_agg_search_key_first_cmp(tuples, sel, postings))
    })
}

/* ---- BM25 text execution state ---- */

struct RsAggText {
    own: *mut c_void,
    cx: *mut c_void,
    tmp: *mut c_void,
    index: *mut c_void,
    heap: *mut c_void,
    ist: *mut c_void,
    run: *mut c_void,
    plans: Vec<*mut c_void>,
    iters: Vec<*mut c_void>,
    arm_has: Vec<bool>,
    arm_pm: Vec<CSiftPageMatch>,
    page: CSiftPageMatch,
    word: c_int,
    scored: bool,
    rank: *mut c_void,
    vis: *mut c_void,
    info: *mut c_void,
    estate: *mut c_void,
    slot: *mut c_void,
}

unsafe extern "C" fn drop_agg_text_mem(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` came from `Box::into_raw(Box<RsAggText>)`.
        let _ = unsafe { Box::from_raw(ptr.cast::<RsAggText>()) };
    }
}

fn empty_page_match() -> CSiftPageMatch {
    CSiftPageMatch {
        blk: 0,
        offmask: [0; SIFT_OFFMASK_WORDS],
        sure: [0; SIFT_OFFMASK_WORDS],
        attr_sure: [0; SIFT_OFFMASK_WORDS],
        recheck: false,
    }
}

struct TextRecheckCtx {
    t: *mut RsAggText,
    plan: *mut c_void,
}

unsafe extern "C" fn text_row_cb(
    arg: *mut c_void,
    blk: u32,
    off: c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` points to `TextRecheckCtx`; `t` is valid.
    let rc = unsafe { &*arg.cast::<TextRecheckCtx>() };
    let t = unsafe { &*rc.t };
    let mut o = [0u64; 8];
    let sw_in = [ptr_u64(t.tmp), 0, 0, 0, 0, 0, 0, 0, 0, 0];
    // SAFETY: wraps PG `MemoryContextSwitchTo` under `SIFT_HOST_TRY`.
    let st0 = unsafe { super::pg_leaf::ile_op_raw_err(400, &sw_in, &mut o, err) };
    if st0 != SiftStatus::Ok {
        return st0;
    }
    let old = o[0];
    let inp = [
        1,
        ptr_u64(t.vis),
        ptr_u64(t.heap),
        ptr_u64(t.index),
        ptr_u64(t.info),
        ptr_u64(t.slot),
        ptr_u64(t.estate),
        u64::from(blk),
        off as u64,
        ptr_u64(rc.plan),
    ];
    let mut ro = [0u64; 8];
    // SAFETY: wraps vis fetch + doc extract + recheck under `SIFT_HOST_TRY`.
    let st = unsafe { super::pg_leaf::ile_op_raw_err(416, &inp, &mut ro, err) };
    let sw_back = [old, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut dummy = [0u64; 8];
    // SAFETY: restores old memory context.
    let _ = unsafe { super::pg_leaf::ile_op_raw_err(400, &sw_back, &mut dummy, err) };
    let rst = [2, ptr_u64(t.tmp), 0, 0, 0, 0, 0, 0, 0, 0];
    // SAFETY: resets temp context.
    let _ = unsafe { super::pg_leaf::ile_op_raw_err(405, &rst, &mut dummy, err) };
    if st == SiftStatus::Ok {
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ro[0] != 0 };
    }
    st
}

fn text_arm_next(t: &mut RsAggText, i: usize) -> Result<(), SiftError> {
    let has = ile_op_bool(415, &[6, ptr_u64(t.iters[i]), ptr_u64(&mut t.arm_pm[i])])?;
    t.arm_has[i] = has;
    if has && t.arm_pm[i].recheck {
        let mut rc = TextRecheckCtx {
            t: ptr::from_mut(t),
            plan: t.plans[i],
        };
        let pm = &raw mut t.arm_pm[i];
        host_try(|eb| {
            // SAFETY: `pm`, `rc`, `text_row_cb`, and `eb` are valid.
            unsafe { sift_rs_text_recheck_page(pm, (&raw mut rc).cast(), text_row_cb, eb) }
        })?;
    }
    Ok(())
}

unsafe extern "C" fn text_rank_verify(
    arg: *mut c_void,
    tid: *mut c_void,
    want_doc: bool,
    doc: *mut *mut c_void,
) -> bool {
    ile_pg_entry!(false, {
        if !want_doc {
            // SAFETY: caller provides writable `doc`.
            unsafe { *doc = ptr::null_mut() };
            return Ok(true);
        }
        // SAFETY: `arg` points to `RsAggText`.
        let t = unsafe { &*arg.cast::<RsAggText>() };
        let old = mcxt_switch(t.tmp)?;
        let res = ile_op_raw(
            416,
            &[
                2,
                ptr_u64(t.vis),
                ptr_u64(t.heap),
                ptr_u64(t.index),
                ptr_u64(t.slot),
                ptr_u64(t.estate),
                ptr_u64(tid),
                ptr_u64(t.info),
            ],
        );
        let _ = mcxt_switch(old);
        let w = res?;
        if w[0] == 0 {
            ile_op(405, &[2, ptr_u64(t.tmp)])?;
            // SAFETY: `doc` is writable.
            unsafe { *doc = ptr::null_mut() };
            return Ok(false);
        }
        // SAFETY: `doc` is writable.
        unsafe { *doc = u64_ptr(w[1]) };
        Ok(true)
    })
}

unsafe extern "C" fn text_union_next(arg: *mut c_void, key: *mut u64, score: *mut f32) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `score` is writable; `arg` points to `RsAggText`.
        unsafe { *score = 0.0 };
        let t = unsafe { &mut *arg.cast::<RsAggText>() };
        while !ile_op_bool(
            415,
            &[10, ptr_u64(&mut t.page), ptr_u64(&mut t.word), ptr_u64(key)],
        )? {
            let n = t.plans.len();
            let mut matched = vec![0i32; n.max(1)];
            let mut nm: c_int = 0;
            // SAFETY: slices match `n`.
            let ok = unsafe {
                sift_rs_text_union_pick(
                    n as c_int,
                    t.arm_has.as_ptr(),
                    t.arm_pm.as_ptr(),
                    &mut t.page,
                    matched.as_mut_ptr(),
                    &mut nm,
                )
            };
            if !ok {
                return Ok(false);
            }
            for &idx in &matched[..(nm.max(0) as usize)] {
                text_arm_next(t, idx as usize)?;
            }
            t.word = 0;
        }
        Ok(true)
    })
}

unsafe extern "C" fn text_scored_next(arg: *mut c_void, key: *mut u64, score: *mut f32) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `arg` points to `RsAggText`.
        let t = unsafe { &mut *arg.cast::<RsAggText>() };
        if t.rank.is_null() {
            return Ok(false);
        }
        let ok = ile_op_bool(415, &[11, ptr_u64(t.rank), ptr_u64(key), ptr_u64(score)])?;
        if !t.tmp.is_null() {
            ile_op(405, &[2, ptr_u64(t.tmp)])?;
        }
        Ok(ok)
    })
}

fn text_heap_begin(
    t: &mut RsAggText,
    heap: *mut c_void,
    snap: *mut c_void,
    plan: *const c_void,
) -> Result<(), SiftError> {
    let w = ile_op_raw(
        416,
        &[
            0,
            ptr_u64(heap),
            ptr_u64(t.index),
            ptr_u64(snap),
            ptr_u64(plan),
        ],
    )?;
    t.vis = u64_ptr(w[0]);
    t.heap = heap;
    t.info = u64_ptr(w[1]);
    t.estate = u64_ptr(w[2]);
    t.slot = u64_ptr(w[3]);
    t.tmp = ile_op_ptr(405, &[0, ptr_u64(t.cx), 3])?;
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_text_open(
    spec: *const CSiftAggSpec,
    heap: *mut c_void,
    snap: *mut c_void,
    parent: *mut c_void,
) -> *mut c_void {
    ile_pg_entry!(ptr::null_mut(), {
        let cx = ile_op_ptr(405, &[0, ptr_u64(parent), 2])?;
        let old = mcxt_switch(cx)?;
        let res = (|| -> Result<*mut c_void, SiftError> {
            // SAFETY: caller passes valid `spec`.
            let sp = unsafe { &*spec };
            let index = ile_op_ptr(
                411,
                &[2, u64::from(sp.text_indexoid), (ACCESS_SHARE_LOCK as u64)],
            )?;
            ile_op(411, &[6, ptr_u64(index)])?;
            let ist = ile_op_ptr(415, &[0, ptr_u64(index), ptr_u64(cx)])?;
            let narms = list_len(sp.text_queries)?.max(0) as usize;
            let scored = ile_op_bool(415, &[1, ptr_u64(spec)])?;
            let t = Box::new(RsAggText {
                own: ptr::null_mut(),
                cx,
                tmp: ptr::null_mut(),
                index,
                heap: ptr::null_mut(),
                ist,
                run: ptr::null_mut(),
                plans: vec![ptr::null_mut(); narms],
                iters: vec![ptr::null_mut(); narms],
                arm_has: vec![false; narms],
                arm_pm: vec![empty_page_match(); narms],
                page: empty_page_match(),
                word: SIFT_OFFMASK_WORDS as c_int,
                scored,
                rank: ptr::null_mut(),
                vis: ptr::null_mut(),
                info: ptr::null_mut(),
                estate: ptr::null_mut(),
                slot: ptr::null_mut(),
            });
            let raw = Box::into_raw(t);
            let own = ile_op_ptr(
                404,
                &[
                    ptr_u64(cx),
                    ptr_u64(raw),
                    drop_agg_text_mem as *const () as usize as u64,
                    0,
                ],
            )?;
            // SAFETY: `raw` is exclusively owned here and registered with `cx`.
            let tr = unsafe { &mut *raw };
            tr.own = own;
            if scored {
                if narms != 1 {
                    return Err(SiftError::Invariant {
                        msg: "sift agg text score requires a single query arm".to_owned(),
                    });
                }
                let arm0 = list_nth(sp.text_queries, 0)?;
                let plan = ile_op_ptr(415, &[2, ptr_u64(ist), ptr_u64(arm0), SIFT_BIND_SCORE])?;
                tr.plans[0] = plan;
                if !plan.is_null() {
                    if ile_op_bool(415, &[3, ptr_u64(plan)])? {
                        text_heap_begin(tr, heap, snap, plan)?;
                    }
                    tr.rank = ile_op_ptr(
                        415,
                        &[
                            4,
                            ptr_u64(plan),
                            text_rank_verify as *const () as usize as u64,
                            ptr_u64(raw),
                        ],
                    )?;
                }
            } else {
                for i in 0..narms {
                    let armi = list_nth(sp.text_queries, i as i32)?;
                    let plan = ile_op_ptr(415, &[2, ptr_u64(ist), ptr_u64(armi), 0])?;
                    tr.plans[i] = plan;
                    if plan.is_null() {
                        continue;
                    }
                    if tr.slot.is_null() && ile_op_bool(415, &[3, ptr_u64(plan)])? {
                        text_heap_begin(tr, heap, snap, plan)?;
                    }
                    tr.iters[i] = ile_op_ptr(415, &[5, ptr_u64(plan)])?;
                    text_arm_next(tr, i)?;
                }
            }
            tr.run = ile_op_ptr(415, &[7, ptr_u64(cx)])?;
            Ok(raw.cast())
        })();
        let _ = mcxt_switch(old);
        res
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_text_chunk(arg: *mut c_void, bridge: *mut *const c_void) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `arg` points to `RsAggText`.
        let t = unsafe { &mut *arg.cast::<RsAggText>() };
        let next_fn = if t.scored {
            text_scored_next as *const () as usize as u64
        } else {
            text_union_next as *const () as usize as u64
        };
        if !ile_op_bool(
            415,
            &[
                8,
                ptr_u64(t.run),
                next_fn,
                ptr_u64(arg),
                u64::from(t.scored),
            ],
        )? {
            return Ok(false);
        }
        let br = ile_op_ptr(415, &[9, ptr_u64(t.run)])?;
        // SAFETY: `bridge` is writable.
        unsafe { *bridge = br.cast_const() };
        Ok(true)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_text_close(ptr: *mut c_void) {
    ile_pg_entry!((), {
        if ptr.is_null() {
            return Ok(());
        }
        // SAFETY: `ptr` came from `sift_agg_text_open`.
        let t = unsafe { &*ptr.cast::<RsAggText>() };
        if !t.own.is_null() {
            ile_op(404, &[ptr_u64(t.own), 0, 0, 1])?;
        }
        if !t.rank.is_null() {
            ile_op(416, &[3, ptr_u64(t.rank), 0, 0, 0, 0, 0, 0])?;
        }
        for &it in &t.iters {
            if !it.is_null() {
                ile_op(416, &[3, 0, ptr_u64(it), 0, 0, 0, 0, 0])?;
            }
        }
        ile_op(
            416,
            &[
                3,
                0,
                0,
                ptr_u64(t.slot),
                ptr_u64(t.estate),
                ptr_u64(t.vis),
                ptr_u64(t.run),
                ptr_u64(t.ist),
            ],
        )?;
        let index = t.index;
        let cx = t.cx;
        // SAFETY: ownership was disarmed above; drop Rust `Box` before deleting PG context.
        unsafe { drop(Box::from_raw(ptr.cast::<RsAggText>())) };
        ile_op(411, &[3, ptr_u64(index), (ACCESS_SHARE_LOCK as u64)])?;
        ile_op(405, &[3, ptr_u64(cx)])?;
        Ok(())
    })
}
