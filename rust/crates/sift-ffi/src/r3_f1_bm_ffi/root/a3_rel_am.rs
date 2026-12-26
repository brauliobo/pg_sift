//! Rust orchestration for Format 1 `rel_ops`, `rel_cache` (zones/prestats/meta), and `am`
//! (`stmt_note`, `load_in_copy`, `aminsert_exec`), replacing C loops in `f1_pg_hooks_{a,b}.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;
use std::sync::atomic::Ordering;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_gorder_meta::{
    sift_cgord_layout_parse, sift_cgord_leaf_array_ok, sift_cgord_leaf_ok, sift_cgord_leaf_text,
};
use crate::am_table_ffi::f1_point::sift_cpoint_spec_parse;
use crate::am_table_ffi::f1_runs::sift_crun_leaf_ok;
use crate::am_table_ffi::f1_setsum::sift_cset_keys_parse;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_opt::{sift_cpagg_auto_list, sift_cpagg_leaf_list};
use crate::flip2_f1::pagg_opt_parse::{
    sift_cpagg_calendar_apply, sift_cpagg_rollup_apply, sift_cpagg_rows_apply,
    sift_cpagg_spec_parse,
};
use crate::flip2_f1::pagg_types::{SiftCPaggCensusC, SiftCPaggSpecC};
use crate::flip2_f1::store_card::SiftColZonesC;
use crate::kll::SiftKllSpecCol;
use crate::r3_f1_bm_ffi::abi::{SIFT_COL_MAX_COLS, SIFT_COLK_GROUP, SIFT_SEG_IMMUTABLE};
use crate::r3_f1_bm_ffi::alloc_huge_in;
use crate::r3_f1_bm_ffi::pg_req_a::SiftF1APgReq;
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, call3,
    call3_infallible, cstr_of, dir_read_snap, list_len, list_nth_ptr, opt_str, pg_error,
    pg_option_err, rel_meta_info, xid_op,
};
use crate::r3_f1_bm_ffi::root::am::{batch_hook_impl, sift_col_format_minor, stmt_note_impl};
use crate::r3_f1_bm_ffi::root::rel_ops::F1RelOptViewC;
use crate::r3_f1_bm_ffi::root::supersede::{is_speculative_impl, supersede_impl};
use crate::r3_f1_bm_ffi::seg::SiftColLeafStatsC;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_cseg_dir_units;
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_col_leaf_stats_init;
use crate::r3_f1_bm_ffi::track::INVALID_OID;
use crate::r3_f1_ws_ffi::abi_src::SiftColIndexStatsC;
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::{sift_cwbuf_jnull, sift_cwbuf_overflow};

use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::r3_f1_bm_ffi::abi::SIFT_COL_FORMAT_KINDS;
use crate::r3_f1_bm_ffi::maint::merge_exec::SIFT_SEG_ROOTS;
use crate::r3_f1_bm_ffi::seg::SIFT_COL_ZONE_SAMPLE;
const F1_SEG_TOMB: u8 = 4;

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct SiftColPreStatsC {
    pub units: f64,
    pub dim: [f64; SIFT_COL_MAX_COLS],
    pub mm: [f64; SIFT_COL_MAX_COLS],
    pub roll: [f64; SIFT_COL_MAX_COLS],
    pub rows: f64,
    pub gunits: f64,
    pub rgroups: f64,
    pub sunits: f64,
    pub sgroups: f64,
}

unsafe fn col_opt_err_rs(
    opt: &'static CStr,
    val: *const c_char,
    err: *const c_char,
) -> Result<(), SiftError> {
    // SAFETY: `err` is valid NUL-terminated string.
    let eb = unsafe { CStr::from_ptr(err) }.to_bytes();
    if eb.starts_with(b"invalid list of column names:") {
        let es = core::str::from_utf8(eb).unwrap_or("");
        return unsafe { pg_error(ERRCODE_INVALID_PARAM, es, None, None) };
    }
    unsafe { pg_option_err(opt.as_ptr(), val, err) }
}

