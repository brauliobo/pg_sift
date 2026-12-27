//! Rust-owned slab-view read/build/locate/flush orchestration

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::l0::gbuf::pin_cache::sift_r3_gbuf_single_row;
use crate::f2::storage::l0::ops::slab::append::sift_r3_l0_slab_read_full;
use crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_at;
use crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_flush;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::l0::rowbuf::CRowBuf;
use crate::f2::storage::l0::rowbuf::buf_granule::{
    sift_r3_rowbuf_copy_row, sift_r3_rowbuf_new_named, sift_rowbuf_free,
};
use crate::f2::storage::l0::rowbuf::cluster_run::sift_r3_rowbuf_cluster_ex;
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;

use crate::f2::storage::root::scan::locate::CSiftF2Loc;
use crate::guard::{host_try, run_ffi};

unsafe fn slab_env(store: *const c_void) -> Result<(*const c_void, *mut c_void, bool), SiftError> {
    let mut spec_out = ptr::null_mut();
    let mut snapshot_out = ptr::null_mut();
    let mut recovery_out = false;
    unsafe {
        host_try(|eb| {
            f2e_slab_info(
                store.cast_mut(),
                &mut spec_out,
                &mut snapshot_out,
                &mut recovery_out,
                eb,
            )
        })
    }?;
    Ok((spec_out, snapshot_out, recovery_out))
}

unsafe fn copy_rowbuf_filtered(
    rb: *const CRowBuf,
    spec: *const c_void,
    snap: *mut c_void,
) -> Result<*mut CRowBuf, SiftError> {
    unsafe {
        let mut copy = ptr::null_mut();
        host_try(|eb| {
            sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut copy, eb)
        })?;
        let nr = (*rb).n.max(0);
        let mut keep = if !snap.is_null() && nr > 0 {
            let mut k = vec![0u8; nr as usize];

            if let Err(e) = host_try(|eb| {
                f2e_slab_visible(snap, (*rb).xmin, (*rb).cmin, k.as_mut_ptr(), nr, eb)
            }) {
                sift_rowbuf_free(copy);
                return Err(e);
            }
            k
        } else {
            Vec::new()
        };
        for r in 0..nr {
            if !keep.is_empty() && keep[r as usize] == 0 {
                continue;
            }
            let ru = r as usize;
            if let Err(e) = host_try(|eb| {
                sift_r3_rowbuf_copy_row(
                    copy,
                    rb,
                    r,
                    *(*rb).xmin.add(ru),
                    *(*rb).cmin.add(ru),
                    *(*rb).subxid.add(ru),
                    eb,
                )
            }) {
                sift_rowbuf_free(copy);
                return Err(e);
            }
        }
        keep.clear();
        Ok(copy)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn slab_read_rs(
    rel: *mut HostRel,
    store: *const c_void,
    part_id: u64,
    head: u32,
    limit: c_int,
    tid: u64,
    rb_out: *mut *mut c_void,
    nrows_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let (spec, snap, in_rec) = slab_env(store)?;
            let mut rb = ptr::null_mut();
            host_try(|eb| {
                sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb, eb)
            })?;
            let mut ok_rd = false;
            let read_res = host_try(|eb| {
                sift_r3_l0_slab_read_full(
                    rel,
                    part_id,
                    head,
                    rb.cast(),
                    spec,
                    snap,
                    tid,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut ok_rd,
                    eb,
                )
            });
            if let Err(e) = read_res {
                sift_rowbuf_free(rb);
                return Err(e);
            }
            if tid == 0 && in_rec {
                match copy_rowbuf_filtered(rb, spec, snap) {
                    Ok(seen) => {
                        sift_rowbuf_free(rb);
                        rb = seen;
                    }
                    Err(e) => {
                        sift_rowbuf_free(rb);
                        return Err(e);
                    }
                }
            }
            let nr = (*rb).n;
            if limit >= 0 && nr != limit {
                sift_rowbuf_free(rb);
                return Err(SiftError::HostSqlState {
                    sqlstate: sift_col_am::am_orch::make_sqlstate(b'4', b'0', b'0', b'0', b'1')
                        as u32,
                    msg: format!(
                        "the micro-slab of partition {part_id} changed while the statement read it"
                    ),
                    detail: String::new(),
                    hint: "Run the statement again.".to_owned(),
                });
            }
            *rb_out = rb.cast();
            *nrows_out = nr;
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn slab_build_part_rs(
    rel: *mut HostRel,
    store: *const c_void,
    part_id: u64,
    rb_in: *mut c_void,
    copy_first: bool,
    d_out: *mut CSiftPartDesc,
    part_out: *mut *mut CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let (spec, _, _) = slab_env(store)?;
            let use_rb: *mut CRowBuf = if copy_first {
                copy_rowbuf_filtered(rb_in.cast(), spec, ptr::null_mut())?
            } else {
                rb_in.cast()
            };
            let mut part: *mut CSiftPart = ptr::null_mut();
            if (*use_rb).n > 0 {
                let _ = sift_rowbuf_sort(use_rb.cast(), spec.cast());
                let mut cross = false;
                let mut moved = false;
                host_try(|eb| {
                    sift_r3_rowbuf_cluster_ex(
                        use_rb,
                        spec.cast(),
                        0,
                        ptr::null_mut(),
                        ptr::null(),
                        true,
                        &mut cross,
                        &mut moved,
                        eb,
                    )
                })?;
                let mut part_out = ptr::null_mut();
                host_try(|eb| {
                    f2e_slab_part(
                        rel,
                        spec.cast_mut(),
                        use_rb.cast(),
                        d_out.cast(),
                        part_id as u32,
                        &mut part_out,
                        eb,
                    )
                })?;
                part = part_out.cast();
            }
            if !part_out.is_null() {
                if part.is_null() {
                    return Err(SiftError::HostSqlState {
                        sqlstate: sift_col_am::am_orch::make_sqlstate(b'4', b'0', b'0', b'0', b'1')
                            as u32,
                        msg: format!("the micro-slab of partition {} is gone", part_id as u32),
                        detail: String::new(),
                        hint: "Run the statement again.".to_owned(),
                    });
                }
                *part_out = part;
            }
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn slab_locate_rs(
    rel: *mut HostRel,
    store: *const c_void,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    tid: u64,
    loc_out: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let (spec, snap, _) = slab_env(store)?;
            let mut rb = ptr::null_mut();
            host_try(|eb| {
                sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), &mut rb, eb)
            })?;
            let res = (|| {
                let mut ok_rd = false;
                host_try(|eb| {
                    sift_r3_l0_slab_read_full(
                        rel,
                        (*e).part_id,
                        l0_head,
                        rb.cast(),
                        spec,
                        snap,
                        tid,
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut ok_rd,
                        eb,
                    )
                })?;
                let nr = (*rb).n;
                let mut r = 0;
                while r < nr && *(*rb).tid.add(r as usize) != tid {
                    r += 1;
                }
                if r < nr {
                    let mut gb = ptr::null_mut();
                    sift_r3_gbuf_single_row(rel, e.cast(), l0_head, rb, r, &mut gb)?;
                    let loc = &mut *loc_out.cast::<CSiftF2Loc>();
                    *loc = core::mem::zeroed();
                    loc.entry = *e;
                    loc.gb = gb;
                    *found_out = true;
                } else {
                    *found_out = false;
                }
                Ok(())
            })();
            sift_rowbuf_free(rb);
            res
        })
    }
}

