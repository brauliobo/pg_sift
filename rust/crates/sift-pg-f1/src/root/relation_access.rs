//! Rust orchestration for Format 1 `rel_ops`, `rel_cache` (zones/prestats/meta), and `am`
//! (`stmt_note`, `load_in_copy`, `aminsert_exec`), replacing C loops in `f1_pg_hooks_{a,b}.c`.

use crate::abi::pg_req::{
    RootColumn, RootDescriptor, RootFormat, RootLimit, RootMemory, RootOpen, RootOptions,
    RootPredicate, RootQuery, RootStats, RootWriteBuffer,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::pg_leaf;
use std::ffi::CString;
use std::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::abi::bm::{SIFT_COL_MAX_COLS, SIFT_COLK_GROUP, SIFT_SEG_IMMUTABLE};

use crate::abi::src::SiftColIndexStatsC;
use crate::bm25::SiftSegEntry;
use crate::common::alloc_huge_in;
use crate::core::store_card::SiftColZonesC;
use crate::kll::SiftKllSpecCol;
use crate::pagg::opt::{sift_cpagg_auto_list, sift_cpagg_leaf_list};
use crate::pagg::opt_parse::{
    sift_cpagg_calendar_apply, sift_cpagg_rollup_apply, sift_cpagg_rows_apply,
    sift_cpagg_spec_parse,
};
use crate::pagg::types::{SiftCPaggCensusC, SiftCPaggSpecC};
use crate::root::am::{batch_hook_impl, sift_col_format_minor, stmt_note_impl};
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM, cstr_of,
    dir_read_snap, list_len, list_nth_ptr, opt_str, pg_error, pg_option_err, rel_meta_info, xid_op,
};
use crate::root::rel_ops::F1RelOptViewC;
use crate::root::supersede::{is_speculative_impl, supersede_impl};
use crate::seg::SiftColLeafStatsC;
use crate::seg::seg_core_exports::sift_cseg_dir_units;
use crate::seg::zone_prune::sift_col_leaf_stats_init;
use crate::table::col::api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::table::col::gorder_meta::{
    sift_cgord_layout_parse, sift_cgord_leaf_array_ok, sift_cgord_leaf_ok, sift_cgord_leaf_text,
};
use crate::table::col::point::sift_cpoint_spec_parse;
use crate::table::col::runs::sift_crun_leaf_ok;
use crate::table::col::setsum::sift_cset_keys_parse;
use crate::track::INVALID_OID;
use crate::wbuf::core_wbuf::{sift_cwbuf_jnull, sift_cwbuf_overflow};

