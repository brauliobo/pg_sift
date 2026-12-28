use super::native;
use super::util::{sift_agg_rel_card_leaf, sift_agg_rel_card_view};
use crate::abi::consts::{ACCESS_SHARE_LOCK, PARAM_EXTERN, RELKIND_INDEX};
use crate::hooks::pg_fields;
use crate::hooks::{
    SiftRsPeriodicWindowsRangesArgs, sift_rs_periodic_field_window, sift_rs_periodic_span_ok,
    sift_rs_periodic_to_char_window, sift_rs_periodic_windows_ranges,
};
use crate::hooks::{
    sift_rs_agg_search_key_first_cmp, sift_rs_text_recheck_page, sift_rs_text_union_pick,
};
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_BOOLEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_VAR,
    copy_object, expr_type, list_append, list_len, list_nth, mcxt_switch, node_tag, pg_alloc_in,
    pg_free, pg_globals, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::consts::{
    F_DATE_PART_TEXT_TIMESTAMP, F_DATE_PART_TEXT_TIMESTAMPTZ, F_EXTRACT_TEXT_TIMESTAMP,
    F_EXTRACT_TEXT_TIMESTAMPTZ, OR_EXPR,
};
use crate::plan::host::client;
use core::ffi::{c_char, c_int, c_void};
use core::mem;
use core::ptr;
use core::sync::atomic;
use sift_abi::PgList;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::{TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_misc;
use sift_pg_agg_abi::core_periodic::{CSiftAggRange, CSiftAggRangeSet, PeriodicHostOps};
use sift_pg_agg_abi::f1_abi_src::SiftAggInputC;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_bm25::eval_abi::CSiftPageMatch;
use sift_pg_core::sys::crt::host_cb as native_ast;
const F_TO_CHAR_TIMESTAMPTZ_TEXT: u32 = 1770;
const F_TO_CHAR_TIMESTAMP_TEXT: u32 = 2049;
use crate::abi::consts::BT_EQUAL_STRATEGY;
use crate::plan::consts::SIFT_BIND_SCORE;
/* ---- 1. Periodic calendar ranges ---- */
struct PeriodicStep {
    f: *mut sift_abi::PgNode,
    ttype: u32,
    operand: u64,
    calls: *mut sift_abi::PgNode,
}
unsafe extern "C" fn per_step_cmp_cb(
    ctx: *mut c_void,
    x: i64,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let s = &*ctx.cast::<PeriodicStep>();
        let mut o = [0u64; 8];
        let st = native::sift_ile_compare(s.f as *mut _, s.operand, x as u64, o.as_mut_ptr(), err);
        if st == SiftStatus::Ok {
            *out = o[0] as i64 as i32;
        }
        st
    }
}
unsafe fn per_win_step(
    ctx: *mut sift_abi::PgNode,
    win: c_int,
    val: i64,
    next: u64,
    out: &mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let s = &*ctx.cast::<PeriodicStep>();
        let mut o = [0u64; 8];
        let st = native::sift_ile_step(
            u64::from(s.ttype),
            win as i64 as u64,
            val as u64,
            next,
            o.as_mut_ptr(),
            err,
        );
        if st == SiftStatus::Ok {
            *out = o[0] as i64;
        }
        st
    }
}
unsafe extern "C" fn per_wstart_cb(
    ctx: *mut c_void,
    win: c_int,
    x: i64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { per_win_step(ctx.cast(), win, x, 0, &mut *(out), &mut *err) }
}
unsafe extern "C" fn per_wnext_cb(
    ctx: *mut c_void,
    win: c_int,
    ws: i64,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { per_win_step(ctx.cast(), win, ws, 1, &mut *(out), &mut *err) }
}
unsafe extern "C" fn per_reset_cb(ctx: *mut c_void) {
    let s = unsafe { &*ctx.cast::<PeriodicStep>() };
    let _ = leaf::reset_context(s.calls);
}
pub unsafe extern "C" fn sift_agg_periodic_ranges(
    keep: *mut sift_abi::HostMemCtx,
    clause: *const c_void,
    relid: u32,
    params: *mut c_void,
    inp: *mut SiftAggInputC,
    out: *mut CSiftAggRangeSet,
) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            if node_tag(clause.cast())? != TAG_OPEXPR {
                return Ok(false);
            }
            let op_args = pg_fields::op_args(clause.cast()).cast::<c_void>();
            if list_len(op_args.cast_const().cast())? != 2 {
                return Ok(false);
            }
            let mut l = list_nth(op_args.cast_const().cast(), 0)?;
            let mut r = list_nth(op_args.cast_const().cast(), 1)?;
            if node_tag(l)? != TAG_FUNCEXPR {
                mem::swap(&mut l, &mut r);
            }
            if node_tag(l)? != TAG_FUNCEXPR {
                return Ok(false);
            }
            let f_args = pg_fields::func_args(l.cast());
            if list_len(f_args)? != 2 {
                return Ok(false);
            }
            let fid = pg_fields::function(l.cast()) as u32;
            let (x, ttype, win, year4) = match fid {
                F_TO_CHAR_TIMESTAMP_TEXT | F_TO_CHAR_TIMESTAMPTZ_TEXT => {
                    let k = list_nth(f_args, 1)?;
                    if node_tag(k)? != TAG_CONST || (pg_fields::const_info(k.cast()) >> 32) != 0 {
                        return Ok(false);
                    }
                    let s = native::text_ptr(k as *mut _)?.cast::<c_char>();
                    let mut y4 = false;
                    let w = sift_rs_periodic_to_char_window(s, &mut y4);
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
                    if node_tag(k)? != TAG_CONST || (pg_fields::const_info(k.cast()) >> 32) != 0 {
                        return Ok(false);
                    }
                    let s = native::text_ptr(k as *mut _)?.cast::<c_char>();
                    let w = sift_rs_periodic_field_window(s);
                    pg_free(s.cast())?;
                    if w == 0 {
                        return Ok(false);
                    }
                    let tt = if fid == F_EXTRACT_TEXT_TIMESTAMP || fid == F_DATE_PART_TEXT_TIMESTAMP
                    {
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
            let vv = pg_fields::var_info(var.cast());
            let vno = (vv & 0xffff) as u32;
            let vlup = ((vv >> 32) & 0xffff) as u32;
            let vtype = pg_fields::var_type(var.cast()) as u32;
            if vno != relid || vlup != 0 || vtype != ttype {
                return Ok(false);
            }
            let f_copy = copy_object(l)?;
            let fc_args = pg_fields::func_args(f_copy.cast());
            let zero_ts =
                native::constant_ptr(u64::from(ttype), (-1i32) as i64 as u64, 0, 8, 0, 0, 1)?;
            client::list_replace(fc_args.cast(), x as i64, zero_ts);
            let res_t = pg_fields::result_type(f_copy.cast()) as u32;
            let opno = pg_fields::operator(clause.cast()) as u32;
            let icoll = pg_fields::op_collation(clause.cast()) as u32;
            if res_t == TEXTOID && native_ast::byte_equal(u32::from(icoll))? == 0 {
                return Ok(false);
            }
            let opf = leaf::default_family(res_t)?;
            if native_ast::strategy(u32::from(opno), (opf) as u32)? != BT_EQUAL_STRATEGY {
                return Ok(false);
            }
            let (operand, isnull) = if node_tag(r)? == TAG_CONST {
                let kv = pg_fields::const_info(r.cast());
                let nul = (kv >> 32) != 0;
                let val = if nul {
                    0
                } else {
                    native::const_info_raw(r as *mut _)?[2]
                };
                let raw_val = leaf::constant_value(r)?;
                let _ = val;
                (raw_val, nul)
            } else if node_tag(r)? == TAG_PARAM {
                let pw = native::param_raw(r as *mut _, params.cast(), core::ptr::null_mut())?;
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
            let slot = leaf::add_var(inp.cast(), var)? as i64 as i32;
            if slot < 0 {
                return Ok(false);
            }
            let (is_table, indexoid, col_attno) = {
                let i = &*inp;
                (i.is_table, i.indexoid, i.col[slot as usize].attno)
            };
            if is_table {
                return Ok(false);
            }
            let view = sift_agg_rel_card_view(indexoid, false);
            if view.is_null() {
                return Ok(false);
            }
            let leaf = sift_agg_rel_card_leaf(indexoid, c_int::from(col_attno) - 1);
            if leaf < 0 {
                return Ok(false);
            }
            let cw = native::card_raw(view as *mut _, leaf as u64)?;
            if cw[0] == 0 {
                return Ok(false);
            }
            let (total_rows, null_rows, min_i64, max_i64) =
                (cw[1], cw[2], cw[3] as i64, cw[4] as i64);
            if total_rows <= null_rows
                || min_i64 > max_i64
                || !sift_rs_periodic_span_ok(win, min_i64, max_i64)
            {
                return Ok(false);
            }
            if year4 {
                let t0 = native::timestamp_raw(min_i64 as u64)?;
                let t1 = native::timestamp_raw(max_i64 as u64)?;
                let y0 = t0[1] as i64;
                let y1 = t1[1] as i64;
                if t0[0] == 0 || y0 < 1001 || t1[0] == 0 || y1 > 9998 {
                    return Ok(false);
                }
            }
            let mut cuts: Vec<i64> = Vec::new();
            if ttype == TIMESTAMPTZOID {
                cuts.resize(4096, 0);
                let ncut = native::transitions(
                    min_i64 as u64,
                    max_i64 as u64,
                    cuts.as_mut_ptr().cast::<c_void>().cast(),
                    4096,
                )? as i64;
                if ncut < 0 {
                    return Ok(false);
                }
                cuts.truncate(ncut as usize);
            }
            let ranges_ptr = pg_alloc_in(keep, (256 + 2) * mem::size_of::<CSiftAggRange>(), false)?
                .cast::<CSiftAggRange>();
            *out = CSiftAggRangeSet {
                nranges: 0,
                range: ranges_ptr,
                periodic: true,
            };
            let calls_cx = native::reset_ptr(1, 0, 0)?;
            let old = mcxt_switch(calls_cx.cast())?;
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
            let run_res = sift_pg_base::guard::call_host(|__err| {
                sift_rs_periodic_windows_ranges(SiftRsPeriodicWindowsRangesArgs {
                    ops: &hops,
                    win,
                    slot,
                    min: min_i64,
                    max: max_i64,
                    cuts: opt_slice(
                        if cuts.is_empty() {
                            ptr::null()
                        } else {
                            cuts.as_ptr()
                        },
                        (cuts.len() as i32) as usize,
                    ),
                    ncut: cuts.len() as i32,
                    out,
                    ok_out: &mut ok,
                    err: __err,
                })
            });
            let _ = mcxt_switch(old);
            let _ = leaf::delete_context(calls_cx);
            run_res?;
            Ok(ok)
        })
    }
}
/* ---- 2. BM25 text bridge ---- */
pub(crate) fn text_index_ok(ix: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let cat = native::catalog_raw()?;
    let w = native::index_info_raw(ix as *mut _)?;
    let flags = w[5];
    Ok(w[0] == cat[0] && (flags & 1) == 0 && ((flags & 2) == 0 || (flags & 4) != 0))
}
fn text_query_given(q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    match node_tag(q)? {
        TAG_PARAM => {
            let pv = native_ast::param(q.cast());
            Ok((pv & 0xff) == u64::from(PARAM_EXTERN) && (pv >> 32) as u32 == TEXTOID)
        }
        TAG_CONST => {
            let kv = pg_fields::const_info(q.cast());
            Ok((kv >> 32) == 0 && (kv as u32) == TEXTOID)
        }
        _ => Ok(false),
    }
}
pub unsafe extern "C" fn sift_agg_text_match(
    rel: *mut c_void,
    ri: *mut c_void,
    branches: *mut *mut PgList,
) -> *mut c_void {
    unsafe {
        ile_pg_entry!(ptr::null_mut(), {
            *branches = ptr::null_mut();
            let rw = native::rel_paths_raw(rel as *mut _)?;
            let ixs = u64_ptr::<c_void>(rw[0]);
            let nix = list_len(ixs.cast_const().cast())?;
            let mut has_text_idx = false;
            for i in 0..nix {
                if text_index_ok(list_nth(ixs.cast_const().cast(), i)?)? {
                    has_text_idx = true;
                    break;
                }
            }
            if !has_text_idx {
                return Ok(ptr::null_mut());
            }
            let clause = u64_ptr::<c_void>(native::restriction_raw(ri as *mut _)?[0]);
            let is_or = node_tag(clause.cast_const().cast())? == TAG_BOOLEXPR
                && native_ast::bool_kind(clause.cast()) == OR_EXPR;
            let clauses = if is_or {
                u64_ptr::<c_void>(native_ast::bool_args(clause.cast()))
            } else {
                list_append(ptr::null_mut(), clause.cast())?.cast()
            };
            let nc = list_len(clauses.cast_const().cast())?;
            let mut text: *mut sift_abi::PgNode = ptr::null_mut();
            let mut out_br: *mut PgList = ptr::null_mut();
            for c in 0..nc {
                let branch = list_nth(clauses.cast_const().cast(), c)?;
                let mut found: *mut sift_abi::PgNode = ptr::null_mut();
                let mut q: *mut sift_abi::PgNode = ptr::null_mut();
                for i in 0..nix {
                    let ix = list_nth(ixs.cast_const().cast(), i)?;
                    let ixw = native::index_info_raw(ix as *mut _)?;
                    if text_index_ok(ix)?
                        && leaf::relation_kind(ixw[1])? == u64::from(RELKIND_INDEX)
                    {
                        let mw = native::match_raw(branch as *mut _, ix as *mut _)?;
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
            *branches = out_br;
            Ok(text.cast())
        })
    }
}
fn text_clause_impl(
    rel: *mut sift_abi::PgNode,
    ri: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let cat = native::catalog_raw()?;
    let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
    let clause = u64_ptr::<c_void>(native::restriction_raw(ri as *mut _)?[0]);
    for i in 0..list_len(ixs.cast_const().cast())? {
        let ix = list_nth(ixs.cast_const().cast(), i)?;
        let ixw = native::index_info_raw(ix as *mut _)?;
        if ixw[0] == cat[0]
            && (ixw[5] & 1) == 0
            && native::match_raw(clause as *mut _, ix as *mut _)?[0] != 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe extern "C" fn sift_agg_text_clause(rel: *mut c_void, ri: *mut c_void) -> bool {
    ile_pg_entry!(false, { text_clause_impl(rel.cast(), ri.cast()) })
}
pub unsafe extern "C" fn sift_agg_search_key_first(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut c_void,
    postings: f64,
) -> bool {
    ile_pg_entry!(false, {
        if core_misc::sift_agg_force.load(atomic::Ordering::Relaxed) {
            return Ok(false);
        }
        let rw = native::rel_info_raw(rel as *mut _)?;
        let relid = rw[0] as u32;
        let tuples = f64::from_bits(rw[4]);
        let br = u64_ptr::<c_void>(rw[6]);
        let mut own: *mut PgList = ptr::null_mut();
        for i in 0..list_len(br.cast_const().cast())? {
            let ri = list_nth(br.cast_const().cast(), i)?;
            if !text_clause_impl(rel.cast(), ri)? {
                own = list_append(own, ri)?;
            }
        }
        let g = pg_globals()?;
        if own.is_null() || (!g.enable_indexscan && !g.enable_bitmapscan) {
            return Ok(false);
        }
        let cat = native::catalog_raw()?;
        let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
        let mut by_key = false;
        'outer: for i in 0..list_len(ixs.cast_const().cast())? {
            let ix = list_nth(ixs.cast_const().cast(), i)?;
            let ixw = native::index_info_raw(ix as *mut _)?;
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
            for j in 0..list_len(own.cast())? {
                let ri = list_nth(own.cast(), j)?;
                let cl = u64_ptr::<c_void>(native::restriction_raw(ri as *mut _)?[0]);
                let mut col: *mut sift_abi::PgNode = ptr::null_mut();
                let mut other: *mut sift_abi::PgNode = ptr::null_mut();
                match node_tag(cl.cast_const().cast())? {
                    TAG_NULLTEST => {
                        col = u64_ptr(native_ast::null_arg(cl.cast()));
                    }
                    TAG_OPEXPR => {
                        let oargs = pg_fields::op_args(cl.cast()).cast::<c_void>();
                        let opno = pg_fields::operator(cl.cast()) as u32;
                        if list_len(oargs.cast_const().cast())? == 2
                            && native::family_contains_bool(u64::from(opno), u64::from(opf0))?
                        {
                            let a0 = list_nth(oargs.cast_const().cast(), 0)?;
                            let a1 = list_nth(oargs.cast_const().cast(), 1)?;
                            if node_tag(a0)? == TAG_VAR
                                && (pg_fields::var_info(a0.cast()) & 0xffff) as u32 == relid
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
                    let vv = pg_fields::var_info(col.cast());
                    let vno = (vv & 0xffff) as u32;
                    let vatt = ((vv >> 16) & 0xffff) as i16;
                    if vno == relid && vatt == key0 {
                        let ok_other = if other.is_null() {
                            true
                        } else {
                            let vnos = native::varnos_ptr(root as *mut _, other as *mut _)?;
                            !native::bitmap_bool(vnos, 1, u64::from(relid))?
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
        let sel = native::selectivity_f64(root as *mut _, own as *mut _, u64::from(relid))?;
        Ok(sift_rs_agg_search_key_first_cmp(tuples, sel, postings))
    })
}
/* ---- BM25 text execution state ---- */
struct RsAggText {
    own: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
    tmp: *mut sift_abi::PgNode,
    index: *mut HostRel,
    heap: *mut HostRel,
    ist: *mut sift_abi::PgNode,
    run: *mut sift_abi::PgNode,
    plans: Vec<*mut sift_abi::PgNode>,
    iters: Vec<*mut sift_abi::PgNode>,
    arm_has: Vec<bool>,
    arm_pm: Vec<CSiftPageMatch>,
    page: CSiftPageMatch,
    word: c_int,
    scored: bool,
    rank: *mut sift_abi::PgNode,
    vis: *mut sift_abi::PgNode,
    info: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
    slot: *mut sift_abi::PgNode,
}
unsafe extern "C" fn drop_agg_text_mem(ptr: *mut c_void) {
    if !ptr.is_null() {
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
    plan: *mut sift_abi::PgNode,
}
unsafe fn text_row_cb(
    arg: *mut c_void,
    blk: u32,
    off: c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rc = &*arg.cast::<TextRecheckCtx>();
        let t = &*rc.t;
        let mut o = [core::ptr::null_mut::<sift_abi::PgNode>(); 8];
        let st0 = native::sift_ile_switch(t.tmp as *mut _, o.as_mut_ptr().cast());
        sift_pg_base::try_status!(st0);
        let old = o[0];
        let mut ro = [0u64; 8];
        let st = native::sift_ile_visibility(
            1,
            (t.vis) as usize as u64,
            t.heap.cast(),
            t.index.cast(),
            t.info,
            t.slot,
            t.estate.cast(),
            u64::from(blk),
            off as u64,
            rc.plan as *mut _,
            ro.as_mut_ptr(),
            err,
        );
        let mut dummy = [0u64; 8];
        let _ = native::sift_ile_switch(old.cast(), dummy.as_mut_ptr());
        let _ = native::sift_ile_reset(2, (t.tmp) as usize as u64, 0, dummy.as_mut_ptr(), err);
        if st == SiftStatus::Ok {
            *ok_out = ro[0] != 0;
        }
        st
    }
}
fn text_arm_next(t: &mut RsAggText, i: usize) -> Result<(), SiftError> {
    let has = native::rank_bool(6, t.iters[i], (&raw mut t.arm_pm[i]).cast(), 0, 0)?;
    t.arm_has[i] = has;
    if has && t.arm_pm[i].recheck {
        let mut rc = TextRecheckCtx {
            t: ptr::from_mut(t),
            plan: t.plans[i],
        };
        let pm = &raw mut t.arm_pm[i];
        unsafe {
            sift_pg_base::host_result!(sift_rs_text_recheck_page(
                pm,
                (&raw mut rc).cast(),
                text_row_cb
            ))
        }?;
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
            unsafe { *doc = ptr::null_mut() };
            return Ok(true);
        }
        let t = unsafe { &*arg.cast::<RsAggText>() };
        let old = mcxt_switch(t.tmp.cast())?;
        let res = native::visibility_raw(
            2,
            t.vis,
            t.heap.cast(),
            t.index.cast(),
            t.slot,
            t.estate.cast(),
            tid.cast(),
            t.info,
            0,
            core::ptr::null_mut(),
        );
        let _ = mcxt_switch(old);
        let w = res?;
        if w[0] == 0 {
            leaf::reset_context(t.tmp)?;
            unsafe { *doc = ptr::null_mut() };
            return Ok(false);
        }
        unsafe { *doc = u64_ptr(w[1]) };
        Ok(true)
    })
}
unsafe extern "C" fn text_union_next(arg: *mut c_void, key: *mut u64, score: *mut f32) -> bool {
    unsafe {
        ile_pg_entry!(false, {
            *score = 0.0;
            let t = &mut *arg.cast::<RsAggText>();
            while !native::rank_bool(
                10,
                (&raw mut t.page).cast(),
                (&raw mut t.word).cast(),
                key.cast::<c_void>(),
                0,
            )? {
                let n = t.plans.len();
                let mut matched = vec![0i32; n.max(1)];
                let mut nm: c_int = 0;
                let ok = sift_rs_text_union_pick(
                    n as i32,
                    t.arm_has.as_ptr(),
                    t.arm_pm.as_ptr(),
                    &mut t.page,
                    opt_slice_mut(matched.as_mut_ptr(), (n as i32).max(0) as usize),
                    &mut nm,
                );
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
}
unsafe extern "C" fn text_scored_next(arg: *mut c_void, key: *mut u64, score: *mut f32) -> bool {
    ile_pg_entry!(false, {
        let t = unsafe { &mut *arg.cast::<RsAggText>() };
        if t.rank.is_null() {
            return Ok(false);
        }
        let ok = native::rank_bool(11, t.rank, key.cast(), score.cast::<c_void>(), 0)?;
        if !t.tmp.is_null() {
            leaf::reset_context(t.tmp)?;
        }
        Ok(ok)
    })
}
fn text_heap_begin(
    t: &mut RsAggText,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    plan: *const sift_abi::PgNode,
) -> Result<(), SiftError> {
    let w = native::visibility_raw(
        0,
        heap,
        t.index.cast(),
        snap.cast(),
        plan.cast_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        0,
        0,
        core::ptr::null_mut(),
    )?;
    t.vis = u64_ptr(w[0]);
    t.heap = heap;
    t.info = u64_ptr(w[1]);
    t.estate = u64_ptr(w[2]);
    t.slot = u64_ptr(w[3]);
    t.tmp = native::reset_ptr(0, t.cx, 3)?;
    Ok(())
}
pub unsafe fn sift_agg_text_open(
    spec: *const CSiftAggSpec,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    parent: *mut sift_abi::HostMemCtx,
) -> *mut sift_abi::PgNode {
    let parent: *mut sift_abi::PgNode = parent.cast();
    unsafe {
        ile_pg_entry!(ptr::null_mut(), {
            let cx = native::reset_ptr(0, parent, 2)?;
            let old = mcxt_switch(cx.cast())?;
            let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
                let sp = &*spec;
                let index =
                    native::close_ptr(2, u64::from(sp.text_indexoid), ACCESS_SHARE_LOCK as u64)?;
                leaf::count_scan(index)?;
                let ist = native::rank_ptr(0, index, cx, 0, 0)?;
                let narms = list_len(sp.text_queries.cast_const().cast())?.max(0) as usize;
                let scored =
                    native::rank_bool(1, spec.cast_mut().cast(), core::ptr::null_mut(), 0, 0)?;
                let t = Box::new(RsAggText {
                    own: ptr::null_mut(),
                    cx,
                    tmp: ptr::null_mut(),
                    index: index.cast(),
                    heap: ptr::null_mut(),
                    ist,
                    run: ptr::null_mut(),
                    plans: vec![ptr::null_mut(); narms],
                    iters: vec![ptr::null_mut(); narms],
                    arm_has: vec![false; narms],
                    arm_pm: vec![empty_page_match(); narms],
                    page: empty_page_match(),
                    word: SIFT_OFFMASK_WORDS as i32,
                    scored,
                    rank: ptr::null_mut(),
                    vis: ptr::null_mut(),
                    info: ptr::null_mut(),
                    estate: ptr::null_mut(),
                    slot: ptr::null_mut(),
                });
                let raw = Box::into_raw(t);
                let own = native::owned_ptr(
                    cx,
                    raw as *mut _,
                    (drop_agg_text_mem as *const ()).cast_mut().cast(),
                    0,
                )?;
                let tr = &mut *raw;
                tr.own = own;
                if scored {
                    if narms != 1 {
                        return Err(SiftError::invariant(
                            "sift agg text score requires a single query arm",
                        ));
                    }
                    let arm0 = list_nth(sp.text_queries.cast_const().cast(), 0)?;
                    let plan = native::rank_ptr(2, ist, arm0, SIFT_BIND_SCORE, 0)?;
                    tr.plans[0] = plan;
                    if !plan.is_null() {
                        if native::rank_bool(3, plan, core::ptr::null_mut(), 0, 0)? {
                            text_heap_begin(tr, heap, snap, plan)?;
                        }
                        tr.rank = native::rank_ptr(
                            4,
                            plan,
                            (text_rank_verify as *const ()).cast_mut().cast(),
                            raw.cast::<c_void>(),
                            0,
                        )?;
                    }
                } else {
                    for i in 0..narms {
                        let armi = list_nth(sp.text_queries.cast_const().cast(), i as i32)?;
                        let plan = native::rank_ptr(2, ist, armi, 0, 0)?;
                        tr.plans[i] = plan;
                        if plan.is_null() {
                            continue;
                        }
                        if tr.slot.is_null()
                            && native::rank_bool(3, plan, core::ptr::null_mut(), 0, 0)?
                        {
                            text_heap_begin(tr, heap, snap, plan)?;
                        }
                        tr.iters[i] = native::rank_ptr(5, plan, core::ptr::null_mut(), 0, 0)?;
                        text_arm_next(tr, i)?;
                    }
                }
                tr.run = native::rank_ptr(7, cx, core::ptr::null_mut(), 0, 0)?;
                Ok(raw.cast())
            })();
            let _ = mcxt_switch(old);
            res
        })
    }
}
pub unsafe extern "C" fn sift_agg_text_chunk(
    arg: *mut c_void,
    bridge: *mut *const sift_abi::handles::SiftTidBridge,
) -> bool {
    let bridge: *mut *const sift_abi::PgNode = bridge.cast();
    unsafe {
        ile_pg_entry!(false, {
            let t = &mut *arg.cast::<RsAggText>();
            let next_fn = if t.scored {
                (text_scored_next as *const ()).cast_mut().cast::<c_void>()
            } else {
                (text_union_next as *const ()).cast_mut().cast::<c_void>()
            };
            if !native::rank_bool(8, t.run, next_fn.cast(), arg, u64::from(t.scored))? {
                return Ok(false);
            }
            let br = native::rank_ptr(9, t.run, core::ptr::null_mut(), 0, 0)?;
            *bridge = br.cast_const();
            Ok(true)
        })
    }
}
pub unsafe fn sift_agg_text_close(ptr: *mut sift_abi::PgNode) {
    unsafe {
        ile_pg_entry!((), {
            if ptr.is_null() {
                return Ok(());
            }
            let t = &*ptr.cast::<RsAggText>();
            if !t.own.is_null() {
                leaf::disown(t.own)?;
            }
            if !t.rank.is_null() {
                native::visibility(
                    3,
                    t.rank,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    0,
                    0,
                    core::ptr::null_mut(),
                )?;
            }
            for &it in &t.iters {
                if !it.is_null() {
                    native::visibility(
                        3,
                        0,
                        it,
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        0,
                        0,
                        core::ptr::null_mut(),
                    )?;
                }
            }
            native::visibility(
                3,
                0,
                core::ptr::null_mut(),
                t.slot,
                t.estate.cast(),
                t.vis,
                t.run,
                t.ist,
                0,
                core::ptr::null_mut(),
            )?;
            let (index, cx) = (t.index, t.cx);
            drop(Box::from_raw(ptr.cast::<RsAggText>()));
            leaf::close_index(index.cast(), ACCESS_SHARE_LOCK as u64)?;
            leaf::delete_context(cx)?;
            Ok(())
        })
    }
}
