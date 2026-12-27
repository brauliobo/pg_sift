use crate::f2::preagg::api::abi::{CColMetaPageData, CDerivedBase, CDerivedPredicate};
use crate::f2::preagg::common::f2c_phase_visit;
use crate::f2::preagg::derived::abi::DerivedBranchEntry;
use crate::f2::preagg::derived::check::sift_derived_cell_value;
use crate::f2::preagg::derived::status::sift_derived_state_label;
use crate::f2::preagg::derived_maint_api::inspect::CDerivedStatusReadOut;
use crate::preagg::pdl::derived_am::derived_allows_async_refresh_rs;
use crate::preagg::pdl::derived_bind::{derived_bind_rs, derived_kind_rs, sift_am_oid_is_derived};
use crate::preagg::pdl::*;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_f2_wire::epoch_wire::{DIR_HEADER, GranuleDirPageHdr};
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
use sift_host::SiftError;
use std::ffi::CString;
mod status;
pub use crate::f2::preagg::derived_maint_api::check::CCheckBaseInfo;
pub use crate::f2::preagg::derived_maint_api::step::CStepOpen;
pub(crate) use crate::preagg::pdl::derived_run::status::*;
#[repr(C)]
pub(crate) struct StatusSubCtx {
    kind: i32,
    check_lag: bool,
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    meta: *const c_void,
    read_cb: unsafe extern "C" fn(
        *mut sift_abi::HostRel,
        *mut c_void,
        *mut sift_abi::HostRel,
        *const c_void,
        bool,
        *mut CDerivedStatusReadOut,
    ),
    out: CDerivedStatusReadOut,
}
pub(crate) fn subxact_status_read(arg: *mut StatusSubCtx) {
    unsafe {
        let c = &mut *arg;
        (c.read_cb)(c.heap, c.base, c.index, c.meta, c.check_lag, &mut c.out);
    }
}
/* ---- 1. Derived page raw reads, guard, and predicate C-ABI helpers ---- */
pub(crate) unsafe fn sift_derived_read_root_branches_raw(
    index: *mut sift_abi::HostRel,
    root_blk: u32,
    gen_v: u64,
    magic: u32,
    root_ext_sz: usize,
    out: *mut DerivedBranchEntry,
    n: c_int,
) {
    pg_call(|| {
        let mut img = [0u8; BLCKSZ];
        let a = sift_pdl_pg_read_link(
            index.cast(),
            img.as_mut_ptr().cast(),
            u64::from(root_blk),
            gen_v,
        )?;
        let sum_ok = a.0 != 0;
        let used = a.1 as usize;
        let pg_data = &img[SIFT_PAGE_DATA_OFFSET..];
        let header = GranuleDirPageHdr::decode(pg_data)?;
        let start = DIR_HEADER + root_ext_sz;
        let bytes = (n as usize) * size_of::<DerivedBranchEntry>();
        if !sum_ok || header.magic != magic || i32::from(header.n) != n || used < start + bytes {
            let msg = format!("Block {root_blk} has an invalid derived root branch.\0");
            sift_pdl_pg_corrupt(index.cast(), msg.as_ptr().cast_mut().cast())?;
        }
        unsafe {
            ptr::copy_nonoverlapping(pg_data.as_ptr().add(start), out.cast::<u8>(), bytes);
        }
        Ok(())
    });
}
pub(crate) fn sift_derived_v3_phase_visit(which: i32) {
    f2c_phase_visit(if which == 0 { 140 } else { 141 });
}
pub(crate) fn sift_derived_guard_in_parallel() -> bool {
    sift_pdl_parallel_mode() != 0
}
pub(crate) unsafe fn sift_derived_guard_run_direct(
    fn_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    run_cx: *mut sift_abi::HostMemCtx,
) {
    pg_call(|| {
        let old = if !run_cx.is_null() {
            mcxt_switch(run_cx)?
        } else {
            ptr::null_mut()
        };
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            sift_pg_f2_storage::host::host_try_unit(&mut eb, || {
                fn_cb(arg);
            })
        };
        if !old.is_null() {
            let _ = mcxt_switch(old);
        }
        if st != SiftStatus::Ok {
            return Err(crate::guard::err_from_buf(st, &eb));
        }
        Ok(())
    });
}
pub(crate) unsafe fn sift_derived_guard_run_subxact(
    fn_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    run_cx: *mut sift_abi::HostMemCtx,
) -> *mut sift_abi::PgErrorData {
    pg_call_val(|| {
        let a = sift_pdl_pg_run_in_subxact(
            arg,
            run_cx,
            core::ptr::null_mut(),
            fn_cb as *mut c_void,
            0,
            1,
        )?;
        Ok(a)
    })
}
pub(crate) unsafe fn sift_derived_guard_handle_err(
    index: *mut sift_abi::HostRel,
    e: *mut sift_abi::PgErrorData,
    what: *const c_char,
) {
    unsafe {
        pg_call(|| {
            let am = derived_kind_rs(rel_am(index.cast()));
            let kind = if am == PDL_AM_PROJ {
                "sift_proj index"
            } else if am == PDL_AM_SCOPE {
                "sift_scope index"
            } else {
                "sift_preagg index"
            };
            let caught = crate::host::sift_damage_caught(e);
            let known_out = crate::host::sift_index_known_out(index);
            if !caught || !known_out {
                return sift_pdl_pg_subxact_rethrow(e);
            }
            let msg = format!(
                "{kind} \"{}\" {}; skipping candidate",
                rel_name(index.cast()),
                cstr_to_str(what)
            );
            let cm = CString::new(msg).unwrap_or_default();
            sift_pdl_pg_subxact_warn_free(e, cm.as_ptr().cast_mut().cast())
        });
    }
}
pub unsafe extern "C" fn sift_derived_scalar_datum(
    store: *const c_void,
    att: *mut c_void,
    leaf: c_int,
    cell: sift_pg_base::abi::sift_types::CSiftCell,
    cx: *mut c_void,
) -> u64 {
    unsafe {
        pg_call_val(|| {
            let kinds = *(store.byte_add(208).cast::<*const c_int>());
            let kind = *kinds.add(leaf as usize);
            let val = sift_derived_cell_value((&raw const cell).cast(), kind);
            let a = sift_pdl_pg_f2_slot_patch_datum(
                i64::from(leaf),
                store.cast_mut(),
                att,
                (&raw const val).cast_mut().cast(),
                cx,
                u64::from(cell.slen),
            )?;
            Ok(a)
        })
    }
}
pub unsafe extern "C" fn sift_derived_predicate_begin(
    heap: *mut sift_abi::HostRel,
    quals: *mut c_void,
) -> CDerivedPredicate {
    let mut p = CDerivedPredicate {
        estate: ptr::null_mut(),
        context: ptr::null_mut(),
        qual: ptr::null_mut(),
        slot: ptr::null_mut(),
        attrs: ptr::null_mut(),
    };
    pg_call(|| sift_pdl_pg_predicate_init(heap.cast(), quals, (&raw mut p).cast()));
    p
}
pub unsafe extern "C" fn sift_derived_predicate_pass(
    p: *const CDerivedPredicate,
    base: *const CDerivedBase,
    rows: *const c_void,
    r: c_int,
    unknown: *mut bool,
) -> bool {
    if unsafe { (*p).qual }.is_null() {
        return true;
    }
    pg_call_val(|| {
        let a = sift_pdl_pg_predicate_eval(
            i64::from(r),
            p.cast_mut().cast(),
            base.cast_mut().cast(),
            rows.cast_mut(),
            unknown.cast(),
        )?;
        Ok(a != 0)
    })
}
pub unsafe extern "C" fn sift_derived_predicate_ok(
    predicate: *mut c_void,
    require_leakproof: bool,
) -> bool {
    pg_call_val(|| {
        let a = sift_pdl_pg_pdl_bad_pred_walk(predicate, u64::from(require_leakproof))?;
        Ok(a != 0)
    })
}
pub(crate) unsafe fn sift_host_derived_read_link_page_raw(
    index: *mut sift_abi::HostRel,
    blk: u32,
    gen_v: u64,
    page_out: *mut u8,
    used_out: &mut u32,
) {
    pg_call(|| {
        let a = sift_pdl_pg_verify_link(index.cast(), page_out.cast(), u64::from(blk), gen_v)?;
        *used_out = a.1 as u32;
        Ok(())
    });
}
pub(crate) unsafe fn sift_host_derived_run_with_try_post(
    body: unsafe extern "C" fn(*mut c_void),
    on_catch_pre: Option<unsafe extern "C" fn(*mut c_void)>,
    on_catch_post: Option<unsafe extern "C" fn(*mut c_void)>,
    ctx: *mut c_void,
) {
    unsafe {
        pg_call(|| {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let st = sift_pg_f2_storage::host::host_try_unit(&mut eb, || body(ctx));
            if st != SiftStatus::Ok {
                if let Some(f) = on_catch_pre {
                    f(ctx);
                }
                if let Some(f) = on_catch_post {
                    f(ctx);
                }
                return Err(crate::guard::err_from_buf(st, &eb));
            }
            Ok(())
        });
    }
}
pub(crate) unsafe fn sift_host_derived_run_with_try(
    body: unsafe extern "C" fn(*mut c_void),
    on_catch: unsafe extern "C" fn(*mut c_void),
    ctx: *mut c_void,
) {
    unsafe { sift_host_derived_run_with_try_post(body, Some(on_catch), None, ctx) };
}
pub(crate) fn sift_host_derived_ledger_crash_and_phase(which: c_int, cond: bool) {
    pg_call(|| {
        if which == 0 {
            sift_pdl_pg_tail_move_crash(u64::from(cond))?;
        } else if which == 1 || which == 2 {
            sift_pdl_pg_test_phase_wait(if which == 1 { 142 } else { 143 })?;
        }
        Ok(())
    });
}
pub(crate) unsafe fn sift_host_derived_meta_xlog_begin(
    index: *mut sift_abi::HostRel,
    xlog_out: *mut c_void,
    horizon_out: *mut u64,
) -> *mut u8 {
    pg_call_val(|| {
        let a = sift_pdl_pg_col_meta_lock(index.cast(), xlog_out, horizon_out.cast())?;
        Ok(a.cast())
    })
}
/* ---- 2. Ops leaves (formerly f2_derived_pg_ops.c) ---- */
pub(crate) fn sift_host_derived_too_many_parts() -> ! {
    pg_call(|| ereport_err(PDL_ERR_PROGRAM_LIMIT, "too many derived parts", None, None));
    unreachable!()
}
pub unsafe fn sift_host_derived_corrupt(index: *mut sift_abi::HostRel, msg: *const c_char) -> ! {
    pg_call(|| sift_pdl_pg_corrupt(index.cast(), msg.cast_mut().cast()));
    unreachable!()
}
pub unsafe fn sift_host_derived_corrupt_fmt(
    index: *mut sift_abi::HostRel,
    fmt: *const c_char,
    arg: *const c_char,
) -> ! {
    unsafe {
        let f = core::ffi::CStr::from_ptr(fmt).to_string_lossy();
        let s = core::ffi::CStr::from_ptr(arg).to_string_lossy();
        let msg = format!("{}\0", f.replacen("%s", &s, 1));
        sift_host_derived_corrupt(index, msg.as_ptr().cast())
    }
}
pub unsafe fn sift_host_derived_corrupt_blk(
    index: *mut sift_abi::HostRel,
    blk: u32,
    msg: *const c_char,
) -> ! {
    unsafe {
        let f = core::ffi::CStr::from_ptr(msg).to_string_lossy();
        let out = format!("{}\0", f.replacen("%u", &blk.to_string(), 1));
        sift_host_derived_corrupt(index, out.as_ptr().cast())
    }
}
pub unsafe fn sift_host_derived_seg_corrupt(
    index: *mut sift_abi::HostRel,
    gen_v: u64,
    msg: *const c_char,
) -> ! {
    pg_call(|| sift_pdl_pg_seg_corrupt(index.cast(), msg.cast_mut().cast(), gen_v));
    unreachable!()
}
pub(crate) fn sift_host_derived_check_interrupts() {
    pg_call(|| sift_pdl_pg_check_for_interrupts());
}
pub(crate) fn sift_host_derived_crash_tail_move_post_p2() {
    pg_call(|| sift_pdl_pg_crash_point());
}
pub(crate) unsafe fn sift_host_derived_index_has_lookup(index: *mut sift_abi::HostRel) -> bool {
    let opt = rel_options(index.cast()).cast::<CPdlPreaggIndexOptions>();
    !opt.is_null() && unsafe { (*opt).list_lookup != 0 }
}
pub(crate) unsafe fn sift_host_derived_rel_oid(rel: *mut sift_abi::HostRel) -> u32 {
    rel_oid(rel.cast())
}
pub(crate) unsafe fn sift_host_derived_rel_nblocks(rel: *mut sift_abi::HostRel) -> u32 {
    rel_nblocks(rel.cast())
}
pub(crate) fn sift_host_derived_my_db_id() -> u32 {
    sift_pdl_my_database()
}
pub(crate) unsafe fn sift_host_derived_rel_relnumber(rel: *mut sift_abi::HostRel) -> u32 {
    sift_pdl_rel_number(rel.cast())
}
pub(crate) unsafe fn sift_host_derived_index_heap_oid(index: *mut sift_abi::HostRel) -> u32 {
    rel_indrelid(index.cast())
}
pub(crate) unsafe fn sift_host_derived_rel_is_index(rel: *mut sift_abi::HostRel) -> bool {
    rel_kind(rel.cast()) == PDL_RELKIND_INDEX
}
pub(crate) unsafe fn sift_host_derived_meta_hw(
    index: *mut sift_abi::HostRel,
    nblocks_out: &mut u32,
) -> u32 {
    pg_call_val(|| {
        *nblocks_out = rel_nblocks(index.cast());
        let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
        sift_pdl_pg_col_meta_read(index.cast(), (&raw mut meta).cast())?;
        Ok(meta.high_water)
    })
}
pub(crate) unsafe fn sift_host_derived_tail_page_peek(
    index: *mut sift_abi::HostRel,
    blk: u32,
    ptype_out: &mut u16,
    pgen_out: &mut u64,
) {
    pg_call(|| {
        let a = sift_pdl_pg_page_type(index.cast(), u64::from(blk))?;
        *ptype_out = a.0 as u16;
        *pgen_out = a.1;
        Ok(())
    });
}
pub(crate) unsafe fn sift_host_derived_check_run_steps(
    ck: *mut c_void,
    indexoid: u32,
    storage_fn: unsafe extern "C" fn(*mut c_void),
) {
    pg_call(|| {
        let hr = sift_pdl_pg_index_get_relation(u64::from(indexoid), 0)?;
        let heap = sift_pdl_pg_table_open(
            u64::from(hr as u32),
            PDL_ACCESS_SHARE_LOCK,
            u64::from(false),
        )?;
        sift_pdl_pg_inspect_maintain_table_acl(heap, u64::from(indexoid))?;
        let index =
            sift_pdl_pg_index_open(u64::from(indexoid), PDL_ACCESS_SHARE_LOCK, u64::from(false))?;
        let r = sift_pdl_pg_inspect_require_ready(
            ck,
            heap,
            index,
            storage_fn as *mut c_void,
            u64::from(indexoid),
        );
        let _ = sift_pdl_pg_index_close(index, PDL_ACCESS_SHARE_LOCK);
        let _ = sift_pdl_pg_table_close(heap, PDL_ACCESS_SHARE_LOCK);
        r
    });
}
pub(crate) unsafe fn sift_host_derived_check_kind(index: *mut sift_abi::HostRel) -> c_int {
    derived_kind_rs(rel_am(index.cast()))
}
pub(crate) unsafe fn sift_host_derived_check_bind_base(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base_buf: *mut CDerivedBase,
    info_out: *mut CCheckBaseInfo,
) {
    pg_call(|| {
        let b = derived_bind_rs(heap, index)?;
        unsafe {
            *base_buf = b;
            (*info_out).has_rel = !b.rel.is_null();
            (*info_out).rel = b.rel;
            (*info_out).relnumber = if b.rel.is_null() {
                0
            } else {
                sift_pdl_rel_number(b.rel.cast())
            };
            (*info_out).spc_oid = if b.rel.is_null() {
                0
            } else {
                sift_pdl_tablespace(b.rel.cast())
            };
        }
        Ok(())
    });
}
pub(crate) unsafe fn sift_host_derived_note_unusable_pg(
    index: *mut sift_abi::HostRel,
    state: u8,
    arm: *const c_char,
) {
    pg_call(|| {
        let why = if state == PDL_DERIVED_STALE {
            PDL_AGG_REFUSE_STALE
        } else if state == PDL_DERIVED_DETACHED {
            PDL_AGG_REFUSE_DETACHED
        } else {
            PDL_AGG_REFUSE_UNLINKED
        };
        sift_pdl_pg_agg_arms_noted(index.cast(), arm.cast_mut().cast(), why)
    });
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_scope_preagg_pdl_pg_derived_ops_mod: sift_pg_base::FnTable<4> =
    sift_pg_base::FnTable([
        sift_derived_predicate_begin as *const ::core::ffi::c_void,
        sift_derived_predicate_ok as *const ::core::ffi::c_void,
        sift_derived_predicate_pass as *const ::core::ffi::c_void,
        sift_derived_scalar_datum as *const ::core::ffi::c_void,
    ]);
