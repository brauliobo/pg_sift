//! Format 1 build-time global-order and point-directory defaults
//! (`src/col/f1/keycols/{gorder,point}.c` cutover).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::f1_gorder_meta::{
    sift_cgord_leaf_numeric, sift_cgord_leaf_ok, sift_cgord_leaf_text, sift_cgord_leaf_time,
};
use crate::flip7_core_root::col_dictcache_api::{sift_cdict_cache_budget, sift_cdict_parsed_bytes};
use crate::r3_f1_bm_ffi::abi::SIFT_COL_FORMAT_PRESENCE;
use crate::r3_f1_bm_ffi::keycols::{
    KeycolsRelInfoC, auto_list_body, cstr_to_str, get_opt_string, is_entity_impl, point_key_impl,
    scope_key_impl, set_opt, sift_col_format_minor, sift_r3_kc_analyze_if_unknown,
    sift_r3_kc_col_nullfrac, sift_r3_kc_est_index_bytes, sift_r3_kc_heap_attno,
    sift_r3_kc_heap_rows, sift_r3_kc_leaf_name, sift_r3_kc_opt_flags, sift_r3_kc_rel_info,
};
use crate::r3_f1_bm_ffi::seg::dict::cdict_perm_bits;

pub const GORD_AUTO_ROWS: f64 = 100_000.0;
pub const GORD_AUTO_DISTINCT: f64 = 1000.0;
pub const GORD_AUTO_CORR: f64 = 0.99;
pub const POINT_AUTO_UNIQUE: f64 = 0.5;
pub const GORD_KEYORDER_ENTITIES: f64 = 10.0;
pub const SCOPE_KEY_DISTINCT: f64 = 4096.0;
pub const SCOPE_KEY_DEPTH: f64 = 100.0;
pub const SCOPE_KEY_RATIO: f64 = 8.0;

pub(super) const GORD_AUTO_MAX: usize = 2;
pub(super) const SIFT_CGORD_ENDS_LEAVES: usize = 8;
pub(super) const GORD_TEXT_SPEEDUP: f64 = 300.0;
pub(super) const GORD_TEXT_WRITE_C: f64 = 62.0;
pub(super) const GORD_TEXT_WRITE_LOC: f64 = 420.0;
pub(super) const GORD_TIES_OFFSET: f64 = 10_000.0;
pub(super) const GORD_TIES_SPEEDUP: f64 = 0.37;
pub(super) const GORD_TIES_BYTES: f64 = 3.0;
pub(super) const GORD_TIES_WRITE: f64 = 11.0;
pub(super) const GORD_TEXT_WIDTH: i32 = 64;
pub(super) const GORD_ROW_OVERHEAD: f64 = 1.3;
pub(super) const GORD_GROUP_DISTINCT: f64 = 100.0;
pub(super) const GORD_GROUP_DEPTH: f64 = 3.0;
pub(super) const GORD_GROUP_BYTES: f64 = 5.6;
pub(super) const GORD_GROUP_SPEEDUP: f64 = 3.5;
pub(super) const GORD_ENDS_BYTES: f64 = 2.4;
pub(super) const GORD_GROUP_WRITE: f64 = 6.0;
pub(super) const CDICT_CODES_PCT: f64 = 75.0;
pub(super) const SIFT_CPOINT_BUILD_ROWS: f64 = (1u32 << 25) as f64;
pub(super) const SIFT_CGORD_GRP_PACK_MIN: f64 = 1024.0;
pub(super) const SIFT_CGORD_GRPENT: f64 = 24.0;

pub(super) const POINT_AUTO_FIXED: f64 = 170_000.0;
pub(super) const POINT_AUTO_ROW: f64 = 5.0;
pub(super) const POINT_AUTO_LOOKUP: f64 = 200_000.0;
pub(super) const POINT_AUTO_MIN_SAVED: f64 = 100_000.0;
pub(super) const POINT_AUTO_BUILD_PCT: f64 = 21.0;
pub(super) const POINT_AUTO_ORDER_SPEEDUP: f64 = 1.7;
pub(super) const POINT_AUTO_BTREE_FILL: f64 = 0.9;
pub(super) const POINT_AUTO_UNIT_ROWS: f64 = 47_000.0;
pub(super) const POINT_AUTO_ORDER_ROW: f64 = 13.0;
pub(super) const POINT_AUTO_MIN_SAVED_ORDERED: f64 = 500_000.0;
pub(super) const SIFT_CPOINT_PK_BUCKET: f64 = 64.0;
pub(super) const SIFT_CPOINT_PK_RBITS: f64 = 16.0;
pub(super) use sift_abi::pg::BLCKSZ;

