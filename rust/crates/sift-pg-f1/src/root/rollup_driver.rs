//! Rust driver for Format 1 rollup worker, refresh, and caps orchestration
//! (replaces C orchestration in `src/host_pg/f1_pg_rollup.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::bm25::SiftSegEntry;

use crate::ffi_guard;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::c_logic_exports::RollupReqC;
use crate::root::rollup_orch::{
    ChoiceFn, IsDoneFn, LeafLabelFn, sift_rs_col_caps_run, sift_rs_col_rollup_stale_segs,
};
use crate::table::col::api::SiftColSchema;

fn pop_req(db: u32, index: u32) -> Result<Option<RollupReqC>, SiftError> {
    let mut r = RollupReqC::default();
    let mut c = crate::leaf::rollup_callbacks::PopRequest {
        value0: u64::from(db),
        value1: u64::from(index),
        arg0: (ptr::from_mut(&mut r)).cast(),
        ..Default::default()
    };
    c.execute()?;
    Ok(c.flag0.then_some(r))
}

fn finish_req(r: &RollupReqC, done: bool, newgen: u64) -> Result<(), SiftError> {
    let mut c = crate::leaf::rollup_callbacks::FinishRequest {
        arg0: (ptr::from_ref(r).cast_mut()).cast(),
        flag0: done,
        value0: newgen,
        ..Default::default()
    };
    c.execute()
}

fn remember_done(index: u32, seg_gen: u64, hash: u32) -> Result<(), SiftError> {
    let mut c = crate::leaf::rollup_callbacks::RememberDone {
        value0: u64::from(index),
        value1: seg_gen,
        value2: u64::from(hash),
        ..Default::default()
    };
    c.execute()
}

fn refresh_segment(index: *mut HostRel, rgen: u64) -> Result<u64, SiftError> {
    let mut c = crate::leaf::rollup_callbacks::ReadSnapshot {
        arg0: (index).cast(),
        refresh: true,
        ..Default::default()
    };
    c.execute()?;
    let (schema, policy, pagg, snap, segs_ptr, nsegs, minor) = (
        c.arg1,
        c.arg2,
        c.arg3,
        c.arg4,
        c.arg5.cast::<SiftSegEntry>(),
        c.number0.max(0) as usize,
        c.number1,
    );
    let mut seg_gen = 0u64;
    let res = (|| -> Result<(), SiftError> {
        // SAFETY: `segs_ptr[..nsegs]` comes from live `snap` returned by op 7.
        let segs = unsafe { crate::guard::opt_slice(segs_ptr, nsegs) };
        for s in segs {
            if s.seg_gen == rgen && s.kind == SIFT_SEG_IMMUTABLE {
                let mut entry = *s;
                let mut m = crate::leaf::rollup_callbacks::RefreshSegment {
                    arg0: (index).cast(),
                    arg1: (schema).cast(),
                    arg2: (policy).cast(),
                    arg3: (pagg).cast(),
                    arg4: (ptr::from_mut(&mut entry)).cast(),
                    arg5: (snap).cast(),
                    number0: minor,
                    ..Default::default()
                };
                m.execute()?;
                seg_gen = m.value0;
                break;
            }
        }
        Ok(())
    })();
    let mut u = crate::leaf::rollup_callbacks::UnlockSnapshot {
        arg0: (index).cast(),
        arg1: (snap).cast(),
        ..Default::default()
    };
    let unl = u.execute();
    res?;
    unl?;
    Ok(seg_gen)
}

/// Executes the transaction body for one background rollup worker request.
///
/// # Safety
/// `req`, `name_slot`, `rcx`, `gen_out`, `ok_out`, and `eb` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rollup_tx_body(
    req: *const RollupReqC,
    name_slot: *mut *const c_char,
    rcx: *mut c_void,
    gen_out: *mut u64,
    ok_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        // SAFETY: `req` is valid for this request.
        let r = unsafe { &*req };
        let mut c = crate::leaf::rollup_callbacks::BeginRefresh {
            value0: u64::from(r.index),
            value1: u64::from(r.hash),
            arg0: (name_slot).cast(),
            arg1: (rcx).cast(),
            ..Default::default()
        };
        c.execute()?;
        let (index, eligible, start) = (c.arg2, c.flag0, c.number0);
        let mut seg_gen = 0u64;
        let mut ok = false;
        if eligible {
            seg_gen = refresh_segment(index.cast(), r.seg_gen)?;
            ok = seg_gen != 0;
        }
        let mut fin = crate::leaf::rollup_callbacks::FinishRefresh {
            arg0: (index).cast(),
            flag0: ok,
            number0: start,
            ..Default::default()
        };
        fin.execute()?;
        // SAFETY: output pointers are writable.
        unsafe {
            *gen_out = seg_gen;
            *ok_out = ok;
        }
        Ok(())
    })
}

/// Background worker loop for Format 1 rollup refreshes.
///
/// # Safety
/// `eb` must be valid.
pub unsafe fn sift_rs_col_rollup_worker_main() -> Result<(), SiftError> {
    let mut init = crate::leaf::rollup_callbacks::RegisterRollup::default();
    init.execute()?;
    if !init.flag0 {
        return Ok(());
    }
    let db = init.value0 as u32;
    while let Some(req) = pop_req(db, 0)? {
        let mut run = crate::leaf::rollup_callbacks::RunRequest {
            arg0: (ptr::from_ref(&req).cast_mut()).cast(),
            ..Default::default()
        };
        run.execute()?;
        if run.flag1 {
            finish_req(&req, false, 0)?;
        } else {
            finish_req(&req, run.flag0, run.value0)?;
        }
    }
    Ok(())
}

