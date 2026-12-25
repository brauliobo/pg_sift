//! Pure-Rust port of `src/host_pg/f2_derived_pg.c` and `src/host_pg/f2_derived_pg_ops.c`:
//! root/link page raw reads, subxact guards, ExecQual predicate helpers, check/status
//! runners, telemetry/crash hooks, and `step_open` / `maintain_open` relation locks.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;

use super::derived_am::derived_allows_async_refresh_rs;
use super::derived_bind::{derived_bind_rs, derived_kind_rs, sift_am_oid_is_derived};
use super::*;
use crate::f2c_preagg_derived_ffi::derived_abi::DerivedBranchEntry;
use crate::f2c_preagg_derived_ffi::derived_check_ffi::sift_derived_cell_value;
use crate::f2c_preagg_derived_ffi::derived_maint_api::inspect::CDerivedStatusReadOut;
use crate::f2c_preagg_derived_ffi::derived_status_ffi::sift_derived_state_label;
use crate::f2c_preagg_derived_ffi::f2c_phase_visit;
use crate::f2c_preagg_derived_ffi::preagg_api::abi::{
    CColMetaPageData, CDerivedBase, CDerivedPredicate,
};

mod part1;
#[allow(unused_imports)]
pub use self::part1::*;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCheckBaseInfo {
    pub has_rel: bool,
    pub _pad: [u8; 3],
    pub relnumber: u32,
    pub spc_oid: u32,
    pub _pad2: u32,
    pub rel: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStepOpen {
    pub heapoid: u32,
    pub blocks_before: u32,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub locks: *mut c_void,
    pub status: c_int,
    pub _pad: u32,
}

impl Default for CStepOpen {
    fn default() -> Self {
        Self {
            heapoid: 0,
            blocks_before: 0,
            heap: ptr::null_mut(),
            index: ptr::null_mut(),
            locks: ptr::null_mut(),
            status: 0,
            _pad: 0,
        }
    }
}

#[repr(C)]
pub(super) struct StatusSubCtx {
    kind: i32,
    check_lag: bool,
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    meta: *const c_void,
    read_cb: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        bool,
        *mut CDerivedStatusReadOut,
    ),
    out: CDerivedStatusReadOut,
}

pub(crate) fn subxact_status_read(arg: *mut c_void) {
    // SAFETY: `arg` points to stack-pinned `StatusSubCtx`.
    let c = unsafe { &mut *arg.cast::<StatusSubCtx>() };
    // SAFETY: `read_cb` is a Rust/C callback that handles its own PG boundary.
    unsafe { (c.read_cb)(c.heap, c.base, c.index, c.meta, c.check_lag, &mut c.out) };
}

/* ---- 1. Derived page raw reads, guard, and predicate C-ABI helpers ---- */

pub(crate) unsafe fn sift_derived_read_root_branches_raw(
    index: *mut c_void,
    root_blk: u32,
    gen_v: u64,
    magic: u32,
    root_ext_sz: usize,
    out: *mut DerivedBranchEntry,
    n: c_int,
) {
    pg_call(|| {
        let mut img = [0u8; BLCKSZ];
        let a = call_c(
            7,
            &[index, img.as_mut_ptr().cast()],
            &[u64::from(root_blk), gen_v],
            &[0, 0],
        )?;
        let sum_ok = a.u[2] != 0;
        let used = a.u[3] as usize;
        // SiftPageGetData(img) starts at offset 24 (SizeOfPageHeaderData); GranuleDirPage header is 8 bytes: u32 magic, i32 n.
        let pg_data = &img[24..];
        let pg_magic = u32::from_ne_bytes([pg_data[0], pg_data[1], pg_data[2], pg_data[3]]);
        let pg_n = i32::from_ne_bytes([pg_data[4], pg_data[5], pg_data[6], pg_data[7]]);
        let bytes = (n as usize) * size_of::<DerivedBranchEntry>();
        if !sum_ok || pg_magic != magic || pg_n != n || used < 8 + root_ext_sz + bytes {
            let ca = call_a(
                2,
                &[
                    index,
                    c"Block %u has an invalid derived root branch."
                        .as_ptr()
                        .cast_mut()
                        .cast(),
                ],
                &[u64::from(root_blk)],
                &[3],
            )?;
        }
        unsafe {
            ptr::copy_nonoverlapping(
                pg_data.as_ptr().add(8 + root_ext_sz),
                out.cast::<u8>(),
                bytes,
            );
        }
        Ok(())
    });
}

