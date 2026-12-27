//! Direct Rust replacements for ping-pong and duplicate C hooks formerly in
//! `f2_storage_pg_{prune,compact,root}.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::{CColPred, CExtent};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::part::prune::CF2KeySet;

#[inline]
pub unsafe fn sift_f2d_pred_sets_new(n: c_int) -> *mut c_void {
    unsafe {
        let cx = crate::f2::storage::abi::base::sift_f2d_current_mcxt();
        crate::host::sift_f2_pred_sets_new(cx, n).cast()
    }
}
#[inline]
pub unsafe fn sift_f2d_key_plan_try(
    f: *const c_void,
    cols: *const c_void,
    preds: *const CColPred,
    npreds: c_int,
    keys: *mut CF2KeySet,
    plan: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::part::marks::sift_f2_key_plan(
            f,
            cols.cast(),
            preds,
            npreds,
            keys,
            plan,
        );
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_f2d_part_tail_read_try(
    index: *mut HostRel,
    e: *const c_void,
    tv_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::l0::del_ops::sift_r3_del_part_tail_read_try(
            index,
            e.cast(),
            tv_out.cast(),
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_router_wants_part(router: *const c_void, pgen: u64) -> bool {
    unsafe { crate::f2::storage::cube::scope::sift_scope_router_wants_part(router.cast(), pgen) }
}
#[inline]
pub unsafe fn sift_f2d_router_part_ngranules(router: *const c_void, pgen: u64) -> u64 {
    unsafe {
        u64::from(
            crate::f2::storage::cube::scope::sift_scope_router_part_ngranules(router.cast(), pgen),
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_router_filter_spans(
    router: *const c_void,
    pgen: u64,
    items: *mut [u32; 2],
    nspans: c_int,
) -> c_int {
    unsafe {
        crate::f2::storage::cube::scope::sift_scope_router_filter_spans(
            router.cast(),
            pgen,
            items,
            nspans,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_router_wants(router: *const c_void, pgen: u64, g: u32) -> bool {
    unsafe { crate::f2::storage::cube::scope::sift_scope_router_wants(router.cast(), pgen, g) }
}
#[inline]
pub unsafe fn sift_f2d_prune_leaves(tests: *const c_void, ntests: c_int, leaves: *mut bool) {
    unsafe { crate::host::sift_f2_prune_leaves(tests.cast(), ntests, leaves) };
}
pub use crate::f2::storage::part::pin_scan::sift_rs_f2_pin_daymask as sift_f2d_pin_daymask_try;
pub use crate::f2::storage::part::pin_scan::sift_rs_f2_pin_exc as sift_f2d_pin_exc_try;
#[inline]
pub unsafe fn sift_f2d_pin_zones_try(
    index: *mut HostRel,
    pin: *mut c_void,
    leaf: c_int,
    out_ptr: *mut *mut CZone,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut out_c = ptr::null();
        let st = sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::part::pin_scan::sift_rs_f2_pin_zones(index, pin, leaf, &mut out_c)
        });
        *out_ptr = out_c.cast_mut().cast();
        st
    }
}
#[inline]
pub unsafe fn sift_f2d_skip_open_try(
    index: *mut HostRel,
    part: *const c_void,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = ptr::null_mut();
    let st = unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::part::skip_probe::sift_rs_skip_open(index, part, &mut r)
        })
    };
    unsafe { *out_ptr = r.cast() };
    st
}
#[inline]
pub unsafe fn sift_f2d_skip_query_try(
    skip: *mut c_void,
    col_def: *const c_void,
    pred: *const CColPred,
    part_dict: *const c_void,
    pset: *mut c_void,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut q = ptr::null_mut();
    let st = unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::part::skip_probe::sift_rs_skip_query(
                skip.cast(),
                col_def,
                pred,
                part_dict.cast(),
                pset,
                &mut q,
            )
        })
    };
    unsafe { *out_ptr = q.cast() };
    st
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub unsafe fn sift_f2d_skip_probe_kind_try(
    index: *mut HostRel,
    part: *const c_void,
    skip: *mut c_void,
    sq: *mut c_void,
    g: u32,
    no_nulls: bool,
    kind_out: *mut c_int,
    out_res: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::part::skip_probe::sift_rs_skip_probe_kind(
                index,
                part,
                skip.cast(),
                sq.cast(),
                g,
                no_nulls,
                kind_out,
                out_res,
            )
        })
    }
}
#[inline]
pub unsafe fn sift_f2d_daymask_overlaps(dm: *const c_void, g: u32, lo: i64, hi: i64) -> bool {
    unsafe { crate::f2::storage::meta::daymask::sift_daymask_overlaps(dm.cast(), g, lo, hi) }
}
#[inline]
pub unsafe fn sift_f2d_lazy_granule_load_try(
    rel: *mut HostRel,
    lg: *mut c_void,
    chunks: *const c_int,
    nc: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut bytes = 0u64;
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::granule::part::sift_r3_lazy_granule_load(
                rel,
                lg.cast(),
                chunks,
                nc,
                &mut bytes,
            )
        })
    }
}
#[inline]
pub fn sift_f2d_part_dict_max(nn: u32) -> u32 {
    crate::f2::storage::granule::enc_str::dict::sift_part_dict_max(u64::from(nn))
}
pub use crate::f2::storage::part::base::format_abi::sift_r3_pf_meta_minor_try as sift_f2d_meta_resolve_minor_try;
#[inline]
pub unsafe fn sift_f2d_rowbuf_to_col_in(
    rb: *mut c_void,
    cols_buf: *mut u8,
    spec: *const c_void,
    out_cols: &mut *const u8,
) {
    let r = unsafe {
        crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_rows(
            rb.cast(),
            cols_buf.cast(),
            spec.cast(),
        )
    };
    *out_cols = r.cols.cast();
}
#[inline]
pub unsafe fn sift_f2d_granule_state_serialize_cols_try(
    entries: *const c_void,
    nentries: u32,
    cols: *const c_void,
    ncols: u32,
    hdr_flags: u16,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut len = 0u64;
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::part::granule_state::sift_rs_granule_state_serialize_cols(
                entries.cast(),
                nentries,
                cols.cast(),
                ncols,
                hdr_flags,
                &mut len,
                out_ptr,
            )
        })
    }
}
pub use crate::f2::storage::abi::base::sift_f2d_current_mcxt as sift_f2d_current_memctx;
#[inline]
pub unsafe fn sift_f2d_compact_release_part_try(
    part: *const c_void,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nb = 0;
    let mut exts = ptr::null_mut();
    let st = unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::part::base::read::sift_r3_part_blocks(part, &mut nb, &mut exts)
        })
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if nb > 0 {
        unsafe {
            sift_pg_core::sys::root::extent::sift_ext_append(rel_ext.cast(), nrel, exts.cast(), nb);
            crate::c_host::sift_host_free(exts.cast());
        }
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn sift_f2d_dv_release_try(
    rel: *mut HostRel,
    d: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::l0::delvec::sift_r3_dv_release(rel, d.cast())
        })
    }
}
#[inline]
pub unsafe fn sift_f2d_mf_find_key_try(
    rel: *mut HostRel,
    key: *const u8,
    out_entry: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::l0::del_ops::sift_r3_del_manifest_find_key_try(
            rel,
            key,
            out_entry.cast(),
            err,
        )
    }
}
#[inline]
pub unsafe fn sift_f2d_limit_defaults_attnum() -> i64 {
    unsafe { crate::c_host::sift_host_limit_get(c"defaults_attnum".as_ptr(), 1664) }
}
#[inline]
pub unsafe fn sift_f2d_limit_defaults_bytes() -> u64 {
    unsafe { crate::c_host::sift_host_limit_get(c"defaults_bytes".as_ptr(), 16 << 20) as u64 }
}
#[inline]
pub unsafe fn sift_f2d_limit_defaults_total_bytes() -> u64 {
    unsafe { crate::c_host::sift_host_limit_get(c"defaults_total_bytes".as_ptr(), 64 << 20) as u64 }
}