use crate::abi::bm::SIFT_COL_FORMAT_KINDS;
use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::maint::merge_exec::SIFT_SEG_ROOTS;
use crate::seg::SIFT_COL_ZONE_SAMPLE;
const F1_SEG_TOMB: u8 = 4;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColPreStatsC {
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
    index: *mut HostRel,
    r_p: *mut c_void,
    names: *mut *mut c_char,
) -> Result<(F1RelOptViewC, u32, u32, u32), SiftError> {
    let mut r_cp = pg_leaf!(RootColumn; i32s_0: 1, p0: index.cast(), p1: r_p, p2: names.cast());
    unsafe { r_cp.try_call()? };
    let mut r_rel = pg_leaf!(RootOptions; i32s_0: 2, p0: index.cast(), p1: r_p);
    unsafe { r_rel.try_call()? };
    let schema: *const SiftColSchema = r_rel.p3.cast();
    let pagg: *mut SiftCPaggSpecC = r_rel.p4.cast();
    let names_c = names.cast::<*const c_char>();

    let parsers: [(
        &'static CStr,
        i32,
        unsafe fn(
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

    let mut r_opt = pg_leaf!(RootOptions; i32s_0: 0, p0: index.cast());
    unsafe { r_opt.try_call()? };
    let meta = unsafe { rel_meta_info(index)? };
    let cc_opt = unsafe { opt_str(index, 4) };
    let cc_off = unsafe { CStr::from_ptr(cc_opt) }.to_bytes() == b"off";
    let ko_bits = r_opt.u32s_1;
    let view = F1RelOptViewC {
        ncols: r_rel.i32s_5,
        natts: r_rel.i32s_4,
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
        ko_lead_str: r_opt.p1.cast(),
        ko_last_str: r_opt.p2.cast(),
        count_cols_off: cc_off,
        _pad: [0; 7],
        first: r_rel.p7.cast(),
        ret: r_rel.p8.cast(),
        schema,
        pagg,
        cut: r_rel.p5.cast(),
        ncut: r_rel.p6.cast(),
    };
    Ok((view, r_opt.u32s_2, meta.oid, r_opt.u32s_3))
}

pub(crate) unsafe fn relops_init_specs_part2_rs(
    index: *mut HostRel,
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
            let mut r_att = pg_leaf!(RootDescriptor; i32s_0: i32::from(attno), p0: index.cast());
            unsafe { r_att.try_call()? };
            pg.gorder_coll[i] = r_att.u32s_1;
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
        if pg.gorder_group_auto {
            for (separator, columns) in [
                (b';', pg.gorder_with.as_mut_ptr()),
                (b',', pg.gorder_only.as_mut_ptr()),
            ] {
                if let Some(pos) = slice.iter().position(|&b| b == separator) {
                    let list = CString::new(&slice[pos + 1..]).unwrap_or_default();
                    let e = unsafe {
                        sift_cpagg_leaf_list(
                            list.as_ptr(),
                            schema,
                            names_c,
                            columns,
                            Some(sift_cgord_leaf_ok),
                            c"not an integer, date or timestamp column".as_ptr(),
                        )
                    };
                    if !e.is_null() {
                        unsafe { col_opt_err_rs(c"order_array_group", oag_opt, e)? };
                    }
                    pg.gorder_listed |= separator == b';';
                    slice = &slice[..pos];
                }
            }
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
    let mut r_h1 = pg_leaf!(RootColumn; i32s_0: 2, p0: hll_opt.cast_mut().cast(), p1: schema.cast_mut().cast(), p2: names.cast(), p3: pg.hll.as_mut_ptr().cast());
    unsafe { r_h1.try_call()? };
    if !r_h1.p4.is_null() {
        unsafe { col_opt_err_rs(c"hll_columns", hll_opt, r_h1.p4.cast())? };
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
    let mut r_sk = pg_leaf!(RootFormat; i32s_0: 12, p0: sk_opt.cast_mut().cast(), p1: cols.as_mut_ptr().cast());
    unsafe { r_sk.try_call()? };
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
            let sb = unsafe { crate::guard::opt_slice(col.name.cast::<u8>(), col.len as usize) };
            hll_names.push_str(core::str::from_utf8(sb).unwrap_or(""));
            if col.quoted {
                hll_names.push('"');
            }
        }
    }
    let c_hll_sk = cstr_of(&hll_names);
    let mut r_h2 = pg_leaf!(RootColumn; i32s_0: 2, p0: c_hll_sk.as_ptr().cast_mut().cast(), p1: schema.cast_mut().cast(), p2: names.cast(), p3: pg.hll.as_mut_ptr().cast());
    unsafe { r_h2.try_call()? };
    if !r_h2.p4.is_null() {
        unsafe { col_opt_err_rs(c"sketches", sk_opt, r_h2.p4.cast())? };
    }

    for (id, key, columns) in [
        (1, c"point_tid_columns", pg.point_tid.as_mut_ptr()),
        (4, c"count_columns", pg.count.as_mut_ptr()),
    ] {
        let opt = unsafe { opt_str(index, id) };
        let e = unsafe { sift_cpoint_spec_parse(opt, schema, names_c, columns) };
        if !e.is_null() {
            unsafe { col_opt_err_rs(key, opt, e)? };
        }
    }
    Ok(())
}

pub(crate) unsafe fn relops_parse_key_cut_rs(
    index: *mut HostRel,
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
        let mut r_tk = pg_leaf!(RootColumn; i32s_0: 3, p0: p.cast_mut().cast());
        unsafe { r_tk.try_call()? };
        p = r_tk.p0.cast();
        let tok: *mut c_char = r_tk.p1.cast();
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
                let mut r_sh = pg_leaf!(RootPredicate; i32s_0: 6, p0: cols.cast(), i32s_2: id);
                unsafe { r_sh.try_call()? };
                r_sh.b0
            }
        } else {
            false
        };
        if !ok {
            let ts = core::str::from_utf8(tok_b).unwrap_or("");
            let msg = cstr_of(&format!(
                "\"{ts}\" is not an integer, date, timestamp, numeric or float column of the index (at most {max_cut})"
            ));
            let mut r_pf = pg_leaf!(RootMemory; i32s_0: 3, p0: tok.cast());
            unsafe {
                let _ = r_pf.try_call();
            };
            return unsafe { pg_option_err(c"key_cut".as_ptr(), kc_opt, msg.as_ptr()) };
        }
        unsafe {
            let cur = *ncut;
            *cut.add(cur as usize) = id;
            *ncut = cur + 1;
        }
        let mut r_pf = pg_leaf!(RootMemory; i32s_0: 3, p0: tok.cast());
        unsafe {
            let _ = r_pf.try_call();
        };
        if unsafe { *p } == b',' as c_char {
            p = unsafe { p.add(1) };
        }
    }
    Ok(())
}

