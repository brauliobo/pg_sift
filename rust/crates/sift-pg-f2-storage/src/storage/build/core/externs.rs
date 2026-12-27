//! Split submodule of `mod`.

use super::*;
use crate::f2::storage::build::core::build::build_exports::sift_r3_f2_build_part_gen;
use crate::f2::storage::build::core::stage::stage_exports::sift_r3_f2_stage_plan_claims;
use crate::f2::storage::build::core::stage_merge::{
    sift_r3_f2_stage_merge_parallel, sift_r3_f2_stage_merge_serial,
};
use crate::f2::storage::granule::part::write::{
    sift_r3_granule_summarize, sift_r3_part_add_tstride_section, sift_r3_part_encode_schema,
    sift_r3_row_elems_fit,
};
use crate::f2::storage::granule::put::{
    sift_rs_granule_assemble_buf, sift_rs_granule_chunk_put_buf,
};
use crate::f2::storage::l0::del_ops::route_slab::sift_r3_del_route;
use crate::f2::storage::l0::gc_retire::{sift_rs_uniq_filter_add_cols, sift_rs_uniq_filter_begin};
use crate::f2::storage::l0::rowbuf::buf_granule::{sift_r3_rowbuf_reserve_child, sift_rowbuf_free};
use crate::f2::storage::part::base::format_exports::{
    sift_r3_part_write, sift_r3_part_write_header_page, sift_r3_part_write_version,
};
use crate::f2::storage::part::sec_comp::{
    sift_rs_part_prepare_sections, sift_rs_part_publish_caps,
};
use crate::f2::storage::preagg::v2_add::sift_rs_preagg_v2_grow;
use crate::f2::storage::preagg::v2_stage::sift_rs_preagg_v2_finish_ng;
use crate::host::sift_rs_f2_kll_add_section;
use core::ptr;