pub(crate) unsafe fn relops_init_prepare_rs(
    index: *mut c_void,
    r_p: *mut c_void,
    names: *mut *mut c_char,
) -> Result<(F1RelOptViewC, u32, u32, u32), SiftError> {
    let mut r_cp = SiftF1APgReq::sub(1)
        .p(0, index)
        .p(1, r_p)
        .p(2, names.cast());
    unsafe { call3(13, &mut r_cp)? };
    let mut r_rel = SiftF1APgReq::sub(2).p(0, index).p(1, r_p);
    unsafe { call3(5, &mut r_rel)? };
    let schema: *const SiftColSchema = r_rel.p[3].cast();
    let pagg: *mut SiftCPaggSpecC = r_rel.p[4].cast();
    let names_c = names.cast::<*const c_char>();

    let parsers: [(
        &'static CStr,
        i32,
        unsafe extern "C" fn(
            *const c_char,
            *const SiftColSchema,
            *const *const c_char,
            *mut SiftCPaggSpecC,
        ) -> *const c_char,
    ); 4] = [
        (c"preagg", 6, sift_cpagg_spec_parse),
        (c"rollup_leaves", 7, sift_cpagg_rollup_apply),
        (c"rollup_columns", 8, sift_cpagg_rows_apply),
        (c"calendar_columns", 9, sift_cpagg_calendar_apply),
    ];
    for (opt_name, which, parse) in parsers {
        let val = unsafe { opt_str(index, which) };
        let e = unsafe { parse(val, schema, names_c, pagg) };
        if !e.is_null() {
            unsafe { col_opt_err_rs(opt_name, val, e)? };
        }
    }
    let kc_val = unsafe { opt_str(index, 10) };
    let kc_e = unsafe { sift_cset_keys_parse(kc_val, schema, names_c, pagg.cast()) };
    if !kc_e.is_null() {
        unsafe { col_opt_err_rs(c"key_columns", kc_val, kc_e)? };
    }

    let mut r_opt = SiftF1APgReq::sub(0).p(0, index);
    unsafe { call3(5, &mut r_opt)? };
    let meta = unsafe { rel_meta_info(index)? };
    let cc_opt = unsafe { opt_str(index, 4) };
    let cc_off = unsafe { CStr::from_ptr(cc_opt) }.to_bytes() == b"off";
    let ko_bits = r_opt.u32s[1];
    let view = F1RelOptViewC {
        ncols: r_rel.i32s[5],
        natts: r_rel.i32s[4],
        nscope: r_rel.i32s[3],
        dict_lookup: r_opt.i32s[2],
        cube_minmax: r_opt.b[0],
        key_table: r_opt.b[2],
        superunit: r_opt.u32s[0] as u16,
        ko_n: r_opt.i32s[3],
        ko_flags: [
            (ko_bits & 0xFF) as u8,
            ((ko_bits >> 8) & 0xFF) as u8,
            ((ko_bits >> 16) & 0xFF) as u8,
            ((ko_bits >> 24) & 0xFF) as u8,
        ],
        ko_lead_str: r_opt.p[1].cast(),
        ko_last_str: r_opt.p[2].cast(),
        count_cols_off: cc_off,
        _pad: [0; 7],
        first: r_rel.p[7].cast(),
        ret: r_rel.p[8].cast(),
        schema,
        pagg,
        cut: r_rel.p[5].cast(),
        ncut: r_rel.p[6].cast(),
    };
    Ok((view, r_opt.u32s[2], meta.oid, r_opt.u32s[3]))
}

