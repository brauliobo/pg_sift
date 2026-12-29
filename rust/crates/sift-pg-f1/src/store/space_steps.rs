use crate::store::host::{InspectRuntime, StoreCallback, StoreColumn, StoreLock};
use crate::store::space_relocation::prelude::*;
use crate::store::space_relocation::{
    CSpaceMove, CSpaceShift, SIFT_CHAIN_BELOW_DEFER, SIFT_CHAIN_BELOW_FALLBACK, SiftMaintSwitch,
    SpaceChainArg, SpaceShrinkArg, sift_maint_switch_segments,
};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;
pub unsafe fn space_step_cb_dispatch(
    which: u32,
    rel: *mut sift_abi::HostRel,
    wt: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_result(rel, || match which {
            0 => space_move_rs(rel, wt, arg.cast()),
            1 => space_shift_rs(rel, wt, arg.cast()),
            2 => space_shrink_rs(rel, wt, arg.cast()),
            3 => space_chain_rs(wt, arg.cast()),
            _ => Ok(()),
        });
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn wt_publish_switch(
    wt: *mut c_void,
    old_gen: u64,
    fresh: &CSiftSegEntry,
    nadd: i32,
    release: *mut CSiftExtent,
    nrelease: i32,
    chain_below: u32,
    chain_below_mode: u32,
) -> Result<(), SiftError> {
    let mut sw = SiftMaintSwitch::one(&old_gen, fresh);
    let chg = CSiftDirChange {
        fn_cb: Some(sift_maint_switch_segments),
        arg: ptr::from_mut(&mut sw).cast(),
        nadd,
        release,
        nrelease,
        chain_below,
        chain_below_mode,
        extra: INVALID_BUFFER,
        ..CSiftDirChange::default()
    };
    let mut pa = pg_leaf!(StoreLock; n0: 10, p0: wt, p1: ptr::from_ref(&chg).cast_mut());
    unsafe { pa.try_call() }
}
pub(crate) unsafe fn space_move_rs(
    rel: *mut sift_abi::HostRel,
    wt: *mut c_void,
    move_p: *mut CSpaceMove,
) -> Result<(), SiftError> {
    unsafe {
        let mv = &mut *move_p;
        let ops = sift_mops_of(rel);
        let (mut fresh, mut written) = (CSiftSegEntry::default(), 0u64);
        sift_rs_f1_store_relocate(
            rel,
            wt,
            mv.entry,
            mv.release,
            mv.nrelease,
            mv.limit,
            mv.budget,
            &mut fresh,
            mv.relocate_page,
            &mut written,
        )?;
        mv.written = written;
        if written == 0 {
            return Ok(());
        }
        mv.header = fresh.header_blk;
        if !ops.is_null() {
            let mut ra = pg_leaf!(StoreColumn; n0: 18, n1: 0, p0: ops.cast_mut(), p1: rel);
            ra.u0 = (*mv.entry).generation;
            ra.u1 = fresh.generation;
            ra.u2 = mv.recut;
            ra.try_call()?;
        }
        let old_gen = (*mv.entry).generation;
        wt_publish_switch(wt, old_gen, &fresh, 0, mv.release, mv.nrelease, 0, 0)?;
        if !ops.is_null() {
            pg_leaf!(StoreColumn; n0: 18, n1: 1, p0: ops.cast_mut(), p1: rel).try_run()?;
        }
        log_space_step(rel, c"relocated", GetCurrentTimestamp(), &*mv.entry, &fresh);
        Ok(())
    }
}
fn begin_space_step(written: &mut u64) -> (i64, CSiftSegEntry) {
    *written = 0;
    (unsafe { GetCurrentTimestamp() }, CSiftSegEntry::default())
}
unsafe fn log_space_step(
    rel: *mut sift_abi::HostRel,
    what: &CStr,
    start: i64,
    entry: &CSiftSegEntry,
    fresh: &CSiftSegEntry,
) {
    unsafe {
        sift_log_maint(
            rel,
            what.as_ptr(),
            start,
            entry.ndocs as i64,
            fresh.bytes as i64,
        );
    }
}
pub(crate) unsafe fn space_shift_rs(
    rel: *mut sift_abi::HostRel,
    wt: *mut c_void,
    shift_p: *mut CSpaceShift,
) -> Result<(), SiftError> {
    unsafe {
        let sh = &mut *shift_p;
        let (start, mut fresh) = begin_space_step(&mut sh.written);
        sift_rs_f1_store_shift(
            rel,
            wt,
            sh.entry,
            sh.budget,
            &mut fresh,
            &mut sh.release,
            &mut sh.nrelease,
            &mut sh.written,
        )?;
        if sh.written == 0 {
            return Ok(());
        }
        wt_publish_switch(
            wt,
            (*sh.entry).generation,
            &fresh,
            1,
            sh.release,
            sh.nrelease,
            0,
            0,
        )?;
        log_space_step(rel, c"shifted", start, &*sh.entry, &fresh);
        Ok(())
    }
}
pub(crate) unsafe fn space_shrink_rs(
    rel: *mut sift_abi::HostRel,
    wt: *mut c_void,
    sh_p: *mut SpaceShrinkArg,
) -> Result<(), SiftError> {
    unsafe {
        let sh = &mut *sh_p;
        let (start, mut fresh) = begin_space_step(&mut sh.written);
        sift_rs_f1_store_shrink(
            rel,
            wt,
            &*sh.entry,
            sh.keep,
            sh.budget,
            &mut fresh,
            &mut sh.release,
            &mut sh.nrelease,
            &mut sh.written,
        )?;
        if sh.written == 0 {
            return Ok(());
        }
        let mut tp = pg_leaf!(InspectRuntime; n0: 6, i0: 5);
        tp.read();
        wt_publish_switch(
            wt,
            (*sh.entry).generation,
            &fresh,
            1,
            sh.release,
            sh.nrelease,
            sh.keep,
            SIFT_CHAIN_BELOW_FALLBACK,
        )?;
        tp.i0 = 6;
        tp.read();
        log_space_step(rel, c"shrunk", start, &*sh.entry, &fresh);
        Ok(())
    }
}
pub(crate) unsafe fn space_chain_rs(
    wt: *mut c_void,
    sc_p: *mut SpaceChainArg,
) -> Result<(), SiftError> {
    unsafe {
        let sc = &mut *sc_p;
        sc.deferred = false;
        let chg = CSiftDirChange {
            chain_below: sc.keep,
            chain_below_mode: SIFT_CHAIN_BELOW_DEFER,
            chain_deferred: &mut sc.deferred,
            extra: INVALID_BUFFER,
            ..CSiftDirChange::default()
        };
        let mut pa = pg_leaf!(StoreLock; n0: 10, p0: wt, p1: ptr::from_ref(&chg).cast_mut());
        pa.try_call()
    }
}
pub(crate) fn run_step_pg_op(
    rel: *mut sift_abi::HostRel,
    step_id: u32,
    arg: *mut c_void,
) -> Result<bool, SiftError> {
    let r = unsafe { pg_leaf!(StoreCallback; p1: arg, p0: rel, n1: step_id, n0: 13).try_run()? };
    Ok(r.b0)
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn f1s_run_move_step_rs(
    rel: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    release: *mut CSiftExtent,
    nrelease: i32,
    limit: u32,
    budget: u64,
    relocate_page: *const c_void,
) -> Result<(bool, u64, u32), SiftError> {
    let mut m = CSpaceMove {
        entry,
        release,
        nrelease,
        limit,
        budget,
        written: 0,
        header: 0,
        _pad: 0,
        relocate_page,
        recut: 0,
    };
    let done = run_step_pg_op(rel, 0, ptr::from_mut(&mut m).cast())?;
    Ok((done, m.written, m.header))
}
pub unsafe fn f1s_run_shift_step_rs(
    rel: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    budget: u64,
) -> Result<(bool, u64), SiftError> {
    let mut sh = CSpaceShift {
        entry,
        budget,
        release: ptr::null_mut(),
        nrelease: 0,
        written: 0,
    };
    let done = run_step_pg_op(rel, 1, ptr::from_mut(&mut sh).cast())?;
    Ok((done, sh.written))
}
pub unsafe fn f1s_run_shrink_step_rs(
    rel: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    keep: u32,
    budget: u64,
) -> Result<(bool, u64), SiftError> {
    let mut sh = SpaceShrinkArg {
        entry,
        keep,
        budget,
        release: ptr::null_mut(),
        nrelease: 0,
        written: 0,
    };
    let done = run_step_pg_op(rel, 2, ptr::from_mut(&mut sh).cast())?;
    Ok((done, sh.written))
}
pub unsafe fn f1s_run_chain_step_rs(
    rel: *mut sift_abi::HostRel,
    keep: u32,
) -> Result<(bool, bool), SiftError> {
    let mut sc = SpaceChainArg {
        keep,
        deferred: false,
    };
    let done = run_step_pg_op(rel, 3, ptr::from_mut(&mut sc).cast())?;
    Ok((done, sc.deferred))
}
pub fn f1s_test_space_error_rs(old_hdr: u32, new_hdr: u32) -> Result<(), SiftError> {
    let mut qa = pg_leaf!(InspectRuntime; n0: 12);
    unsafe { qa.read() };
    if qa.b1 {
        let msg = format!(
            "sift test: error after open buffer relocation publication (header {old_hdr} to {new_hdr})"
        );
        return sift_pg_base::host_result!(raise_ereport(PG_ELEVEL_ERROR, 0, &msg, None, None));
    }
    Ok(())
}