pub(super) unsafe fn slab_hydrated_rs(
    rel: *mut HostRel,
    mcxt: *mut c_void,
    match_fn: *const c_void,
    arg: *mut c_void,
    flush_stage: bool,
    snap_out: *mut *const CSiftPlanSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            if flush_stage && sift_stage_has_pending(rel) {
                host_try(|eb| sift_r3_stage_flush(rel, eb))?;
            }
            let mut plan_out = ptr::null_mut();
            host_try(|eb| f2e_slab_plan(rel, mcxt, match_fn.cast_mut(), arg, &mut plan_out, eb))?;
            *snap_out = plan_out.cast();
            Ok(())
        })
    }
}

pub(super) unsafe fn slab_flush_part_rs(
    rel: *mut HostRel,
    store: *const c_void,
    e: *const CSiftPartitionEntry,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let (spec, _, _) = slab_env(store)?;
            host_try(|eb| {
                sift_r3_l0_slab_flush_at(
                    rel,
                    (*e).part_id,
                    (*e).key_lo.as_ptr(),
                    spec,
                    INVALID_BLOCK_NUMBER,
                    ok_out,
                    eb,
                )
            })
        })
    }
}

unsafe extern "C" {
    fn f2e_slab_plan(
        rel: *mut sift_abi::HostRel,
        cx: *mut c_void,
        matches: *mut c_void,
        arg: *mut c_void,
        plan: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_slab_part(
        rel: *mut sift_abi::HostRel,
        spec: *mut c_void,
        buffer: *mut c_void,
        desc: *mut c_void,
        part_id: u32,
        part: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_slab_visible(
        snap: *mut c_void,
        xmin: *const u32,
        cmin: *const u32,
        visible: *mut u8,
        rows: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2e_slab_info(
        store: *mut c_void,
        spec: *mut *mut c_void,
        snapshot: *mut *mut c_void,
        recovery: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
