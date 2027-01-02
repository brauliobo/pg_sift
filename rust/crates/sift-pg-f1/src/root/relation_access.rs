use crate::abi::F1SchemaView;
use crate::abi::bm::{SIFT_COL_FORMAT_KINDS, SIFT_COL_MAX_COLS, SIFT_COLK_GROUP, SIFT_SEG_IMMUTABLE};
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::abi::pg_req::{
    RootColumn, RootDescriptor, RootFormat, RootLimit, RootOptions, RootQuery, RootStats, RootWriteBuffer,
};
use crate::abi::src::SiftColIndexStatsC;
use crate::bm25::SiftSegEntry;
use crate::common::alloc_huge_in;
use crate::core::store_card::SiftColZonesC;
use crate::kll::SiftKllSpecCol;
use crate::maint::merge::exec::SIFT_SEG_ROOTS;
use crate::pagg::opt::{sift_cpagg_auto_list, sift_cpagg_leaf_list};
use crate::pagg::opt_parse::{
    sift_cpagg_calendar_apply, sift_cpagg_rollup_apply, sift_cpagg_rows_apply, sift_cpagg_spec_parse,
};
use crate::pagg::types::{SiftCPaggCensusC, SiftCPaggSpecC};
use crate::root::am::{batch_hook_impl, sift_col_format_minor, stmt_note_impl};
use crate::root::pg_callbacks::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, cstr_of, opt_cstr, pg_error, pg_option_err, rel_meta_info,
    xid_op,
};
use crate::root::rel::F1RelOptions;
use crate::root::supersede::{is_speculative_impl, supersede_impl};