pub(crate) unsafe fn sift_derived_v3_phase_visit(which: i32) {
    f2c_phase_visit(if which == 0 { 140 } else { 141 });
}

pub(crate) unsafe fn sift_derived_guard_in_parallel() -> bool {
    qa(1, ptr::null(), ptr::null(), 9) != 0
}

pub(crate) unsafe fn sift_derived_guard_run_direct(
    fn_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    run_cx: *mut c_void,
) {
    pg_call(|| {
        let old = if !run_cx.is_null() {
            mcxt_switch(run_cx)?
        } else {
            ptr::null_mut()
        };
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || {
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
    run_cx: *mut c_void,
) -> *mut c_void {
    pg_call_val(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 11;
        a.p[0] = arg;
        a.p[1] = run_cx;
        a.p[3] = fn_cb as *mut c_void;
        a.u[1] = 1; // CurrentMemoryContext
        leaf_a(6, &mut a)?;
        Ok(a.p[0])
    })
}

pub(crate) unsafe fn sift_derived_guard_handle_err(
    index: *mut c_void,
    e: *mut c_void,
    what: *const c_char,
) {
    pg_call(|| {
        let am = derived_kind_rs(rel_am(index));
        let kind = if am == PDL_AM_PROJ {
            "sift_proj index"
        } else if am == PDL_AM_SCOPE {
            "sift_scope index"
        } else {
            "sift_preagg index"
        };
        let caught = unsafe { crate::maint_pg_ffi::sift_damage_caught(e) };
        let known_out = unsafe { crate::r3_ajsp_ffi::quar_orch::sift_index_known_out(index) };
        if !caught || !known_out {
            let mut ra = SiftPdlArgs::default();
            ra.i[0] = 10;
            ra.p[0] = e;
            return leaf_a(2, &mut ra);
        }
        let msg = format!(
            "{kind} \"{}\" {}; skipping candidate",
            rel_name(index),
            unsafe { cstr_to_str(what) }
        );
        let cm = CString::new(msg).unwrap_or_default();
        let mut wa = SiftPdlArgs::default();
        wa.i[0] = 11;
        wa.p[0] = e;
        wa.p[1] = cm.as_ptr().cast_mut().cast();
        leaf_a(2, &mut wa)
    });
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct CCellAbi {
    pub data: [u64; 6],
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_scalar_datum(
    store: *const c_void,
    att: *mut c_void,
    leaf: c_int,
    cell: crate::f2_fsm_manifest_ffi::col_delta_types::CSiftCell,
    cx: *mut c_void,
) -> u64 {
    pg_call_val(|| {
        // SiftF2Store.kinds is `SiftCellKind *` (4-byte enum) at offset 208.
        let kinds = unsafe { *(store.cast::<u8>().add(208).cast::<*const c_int>()) };
        let kind = unsafe { *kinds.add(leaf as usize) };
        let val = unsafe { sift_derived_cell_value((&raw const cell).cast(), kind) };
        let a = call_c(
            7,
            &[
                store.cast_mut(),
                att,
                (&raw const val).cast_mut().cast(),
                cx,
            ],
            &[u64::from(cell.slen)],
            &[1, 1, i64::from(leaf)],
        )?;
        Ok(a.u[1])
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_predicate_begin(
    heap: *mut c_void,
    quals: *mut c_void,
) -> CDerivedPredicate {
    let mut p = CDerivedPredicate {
        estate: ptr::null_mut(),
        context: ptr::null_mut(),
        qual: ptr::null_mut(),
        slot: ptr::null_mut(),
        attrs: ptr::null_mut(),
    };
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 1;
        a.i[1] = 0;
        a.p[0] = heap;
        a.p[1] = quals;
        a.p[2] = (&raw mut p).cast();
        leaf_c(7, &mut a)
    });
    p
}

#[unsafe(no_mangle)]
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
        let a = call_c(
            7,
            &[
                p.cast_mut().cast(),
                base.cast_mut().cast(),
                rows.cast_mut(),
                unknown.cast(),
            ],
            &[],
            &[1, 2, i64::from(r)],
        )?;
        Ok(a.u[0] != 0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_predicate_ok(
    predicate: *mut c_void,
    require_leakproof: bool,
) -> bool {
    pg_call_val(|| {
        let a = call_c(7, &[predicate], &[u64::from(require_leakproof)], &[1, 3])?;
        Ok(a.u[0] != 0)
    })
}

pub(crate) unsafe fn sift_host_derived_read_link_page_raw(
    index: *mut c_void,
    blk: u32,
    gen_v: u64,
    page_out: *mut u8,
    used_out: *mut u32,
) {
    pg_call(|| {
        let a = call_c(
            7,
            &[index, page_out.cast()],
            &[u64::from(blk), gen_v],
            &[0, 1],
        )?;
        unsafe { *used_out = a.u[3] as u32 };
        Ok(())
    });
}

pub(crate) unsafe fn sift_host_derived_run_with_try_post(
    body: unsafe extern "C" fn(*mut c_void),
    on_catch_pre: Option<unsafe extern "C" fn(*mut c_void)>,
    on_catch_post: Option<unsafe extern "C" fn(*mut c_void)>,
    ctx: *mut c_void,
) {
    pg_call(|| {
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        let st = unsafe {
            crate::f2c_preagg_derived_ffi::host_try::host_try_unit(&mut eb, || body(ctx))
        };
        if st != SiftStatus::Ok {
            if let Some(f) = on_catch_pre {
                unsafe { f(ctx) };
            }
            if let Some(f) = on_catch_post {
                unsafe { f(ctx) };
            }
            return Err(crate::guard::err_from_buf(st, &eb));
        }
        Ok(())
    });
}

pub(crate) unsafe fn sift_host_derived_run_with_try(
    body: unsafe extern "C" fn(*mut c_void),
    on_catch: unsafe extern "C" fn(*mut c_void),
    ctx: *mut c_void,
) {
    unsafe { sift_host_derived_run_with_try_post(body, Some(on_catch), None, ctx) };
}

pub(crate) unsafe fn sift_host_derived_ledger_crash_and_phase(which: c_int, cond: bool) {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 4;
        if which == 0 {
            a.i[1] = 0;
            a.u[0] = u64::from(cond);
            leaf_c(7, &mut a)?;
        } else if which == 1 || which == 2 {
            a.i[1] = 3;
            a.u[0] = if which == 1 { 142 } else { 143 }; // SIFT_TEST_PHASE_DERIVED_ROOT / RETIRED
            leaf_c(7, &mut a)?;
        }
        Ok(())
    });
}

pub(crate) unsafe fn sift_host_derived_meta_xlog_begin(
    index: *mut c_void,
    xlog_out: *mut c_void,
    horizon_out: *mut u64,
) -> *mut u8 {
    pg_call_val(|| {
        let a = call_c(7, &[index, xlog_out, horizon_out.cast()], &[], &[2])?;
        Ok(a.p[3].cast())
    })
}

/* ---- 2. Ops leaves (formerly f2_derived_pg_ops.c) ---- */

pub(crate) unsafe fn sift_host_derived_too_many_parts() -> ! {
    pg_call(|| ereport_err(PDL_ERR_PROGRAM_LIMIT, "too many derived parts", None, None));
    unreachable!()
}

pub(crate) unsafe fn sift_host_derived_corrupt(index: *mut c_void, msg: *const c_char) -> ! {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 1;
        a.p[0] = index;
        a.p[1] = msg.cast_mut().cast();
        leaf_a(2, &mut a)
    });
    unreachable!()
}

pub(crate) unsafe fn sift_host_derived_corrupt_fmt(
    index: *mut c_void,
    fmt: *const c_char,
    arg: *const c_char,
) -> ! {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 2;
        a.p[0] = index;
        a.p[1] = fmt.cast_mut().cast();
        a.p[2] = arg.cast_mut().cast();
        leaf_a(2, &mut a)
    });
    unreachable!()
}