/// Synchronous session rollup refresh (`sift.col_rollup_refresh`).
///
/// # Safety
/// `out_n` and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rollup_refresh(
    index_oid: u32,
    out_n: *mut i32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut op = crate::leaf::rollup_callbacks::OpenIndex {
            arg0: (c"sift.col_rollup_refresh()".as_ptr().cast_mut()).cast(),
            value0: u64::from(index_oid),
            ..Default::default()
        };
        op.execute()?;
        let (index, db, relid) = (op.arg1, op.value1 as u32, op.value3 as u32);
        let mut n = 0i32;
        while let Some(r) = pop_req(db, relid)? {
            let mut h = crate::leaf::rollup_callbacks::AggregateHash {
                arg0: (index).cast(),
                ..Default::default()
            };
            h.execute()?;
            let seg_gen = if (h.value0 as u32) == r.hash {
                refresh_segment(index.cast(), r.seg_gen)?
            } else {
                0
            };
            finish_req(&r, seg_gen != 0, seg_gen)?;
            if seg_gen != 0 {
                n += 1;
            }
        }
        let mut cl = crate::leaf::rollup_callbacks::CloseIndex {
            arg0: (index).cast(),
            flag0: false,
            ..Default::default()
        };
        cl.execute()?;
        // SAFETY: `out_n` is writable.
        unsafe { *out_n = n };
        Ok(())
    })
}

/// Entry point for `sift.col_refresh(index, max_segments)`.
///
/// # Safety
/// `done_out`, `left_out`, and `eb` must be valid.
pub unsafe fn sift_rs_col_f1_refresh(
    index_oid: u32,
    limit: i32,
    is_done_fn: IsDoneFn,
    done_out: &mut i32,
    left_out: &mut i32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut op = crate::leaf::rollup_callbacks::OpenIndex {
            arg0: (c"sift.col_refresh()".as_ptr().cast_mut()).cast(),
            value0: u64::from(index_oid),
            number0: i64::from(limit),
            flag0: true,
            ..Default::default()
        };
        op.execute()?;
        let (index, hash, relid) = (op.arg1, op.value2 as u32, op.value3 as u32);
        let mut snap_op = crate::leaf::rollup_callbacks::ReadSnapshot {
            arg0: (index).cast(),
            flag0: false,
            refresh: false,
            ..Default::default()
        };
        snap_op.execute()?;
        let (snap, segs, nsegs, pagg, minor) = (
            snap_op.arg1,
            snap_op.arg2.cast::<SiftSegEntry>(),
            snap_op.number0.max(0) as usize,
            snap_op.arg4.cast::<SiftCPaggSpecC>(),
            snap_op.number1 as c_int,
        );
        let mut gens = vec![0u64; nsegs.max(1)];
        let mut n: c_int = 0;
        let st_res = unsafe {
            sift_rs_col_rollup_stale_segs(
                index.cast(),
                pagg,
                segs,
                nsegs as c_int,
                minor,
                hash,
                is_done_fn,
                gens.as_mut_ptr(),
                &mut n,
            )
        };
        let mut fr = crate::leaf::rollup_callbacks::FreeDirectory {
            arg0: (snap).cast(),
            ..Default::default()
        };
        let fr_res = fr.execute();
        st_res?;
        fr_res?;
        let mut visited = 0i32;
        let mut done = 0i32;
        while visited < n && done < limit {
            crate::leaf::rollup_callbacks::CheckInterrupts::default().execute()?;
            let seg_gen = refresh_segment(index.cast(), gens[visited as usize])?;
            if seg_gen != 0 {
                remember_done(relid, seg_gen, hash)?;
                done += 1;
            }
            visited += 1;
        }
        let mut cl = crate::leaf::rollup_callbacks::CloseIndex {
            arg0: (index).cast(),
            flag0: true,
            ..Default::default()
        };
        cl.execute()?;
        *done_out = done;
        *left_out = n - visited;
        Ok(())
    })
}

/// Entry point for `sift_col_caps`.
///
/// # Safety
/// All pointers must be valid per C-ABI contract.
pub unsafe fn sift_rs_col_caps_entry(
    index: *mut HostRel,
    label_fn: LeafLabelFn,
    add_fn: ChoiceFn,
    ctx: *mut c_void,
) -> Result<(), SiftError> {
    let mut snap_op = crate::leaf::rollup_callbacks::ReadSnapshot {
        arg0: (index).cast(),
        flag0: true,
        refresh: false,
        ..Default::default()
    };
    snap_op.execute()?;
    let (snap, segs, nsegs, schema, pagg, minor) = (
        snap_op.arg1,
        snap_op.arg2.cast::<SiftSegEntry>(),
        snap_op.number0 as c_int,
        snap_op.arg3.cast::<SiftColSchema>(),
        snap_op.arg4.cast::<SiftCPaggSpecC>(),
        snap_op.number1 as c_int,
    );
    let res = unsafe {
        sift_rs_col_caps_run(
            index, schema, pagg, segs, nsegs, minor, label_fn, add_fn, ctx,
        )
    };
    let mut fr = crate::leaf::rollup_callbacks::FreeDirectory {
        arg0: (snap).cast(),
        ..Default::default()
    };
    let fr_res = fr.execute();
    res?;
    fr_res
}
