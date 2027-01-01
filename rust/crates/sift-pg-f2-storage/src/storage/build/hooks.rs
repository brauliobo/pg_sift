use crate::f2::storage::abi::base::{CGranuleDesc, CPartBuf};
use crate::f2::storage::meta::key_marks::SiftKeyMarksBuilder;
pub use crate::pg::externs::sift_r3_host_read_next_fxid;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::{hash_bytes, hash_bytes_seeded};
#[inline]
pub fn sift_f2d_read_next_fxid() -> u64 {
    sift_pg_base::pg::xact::next_full_xid()
}
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPendingIndex, HostRel, SiftErrBuf, SiftStatus};
#[inline]
pub unsafe fn sift_f2d_hash_bytes_ext(data: *const u8, len: c_int, seed: u64) -> u64 {
    unsafe { hash_bytes_seeded(opt_slice(data, len.max(0) as usize), seed) }
}
pub use crate::f2::storage::part::base::api::sift_part_section as sift_f2d_part_section;
pub use crate::f2::storage::part::base::api::sift_r3_part_read_bytes as sift_f2d_part_read_bytes_try;
pub use crate::f2::storage::part::base::api::sift_r3_part_read_section as sift_f2d_part_read_sec_try;
pub use crate::f2::storage::part::base::api::sift_r3_part_read_section_bytes as sift_f2d_part_read_sec_bytes_try;
pub use crate::f2::storage::part::base::sift_r3_part_open_desc as sift_f2d_part_open_desc_try;
pub use crate::host::sift_colz_available as sift_f2d_colz_available;
pub use crate::host::sift_colz_bound as sift_f2d_colz_bound;
pub use crate::host::sift_colz_compress;
pub use crate::host::sift_colz_decompress;
#[inline]
pub fn sift_f2d_limit_skip_off_max() -> u64 {
    crate::c::limit_of(c"skip_off_max", i64::from(u32::MAX)) as u64
}
#[inline]
pub unsafe fn sift_f2d_part_buf_append_try(
    buf: *mut CPartBuf,
    src: *const u8,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    if len == 0 {
        return Ok(());
    }
    unsafe {
        crate::f2::storage::build::stream::sift_r3_saux_part_buf_reserve(buf, len)?;
        sift_pg_base::guard::copy_opt(src, (*buf).data.add((*buf).len as usize), len as usize);
        (*buf).len += len;
    }
    Ok(())
}
pub use crate::f2::storage::build::stream::sift_r3_saux_skip_caps as sift_f2d_aux_skip_caps;
pub use crate::f2::storage::granule::part::read_tids::sift_r3_part_read_tids as sift_f2d_part_read_tids_try;
pub use crate::f2::storage::meta::aux_budget::sift_aux_skip_budget as sift_f2d_aux_skip_budget;
#[inline]
pub unsafe fn sift_f2d_part_granule_dir_try(
    rel: &HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
) -> Result<*mut CGranuleDesc, sift_host::SiftError> {
    sift_pg_base::guard::host_out(ptr::null_mut(), |gdir, err| unsafe {
        crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir(rel.as_ptr(), part, gdir, err)
    })
}
#[inline]
pub unsafe fn sift_f2d_cache_room(bytes: u64) -> bool {
    unsafe { (crate::host::bindings().crt.sift_cache_room)(bytes as usize) }
}
pub use sift_f2_manifest::col_delta_helpers::xid_fxid_at as sift_f2d_xid_fxid_at;
#[inline]
pub unsafe fn sift_f2d_xid_cache_init(cache: *mut c_void, snap: *const sift_abi::HostSnap) {
    unsafe { (crate::host::bindings().crt.sift_xid_cache_init)(cache.cast(), snap.cast_mut()) };
}
#[inline]
pub unsafe fn sift_f2d_xid_horizon_status(hc: *mut c_void, xid: u32) -> c_int {
    unsafe { (crate::host::bindings().crt.sift_xid_horizon_status)(hc.cast(), xid) }
}
#[inline]
pub unsafe fn sift_f2d_pdel_idx_build(tids: *const u64, n: c_int) -> *mut c_void {
    unsafe { crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_build(tids, n).cast() }
}
pub use crate::f2::storage::l0::delvec::dv_exports::sift_dv_granule as sift_f2d_dv_granule;
/* ---- xform / marks / l0 / root / point_dir / prune / build_tier_anchor direct-Rust hooks ---- */
pub(crate) use crate::f2::storage::meta::key_enc::sift_key_tuple_cmp;
pub(crate) use crate::pg::externs::sift_r3_host_now_us;
#[inline]
pub unsafe fn sift_f2d_key_marks_begin(
    spec: *const crate::f2::storage::part::marks::CKeySpec,
    exact: bool,
) -> *mut c_void {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_begin(spec.cast(), exact).cast() }
}
#[inline]
pub unsafe fn sift_f2d_key_marks_enable_subgran(b: *mut c_void, time_col: u16) {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_enable_subgran(
            b.cast::<SiftKeyMarksBuilder>().as_mut(),
            time_col,
        )
    };
}
#[inline]
pub unsafe fn sift_f2d_key_marks_cap_subgran(b: *mut c_void, max_sub_bytes: u64) {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_cap_subgran(
            b.cast::<SiftKeyMarksBuilder>().as_mut(),
            max_sub_bytes,
        )
    };
}
#[inline]
pub unsafe fn sift_f2d_key_marks_add(
    b: *mut c_void,
    first: &[crate::f2::storage::part::marks::CKeyVal],
    last: &[crate::f2::storage::part::marks::CKeyVal],
) {
    unsafe {
        crate::f2::storage::meta::key_marks::sift_key_marks_add(
            b.cast::<SiftKeyMarksBuilder>().as_mut(),
            sift_pg_base::guard::opt_slice(first.as_ptr().cast(), first.len()),
            sift_pg_base::guard::opt_slice(last.as_ptr().cast(), last.len()),
        )
    };
}
#[inline]
pub unsafe fn sift_f2d_key_marks_sound(
    blob: *mut u8,
    len: u64,
    spec: *const crate::f2::storage::part::marks::CKeySpec,
    ng: c_int,
) -> *mut c_void {
    unsafe { crate::f2::storage::meta::key_marks::sift_key_marks_sound(blob.cast(), len, spec.cast(), ng as u32) }
}
#[inline]
pub unsafe fn sift_f2d_key_plan_build(
    spec: *const crate::f2::storage::part::marks::CKeySpec,
    kp: *const c_void,
    nkp: c_int,
    in_vals: *const i64,
    n_in_vals: u32,
    plan: *mut sift_pg_sys::pg::Plan,
) {
    unsafe {
        if n_in_vals > 0 {
            crate::f2::storage::meta::key_plan::sift_key_plan_build_in(
                spec.cast(),
                kp.cast(),
                nkp,
                in_vals,
                n_in_vals,
                plan.cast(),
            );
        } else {
            crate::f2::storage::meta::key_plan::sift_key_plan_build(spec.cast(), kp.cast(), nkp, plan.cast());
        }
    }
}
#[inline]
pub unsafe fn sift_f2d_spec_int_keys(spec: *const sift_abi::handles::SiftAggSpec) -> c_int {
    unsafe { crate::f2::storage::l0::rowbuf::spec_int_keys(&*spec.cast()) }
}
#[inline]
pub unsafe fn sift_f2d_col_stats_ndv(b: *mut c_void, c: c_int) -> *mut c_void {
    unsafe {
        crate::f2::storage::meta::stats::sift_col_stats_ndv(
            b.cast::<crate::storage::meta::stats::SiftColStatsBuilder>().as_mut(),
            c,
        )
        .map_or(core::ptr::null_mut(), |v| core::ptr::from_mut(v).cast())
    }
}
#[inline]
pub unsafe fn sift_f2d_ndv_add_bytes(ndv: *mut c_void, p: *const u8, len: u32) {
    if len > 0 && p.is_null() {
        return;
    }
    unsafe {
        crate::f2::storage::meta::stats::sift_ndv_add_bytes(
            ndv.cast::<crate::storage::meta::stats::SiftNdvSketch>().as_mut(),
            sift_pg_base::guard::opt_slice(p.cast(), len as usize),
        )
    };
}
#[inline]
pub unsafe fn sift_f2d_ndv_add_i64(ndv: *mut c_void, v: i64) {
    unsafe {
        crate::f2::storage::meta::stats::sift_ndv_add_i64(
            ndv.cast::<crate::storage::meta::stats::SiftNdvSketch>().as_mut(),
            v,
        )
    };
}
#[inline]
pub unsafe fn sift_f2d_col_stats_set_ndv_exact(b: *mut c_void, c: c_int, n: u32) {
    unsafe {
        crate::f2::storage::meta::stats::sift_col_stats_set_ndv_exact(
            b.cast::<crate::storage::meta::stats::SiftColStatsBuilder>().as_mut(),
            c,
            n,
        )
    };
}
pub(crate) use crate::f2::storage::granule::part::sift_part_add_section;
#[inline]
pub unsafe fn sift_f2d_row_key(
    spec: *const sift_pg_base::abi::CSiftPartSpec,
    cells: *const c_void,
    tid: u64,
    key_out: *mut u8,
) {
    unsafe {
        crate::f2::storage::l0::rowbuf::api::sift_row_key(spec.cast(), cells.cast(), tid, key_out);
    }
}
#[inline]
pub unsafe fn sift_f2d_rowbuf_add_try(
    rb: *mut crate::f2::storage::l0::rowbuf::CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    key: *const u8,
    cells: *const c_void,
    elem: *const *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::storage::l0::rowbuf::sift_r3_rowbuf_add(&mut *rb, tid, xmin, cmin, 0, key, cells.cast(), elem.cast())
    }
}
#[inline]
pub unsafe fn sift_f2d_l0_gc_init(gc: *mut c_void) {
    unsafe { (crate::host::bindings().shm.sift_comb_pool_init)(gc.cast()) };
}
pub use crate::f2::storage::l0::delvec::api::sift_dv_settle as sift_f2d_dv_settle;
#[inline]
pub fn sift_f2d_granule_rows() -> u64 {
    crate::f2::storage::l0::rowbuf::sift_r3_rb_granule_rows() as u64
}
#[inline]
pub unsafe fn sift_f2d_hash_bytes_u32(data: *const u8, len: c_int) -> u32 {
    unsafe { hash_bytes(opt_slice(data, len.max(0) as usize)) }
}
#[inline]
pub unsafe fn sift_f2d_pend_del_read_live_try(
    rel: &HostRel,
    part_id: u64,
    pd_head: u32,
    nrecs_out: &mut c_int,
    recs_out: &mut *mut crate::f2::storage::abi::base::CPendDelRec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut s = sift_abi::pg::INVALID_BLOCK_NUMBER;
    let mut r = ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::l0::del::pend::sift_r3_pend_del_read_chain(
            rel.as_ptr(),
            part_id,
            pd_head,
            &mut s,
            nrecs_out,
            ptr::null_mut(),
            crate::f2::storage::l0::del::pend::SiftR3PendDelReadChainArgs {
                npages_out: ptr::null_mut(),
                snap: ptr::null_mut(),
                do_trim: false,
                released: ptr::null_mut(),
                nreleased: ptr::null_mut(),
                out: &mut r,
                err,
            },
        )
    };
    *recs_out = r;
    st
}
#[inline]
pub unsafe fn sift_f2d_pdel_idx_chain(
    tids: *const u64,
    n: c_int,
    base: *const HostPendingIndex,
) -> *mut HostPendingIndex {
    unsafe { crate::f2::storage::l0::del::pend::stamp::sift_pdel_idx_chain(tids, n, base.cast()).cast() }
}
pub use crate::f2::storage::common::sift_f2_str_cmp as sift_f2d_str_cmp;
pub use sift_pg_base::string_info::len as sift_f2d_strinfo_len;
#[inline]
pub unsafe fn sift_f2d_tier_refs_find(refs: *const u8, nrefs: c_int, part_gen: u64) -> *const u8 {
    unsafe { crate::f2::storage::tier::page::sift_tier_refs_find(refs.cast(), nrefs, part_gen).cast() }
}
#[inline]
pub unsafe fn sift_f2d_mf_read_parts_try(
    rel: &HostRel,
    entry: *const c_void,
    np_out: &mut c_int,
    parts_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut out = ptr::null_mut();
        let st = unsafe {
            crate::f2::storage::root::pg_prims::sift_f2_pg_mf_read_parts_try(
                rel.as_ptr(),
                entry.cast(),
                &mut out,
                np_out,
                err,
            )
        };
        *parts_out = out.cast();
        st
    })
}