#[derive(Copy, Clone, Default)]
pub(super) struct GordCand {
    leaf: usize,
    time: bool,
    text: bool,
    ties: bool,
    nofit: bool,
    grouped: bool,
    point: bool,
    corr: f64,
    bytes: f64,
    write: f64,
    benefit: f64,
    nullfrac: f64,
}

unsafe extern "C" {
    pub(super) fn sift_r3_kc_group_btree(
        heap: *mut c_void,
        index: *mut c_void,
        hatt: i16,
        oid_out: *mut u32,
        name_out: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_kc_text_loc_cmp(
        index: *mut c_void,
        attno: i16,
        is_loc_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_kc_point_base_bytes(
        heap: *mut c_void,
        index: *mut c_void,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_kc_int_range_bits(
        heap: *mut c_void,
        hatt: i16,
        attlen_out: *mut i16,
        bits_out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_r3_kc_heap_tuples_est(
        heap: *mut c_void,
        out: *mut f64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(super) fn gord_table_row_bytes(rows: f64, ndist: f64, nullfrac: f64) -> f64 {
    let seg = rows.clamp(1.0, SIFT_CPOINT_BUILD_ROWS);
    let groups = ndist * (1.0 - (-seg / ndist.max(1.0)).exp());
    let packed = groups >= SIFT_CGORD_GRP_PACK_MIN && nullfrac * seg < 1.0;
    let per = if packed {
        (ndist.max(2.0).log2().ceil() + (seg + 1.0).log2().ceil()) / 8.0
    } else {
        SIFT_CGORD_GRPENT
    };
    groups * per / seg
}

pub(super) fn group_named(gopt: &str, name: &str) -> bool {
    let (body, autolist) = auto_list_body(gopt);
    if !autolist {
        return false;
    }
    let first = body.split([',', ';']).next().unwrap_or("").trim();
    first == name
}

pub(super) fn point_dir_bytes(rows: f64, range_bits: f64) -> f64 {
    let payload = rows.max(2.0).log2().ceil() + 1.0;
    let mut rem = SIFT_CPOINT_PK_RBITS;
    if range_bits >= 0.0 {
        rem = rem.min((range_bits - rows.max(2.0).log2() + SIFT_CPOINT_PK_BUCKET.log2()).max(0.0));
    }
    (rem + payload) / 8.0 + 4.0 / SIFT_CPOINT_PK_BUCKET
}

pub(super) fn list_len(list: Option<&str>) -> usize {
    let Some(s) = list else { return 0 };
    if s.is_empty() {
        return 0;
    }
    s.bytes().filter(|&b| b == b',').count() + 1
}

pub(crate) unsafe fn arrays_open(index: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let opt = unsafe { get_opt_string(index, 2)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let gopt = unsafe { get_opt_string(index, 7)? }.unwrap_or_default();
    if let Some(ref o) = opt {
        let (_, auto_o) = auto_list_body(o);
        if !auto_o {
            return Ok(false);
        }
    }
    let (_, auto_g) = auto_list_body(&gopt);
    Ok(
        sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
            >= i32::from(SIFT_COL_FORMAT_PRESENCE)
            && (gopt.is_empty() || auto_g || gopt == "off"),
    )
}

pub(crate) unsafe fn auto_gorder_impl(
    heap: *mut c_void,
    index: *mut c_void,
    layout: bool,
) -> Result<(), SiftError> {
    let (mut ko_auto, mut kc_auto, mut dl_auto, mut rk_on, mut arrlen, mut has_scope) =
        (false, false, false, false, 0, false);
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_opt_flags`.
    unsafe {
        sift_r3_kc_opt_flags(
            index,
            &mut ko_auto,
            &mut kc_auto,
            &mut dl_auto,
            &mut rk_on,
            &mut arrlen,
            &mut has_scope,
        );
    }
    if layout && ko_auto {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        unsafe { set_opt(index, c"key_order", None)? };
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let opt = unsafe { get_opt_string(index, 2)? };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let gopt = unsafe { get_opt_string(index, 7)? }.unwrap_or_default();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let ko = unsafe { get_opt_string(index, 0)? }.unwrap_or_default();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `get_opt_string`.
    let kc = unsafe { get_opt_string(index, 8)? }.unwrap_or_default();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_opt_flags`.
    unsafe {
        sift_r3_kc_opt_flags(
            index,
            &mut ko_auto,
            &mut kc_auto,
            &mut dl_auto,
            &mut rk_on,
            &mut arrlen,
            &mut has_scope,
        );
    }
    let keyorder = layout && ko.is_empty() && gopt != "off" && (kc_auto || kc == "off");
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `arrays_open`.
    if !unsafe { arrays_open(index)? } {
        return Ok(());
    }
    let (_, gauto) = auto_list_body(&gopt);
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_analyze_if_unknown`.
        unsafe { sift_r3_kc_analyze_if_unknown(heap, index, eb) }
    })?;
    let mut rows = 0.0f64;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_rows`.
        unsafe { sift_r3_kc_heap_rows(heap, &mut rows, eb) }
    })?;
    if rows < GORD_AUTO_ROWS {
        return Ok(());
    }
    let mut est_idx = 0.0f64;
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_est_index_bytes`.
        unsafe { sift_r3_kc_est_index_bytes(heap, index, &mut est_idx, eb) }
    })?;
    let index_bytes = est_idx + GORD_ROW_OVERHEAD;
    // SAFETY: Zero-initialized representation is valid for this C-ABI struct.
    let mut rel: KeycolsRelInfoC = unsafe { core::mem::zeroed() };
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_rel_info`.
        unsafe { sift_r3_kc_rel_info(index, &mut rel, eb) }
    })?;
    // SAFETY: `rel.schema` is valid and non-null per caller contract.
    let ncols = unsafe { (*rel.schema).ncols as usize };

    let mut cand: Vec<GordCand> = Vec::new();
    for c in 0..ncols {
        // SAFETY: `rel.schema` is valid and non-null per caller contract.
        let d = unsafe { &*(*rel.schema).cols.add(c) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
        let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_text`.
        let text = unsafe { sift_cgord_leaf_text(d) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_ok`.
        let leaf_ok = unsafe { sift_cgord_leaf_ok(rel.schema, d) };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_numeric`.
        let leaf_num = unsafe { sift_cgord_leaf_numeric(rel.schema, d) };
        if d.parent >= 0 || hatt == 0 || !(text || leaf_ok || leaf_num) {
            continue;
        }
        let mut cut = false;
        for k in 0..(rel.ncut as usize) {
            cut |= rel.cut[k] == (c as c_int);
        }
        cut = cut && rel.key_cut;
        // SAFETY: queries column stats for `hatt`.
        let Some((ndistinct, mut cr, width)) = (unsafe { super::kc_col_stats(heap, hatt)? }) else {
            continue;
        };
        if text && width > GORD_TEXT_WIDTH {
            continue;
        }
        let point = if !cut && cr >= GORD_AUTO_CORR {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `point_key_impl`.
            if let Some(pcr) = unsafe { point_key_impl(heap, index, rel.schema, d)? } {
                cr = pcr;
                true
            } else {
                false
            }
        } else {
            false
        };
        let nofit = (cut || cr >= GORD_AUTO_CORR) && !point;
        let ties = !nofit && ndistinct < GORD_AUTO_DISTINCT;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_time`.
        let is_time = unsafe { sift_cgord_leaf_time(d) };
        if ((ties || nofit) && (text || !is_time || ndistinct < 2.0)) || (nofit && !leaf_ok) {
            continue;
        }
        let mut nullfrac = 0.0f64;
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_col_nullfrac`.
            unsafe { sift_r3_kc_col_nullfrac(heap, hatt, &mut nullfrac, eb) }
        })?;
        let mut gc = GordCand {
            leaf: c,
            time: is_time,
            text,
            ties,
            nofit,
            grouped: leaf_ok && !point,
            point,
            corr: cr,
            bytes: 0.0,
            write: 0.0,
            benefit: 0.0,
            nullfrac,
        };
        if ties {
            let group = rows * nullfrac.max((1.0 - nullfrac) / ndistinct);
            gc.bytes = GORD_TIES_BYTES;
            gc.write = GORD_TIES_WRITE * 7.0 / f64::from(rel.indnatts);
            gc.benefit = (GORD_TIES_SPEEDUP * rows / (GORD_TIES_OFFSET + group)).max(1.0);
        }
        if text {
            let distinct = (ndistinct / rows.max(1.0)).min(1.0);
            let w_clamped = f64::from(width.min(255));
            let nd_u32 = ndistinct.min(f64::from(u32::MAX)) as u32;
            let parsed = sift_cdict_parsed_bytes((ndistinct * w_clamped) as usize, nd_u32) as f64;
            let budget = (sift_cdict_cache_budget() as f64) * CDICT_CODES_PCT / 100.0;
            if parsed > budget {
                gc.bytes = 4.4 + w_clamped * distinct * 0.9;
            } else {
                gc.bytes =
                    4.4 + distinct * (f64::from(cdict_perm_bits(nd_u32)) / 8.0 + w_clamped * 0.1);
            }
            let mut is_loc = false;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_text_loc_cmp`.
                unsafe { sift_r3_kc_text_loc_cmp(index, d.attno, &mut is_loc, eb) }
            })?;
            gc.write = (if is_loc {
                GORD_TEXT_WRITE_LOC
            } else {
                GORD_TEXT_WRITE_C
            }) * 4.0
                / f64::from(rel.indnatts);
        }
        cand.push(gc);
    }

    cand.sort_unstable_by(|x, y| {
        y.time
            .cmp(&x.time)
            .then_with(|| y.text.cmp(&x.text))
            .then_with(|| {
                if x.text {
                    x.leaf.cmp(&y.leaf)
                } else {
                    ((x.corr * 10.0) as i32)
                        .cmp(&((y.corr * 10.0) as i32))
                        .then_with(|| x.leaf.cmp(&y.leaf))
                }
            })
    });

    let mut fit = vec![false; cand.len()];
    let mut gsel = vec![false; cand.len()];
    let mut timepick = false;
    for (i, c) in cand.iter().enumerate() {
        fit[i] = if c.nofit {
            false
        } else if c.text {
            let b = GORD_TEXT_SPEEDUP.log2() / 1.05f64.log2();
            let cost = c.bytes / index_bytes * 100.0 / 3.0 + c.write / 5.0;
            b > cost
        } else if c.ties {
            let b = c.benefit.log2() / 1.05f64.log2();
            let cost = c.bytes / index_bytes * 100.0 / 3.0 + c.write / 5.0;
            b > cost
        } else {
            true
        };
        timepick |= c.grouped && (fit[i] || c.time);
    }

    let mut grp: Option<usize> = None;
    let mut gdist = 0.0f64;
    let mut gdepth = 0.0f64;
    if timepick
        && sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed)
            >= i32::from(SIFT_COL_FORMAT_PRESENCE)
        && gopt != "off"
    {
        for c in 0..ncols {
            // SAFETY: `rel.schema` is valid and non-null per caller contract.
            let d = unsafe { &*(*rel.schema).cols.add(c) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
            let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
            if d.parent >= 0
                || hatt == 0
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_ok`.
                || !unsafe { sift_cgord_leaf_ok(rel.schema, d) }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_time`.
                || unsafe { sift_cgord_leaf_time(d) }
            {
                continue;
            }
            let mut cut = false;
            for k in 0..(rel.ncut as usize) {
                cut |= rel.cut[k] == (c as c_int);
            }
            if cut {
                continue;
            }
            // SAFETY: queries column stats for `hatt`.
            let Some((ndistinct, cr, _width)) = (unsafe { super::kc_col_stats(heap, hatt)? })
            else {
                continue;
            };
            if cr >= GORD_AUTO_CORR
                || ndistinct < GORD_GROUP_DISTINCT
                || rows / ndistinct < GORD_GROUP_DEPTH
            {
                continue;
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
            let name = unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) };
            let mut bt_oid = 0u32;
            let mut bt_name: *const c_char = ptr::null();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_group_btree`.
                unsafe { sift_r3_kc_group_btree(heap, index, hatt, &mut bt_oid, &mut bt_name, eb) }
            })?;
            let asked = group_named(&gopt, name) || bt_oid != 0;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `is_entity_impl`.
            if !asked && !unsafe { is_entity_impl(heap, hatt, name)? } {
                continue;
            }
            let depth = rows / ndistinct;
            let score = if asked { ndistinct + rows } else { ndistinct };
            if score > gdist {
                gdist = score;
                gdepth = depth;
                grp = Some(c);
            }
        }
    }

    if let Some(g) = grp {
        let mut bytes = 0.0f64;
        let mut ngrouped = 0usize;
        for (i, c) in cand.iter().enumerate() {
            if c.leaf == g && fit[i] {
                bytes -= GORD_ENDS_BYTES;
            }
        }
        for pass in 0..2 {
            for (i, c) in cand.iter().enumerate() {
                if c.leaf == g
                    || !c.grouped
                    || !(fit[i] || c.time)
                    || c.time != (pass == 0)
                    || ngrouped >= SIFT_CGORD_ENDS_LEAVES
                {
                    continue;
                }
                let more = bytes
                    + GORD_GROUP_BYTES
                    + gord_table_row_bytes(rows, rows / gdepth.max(1.0), c.nullfrac);
                if GORD_GROUP_SPEEDUP.log2() / 1.05f64.log2()
                    > more / index_bytes * 100.0 / 3.0 + GORD_GROUP_WRITE / 5.0
                {
                    bytes = more;
                    ngrouped += 1;
                    gsel[i] = true;
                }
            }
        }
        if ngrouped == 0 {
            grp = None;
        }
    }

    let mut tkey: Option<usize> = None;
    let mut egrp: Option<usize> = None;
    if keyorder {
        let oldgrp = grp;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `scope_key_impl`.
        let scope = unsafe { scope_key_impl(heap, index, false)? };
        let mut ctime: Option<usize> = None;
        let mut cnd = 0.0f64;
        let mut best = 0.0f64;
        let mut ecut = false;
        let mut eclus = false;
        for c in 0..ncols {
            // SAFETY: `rel.schema` is valid and non-null per caller contract.
            let d = unsafe { &*(*rel.schema).cols.add(c) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_kc_heap_attno`.
            let hatt = unsafe { sift_r3_kc_heap_attno(index, d) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_ok`.
            if d.parent >= 0 || hatt == 0 || !unsafe { sift_cgord_leaf_ok(rel.schema, d) } {
                continue;
            }
            let mut cut = false;
            if rel.key_cut {
                for k in 0..(rel.ncut as usize) {
                    cut |= rel.cut[k] == (c as c_int);
                }
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cgord_leaf_time`.
            let is_time = unsafe { sift_cgord_leaf_time(d) };
            if cut && is_time {
                ctime = Some(c);
                // SAFETY: queries column stats for `hatt`.
                cnd = unsafe { super::kc_col_stats(heap, hatt)? }.map_or(0.0, |(v, _, _)| v);
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
            let name = unsafe { cstr_to_str(sift_r3_kc_leaf_name(index, d.attno)) };
            let scoped = scope.as_deref() == Some(name);
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `is_entity_impl`.
            if is_time || !(scoped || unsafe { is_entity_impl(heap, hatt, name)? }) {
                continue;
            }
            // SAFETY: queries column stats for `hatt`.
            let Some((nd, cr, _w)) = (unsafe { super::kc_col_stats(heap, hatt)? }) else {
                continue;
            };
            if nd < GORD_KEYORDER_ENTITIES || rows / nd < GORD_GROUP_DEPTH {
                continue;
            }
            let score = nd + if cut || scoped { 1e12 } else { 0.0 };
            if score > best {
                best = score;
                egrp = Some(c);
                ecut = cut;
                eclus = cr >= GORD_AUTO_CORR;
                gdepth = rows / nd;
            }
        }
        let timecut = ctime.is_some();
        if ctime.is_none() && egrp.is_some() {
            for c in &cand {
                if c.time && c.grouped {
                    ctime = Some(c.leaf);
                    break;
                }
            }
        }
        tkey = ctime;
        if egrp.is_some() && !ecut && !eclus && (oldgrp.is_none() || (timecut && oldgrp != egrp)) {
            tkey = None;
        }
        if egrp.is_none() && cnd < GORD_AUTO_DISTINCT {
            tkey = None;
        }
        if let (Some(tk), Some(_)) = (tkey, egrp) {
            let mut bytes = GORD_GROUP_BYTES;
            let mut knull = 0.0f64;
            for (i, c) in cand.iter().enumerate() {
                if c.leaf == tk {
                    knull = c.nullfrac;
                }
                if fit[i] && !c.text && !c.point {
                    bytes -= GORD_ENDS_BYTES;
                }
            }
            bytes += gord_table_row_bytes(rows, rows / gdepth.max(1.0), knull);
            if GORD_GROUP_SPEEDUP.log2() / 1.05f64.log2()
                <= bytes / index_bytes * 100.0 / 3.0 + GORD_GROUP_WRITE / 5.0
            {
                tkey = None;
            }
        }
    }

    if let Some(tk) = tkey {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
        let tk_name = unsafe {
            let d = &*(*rel.schema).cols.add(tk);
            cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
        };
        let v = if let Some(g) = egrp {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
            let g_name = unsafe {
                let d = &*(*rel.schema).cols.add(g);
                cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
            };
            format!("auto: {g_name}, {tk_name}")
        } else {
            format!("auto: {tk_name}")
        };
        if opt.is_some() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
            unsafe { set_opt(index, c"order_array_columns", None)? };
        }
        if !gopt.is_empty() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
            unsafe { set_opt(index, c"order_array_group", None)? };
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        return unsafe { set_opt(index, c"key_order", Some(&v)) };
    }

    let mut pick: Vec<usize> = Vec::new();
    let mut gonly: Vec<bool> = Vec::new();
    let mut ntext = 0usize;
    let mut nends = 0usize;
    for (i, c) in cand.iter().enumerate() {
        let include = fit[i] || (grp.is_some() && c.time && c.grouped && gsel[i]);
        let room = if c.text {
            ntext < GORD_AUTO_MAX
        } else {
            nends < SIFT_CGORD_ENDS_LEAVES
        };
        if include && grp != Some(c.leaf) && room {
            pick.push(c.leaf);
            gonly.push(!fit[i]);
            if c.text {
                ntext += 1;
            } else {
                nends += 1;
            }
        }
    }
    if let Some(g) = grp {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
        let g_name = unsafe {
            let d = &*(*rel.schema).cols.add(g);
            cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
        };
        let mut v = format!("auto: {g_name}");
        for (&lf, &go) in pick.iter().zip(gonly.iter()) {
            if go {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
                let nm = unsafe {
                    let d = &*(*rel.schema).cols.add(lf);
                    cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
                };
                v.push_str(&format!(", {nm}"));
            }
        }
        v.push(';');
        let mut n = 0usize;
        for (i, c) in cand.iter().enumerate() {
            if gsel[i] && fit[i] && c.leaf != g {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
                let nm = unsafe {
                    let d = &*(*rel.schema).cols.add(c.leaf);
                    cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
                };
                if n > 0 {
                    v.push(',');
                }
                v.push_str(&format!(" {nm}"));
                n += 1;
            }
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        unsafe { set_opt(index, c"order_array_group", Some(&v))? };
    } else if gauto {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
        unsafe { set_opt(index, c"order_array_group", Some("auto"))? };
    }
    if pick.is_empty() {
        if opt.is_some() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
            unsafe { set_opt(index, c"order_array_columns", Some("auto"))? };
        }
        return Ok(());
    }
    pick.sort_unstable();
    let mut v = String::from("auto: ");
    for (i, &lf) in pick.iter().enumerate() {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cstr_to_str`, `sift_r3_kc_leaf_name`.
        let nm = unsafe {
            let d = &*(*rel.schema).cols.add(lf);
            cstr_to_str(sift_r3_kc_leaf_name(index, d.attno))
        };
        if i > 0 {
            v.push_str(", ");
        }
        v.push_str(nm);
    }
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `set_opt`.
    unsafe { set_opt(index, c"order_array_columns", Some(&v)) }
}

pub use super::point_auto::*;