pub(crate) unsafe fn sift_host_derived_corrupt_blk(
    index: *mut c_void,
    blk: u32,
    msg: *const c_char,
) -> ! {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 3;
        a.p[0] = index;
        a.u[0] = u64::from(blk);
        a.p[1] = msg.cast_mut().cast();
        leaf_a(2, &mut a)
    });
    unreachable!()
}

pub(crate) unsafe fn sift_host_derived_seg_corrupt(
    index: *mut c_void,
    gen_v: u64,
    msg: *const c_char,
) -> ! {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 4;
        a.p[0] = index;
        a.u[0] = gen_v;
        a.p[1] = msg.cast_mut().cast();
        leaf_a(2, &mut a)
    });
    unreachable!()
}

pub(crate) unsafe fn sift_host_derived_check_interrupts() {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 13;
        leaf_a(2, &mut a)
    });
}

pub(crate) unsafe fn sift_host_derived_crash_tail_move_post_p2() {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 4;
        a.i[1] = 1;
        leaf_c(7, &mut a)
    });
}

pub(crate) unsafe fn sift_host_derived_index_has_lookup(index: *mut c_void) -> bool {
    let opt = rel_options(index).cast::<CPdlPreaggIndexOptions>();
    !opt.is_null() && unsafe { (*opt).list_lookup != 0 }
}

