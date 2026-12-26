//! Rust orchestration for `SIFT_TESTING` Format 1 / col SQL tests (part A + extras 141..143).
//! Replaces C test loops/harnesses previously in `col_f1_op_test.c` and `col_f1_pg_test.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use sift_abi::col::{
    SIFT_COLD_SHAPE, SIFT_COLK_GROUP, SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT,
    SIFT_COLS_STR, SIFT_COLT_FLOAT4, SIFT_COLT_FLOAT8, SIFT_COLT_INT4, SIFT_COLT_INT8,
    SIFT_COLT_TEXT, SIFT_COLT_VARLENA,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub(crate) use super::test_misc_pg_c::{dispatch_extra_test, f1t_op_rs};

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColDictC;
use crate::core_runtime::cpu_api::sift_simd_level_name;
use crate::f2_part_l0_ffi::cfilt_types::SIFT_CFSTAT_COUNT;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::order_bound::sift_colk_cut_near;
use crate::guard::host_try;
use crate::r3_col_ffi::gran_host::gran_q;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, cpg_call, sift_cpg_active_snap, sift_cpg_arg_bool, sift_cpg_arg_cstr,
    sift_cpg_arg_i32, sift_cpg_arg_i64, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_arg_text,
    sift_cpg_col_open_index, sift_cpg_cstr_to_text, sift_cpg_dir_read, sift_cpg_f8_datum,
    sift_cpg_fn_extra, sift_cpg_fn_mcxt, sift_cpg_index_close, sift_cpg_int8_array_datum,
    sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_indrelid, sift_cpg_rel_must_exist,
    sift_cpg_rel_name, sift_cpg_rel_nblocks, sift_cpg_rel_open, sift_cpg_result_row,
    sift_cpg_set_fn_extra, sift_cpg_srf_init, sift_cpg_srf_put, sift_cpg_table_close,
    sift_cpg_table_open, sift_cpg_tid_datum, sift_host_pg_mcxt_delete,
};
use crate::r3_col_ffi::shred_exports::{sift_rs_shred_create, sift_shred_free};
use crate::r3_col_ffi::shred_pg::sift_rs_shred_jsonb;
use crate::r3_col_ffi::test_shred::{
    sift_rs_test_dyn_jsonb_roundtrip, sift_rs_test_shred_count_vals,
};
use crate::r3_f1_bm_ffi::maint::ops::sift_rs_col_adopt_partitions;
use crate::r3_f1_bm_ffi::root::rel_cache_ffi::{col_leaf_fold_check_impl, col_pre_stats_impl};
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::r3_f1_ws_ffi::abi::{SiftColSelC, SiftColUnitC};
use crate::r3_f1_ws_ffi::scan::SiftColGroupPredC;
use crate::r3_f1_ws_ffi::scan::filter::{
    sift_rs_col_filter_group, sift_rs_col_filter_points, sift_rs_col_vet,
};
use crate::r3_f1_ws_ffi::scan::read::ops::{sift_rs_col_read, sift_rs_col_tids};
use crate::r3_f1_ws_ffi::scan::source::ops::{
    sift_col_counters, sift_col_def, sift_col_ncols, sift_rs_col_begin_zones, sift_rs_col_close,
    sift_rs_col_next, sift_rs_col_open, sift_rs_col_sel_all,
};
use crate::r3_f1_ws_ffi::scan::unit::seg::sift_col_unit_stored;
use crate::r3_f1_ws_ffi::test_query::sift_rs_test_parse_query;
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::sift_cwbuf_key_leaf;
use crate::r3_f1_ws_ffi::widescan::sift_rs_col_read_lanes;

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CdictCacheStatsC {
    pub(super) loads: i64,
    pub(super) hits: i64,
    pub(super) head_loads: i64,
    pub(super) head_hits: i64,
    pub(super) zone_loads: i64,
    pub(super) zone_hits: i64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct StreamDictStatsC {
    pub(super) parsed: i64,
    pub(super) live: i64,
    pub(super) peak: i64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct ColPreStatsC {
    pub(super) units: f64,
    pub(super) dim: [f64; 1024],
    pub(super) mm: [f64; 1024],
    pub(super) roll: [f64; 1024],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct DirPartC {
    pub(super) first: u32,
    pub(super) n: u32,
    pub(super) lo: [u8; 40],
}

impl Default for DirPartC {
    fn default() -> Self {
        Self {
            first: 0,
            n: 0,
            lo: [0; 40],
        }
    }
}

#[repr(C)]
pub(super) struct CountCacheRs {
    pub(super) spec: String,
    pub(super) sh: *mut crate::r3_col_ffi::shred_abi::CSiftShred,
}

#[repr(C)]
pub(super) struct TestScanRs {
    pub(super) index: *mut c_void,
    pub(super) heap: *mut c_void,
    pub(super) src: *mut c_void,
    pub(super) top: *mut SiftColPredC,
    pub(super) ntop: c_int,
    pub(super) grp: *mut SiftColGroupPredC,
    pub(super) ngrp: c_int,
    pub(super) sb_shift: u64,
}

pub(super) use crate::r3_f1_ws_ffi::abi::SiftColVecC;

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct ParticipantC {
    pub(super) n: [i64; 64],
    pub(super) sum: [i64; 64],
    pub(super) batches: i64,
    pub(super) runs: i64,
}

#[repr(C)]
pub(super) struct SiftCpuC {
    pub(super) detected: c_int,
}

pub(super) use super::am_host_a::ACCESS_SHARE_LOCK as ACCESS_SHARE;
pub(super) use crate::flip7_core_root::SIFT_SB_PAGES;

pub(super) const TEST_ROW_EXCL: c_int = super::am_host_a::ROW_EXCLUSIVE_LOCK as c_int;

unsafe extern "C" {
    pub(super) fn sift_cm_test_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_shred_spec_parse(text: *const c_char) -> *mut c_void;

    pub(super) static mut sift_test_eq_sel_cnt: i64;
    pub(super) static mut sift_col_vet_offsets: i64;
    pub(super) static mut sift_col_gorder_decoded: i64;
    pub(super) static mut sift_col_gorder_answered: i64;
    pub(super) static mut sift_col_key_sorts: i64;
    pub(super) static mut sift_test_col_log_hidden_count: u64;
    pub(super) static mut sift_col_hf_taken: i64;
    pub(super) static mut sift_col_hf_asked: i64;
    pub(super) static mut sift_col_segments_opened: i64;
    pub(super) static mut sift_col_dead_segments: i64;
    pub(super) static mut sift_col_probe_dead: i64;
    pub(super) static mut sift_col_hf_block_hits: i64;
    pub(super) static mut sift_catalog_memo_hits: u64;
    pub(super) static mut sift_test_cut_probes: i64;
    pub(super) static mut sift_test_cut_sort_rows: i64;
    pub(super) static mut sift_test_cut_sort_disk_kb: i64;
    pub(super) static mut sift_test_cut_sort_cut: i64;
    pub(super) static mut sift_col_fold_counts: i64;
    pub(super) static mut sift_col_mem_encodes: u64;
    pub(super) static mut sift_cdict_cache_stats: CdictCacheStatsC;
    pub(super) static mut sift_stream_dict_stats: StreamDictStatsC;
    pub(super) static mut sift_col_pre_folds: [i64; 2];
    pub(super) static mut sift_test_seg_flip_at: u64;
    pub(super) static mut sift_test_seg_flip_mask: u8;
    pub(super) static sift_cpu: SiftCpuC;
}

pub(super) static WBUF_SCHEMA_CACHE: AtomicUsize = AtomicUsize::new(0);

pub(super) fn wbuf_test_schema_ptr() -> Result<*mut c_void, SiftError> {
    let cur = WBUF_SCHEMA_CACHE.load(Ordering::Relaxed);
    if cur != 0 {
        return Ok(cur as *mut c_void);
    }
    let leaves: [(&CStr, i16, u8, u8, u8); 10] = [
        (
            c"order_id",
            -1,
            SIFT_COLK_SCALAR,
            SIFT_COLS_INT,
            SIFT_COLT_INT8,
        ),
        (
            c"tenant_id",
            -1,
            SIFT_COLK_SCALAR,
            SIFT_COLS_INT,
            SIFT_COLT_INT4,
        ),
        (
            c"status",
            -1,
            SIFT_COLK_SCALAR,
            SIFT_COLS_STR,
            SIFT_COLT_TEXT,
        ),
        (
            c"total",
            -1,
            SIFT_COLK_SCALAR,
            SIFT_COLS_F8,
            SIFT_COLT_FLOAT8,
        ),
        (
            c"weight",
            -1,
            SIFT_COLK_SCALAR,
            SIFT_COLS_F4,
            SIFT_COLT_FLOAT4,
        ),
        (c"items", -1, SIFT_COLK_GROUP, SIFT_COLS_INT, SIFT_COLT_INT4),
        (
            c"items[].category",
            5,
            SIFT_COLK_SCALAR,
            SIFT_COLS_STR,
            SIFT_COLT_TEXT,
        ),
        (
            c"items[].sku",
            5,
            SIFT_COLK_SCALAR,
            SIFT_COLS_STR,
            SIFT_COLT_TEXT,
        ),
        (
            c"items[].qty",
            5,
            SIFT_COLK_SCALAR,
            SIFT_COLS_INT,
            SIFT_COLT_INT4,
        ),
        (
            c"items[].price",
            5,
            SIFT_COLK_SCALAR,
            SIFT_COLS_F8,
            SIFT_COLT_FLOAT8,
        ),
    ];
    let mut defs = [SiftColDef {
        id: 0,
        parent: -1,
        kind: 0,
        store: 0,
        flags: 0,
        attno: 0,
        col_type: 0,
        path: ptr::null(),
        scale: 0,
        lanes: 0,
        lane: 0,
        name: ptr::null(),
    }; 10];
    for (i, &(path, parent, kind, store, col_type)) in leaves.iter().enumerate() {
        defs[i].id = i as i16;
        defs[i].parent = parent;
        defs[i].kind = kind;
        defs[i].store = store;
        defs[i].attno = (i + 1) as i16;
        defs[i].col_type = col_type;
        defs[i].path = path.as_ptr();
    }
    let mut c = CpgCall::default();
    c.i[0] = 13;
    c.i[1] = 10;
    c.p[2] = defs.as_ptr().cast_mut().cast();
    cpg_call(sift_cm_test_op, 32, &mut c)?;
    WBUF_SCHEMA_CACHE.store(c.p[1] as usize, Ordering::Relaxed);
    Ok(c.p[1])
}

pub(super) fn cstr_arg(fcinfo: *mut c_void, i: c_int) -> Result<*mut c_char, SiftError> {
    let mut p = ptr::null_mut();
    host_try(|eb| unsafe { sift_cpg_arg_cstr(fcinfo, i, &mut p, eb) })?;
    Ok(p)
}

pub(super) fn text_datum_bytes(b: &[u8]) -> Result<usize, SiftError> {
    let mut d = 0usize;
    host_try(|eb| unsafe {
        sift_cpg_cstr_to_text(b.as_ptr().cast(), b.len() as c_int, &mut d, eb)
    })?;
    Ok(d)
}

pub(super) fn text_datum_cstr(p: *const c_char) -> Result<usize, SiftError> {
    text_datum_bytes(unsafe { CStr::from_ptr(p) }.to_bytes())
}

pub(super) fn res_row(
    fcinfo: *mut c_void,
    vals: &[usize],
    nulls: &[bool],
) -> Result<usize, SiftError> {
    let mut out = 0usize;
    host_try(|eb| unsafe {
        sift_cpg_result_row(fcinfo, vals.as_ptr(), nulls.as_ptr(), &mut out, eb)
    })?;
    Ok(out)
}

pub(super) fn read_counter(id: i32, reset: bool) -> i64 {
    unsafe {
        let ptrs: [*mut i64; 12] = [
            &raw mut sift_test_eq_sel_cnt,
            &raw mut sift_col_vet_offsets,
            &raw mut sift_col_gorder_decoded,
            &raw mut sift_col_gorder_answered,
            &raw mut sift_col_key_sorts,
            (&raw mut sift_test_col_log_hidden_count).cast(),
            &raw mut sift_col_hf_taken,
            &raw mut sift_col_hf_asked,
            &raw mut sift_col_segments_opened,
            &raw mut sift_col_dead_segments,
            &raw mut sift_col_probe_dead,
            &raw mut sift_col_hf_block_hits,
        ];
        if (0..12).contains(&id) {
            let v = *ptrs[id as usize];
            if reset {
                *ptrs[id as usize] = 0;
            }
            return v;
        }
        match id {
            12 => sift_catalog_memo_hits as i64,
            13 => sift_test_cut_probes,
            14 => sift_test_cut_sort_rows,
            15 => sift_test_cut_sort_disk_kb,
            16 => sift_test_cut_sort_cut,
            17 => sift_col_fold_counts,
            _ => sift_col_mem_encodes as i64,
        }
    }
}

pub(super) fn open_test_scan(
    oid: u32,
    preds: *const c_char,
    flags: c_int,
    want_cx: bool,
) -> Result<
    (
        Box<TestScanRs>,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        i64,
    ),
    SiftError,
> {
    let mut idx = ptr::null_mut();
    host_try(|eb| unsafe { sift_cpg_col_open_index(oid, ACCESS_SHARE, &mut idx, eb) })?;
    let hoid = unsafe { sift_cpg_rel_indrelid(idx) };
    let mut heap = ptr::null_mut();
    host_try(|eb| unsafe { sift_cpg_table_open(hoid, ACCESS_SHARE, &mut heap, eb) })?;
    let mut info = CpgCall::default();
    info.p[0] = idx;
    cpg_call(sift_cm_test_op, 6, &mut info)?;
    let (schema, pagg, qtcbs, ncols, sb_shift) =
        (info.p[1], info.p[2], info.p[3], info.i[0], info.u[0]);
    let mcxt = unsafe { sift_cpg_mcxt_current() };
    let (mut top, mut ntop, mut grp, mut ngrp, mut gpreds) =
        (ptr::null_mut(), 0, ptr::null_mut(), 0, ptr::null_mut());
    let pred_p = if preds.is_null() { c"".as_ptr() } else { preds };
    host_try(|eb| unsafe {
        sift_rs_test_parse_query(
            schema.cast(),
            pred_p,
            mcxt,
            qtcbs.cast(),
            &mut top,
            &mut ntop,
            &mut grp,
            &mut ngrp,
            &mut gpreds,
            eb,
        )
    })?;
    let mut snap = ptr::null_mut();
    host_try(|eb| unsafe { sift_cpg_active_snap(&mut snap, eb) })?;
    let oflags = (if (flags & 1) != 0 { 1u32 } else { 0 })
        | (if (flags & 8) != 0 { 2u32 } else { 0 })
        | (if (flags & 16) != 0 { 4u32 } else { 0 })
        | (if (flags & 32) != 0 { 8u32 } else { 0 });
    let mut keys_buf = [0u8; 256];
    let mut keys_ptr = ptr::null();
    if (flags & 64) != 0 {
        let mut kc = CpgCall::default();
        kc.p[0] = idx;
        kc.p[1] = top.cast();
        kc.p[2] = keys_buf.as_mut_ptr().cast();
        kc.i[0] = i64::from(ntop);
        cpg_call(sift_cm_test_op, 7, &mut kc)?;
        if kc.b[0] {
            keys_ptr = keys_buf.as_ptr().cast();
        }
    }
    let mut src = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_rs_col_open(
            heap,
            idx,
            snap,
            mcxt,
            oflags,
            ptr::null(),
            keys_ptr,
            &mut src,
            eb,
        )
    })?;
    host_try(|eb| unsafe {
        sift_rs_col_begin_zones(src, top.cast(), ntop, ptr::null(), 0, 0, u32::MAX, eb)
    })?;
    if (flags & 4) != 0 {
        let mut wc = CpgCall::default();
        wc.p[0] = idx;
        wc.b[0] = true;
        cpg_call(sift_cm_test_op, 6, &mut wc)?;
    }
    let mut unitcx = ptr::null_mut::<HostMemCtx>();
    if want_cx {
        host_try(|eb| unsafe {
            sift_cpg_mcxt_create(mcxt, c"sift test unitcx".as_ptr(), false, &mut unitcx, eb)
        })?;
    }
    let ts = Box::new(TestScanRs {
        index: idx,
        heap,
        src,
        top,
        ntop,
        grp,
        ngrp,
        sb_shift,
    });
    Ok((ts, schema, pagg, unitcx.cast(), qtcbs, ncols))
}

pub(super) fn close_test_scan(ts: Box<TestScanRs>) -> Result<(), SiftError> {
    let r = host_try(|eb| unsafe { sift_rs_col_close(ts.src, eb) });
    unsafe {
        sift_cpg_table_close(ts.heap, ACCESS_SHARE);
        sift_cpg_index_close(ts.index, ACCESS_SHARE);
    }
    r
}

pub(super) fn next_unit(ts: &TestScanRs, unit: &mut SiftColUnitC) -> Result<bool, SiftError> {
    let mut more = false;
    host_try(|eb| unsafe { sift_rs_col_next(ts.src, unit, &mut more, eb) })?;
    Ok(more)
}

pub(super) fn select_unit(
    ts: &TestScanRs,
    unit: &SiftColUnitC,
    flags: c_int,
    sel: &mut SiftColSelC,
) -> Result<bool, SiftError> {
    host_try(|eb| unsafe { sift_rs_col_sel_all(unit, sel, eb) })?;
    let (mut ok, mut used) = (false, false);
    host_try(|eb| unsafe {
        sift_rs_col_filter_points(unit, ts.top.cast(), ts.ntop, sel, &mut used, &mut ok, eb)
    })?;
    if !ok {
        return Ok(false);
    }
    for g in 0..ts.ngrp {
        let mut gok = false;
        host_try(|eb| unsafe {
            sift_rs_col_filter_group(unit, ts.grp.add(g as usize), sel, &mut gok, eb)
        })?;
        if !gok {
            return Ok(false);
        }
    }
    if (flags & 2) != 0 {
        return Ok(true);
    }
    let mut vok = false;
    host_try(|eb| unsafe { sift_rs_col_vet(unit, sel, &mut vok, eb) })?;
    Ok(vok)
}

pub(super) fn fmt_col_val(vec: &SiftColVecC, k: usize, out: &mut Vec<u8>) -> Result<(), SiftError> {
    let is_null = unsafe { ((*vec.nulls.add(k >> 6)) >> (k & 63)) & 1 != 0 };
    if is_null {
        out.extend_from_slice(b"NULL");
    } else if vec.store == i32::from(SIFT_COLS_INT) {
        out.extend_from_slice(unsafe { *vec.i.add(k) }.to_string().as_bytes());
    } else if vec.store == i32::from(SIFT_COLS_F4) || vec.store == i32::from(SIFT_COLS_F8) {
        let mut c = CpgCall::default();
        c.i[0] = 10;
        c.d[0] = unsafe { *vec.f.add(k) };
        cpg_call(sift_cm_test_op, 32, &mut c)?;
        out.extend_from_slice(unsafe { CStr::from_ptr(c.p[1].cast()) }.to_bytes());
    } else {
        let code = unsafe { *vec.codes.add(k) } as usize;
        let d = unsafe { &*vec.dict };
        let off = unsafe { *d.off.add(code) } as usize;
        let len = unsafe { *d.off.add(code + 1) } as usize - off;
        let s = unsafe { core::slice::from_raw_parts(d.bytes.add(off).cast::<u8>(), len) };
        out.extend_from_slice(s);
    }
    Ok(())
}

pub(super) fn run_col_read_or_counters(
    fcinfo: *mut c_void,
    is_counters: bool,
) -> Result<usize, SiftError> {
    let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    let (leaf, preds, flags) = if is_counters {
        (0, cstr_arg(fcinfo, 1)?, unsafe {
            sift_cpg_arg_i32(fcinfo, 2)
        })
    } else {
        (
            unsafe { sift_cpg_arg_i32(fcinfo, 1) },
            cstr_arg(fcinfo, 2)?,
            unsafe { sift_cpg_arg_i32(fcinfo, 3) },
        )
    };
    let mut rsi = ptr::null_mut();
    if !is_counters {
        host_try(|eb| unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, eb) })?;
    }
    let (ts, _, _, _, _, _) = open_test_scan(oid, preds, flags, false)?;
    let mut unit = MaybeUninit::<SiftColUnitC>::zeroed();
    let mut sel = MaybeUninit::<SiftColSelC>::zeroed();
    let mut rows = 0i64;
    let res = (|| -> Result<usize, SiftError> {
        while next_unit(&ts, unsafe { unit.assume_init_mut() })? {
            let uref = unsafe { unit.assume_init_ref() };
            let sref = unsafe { sel.assume_init_mut() };
            if !select_unit(&ts, uref, flags, sref)? {
                continue;
            }
            if is_counters {
                rows += i64::from(sref.count);
                continue;
            }
            let cnt = sref.count as usize;
            let mut tids = vec![
                CItemPointerData {
                    bi_hi: 0,
                    bi_lo: 0,
                    ip_posid: 0
                };
                cnt.max(1)
            ];
            host_try(|eb| unsafe { sift_rs_col_tids(uref, sref, tids.as_mut_ptr(), eb) })?;
            let ncols = unsafe { sift_col_ncols(ts.src) };
            let mut vec = MaybeUninit::<SiftColVecC>::zeroed();
            for col in 0..ncols {
                if col != leaf {
                    host_try(|eb| unsafe {
                        sift_rs_col_read(uref, col, sref, vec.as_mut_ptr().cast(), eb)
                    })?;
                }
            }
            if cnt > 1 {
                let mut less = *sref;
                let mut first = vec![0u32; cnt + 16];
                let nw = sref.nwords as usize;
                let mut bits = unsafe { core::slice::from_raw_parts(sref.bits, nw) }.to_vec();
                less.bits = bits.as_mut_ptr();
                let _ = unsafe {
                    crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_idx(
                        sref,
                        first.as_mut_ptr(),
                    )
                };
                let f0 = first[0] as usize;
                bits[f0 >> 6] &= !(1u64 << (f0 & 63));
                let _ = unsafe {
                    crate::r3_f1_ws_ffi::scan::source::ops::sift_col_sel_count(&mut less)
                };
                host_try(|eb| unsafe {
                    sift_rs_col_read(uref, leaf, &less, vec.as_mut_ptr().cast(), eb)
                })?;
            }
            host_try(|eb| unsafe {
                sift_rs_col_read(uref, leaf, sref, vec.as_mut_ptr().cast(), eb)
            })?;
            let vref = unsafe { vec.assume_init_ref() };
            let def = unsafe { sift_col_def(ts.src, leaf) };
            let vlanes = {
                let d = unsafe { &*def };
                let arrlen_head = d.col_type == SIFT_COLT_VARLENA
                    && d.lanes == 3
                    && (d.flags & SIFT_COLD_SHAPE) == 0;
                if arrlen_head || (d.flags & SIFT_COLD_SHAPE) != 0 || d.lanes < 2 {
                    1
                } else {
                    c_int::from(d.lanes)
                }
            };
            let mut lanes = [MaybeUninit::<SiftColVecC>::zeroed(); 4];
            if vlanes > 1 {
                host_try(|eb| unsafe {
                    sift_rs_col_read_lanes(uref, leaf, sref, lanes.as_mut_ptr().cast(), eb)
                })?;
            }
            for r in 0..cnt {
                let mut buf = Vec::<u8>::new();
                let mut isnull = [false, false];
                let r_null = unsafe { ((*vref.nulls.add(r >> 6)) >> (r & 63)) & 1 != 0 };
                if vlanes > 1 && !r_null {
                    let l0 = unsafe { lanes[0].assume_init_ref() };
                    let l1 = unsafe { lanes[1].assume_init_ref() };
                    let mut c = CpgCall::default();
                    c.i[0] = 11;
                    c.p[1] = def.cast_mut().cast();
                    if unsafe { (*def).store } == SIFT_COLS_STR {
                        let code = unsafe { *l0.codes.add(r) } as usize;
                        let d = unsafe { &*l0.dict };
                        let off0 = unsafe { *d.off.add(code) } as usize;
                        let len0 = unsafe { *d.off.add(code + 1) } as usize - off0;
                        c.p[2] = unsafe { d.bytes.add(off0) }.cast_mut().cast();
                        c.u[0] = len0 as u64;
                        c.i[2] = unsafe { *l1.i.add(r) };
                    } else {
                        c.i[1] = unsafe { *l0.i.add(r) };
                        c.i[2] = unsafe { *l1.i.add(r) };
                        if vlanes > 2 {
                            c.i[3] = unsafe { *lanes[2].assume_init_ref().i.add(r) };
                        }
                    }
                    cpg_call(sift_cm_test_op, 32, &mut c)?;
                    buf.extend_from_slice(unsafe { CStr::from_ptr(c.p[3].cast()) }.to_bytes());
                } else if !vref.offsets.is_null() {
                    buf.push(b'{');
                    let s0 = unsafe { *vref.offsets.add(r) } as usize;
                    let s1 = unsafe { *vref.offsets.add(r + 1) } as usize;
                    for e in s0..s1 {
                        if e > s0 {
                            buf.push(b',');
                        }
                        fmt_col_val(vref, e, &mut buf)?;
                    }
                    buf.push(b'}');
                } else if r_null {
                    isnull[1] = true;
                } else {
                    fmt_col_val(vref, r, &mut buf)?;
                }
                let blk = (u32::from(tids[r].bi_hi) << 16) | u32::from(tids[r].bi_lo);
                let mut td = 0usize;
                host_try(|eb| unsafe { sift_cpg_tid_datum(blk, tids[r].ip_posid, &mut td, eb) })?;
                let txt = text_datum_bytes(&buf)?;
                host_try(|eb| unsafe {
                    sift_cpg_srf_put(rsi, [td, txt].as_ptr(), isnull.as_ptr(), eb)
                })?;
            }
        }
        if is_counters {
            let cnt = unsafe { &*sift_col_counters(ts.src) };
            let simd = text_datum_cstr(unsafe { sift_simd_level_name(cnt.simd) })?;
            let vals = [
                rows as usize,
                cnt.segments as usize,
                cnt.wbuf_rows as usize,
                cnt.units as usize,
                cnt.units_pruned as usize,
                cnt.rows_scanned as usize,
                cnt.rows_vetted as usize,
                cnt.heap_pages as usize,
                simd,
                cnt.tests_made as usize,
            ];
            return res_row(fcinfo, &vals, &[false; 10]);
        }
        Ok(0)
    })();
    let cr = close_test_scan(ts);
    let out = res?;
    cr?;
    Ok(out)
}
