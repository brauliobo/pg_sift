use crate::store::host::{InspectRuntime, StoreCallback, StoreColumn, StoreLock};
use crate::store::space_relocation::prelude::*;
use crate::store::space_relocation::{
    CSpaceMove, CSpaceShift, SIFT_CHAIN_BELOW_DEFER, SIFT_CHAIN_BELOW_FALLBACK, SiftMaintSwitch,
    SpaceChainArg, SpaceShrinkArg, sift_maint_switch_segments,
};
use sift_pg_base::pg_leaf;
pub unsafe fn space_step_cb_dispatch(
    which: u32,
    rel: *mut sift_abi::HostRel,
    wt: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(rel, |eb| match which {
            0 => space_move_rs(rel, wt, arg.cast(), eb),
            1 => space_shift_rs(rel, wt, arg.cast(), eb),
            2 => space_shrink_rs(rel, wt, arg.cast(), eb),
            3 => space_chain_rs(wt, arg.cast(), eb),
            _ => SiftStatus::Ok,
        });
    }
}
pub(crate) struct WtPublishSwitchArgs<'a1> {
    pub(crate) chain_below: u32,
    pub(crate) chain_below_mode: u32,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) fn wt_publish_switch(
    wt: *mut c_void,
    old_gen: u64,
    fresh: &CSiftSegEntry,
    nadd: i32,
    release: *mut CSiftExtent,
    nrelease: i32,
    WtPublishSwitchArgs {
        chain_below,
        chain_below_mode,
        err,
    }: WtPublishSwitchArgs<'_>,
) -> SiftStatus {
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
    unsafe { pa.call(err) }
}
pub(crate) unsafe fn space_move_rs(
    rel: *mut sift_abi::HostRel,
    wt: *mut c_void,
    move_p: *mut CSpaceMove,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mv = &mut *move_p;
        let ops = sift_mops_of(rel);
        let (mut fresh, mut written) = (CSiftSegEntry::default(), 0u64);
        crate::try_status!(crate::guard::run_ffi(err, || {
            sift_rs_f1_store_relocate(SiftRsF1StoreRelocateArgs {
                rel,
                wt,
                entry_ptr: mv.entry,
                old_ptr: mv.release,
                n: mv.nrelease,
                limit: mv.limit,
                budget: mv.budget,
                entry_new_out: &mut fresh,
                relocate_page: mv.relocate_page,
                written_out: &mut written,
            })
        }));
        mv.written = written;
        if written == 0 {
            return SiftStatus::Ok;
        }
        mv.header = fresh.header_blk;
        if !ops.is_null() {
            let mut ra = pg_leaf!(StoreColumn; n0: 18, n1: 0, p0: ops.cast_mut(), p1: rel);
            ra.u0 = (*mv.entry).generation;
            ra.u1 = fresh.generation;
            ra.u2 = mv.recut;
            crate::try_status!(ra.call(err));
        }
        let old_gen = (*mv.entry).generation;
        crate::try_status!(wt_publish_switch(
            wt,
            old_gen,
            &fresh,
            0,
            mv.release,
            mv.nrelease,
            WtPublishSwitchArgs {
                chain_below: 0,
                chain_below_mode: 0,
                err
            }
        ));
        if !ops.is_null() {
            let mut sa = pg_leaf!(StoreColumn; n0: 18, n1: 1, p0: ops.cast_mut(), p1: rel);
            crate::try_status!(sa.call(err));
        }
        let ndocs = (*mv.entry).ndocs;
        sift_log_maint(
            rel,
            c"relocated".as_ptr(),
            GetCurrentTimestamp(),
            ndocs as i64,
            fresh.bytes as i64,
        );
        SiftStatus::Ok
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
) -> SiftStatus {
    unsafe {
        sift_log_maint(
            rel,
            what.as_ptr(),
            start,
            entry.ndocs as i64,
            fresh.bytes as i64,
        )
    };
    SiftStatus::Ok
}
pub(crate) unsafe fn space_shift_rs(
    rel: *mut sift_abi::HostRel,
    wt: *mut c_void,
    shift_p: *mut CSpaceShift,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sh = &mut *shift_p;
        let (start, mut fresh) = begin_space_step(&mut sh.written);
        crate::try_status!(crate::guard::run_ffi(err, || {
            sift_rs_f1_store_shift(
                rel,
                wt,
                sh.entry,
                sh.budget,
                &mut fresh,
                &mut sh.release,
                SiftRsF1StoreShiftArgs {
                    nrelease_out: &mut sh.nrelease,
                    written_out: &mut sh.written,
                },
            )
        }));
        if sh.written == 0 {
            return SiftStatus::Ok;
        }
        let old_gen = (*sh.entry).generation;
        crate::try_status!(wt_publish_switch(
            wt,
            old_gen,
            &fresh,
            1,
            sh.release,
            sh.nrelease,
            WtPublishSwitchArgs {
                chain_below: 0,
                chain_below_mode: 0,
                err
            }
        ));
        log_space_step(rel, c"shifted", start, &*(sh.entry), &fresh)
    }
}
pub(crate) unsafe fn space_shrink_rs(
    rel: *mut sift_abi::HostRel,
    wt: *mut c_void,
    sh_p: *mut SpaceShrinkArg,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sh = &mut *sh_p;
        let (start, mut fresh) = begin_space_step(&mut sh.written);
        crate::try_status!(crate::guard::run_ffi(err, || {
            sift_rs_f1_store_shrink(
                rel,
                wt,
                &*sh.entry,
                sh.keep,
                sh.budget,
                &mut fresh,
                SiftRsF1StoreShrinkArgs {
                    release_out: &mut sh.release,
                    nrelease_out: &mut sh.nrelease,
                    written_out: &mut sh.written,
                },
            )
        }));
        if sh.written == 0 {
            return SiftStatus::Ok;
        }
        let mut tp = pg_leaf!(InspectRuntime; n0: 6, i0: 5);
        tp.read();
        let old_gen = (*sh.entry).generation;
        crate::try_status!(wt_publish_switch(
            wt,
            old_gen,
            &fresh,
            1,
            sh.release,
            sh.nrelease,
            WtPublishSwitchArgs {
                chain_below: sh.keep,
                chain_below_mode: SIFT_CHAIN_BELOW_FALLBACK,
                err
            }
        ));
        tp.i0 = 6;
        tp.read();
        log_space_step(rel, c"shrunk", start, &*(sh.entry), &fresh)
    }
}
pub(crate) unsafe fn space_chain_rs(
    wt: *mut c_void,
    sc_p: *mut SpaceChainArg,
    err: &mut SiftErrBuf,
) -> SiftStatus {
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
        pa.call(err)
    }
}
pub(crate) fn run_step_pg_op(
    rel: *mut sift_abi::HostRel,
    step_id: u32,
    arg: *mut c_void,
    done_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = pg_leaf!(StoreCallback; p1: arg, p0: rel, n1: step_id, n0: 13);
        let st = a.call(err);
        if st.is_ok() {
            *done_out = a.b0;
        }
        st
    }
}
#[derive(Debug)]
pub struct F1sRunMoveStepRsArgs {
    pub rel: *mut sift_abi::HostRel,
    pub entry: *const CSiftSegEntry,
    pub release: *mut CSiftExtent,
    pub nrelease: i32,
    pub limit: u32,
    pub budget: u64,
    pub relocate_page: *const c_void,
    pub done_out: *mut bool,
    pub written_out: *mut u64,
    pub header_out: *mut u32,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn f1s_run_move_step_rs(
    F1sRunMoveStepRsArgs {
        rel,
        entry,
        release,
        nrelease,
        limit,
        budget,
        relocate_page,
        done_out,
        written_out,
        header_out,
        err,
    }: F1sRunMoveStepRsArgs,
) -> SiftStatus {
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
    let st = run_step_pg_op(rel, 0, ptr::from_mut(&mut m).cast(), done_out, err);
    if st.is_ok() {
        unsafe {
            *written_out = m.written;
            *header_out = m.header;
        }
    }
    st
}
fn run_step_with_written(
    rel: *mut sift_abi::HostRel,
    step_id: u32,
    arg: *mut c_void,
    written: &u64,
    done_out: &mut bool,
    written_out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(run_step_pg_op(rel, step_id, arg, done_out, err));
    *written_out = *written;
    SiftStatus::Ok
}
pub unsafe fn f1s_run_shift_step_rs(
    rel: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    budget: u64,
    done_out: &mut bool,
    written_out: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut sh = CSpaceShift {
        entry,
        budget,
        release: ptr::null_mut(),
        nrelease: 0,
        written: 0,
    };
    let st = run_step_pg_op(rel, 1, ptr::from_mut(&mut sh).cast(), done_out, err);
    if st.is_ok() {
        unsafe { *written_out = sh.written };
    }
    st
}
pub unsafe fn f1s_run_shrink_step_rs(
    rel: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    keep: u32,
    budget: u64,
    done_out: &mut bool,
    written_out: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut sh = SpaceShrinkArg {
            entry,
            keep,
            budget,
            release: ptr::null_mut(),
            nrelease: 0,
            written: 0,
        };
        let wp = ptr::from_ref(&sh.written);
        run_step_with_written(
            rel,
            2,
            ptr::from_mut(&mut sh).cast(),
            &*(wp),
            done_out,
            &mut *(written_out),
            err,
        )
    }
}
pub unsafe fn f1s_run_chain_step_rs(
    rel: *mut sift_abi::HostRel,
    keep: u32,
    done_out: &mut bool,
    deferred_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut sc = SpaceChainArg {
        keep,
        deferred: false,
    };
    let st = run_step_pg_op(rel, 3, ptr::from_mut(&mut sc).cast(), done_out, err);
    if st.is_ok() {
        unsafe { *deferred_out = sc.deferred };
    }
    st
}
pub fn f1s_test_space_error_rs(old_hdr: u32, new_hdr: u32, err: &mut SiftErrBuf) -> SiftStatus {
    let mut qa = pg_leaf!(InspectRuntime; n0: 12);
    unsafe { qa.read() };
    if qa.b1 {
        let msg = format!(
            "sift test: error after open buffer relocation publication (header {old_hdr} to {new_hdr})"
        );
        return raise_ereport(PG_ELEVEL_ERROR, 0, &msg, None, None, err);
    }
    SiftStatus::Ok
}
