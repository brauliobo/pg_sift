//! Thin `F2rCall` opcode wrappers for `f2_check_ffi` PG leaf primitives.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::granule::{CChunk, CFsstChunk, CGranuleView};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartSpec};
use crate::f2::storage::meta::key_enc::SiftKeyValC;
use crate::f2::storage::root::check::{CDynStats, CKllSec};
use crate::f2::storage::root::host::F2rCall;

pub(crate) unsafe fn sift_f2s3_chk_test_bump(tag: c_int, delta: c_int) {
    let mut c = F2rCall::new();
    c.i[0] = i64::from(tag);
    c.i[1] = i64::from(delta);
    unsafe { c.jt_void(1) };
}

pub unsafe fn sift_f2s3_chk_mcxt_create_try(
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = name.cast_mut().cast();
    let st = unsafe { c.jt(2, err) };
    unsafe { *out = c.p[1] };
    st
}

pub(crate) unsafe fn sift_f2s3_chk_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    unsafe { crate::f2::storage::build::metadata_hooks::sift_f2d_mcxt_switch(cx.cast()).cast() }
}

pub(crate) unsafe fn sift_f2s3_chk_part_open_try(
    rel: *mut c_void,
    d: *const CSiftPartDesc,
    part_id: u32,
    out: *mut *mut CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut p = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::part::base::format_exports::sift_r3_part_open_desc(
            rel,
            d.cast(),
            part_id,
            &mut p,
            err,
        )
    };
    unsafe { *out = p.cast() };
    st
}

pub(crate) unsafe fn sift_f2s3_chk_store_info_try(
    rel: *mut c_void,
    spec_out: *mut *const CSiftPartSpec,
    read_wide_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    let st = unsafe { c.jt(5, err) };
    if !spec_out.is_null() {
        unsafe { *spec_out = c.p[1].cast() };
    }
    if !read_wide_out.is_null() {
        unsafe { *read_wide_out = c.p[2] };
    }
    st
}

pub(crate) unsafe fn read_open_granule_inner(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    gd: *mut CGranuleDesc,
    v: *mut CGranuleView,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut raw = ptr::null_mut();
        crate::guard::host_try(|eb| {
            crate::f2::storage::granule::part::read_exports::sift_r3_part_read_granule_cols(
                rel,
                part.cast(),
                g,
                want,
                gd,
                &mut raw,
                eb,
            )
        })?;
        crate::guard::host_try(|eb| {
            crate::f2::storage::granule::core::sift_rs_granule_open_part(
                rel,
                part.cast(),
                raw.cast(),
                (*gd).data_len,
                gd,
                v,
                eb,
            )
        })
    }
}

pub(crate) unsafe fn sift_f2s3_chk_read_gran_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    want: *const bool,
    gd: *mut CGranuleDesc,
    v: *mut CGranuleView,
    tids_out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::guard::host_try(|eb| {
                crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try(eb)
            })?;
            read_open_granule_inner(rel, part, g, want, gd, v)?;
            let nr = usize::from((*gd).nrows);
            let tids: *mut u64 = crate::f2::storage::common::pg_alloc_cur(
                nr.max(1) * core::mem::size_of::<u64>(),
                false,
            )?
            .cast();
            crate::guard::host_try(|eb| {
                crate::f2::storage::granule::core::sift_rs_granule_tids_head(
                    v,
                    c_int::from((*gd).nrows),
                    tids,
                    eb,
                )
            })?;
            *tids_out = tids;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_f2s3_chk_gran_ints_try(
    v: *const CGranuleView,
    col: c_int,
    nrows: c_int,
    ints_out: *mut *mut i64,
    nulls_out: *mut *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let n = nrows.max(0) as usize;
            let ints: *mut i64 =
                crate::f2::storage::common::pg_alloc_cur(n * core::mem::size_of::<i64>(), false)?
                    .cast();
            let nulls: *mut bool = crate::f2::storage::common::pg_alloc_cur(n, false)?.cast();
            crate::guard::host_try(|eb| {
                crate::f2::storage::granule::core::sift_rs_granule_ints(v, col, ints, nulls, eb)
            })?;
            *ints_out = ints;
            *nulls_out = nulls;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_f2s3_chk_chunk_open_try(
    v: *const CGranuleView,
    idx: c_int,
    ck: *mut CChunk,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::granule::dec::exports::sift_r3_chunk_open(v.cast(), idx, ck.cast(), err)
    }
}