pub(crate) unsafe fn relops_init_specs_part2_rs(
    index: *mut c_void,
    defs: *const SiftColDef,
    names: *mut *mut c_char,
    schema: *const SiftColSchema,
    pagg: *mut SiftCPaggSpecC,
) -> Result<(), SiftError> {
    let names_c = names.cast::<*const c_char>();
    // SAFETY: `schema` and `pagg` are valid.
    let (sc, pg) = unsafe { (&*schema, &mut *pagg) };
    let n = sc.ncols as usize;

    let oac_opt = unsafe { opt_str(index, 11) };
    let oac_list = unsafe { sift_cpagg_auto_list(oac_opt, &mut pg.gorderauto) };
    let e = unsafe {
        sift_cpagg_leaf_list(
            oac_list,
            schema,
            names_c,
            pg.gorder.as_mut_ptr(),
            Some(sift_cgord_leaf_array_ok),
            c"not an integer, date, timestamp, numeric or text column".as_ptr(),
        )
    };
    if !e.is_null() {
        unsafe { col_opt_err_rs(c"order_array_columns", oac_opt, e)? };
    }
    for i in 0..n {
        if pg.gorder[i] && unsafe { sift_cgord_leaf_text(sc.cols.add(i)) } {
            let attno = unsafe { (*defs.add(i)).attno };
            let mut r_att = SiftF1APgReq::sub(i32::from(attno)).p(0, index);
            unsafe { call3(4, &mut r_att)? };
            pg.gorder_coll[i] = r_att.u32s[1];
        }
    }

    let ol_opt = unsafe { opt_str(index, 12) };
    let e = unsafe { sift_cgord_layout_parse(ol_opt, schema, names_c, pg.glayout.as_mut_ptr()) };
    if !e.is_null() {
        unsafe { col_opt_err_rs(c"order_layout", ol_opt, e)? };
    }

    let oag_opt = unsafe { opt_str(index, 13) };
    let glist_p = unsafe { sift_cpagg_auto_list(oag_opt, &mut pg.gorder_group_auto) };
    let glist_b = unsafe { CStr::from_ptr(glist_p) }.to_bytes();
    if !glist_b.is_empty() && glist_b != b"off" {
        let mut slice = glist_b;
        if pg.gorder_group_auto
            && let Some(pos) = slice.iter().position(|&b| b == b';')
        {
            let with_c = CString::new(&slice[pos + 1..]).unwrap_or_default();
            let e = unsafe {
                sift_cpagg_leaf_list(
                    with_c.as_ptr(),
                    schema,
                    names_c,
                    pg.gorder_with.as_mut_ptr(),
                    Some(sift_cgord_leaf_ok),
                    c"not an integer, date or timestamp column".as_ptr(),
                )
            };
            if !e.is_null() {
                unsafe { col_opt_err_rs(c"order_array_group", oag_opt, e)? };
            }
            pg.gorder_listed = true;
            slice = &slice[..pos];
        }
        if pg.gorder_group_auto
            && let Some(pos) = slice.iter().position(|&b| b == b',')
        {
            let only_c = CString::new(&slice[pos + 1..]).unwrap_or_default();
            let e = unsafe {
                sift_cpagg_leaf_list(
                    only_c.as_ptr(),
                    schema,
                    names_c,
                    pg.gorder_only.as_mut_ptr(),
                    Some(sift_cgord_leaf_ok),
                    c"not an integer, date or timestamp column".as_ptr(),
                )
            };
            if !e.is_null() {
                unsafe { col_opt_err_rs(c"order_array_group", oag_opt, e)? };
            }
            slice = &slice[..pos];
        }
        let mut grp = [false; SIFT_COL_MAX_COLS];
        let grp_c = CString::new(slice).unwrap_or_default();
        let e = unsafe {
            sift_cpagg_leaf_list(
                grp_c.as_ptr(),
                schema,
                names_c,
                grp.as_mut_ptr(),
                Some(sift_cgord_leaf_ok),
                c"not an integer, date or timestamp column".as_ptr(),
            )
        };
        if !e.is_null() {
            unsafe { col_opt_err_rs(c"order_array_group", oag_opt, e)? };
        }
        let mut ng = 0i32;
        for (i, &g) in grp.iter().enumerate().take(n) {
            if g {
                if pg.gorder[i] {
                    let nm = unsafe { CStr::from_ptr(*names.add(i)) }
                        .to_str()
                        .unwrap_or("");
                    let msg = cstr_of(&format!("column \"{nm}\" is in order_array_columns"));
                    unsafe { pg_option_err(c"order_array_group".as_ptr(), oag_opt, msg.as_ptr())? };
                }
                pg.gorder_group = (i + 1) as c_int;
                ng += 1;
            }
        }
        if ng != 1 {
            let msg = cstr_of(&format!("one column, not {ng}"));
            unsafe { pg_option_err(c"order_array_group".as_ptr(), oag_opt, msg.as_ptr())? };
        }
    }

    let hll_opt = unsafe { opt_str(index, 3) };
    let mut r_h1 = SiftF1APgReq::sub(2)
        .p(0, hll_opt.cast_mut().cast())
        .p(1, schema.cast_mut().cast())
        .p(2, names.cast())
        .p(3, pg.hll.as_mut_ptr().cast());
    unsafe { call3(13, &mut r_h1)? };
    if !r_h1.p[4].is_null() {
        unsafe { col_opt_err_rs(c"hll_columns", hll_opt, r_h1.p[4].cast())? };
    }

    let sk_opt = unsafe { opt_str(index, 14) };
    let mut cols = vec![
        SiftKllSpecCol {
            name: ptr::null(),
            len: 0,
            quoted: false,
            kll: false,
            k: 0,
        };
        512
    ];
    let mut r_sk = SiftF1APgReq::sub(12)
        .p(0, sk_opt.cast_mut().cast())
        .p(1, cols.as_mut_ptr().cast());
    unsafe { call3(2, &mut r_sk)? };
    let nsk = r_sk.i32s[2].max(0) as usize;
    let mut hll_names = String::new();
    for col in cols.iter().take(nsk) {
        if !col.kll {
            if !hll_names.is_empty() {
                hll_names.push_str(", ");
            }
            if col.quoted {
                hll_names.push('"');
            }
            let sb = unsafe { crate::guard::opt_slice(col.name.cast::<u8>(), col.len as usize) };
            hll_names.push_str(core::str::from_utf8(sb).unwrap_or(""));
            if col.quoted {
                hll_names.push('"');
            }
        }
    }
    let c_hll_sk = cstr_of(&hll_names);
    let mut r_h2 = SiftF1APgReq::sub(2)
        .p(0, c_hll_sk.as_ptr().cast_mut().cast())
        .p(1, schema.cast_mut().cast())
        .p(2, names.cast())
        .p(3, pg.hll.as_mut_ptr().cast());
    unsafe { call3(13, &mut r_h2)? };
    if !r_h2.p[4].is_null() {
        unsafe { col_opt_err_rs(c"sketches", sk_opt, r_h2.p[4].cast())? };
    }

    let pt_opt = unsafe { opt_str(index, 1) };
    let e = unsafe { sift_cpoint_spec_parse(pt_opt, schema, names_c, pg.point_tid.as_mut_ptr()) };
    if !e.is_null() {
        unsafe { col_opt_err_rs(c"point_tid_columns", pt_opt, e)? };
    }

    let cc_opt = unsafe { opt_str(index, 4) };
    let e = unsafe { sift_cpoint_spec_parse(cc_opt, schema, names_c, pg.count.as_mut_ptr()) };
    if !e.is_null() {
        unsafe { col_opt_err_rs(c"count_columns", cc_opt, e)? };
    }
    Ok(())
}

