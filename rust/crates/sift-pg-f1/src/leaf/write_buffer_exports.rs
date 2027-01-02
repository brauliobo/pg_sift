use crate::core::batch::SiftColRowC;
use crate::table::col::api::SiftColSchema;
use crate::wbuf::arena::sift_rs_cwbuf_arena_gc;
use crate::wbuf::core_wbuf::sift_rs_cwbuf_append;
use crate::wbuf::lookup::sift_rs_cwbuf_summary;
use crate::wbuf::pending::{
    sift_rs_cwbuf_flush, sift_rs_cwbuf_pend, sift_rs_cwbuf_pending, sift_rs_cwbuf_rotate, sift_rs_cwbuf_seal,
    sift_rs_cwbuf_seal_vacuum,
};
use crate::wbuf::{SiftCWbufHintC, SiftSegEntryC};
use core::ffi::{c_int, c_void};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
pub extern "C" fn sift_cwbuf_append(
    index: Option<&HostRel>,
    h: Option<&mut SiftCWbufHintC>,
    schema: Option<&SiftColSchema>,
    row: Option<&SiftColRowC>,
    xmin: u32,
    is_ref: bool,
) -> bool {
    unsafe {
        pg_result_out(index.map_or(core::ptr::null_mut(), HostRel::as_ptr), false, |o| {
            let (idx, href, sref, rref) = (
                index.ok_or_else(|| sift_host::SiftError::invalid("null index"))?,
                h.ok_or_else(|| sift_host::SiftError::invalid("null hint"))?,
                schema.ok_or_else(|| sift_host::SiftError::invalid("null schema"))?,
                row.ok_or_else(|| sift_host::SiftError::invalid("null row"))?,
            );
            *o = sift_rs_cwbuf_append(idx, href, sref, rref, xmin, is_ref)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_cwbuf_summary(
    index: &HostRel,
    entry: &SiftSegEntryC,
    nrows: Option<&mut u64>,
    npages: Option<&mut u64>,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index.as_ptr(), || {
            let (rows, pages) = sift_rs_cwbuf_summary(index, entry)?;
            if let Some(n) = nrows {
                *n = rows;
            }
            if let Some(n) = npages {
                *n = pages;
            }
            Ok(())
        })
    };
}
pub extern "C" fn sift_cwbuf_pending(index: Option<&mut u32>) -> bool {
    unsafe {
        pg_global::result_out(false, |o| {
            if let Some(oid) = sift_rs_cwbuf_pending()? {
                if let Some(index) = index {
                    *index = oid;
                }
                *o = true;
            }
            Ok(())
        })
    }
}
pub extern "C" fn sift_cwbuf_flush(index: Option<&HostRel>) -> bool {
    let Some(index) = index else { return false };
    unsafe {
        pg_result_out(index.as_ptr(), false, |o| {
            *o = sift_rs_cwbuf_flush(index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cwbuf_pend(
    index: *mut HostRel,
    h: *mut SiftCWbufHintC,
    schema: *const SiftColSchema,
    row: *const SiftColRowC,
    xmin: u32,
    is_ref: bool,
    crossed: *mut bool,
) -> bool {
    unsafe {
        pg_result_out(index, false, |o| {
            let (idx, href, sref, rref) = (
                index.as_ref().ok_or_else(|| sift_host::SiftError::invalid("null index"))?,
                h.as_mut().ok_or_else(|| sift_host::SiftError::invalid("null hint"))?,
                schema.as_ref().ok_or_else(|| sift_host::SiftError::invalid("null schema"))?,
                row.as_ref().ok_or_else(|| sift_host::SiftError::invalid("null row"))?,
            );
            let (pended, did_cross) = sift_rs_cwbuf_pend(idx, href, sref, rref, xmin, is_ref)?;
            sift_pg_base::guard::write_opt(crossed, did_cross);
            *o = pended;
            Ok(())
        })
    }
}
pub extern "C" fn sift_cwbuf_seal(index: Option<&HostRel>, force: bool) -> u64 {
    let Some(index) = index else { return 0 };
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index.as_ptr(), 0u64, |o| {
            *o = sift_rs_cwbuf_seal(index, force)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_cwbuf_rotate(index: Option<&HostRel>) -> u64 {
    let Some(index) = index else { return 0 };
    unsafe {
        pg_result_out(index.as_ptr(), 0u64, |o| {
            *o = sift_rs_cwbuf_rotate(index)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_cwbuf_seal_vacuum(index: Option<&HostRel>) -> u64 {
    let Some(index) = index else { return 0 };
    unsafe {
        pg_result_out(index.as_ptr(), 0u64, |o| {
            *o = sift_rs_cwbuf_seal_vacuum(index)?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_cwbuf_arena_gc() {
    unsafe { pg_global::result(|| sift_rs_cwbuf_arena_gc()) };
}
use crate::abi::ws::{SiftParPlanC, SiftUnitZoneC};
use crate::leaf::reader_vtables::{
    sift_b3_par_begin, sift_b3_par_end, sift_b3_par_morsel, sift_b3_par_morsel_begin, sift_b3_par_plan,
    sift_b3_par_unmatched, sift_b3_par_zones, sift_b3_zone_compile, sift_b3_zone_scan_arms, sift_b3_zone_scan_run,
    sift_b3_zone_scan_table,
};
use crate::store_run::zone::{sift_rs_f1_dict_has_dict32, sift_rs_f1_zone_bind_quals, sift_rs_f1_zone_quals_keys};
#[repr(C)]
#[derive(Debug)]
pub struct SiftStoreParOpsC {
    pub begin: unsafe extern "C" fn(
        *const sift_abi::handles::SiftAggSpec,
        *mut HostRel,
        *mut HostRel,
        *const c_void,
        c_int,
        *const sift_abi::PgList,
        *mut sift_abi::HostSnap,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> *mut c_void,
    pub plan: extern "C" fn(PgRef<'_, sift_abi::handles::SiftAggScan>, Option<PgRef<'_, c_void>>, &mut SiftParPlanC),
    pub morsel_begin: extern "C" fn(PgRef<'_, sift_abi::handles::SiftAggScan>, Option<PgRef<'_, u64>>, u32),
    pub morsel: extern "C" fn(
        PgRef<'_, sift_abi::handles::SiftAggScan>,
        PgRef<'_, c_void>,
        Option<PgRef<'_, c_void>>,
        u32,
        u32,
    ),
    pub unmatched: extern "C" fn(PgRef<'_, sift_abi::handles::SiftAggScan>),
    pub end: extern "C" fn(PgRef<'_, sift_abi::handles::SiftAggScan>),
    pub zones: Option<
        extern "C" fn(
            PgRef<'_, sift_abi::handles::SiftAggScan>,
            &SiftParPlanC,
            i16,
            Option<PgRef<'_, SiftUnitZoneC>>,
        ) -> bool,
    >,
    pub source_plan: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *mut SiftParPlanC)>,
    pub plan_window: Option<unsafe extern "C" fn() -> usize>,
    pub plan_stream: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize, *const c_void, *mut c_void)>,
    pub morsel_begin_stream: Option<unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void)>,
    pub morsel_set_cdview: Option<
        unsafe extern "C" fn(*mut sift_abi::handles::SiftAggScan, core::ptr::NonNull<sift_abi::handles::SiftSpool>),
    >,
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
#[derive(Debug)]
pub struct SiftZoneOpsC {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    pub _pad: u8,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    pub _pad2: u32,
    pub compile_quals:
        extern "C" fn(&HostRel, Option<PgRef<'_, c_void>>, Option<PgRef<'_, c_void>>, &HostMemCtx) -> *mut c_void,
    pub bind_quals:
        extern "C" fn(Option<&HostRel>, Option<PgRef<'_, c_void>>, Option<PgRef<'_, sift_abi::PgExprContext>>),
    pub quals_keys:
        unsafe extern "C" fn(*const c_void, *mut *mut sift_pg_base::sys::pg::ScanKeyData, *mut c_int) -> bool,
    pub scan_table: unsafe extern "C" fn(
        *const sift_abi::handles::SiftAggSpec,
        *mut c_void,
        *mut HostRel,
        *const sift_abi::PgList,
        *mut sift_abi::HostSnap,
        *const u64,
        c_int,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ),
    pub scan_run: unsafe extern "C" fn(
        *const sift_abi::handles::SiftAggSpec,
        *mut c_void,
        *mut HostRel,
        *mut HostRel,
        *const c_void,
        c_int,
        *mut sift_abi::HostSnap,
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
        *mut HostRel,
        *mut HostRel,
        *const c_void,
        c_int,
        *mut sift_abi::HostSnap,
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
#[derive(Debug)]
pub struct SiftDictOpsC {
    pub has_dict32: unsafe extern "C" fn(u32, bool, c_int) -> bool,
}
unsafe impl Sync for SiftDictOpsC {}
#[unsafe(no_mangle)]
pub static sift_f1_dict_ops: SiftDictOpsC = SiftDictOpsC { has_dict32: sift_rs_f1_dict_has_dict32 };
