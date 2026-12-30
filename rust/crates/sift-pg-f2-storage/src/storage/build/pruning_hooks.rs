use crate::f2::storage::abi::base::{CColPred, CExtent};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::part::prune::CF2KeySet;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_table::types::CSiftPartitionEntry;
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
    plan: *mut sift_abi::handles::Plan,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::part::marks::sift_f2_key_plan(
            f.cast(),
            cols.cast(),
            preds,
            npreds,
            keys,
            plan.cast(),
        );
    }
    Ok(())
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
    out_ptr: &mut *mut CZone,
) -> Result<(), sift_host::SiftError> {
    let mut out_c = ptr::null();
    let res = unsafe {
        crate::f2::storage::part::pin_scan::sift_rs_f2_pin_zones(
            index,
            pin.cast(),
            leaf,
            &mut out_c,
        )
    };
    *out_ptr = crate::host::input_ptr(out_c);
    res
}
#[inline]
pub unsafe fn sift_f2d_skip_open_try(
    index: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out_ptr: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let mut r = ptr::null_mut();
    let res =
        unsafe { crate::f2::storage::part::skip_probe::sift_rs_skip_open(index, part, &mut r) };
    *out_ptr = r.cast();
    res
}
#[inline]
pub unsafe fn sift_f2d_skip_probe_kind_try(
    index: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    skip: *mut c_void,
    sq: *mut c_void,
    g: u32,
    no_nulls: bool,
    kind_out: &mut c_int,
    out_res: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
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
    }
}
#[inline]
pub unsafe fn sift_f2d_lazy_granule_load_try(
    rel: *mut HostRel,
    lg: *mut c_void,
    chunks: *const c_int,
    nc: c_int,
) -> Result<(), sift_host::SiftError> {
    let mut bytes = 0u64;
    unsafe {
        crate::f2::storage::granule::part::sift_r3_lazy_granule_load(
            rel,
            lg.cast(),
            chunks,
            nc,
            &mut bytes,
        )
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
    spec: *const sift_abi::handles::SiftAggSpec,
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
pub use crate::f2::storage::abi::base::sift_f2d_current_mcxt as sift_f2d_current_memctx;
#[inline]
pub unsafe fn sift_f2d_compact_release_part_try(
    part: *const sift_pg_col::host::types::CSiftPart,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut nb = 0;
        let mut exts = ptr::null_mut();
        crate::f2::storage::part::base::read::sift_r3_part_blocks(part, &mut nb, &mut exts)?;
        if nb > 0 {
            sift_pg_core::sys::root::extent::sift_ext_append(rel_ext.cast(), nrel, exts.cast(), nb);
            crate::c::sift_host_free(exts);
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2d_mf_find_key_try(
    rel: *mut HostRel,
    key: *const u8,
    out_entry: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::l0::del::sift_r3_del_manifest_find_key_try(rel, key, out_entry.cast())
    }
}
#[inline]
pub unsafe fn sift_f2d_limit_defaults_attnum() -> i64 {
    unsafe { crate::c::sift_host_limit_get(c"defaults_attnum".as_ptr(), 1664) }
}
#[inline]
pub unsafe fn sift_f2d_limit_defaults_bytes() -> u64 {
    unsafe { crate::c::sift_host_limit_get(c"defaults_bytes".as_ptr(), 16 << 20) as u64 }
}
#[inline]
pub unsafe fn sift_f2d_limit_defaults_total_bytes() -> u64 {
    unsafe { crate::c::sift_host_limit_get(c"defaults_total_bytes".as_ptr(), 64 << 20) as u64 }
}
pub(crate) unsafe fn read_col_meta_page_res(
    rel: *mut HostRel,
) -> Result<sift_f2_manifest::wire::SiftColMetaPageData, sift_host::SiftError> {
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    unsafe {
        crate::f2::storage::meta::plan::sift_rs_col_meta_read_tail_inline(
            rel,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            core::ptr::from_mut(&mut meta).cast::<u8>(),
        )?;
    }
    Ok(meta)
}
pub unsafe fn sift_f2d_key_trusted_gen_read(
    rel: *mut HostRel,
    hash_out: &mut u32,
    change_gen_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let meta = unsafe { read_col_meta_page_res(rel)? };
    *hash_out = meta.active_key_order_hash;
    *change_gen_out = meta.key_order_change_gen;
    Ok(())
}
pub unsafe fn sift_f2d_part_pd_head_try(
    rel: *mut HostRel,
    entry: *const c_void,
    head_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *head_out = sift_abi::pg::INVALID_BLOCK_NUMBER;
    let mut tv = crate::f2::storage::l0::del::CPartTailViewBuf([0u8; 264]);
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::l0::del::sift_r3_del_part_tail_read_try(
                rel,
                entry.cast(),
                &mut tv,
            )?;
            *head_out = tv.pd_head();
            Ok(())
        })
    }
}
struct TempCxGuard {
    cx: *mut HostMemCtx,
}
impl TempCxGuard {
    unsafe fn new(
        parent: *mut HostMemCtx,
        name: *const core::ffi::c_char,
    ) -> Result<Self, sift_host::SiftError> {
        let old = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
        let cx = unsafe {
            crate::f2::storage::l0::rowbuf::rb_ctx_create_res(
                if parent.is_null() { old } else { parent },
                name,
            )?
        };
        Ok(Self { cx })
    }
}
impl Drop for TempCxGuard {
    fn drop(&mut self) {
        unsafe {
            crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_delete(self.cx);
        }
    }
}
pub unsafe fn sift_f2d_check_l0_try(
    rel: *mut HostRel,
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    entry: *const CSiftPartitionEntry,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cx = TempCxGuard::new(ptr::null_mut(), c"sift f2 check l0".as_ptr())?;
        let _cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cx);
        let mut tv = crate::f2::storage::l0::del::CPartTailViewBuf([0u8; 264]);
        crate::f2::storage::l0::del::sift_r3_del_part_tail_read_try(rel, entry.cast(), &mut tv)?;
        let part_id =
            (*entry.cast::<crate::f2::storage::abi::structs::CSiftPartitionEntry>()).part_id;
        if tv.l0_head() != sift_abi::pg::INVALID_BLOCK_NUMBER {
            let rb = sift_pg_base::guard::host_out(ptr::null_mut(), |out, err| {
                crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_new_named(
                    spec.cast(),
                    c"sift rowbuf".as_ptr(),
                    out,
                    err,
                )
            })?;
            let mut ok_ign = false;
            sift_pg_base::guard::call_host(|err| {
                crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_read_full(
                    rel,
                    part_id,
                    tv.l0_head(),
                    rb.cast(),
                    spec,
                    ptr::null_mut(),
                    crate::f2::storage::l0::ops::slab::SiftR3L0SlabReadFullArgs {
                        tid: 0,
                        want_cols: ptr::null(),
                        pages: ptr::null_mut(),
                        npages: ptr::null_mut(),
                        out: &mut ok_ign,
                        err,
                    },
                )
            })?;
        }
        if tv.pd_head() != sift_abi::pg::INVALID_BLOCK_NUMBER {
            let mut n = 0;
            let mut recs = ptr::null_mut();
            sift_pg_base::guard::call_host(|err| {
                crate::f2::storage::l0::del::pend::sift_r3_pend_del_read_chain(
                    rel,
                    part_id,
                    tv.pd_head(),
                    ptr::null_mut(),
                    &mut n,
                    ptr::null_mut(),
                    crate::f2::storage::l0::del::pend::SiftR3PendDelReadChainArgs {
                        npages_out: ptr::null_mut(),
                        snap: ptr::null_mut(),
                        do_trim: false,
                        released: ptr::null_mut(),
                        nreleased: ptr::null_mut(),
                        out: &mut recs,
                        err,
                    },
                )
            })?;
        }
        Ok(())
    }
}
pub unsafe fn sift_f2d_check_objects_try(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        let meta = read_col_meta_page_res(rel)?;
        let cx = TempCxGuard::new(ptr::null_mut(), c"sift f2 check objects".as_ptr())?;
        let part_cx = TempCxGuard::new(cx.cx, c"sift f2 check object part".as_ptr())?;
        let _cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cx);
        let mut refs = ptr::null_mut();
        let mut n = 0;
        crate::f2::manifest::aux::sift_rs_scopedir_read(
            rel,
            &meta,
            &mut refs,
            &mut n,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )?;
        for &r in sift_pg_base::guard::opt_slice(refs, n.max(0) as usize) {
            if (r.flags & sift_f2_manifest::wire::SIFT_SCOPEREF_HELD) == 0
                || r.header_blk == sift_abi::pg::INVALID_BLOCK_NUMBER
            {
                continue;
            }
            let _part_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.cx);
            let part = sift_pg_base::guard::host_out(ptr::null_mut(), |p, err| {
                crate::f2::storage::part::base::sift_r3_part_open(
                    rel,
                    r.header_blk,
                    r.meta_gen,
                    0,
                    p,
                    err,
                )
            })?;
            sift_pg_base::pg::error::check_interrupts()?;
            (*part).read_uncached = true;
            crate::f2::storage::root::entry::sift_rs_f2_check_section_sums(rel, part)?;
            if (r.flags & sift_f2_manifest::wire::SIFT_SCOPEREF_LINEAGE) != 0 {
                crate::f2::storage::compact::xform::gc::sift_rs_xform_verify_full(rel, part)?;
            } else {
                sift_pg_base::host_result!(crate::host::sift_rs_f2b_ctree_verify(rel, part))?;
            }
            drop(_part_mcxt);
            crate::f2::storage::l0::rowbuf::sift_r3_rb_ctx_reset(part_cx.cx);
        }
        Ok(())
    }
}
