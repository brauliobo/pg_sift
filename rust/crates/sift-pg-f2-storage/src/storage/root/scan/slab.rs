use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::l0::gbuf::pin_cache::sift_r3_gbuf_single_row;
use crate::f2::storage::l0::ops::slab::append::{
    SiftR3L0SlabReadFullArgs, sift_r3_l0_slab_read_full,
};
use crate::f2::storage::l0::ops::slab_flush::sift_r3_l0_slab_flush_at;
use crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_flush;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::l0::rowbuf::CRowBuf;
use crate::f2::storage::l0::rowbuf::buf_granule::{
    sift_r3_rowbuf_copy_row, sift_r3_rowbuf_new_named, sift_rowbuf_free,
};
use crate::f2::storage::l0::rowbuf::cluster_run::{
    SiftR3RowbufClusterExArgs, sift_r3_rowbuf_cluster_ex,
};
use crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;
use crate::f2::storage::root::scan::locate::CSiftF2Loc;
use crate::guard::run_ffi;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
unsafe fn slab_env(
    store: *const sift_pg_table::types::CSiftF2Store,
) -> Result<(*const c_void, *mut sift_abi::HostSnap, bool), SiftError> {
    let (mut spec_out, mut snapshot_out, mut recovery_out) =
        (ptr::null_mut(), ptr::null_mut(), false);
    unsafe {
        host_result!(f2e_slab_info(
            store.cast_mut(),
            &mut spec_out,
            &mut snapshot_out,
            &mut recovery_out
        ))
    }?;
    Ok((spec_out, snapshot_out, recovery_out))
}
unsafe fn copy_rowbuf_filtered(
    rb: *const CRowBuf,
    spec: *const c_void,
    snap: *mut sift_abi::HostSnap,
) -> Result<*mut CRowBuf, SiftError> {
    unsafe {
        let copy = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), output, eb)
        })?;
        let nr = (*rb).n.max(0);
        let mut keep = if !snap.is_null() && nr > 0 {
            let mut k = vec![0u8; nr as usize];
            if let Err(e) = sift_pg_base::host_result!(f2e_slab_visible(
                snap,
                (*rb).xmin,
                (*rb).cmin,
                k.as_mut_ptr(),
                nr
            )) {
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
            if let Err(e) = sift_r3_rowbuf_copy_row(
                copy,
                rb,
                r,
                *(*rb).xmin.add(ru),
                *(*rb).cmin.add(ru),
                *(*rb).subxid.add(ru),
            ) {
                sift_rowbuf_free(copy);
                return Err(e);
            }
        }
        keep.clear();
        Ok(copy)
    }
}
pub(crate) struct SlabReadRsArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) store: *const sift_pg_table::types::CSiftF2Store,
    pub(crate) part_id: u64,
    pub(crate) head: u32,
    pub(crate) limit: c_int,
    pub(crate) tid: u64,
    pub(crate) rb_out: &'a0 mut *mut c_void,
    pub(crate) nrows_out: &'a1 mut c_int,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(super) unsafe fn slab_read_rs(
    SlabReadRsArgs {
        rel,
        store,
        part_id,
        head,
        limit,
        tid,
        rb_out,
        nrows_out,
        err,
    }: SlabReadRsArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let (spec, snap, in_rec) = slab_env(store)?;
            let mut rb = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), output, eb)
            })?;
            let mut ok_rd = false;
            let read_res = sift_pg_base::guard::call_host(|__err| {
                sift_r3_l0_slab_read_full(
                    rel,
                    part_id,
                    head,
                    rb.cast(),
                    spec.cast(),
                    snap,
                    SiftR3L0SlabReadFullArgs {
                        tid,
                        want_cols: ptr::null(),
                        pages: ptr::null_mut(),
                        npages: ptr::null_mut(),
                        out: &mut ok_rd,
                        err: __err,
                    },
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
                return Err(SiftError::new(sift_host::SiftErrorKind::HostSqlState {
                    sqlstate: sift_col_am::am_orch::make_sqlstate(b'4', b'0', b'0', b'0', b'1')
                        as u32,
                    msg: format!(
                        "the micro-slab of partition {part_id} changed while the statement read it"
                    ),
                    detail: String::new(),
                    hint: "Run the statement again.".to_owned(),
                }));
            }
            *rb_out = rb.cast();
            *nrows_out = nr;
            Ok(())
        })
    }
}
pub(crate) struct SlabBuildPartRsArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) store: *const sift_pg_table::types::CSiftF2Store,
    pub(crate) part_id: u64,
    pub(crate) rb_in: *mut c_void,
    pub(crate) copy_first: bool,
    pub(crate) d_out: *mut CSiftPartDesc,
    pub(crate) part_out: *mut *mut CSiftPart,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(super) unsafe fn slab_build_part_rs(
    SlabBuildPartRsArgs {
        rel,
        store,
        part_id,
        rb_in,
        copy_first,
        d_out,
        part_out,
        err,
    }: SlabBuildPartRsArgs<'_>,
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
                let (mut cross, mut moved) = (false, false);
                sift_r3_rowbuf_cluster_ex(SiftR3RowbufClusterExArgs {
                    rb: use_rb,
                    spec: spec.cast(),
                    tier: 0,
                    gate: ptr::null_mut(),
                    orig_kinds: ptr::null(),
                    allow_morton: true,
                    cross_out: &mut cross,
                    moved_out: &mut moved,
                })?;
                let part_out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    f2e_slab_part(
                        rel,
                        spec.cast_mut(),
                        use_rb.cast(),
                        d_out.cast(),
                        part_id as u32,
                        output,
                        eb,
                    )
                })?;
                part = part_out;
            }
            if !part_out.is_null() {
                if part.is_null() {
                    return Err(SiftError::new(sift_host::SiftErrorKind::HostSqlState {
                        sqlstate: sift_col_am::am_orch::make_sqlstate(b'4', b'0', b'0', b'0', b'1')
                            as u32,
                        msg: format!("the micro-slab of partition {} is gone", part_id as u32),
                        detail: String::new(),
                        hint: "Run the statement again.".to_owned(),
                    }));
                }
                *part_out = part;
            }
            Ok(())
        })
    }
}
pub(super) unsafe fn slab_locate_rs(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    tid: u64,
    loc_out: *mut c_void,
    found_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (spec, snap, _) = slab_env(store)?;
        let rb = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_rowbuf_new_named(spec.cast(), c"sift rowbuf".as_ptr(), output, eb)
        })?;
        let res = (|| {
            sift_pg_base::guard::host_out(false, |output, eb| {
                sift_r3_l0_slab_read_full(
                    rel,
                    (*e).part_id,
                    l0_head,
                    rb.cast(),
                    spec.cast(),
                    snap,
                    SiftR3L0SlabReadFullArgs {
                        tid,
                        want_cols: ptr::null(),
                        pages: ptr::null_mut(),
                        npages: ptr::null_mut(),
                        out: output,
                        err: eb,
                    },
                )
            })?;
            let (nr, mut r) = ((*rb).n, 0);
            while r < nr && *(*rb).tid.add(r as usize) != tid {
                r += 1;
            }
            if r < nr {
                let mut gb = ptr::null_mut();
                sift_r3_gbuf_single_row(rel, e.cast(), l0_head, rb, r, &mut gb)?;
                let loc = &mut *loc_out.cast::<CSiftF2Loc>();
                *loc = FromZeros::new_zeroed();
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
    }
}
pub(super) unsafe fn slab_hydrated_rs(
    rel: *mut HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
    match_fn: *const c_void,
    arg: *mut c_void,
    flush_stage: bool,
    snap_out: &mut *const CSiftPlanSnapshot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            if flush_stage && sift_stage_has_pending(rel) {
                sift_r3_stage_flush(rel)?;
            }
            let plan_out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                f2e_slab_plan(rel, mcxt, match_fn.cast_mut(), arg, output, eb)
            })?;
            *snap_out = plan_out.cast();
            Ok(())
        })
    }
}
pub(super) unsafe fn slab_flush_part_rs(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    e: *const CSiftPartitionEntry,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let (spec, _, _) = slab_env(store)?;
            sift_r3_l0_slab_flush_at(
                rel,
                (*e).part_id,
                (*e).key_lo.as_ptr(),
                spec.cast(),
                INVALID_BLOCK_NUMBER,
                ok_out,
            )
        })
    }
}
unsafe extern "C" {
    fn f2e_slab_plan(
        rel: *mut HostRel,
        cx: *mut sift_abi::HostMemCtx,
        matches: *mut c_void,
        arg: *mut c_void,
        plan: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_slab_part(
        rel: *mut HostRel,
        spec: *mut c_void,
        buffer: *mut c_void,
        desc: *mut c_void,
        part_id: u32,
        part: *mut *mut sift_pg_col::host::types::CSiftPart,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_slab_visible(
        snap: *mut sift_abi::HostSnap,
        xmin: *const u32,
        cmin: *const u32,
        visible: *mut u8,
        rows: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn f2e_slab_info(
        store: *mut sift_pg_table::types::CSiftF2Store,
        spec: *mut *mut c_void,
        snapshot: *mut *mut sift_abi::HostSnap,
        recovery: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
