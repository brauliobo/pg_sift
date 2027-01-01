use crate::abi::core_args::SiftCoreBArgs;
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
    pub own: *mut c_void,
    pub rs: *mut SiftRsTournament,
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
pub unsafe fn sift_tourn_stats(t: *mut CSiftTournament) -> *mut SiftTournStats {
    unsafe { &raw mut (*(*t).rs).core.st }
}
pub unsafe extern "C" fn sift_tourn_page_frontier(t: *mut CSiftTournament, capacity: u32) {
    unsafe {
        sift_tourn_note_frontier();
        pg_global::result(|| sift_rs_tourn_page_frontier(&mut *(*t).rs, capacity));
    }
}
pub unsafe extern "C" fn sift_tourn_push(
    t: *mut CSiftTournament,
    kind: u32,
    part_slot: u32,
    local_g: u32,
    part_idx: u32,
    k0: *const SiftTournBound,
    k1: *const SiftTournBound,
) -> bool {
    unsafe {
        sift_tourn_note_push();
        crate::common::pg_run(false, || {
            let tokens = sift_rs_tourn_push(
                &mut *(*t).rs,
                kind as u8,
                part_slot,
                local_g,
                part_idx,
                k0.as_ref(),
                k1.as_ref(),
                0,
            )?;
            if let Some(count) = tokens {
                sift_tourn_note_tokens(u64::from(count));
            }
            Ok(tokens.is_some())
        })
    }
}
pub unsafe extern "C" fn sift_tourn_offer(t: *mut CSiftTournament, row: *const SiftTopNWinRow) -> bool {
    crate::common::pg_run(false, || unsafe {
        let row = row.as_ref().ok_or_else(|| SiftError::invalid("sift_rs_tourn_offer: null row"))?;
        let (accepted, _, added) = sift_rs_tourn_offer(&mut *(*t).rs, row)?;
        if added {
            sift_tourn_note_add();
        }
        Ok(accepted)
    })
}
pub unsafe fn sift_tourn_theta(t: *const CSiftTournament, key0: *mut i64, null0: *mut bool) -> bool {
    unsafe {
        let (Some(key), Some(null), Some(theta)) = (key0.as_mut(), null0.as_mut(), sift_rs_tourn_theta(&*(*t).rs))
        else {
            return false;
        };
        (*key, *null) = theta;
        true
    }
}
pub unsafe fn sift_tourn_rewind(t: *mut CSiftTournament, skip: u64) {
    unsafe { pg_global::result(|| sift_rs_tourn_rewind(&mut *(*t).rs, skip)) };
}
pub unsafe extern "C" fn sift_tourn_finish(t: *mut CSiftTournament) {
    unsafe { pg_global::result(|| sift_rs_tourn_finish(&mut *(*t).rs)) };
}
pub unsafe extern "C" fn sift_tourn_next(t: *mut CSiftTournament, row: *mut SiftTopNWinRow) -> bool {
    crate::common::pg_run(false, || unsafe {
        if row.is_null() {
            return Err(SiftError::invalid("sift_rs_tourn_next: null row"));
        }
        let Some(next) = sift_rs_tourn_next(&mut *(*t).rs)? else {
            return Ok(false);
        };
        row.write(next);
        Ok(true)
    })
}
unsafe fn tourn_step_inner(t: *mut CSiftTournament, ops: *const c_void, src: *mut u8) -> Result<bool, SiftError> {
    unsafe {
        let mut tok = SiftTopNSchedTok::default();
        let mut saved_base = 0u32;
        let act = sift_rs_tourn_pop_step(&mut *(*t).rs, 0, &mut tok, &mut saved_base);
        match act {
            0 => Ok(false),
            1 => Ok(true),
            2 => {
                let mut a = SiftCoreBArgs {
                    p0: ops.cast_mut(),
                    p1: src.cast(),
                    p2: t.cast(),
                    p3: (&raw mut tok).cast(),
                    u0: 1,
                    ..SiftCoreBArgs::default()
                };
                crate::pipe::callbacks::tourn_ops_call(&mut a)?;
                sift_rs_tourn_expand_end(&mut *(*t).rs, saved_base);
                Ok(true)
            }
            _ => {
                if act == 3 {
                    let mut a = SiftCoreBArgs {
                        p0: ops.cast_mut(),
                        p1: src.cast(),
                        p2: t.cast(),
                        p3: (&raw mut tok).cast(),
                        u0: 2,
                        ..SiftCoreBArgs::default()
                    };
                    crate::pipe::callbacks::tourn_ops_call(&mut a)?;
                }
                let mut a = SiftCoreBArgs {
                    p0: ops.cast_mut(),
                    p1: src.cast(),
                    p2: t.cast(),
                    p3: (&raw mut tok).cast(),
                    u0: 3,
                    ..SiftCoreBArgs::default()
                };
                crate::pipe::callbacks::tourn_ops_call(&mut a)?;
                Ok(true)
            }
        }
    }
}
pub unsafe extern "C" fn sift_tourn_run(
    t: *mut CSiftTournament,
    ops: *const sift_abi::handles::SiftTournOps,
    src: *mut u8,
) {
    pg_run_void(|| unsafe {
        let (_, winners) = sift_rs_tourn_progress(&*(*t).rs);
        sift_tourn_note_winners(u64::from(winners));
        while tourn_step_inner(t, ops.cast(), src)? {
            let (tokens, winners) = sift_rs_tourn_progress(&*(*t).rs);
            sift_tourn_note_finish(u64::from(tokens), u64::from(winners));
        }
        let (tokens, _) = sift_rs_tourn_progress(&*(*t).rs);
        sift_tourn_note_tokens(u64::from(tokens));
        Ok(())
    });
}