use crate::seg::zone_prune::leaf_stats_init;
use crate::seg::{SIFT_COL_ZONE_SAMPLE, SiftColLeafStatsC};
use crate::table::col::api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::table::col::gorder::meta::{
    sift_cgord_layout_parse, sift_cgord_leaf_array_ok, sift_cgord_leaf_ok, sift_cgord_leaf_text,
};
use crate::table::col::point::sift_cpoint_spec_parse;
use crate::table::col::runs::sift_crun_leaf_ok;
use crate::table::col::setsum::sift_cset_keys_parse;
use crate::track::INVALID_OID;
use crate::wbuf::core_wbuf::{sift_cwbuf_jnull, sift_cwbuf_overflow};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::abi::CItemPointerData;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg_leaf;
use std::sync::atomic::Ordering;
const F1_SEG_TOMB: u8 = 4;
pub use sift_pg_col::host::types::SiftColPreStatsC;
fn col_opt_err_rs(opt: &'static CStr, val: Option<&CStr>, err: &CStr) -> Result<(), SiftError> {
    let eb = err.to_bytes();
    if eb.starts_with(b"invalid list of column names:") {
        let es = core::str::from_utf8(eb).unwrap_or("");
        return pg_error(ERRCODE_INVALID_PARAM, es, None, None);
    }
    pg_option_err(opt, val, err)
}
pub(super) fn relops_init_prepare_rs<'a>(
    index: &'a HostRel,
    r: &'a sift_abi::handles::SiftColRel,
    names: PgRef<'_, Option<PgRef<'_, c_char>>>,
) -> Result<(F1RelOptions<'a>, u32, u32, u32), SiftError> {
    unsafe {
        let _r_cp =
            pg_leaf!(RootColumn; i32s_0: 1, p0: index.as_ptr(), p1: r.as_ptr(), p2: names.as_ptr()).try_run()?;
        let r_rel = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr(), p1: r.as_ptr()).try_run()?;
        let schema: *const SiftColSchema = r_rel.p3.cast();
        let pagg: *mut SiftCPaggSpecC = r_rel.p4.cast();
        let names_c = names.as_ptr().cast::<*const c_char>();
        let parsers: [(
            &'static CStr,
            i32,
            fn(
                Option<&str>,
                Option<F1SchemaView<'_>>,
                crate::pagg::opt_parse::ColNames<'_>,
                Option<&mut SiftCPaggSpecC>,
            ) -> Result<(), String>,
        ); 4] = [
            (c"preagg", 6, sift_cpagg_spec_parse),
            (c"rollup_leaves", 7, sift_cpagg_rollup_apply),
            (c"rollup_columns", 8, sift_cpagg_rows_apply),
            (c"calendar_columns", 9, sift_cpagg_calendar_apply),
        ];
        let view = schema.as_ref().map(F1SchemaView::from_ref);
        let ncols = view.map_or(0, |v| v.cols().len());
        let names_sl = opt_slice(names.as_ptr(), ncols);
        let col_names = crate::pagg::opt_parse::ColNames::new(view, names_sl);
        for (opt_name, which, parse) in parsers {
            let val = opt_cstr(index, which);
            let val_s = val.and_then(|c| c.to_str().ok());
            if let Err(msg) = parse(val_s, view, col_names, pagg.as_mut()) {
                col_opt_err_rs(opt_name, val, &cstr_of(&msg))?;
            }
        }
        let kc_val = opt_cstr(index, 10);
        let names_v: Vec<&CStr> = names_sl.iter().map(|&p| p.map_or(c"", |r| CStr::from_ptr(r.as_ptr()))).collect();
        let kc_e = sift_cset_keys_parse(kc_val, schema.as_ref(), Some(&names_v), Some(&mut *pagg.cast()));
        if !kc_e.is_null() {
            col_opt_err_rs(c"key_columns", kc_val, CStr::from_ptr(kc_e))?;
        }
        let r_opt = pg_leaf!(RootOptions; i32s_0: 0, p0: index.as_ptr()).try_run()?;
        let meta = rel_meta_info(index)?;
        let cc_off = opt_cstr(index, 4) == Some(c"off");
        let ko_bits = r_opt.u32s_1;
        let view = F1RelOptions {
            ncols: r_rel.i32s_5,
            nscope: r_rel.i32s_3,
            dict_lookup: r_opt.i32s_2,
            cube_minmax: r_opt.b0,
            key_table: r_opt.b2,
            superunit: r_opt.u32s_0 as u16,
            ko_n: r_opt.i32s_3,
            ko_flags: [
                (ko_bits & 0xFF) as u8,
                ((ko_bits >> 8) & 0xFF) as u8,
                ((ko_bits >> 16) & 0xFF) as u8,
                ((ko_bits >> 24) & 0xFF) as u8,
            ],
            order: [r_opt.p1, r_opt.p2].map(|p| (!p.is_null()).then(|| CStr::from_ptr(p.cast()))),
            count_cols_off: cc_off,
            first: opt_slice(r_rel.p7.cast(), r_rel.i32s_4 as usize + 1),
            ret: opt_slice(r_rel.p8.cast(), r_rel.i32s_4 as usize + 1),
            schema: &*schema,
            pagg: &mut *pagg,
            cut: crate::guard::opt_slice_mut(r_rel.p5.cast(), crate::abi::bm::SIFT_COL_CUT_MAX),
            ncut: &mut *r_rel.p6.cast::<c_int>(),
        };
        Ok((view, r_opt.u32s_2, meta.oid, r_opt.u32s_3))
    }
}
pub(crate) fn relops_init_specs_part2_rs(
    index: &HostRel,
    defs_sl: &[SiftColDef],
    names: crate::pagg::opt_parse::ColNames<'_>,
    sc: &SiftColSchema,
    pg: &mut SiftCPaggSpecC,
) -> Result<(), SiftError> {
    unsafe {
        let schema: *const SiftColSchema = sc;
        let names_c = names.entries().as_ptr().cast::<*const c_char>();
        let n = sc.ncols();
        let oac_opt = opt_cstr(index, 11);
        let (oac_list, auto) = sift_cpagg_auto_list(oac_opt);
        pg.gorderauto = auto;
        if let Err(msg) = sift_cpagg_leaf_list(
            oac_list.to_bytes(),
            sc,
            names,
            &mut pg.gorder,
            sift_cgord_leaf_array_ok,
            c"not an integer, date, timestamp, numeric or text column",
        ) {
            col_opt_err_rs(c"order_array_columns", oac_opt, &cstr_of(&msg))?;
        }
        let sc_cols = opt_slice(sc.cols_ptr(), n);
        let names_sl = opt_slice(names_c, n);
        for i in 0..n {
            if pg.gorder[i] && sift_cgord_leaf_text(&sc_cols[i]) {
                let attno = defs_sl[i].attno;
                let r_att = pg_leaf!(RootDescriptor; i32s_0: i32::from(attno), p0: index.as_ptr()).try_run()?;
                pg.gorder_coll[i] = r_att.u32s_1;
            }
        }
        let ol_opt = opt_cstr(index, 12);
        let names_v: Vec<&CStr> = names_sl.iter().map(|&p| CStr::from_ptr(p)).collect();
        let e = sift_cgord_layout_parse(ol_opt, Some(&*schema), Some(&names_v), Some(&mut pg.glayout));
        if !e.is_null() {
            col_opt_err_rs(c"order_layout", ol_opt, CStr::from_ptr(e))?;
        }
        let oag_opt = opt_cstr(index, 13);
        let (glist, auto) = sift_cpagg_auto_list(oag_opt);
        pg.gorder_group_auto = auto;
        let glist_b = glist.to_bytes();
        if !glist_b.is_empty() && glist_b != b"off" {
            let mut slice = glist_b;
            if pg.gorder_group_auto {
                for (separator, columns) in [(b';', &mut pg.gorder_with), (b',', &mut pg.gorder_only)] {
                    if let Some(pos) = slice.iter().position(|&b| b == separator) {
                        if let Err(msg) = sift_cpagg_leaf_list(
                            &slice[pos + 1..],
                            sc,
                            names,
                            columns,
                            sift_cgord_leaf_ok,
                            c"not an integer, date or timestamp column",
                        ) {
                            col_opt_err_rs(c"order_array_group", oag_opt, &cstr_of(&msg))?;
                        }
                        pg.gorder_listed |= separator == b';';
                        slice = &slice[..pos];
                    }
                }
            }
            let mut grp = [false; SIFT_COL_MAX_COLS];
            if let Err(msg) = sift_cpagg_leaf_list(
                slice,
                sc,
                names,
                &mut grp,
                sift_cgord_leaf_ok,
                c"not an integer, date or timestamp column",
            ) {
                col_opt_err_rs(c"order_array_group", oag_opt, &cstr_of(&msg))?;
            }
            let mut ng = 0i32;
            for (i, &g) in grp.iter().enumerate().take(n) {
                if g {
                    if pg.gorder[i] {
                        let nm = sift_pg_base::guard::cstr_or_empty(names_sl[i]);
                        let msg = cstr_of(&format!("column \"{nm}\" is in order_array_columns"));
                        pg_option_err(c"order_array_group", oag_opt, &msg)?;
                    }
                    pg.gorder_group = (i + 1) as c_int;
                    ng += 1;
                }
            }
            if ng != 1 {
                let msg = cstr_of(&format!("one column, not {ng}"));
                pg_option_err(c"order_array_group", oag_opt, &msg)?;
            }
        }
        let mut hll = |opt: &[u8]| {
            sift_cpagg_leaf_list(
                opt,
                sc,
                names,
                &mut pg.hll,
                sift_pg_core::sys::hll::sift_hll_leaf_ok,
                c"not an int2, int4, int8, date, timestamp, timestamptz, text, varchar or uuid column",
            )
        };
        let hll_opt = opt_cstr(index, 3);
        if let Err(msg) = hll(hll_opt.unwrap_or_default().to_bytes()) {
            col_opt_err_rs(c"hll_columns", hll_opt, &cstr_of(&msg))?;
        }
        let sk_opt = opt_cstr(index, 14).map_or(ptr::null(), CStr::as_ptr);
        let mut cols = vec![SiftKllSpecCol { name: ptr::null(), len: 0, quoted: false, kll: false, k: 0 }; 512];
        let mut r_sk = pg_leaf!(RootFormat; i32s_0: 12, p0: sk_opt.cast_mut(), p1: cols.as_mut_ptr());
        r_sk.try_call()?;
        let nsk = r_sk.i32s_2.max(0) as usize;
        let mut hll_names = String::new();
        for col in cols.iter().take(nsk) {
            if !col.kll {
                if !hll_names.is_empty() {
                    hll_names.push_str(", ");
                }
                if col.quoted {
                    hll_names.push('"');
                }
                let sb = crate::guard::opt_slice(col.name.cast::<u8>(), col.len as usize);
                hll_names.push_str(core::str::from_utf8(sb).unwrap_or(""));
                if col.quoted {
                    hll_names.push('"');
                }
            }
        }
        if let Err(msg) = hll(hll_names.as_bytes()) {
            col_opt_err_rs(c"sketches", opt_cstr(index, 14), &cstr_of(&msg))?;
        }
        let names_v: Vec<&CStr> = names_sl.iter().map(|&p| CStr::from_ptr(p)).collect();
        for (id, key, columns) in
            [(1, c"point_tid_columns", &mut pg.point_tid[..]), (4, c"count_columns", &mut pg.count[..])]
        {
            let opt = opt_cstr(index, id);
            let e = sift_cpoint_spec_parse(opt, Some(&*schema), Some(&names_v), Some(columns));
            if !e.is_null() {
                col_opt_err_rs(key, opt_cstr(index, id), CStr::from_ptr(e))?;
            }
        }
        Ok(())
    }
}
pub(crate) fn relops_parse_key_cut_rs(
    index: &HostRel,
    schema: &SiftColSchema,
    names: crate::pagg::opt_parse::ColNames<'_>,
    cut_sl: &mut [c_int],
    ncut: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let max_cut = cut_sl.len() as c_int;

        let sc_cols = schema.cols();
        let kc_opt = opt_cstr(index, 5);
        let mut p = kc_opt.unwrap_or_default().as_ptr();
        while *p != 0 {
            let r_tk = pg_leaf!(RootColumn; i32s_0: 3, p0: p.cast_mut()).try_run()?;
            p = r_tk.p0.cast();
            let tok: *mut c_char = r_tk.p1.cast();
            let tok_b = sift_pg_base::cstr::cstr_bytes(tok);
            let id = names.position(tok_b).map_or(-1i32, |i| i as i32);
            let ok = if id >= 0 && *ncut < max_cut {
                let idx = id as usize;
                let leaf = &sc_cols[idx];
                sift_crun_leaf_ok(leaf)
                    || (leaf.lane == 1 && sc_cols[..idx].last().is_some_and(|prev| prev.shape() != 0))
            } else {
                false
            };
            if !ok {
                let ts = core::str::from_utf8(tok_b).unwrap_or("");
                let msg = cstr_of(&format!(
                    "\"{ts}\" is not an integer, date, timestamp, numeric or float column of the index (at most {max_cut})"
                ));
                crate::pg::externs::pfree(tok.cast());
                return pg_option_err(c"key_cut", opt_cstr(index, 5), &msg);
            }
            let cur = *ncut;
            cut_sl[cur as usize] = id;
            *ncut = cur + 1;

            crate::pg::externs::pfree(tok.cast());
            if *p == b',' as c_char {
                p = p.add(1);
            }
        }
        Ok(())
    }
}
pub(crate) fn relops_alter_check_rs(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        if crate::pg::pg_try_call(|| sift_pg_col::am::tramps::sift_col_paths_redecide(index.as_ptr()))? {
            let snap = crate::store::ops::Directory::read(index)?;
            let res = (|| -> Result<(), SiftError> {
                let mut r_hl = pg_leaf!(RootStats; i32s_0: 3, p0: snap.columns().as_ptr().cast_mut(), i32s_2: snap.header().nsegs, b1: true);
                r_hl.try_call()?;
                if r_hl.b0 {
                    let _r_rf = {
                        pg_leaf!(RootStats; i32s_0: 2, p0: index.as_ptr(), p1: c"column definitions".as_ptr().cast_mut(), b1: true)
                        .try_run()?
                    };
                }
                Ok(())
            })();

            res
        } else {
            let mut r_ar = pg_leaf!(RootColumn; i32s_0: 4, p0: index.as_ptr());
            r_ar.try_call()
        }
    }
}
pub(crate) fn relops_check_build_features_rs(heap: Option<&HostRel>, index: &HostRel) -> Result<(), SiftError> {
    {
        let meta = rel_meta_info(index)?;
        if meta.indisunique || meta.natts != meta.nkeyatts {
            let what = if meta.indisunique { "UNIQUE" } else { "INCLUDE columns" };
            return pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("a sift_col index of format major 1 has no {what}"),
                None,
                Some(
                    "Leave out the connections to indexes of format major 1: the index is then built in format major 2.",
                ),
            );
        }
        if crate::pg::pg_try_call(|| sift_pg_col::scope::tramps::sift_scope_stamp_key(index))? {
            return pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                "a sift_col index of format major 1 has no scope keyed by a date or a timestamp",
                None,
                Some(
                    "Leave out the connections to indexes of format major 1: the index is then built in format major 2.",
                ),
            );
        }
        if let Some(heap) = heap {
            let _r_cp = pg_leaf!(RootColumn; i32s_0: 5, p0: heap.as_ptr(), p1: index.as_ptr()).try_run()?;
        }
        Ok(())
    }
}
pub(crate) fn relops_pagg_hash_rs(index: &HostRel) -> Result<u32, SiftError> {
    {
        let hash_s = |which| -> Result<u32, SiftError> {
            let option = opt_cstr(index, which).unwrap_or_default();
            let len = option.to_bytes().len() as i32;
            let p = option.as_ptr();
            let r = pg_leaf!(RootLimit; i32s_0: 4, p0: p.cast_mut(), i32s_2: len).try_run()?;
            Ok(r.u32s_0)
        };
        let ha = hash_s(6)?;
        let hb = hash_s(7)?;
        let hc = hash_s(8)?;
        let hd = hash_s(9)?;
        let r_opt = pg_leaf!(RootOptions; i32s_0: 0, p0: index.as_ptr()).try_run()?;
        let minor = sift_col_format_minor.load(Ordering::Relaxed) as u32;
        let h = ha
            ^ hb.wrapping_mul(31)
            ^ hc.wrapping_mul(17)
            ^ hd.wrapping_mul(13)
            ^ if r_opt.b0 { 0x9e37_79b9 } else { 0 }
            ^ if r_opt.b2 { 0x7f4a_7c15 } else { 0 }
            ^ minor.wrapping_mul(0x85eb_ca6b);
        Ok(h)
    }
}
fn zones_new_rs<'a>(defs: &[SiftColDef], cx: &'a HostMemCtx) -> Result<&'a mut SiftColZonesC, SiftError> {
    unsafe {
        let zr = &mut *alloc_huge_in(Some(cx), size_of::<SiftColZonesC>(), true)?.into_raw().cast::<SiftColZonesC>();
        let nc = defs.len();
        let ptrs: *mut *mut i64 =
            (alloc_huge_in(Some(cx), (2 * nc).max(1) * size_of::<*mut i64>(), true)?.into_raw().cast::<u8>()).cast();
        zr.ncols = nc as c_int;
        zr.stride = 1;
        zr.lo = ptrs;
        zr.hi = ptrs.add(nc);
        let lo_sl = opt_slice_mut(zr.lo, nc);
        let hi_sl = opt_slice_mut(zr.hi, nc);
        for (c, d) in defs.iter().enumerate() {
            if d.store == SIFT_COLS_INT && d.kind != SIFT_COLK_GROUP {
                lo_sl[c] =
                    alloc_huge_in(Some(cx), SIFT_COL_ZONE_SAMPLE as usize * size_of::<i64>(), false)?.into_raw().cast();
                hi_sl[c] =
                    alloc_huge_in(Some(cx), SIFT_COL_ZONE_SAMPLE as usize * size_of::<i64>(), false)?.into_raw().cast();
            }
        }
        Ok(zr)
    }
}
pub(super) fn rc_create_entry_cx_rs(
    index: &HostRel,
    ncols: c_int,
    has_scope: bool,
) -> Result<(super::pg_callbacks::PendingCacheContext, [super::rel_cache::ClassStats; 2]), SiftError> {
    use super::rel_cache::ClassStats;
    unsafe {
        let r_rel = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr()).try_run()?;
        let schema = &*r_rel.p3.cast::<SiftColSchema>();
        let nc = ncols.max(0) as usize;
        let defs = &schema.cols()[..nc];
        let cx = super::pg_callbacks::mcxt_create_cache(c"sift cache leaf statistics")?;
        let class = || -> Result<ClassStats, SiftError> {
            let st =
                alloc_huge_in(Some(cx.context()), nc.max(1) * size_of::<SiftColLeafStatsC>(), true)?.into_raw().cast();
            let zones = zones_new_rs(defs, cx.context())?;
            Ok(ClassStats { st: core::ptr::NonNull::new(st), zones: Some(core::ptr::NonNull::from(zones)), pre: None })
        };
        let classes = [class()?, if has_scope { class()? } else { ClassStats { st: None, zones: None, pre: None } }];
        Ok((cx, classes))
    }
}
pub(crate) fn rc_fold_init_leaf_rs(stats: &mut [SiftColLeafStatsC], zs: &mut SiftColZonesC) {
    for slot in stats {
        leaf_stats_init(slot);
    }
    zs.n = 0;
    zs.units = 0;
    zs.stride = 1;
}
pub(crate) fn rc_fold_finish_leaf_rs(
    sc: &SiftColSchema,
    entries: &[SiftSegEntry],
    st_sl: &mut [SiftColLeafStatsC],
    zs: &mut SiftColZonesC,
) -> Result<(), SiftError> {
    unsafe {
        let mut total = 0.0f64;
        let mut rootless = 0.0f64;
        for e in entries {
            if e.kind != F1_SEG_TOMB {
                total += e.ndocs as f64;
                if (e.flags & SIFT_SEG_ROOTS) == 0 {
                    rootless += e.ndocs as f64;
                }
            }
        }
        let cols = sc.cols();
        let mut has_kinds = [false; SIFT_COL_MAX_COLS];
        for (c, (def, st_slot)) in cols.iter().zip(st_sl.iter_mut()).enumerate() {
            has_kinds[c] = def.store != sift_abi::col::SIFT_COLS_VAR
                && def.has_path()
                && !def.path_bytes().is_empty()
                && def.lane == 0
                && (def.flags & sift_abi::col::SIFT_COLD_DERIVED) == 0;
            st_slot.rootless = if has_kinds[c] && total > 0.0 { rootless / total } else { 0.0 };
        }
        for e in entries {
            if e.kind != SIFT_SEG_IMMUTABLE && e.kind != F1_SEG_TOMB && e.format < SIFT_COL_FORMAT_KINDS as u8 {
                for (c, st_slot) in st_sl.iter_mut().enumerate() {
                    if has_kinds[c] {
                        st_slot.nokinds = true;
                    }
                }
            }
        }
        let keep_bytes = (zs.n.max(1) as usize) * size_of::<i64>();
        let znc = zs.ncols.max(0) as usize;
        let lo_sl = opt_slice_mut(zs.lo, znc);
        let hi_sl = opt_slice_mut(zs.hi, znc);
        for (lo, hi) in lo_sl.iter_mut().zip(hi_sl.iter_mut()) {
            if !lo.is_null() {
                *lo = crate::pg::repalloc_checked((*lo).cast(), keep_bytes)?.cast();
                *hi = crate::pg::repalloc_checked((*hi).cast(), keep_bytes)?.cast();
            }
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn rc_fold_pre_add_rs(
    sp: &SiftCPaggSpecC,
    cen: &SiftCPaggCensusC,
    nsb: u32,
    is_scope: bool,
    rg: u32,
    gu: u32,
    sg: u32,
    su: u32,
    pre: &mut SiftColPreStatsC,
) {
    let w = if cen.units > 0 { f64::from(nsb) / f64::from(cen.units) } else { 0.0 };
    pre.units += f64::from(cen.units) * w;
    for k in 0..(sp.ndims.max(0) as usize) {
        let leaf = sp.dim[k].leaf as usize;
        pre.dim[leaf] += f64::from(cen.dim[k]) * w;
        pre.mm[leaf] += f64::from(cen.mm[k]) * w;
    }
    for k in 0..(sp.nrollups.max(0) as usize) {
        if sp.rollup[k].list >= 0 {
            pre.roll[sp.rollup[k].list as usize] += f64::from(cen.roll[k]) * w;
        } else {
            pre.rows += f64::from(cen.roll[k]) * w;
        }
    }
    if is_scope {
        pre.rgroups += f64::from(rg);
        pre.gunits += f64::from(gu);
        pre.rows += f64::from(gu);
        pre.sgroups += f64::from(sg);
        pre.sunits += f64::from(su);
    }
}
pub(super) fn rc_index_meta_read_rs(
    index: &HostRel,
) -> Result<(super::rel_cache::MetaMemoEntry, crate::store::ops::Directory), SiftError> {
    unsafe {
        let r_m = { pg_leaf!(RootColumn; i32s_0: 6, p0: index.as_ptr()).try_run()? };
        let meta_p = r_m.p1;
        let stats = &mut *(r_m.p2.cast::<SiftColIndexStatsC>());
        let heapoid = r_m.u32s_0;
        let snap = crate::seg::core_exports::column_directory(index, false, false)?;
        let entries = snap.columns();
        for e in entries {
            if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_SCOPE) == 0 {
                stats.nrows += e.ndocs;
                stats.bytes += e.bytes;
                stats.nsegments += 1;
                if (e.flags & crate::abi::bm::SIFT_SEG_KEYED) != 0 || e.format == crate::abi::bm::SIFT_COL_FORMAT_KEYED
                {
                    stats.keyed_frac += e.ndocs as f64;
                }
            } else if e.kind != F1_SEG_TOMB {
                stats.nwbuf += 1;
                if (e.kind == crate::wbuf::SIFT_SEG_WBUF_OPEN || e.kind == crate::wbuf::SIFT_SEG_WBUF_SEALED)
                    && e.reserved != 0
                {
                    let r_sm = {
                        pg_leaf!(RootColumn; i32s_0: 8, p0: index.as_ptr(), p1: (e as *const SiftSegEntry).cast_mut())
                            .try_run()?
                    };
                    stats.wbuf_ovf_rows += r_sm.u64s_0;
                }
            }
        }
        if stats.nrows > 0 {
            stats.keyed_frac /= stats.nrows as f64;
        }
        stats.nunits = crate::seg::core_exports::sift_cseg_dir_units(snap.header().segs_slice()) as u32;
        stats.wbuf_ovf = sift_cwbuf_overflow(
            core::ptr::from_ref(snap.header()).cast::<crate::abi::src::SiftDirSnapshotC>().as_ref(),
        );
        stats.wbuf_jnull =
            sift_cwbuf_jnull(core::ptr::from_ref(snap.header()).cast::<crate::abi::src::SiftDirSnapshotC>().as_ref());
        let heap = sift_pg_base::pg::OpenRel::<sift_pg_base::pg::TableRel>::open(
            heapoid,
            sift_pg_base::pg::LockMode::ACCESS_SHARE,
        )?;
        let vres = {
            let mut r_v = pg_leaf!(RootColumn; i32s_0: 7, p0: heap.as_ptr(), p2: r_m.p2);
            r_v.try_call()
        };
        drop(heap);
        vres?;
        Ok((
            super::rel_cache::MetaMemoEntry { meta: core::ptr::NonNull::new(meta_p), leaves: None, scope_leaves: None },
            snap,
        ))
    }
}
pub(crate) fn stmt_note_pg_rs(qd: sift_pg_base::pg::borrow::PgRef<'_, c_void>, late: bool) -> Result<(), SiftError> {
    unsafe {
        let r_qd = pg_leaf!(RootQuery; i32s_0: 0, p0: qd.as_ptr()).try_run()?;
        let (estate, plan_tree, subplans, ps) = (r_qd.p1, r_qd.p2, r_qd.p3, r_qd.p4);
        let wrt = r_qd.b0;
        let r_pt = pg_leaf!(RootQuery; i32s_0: 1, p0: plan_tree, p1: ps).try_run()?;
        let (mut spec, mut upd) = (r_pt.b0, r_pt.b1);
        for sp in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(subplans.cast()) {
            let r_sp = pg_leaf!(RootQuery; i32s_0: 1, p0: sp, p1: ps).try_run()?;
            spec |= r_sp.b0;
            upd |= r_sp.b1;
        }
        let end = upd || r_qd.b1;
        if late {
            spec = false;
            upd = false;
        }
        if !(spec || upd || wrt || end) {
            return Ok(());
        }
        let (mut rels_p, mut nrels) = (ptr::null_mut(), 0);
        let mut roots: Vec<u32> = Vec::new();
        if end {
            let r_rr = pg_leaf!(RootQuery; i32s_0: 2, p0: ps).try_run()?;
            rels_p = r_rr.p1;
            nrels = r_rr.i32s_2;
            if r_pt.u32s_0 != INVALID_OID {
                roots.push(r_pt.u32s_0);
            }
            for sp in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(subplans.cast()) {
                let r_sp = pg_leaf!(RootQuery; i32s_0: 1, p0: sp, p1: ps).try_run()?;
                if r_sp.u32s_0 != INVALID_OID {
                    roots.push(r_sp.u32s_0);
                }
            }
        }
        let rels_ptr: *const u32 = rels_p.cast();
        let rels_sl = opt_slice(rels_ptr, nrels.max(0) as usize);
        let res = stmt_note_impl(
            sift_pg_base::pg::borrow::PgRef::from_raw(estate.cast()),
            spec,
            upd,
            wrt,
            end,
            rels_sl,
            &roots,
        );
        if !rels_p.is_null() {
            crate::pg::externs::pfree(rels_p.cast());
        }
        res
    }
}
#[cfg(feature = "testing")]
#[sift_pg_base::pg::pg_entry(sql)]
pub fn sift_test_in_copy(_call: sift_pg_base::pg::SqlCall<'_>) -> Result<bool, SiftError> {
    Ok(load_in_copy_rs()?.1)
}

pub(crate) fn load_in_copy_rs() -> Result<(bool, bool), SiftError> {
    {
        let r_p = pg_leaf!(RootQuery; i32s_0: 3).try_run()?;
        if !r_p.b0 {
            return Ok((false, false));
        }
        let relid = r_p.u32s_0;
        if relid == INVALID_OID {
            return Ok((true, false));
        }
        let r_tr = pg_leaf!(RootQuery; i32s_0: 4, u32s_0: relid).try_run()?;
        Ok((true, !r_tr.b0))
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn aminsert_exec_rs(
    index: &HostRel,
    values: sift_pg_base::pg::borrow::PgRef<'_, usize>,
    isnull: sift_pg_base::pg::borrow::PgRef<'_, bool>,
    heap_tid: &CItemPointerData,
    heap: &HostRel,
    batch_seen: bool,
    batch_stmts: c_int,
    batch_updates: c_int,
    batch_blind: bool,
    batch_blind_copy: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let imeta = rel_meta_info(index)?;
        if imeta.known_out {
            pg_leaf!(RootWriteBuffer; i32s_0: 2, p0: index.as_ptr(), b0: true).try_run()?;
            return Ok(false);
        }
        let r_cr = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr()).try_run()?;
        if r_cr.b1 {
            let _r_st = pg_leaf!(RootWriteBuffer; i32s_0: 2, p0: index.as_ptr(), b0: true).try_run()?;
            return Ok(false);
        }
        let rel_p = r_cr.p2;
        let track = r_cr.b2;
        let rowkey = r_cr.b3;
        let hmeta = rel_meta_info(heap)?;
        let tid = *heap_tid;
        let hblk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
        let hoff = tid.ip_posid;
        let supersede = rowkey && batch_updates > 0;
        let speculative = batch_stmts > 0
            || (batch_blind && !batch_blind_copy && hmeta.is_heap_am && is_speculative_impl(heap, hblk, hoff)?);
        let xmin = if track && !speculative { xid_op(1)? } else { 0 };
        let r_fl = pg_leaf!(RootWriteBuffer; i32s_0: 4).try_run()?;
        let ref_ok = r_fl.b0 && xmin != 0 && imeta.indisvalid && hmeta.is_heap_am;
        batch_hook_impl()?;
        let _r_wb = pg_leaf!(RootWriteBuffer; i32s_0: 3, p0: rel_p, p1: values.as_ptr(), p2: isnull.as_ptr(), p3: ptr::from_ref(heap_tid).cast_mut(), p5: index.as_ptr(), u32s_0: xmin, b0: batch_seen && !speculative, b1: ref_ok).try_run()?;
        if supersede {
            let natts = imeta.natts.max(0) as usize;
            let vals_sl = opt_slice(values.as_ptr(), natts);
            let nulls_sl = opt_slice(isnull.as_ptr(), natts);
            supersede_impl(index, heap, vals_sl, nulls_sl, hblk, hoff, batch_stmts > 0)?;
        } else {
            let r_cr2 = pg_leaf!(RootOptions; i32s_0: 2, p0: index.as_ptr()).try_run()?;
            if r_cr2.b2 && !r_cr2.b3 {
                let r_fl2 = pg_leaf!(RootWriteBuffer; i32s_0: 4, p0: index.as_ptr()).try_run()?;
                if !r_fl2.b1 && r_fl2.b2 {
                    let _r_ar =
                        pg_leaf!(RootWriteBuffer; i32s_0: 2, p0: index.as_ptr(), p1: heap.as_ptr(), p2: values.as_ptr(), p3: isnull.as_ptr()).try_run()?;
                }
            }
        }
        let _r_mt = pg_leaf!(RootWriteBuffer; i32s_0: 2, u32s_0: imeta.oid, b1: true).try_run()?;
        Ok(true)
    }
}