pub(crate) unsafe fn sift_f2s3_chk_chunk_decode_try(
    ck: *const CChunk,
    vclass: c_int,
    i_out: *mut *mut i64,
    f_out: *mut *mut f64,
    len_out: *mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2::storage::granule::dec::exports;
    unsafe {
        crate::guard::run_ffi(err, || {
            let nn = (*ck).nnonnull;
            let pad = (nn.max(0) as usize) + 8;
            if vclass == 1 {
                let p: *mut i64 = crate::f2::storage::common::pg_alloc_cur(
                    pad * core::mem::size_of::<i64>(),
                    false,
                )?
                .cast();
                crate::guard::host_try(|eb| exports::sift_r3_chunk_ints(ck.cast(), 0, nn, p, eb))?;
                *i_out = p;
            } else if vclass == 2 {
                let p: *mut f64 = crate::f2::storage::common::pg_alloc_cur(
                    pad * core::mem::size_of::<f64>(),
                    false,
                )?
                .cast();
                crate::guard::host_try(|eb| exports::sift_r3_chunk_f8(ck.cast(), 0, nn, p, eb))?;
                *f_out = p;
            } else if vclass == 3 {
                let cnt = (nn.max(1)) as usize;
                let ps: *mut *const c_char = crate::f2::storage::common::pg_alloc_cur(
                    cnt * core::mem::size_of::<*const c_char>(),
                    false,
                )?
                .cast();
                let ls: *mut u32 = crate::f2::storage::common::pg_alloc_cur(
                    cnt * core::mem::size_of::<u32>(),
                    false,
                )?
                .cast();
                crate::guard::host_try(|eb| {
                    exports::sift_r3_chunk_strs_own(ck.cast(), 0, nn, ps, ls, ptr::null_mut(), eb)
                })?;
                *len_out = ls;
            }
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_f2s3_chk_fsst_open_try(
    ck: *const CChunk,
    f: *mut CFsstChunk,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    let st =
        unsafe { crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_open(ck, f, &mut ok, err) };
    unsafe { *ok_out = ok };
    if st == SiftStatus::Ok && ok {
        let nn = unsafe { (*ck).nnonnull as u32 };
        return unsafe {
            crate::f2::storage::granule::fsst::sift_rs_fsst_chunk_offsets(f, nn, err)
        };
    }
    st
}

pub(crate) unsafe fn sift_f2s3_chk_array_layout_try(
    v: *const CGranuleView,
    col: c_int,
    l: *mut CSiftArrayLayout,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    unsafe {
        crate::f2::storage::granule::vec::layout::sift_r3_granule_array_layout_valid(
            v.cast(),
            col,
            l.cast(),
            ptr::null_mut(),
            &mut ok,
            err,
        )
    }
}

pub(crate) unsafe fn sift_f2s3_chk_visit_wide_try(
    rel: *mut c_void,
    read_wide_fn: *mut c_void,
    v: *const CGranuleView,
    col: c_int,
    nrows: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = read_wide_fn;
    c.p[2] = v.cast_mut().cast();
    c.i[0] = i64::from(col);
    c.i[1] = i64::from(nrows);
    unsafe { c.jt(12, err) }
}

pub(crate) unsafe fn sift_f2s3_chk_key_val_try(
    v: *const CGranuleView,
    col: c_int,
    kind: c_int,
    row: u16,
    kv_out: *mut SiftKeyValC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        ptr::write_bytes(kv_out, 0, 1);
        let kv = &mut *kv_out;
        if kind == SIFT_CELL_INT as i32 {
            crate::f2::storage::granule::core::sift_rs_granule_point_ints(
                v,
                col,
                &row,
                1,
                &mut kv.i,
                &mut kv.isnull,
                err,
            )
        } else if kind == SIFT_CELL_F8 as i32 {
            crate::f2::storage::granule::core::sift_rs_granule_point_f8(
                v,
                col,
                &row,
                1,
                &mut kv.f,
                &mut kv.isnull,
                err,
            )
        } else {
            let mut p: *const c_char = ptr::null();
            let mut valid = false;
            let st = crate::f2::storage::granule::codes::sift_rs_granule_point_str(
                v,
                col,
                row,
                &mut p,
                &mut kv.len,
                &mut valid,
                err,
            );
            kv.isnull = !valid;
            kv.p = p.cast();
            st
        }
    }
}

pub(crate) unsafe fn sift_f2s3_chk_part_aux_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    verify_dicts: bool,
    dir_out: *mut *const CGranuleDesc,
    dict_n_out: *mut *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2::storage::granule::part::read_exports;
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut dir = ptr::null_mut();
            if (*part).hdr.ngranules > 0 {
                crate::guard::host_try(|eb| {
                    read_exports::sift_r3_part_granule_dir(rel, part.cast(), &mut dir, eb)
                })?;
            }
            let mut dn = ptr::null_mut();
            crate::guard::host_try(|eb| {
                read_exports::sift_r3_part_dict_strings(rel, part.cast(), &mut dn, eb)
            })?;
            if verify_dicts {
                crate::guard::host_try(|eb| {
                    read_exports::sift_r3_part_dicts_verify(rel, part.cast(), eb)
                })?;
            }
            *dir_out = dir.cast();
            *dict_n_out = dn.cast();
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_f2s3_chk_kll_load_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    sec: *mut CKllSec,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::host::sift_rs_f2_kll_load(rel, part.cast(), sec.cast(), ok_out, err) }
}

pub(crate) unsafe fn sift_f2s3_chk_row_pack_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    nrows: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::host::row_pack_check_rs(rel, part.cast(), nrows)
        })
    }
}

