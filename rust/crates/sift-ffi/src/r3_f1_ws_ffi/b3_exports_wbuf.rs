//! Direct Rust C-ABI entrypoints replacing `CF_CALL`/`CF_RET` wbuf trampolines
//! from `src/host_pg/f1_pg_wbuf.c`.
#![allow(unused_imports, dead_code)]

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CItemPointerData;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::SiftColRowC;
use crate::flip2_f1::xstamp::SiftXWaitC;
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_ws_ffi::wbuf::SiftCWbufHintC;
use crate::r3_f1_ws_ffi::wbuf::SiftSegEntryC;
use crate::r3_f1_ws_ffi::wbuf::StringInfoDataC;
use crate::r3_f1_ws_ffi::wbuf::arena::{
    sift_rs_cwbuf_arena_asked_back, sift_rs_cwbuf_arena_drop, sift_rs_cwbuf_arena_forget,
    sift_rs_cwbuf_arena_gc, sift_rs_wbuf_arena_full, sift_rs_wbuf_arena_put,
};
use crate::r3_f1_ws_ffi::wbuf::batches::sift_rs_cwbuf_inserted_since;
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::{
    sift_rs_cwbuf_append, sift_rs_cwbuf_invalidate_plans, sift_rs_wbuf_encode_row,
};
use crate::r3_f1_ws_ffi::wbuf::lookup::{
    sift_rs_cwbuf_bulkdelete, sift_rs_cwbuf_pages, sift_rs_cwbuf_summary,
};
use crate::r3_f1_ws_ffi::wbuf::pending::{
    sift_rs_cwbuf_flag_sealed, sift_rs_cwbuf_flush, sift_rs_cwbuf_pend, sift_rs_cwbuf_pending,
    sift_rs_cwbuf_rotate, sift_rs_cwbuf_seal, sift_rs_cwbuf_seal_vacuum, sift_rs_wbuf_count_rows,
};
use crate::r3_f1_ws_ffi::wbuf::stream::{
    sift_rs_cwbuf_stream_close, sift_rs_cwbuf_stream_next, sift_rs_cwbuf_stream_open,
    sift_rs_cwbuf_stream_rewind,
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_invalidate_plans(heapoid: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cwbuf_invalidate_plans(heapoid, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wbuf_encode_row(
    buf: *mut StringInfoDataC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    jnull: *mut u32,
) -> u32 {
    let mut o = 0u32;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_wbuf_encode_row(buf, schema, row, jnull, &mut o, eb)
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_append(
    index: *mut c_void,
    h: *mut SiftCWbufHintC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    xmin: u32,
    is_ref: bool,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_cwbuf_append(index, h, schema, row, xmin, is_ref, &mut o, eb)
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_stream_rewind(s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cwbuf_stream_rewind(s.cast(), eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_stream_next(s: *mut c_void, b: *mut SiftColBatchC) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cwbuf_stream_next(s.cast(), b, &mut o, eb)
        })
    };
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_stream_open(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    stamp: *mut SiftXWaitC,
) -> *mut c_void {
    let mut o = ptr::null_mut();
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_cwbuf_stream_open(index, entry, schema, stamp, &mut o, eb)
        });
    }
    o.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_stream_close(s: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cwbuf_stream_close(s.cast(), eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_bulkdelete(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    _schema: *const SiftColSchema,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    stats: *mut c_void,
) -> i64 {
    let mut out = 0i64;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_cwbuf_bulkdelete(index, entry, cb, cbstate, stats, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_pages(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    n: *mut c_int,
) -> *mut c_void {
    let mut o = ptr::null_mut();
    unsafe { pg_rs_call(index, |eb| sift_rs_cwbuf_pages(index, entry, n, &mut o, eb)) };
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_summary(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    nrows: *mut u64,
    npages: *mut u64,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_cwbuf_summary(index, entry, nrows, npages, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_pending(index: *mut u32) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cwbuf_pending(index, &mut o, eb)
        })
    };
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_flush(index: *mut c_void) -> bool {
    let mut o = false;
    unsafe { pg_rs_call(index, |eb| sift_rs_cwbuf_flush(index, &mut o, eb)) };
    o
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_pend(
    index: *mut c_void,
    h: *mut SiftCWbufHintC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    xmin: u32,
    is_ref: bool,
    crossed: *mut bool,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_cwbuf_pend(index, h, schema, row, xmin, is_ref, crossed, &mut o, eb)
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wbuf_count_rows(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    first_only: bool,
) -> u64 {
    let mut o = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_wbuf_count_rows(index, entry, first_only, &mut o, eb)
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_seal(index: *mut c_void, force: bool) -> u64 {
    let mut o = 0u64;
    unsafe { pg_rs_call(index, |eb| sift_rs_cwbuf_seal(index, force, &mut o, eb)) };
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_rotate(index: *mut c_void) -> u64 {
    let mut o = 0u64;
    unsafe { pg_rs_call(index, |eb| sift_rs_cwbuf_rotate(index, &mut o, eb)) };
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_seal_vacuum(index: *mut c_void) -> u64 {
    let mut o = 0u64;
    unsafe { pg_rs_call(index, |eb| sift_rs_cwbuf_seal_vacuum(index, &mut o, eb)) };
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_flag_sealed(index: *mut c_void, entry: *const SiftSegEntryC) {
    unsafe { pg_rs_call(index, |eb| sift_rs_cwbuf_flag_sealed(index, entry, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_inserted_since(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    x: u32,
) -> u64 {
    let mut o = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_cwbuf_inserted_since(index, entry, schema, x, &mut o, eb)
        });
    }
    o
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wbuf_arena_put(
    index: *mut c_void,
    seg_gen: u64,
    tid: *const CItemPointerData,
    xmin: u32,
    vals: *const u8,
    len: usize,
    limit: usize,
) -> c_int {
    let mut o = 0 as c_int;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_wbuf_arena_put(index, seg_gen, tid, xmin, vals, len, limit, &mut o, eb)
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wbuf_arena_full(index: *mut c_void, seg_gen: u64, limit: usize) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_wbuf_arena_full(index, seg_gen, limit, &mut o, eb)
        })
    };
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_arena_asked_back(index: *mut c_void) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_cwbuf_arena_asked_back(index, &mut o, eb)
        })
    };
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_arena_drop(index: *mut c_void, seg_gen: u64) {
    unsafe { pg_rs_call(index, |eb| sift_rs_cwbuf_arena_drop(index, seg_gen, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_arena_forget(indexoid: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_cwbuf_arena_forget(indexoid, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_arena_gc() {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_cwbuf_arena_gc(eb)) };
}

use crate::r3_f1_ws_ffi::abi::{SiftParPlanC, SiftUnitZoneC};
use crate::r3_f1_ws_ffi::b3_vtables::{
    sift_b3_par_begin, sift_b3_par_end, sift_b3_par_morsel, sift_b3_par_morsel_begin,
    sift_b3_par_plan, sift_b3_par_unmatched, sift_b3_par_zones, sift_b3_zone_compile,
    sift_b3_zone_scan_arms, sift_b3_zone_scan_run, sift_b3_zone_scan_table,
};
use crate::r3_f1_ws_ffi::store_ops_zone::{
    sift_rs_f1_dict_has_dict32, sift_rs_f1_zone_bind_quals, sift_rs_f1_zone_quals_keys,
};

#[repr(C)]
pub(crate) struct SiftStoreParOpsC {
    pub begin: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        c_int,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> *mut c_void,
    pub plan: unsafe extern "C" fn(*mut c_void, *const c_void, *mut SiftParPlanC),
    pub morsel_begin: unsafe extern "C" fn(*mut c_void, *const u64, u32),
    pub morsel: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, u32, u32),
    pub unmatched: unsafe extern "C" fn(*mut c_void),
    pub end: unsafe extern "C" fn(*mut c_void),
    pub zones: Option<
        unsafe extern "C" fn(*mut c_void, *const SiftParPlanC, i16, *mut SiftUnitZoneC) -> bool,
    >,
    pub source_plan: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *mut SiftParPlanC)>,
    pub plan_window: Option<unsafe extern "C" fn() -> usize>,
    pub plan_stream:
        Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize, *const c_void, *mut c_void)>,
    pub morsel_begin_stream: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void)>,
    pub morsel_set_cdview: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void)>,
}
unsafe impl Sync for SiftStoreParOpsC {}

#[unsafe(no_mangle)]
pub static sift_f1_par_ops: SiftStoreParOpsC = SiftStoreParOpsC {
    begin: sift_b3_par_begin,
    plan: sift_b3_par_plan,
    morsel_begin: sift_b3_par_morsel_begin,
    morsel: sift_b3_par_morsel,
    unmatched: sift_b3_par_unmatched,
    end: sift_b3_par_end,
    zones: Some(sift_b3_par_zones),
    source_plan: None,
    plan_window: None,
    plan_stream: None,
    morsel_begin_stream: None,
    morsel_set_cdview: None,
};

#[repr(C)]
pub(crate) struct SiftZoneOpsC {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    pub _pad: u8,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    pub _pad2: u32,
    pub compile_quals:
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut HostMemCtx) -> *mut c_void,
    pub bind_quals: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    pub quals_keys: unsafe extern "C" fn(*const c_void, *mut *mut c_void, *mut c_int) -> bool,
    pub scan_table: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
        *const u64,
        c_int,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ),
    pub scan_run: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        c_int,
        *mut c_void,
        *const u64,
        c_int,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ),
    pub scan_arms: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        c_int,
        *mut c_void,
    ),
}
unsafe impl Sync for SiftZoneOpsC {}

#[unsafe(no_mangle)]
pub static sift_f1_zone_ops: SiftZoneOpsC = SiftZoneOpsC {
    table_text: true,
    table_star: true,
    table_json: false,
    _pad: 0,
    batch_cols: 16,
    in_keys_max: 65536,
    _pad2: 0,
    compile_quals: sift_b3_zone_compile,
    bind_quals: sift_rs_f1_zone_bind_quals,
    quals_keys: sift_rs_f1_zone_quals_keys,
    scan_table: sift_b3_zone_scan_table,
    scan_run: sift_b3_zone_scan_run,
    scan_arms: sift_b3_zone_scan_arms,
};

#[repr(C)]
pub(crate) struct SiftDictOpsC {
    pub has_dict32: unsafe extern "C" fn(u32, bool, c_int) -> bool,
}
unsafe impl Sync for SiftDictOpsC {}

#[unsafe(no_mangle)]
pub static sift_f1_dict_ops: SiftDictOpsC = SiftDictOpsC {
    has_dict32: sift_rs_f1_dict_has_dict32,
};