pub(crate) unsafe fn sift_host_derived_rel_oid(rel: *mut c_void) -> u32 {
    rel_oid(rel)
}

pub(crate) unsafe fn sift_host_derived_rel_nblocks(rel: *mut c_void) -> u32 {
    rel_nblocks(rel)
}

pub(crate) unsafe fn sift_host_derived_my_db_id() -> u32 {
    qa(1, ptr::null(), ptr::null(), 8) as u32
}

pub(crate) unsafe fn sift_host_derived_rel_relnumber(rel: *mut c_void) -> u32 {
    qa(0, rel, ptr::null(), 8) as u32
}

pub(crate) unsafe fn sift_host_derived_index_heap_oid(index: *mut c_void) -> u32 {
    rel_indrelid(index)
}

pub(crate) unsafe fn sift_host_derived_rel_is_index(rel: *mut c_void) -> bool {
    rel_kind(rel) == PDL_RELKIND_INDEX
}

pub(crate) unsafe fn sift_host_derived_meta_hw(index: *mut c_void, nblocks_out: *mut u32) -> u32 {
    pg_call_val(|| {
        unsafe { *nblocks_out = rel_nblocks(index) };
        let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
        let ma = call_a(6, &[index, (&raw mut meta).cast()], &[], &[7])?;
        Ok(meta.high_water)
    })
}

pub(crate) unsafe fn sift_host_derived_tail_page_peek(
    index: *mut c_void,
    blk: u32,
    ptype_out: *mut u16,
    pgen_out: *mut u64,
) {
    pg_call(|| {
        let a = call_c(7, &[index], &[u64::from(blk)], &[0, 2])?;
        unsafe {
            *ptype_out = a.u[2] as u16;
            *pgen_out = a.u[3];
        }
        Ok(())
    });
}

pub(crate) unsafe fn sift_host_derived_check_run_steps(
    ck: *mut c_void,
    indexoid: u32,
    storage_fn: unsafe extern "C" fn(*mut c_void),
) {
    pg_call(|| {
        let hr = call_a(4, &[], &[u64::from(indexoid)], &[1])?;
        let heap = rel_open_op(0, hr.u[0] as u32, PDL_ACCESS_SHARE_LOCK, false)?;
        let acl = call_c(7, &[heap], &[u64::from(indexoid)], &[3, 0])?;
        let index = rel_open_op(2, indexoid, PDL_ACCESS_SHARE_LOCK, false)?;
        let mut cs = SiftPdlArgs::default();
        cs.i[0] = 3;
        cs.i[1] = 1;
        cs.p[0] = ck;
        cs.p[1] = heap;
        cs.p[2] = index;
        cs.p[3] = storage_fn as *mut c_void;
        cs.u[0] = u64::from(indexoid);
        let r = leaf_c(7, &mut cs);
        let _ = rel_close_op(3, index, PDL_ACCESS_SHARE_LOCK);
        let _ = rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK);
        r
    });
}

pub(crate) unsafe fn sift_host_derived_check_kind(index: *mut c_void) -> c_int {
    derived_kind_rs(rel_am(index))
}

pub(crate) unsafe fn sift_host_derived_check_bind_base(
    heap: *mut c_void,
    index: *mut c_void,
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
                qa(0, b.rel, ptr::null(), 8) as u32
            };
            (*info_out).spc_oid = if b.rel.is_null() {
                0
            } else {
                qa(0, b.rel, ptr::null(), 9) as u32
            };
        }
        Ok(())
    });
}

pub(crate) unsafe fn sift_host_derived_note_unusable_pg(
    index: *mut c_void,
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
        let mut a = SiftPdlArgs::default();
        a.i[0] = 3;
        a.i[1] = 2;
        a.p[0] = index;
        a.p[1] = arm.cast_mut().cast();
        a.u[0] = why;
        leaf_c(7, &mut a)
    });
}
