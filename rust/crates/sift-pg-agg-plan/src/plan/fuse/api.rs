//! Direct C-ABI entrypoints for `src/agg/fuse/safety.h`
//! (replaces the `agg/fuse/pg_hooks.c` half of `src/host_pg/agg_exec_gpu_fuse.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::plan::fuse::safety::{CFuseIo, sift_rs_fuse_run};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::{sift_tgv_fuse_cb, sift_tgv_gpu_op};
use sift_pg_agg_abi::pg_host::{CTgvIo, GPU_OP_FUSE_CURSOR_BITS};
use sift_pg_base::pg::frame::pg_rs_call as tgv_pg_rs_call;

/// Context passed from direct Rust entrypoints into `sift_tgv_fuse_cb`.
#[repr(C)]
#[derive(Debug)]
struct CFuseCtx {
    spec: *const CSiftAggSpec,
    sources: *const c_void,
    fact: *const c_void,
    arm: *mut c_void,
    estate: *mut c_void,
    arm_plan: *const c_void,
    eflags: c_int,
}

impl Default for CFuseCtx {
    fn default() -> Self {
        Self {
            spec: ptr::null(),
            sources: ptr::null(),
            fact: ptr::null(),
            arm: ptr::null_mut(),
            estate: ptr::null_mut(),
            arm_plan: ptr::null(),
            eflags: 0,
        }
    }
}

unsafe extern "C" fn fuse_cb_shim(
    op: c_int,
    vctx: *const c_void,
    io: *mut CFuseIo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `SIFT_HOST_TRY`-guarded `sift_tgv_fuse_cb`.
    unsafe { sift_tgv_fuse_cb(op, vctx, io.cast(), err) }
}

unsafe fn run_fuse_entry(
    mode: u8,
    arg0: u32,
    arg1: c_int,
    b0: bool,
    b1: bool,
    spec: *const CSiftAggSpec,
    root: *const c_void,
    fact_spec: *const CSiftAggSpec,
    cx: &CFuseCtx,
    bool_out: *mut bool,
    bool2_out: *mut bool,
    u8_out: *mut u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_fuse_run(
            mode,
            arg0,
            arg1,
            b0,
            b1,
            spec,
            root,
            fact_spec,
            Some(fuse_cb_shim),
            (cx as *const CFuseCtx).cast(),
            bool_out,
            bool2_out,
            u8_out,
            eb,
        )
    }
}

/// Direct C-ABI export of `sift_agg_fuse_plan_ok` (`src/agg/fuse/safety.h`).
///
/// # Safety
/// `root`, `spec`, and `date_range_raises` satisfy C-ABI contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_plan_ok(
    root: *mut c_void,
    spec: *const CSiftAggSpec,
    date_range_raises: *mut bool,
) -> bool {
    let mut ok = false;
    let mut dr = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                ..CFuseCtx::default()
            };
            run_fuse_entry(
                6,
                0,
                0,
                false,
                false,
                spec,
                root.cast_const(),
                ptr::null(),
                &cx,
                &mut ok,
                &mut dr,
                ptr::null_mut(),
                eb,
            )
        });
        if let Some(o) = date_range_raises.as_mut() {
            *o = dr;
        }
    }
    ok
}

/// Direct C-ABI export of `sift_agg_group_order_may_raise`.
///
/// # Safety
/// `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_order_may_raise(spec: *const CSiftAggSpec) -> bool {
    let mut raises = true;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                ..CFuseCtx::default()
            };
            run_fuse_entry(
                7,
                0,
                0,
                false,
                false,
                spec,
                ptr::null(),
                ptr::null(),
                &cx,
                &mut raises,
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        });
    }
    raises
}

/// Direct C-ABI export of `sift_agg_fuse_spec_may_raise`.
///
/// # Safety
/// `spec` and `skip_kids` satisfy C-ABI contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_spec_may_raise(
    spec: *const CSiftAggSpec,
    target_raise_mask: u8,
    skip_kids: *mut bool,
) -> bool {
    let mut raises = true;
    let mut sk = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                ..CFuseCtx::default()
            };
            run_fuse_entry(
                0,
                u32::from(target_raise_mask),
                0,
                false,
                false,
                spec,
                ptr::null(),
                ptr::null(),
                &cx,
                &mut raises,
                &mut sk,
                ptr::null_mut(),
                eb,
            )
        });
        if let Some(o) = skip_kids.as_mut() {
            *o = sk;
        }
    }
    raises
}

