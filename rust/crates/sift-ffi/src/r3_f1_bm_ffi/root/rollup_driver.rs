//! Rust driver for Format 1 rollup worker, refresh, and caps orchestration
//! (replaces C orchestration in `src/host_pg/f1_pg_rollup.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{CpgCall, cpg_call};
use crate::r3_f1_bm_ffi::root::c_logic_ffi::RollupReqC;
use crate::r3_f1_bm_ffi::root::rollup_orch::{
    ChoiceFn, IsDoneFn, LeafLabelFn, sift_rs_col_caps_run, sift_rs_col_rollup_stale_segs,
};

unsafe extern "C" {
    fn sift_cpg_rollup_op(op: i32, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus;
}

fn ru_op(op: i32, c: &mut CpgCall) -> Result<(), SiftError> {
    cpg_call(sift_cpg_rollup_op, op, c)
}

fn pop_req(db: u32, index: u32) -> Result<Option<RollupReqC>, SiftError> {
    let mut r = RollupReqC::default();
    let mut c = CpgCall::default();
    c.u[0] = u64::from(db);
    c.u[1] = u64::from(index);
    c.p[0] = ptr::from_mut(&mut r).cast();
    ru_op(1, &mut c)?;
    Ok(c.b[0].then_some(r))
}

fn finish_req(r: &RollupReqC, done: bool, newgen: u64) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = ptr::from_ref(r).cast_mut().cast();
    c.b[0] = done;
    c.u[0] = newgen;
    ru_op(2, &mut c)
}

fn remember_done(index: u32, seg_gen: u64, hash: u32) -> Result<(), SiftError> {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(index);
    c.u[1] = seg_gen;
    c.u[2] = u64::from(hash);
    ru_op(3, &mut c)
}

fn refresh_segment(index: *mut c_void, rgen: u64) -> Result<u64, SiftError> {
    let mut c = CpgCall::default();
    c.p[0] = index;
    ru_op(7, &mut c)?;
    let (schema, policy, pagg, snap, segs_ptr, nsegs, minor) = (
        c.p[1],
        c.p[2],
        c.p[3],
        c.p[4],
        c.p[5].cast::<SiftSegEntry>(),
        c.i[0].max(0) as usize,
        c.i[1],
    );
    let mut seg_gen = 0u64;
    let res = (|| -> Result<(), SiftError> {
        // SAFETY: `segs_ptr[..nsegs]` comes from live `snap` returned by op 7.
        let segs = unsafe { crate::guard::opt_slice(segs_ptr, nsegs) };
        for s in segs {
            if s.seg_gen == rgen && s.kind == SIFT_SEG_IMMUTABLE {
                let mut entry = *s;
                let mut m = CpgCall::default();
                m.p[0] = index;
                m.p[1] = schema;
                m.p[2] = policy;
                m.p[3] = pagg;
                m.p[4] = ptr::from_mut(&mut entry).cast();
                m.p[5] = snap;
                m.i[0] = minor;
                ru_op(8, &mut m)?;
                seg_gen = m.u[0];
                break;
            }
        }
        Ok(())
    })();
    let mut u = CpgCall::default();
    u.p[0] = index;
    u.p[1] = snap;
    let unl = ru_op(9, &mut u);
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
        let mut c = CpgCall::default();
        c.u[0] = u64::from(r.index);
        c.u[1] = u64::from(r.hash);
        c.p[0] = name_slot.cast();
        c.p[1] = rcx;
        ru_op(5, &mut c)?;
        let (index, eligible, start) = (c.p[2], c.b[0], c.i[0]);
        let mut seg_gen = 0u64;
        let mut ok = false;
        if eligible {
            seg_gen = refresh_segment(index, r.seg_gen)?;
            ok = seg_gen != 0;
        }
        let mut fin = CpgCall::default();
        fin.p[0] = index;
        fin.b[0] = ok;
        fin.i[0] = start;
        ru_op(6, &mut fin)?;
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rollup_worker_main(eb: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(eb, {
        let mut init = CpgCall::default();
        ru_op(0, &mut init)?;
        if !init.b[0] {
            return Ok(());
        }
        let db = init.u[0] as u32;
        while let Some(req) = pop_req(db, 0)? {
            let mut run = CpgCall::default();
            run.p[0] = ptr::from_ref(&req).cast_mut().cast();
            ru_op(4, &mut run)?;
            if run.b[1] {
                finish_req(&req, false, 0)?;
            } else {
                finish_req(&req, run.b[0], run.u[0])?;
            }
        }
        Ok(())
    })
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
        let mut op = CpgCall::default();
        op.p[0] = c"sift.col_rollup_refresh()".as_ptr().cast_mut().cast();
        op.u[0] = u64::from(index_oid);
        ru_op(10, &mut op)?;
        let (index, db, relid) = (op.p[1], op.u[1] as u32, op.u[3] as u32);
        let mut n = 0i32;
        while let Some(r) = pop_req(db, relid)? {
            let mut h = CpgCall::default();
            h.p[0] = index;
            ru_op(15, &mut h)?;
            let seg_gen = if (h.u[0] as u32) == r.hash {
                refresh_segment(index, r.seg_gen)?
            } else {
                0
            };
            finish_req(&r, seg_gen != 0, seg_gen)?;
            if seg_gen != 0 {
                n += 1;
            }
        }
        let mut cl = CpgCall::default();
        cl.p[0] = index;
        cl.b[0] = false;
        ru_op(11, &mut cl)?;
        // SAFETY: `out_n` is writable.
        unsafe { *out_n = n };
        Ok(())
    })
}

