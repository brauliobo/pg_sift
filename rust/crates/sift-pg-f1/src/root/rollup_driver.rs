use crate::leaf::rollup_callbacks::{
    begin_refresh, finish_refresh, finish_request, open_index_for_rollup, pop_request, read_snapshot,
    refresh_segment_op, register_rollup, remember_done_req, run_request, with_refresh_snapshot,
};
use crate::root::c_logic_exports::RollupReqC;
use crate::root::rollup_orch::{sift_rs_col_caps_run, sift_rs_col_rollup_stale_segs};
use core::ffi::{CStr, c_char, c_void};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
fn refresh_segment(index: &HostRel, rgen: u64) -> Result<u64, SiftError> {
    with_refresh_snapshot(index, |s| {
        s.dir
            .columns()
            .iter()
            .find(|seg| seg.seg_gen == rgen && seg.kind == SIFT_SEG_IMMUTABLE)
            .map_or(Ok(0), |seg| refresh_segment_op(index, s, seg))
    })
}
#[unsafe(no_mangle)]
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
            let mut seg_gen = 0;
            let rcx = sift_pg_base::pg::context(rcx.cast());
            if let Some((index, start, name)) = begin_refresh(r.index, r.hash, rcx)? {
                *name_slot = name.as_ptr().cast_const();
                seg_gen = refresh_segment(&index, r.seg_gen)?;
                if seg_gen != 0 {
                    finish_refresh(&index, start)?;
                }
            }
            let ok = seg_gen != 0;
            crate::leaf::pg::run(|eb| crate::leaf::pg::raw::commit_transaction_command(eb))?;
            *gen_out = seg_gen;
            *ok_out = ok;
            Ok(())
        })
    }
}
pub fn sift_rs_col_rollup_worker_main() -> Result<(), SiftError> {
    let Some(db) = register_rollup()? else {
        return Ok(());
    };
    while let Some(req) = pop_request(db, 0)? {
        let (done, failed, newgen) = run_request(&req)?;
        finish_request(&req, !failed && done, if failed { 0 } else { newgen })?;
    }
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_rollup_refresh(
    index_oid: u32,
    out_n: *mut i32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(eb, || {
            let (index, db, _, relid) = open_index_for_rollup(c"sift.col_rollup_refresh()", index_oid, None)?;
            let mut n = 0i32;
            while let Some(r) = pop_request(db, relid)? {
                let h = crate::root::relation_access::relops_pagg_hash_rs(&index)?;
                let seg_gen = if h == r.hash { refresh_segment(&index, r.seg_gen)? } else { 0 };
                finish_request(&r, seg_gen != 0, seg_gen)?;
                if seg_gen != 0 {
                    n += 1;
                }
            }
            drop(index);
            *out_n = n;
            Ok(())
        })
    }
}
pub(crate) fn sift_rs_col_f1_refresh(index_oid: u32, limit: i32) -> Result<(i32, i32), SiftError> {
    unsafe {
        let (index, _, hash, relid) = open_index_for_rollup(c"sift.col_refresh()", index_oid, Some(limit))?;
        let s = read_snapshot(&index, false)?;
        let gens = sift_rs_col_rollup_stale_segs(&index, s.pagg, s.dir.columns(), s.minor, hash)?;
        drop(s);
        let n = gens.len() as i32;
        let (mut visited, mut done) = (0i32, 0i32);
        for &g in &gens {
            if done >= limit {
                break;
            }
            crate::leaf::pg::reader_check_for_interrupts()?;
            let seg_gen = refresh_segment(&index, g)?;
            if seg_gen != 0 {
                remember_done_req(relid, seg_gen, hash)?;
                done += 1;
            }
            visited += 1;
        }
        sift_pg_base::pg::pg_try_call(|| crate::build::pg::choices_par::sift_col_choices_say(&index))?;
        Ok((done, n - visited))
    }
}
pub fn sift_rs_col_caps_entry(index: &HostRel, mut add_fn: impl FnMut(&CStr, &CStr)) -> Result<(), SiftError> {
    unsafe {
        let s = read_snapshot(index, true)?;
        let schema = crate::abi::F1SchemaView::from_ref(s.schema);
        sift_rs_col_caps_run(index, schema, s.pagg, s.dir.columns(), s.minor, &mut add_fn)
    }
}
