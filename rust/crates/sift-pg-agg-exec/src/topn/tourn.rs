use crate::abi::core_args::SiftCoreBArgs;
use crate::c::sift_host_free;
use crate::common::{alloc_owned_wrapper, pg_run_void};
use crate::host::{
    sift_rs_tourn_create, sift_rs_tourn_drop, sift_rs_tourn_expand_end, sift_rs_tourn_finish,
    sift_rs_tourn_next, sift_rs_tourn_offer, sift_rs_tourn_page_frontier, sift_rs_tourn_pop_step,
    sift_rs_tourn_progress, sift_rs_tourn_push, sift_rs_tourn_rewind, sift_rs_tourn_stats,
    sift_rs_tourn_theta,
};
use crate::pg::externs::sift_rs_owned_drop;
use crate::shared::plan::order_tournament::SiftRsTournament;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_pg_core::sys::runtime::shm_morsel::CMorselQueue;
use sift_pg_core::sys::runtime::shm_morsel::{sift_morsel_theta_load, sift_morsel_theta_raise};
use sift_planner::tourn_sched::{
    SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournSpec, SiftTournStats,
};
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTournament {
    pub own: *mut c_void,
    pub rs: *mut SiftRsTournament,
    pub queue: *mut CMorselQueue,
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
    cxt: *mut c_void,
    spec: *const SiftTournSpec,
    max_bytes: u64,
    queue: *mut CMorselQueue,
) -> *mut CSiftTournament {
    let mut out = ptr::null_mut();
    pg_run_void(|| unsafe {
        let mut rs = ptr::null_mut();
        let mut inner_eb = sift_abi::SiftErrBuf::default();
        let st = sift_rs_tourn_create(spec, max_bytes, &mut rs, &mut inner_eb);
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &inner_eb));
        }
        let t =
            alloc_owned_wrapper::<CSiftTournament, SiftRsTournament>(cxt, rs, sift_rs_tourn_drop)?;
        (*t).queue = queue;
        out = t;
        Ok(())
    });
    out
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_free(t: *mut CSiftTournament) {
    if t.is_null() {
        return;
    }
    unsafe {
        sift_rs_owned_drop((*t).own);
        sift_host_free(t);
    }
}
pub unsafe fn sift_tourn_stats(t: *mut CSiftTournament) -> *mut SiftTournStats {
    unsafe { sift_rs_tourn_stats((*t).rs) }
}
pub unsafe extern "C" fn sift_tourn_page_frontier(t: *mut CSiftTournament, capacity: u32) {
    unsafe {
        sift_tourn_note_frontier();
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_tourn_page_frontier((*t).rs, capacity)
        });
    }
}
#[unsafe(no_mangle)]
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
        let shared = if (*t).queue.is_null() {
            0
        } else {
            sift_morsel_theta_load((*t).queue)
        };
        let mut accepted = false;
        let mut tokens = 0u32;
        sift_tourn_note_push();
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_tourn_push(
                (*t).rs,
                kind as u8,
                part_slot,
                local_g,
                part_idx,
                k0,
                k1,
                shared,
                &mut accepted,
                &mut tokens,
            )
        });
        if accepted {
            sift_tourn_note_tokens(u64::from(tokens));
        }
        accepted
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_offer(
    t: *mut CSiftTournament,
    row: *const SiftTopNWinRow,
) -> bool {
    let mut accepted = false;
    let mut pub_theta = 0u64;
    let mut win_added = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_tourn_offer((*t).rs, row, &mut accepted, &mut pub_theta, &mut win_added)
        });
    }
    if win_added {
        unsafe { sift_tourn_note_add() };
    }
    unsafe {
        if pub_theta != 0 && !(*t).queue.is_null() {
            sift_morsel_theta_raise((*t).queue, pub_theta);
        }
    }
    accepted
}
pub unsafe fn sift_tourn_theta(
    t: *const CSiftTournament,
    key0: *mut i64,
    null0: *mut bool,
) -> bool {
    unsafe { sift_rs_tourn_theta((*t).rs, key0, null0) }
}
pub unsafe fn sift_tourn_rewind(t: *mut CSiftTournament, skip: u64) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_tourn_rewind((*t).rs, skip))
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_finish(t: *mut CSiftTournament) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || sift_rs_tourn_finish((*t).rs))
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_next(
    t: *mut CSiftTournament,
    row: *mut SiftTopNWinRow,
) -> bool {
    let mut has_row = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_tourn_next((*t).rs, row, &mut has_row)
        });
    }
    has_row
}
unsafe fn tourn_step_inner(
    t: *mut CSiftTournament,
    ops: *const c_void,
    src: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let shared = if (*t).queue.is_null() {
            0
        } else {
            sift_morsel_theta_load((*t).queue)
        };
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
        let act = sift_rs_tourn_pop_step((*t).rs, shared, &mut tok, &mut saved_base);
        match act {
            0 => Ok(false),
            1 => Ok(true),
            2 => {
                let mut a = SiftCoreBArgs {
                    p0: ops.cast_mut(),
                    p1: src,
                    p2: t.cast::<c_void>(),
                    p3: (&raw mut tok).cast::<c_void>(),
                    u0: 1,
                    ..SiftCoreBArgs::default()
                };
                crate::pipe::callbacks::tourn_ops_call(&mut a)?;
                sift_rs_tourn_expand_end((*t).rs, saved_base);
                Ok(true)
            }
            _ => {
                if act == 3 {
                    let mut a = SiftCoreBArgs {
                        p0: ops.cast_mut(),
                        p1: src,
                        p2: t.cast::<c_void>(),
                        p3: (&raw mut tok).cast::<c_void>(),
                        u0: 2,
                        ..SiftCoreBArgs::default()
                    };
                    crate::pipe::callbacks::tourn_ops_call(&mut a)?;
                }
                let mut a = SiftCoreBArgs {
                    p0: ops.cast_mut(),
                    p1: src,
                    p2: t.cast::<c_void>(),
                    p3: (&raw mut tok).cast::<c_void>(),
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
    ops: *const c_void,
    src: *mut c_void,
) {
    pg_run_void(|| unsafe {
        let mut tokens = 0u32;
        let mut winners = 0u32;
        sift_rs_tourn_progress((*t).rs, &mut tokens, &mut winners);
        sift_tourn_note_winners(u64::from(winners));
        while tourn_step_inner(t, ops, src)? {
            sift_rs_tourn_progress((*t).rs, &mut tokens, &mut winners);
            sift_tourn_note_finish(u64::from(tokens), u64::from(winners));
        }
        sift_rs_tourn_progress((*t).rs, &mut tokens, &mut winners);
        sift_tourn_note_tokens(u64::from(tokens));
        Ok(())
    });
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_exec_topn_tourn: sift_pg_base::FnTable<3> = sift_pg_base::FnTable([
    sift_tourn_page_frontier as *const ::core::ffi::c_void,
    sift_tourn_push as *const ::core::ffi::c_void,
    sift_tourn_run as *const ::core::ffi::c_void,
]);