/// Entry point for `sift.col_refresh(index, max_segments)`.
///
/// # Safety
/// `done_out`, `left_out`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_refresh(
    index_oid: u32,
    limit: i32,
    is_done_fn: IsDoneFn,
    done_out: *mut i32,
    left_out: *mut i32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut op = CpgCall::default();
        op.p[0] = c"sift.col_refresh()".as_ptr().cast_mut().cast();
        op.u[0] = u64::from(index_oid);
        op.i[0] = i64::from(limit);
        op.b[0] = true;
        ru_op(10, &mut op)?;
        let (index, hash, relid) = (op.p[1], op.u[2] as u32, op.u[3] as u32);
        let mut snap_op = CpgCall::default();
        snap_op.p[0] = index;
        snap_op.b[0] = false;
        ru_op(12, &mut snap_op)?;
        let (snap, segs, nsegs, pagg, minor) = (
            snap_op.p[1],
            snap_op.p[2].cast::<SiftSegEntry>(),
            snap_op.i[0].max(0) as usize,
            snap_op.p[4].cast::<SiftCPaggSpecC>(),
            snap_op.i[1] as c_int,
        );
        let mut gens = vec![0u64; nsegs.max(1)];
        let mut n: c_int = 0;
        let st_res = host_try(|eb2| unsafe {
            sift_rs_col_rollup_stale_segs(
                index,
                pagg,
                segs,
                nsegs as c_int,
                minor,
                hash,
                is_done_fn,
                gens.as_mut_ptr(),
                &mut n,
                eb2,
            )
        });
        let mut fr = CpgCall::default();
        fr.p[0] = snap;
        let fr_res = ru_op(13, &mut fr);
        st_res?;
        fr_res?;
        let mut visited = 0i32;
        let mut done = 0i32;
        while visited < n && done < limit {
            ru_op(14, &mut CpgCall::default())?;
            let seg_gen = refresh_segment(index, gens[visited as usize])?;
            if seg_gen != 0 {
                remember_done(relid, seg_gen, hash)?;
                done += 1;
            }
            visited += 1;
        }
        let mut cl = CpgCall::default();
        cl.p[0] = index;
        cl.b[0] = true;
        ru_op(11, &mut cl)?;
        // SAFETY: output pointers are writable.
        unsafe {
            *done_out = done;
            *left_out = n - visited;
        }
        Ok(())
    })
}

/// Entry point for `sift_col_caps`.
///
/// # Safety
/// All pointers must be valid per C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_caps_entry(
    index: *mut c_void,
    label_fn: LeafLabelFn,
    add_fn: ChoiceFn,
    ctx: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(eb, {
        let mut snap_op = CpgCall::default();
        snap_op.p[0] = index;
        snap_op.b[0] = true;
        ru_op(12, &mut snap_op)?;
        let (snap, segs, nsegs, schema, pagg, minor) = (
            snap_op.p[1],
            snap_op.p[2].cast::<SiftSegEntry>(),
            snap_op.i[0] as c_int,
            snap_op.p[3].cast::<SiftColSchema>(),
            snap_op.p[4].cast::<SiftCPaggSpecC>(),
            snap_op.i[1] as c_int,
        );
        let res = host_try(|eb2| unsafe {
            sift_rs_col_caps_run(
                index, schema, pagg, segs, nsegs, minor, label_fn, add_fn, ctx, eb2,
            )
        });
        let mut fr = CpgCall::default();
        fr.p[0] = snap;
        let fr_res = ru_op(13, &mut fr);
        res?;
        fr_res
    })
}