#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_plan_claims_try(
    st: *const c_void,
    claims: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_f2_stage_plan_claims`.
    unsafe { sift_r3_f2_stage_plan_claims(st.cast(), claims.cast(), err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_merge_try(
    st: *mut c_void,
    bs: *mut c_void,
    claims: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_f2_stage_merge_{parallel,serial}`.
    unsafe {
        if !claims.is_null() {
            sift_r3_f2_stage_merge_parallel(st.cast(), bs, claims.cast(), err)
        } else {
            sift_r3_f2_stage_merge_serial(st.cast(), bs, err)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_del_route_try(
    index: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    recs: *const CPendDelRec,
    nrecs: c_int,
    spec: *const CPartSpec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut blk = 0u32;
    // SAFETY: forwards directly to Rust `sift_r3_del_route`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_r3_del_route(
                index,
                part_id,
                key_lo,
                recs.cast(),
                nrecs,
                spec.cast(),
                &mut blk,
            )
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rowbuf_free(rb: *mut CRowBuf) {
    // SAFETY: forwards directly to Rust `sift_rowbuf_free`.
    unsafe { sift_rowbuf_free(rb.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rowbuf_reserve_child_try(
    rb: *mut CRowBuf,
    c: c_int,
    cnt: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_rowbuf_reserve_child(rb.cast(), c, cnt) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_row_elems_fit_try(add_e: u64) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_row_elems_fit(add_e) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_build_part_gen_try(
    bs: *mut c_void,
    range: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_f2_build_part_gen`.
    unsafe { sift_r3_f2_build_part_gen(bs, range, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_preagg_grow_try(
    pa: *mut c_void,
    new_cap: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_preagg_v2_grow`.
    unsafe { sift_pg_base::guard::run_ffi(err, || sift_rs_preagg_v2_grow(pa.cast(), new_cap)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_preagg_finish_ng_try(
    pa: *mut c_void,
    ng: u32,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_preagg_v2_finish_ng`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_rs_preagg_v2_finish_ng(pa.cast(), ng, len_out, out)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_write_version_try(
    rel: *mut sift_abi::HostRel,
    fmt21_flags: u32,
    out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_write_version`.
    unsafe { sift_r3_part_write_version(rel, fmt21_flags, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_granule_chunk_put_buf_try(
    body: *mut CPartBuf,
    cref: *mut CChunkRef,
    gi: *const CGranuleIn,
    c: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_granule_chunk_put_buf`.
    unsafe { sift_rs_granule_chunk_put_buf(body.cast(), cref.cast(), gi.cast(), c, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_granule_assemble_buf_try(
    enc: *mut CPartBuf,
    gi: *const CGranuleIn,
    bodies: *const CPartBuf,
    refs: *const CChunkRef,
    out: *mut CGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_granule_assemble_buf`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_rs_granule_assemble_buf(
                enc.cast(),
                gi.cast(),
                bodies.cast(),
                refs.cast(),
                out.cast(),
            )
        })
    }
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_r3_bs_granule_summarize_try(
    g: u32,
    cnt: c_int,
    nc: c_int,
    gi: *const CGranuleIn,
    gcols: *const CColIn,
    enc_data: *const u8,
    gdesc: *const CGranuleDesc,
    tix: *mut CTidIndexEntry,
    tid_end: *mut u32,
    zones: *mut CZone,
    zstride: usize,
    range_types: *const u32,
    time_col: c_int,
    tstride_off: *mut u32,
    xmin: *const u32,
    cmin: *const u32,
    dicts: *const *const c_void,
    sum: *mut CGranuleSummaryState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_granule_summarize(
            g,
            cnt,
            nc,
            gi.cast(),
            gcols.cast(),
            enc_data.cast(),
            gdesc.cast_mut().cast(),
            tix.cast(),
            tid_end,
            zones.cast(),
            zstride,
            range_types,
            time_col,
            tstride_off,
            xmin,
            cmin,
            dicts,
            sum.cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_kll_add_section_try(
    kll: *mut c_void,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_f2_kll_add_section`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_rs_f2_kll_add_section(kll.cast(), secs.cast(), nsec)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_uniq_filter_begin_try(
    rel: *mut sift_abi::HostRel,
    est_rows: u64,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_uniq_filter_begin`.
    unsafe { sift_rs_uniq_filter_begin(rel, est_rows, cx.cast(), out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_uniq_filter_add_try(
    uf: *mut c_void,
    gcols: *const CColIn,
    nc: c_int,
    cnt: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_uniq_filter_add_cols`.
    unsafe { sift_rs_uniq_filter_add_cols(uf, gcols.cast(), nc, cnt, err) }
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_encode_schema_try(
    schema: *mut CStringInfoData,
    nc: c_int,
    kinds: *const c_int,
    sort_cols: *const u16,
    sort_flags: *const u8,
    nsort: c_int,
    promos: *const CColPromo,
    npromo: c_int,
    col_ids: *const c_void,
    ncol_ids: c_int,
    has_defaults: bool,
    defaults_stamp: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_encode_schema`.
    unsafe {
        sift_r3_part_encode_schema(
            schema.cast(),
            nc,
            core::ptr::null(),
            kinds,
            sort_cols,
            sort_flags,
            nsort,
            promos.cast(),
            npromo,
            col_ids.cast(),
            ncol_ids,
            has_defaults,
            defaults_stamp,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_add_tstride_try(
    secs: *mut CSecInput,
    nsec: *mut c_int,
    ng: u32,
    off: *const u32,
    tstride: *const CPartBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_add_tstride_section`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_r3_part_add_tstride_section(secs.cast(), nsec, ng, off.cast_mut(), tstride.cast())
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_write_try(
    rel: *mut sift_abi::HostRel,
    pin: *const CPartIn,
    out: *mut CPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_write`.
    unsafe { sift_r3_part_write(rel, pin.cast(), out.cast(), err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_prepare_sections_try(
    secs: *mut CSecInput,
    nsec: c_int,
    hdr_ver: u16,
    fmt21_flags: *mut u32,
    req_compat: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_prepare_sections`.
    unsafe {
        sift_rs_part_prepare_sections(
            secs.cast(),
            nsec,
            hdr_ver,
            fmt21_flags,
            req_compat,
            out.cast(),
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_write_header_try(
    rel: *mut sift_abi::HostRel,
    hdr_blk: u32,
    hdr_ver: u16,
    pin: *const CPartIn,
    secs: *const CSecInput,
    dir: *const CSecDirEntry,
    nsec: c_int,
    stream_off: u64,
    exts: *const CExtent,
    ninline: u32,
    nextents: u32,
    extlist: u32,
    inline_bytes: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_part_write_header_page(
            rel,
            hdr_blk,
            hdr_ver,
            pin.cast(),
            secs.cast(),
            dir.cast_mut().cast(),
            nsec,
            stream_off,
            exts.cast(),
            ninline,
            nextents,
            extlist,
            inline_bytes,
            false,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_publish_caps_try(
    rel: *mut sift_abi::HostRel,
    hdr_ver: u16,
    fmt21_flags: u32,
    req_compat: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_publish_caps`.
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            sift_rs_part_publish_caps(rel, hdr_ver, fmt21_flags, req_compat)
        })
    }
}

pub(crate) use super::externs_rust::*;

#[inline]
pub unsafe fn sift_r3_bs_derived_abort(d: *mut c_void) {
    unsafe { sift_derived_list_abort(d) };
}
#[inline]
pub unsafe fn sift_r3_bs_bulk_run_abort(run: *mut c_void) {
    unsafe { sift_bulk_run_abort(run) };
}
#[inline]
pub unsafe fn sift_r3_bs_part_inline_sec_bytes(secs: *const CSecInput, nsec: c_int) -> u64 {
    use crate::f2::storage::abi::consts::{SEC_DICTS, SEC_GRANULES};
    let mut bytes = 0u64;
    for s in unsafe { sift_pg_base::guard::opt_slice(secs, nsec.max(0) as usize) } {
        if s.tag != SEC_GRANULES && s.tag != SEC_DICTS {
            bytes += s.len;
        }
    }
    bytes
}
#[inline]
pub unsafe fn sift_r3_bs_part_zones_time_bounds(
    zones: *const CZone,
    ng: u32,
    zstride: usize,
    nc: c_int,
    time_cols: *const c_int,
    tmin: *mut i64,
    tmax: *mut i64,
) -> u32 {
    let mut flags = 0u32;
    for (s, &tc) in unsafe { sift_pg_base::guard::opt_slice(time_cols, SIFT_MANIFEST_TIME_COLS) }
        .iter()
        .enumerate()
    {
        if tc <= 0 {
            continue;
        }
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for g in 0..ng as usize {
            let z = unsafe { &*zones.add(((tc - 1) as usize) * zstride + g * (nc as usize)) };
            if (z.flags & sift_abi::format::SIFT_ZONE_NONE) == 0 {
                lo = lo.min(z.min);
                hi = hi.max(z.max);
            }
        }
        unsafe {
            *tmin.add(s) = lo;
            *tmax.add(s) = hi;
        }
        flags |= sift_abi::format::SIFT_PART_FLAG_HAS_TIME0 << s;
    }
    flags
}
pub unsafe fn sift_r3_bs_abort_release_quiet(
    cx: *mut c_void,
    rel: *mut sift_abi::HostRel,
    part_gen: u64,
    part_id: u32,
    extents: *const CExtent,
    nextents: c_int,
    extlist_blk: u32,
    extlist_n: c_int,
    hdr_blk: u32,
) {
    let old = unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current() };
    unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(cx) };
    let mut pages = ptr::null_mut();
    let mut npages = 0;
    let mut eb = SiftErrBuf::zeroed();
    if extlist_blk != sift_abi::pg::INVALID_BLOCK_NUMBER {
        let mut ext_ign = ptr::null_mut();
        let _ = unsafe {
            sift_pg_base::guard::run_ffi(&mut eb, || {
                crate::f2::manifest::core_ext_vis::sift_rs_extlist_read(
                    rel,
                    extlist_blk,
                    part_gen,
                    part_id,
                    extlist_n,
                    &mut pages,
                    &mut npages,
                    &mut ext_ign,
                )
            })
        };
    }
    let mut back: Vec<CExtent> = Vec::with_capacity(
        (nextents.max(0) as usize)
            + (npages.max(0) as usize)
            + usize::from(hdr_blk != sift_abi::pg::INVALID_BLOCK_NUMBER),
    );
    for i in 0..nextents.max(0) as usize {
        back.push(unsafe { *extents.add(i) });
    }
    for i in 0..npages.max(0) as usize {
        back.push(CExtent {
            start: unsafe { *pages.add(i) },
            nblocks: 1,
        });
    }
    if hdr_blk != sift_abi::pg::INVALID_BLOCK_NUMBER {
        back.push(CExtent {
            start: hdr_blk,
            nblocks: 1,
        });
    }
    if !back.is_empty() {
        let _ = unsafe {
            crate::f2::storage::abi::base::sift_f2d_fsm_release_try(
                rel,
                back.as_ptr().cast(),
                back.len() as c_int,
                &mut eb,
            )
        };
    }
    unsafe { crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(old) };
}
pub unsafe fn sift_r3_bs_release_one_part_quiet(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    hdr_blk: u32,
    part_gen: u64,
) {
    let mut eb = SiftErrBuf::zeroed();
    let mut part = ptr::null_mut();
    if unsafe {
        crate::f2::storage::part::base::sift_r3_part_open(
            rel,
            hdr_blk,
            part_gen,
            part_id as u32,
            &mut part,
            &mut eb,
        )
    } != SiftStatus::Ok
    {
        return;
    }
    let mut nb = 0;
    let mut blocks = ptr::null_mut();
    if unsafe {
        sift_pg_base::guard::run_ffi(&mut eb, || {
            crate::f2::storage::part::base::read::sift_r3_part_blocks(part, &mut nb, &mut blocks)
        })
    } != SiftStatus::Ok
    {
        return;
    }
    if nb > 0 {
        let _ = unsafe {
            crate::f2::storage::abi::base::sift_f2d_fsm_release_try(rel, blocks.cast(), nb, &mut eb)
        };
    }
    if !blocks.is_null() {
        unsafe { crate::c_host::sift_host_free(blocks.cast()) };
    }
}

#[inline]
unsafe fn sift_bulk_run_abort(run: *mut c_void) {
    // SAFETY: forwards to canonical `f2_rt_bulk::sift_bulk_run_abort`.
    unsafe { crate::f2::manifest::rt_bulk::sift_bulk_run_abort(run.cast()) };
}

pub use crate::f2::storage::build::core::pg_build::{
    sift_r3_bs_alloc_grow_try, sift_r3_bs_bulk_abort, sift_r3_bs_bulk_begin_try,
    sift_r3_bs_bulk_end_try, sift_r3_bs_bulk_extend_try, sift_r3_bs_bulk_run_end_try,
    sift_r3_bs_count_stream_part, sift_r3_bs_derived_add_try, sift_r3_bs_derived_begin_try,
    sift_r3_bs_derived_finish_try, sift_r3_bs_dsa_alloc_try, sift_r3_bs_dsa_free_try,
    sift_r3_bs_dsa_get_address, sift_r3_bs_emit_page_io_try, sift_r3_bs_fsm_alloc_bulk_extent_try,
    sift_r3_bs_fuse_attach_try, sift_r3_bs_fuse_begin_try, sift_r3_bs_fuse_can_begin_try,
    sift_r3_bs_fuse_decide_try, sift_r3_bs_fuse_end_try, sift_r3_bs_fuse_finish_try,
    sift_r3_bs_fuse_flush_try, sift_r3_bs_fuse_part_try, sift_r3_bs_manifest_commit_many_try,
    sift_r3_bs_needs_unique_sort_try, sift_r3_bs_preagg_add_granule_try,
    sift_r3_bs_preagg_begin_try, sift_r3_bs_shred_reset_keys_try,
};

#[inline]
unsafe fn sift_derived_list_abort(d: *mut c_void) {
    unsafe { crate::f2::storage::lookup::build_read::finish::sift_derived_list_abort(d.cast()) };
}