pub(crate) unsafe fn relops_parse_key_cut_rs(
    index: *mut c_void,
    schema: *const SiftColSchema,
    names: *mut *mut c_char,
    ncols: c_int,
    cut: *mut c_int,
    ncut: *mut c_int,
    max_cut: c_int,
) -> Result<(), SiftError> {
    let kc_opt = unsafe { opt_str(index, 5) };
    let mut p = kc_opt;
    // SAFETY: `p` walks within `kc_opt`.
    while unsafe { *p } != 0 {
        let mut r_tk = SiftF1APgReq::sub(3).p(0, p.cast_mut().cast());
        unsafe { call3(13, &mut r_tk)? };
        p = r_tk.p[0].cast();
        let tok: *mut c_char = r_tk.p[1].cast();
        let tok_b = unsafe { CStr::from_ptr(tok) }.to_bytes();
        let mut id = -1i32;
        for i in 0..(ncols.max(0) as usize) {
            if unsafe { CStr::from_ptr(*names.add(i)) }.to_bytes() == tok_b {
                id = i as i32;
                break;
            }
        }
        let ok = if id >= 0 && unsafe { *ncut } < max_cut {
            let cols = unsafe { (*schema).cols };
            let crun = unsafe { sift_crun_leaf_ok(schema, cols.add(id as usize)) };
            if crun {
                true
            } else {
                let mut r_sh = SiftF1APgReq::sub(6).p(0, cols.cast()).i(2, id);
                unsafe { call3(0, &mut r_sh)? };
                r_sh.b[0]
            }
        } else {
            false
        };
        if !ok {
            let ts = core::str::from_utf8(tok_b).unwrap_or("");
            let msg = cstr_of(&format!(
                "\"{ts}\" is not an integer, date, timestamp, numeric or float column of the index (at most {max_cut})"
            ));
            let mut r_pf = SiftF1APgReq::sub(3).p(0, tok.cast());
            unsafe { call3_infallible(10, &mut r_pf) };
            return unsafe { pg_option_err(c"key_cut".as_ptr(), kc_opt, msg.as_ptr()) };
        }
        unsafe {
            let cur = *ncut;
            *cut.add(cur as usize) = id;
            *ncut = cur + 1;
        }
        let mut r_pf = SiftF1APgReq::sub(3).p(0, tok.cast());
        unsafe { call3_infallible(10, &mut r_pf) };
        if unsafe { *p } == b',' as c_char {
            p = unsafe { p.add(1) };
        }
    }
    Ok(())
}

pub(crate) unsafe fn relops_alter_check_rs(index: *mut c_void) -> Result<(), SiftError> {
    let mut r_re = SiftF1APgReq::sub(3).p(0, index);
    unsafe { call3(0, &mut r_re)? };
    if r_re.b[0] {
        let (snap, segs, nsegs, _, _, _, _, _, _) =
            unsafe { dir_read_snap(index, 0, false, false)? };
        let res = (|| -> Result<(), SiftError> {
            let mut r_hl = SiftF1APgReq::sub(3)
                .p(0, segs.cast_mut().cast())
                .i(2, nsegs)
                .b(1, true);
            unsafe { call3(7, &mut r_hl)? };
            if r_hl.b[0] {
                let mut r_rf = SiftF1APgReq::sub(2)
                    .p(0, index)
                    .p(1, c"column definitions".as_ptr().cast_mut().cast())
                    .b(1, true);
                unsafe { call3(7, &mut r_rf)? };
            }
            Ok(())
        })();
        unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        res
    } else {
        let mut r_ar = SiftF1APgReq::sub(4).p(0, index);
        unsafe { call3(13, &mut r_ar) }
    }
}