pub(crate) unsafe fn relops_alter_check_rs(index: *mut HostRel) -> Result<(), SiftError> {
    let mut r_re = pg_leaf!(RootPredicate; i32s_0: 3, p0: index.cast());
    unsafe { r_re.try_call()? };
    if r_re.b0 {
        let (snap, segs, nsegs, _, _, _, _, _, _) =
            unsafe { dir_read_snap(index, 0, false, false)? };
        let res = (|| -> Result<(), SiftError> {
            let mut r_hl =
                pg_leaf!(RootStats; i32s_0: 3, p0: segs.cast_mut().cast(), i32s_2: nsegs, b1: true);
            unsafe { r_hl.try_call()? };
            if r_hl.b0 {
                let mut r_rf = pg_leaf!(RootStats; i32s_0: 2, p0: index.cast(), p1: c"column definitions".as_ptr().cast_mut().cast(), b1: true);
                unsafe { r_rf.try_call()? };
            }
            Ok(())
        })();
        unsafe { crate::execution_kernels::sift_dir_free(snap) };
        res
    } else {
        let mut r_ar = pg_leaf!(RootColumn; i32s_0: 4, p0: index.cast());
        unsafe { r_ar.try_call() }
    }
}

pub(crate) unsafe fn relops_check_build_features_rs(
    heap: *mut HostRel,
    index: *mut HostRel,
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
    let mut r_sk = pg_leaf!(RootPredicate; i32s_0: 4, p0: index.cast());
    unsafe { r_sk.try_call()? };
    if r_sk.b0 {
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
        let mut r_cp = pg_leaf!(RootColumn; i32s_0: 5, p0: heap.cast(), p1: index.cast());
        unsafe { r_cp.try_call()? };
    }
    Ok(())
}

