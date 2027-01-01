use crate::abi::pg_leaves::c_try;
use crate::abi::win_topn::CSiftTournOps;
use crate::c::sift_host_free;
use crate::common::{alloc_owned_wrapper, pg_run_void};
use crate::host::{
    sift_rs_tourn_create, sift_rs_tourn_drop, sift_rs_tourn_expand_end, sift_rs_tourn_finish, sift_rs_tourn_next,
    sift_rs_tourn_offer, sift_rs_tourn_page_frontier, sift_rs_tourn_pop_step, sift_rs_tourn_progress,
    sift_rs_tourn_push, sift_rs_tourn_rewind, sift_rs_tourn_theta,
};
use crate::pg::externs::sift_rs_owned_drop;
use crate::shared::plan::order_tournament::SiftRsTournament;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_planner::tourn_sched::{SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournSpec, SiftTournStats};
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTournament {
    own: *mut c_void,
    rs: ptr::NonNull<SiftRsTournament>,
}
unsafe extern "C" {
    fn sift_tourn_note_frontier();
    fn sift_tourn_note_push();
    fn sift_tourn_note_tokens(count: u64);
    fn sift_tourn_note_add();
    fn sift_tourn_note_winners(count: u64);
    fn sift_tourn_note_finish(tokens: u64, winners: u64);
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_create(
    cxt: *mut sift_abi::HostMemCtx,
    spec: *const SiftTournSpec,
    max_bytes: u64,
) -> *mut CSiftTournament {
    crate::common::pg_run(ptr::null_mut(), || unsafe {
        let spec = spec.as_ref().ok_or_else(|| SiftError::invalid("sift_rs_tourn_create: null spec"))?;
        let rs = Box::into_raw(sift_rs_tourn_create(spec, max_bytes)?);
        alloc_owned_wrapper::<CSiftTournament, SiftRsTournament>(cxt, rs, sift_rs_tourn_drop)
    })
}
pub unsafe extern "C" fn sift_tourn_free(t: *mut CSiftTournament) {
    if t.is_null() {
        return;
    }
    unsafe {
        sift_rs_owned_drop((*t).own.cast());
        sift_host_free(t);
    }
}
pub unsafe fn sift_tourn_stats(t: &CSiftTournament) -> *mut SiftTournStats {
    unsafe { &raw mut (*t.rs.as_ptr()).core.st }
}
pub unsafe extern "C" fn sift_tourn_page_frontier(t: &CSiftTournament, capacity: u32) {
    unsafe {
        sift_tourn_note_frontier();
        pg_global::result(|| sift_rs_tourn_page_frontier(&mut *t.rs.as_ptr(), capacity));
    }
}
pub unsafe extern "C" fn sift_tourn_push(
    t: &CSiftTournament,
    kind: u32,
    part_slot: u32,
    local_g: u32,
    part_idx: u32,
    k0: Option<&SiftTournBound>,
    k1: Option<&SiftTournBound>,
) -> bool {
    unsafe {
        sift_tourn_note_push();
        crate::common::pg_run(false, || {
            let tokens = sift_rs_tourn_push(&mut *t.rs.as_ptr(), kind as u8, part_slot, local_g, part_idx, k0, k1, 0)?;
            if let Some(count) = tokens {
                sift_tourn_note_tokens(u64::from(count));
            }
            Ok(tokens.is_some())
        })
    }
}
pub unsafe extern "C" fn sift_tourn_offer(t: &CSiftTournament, row: *const SiftTopNWinRow) -> bool {
    crate::common::pg_run(false, || unsafe {
        let row = row.as_ref().ok_or_else(|| SiftError::invalid("sift_rs_tourn_offer: null row"))?;
        let (accepted, _, added) = sift_rs_tourn_offer(&mut *t.rs.as_ptr(), row)?;
        if added {
            sift_tourn_note_add();
        }
        Ok(accepted)
    })
}
pub unsafe fn sift_tourn_theta(t: &CSiftTournament, key0: *mut i64, null0: *mut bool) -> bool {
    unsafe {
        let (Some(key), Some(null), Some(theta)) = (key0.as_mut(), null0.as_mut(), sift_rs_tourn_theta(t.rs.as_ref()))
        else {
            return false;
        };
        (*key, *null) = theta;
        true
    }
}
pub unsafe fn sift_tourn_rewind(t: &CSiftTournament, skip: u64) {
    unsafe { pg_global::result(|| sift_rs_tourn_rewind(&mut *t.rs.as_ptr(), skip)) };
}
pub unsafe extern "C" fn sift_tourn_finish(t: &CSiftTournament) {
    unsafe { pg_global::result(|| sift_rs_tourn_finish(&mut *t.rs.as_ptr())) };
}
pub unsafe extern "C" fn sift_tourn_next(t: &CSiftTournament, row: *mut SiftTopNWinRow) -> bool {
    crate::common::pg_run(false, || unsafe {
        if row.is_null() {
            return Err(SiftError::invalid("sift_rs_tourn_next: null row"));
        }
        let Some(next) = sift_rs_tourn_next(&mut *t.rs.as_ptr())? else {
            return Ok(false);
        };
        row.write(next);
        Ok(true)
    })
}
unsafe fn tourn_step_inner(t: &CSiftTournament, ops: &CSiftTournOps, src: *mut u8) -> Result<bool, SiftError> {
    unsafe {
        let mut tok = SiftTopNSchedTok {
            best_val: 0,
            best_tie: 0,
            part_slot: 0,
            local_g: 0,
            part_idx: 0,
            kind: 0,
            null_prio: 0,
            tie_prio: 0,
            pad: 0,
        };
        let mut saved_base = 0u32;
        let act = sift_rs_tourn_pop_step(&mut *t.rs.as_ptr(), 0, &mut tok, &mut saved_base);
        let call = |callback: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>| {
            if let Some(f) = callback {
                c_try(|| f(src.cast(), ptr::from_ref(t).cast_mut().cast(), ptr::from_ref(&tok).cast()))?;
            }
            Ok::<_, SiftError>(())
        };
        match act {
            0 => return Ok(false),
            1 => (),
            2 => {
                call(ops.expand)?;
                sift_rs_tourn_expand_end(&mut *t.rs.as_ptr(), saved_base);
            }
            _ => {
                if act == 3 {
                    call(ops.frontier_next)?;
                }
                call(ops.scan)?;
            }
        }
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_tourn_run(t: &CSiftTournament, ops: &CSiftTournOps, src: *mut u8) {
    pg_run_void(|| unsafe {
        let (_, winners) = sift_rs_tourn_progress(t.rs.as_ref());
        sift_tourn_note_winners(u64::from(winners));
        while tourn_step_inner(t, ops, src)? {
            let (tokens, winners) = sift_rs_tourn_progress(t.rs.as_ref());
            sift_tourn_note_finish(u64::from(tokens), u64::from(winners));
        }
        let (tokens, _) = sift_rs_tourn_progress(t.rs.as_ref());
        sift_tourn_note_tokens(u64::from(tokens));
        Ok(())
    });
}
