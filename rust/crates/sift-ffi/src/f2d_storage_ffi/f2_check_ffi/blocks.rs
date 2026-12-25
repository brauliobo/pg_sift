//! Format 2 block ownership check (replaces `src/host_pg/f2_check_pg_blocks.c`).

use core::ffi::{CStr, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::core_io_ops::sift_f2_block_label;
use crate::f2d_storage_ffi::{check_eb, corrupt_err, err_from_buf};
use crate::guard::run_ffi;
use crate::r3_core_ffi::memtrack::sift_mem_trim_os;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::prims::{
    sift_f2s3_chk_blocks_fsm_prep_try, sift_f2s3_chk_blocks_lock_try, sift_f2s3_chk_blocks_notice,
    sift_f2s3_chk_blocks_unlock, sift_f2s3_chk_test_bump,
};

struct BlocksLockGuard {
    rel: *mut c_void,
    held: bool,
}

impl Drop for BlocksLockGuard {
    fn drop(&mut self) {
        // SAFETY: releases maint lock and optional ShareLock acquired by `lock_try`.
        unsafe { sift_f2s3_chk_blocks_unlock(self.rel, self.held) };
    }
}

struct WalkCollect {
    high_water: u32,
    seq: i64,
    claims: Vec<(i64, i64, i64, i32)>,
    oob: Option<(i32, u32, u32)>,
}

unsafe extern "C" fn block_claim_collect_cb(
    ctx: *mut c_void,
    kind: u32,
    _gen: u64,
    start: u32,
    nblocks: u32,
) {
    let kind = kind as i32;
    let w = unsafe { &mut *ctx.cast::<WalkCollect>() };
    if u64::from(start) + u64::from(nblocks) > u64::from(w.high_water) {
        if w.oob.is_none() {
            w.oob = Some((kind, start, nblocks));
        }
        return;
    }
    let seq = w.seq;
    w.seq += 1;
    w.claims.push((
        i64::from(start),
        seq,
        i64::from(start) + i64::from(nblocks),
        kind,
    ));
}

fn block_label(kind: i32) -> &'static str {
    let ptr = sift_f2_block_label(kind as u32);
    if ptr.is_null() {
        return "block";
    }
    // SAFETY: static valid C string.
    unsafe { CStr::from_ptr(ptr) }.to_str().unwrap_or("block")
}

unsafe fn check_blocks_impl(rel: *mut c_void) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut held = false;
    let mut skip: c_int = 0;
    // SAFETY: `sift_f2s3_chk_blocks_lock_try` uses `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2s3_chk_blocks_lock_try(rel, &mut held, &mut skip, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if skip != 0 {
        let why = match skip {
            1 => c"the server is a standby, whose replay writes the relation",
            2 => c"another session is writing the relation",
            _ => c"maintenance is running on the relation",
        };
        // SAFETY: valid static C strings.
        unsafe {
            sift_f2s3_chk_blocks_notice(rel, c"the owners of its blocks".as_ptr(), why.as_ptr());
        }
        return Ok(());
    }
    let _lock = BlocksLockGuard { rel, held };

    let mut readonly = false;
    let mut leaks = false;
    let mut complete = false;
    let mut high_water = 0u32;
    // SAFETY: `sift_f2s3_chk_blocks_fsm_prep_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2s3_chk_blocks_fsm_prep_try(
            rel,
            &mut readonly,
            &mut leaks,
            &mut complete,
            &mut high_water,
            &mut eb,
        )
    };
    check_eb(st, &eb)?;
    if readonly {
        // SAFETY: valid static C strings.
        unsafe {
            sift_f2s3_chk_blocks_notice(
                rel,
                c"the blocks that nothing names".as_ptr(),
                c"the transaction is read-only".as_ptr(),
            );
        }
    } else if !leaks {
        // SAFETY: valid static C strings.
        unsafe {
            sift_f2s3_chk_blocks_notice(
                rel,
                c"the blocks that nothing names".as_ptr(),
                c"the orphan sweep is still pending".as_ptr(),
            );
        }
    }

    let mut wc = WalkCollect {
        high_water,
        seq: 0,
        claims: Vec::new(),
        oob: None,
    };
    let meta = crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::read_meta_inner(rel)?;
    let mut walk = crate::f2_fsm_manifest_ffi::f2_rt_walk::CSiftF2BlockWalk::new(
        rel,
        meta,
        block_claim_collect_cb,
        (&raw mut wc).cast(),
    );
    walk.strict = true;
    walk.walk_free = true;
    walk.emit_pool = true;
    let _ = unsafe { crate::f2_fsm_manifest_ffi::f2_rt_walk::walk_blocks_inner(&mut walk)? };
    if let Some((kind, start, nblocks)) = wc.oob {
        return Err(corrupt_err(format!(
            "A {} at block {start} holds {nblocks} blocks and the index was allocated only up to block {high_water}.",
            block_label(kind),
        )));
    }
    // SAFETY: bumps test counter under SIFT_TESTING.
    unsafe { sift_f2s3_chk_test_bump(4, 1) };
    wc.claims.sort_unstable_by_key(|x| (x.0, x.1));

    let mut end = 0i64;
    let mut first = -1i64;
    let mut missing = 0i64;
    let mut prev_kind = 0i32;
    for (start, _seq, seg_end, kind) in wc.claims {
        if start < end {
            return Err(corrupt_err(format!(
                "Block {start} is named twice: as a {} and as a {}.",
                block_label(prev_kind),
                block_label(kind),
            )));
        }
        if start > end && first < 0 {
            first = end;
        }
        missing += start - end;
        end = seg_end;
        prev_kind = kind;
    }
    let hw = i64::from(high_water);
    if end < hw && first < 0 {
        first = end;
    }
    missing += hw - end;
    if complete && missing > 0 {
        return Err(corrupt_err(format!(
            "{missing} blocks below the high-water mark are named by no part, list, chain or free list, the first is block {first}.",
        )));
    }
    sift_mem_trim_os();
    Ok(())
}

/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_check_blocks(rel: *mut c_void) {
    // SAFETY: `pg_rs_call` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call(rel, |eb| run_ffi(eb, || check_blocks_impl(rel)));
    }
}