pub(crate) unsafe fn sift_f2s3_chk_dyn_stats_try(
    buf: *const c_char,
    len: u64,
    st_out: *mut CDynStats,
    ok_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2::storage::codec::shred_dyn::{
        sift_rs_dyn_deserialize, sift_rs_dyn_part_drop, sift_rs_dyn_part_stats,
    };
    unsafe {
        *ok_out = false;
        let dp = sift_rs_dyn_deserialize(buf.cast(), len);
        if !dp.is_null() {
            let st = sift_rs_dyn_part_stats(dp);
            ptr::copy_nonoverlapping((&raw const st).cast::<CDynStats>(), st_out, 1);
            sift_rs_dyn_part_drop(dp);
            *ok_out = true;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2s3_chk_par_env(
    rel: *mut c_void,
    max_workers: *mut c_int,
    can_par: *mut bool,
    limit_out: *mut u32,
) {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    unsafe {
        c.jt_void(18);
        *max_workers = c.i[0] as c_int;
        *can_par = c.b[0];
        *limit_out = c.u[0] as u32;
    }
}

pub(crate) unsafe fn sift_f2s3_chk_par_run_try(
    rel: *mut c_void,
    units: *const c_void,
    nunits: u32,
    unit_sz: usize,
    nworkers: c_int,
    counts_out: *mut c_void,
    ran_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = units.cast_mut();
    c.u[0] = u64::from(nunits);
    c.u[1] = unit_sz as u64;
    c.i[0] = i64::from(nworkers);
    c.p[2] = counts_out;
    let st = unsafe { c.jt(19, err) };
    unsafe { *ran_out = c.b[0] };
    st
}

pub(crate) unsafe fn sift_f2s3_chk_heap_open_try(
    index: *mut c_void,
    heap_out: *mut *mut c_void,
    snap_out: *mut *mut c_void,
    cap_out: *mut i64,
    moves_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    let st = unsafe { c.jt(20, err) };
    unsafe {
        *heap_out = c.p[1];
        *snap_out = c.p[2];
        *cap_out = c.i[0];
        *moves_out = c.p[3];
    }
    st
}

pub(crate) unsafe fn sift_f2s3_chk_heap_close(
    heap: *mut c_void,
    snap: *mut c_void,
    moves: *mut c_void,
) {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = snap;
    c.p[2] = moves;
    unsafe { c.jt_void(21) };
}

pub(crate) unsafe fn sift_f2s3_chk_index_scan_try(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    tracker: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    c.p[2] = snap;
    c.p[3] = tracker;
    unsafe { c.jt(22, err) }
}

pub(crate) unsafe fn sift_f2s3_chk_heap_range_scan_try(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    tracker: *mut c_void,
    moves: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    c.p[2] = snap;
    c.p[3] = tracker;
    c.p[4] = moves;
    unsafe { c.jt(23, err) }
}

pub(crate) unsafe fn sift_f2s3_chk_blocks_lock_try(
    rel: *mut c_void,
    held_out: *mut bool,
    skip_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    let st = unsafe { c.jt(24, err) };
    unsafe {
        *held_out = c.b[0];
        *skip_out = c.i[0] as c_int;
    }
    st
}

pub(crate) unsafe fn sift_f2s3_chk_blocks_unlock(rel: *mut c_void, held: bool) {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.b[0] = held;
    unsafe { c.jt_void(25) };
}

pub(crate) unsafe fn sift_f2s3_chk_blocks_notice(
    rel: *mut c_void,
    what: *const c_char,
    why: *const c_char,
) {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.p[1] = what.cast_mut().cast();
    c.p[2] = why.cast_mut().cast();
    unsafe { c.jt_void(26) };
}

pub(crate) unsafe fn sift_f2s3_chk_blocks_fsm_prep_try(
    rel: *mut c_void,
    ro_out: *mut bool,
    leaks_out: *mut bool,
    complete_out: *mut bool,
    hw_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2::manifest::fsm_rt_release::meta_pool_drain_inner;
    use crate::f2::manifest::fsm_rt_sweep::{
        sift_fsm_names_all_extents, sift_fsm_sweep_due, sweep_orphans_inner,
    };
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut c = F2rCall::new();
            c.jt_void(27);
            let ro = c.b[0];
            let xid_unass = c.b[1];
            let mut leaks = false;
            if !ro {
                meta_pool_drain_inner(rel)?;
                if !xid_unass && sift_fsm_sweep_due(rel) {
                    let _ = sweep_orphans_inner(rel)?;
                }
                leaks = !sift_fsm_sweep_due(rel);
            }
            let m = crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?;
            *ro_out = ro;
            *leaks_out = leaks;
            *complete_out = leaks && sift_fsm_names_all_extents(rel);
            *hw_out = m.high_water;
            Ok(())
        })
    }
}