pub(crate) unsafe fn read_col_meta_page(
    rel: *mut HostRel,
    meta: &mut sift_f2_manifest::wire::SiftColMetaPageData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::storage::meta::plan::sift_rs_col_meta_read_tail_inline(
                rel,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                (meta as *mut sift_f2_manifest::wire::SiftColMetaPageData).cast::<u8>(),
            )
        })
    }
}

pub unsafe fn sift_f2d_key_trusted_gen_read(
    rel: *mut HostRel,
    hash_out: &mut u32,
    change_gen_out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe { read_col_meta_page(rel, &mut meta, err) };
    if st == SiftStatus::Ok {
        *hash_out = meta.active_key_order_hash;
        *change_gen_out = meta.key_order_change_gen;
    }
    st
}

pub unsafe fn sift_f2d_part_pd_head_try(
    rel: *mut HostRel,
    entry: *const c_void,
    head_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *head_out = sift_abi::pg::INVALID_BLOCK_NUMBER;
    let mut tv = crate::f2::storage::l0::del_ops::CPartTailViewBuf([0u8; 264]);
    let st = unsafe {
        crate::f2::storage::l0::del_ops::sift_r3_del_part_tail_read_try(
            rel,
            entry.cast(),
            &mut tv,
            err,
        )
    };
    if st == SiftStatus::Ok {
        *head_out = tv.pd_head();
    }
    st
}