pub(crate) unsafe fn relops_check_build_features_rs(
    heap: *mut c_void,
    index: *mut c_void,
) -> Result<(), SiftError> {
    let meta = unsafe { rel_meta_info(index)? };
    if meta.indisunique || meta.natts != meta.nkeyatts {
        let what = if meta.indisunique {
            "UNIQUE"
        } else {
            "INCLUDE columns"
        };
        return unsafe {
            pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("a sift_col index of format major 1 has no {what}"),
                None,
                Some(
                    "Leave out the connections to indexes of format major 1: the index is then built in format major 2.",
                ),
            )
        };
    }
    let mut r_sk = SiftF1APgReq::sub(4).p(0, index);
    unsafe { call3(0, &mut r_sk)? };
    if r_sk.b[0] {
        return unsafe {
            pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                "a sift_col index of format major 1 has no scope keyed by a date or a timestamp",
                None,
                Some(
                    "Leave out the connections to indexes of format major 1: the index is then built in format major 2.",
                ),
            )
        };
    }
    if !heap.is_null() {
        let mut r_cp = SiftF1APgReq::sub(5).p(0, heap).p(1, index);
        unsafe { call3(13, &mut r_cp)? };
    }
    Ok(())
}

pub(crate) unsafe fn relops_pagg_hash_rs(index: *mut c_void) -> Result<u32, SiftError> {
    let hash_s = |p: *const c_char| -> Result<u32, SiftError> {
        let len = unsafe { CStr::from_ptr(p) }.to_bytes().len() as i32;
        let mut r = SiftF1APgReq::sub(4).p(0, p.cast_mut().cast()).i(2, len);
        unsafe { call3(12, &mut r)? };
        Ok(r.u32s[0])
    };
    let ha = hash_s(unsafe { opt_str(index, 6) })?;
    let hb = hash_s(unsafe { opt_str(index, 7) })?;
    let hc = hash_s(unsafe { opt_str(index, 8) })?;
    let hd = hash_s(unsafe { opt_str(index, 9) })?;
    let mut r_opt = SiftF1APgReq::sub(0).p(0, index);
    unsafe { call3(5, &mut r_opt)? };
    let minor = sift_col_format_minor.load(Ordering::Relaxed) as u32;
    let h = ha
        ^ hb.wrapping_mul(31)
        ^ hc.wrapping_mul(17)
        ^ hd.wrapping_mul(13)
        ^ if r_opt.b[0] { 0x9e37_79b9 } else { 0 }
        ^ if r_opt.b[2] { 0x7f4a_7c15 } else { 0 }
        ^ minor.wrapping_mul(0x85eb_ca6b);
    Ok(h)
}

unsafe fn zones_new_rs(
    defs: *const SiftColDef,
    ncols: c_int,
    cx: *mut HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    let zs: *mut SiftColZonesC =
        unsafe { alloc_huge_in(cx, size_of::<SiftColZonesC>(), true)? }.cast();
    let nc = ncols.max(0) as usize;
    let ptrs: *mut *mut i64 =
        unsafe { alloc_huge_in(cx, (2 * nc).max(1) * size_of::<*mut i64>(), true)? }.cast();
    // SAFETY: `zs` and `ptrs` are freshly allocated in `cx`.
    unsafe {
        (*zs).ncols = ncols;
        (*zs).stride = 1;
        (*zs).lo = ptrs;
        (*zs).hi = ptrs.add(nc);
        for c in 0..nc {
            let d = &*defs.add(c);
            if d.store == SIFT_COLS_INT && d.kind != SIFT_COLK_GROUP {
                *(*zs).lo.add(c) =
                    alloc_huge_in(cx, SIFT_COL_ZONE_SAMPLE as usize * size_of::<i64>(), false)?
                        .cast();
                *(*zs).hi.add(c) =
                    alloc_huge_in(cx, SIFT_COL_ZONE_SAMPLE as usize * size_of::<i64>(), false)?
                        .cast();
            }
        }
    }
    Ok(zs.cast())
}

pub(crate) unsafe fn rc_create_entry_cx_rs(
    index: *mut c_void,
    ncols: c_int,
    has_scope: bool,
) -> Result<
    (
        *mut HostMemCtx,
        *mut SiftColLeafStatsC,
        *mut c_void,
        *mut SiftColLeafStatsC,
        *mut c_void,
    ),
    SiftError,
