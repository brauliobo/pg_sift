use crate::leaf::rollup_callbacks::{
    begin_refresh, close_index_for_rollup, finish_refresh, finish_request, open_index_for_rollup,
    pop_request, read_snapshot, refresh_segment_op, register_rollup, remember_done_req,
    run_request, unlock_snapshot,
};
use crate::root::c_logic_exports::RollupReqC;
use crate::root::rollup_orch::{
    ChoiceFn, IsDoneFn, LeafLabelFn, sift_rs_col_caps_run, sift_rs_col_rollup_stale_segs,
};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
fn refresh_segment(index: *mut HostRel, rgen: u64) -> Result<u64, SiftError> {
    let s = unsafe { read_snapshot(index, false, true)? };
    let mut seg_gen = 0u64;
    let res = (|| -> Result<(), SiftError> {
        let segs = unsafe { crate::guard::opt_slice(s.segs, s.nsegs.max(0) as usize) };
        for seg in segs {
            if seg.seg_gen == rgen && seg.kind == SIFT_SEG_IMMUTABLE {
                let mut entry = *seg;
                seg_gen = unsafe {
                    refresh_segment_op(
                        index, s.schema, s.policy, s.pagg, &mut entry, s.snap, s.minor,
                    )?
                };
                break;
            }
        }
        Ok(())
    })();
    let unl = unsafe { unlock_snapshot(index, s.snap) };
    res?;
    unl?;
    Ok(seg_gen)
}
pub unsafe extern "C" fn sift_rs_rollup_tx_body(
    req: *const RollupReqC,
    name_slot: *mut *const c_char,
    rcx: *mut c_void,
    gen_out: *mut u64,
    ok_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            let r = &*req;
            let (index, eligible, start) = begin_refresh(r.index, r.hash, name_slot, rcx)?;
            let (mut seg_gen, mut ok) = (0u64, false);
            if eligible {
                seg_gen = refresh_segment(index, r.seg_gen)?;
                ok = seg_gen != 0;
            }
            finish_refresh(index, ok, start)?;
            *gen_out = seg_gen;
            *ok_out = ok;
            Ok(())
        })
    }
}
pub fn sift_rs_col_rollup_worker_main() -> Result<(), SiftError> {
    let Some(db) = (unsafe { register_rollup()? }) else {
        return Ok(());
    };
    while let Some(req) = unsafe { pop_request(db, 0)? } {
        let (done, failed, newgen) = unsafe { run_request(&req)? };
        unsafe { finish_request(&req, !failed && done, if failed { 0 } else { newgen })? };
    }
    Ok(())
}
pub unsafe extern "C" fn sift_rs_col_rollup_refresh(
    index_oid: u32,
    out_n: *mut i32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            let (index, db, _, relid) =
                open_index_for_rollup(c"sift.col_rollup_refresh()", index_oid, None)?;
            let mut n = 0i32;
            while let Some(r) = pop_request(db, relid)? {
                let h = crate::leaf::pg::run(|eb| crate::leaf::pg::raw::col_pagg_hash(index, eb))?;
                let seg_gen = if (h as u32) == r.hash {
                    refresh_segment(index, r.seg_gen)?
                } else {
                    0
                };
                finish_request(&r, seg_gen != 0, seg_gen)?;
                if seg_gen != 0 {
                    n += 1;
                }
            }
            close_index_for_rollup(index, false)?;
            *out_n = n;
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_col_f1_refresh(
    index_oid: u32,
    limit: i32,
    is_done_fn: IsDoneFn,
    done_out: &mut i32,
    left_out: &mut i32,
) -> Result<(), SiftError> {
    unsafe {
        let (index, _, hash, relid) =
            open_index_for_rollup(c"sift.col_refresh()", index_oid, Some(limit))?;
        let s = read_snapshot(index, false, false)?;
        let mut gens = vec![0u64; s.nsegs.max(1) as usize];
        let mut n: c_int = 0;
        let st_res = sift_rs_col_rollup_stale_segs(
            index,
            s.pagg,
            s.segs,
            s.nsegs,
            s.minor,
            hash,
            is_done_fn,
            gens.as_mut_ptr(),
            &mut n,
        );
        crate::col::pg_prim::sift_cpg_dir_free(s.snap);
        st_res?;
        let (mut visited, mut done) = (0i32, 0i32);
        for &g in &gens[..n.max(0) as usize] {
            if done >= limit {
                break;
            }
            crate::leaf::pg::run(|eb| crate::leaf::pg::raw::reader_check_for_interrupts(eb))?;
            let seg_gen = refresh_segment(index, g)?;
            if seg_gen != 0 {
                remember_done_req(relid, seg_gen, hash)?;
                done += 1;
            }
            visited += 1;
        }
        close_index_for_rollup(index, true)?;
        *done_out = done;
        *left_out = n - visited;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_caps_entry(
    index: *mut HostRel,
    label_fn: LeafLabelFn,
    add_fn: ChoiceFn,
    ctx: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let s = read_snapshot(index, true, false)?;
        let res = sift_rs_col_caps_run(
            index, s.schema, s.pagg, s.segs, s.nsegs, s.minor, label_fn, add_fn, ctx,
        );
        crate::col::pg_prim::sift_cpg_dir_free(s.snap);
        res
    }
}