/// Direct C-ABI export of `sift_agg_fuse_probe_spec_may_raise`.
///
/// # Safety
/// `spec` and `fact` satisfy C-ABI contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_probe_spec_may_raise(
    spec: *const CSiftAggSpec,
    fact: *const c_void,
) -> bool {
    let mut raises = true;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                fact,
                ..CFuseCtx::default()
            };
            let mut fspec: *const CSiftAggSpec = ptr::null();
            if !fact.is_null() {
                let mut fio = CFuseIo::default();
                fio.p[0] = fact;
                let st = sift_tgv_fuse_cb(12, (&raw const cx).cast(), (&raw mut fio).cast(), eb);
                if st != SiftStatus::Ok {
                    return st;
                }
                fspec = fio.p[0].cast::<CSiftAggSpec>();
            }
            run_fuse_entry(
                1,
                0,
                0,
                !fact.is_null(),
                false,
                spec,
                ptr::null(),
                fspec,
                &cx,
                &mut raises,
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        });
    }
    raises
}

/// Direct C-ABI export of `sift_agg_fuse_plan_paths`.
///
/// # Safety
/// `spec` must be valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_plan_paths(spec: *mut CSiftAggSpec) {
    let mut flags = 0u8;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec: spec.cast_const(),
                ..CFuseCtx::default()
            };
            run_fuse_entry(
                2,
                0,
                0,
                false,
                false,
                spec.cast_const(),
                ptr::null(),
                ptr::null(),
                &cx,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
                eb,
            )
        });
        (*spec).fuse_paths_flags = flags;
    }
}

/// Direct C-ABI export of `sift_agg_fuse_arm_ok`.
///
/// # Safety
/// All pointers satisfy C-ABI contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_arm_ok(
    spec: *const CSiftAggSpec,
    sources: *const c_void,
    nsources: c_int,
    arm: *mut c_void,
    eflags: c_int,
    raise_mask_out: *mut u8,
) -> bool {
    let mut ok = false;
    let mut mask = 0u8;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                spec,
                sources,
                arm,
                eflags,
                ..CFuseCtx::default()
            };
            run_fuse_entry(
                3,
                0,
                nsources,
                false,
                false,
                spec,
                ptr::null(),
                ptr::null(),
                &cx,
                &mut ok,
                ptr::null_mut(),
                &mut mask,
                eb,
            )
        });
        if let Some(o) = raise_mask_out.as_mut() {
            *o = mask;
        }
    }
    ok
}

/// Direct C-ABI export of `sift_agg_fuse_const_params`.
///
/// # Safety
/// `estate` and `arm_plan` satisfy C-ABI contracts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_const_params(
    estate: *mut c_void,
    arm_plan: *const c_void,
) -> bool {
    let mut ok = false;
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let cx = CFuseCtx {
                estate,
                arm_plan,
                ..CFuseCtx::default()
            };
            let mut fio = CFuseIo::default();
            let st = sift_tgv_fuse_cb(13, (&raw const cx).cast(), (&raw mut fio).cast(), eb);
            if st != SiftStatus::Ok {
                return st;
            }
            run_fuse_entry(
                4,
                0,
                0,
                fio.b[0],
                fio.b[1],
                ptr::null(),
                ptr::null(),
                ptr::null(),
                &cx,
                &mut ok,
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        });
    }
    ok
}

/// Direct C-ABI export of `sift_agg_fuse_cursor_exec`.
///
/// # Safety
/// `estate` may be null or a valid `EState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_cursor_exec(estate: *const c_void, eflags: c_int) -> bool {
    let mut ans = false;
    // SAFETY: reads ActivePortal / eflags bitmask via PG leaf and checks via `fuse_cursor_exec_check`.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut io = CTgvIo::default();
            io.p[0] = estate.cast_mut();
            io.i[0] = i64::from(eflags);
            let st = sift_tgv_gpu_op(GPU_OP_FUSE_CURSOR_BITS, &mut io, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            sift_rs_fuse_run(
                5,
                io.u[0] as u32,
                0,
                false,
                false,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                None,
                ptr::null(),
                &mut ans,
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        });
    }
    ans
}