pub(crate) unsafe fn relops_pagg_hash_rs(index: *mut HostRel) -> Result<u32, SiftError> {
    let hash_s = |p: *const c_char| -> Result<u32, SiftError> {
        let len = unsafe { CStr::from_ptr(p) }.to_bytes().len() as i32;
        let mut r = pg_leaf!(RootLimit; i32s_0: 4, p0: p.cast_mut().cast(), i32s_2: len);
        unsafe { r.try_call()? };
        Ok(r.u32s_0)
    };
    let ha = hash_s(unsafe { opt_str(index, 6) })?;
    let hb = hash_s(unsafe { opt_str(index, 7) })?;
    let hc = hash_s(unsafe { opt_str(index, 8) })?;
    let hd = hash_s(unsafe { opt_str(index, 9) })?;
    let mut r_opt = pg_leaf!(RootOptions; i32s_0: 0, p0: index.cast());
    unsafe { r_opt.try_call()? };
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
        for (c, d) in sift_pg_base::guard::opt_slice(defs, nc).iter().enumerate() {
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
    index: *mut HostRel,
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
    let mut r_df = pg_leaf!(RootOptions; i32s_0: 3, p0: index.cast());
    unsafe { r_df.try_call()? };
    // SAFETY: `r_df.p1` is `*const SiftColIndexMeta`; `cols` is at offset 24 (after oid, oid, bool, bool, pad, natts, ncols).
    // Safer: read schema via `sift_col_rel` or read `cols` from `SiftColRel`:
    let mut r_rel = pg_leaf!(RootOptions; i32s_0: 2, p0: index.cast());
    unsafe { r_rel.try_call()? };
    let schema: *const SiftColSchema = r_rel.p3.cast();
    let defs = unsafe { (*schema).cols };
    let mut r_cx = pg_leaf!(RootMemory; i32s_0: 1, p1: c"sift cache leaf statistics".as_ptr().cast_mut().cast());
    unsafe { r_cx.try_call()? };
    let cx: *mut HostMemCtx = r_cx.p2.cast();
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
        let mut r_hk = pg_leaf!(RootPredicate; i32s_0: 7, p0: unsafe { sc.cols.add(c) }.cast());
        unsafe { r_hk.try_call()? };
        has_kinds[c] = r_hk.b0;
        unsafe {
            (*st.add(c)).rootless = if has_kinds[c] && total > 0.0 {
                rootless / total
            } else {
                0.0
            };
        }
    }
    for e in entries {
        if e.kind != SIFT_SEG_IMMUTABLE
            && e.kind != F1_SEG_TOMB
            && e.format < SIFT_COL_FORMAT_KINDS as u8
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
            let mut r_l =
                pg_leaf!(RootMemory; i32s_0: 3, p0: lo.cast(), u64s_0: keep_bytes as u64, b1: true);
            unsafe { r_l.try_call()? };
            unsafe { *zs.lo.add(c) = r_l.p2.cast() };
            let hi = unsafe { *zs.hi.add(c) };
            let mut r_h =
                pg_leaf!(RootMemory; i32s_0: 3, p0: hi.cast(), u64s_0: keep_bytes as u64, b1: true);
            unsafe { r_h.try_call()? };
            unsafe { *zs.hi.add(c) = r_h.p2.cast() };
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn rc_fold_pre_add_rs(
    spec_p: *const SiftCPaggSpecC,
    census_p: &SiftCPaggCensusC,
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
    index: *mut HostRel,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut r_m = pg_leaf!(RootColumn; i32s_0: 6, p0: index.cast());
    unsafe { r_m.try_call()? };
    let meta_p = r_m.p1;
    let stats = unsafe { &mut *(r_m.p2.cast::<SiftColIndexStatsC>()) };
    let heapoid = r_m.u32s_0;
    let (snap, segs, nsegs, _, _, _, _, _, _) = unsafe { dir_read_snap(index, 1, false, false)? };
    let entries = unsafe { crate::guard::opt_slice(segs, nsegs.max(0) as usize) };
    for e in entries {
        if e.kind == SIFT_SEG_IMMUTABLE && (e.flags & SIFT_SEG_SCOPE) == 0 {
            stats.nrows += e.ndocs;
            stats.bytes += e.bytes;
            stats.nsegments += 1;
            let mut r_ky = pg_leaf!(RootPredicate; i32s_0: 9, p1: (e as *const SiftSegEntry).cast_mut().cast());
            unsafe { r_ky.try_call()? };
            if r_ky.b0 {
                stats.keyed_frac += e.ndocs as f64;
            }
        } else if e.kind != F1_SEG_TOMB {
            stats.nwbuf += 1;
            let mut r_wb = pg_leaf!(RootPredicate; i32s_0: 10, p1: (e as *const SiftSegEntry).cast_mut().cast());
            unsafe { r_wb.try_call()? };
            if r_wb.b0 && e.reserved != 0 {
                let mut r_sm = pg_leaf!(RootColumn; i32s_0: 8, p0: index.cast(), p1: (e as *const SiftSegEntry).cast_mut().cast());
                unsafe { r_sm.try_call()? };
                stats.wbuf_ovf_rows += r_sm.u64s_0;
            }
        }
    }
    if stats.nrows > 0 {
        stats.keyed_frac /= stats.nrows as f64;
    }
    stats.nunits = unsafe { sift_cseg_dir_units(snap) } as u32;
    stats.wbuf_ovf = unsafe { sift_cwbuf_overflow(snap) };
    stats.wbuf_jnull = unsafe { sift_cwbuf_jnull(snap) };
    let mut r_op = pg_leaf!(RootOpen; i32s_0: 2, u32s_0: heapoid, i32s_2: ACCESS_SHARE_LOCK);
    unsafe { r_op.try_call()? };
    let heap = r_op.p0;
    let vres = {
        let mut r_v = pg_leaf!(RootColumn; i32s_0: 7, p0: heap, p2: r_m.p2);
        unsafe { r_v.try_call() }
    };
    let mut r_cl = pg_leaf!(RootOpen; i32s_0: 7, p0: heap, i32s_2: ACCESS_SHARE_LOCK);
    unsafe {
        let _ = r_cl.try_call();
    };
    vres?;
    Ok((meta_p, snap))
}

pub(crate) unsafe fn stmt_note_pg_rs(qd: *mut c_void, late: bool) -> Result<(), SiftError> {
    let mut r_qd = pg_leaf!(RootQuery; i32s_0: 0, p0: qd);
    unsafe { r_qd.try_call()? };
    let estate = r_qd.p1;
    let plan_tree = r_qd.p2;
    let subplans = r_qd.p3;
    let ps = r_qd.p4;
    let wrt = r_qd.b0;
    let mut r_pt = pg_leaf!(RootQuery; i32s_0: 1, p0: plan_tree, p1: ps);
    unsafe { r_pt.try_call()? };
    let mut spec = r_pt.b0;
    let mut upd = r_pt.b1;
    let nsub = unsafe { list_len(subplans) };
    for i in 0..nsub {
        let sp = unsafe { list_nth_ptr(subplans, i) };
        let mut r_sp = pg_leaf!(RootQuery; i32s_0: 1, p0: sp, p1: ps);
        unsafe { r_sp.try_call()? };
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
    let mut rels_p = ptr::null_mut();
    let mut nrels = 0;
    let mut roots: Vec<u32> = Vec::new();
    if end {
        let mut r_rr = pg_leaf!(RootQuery; i32s_0: 2, p0: ps);
        unsafe { r_rr.try_call()? };
        rels_p = r_rr.p1;
        nrels = r_rr.i32s_2;
        if r_pt.u32s_0 != INVALID_OID {
            roots.push(r_pt.u32s_0);
        }
        for i in 0..nsub {
            let sp = unsafe { list_nth_ptr(subplans, i) };
            let mut r_sp = pg_leaf!(RootQuery; i32s_0: 1, p0: sp, p1: ps);
            unsafe { r_sp.try_call()? };
            if r_sp.u32s_0 != INVALID_OID {
                roots.push(r_sp.u32s_0);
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
        let mut r_pf = pg_leaf!(RootMemory; i32s_0: 3, p0: rels_p);
        unsafe {
            let _ = r_pf.try_call();
        };
    }
    res
}

pub(crate) unsafe fn load_in_copy_rs() -> Result<(bool, bool), SiftError> {
    let mut r_p = pg_leaf!(RootQuery; i32s_0: 3);
    unsafe { r_p.try_call()? };
    if !r_p.b0 {
        return Ok((false, false));
    }
    let relid = r_p.u32s_0;
    if relid == INVALID_OID {
        return Ok((true, false));
    }
    let mut r_tr = pg_leaf!(RootQuery; i32s_0: 4, u32s_0: relid);
    unsafe { r_tr.try_call()? };
    Ok((true, !r_tr.b0))
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn aminsert_exec_rs(
    index: *mut HostRel,
    values: *mut usize,
    isnull: *mut bool,
    heap_tid: *mut c_void,
    heap: *mut HostRel,
    batch_seen: bool,
    batch_stmts: c_int,
    batch_updates: c_int,
    batch_blind: bool,
    batch_blind_copy: bool,
) -> Result<bool, SiftError> {
    let imeta = unsafe { rel_meta_info(index)? };
    if imeta.known_out {
        let mut r_st = pg_leaf!(RootWriteBuffer; i32s_0: 2, p0: index.cast(), b0: true);
        unsafe { r_st.try_call()? };
        return Ok(false);
    }
    let mut r_cr = pg_leaf!(RootOptions; i32s_0: 2, p0: index.cast());
    unsafe { r_cr.try_call()? };
    if r_cr.b1 {
        let mut r_st = pg_leaf!(RootWriteBuffer; i32s_0: 2, p0: index.cast(), b0: true);
        unsafe { r_st.try_call()? };
        return Ok(false);
    }
    let rel_p = r_cr.p2;
    let track = r_cr.b2;
    let rowkey = r_cr.b3;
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
    let mut r_fl = pg_leaf!(RootWriteBuffer; i32s_0: 4);
    unsafe { r_fl.try_call()? };
    let ref_ok = r_fl.b0 && xmin != 0 && imeta.indisvalid && hmeta.is_heap_am;
    batch_hook_impl()?;
    let mut r_wb = pg_leaf!(RootWriteBuffer; i32s_0: 3, p0: rel_p, p1: values.cast(), p2: isnull.cast(), p3: heap_tid, p5: index.cast(), u32s_0: xmin, b0: batch_seen && !speculative, b1: ref_ok);
    unsafe { r_wb.try_call()? };
    if supersede {
        unsafe { supersede_impl(index, heap, values, isnull, hblk, hoff, batch_stmts > 0)? };
    } else {
        let mut r_cr2 = pg_leaf!(RootOptions; i32s_0: 2, p0: index.cast());
        unsafe { r_cr2.try_call()? };
        if r_cr2.b2 && !r_cr2.b3 {
            let mut r_fl2 = pg_leaf!(RootWriteBuffer; i32s_0: 4, p0: index.cast());
            unsafe { r_fl2.try_call()? };
            if !r_fl2.b1 && r_fl2.b2 {
                let mut r_ar = pg_leaf!(RootWriteBuffer; i32s_0: 2, p0: index.cast(), p1: heap.cast(), p2: values.cast(), p3: isnull.cast());
                unsafe { r_ar.try_call()? };
            }
        }
    }
    let mut r_mt = pg_leaf!(RootWriteBuffer; i32s_0: 2, u32s_0: imeta.oid, b1: true);
    unsafe { r_mt.try_call()? };
    Ok(true)
}