struct TempCxGuard {
    old: *mut c_void,
    cx: *mut c_void,
}
impl TempCxGuard {
    unsafe fn new(
        parent: *mut c_void,
        name: *const core::ffi::c_char,
        err: *mut SiftErrBuf,
    ) -> Result<Self, SiftStatus> {
        let old = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
        let cx = unsafe {
            crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_create(
                if parent.is_null() { old } else { parent },
                name,
                err,
            )
        };
        if cx.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        Ok(Self { old, cx })
    }
}
impl Drop for TempCxGuard {
    fn drop(&mut self) {
        unsafe {
            crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(self.old);
            crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete(self.cx);
        }
    }
}

pub unsafe fn sift_f2d_check_l0_try(
    rel: *mut HostRel,
    spec: *const c_void,
    entry: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = match unsafe { TempCxGuard::new(ptr::null_mut(), c"sift f2 check l0".as_ptr(), err) } {
        Ok(g) => g,
        Err(st) => return st,
    };
    unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(cx.cx) };
    let mut tv = crate::f2::storage::l0::del_ops::CPartTailViewBuf([0u8; 264]);
    let st = unsafe {
        crate::f2::storage::l0::del_ops::sift_r3_del_part_tail_read_try(
            rel,
            entry.cast(),
            &mut tv,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let part_id =
        unsafe { (*entry.cast::<crate::f2::storage::abi::structs::CSiftPartitionEntry>()).part_id };
    if tv.l0_head() != sift_abi::pg::INVALID_BLOCK_NUMBER {
        let mut rb = ptr::null_mut();
        let st = unsafe {
            crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_new_named(
                spec.cast(),
                c"sift rowbuf".as_ptr(),
                &mut rb,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut ok_ign = false;
        let st = unsafe {
            crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_read_full(
                rel,
                part_id,
                tv.l0_head(),
                rb.cast(),
                spec,
                ptr::null_mut(),
                0,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut ok_ign,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    if tv.pd_head() != sift_abi::pg::INVALID_BLOCK_NUMBER {
        let mut n = 0;
        let mut recs = ptr::null_mut();
        let st = unsafe {
            crate::f2::storage::l0::del_ops::pend::sift_r3_pend_del_read_chain(
                rel,
                part_id,
                tv.pd_head(),
                ptr::null_mut(),
                &mut n,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                false,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut recs,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

pub unsafe fn sift_f2d_check_objects_try(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus {
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe { read_col_meta_page(rel, &mut meta, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let cx = match unsafe {
        TempCxGuard::new(ptr::null_mut(), c"sift f2 check objects".as_ptr(), err)
    } {
        Ok(g) => g,
        Err(st) => return st,
    };
    let part_cx =
        match unsafe { TempCxGuard::new(cx.cx, c"sift f2 check object part".as_ptr(), err) } {
            Ok(g) => g,
            Err(st) => return st,
        };
    unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(cx.cx) };
    let mut refs: *mut sift_f2_manifest::wire::SiftManifestScopeRef = ptr::null_mut();
    let mut n = 0;
    let st = unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            crate::f2::manifest::aux::sift_rs_scopedir_read(
                rel,
                &meta,
                &mut refs,
                &mut n,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })
    };
    if st != SiftStatus::Ok {
        return st;
    }
    for &r in unsafe { sift_pg_base::guard::opt_slice(refs, n.max(0) as usize) } {
        if (r.flags & sift_f2_manifest::wire::SIFT_SCOPEREF_HELD) == 0
            || r.header_blk == sift_abi::pg::INVALID_BLOCK_NUMBER
        {
            continue;
        }
        unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(part_cx.cx) };
        let mut part = ptr::null_mut();
        let st = unsafe {
            crate::f2::storage::part::base::sift_r3_part_open(
                rel,
                r.header_blk,
                r.meta_gen,
                0,
                &mut part,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let st =
            unsafe { crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try(err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe {
            (*part.cast::<crate::f2::storage::abi::structs::CSiftPart>()).read_uncached = true;
        }
        let st = unsafe {
            sift_pg_base::guard::run_ffi(err, || {
                crate::f2::storage::root::entry::sift_rs_f2_check_section_sums(rel, part)
            })
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = if (r.flags & sift_f2_manifest::wire::SIFT_SCOPEREF_LINEAGE) != 0 {
            unsafe {
                sift_pg_base::guard::run_ffi(err, || {
                    crate::f2::storage::compact::xform_gc::sift_rs_xform_verify_full(
                        rel,
                        part.cast(),
                    )
                })
            }
        } else {
            unsafe { crate::host::sift_rs_f2b_ctree_verify(rel, part, err) }
        };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe {
            crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(cx.cx);
            crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_reset(part_cx.cx);
        }
    }
    SiftStatus::Ok
}