> {
    let mut r_df = SiftF1APgReq::sub(3).p(0, index);
    unsafe { call3(5, &mut r_df)? };
    // SAFETY: `r_df.p[1]` is `*const SiftColIndexMeta`; `cols` is at offset 24 (after oid, oid, bool, bool, pad, natts, ncols).
    // Safer: read schema via `sift_col_rel` or read `cols` from `SiftColRel`:
    let mut r_rel = SiftF1APgReq::sub(2).p(0, index);
    unsafe { call3(5, &mut r_rel)? };
    let schema: *const SiftColSchema = r_rel.p[3].cast();
    let defs = unsafe { (*schema).cols };
    let mut r_cx =
        SiftF1APgReq::sub(1).p(1, c"sift cache leaf statistics".as_ptr().cast_mut().cast());
    unsafe { call3(10, &mut r_cx)? };
    let cx: *mut HostMemCtx = r_cx.p[2].cast();
    let nc = ncols.max(0) as usize;
    let st0: *mut SiftColLeafStatsC =
        unsafe { alloc_huge_in(cx, nc.max(1) * size_of::<SiftColLeafStatsC>(), true)? }.cast();
    let z0 = unsafe { zones_new_rs(defs, ncols, cx)? };
    let (st1, z1) = if has_scope {
        let s =
            unsafe { alloc_huge_in(cx, nc.max(1) * size_of::<SiftColLeafStatsC>(), true)? }.cast();
        let z = unsafe { zones_new_rs(defs, ncols, cx)? };
        (s, z)
    } else {
        (ptr::null_mut(), ptr::null_mut())
    };
    Ok((cx, st0, z0, st1, z1))
}

pub(crate) unsafe fn rc_fold_init_leaf_rs(
    st: *mut SiftColLeafStatsC,
    zs_p: *mut c_void,
    ncols: c_int,
) {
    for c in 0..(ncols.max(0) as usize) {
        // SAFETY: `st` has `ncols` elements.
        unsafe { sift_col_leaf_stats_init(st.add(c)) };
    }
    // SAFETY: `zs_p` is `*mut SiftColZonesC`.
    let zs = unsafe { &mut *(zs_p.cast::<SiftColZonesC>()) };
    zs.n = 0;
    zs.units = 0;
    zs.stride = 1;
}

pub(crate) unsafe fn rc_fold_finish_leaf_rs(
    schema: *const SiftColSchema,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    st: *mut SiftColLeafStatsC,
    zs_p: *mut c_void,
) -> Result<(), SiftError> {
    let entries = unsafe { crate::guard::opt_slice(segs, nsegs.max(0) as usize) };
    let sc = unsafe { &*schema };
    let nc = sc.ncols.max(0) as usize;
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
    let mut has_kinds = [false; SIFT_COL_MAX_COLS];
    for c in 0..nc {
        let mut r_hk = SiftF1APgReq::sub(7).p(0, unsafe { sc.cols.add(c) }.cast());
        unsafe { call3(0, &mut r_hk)? };
        has_kinds[c] = r_hk.b[0];
        unsafe {
            (*st.add(c)).rootless = if has_kinds[c] && total > 0.0 {
                rootless / total
            } else {
                0.0
            };
        }
    }
    for e in entries {
        if e.kind != SIFT_SEG_IMMUTABLE && e.kind != F1_SEG_TOMB && e.format < SIFT_COL_FORMAT_KINDS
        {
            for c in 0..nc {
                if has_kinds[c] {
                    unsafe { (*st.add(c)).nokinds = true };
                }
            }
        }
    }
    let zs = unsafe { &mut *(zs_p.cast::<SiftColZonesC>()) };
    let keep_bytes = (zs.n.max(1) as usize) * size_of::<i64>();
    for c in 0..(zs.ncols.max(0) as usize) {
        let lo = unsafe { *zs.lo.add(c) };
        if !lo.is_null() {
            let mut r_l = SiftF1APgReq::sub(3)
                .p(0, lo.cast())
                .u64v(0, keep_bytes as u64)
                .b(1, true);
            unsafe { call3(10, &mut r_l)? };
            unsafe { *zs.lo.add(c) = r_l.p[2].cast() };
            let hi = unsafe { *zs.hi.add(c) };
            let mut r_h = SiftF1APgReq::sub(3)
                .p(0, hi.cast())
                .u64v(0, keep_bytes as u64)
                .b(1, true);
            unsafe { call3(10, &mut r_h)? };
            unsafe { *zs.hi.add(c) = r_h.p[2].cast() };
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rc_fold_pre_add_rs(
    spec_p: *const SiftCPaggSpecC,
    census_p: *const SiftCPaggCensusC,
    nsb: u32,
    is_scope: bool,
    rg: u32,
    gu: u32,
    sg: u32,
    su: u32,
    pre_p: *mut c_void,
) {
    // SAFETY: all pointers are valid.
    let (sp, cen, pre) = unsafe {
        (
            &*spec_p,
            &*census_p,
            &mut *(pre_p.cast::<SiftColPreStatsC>()),
        )
    };
    let w = if cen.units > 0 {
        f64::from(nsb) / f64::from(cen.units)
    } else {
        0.0
    };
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

pub(crate) unsafe fn rc_index_meta_read_rs(
    index: *mut c_void,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut r_m = SiftF1APgReq::sub(6).p(0, index);
    unsafe { call3(13, &mut r_m)? };
    let meta_p = r_m.p[1];
    let stats = unsafe { &mut *(r_m.p[2].cast::<SiftColIndexStatsC>()) };
    let heapoid = r_m.u32s[0];
    let (snap, segs, nsegs, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 1, false, false)? };
    let entries = unsafe { crate::guard::opt_slice(segs, nsegs.max(0) as usize) };
    for e in entries {
        if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_SCOPE) == 0 {
            stats.nrows += e.ndocs;
            stats.bytes += e.bytes;
            stats.nsegments += 1;
            let mut r_ky = SiftF1APgReq::sub(9).p(1, (e as *const SiftSegEntry).cast_mut().cast());
            unsafe { call3(0, &mut r_ky)? };
            if r_ky.b[0] {
                stats.keyed_frac += e.ndocs as f64;
            }
        } else if e.kind != F1_SEG_TOMB {
            stats.nwbuf += 1;
            let mut r_wb = SiftF1APgReq::sub(10).p(1, (e as *const SiftSegEntry).cast_mut().cast());
            unsafe { call3(0, &mut r_wb)? };
            if r_wb.b[0] && e.reserved != 0 {
                let mut r_sm = SiftF1APgReq::sub(8)
                    .p(0, index)
                    .p(1, (e as *const SiftSegEntry).cast_mut().cast());
                unsafe { call3(13, &mut r_sm)? };
                stats.wbuf_ovf_rows += r_sm.u64s[0];
            }
        }
    }
    if stats.nrows > 0 {
        stats.keyed_frac /= stats.nrows as f64;
    }
    stats.nunits = unsafe { sift_cseg_dir_units(snap) } as u32;
    stats.wbuf_ovf = unsafe { sift_cwbuf_overflow(snap) };
    stats.wbuf_jnull = unsafe { sift_cwbuf_jnull(snap) };
    let mut r_op = SiftF1APgReq::sub(2).u(0, heapoid).i(2, ACCESS_SHARE_LOCK);
    unsafe { call3(8, &mut r_op)? };
    let heap = r_op.p[0];
    let vres = {
        let mut r_v = SiftF1APgReq::sub(7).p(0, heap).p(2, r_m.p[2]);
        unsafe { call3(13, &mut r_v) }
    };
    let mut r_cl = SiftF1APgReq::sub(7).p(0, heap).i(2, ACCESS_SHARE_LOCK);
    unsafe { call3_infallible(8, &mut r_cl) };
    vres?;
    Ok((meta_p, snap))
}

pub(crate) unsafe fn stmt_note_pg_rs(qd: *mut c_void, late: bool) -> Result<(), SiftError> {
    let mut r_qd = SiftF1APgReq::sub(0).p(0, qd);
    unsafe { call3(16, &mut r_qd)? };
    let estate = r_qd.p[1];
    let plan_tree = r_qd.p[2];
    let subplans = r_qd.p[3];
    let ps = r_qd.p[4];
    let wrt = r_qd.b[0];
    let mut r_pt = SiftF1APgReq::sub(1).p(0, plan_tree).p(1, ps);
    unsafe { call3(16, &mut r_pt)? };
    let mut spec = r_pt.b[0];
    let mut upd = r_pt.b[1];
    let nsub = unsafe { list_len(subplans) };
    for i in 0..nsub {
        let sp = unsafe { list_nth_ptr(subplans, i) };
        let mut r_sp = SiftF1APgReq::sub(1).p(0, sp).p(1, ps);
        unsafe { call3(16, &mut r_sp)? };
        spec |= r_sp.b[0];
        upd |= r_sp.b[1];
    }
    let end = upd || r_qd.b[1];
    if late {
        spec = false;
        upd = false;
    }
    if !(spec || upd || wrt || end) {
        return Ok(());
    }
    let mut rels_p = ptr::null_mut();
    let mut nrels = 0;
    let mut roots: Vec<u32> = Vec::new();
    if end {
        let mut r_rr = SiftF1APgReq::sub(2).p(0, ps);
        unsafe { call3(16, &mut r_rr)? };
        rels_p = r_rr.p[1];
        nrels = r_rr.i32s[2];
        if r_pt.u32s[0] != INVALID_OID {
            roots.push(r_pt.u32s[0]);
        }
        for i in 0..nsub {
            let sp = unsafe { list_nth_ptr(subplans, i) };
            let mut r_sp = SiftF1APgReq::sub(1).p(0, sp).p(1, ps);
            unsafe { call3(16, &mut r_sp)? };
            if r_sp.u32s[0] != INVALID_OID {
                roots.push(r_sp.u32s[0]);
            }
        }
    }
    let res = unsafe {
        stmt_note_impl(
            estate,
            spec,
            upd,
            wrt,
            end,
            rels_p.cast(),
            nrels,
            if roots.is_empty() {
                ptr::null()
            } else {
                roots.as_ptr()
            },
            roots.len() as c_int,
        )
    };
    if !rels_p.is_null() {
        let mut r_pf = SiftF1APgReq::sub(3).p(0, rels_p);
        unsafe { call3_infallible(10, &mut r_pf) };
    }
    res
}

pub(crate) unsafe fn load_in_copy_rs() -> Result<(bool, bool), SiftError> {
    let mut r_p = SiftF1APgReq::sub(3);
    unsafe { call3(16, &mut r_p)? };
    if !r_p.b[0] {
        return Ok((false, false));
    }
    let relid = r_p.u32s[0];
    if relid == INVALID_OID {
        return Ok((true, false));
    }
    let mut r_tr = SiftF1APgReq::sub(4).u(0, relid);
    unsafe { call3(16, &mut r_tr)? };
    Ok((true, !r_tr.b[0]))
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn aminsert_exec_rs(
    index: *mut c_void,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut c_void,
    batch_seen: bool,
    batch_stmts: c_int,
    batch_updates: c_int,
    batch_blind: bool,
    batch_blind_copy: bool,
) -> Result<bool, SiftError> {
    let imeta = unsafe { rel_meta_info(index)? };
    if imeta.known_out {
        let mut r_st = SiftF1APgReq::sub(2).p(0, index).b(0, true);
        unsafe { call3(15, &mut r_st)? };
        return Ok(false);
    }
    let mut r_cr = SiftF1APgReq::sub(2).p(0, index);
    unsafe { call3(5, &mut r_cr)? };
    if r_cr.b[1] {
        let mut r_st = SiftF1APgReq::sub(2).p(0, index).b(0, true);
        unsafe { call3(15, &mut r_st)? };
        return Ok(false);
    }
    let rel_p = r_cr.p[2];
    let track = r_cr.b[2];
    let rowkey = r_cr.b[3];
    let hmeta = unsafe { rel_meta_info(heap)? };
    // SAFETY: `heap_tid` is valid `ItemPointer`.
    let tid = unsafe { *(heap_tid.cast::<sift_abi::ffi::CItemPointerData>()) };
    let hblk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
    let hoff = tid.ip_posid;
    let supersede = rowkey && batch_updates > 0;
    let speculative = batch_stmts > 0
        || (batch_blind
            && !batch_blind_copy
            && hmeta.is_heap_am
            && unsafe { is_speculative_impl(heap, hblk, hoff)? });
    let xmin = if track && !speculative {
        unsafe { xid_op(1)? }
    } else {
        0
    };
    let mut r_fl = SiftF1APgReq::sub(4);
    unsafe { call3(15, &mut r_fl)? };
    let ref_ok = r_fl.b[0] && xmin != 0 && imeta.indisvalid && hmeta.is_heap_am;
    batch_hook_impl()?;
    let mut r_wb = SiftF1APgReq::sub(3)
        .p(0, rel_p)
        .p(1, values.cast())
        .p(2, isnull.cast())
        .p(3, heap_tid)
        .p(5, index)
        .u(0, xmin)
        .b(0, batch_seen && !speculative)
        .b(1, ref_ok);
    unsafe { call3(15, &mut r_wb)? };
    if supersede {
        unsafe { supersede_impl(index, heap, values, isnull, hblk, hoff, batch_stmts > 0)? };
    } else {
        let mut r_cr2 = SiftF1APgReq::sub(2).p(0, index);
        unsafe { call3(5, &mut r_cr2)? };
        if r_cr2.b[2] && !r_cr2.b[3] {
            let mut r_fl2 = SiftF1APgReq::sub(4).p(0, index);
            unsafe { call3(15, &mut r_fl2)? };
            if !r_fl2.b[1] && r_fl2.b[2] {
                let mut r_ar = SiftF1APgReq::sub(2)
                    .p(0, index)
                    .p(1, heap)
                    .p(2, values.cast())
                    .p(3, isnull.cast());
                unsafe { call3(15, &mut r_ar)? };
            }
        }
    }
    let mut r_mt = SiftF1APgReq::sub(2).u(0, imeta.oid).b(1, true);
    unsafe { call3(15, &mut r_mt)? };
    Ok(true)
}
