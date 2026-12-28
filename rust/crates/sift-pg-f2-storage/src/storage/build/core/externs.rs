use super::*;
use crate::f2::storage::build::core::stage_merge::{
    sift_r3_f2_stage_merge_parallel, sift_r3_f2_stage_merge_serial,
};
use crate::f2::storage::granule::part::write::{
    SiftR3GranuleSummarizeArgs, sift_r3_granule_summarize, sift_r3_part_add_tstride_section,
    sift_r3_part_encode_schema,
};
use crate::f2::storage::granule::put::{
    sift_rs_granule_assemble_buf, sift_rs_granule_chunk_put_buf,
};
use crate::f2::storage::l0::del::route_slab::sift_r3_del_route;
use crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free;
use crate::f2::storage::part::base::format_exports::{
    SiftR3PartWriteHeaderPageArgs, sift_r3_part_write, sift_r3_part_write_header_page,
    sift_r3_part_write_version,
};
use crate::f2::storage::part::sec_comp::sift_rs_part_publish_caps;
use crate::host::sift_rs_f2_kll_add_section;
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::*;
use sift_pg_base::guard::opt_slice;
#[inline]
pub(crate) unsafe fn sift_r3_bs_stage_merge_try(
    st: *mut c_void,
    bs: *mut sift_abi::HostF2Build,
    claims: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut blk = 0u32;
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_r3_del_route(index, part_id, key_lo, recs, nrecs, spec.cast(), &mut blk)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_rowbuf_free(rb: *mut CRowBuf) {
    unsafe { sift_rowbuf_free(rb) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_write_version_try(
    rel: *mut sift_abi::HostRel,
    fmt21_flags: u32,
    out: &mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || sift_r3_part_write_version(rel, fmt21_flags, out)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_granule_chunk_put_buf_try(
    body: *mut CPartBuf,
    cref: *mut CChunkRef,
    gi: *const CGranuleIn,
    c: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_granule_chunk_put_buf(body, cref, gi, c, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_granule_assemble_buf_try(
    enc: *mut CPartBuf,
    gi: *const CGranuleIn,
    bodies: *const CPartBuf,
    refs: *const CChunkRef,
    out: *mut CGranuleDesc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_granule_assemble_buf(enc, gi, bodies, refs, out)
        })
    }
}
pub(crate) struct SiftR3BsGranuleSummarizeTryArgs {
    pub(crate) g: u32,
    pub(crate) cnt: c_int,
    pub(crate) nc: c_int,
    pub(crate) gi: *const CGranuleIn,
    pub(crate) gcols: *const CColIn,
    pub(crate) enc_data: *const u8,
    pub(crate) gdesc: *const CGranuleDesc,
    pub(crate) tix: *mut CTidIndexEntry,
    pub(crate) tid_end: *mut u32,
    pub(crate) zones: *mut CZone,
    pub(crate) zstride: usize,
    pub(crate) range_types: *const u32,
    pub(crate) time_col: c_int,
    pub(crate) tstride_off: *mut u32,
    pub(crate) xmin: *const u32,
    pub(crate) cmin: *const u32,
    pub(crate) dicts: *const *const c_void,
    pub(crate) sum: *mut CGranuleSummaryState,
}
pub(crate) unsafe fn sift_r3_bs_granule_summarize_try(
    SiftR3BsGranuleSummarizeTryArgs {
        g,
        cnt,
        nc,
        gi,
        gcols,
        enc_data,
        gdesc,
        tix,
        tid_end,
        zones,
        zstride,
        range_types,
        time_col,
        tstride_off,
        xmin,
        cmin,
        dicts,
        sum,
    }: SiftR3BsGranuleSummarizeTryArgs,
) -> Result<(), sift_host::SiftError> {
    sift_r3_granule_summarize(SiftR3GranuleSummarizeArgs {
        g,
        cnt,
        nc,
        gi,
        gcols,
        rec: enc_data.cast(),
        gd: gdesc.cast_mut(),
        tix,
        tid_end,
        zones_out: zones,
        zone_stride: zstride,
        range_types,
        time_col,
        tstride_off,
        xmin,
        cmin,
        dicts,
        st: sum,
    })
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_kll_add_section_try(
    kll: *mut c_void,
    secs: *mut CSecInput,
    nsec: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2_kll_add_section(kll.cast(), secs.cast(), nsec) }
}
pub(crate) struct SiftR3BsPartEncodeSchemaTryArgs<'a0> {
    pub(crate) schema: *mut CStringInfoData,
    pub(crate) nc: c_int,
    pub(crate) kinds: *const c_int,
    pub(crate) sort_cols: *const u16,
    pub(crate) sort_flags: *const u8,
    pub(crate) nsort: c_int,
    pub(crate) promos: *const CColPromo,
    pub(crate) npromo: c_int,
    pub(crate) col_ids: *const c_void,
    pub(crate) ncol_ids: c_int,
    pub(crate) has_defaults: bool,
    pub(crate) defaults_stamp: u32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_encode_schema_try(
    SiftR3BsPartEncodeSchemaTryArgs {
        schema,
        nc,
        kinds,
        sort_cols,
        sort_flags,
        nsort,
        promos,
        npromo,
        col_ids,
        ncol_ids,
        has_defaults,
        defaults_stamp,
        err,
    }: SiftR3BsPartEncodeSchemaTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_r3_part_encode_schema(
                crate::storage::granule::part::write::schema::PartEncodeSchemaImplArgs {
                    out: schema,
                    nc,
                    cols: core::ptr::null(),
                    kinds,
                    sort_cols,
                    sort_flags,
                    nsort,
                    promos,
                    npromo,
                    col_ids: col_ids.cast(),
                    ncol_ids,
                    has_defaults,
                    defaults_stamp,
                },
            )
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_add_tstride_try(
    secs: *mut CSecInput,
    nsec: &mut c_int,
    ng: u32,
    off: *const u32,
    tstride: *const CPartBuf,
) -> Result<(), sift_host::SiftError> {
    sift_r3_part_add_tstride_section(secs, nsec, ng, off.cast_mut(), tstride)
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_write_try(
    rel: *mut sift_abi::HostRel,
    pin: *const CPartIn,
    out: *mut CPartDesc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || sift_r3_part_write(rel, pin, out)) }
}
pub(crate) struct SiftR3BsPartWriteHeaderTryArgs {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) hdr_blk: u32,
    pub(crate) hdr_ver: u16,
    pub(crate) pin: *const CPartIn,
    pub(crate) secs: *const CSecInput,
    pub(crate) dir: *const CSecDirEntry,
    pub(crate) nsec: c_int,
    pub(crate) stream_off: u64,
    pub(crate) exts: *const CExtent,
    pub(crate) ninline: u32,
    pub(crate) nextents: u32,
    pub(crate) extlist: u32,
    pub(crate) inline_bytes: u32,
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_write_header_try(
    SiftR3BsPartWriteHeaderTryArgs {
        rel,
        hdr_blk,
        hdr_ver,
        pin,
        secs,
        dir,
        nsec,
        stream_off,
        exts,
        ninline,
        nextents,
        extlist,
        inline_bytes,
    }: SiftR3BsPartWriteHeaderTryArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_r3_part_write_header_page(SiftR3PartWriteHeaderPageArgs {
            rel,
            hdr_blk,
            hdr_ver,
            pin: &*pin,
            secs,
            dir: dir.cast_mut(),
            nsec,
            stream_bytes: stream_off,
            ext: exts,
            ninline,
            total_extents: nextents,
            extlist,
            inline_bytes,
            inline_stream: false,
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_bs_part_publish_caps_try(
    rel: *mut sift_abi::HostRel,
    hdr_ver: u16,
    fmt21_flags: u32,
    req_compat: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_part_publish_caps(rel, hdr_ver, fmt21_flags, req_compat) }
}
pub(crate) use super::externs_rust::*;
#[inline]
pub unsafe fn sift_r3_bs_derived_abort(d: *mut c_void) {
    unsafe { sift_derived_list_abort(d) };
}
#[inline]
pub unsafe fn sift_r3_bs_bulk_run_abort(run: *mut c_void) {
    unsafe { sift_bulk_run_abort(run.cast()) };
}
#[inline]
pub fn sift_r3_bs_part_inline_sec_bytes(secs: &[CSecInput]) -> u64 {
    use crate::f2::storage::abi::consts::{SEC_DICTS, SEC_GRANULES};
    let mut bytes = 0u64;
    for s in secs {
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
    unsafe {
        let mut flags = 0u32;
        for (s, &tc) in opt_slice(time_cols, SIFT_MANIFEST_TIME_COLS)
            .iter()
            .enumerate()
        {
            if tc <= 0 {
                continue;
            }
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for g in 0..ng as usize {
                let z = &*zones.add(((tc - 1) as usize) * zstride + g * (nc as usize));
                if (z.flags & sift_abi::format::SIFT_ZONE_NONE) == 0 {
                    lo = lo.min(z.min);
                    hi = hi.max(z.max);
                }
            }
            *tmin.add(s) = lo;
            *tmax.add(s) = hi;
            flags |= sift_abi::format::SIFT_PART_FLAG_HAS_TIME0 << s;
        }
        flags
    }
}
#[derive(Debug)]
pub struct SiftR3BsAbortReleaseQuietArgs {
    pub cx: *mut sift_abi::HostMemCtx,
    pub rel: *mut sift_abi::HostRel,
    pub part_gen: u64,
    pub part_id: u32,
    pub extents: *const CExtent,
    pub nextents: c_int,
    pub extlist_blk: u32,
    pub extlist_n: c_int,
    pub hdr_blk: u32,
}
pub unsafe fn sift_r3_bs_abort_release_quiet(
    SiftR3BsAbortReleaseQuietArgs {
        cx,
        rel,
        part_gen,
        part_id,
        extents,
        nextents,
        extlist_blk,
        extlist_n,
        hdr_blk,
    }: SiftR3BsAbortReleaseQuietArgs,
) {
    unsafe {
        let old = crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current();
        crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(cx);
        let (mut pages, mut npages) = (ptr::null_mut(), 0);
        let mut eb = SiftErrBuf::default();
        if extlist_blk != sift_abi::pg::INVALID_BLOCK_NUMBER {
            let mut ext_ign = ptr::null_mut();
            let _ = crate::guard::run_ffi(&mut eb, || {
                crate::f2::manifest::core_ext_vis::sift_rs_extlist_read(
                    crate::f2::manifest::core_ext_vis::SiftRsExtlistReadArgs {
                        rel,
                        head: extlist_blk,
                        part_gen,
                        part_id,
                        n: extlist_n,
                        pages: &mut pages,
                        npages: &mut npages,
                        out_ext: &mut ext_ign,
                    },
                )
            });
        }
        let mut back: Vec<CExtent> = Vec::with_capacity(
            (nextents.max(0) as usize)
                + (npages.max(0) as usize)
                + usize::from(hdr_blk != sift_abi::pg::INVALID_BLOCK_NUMBER),
        );
        for i in 0..nextents.max(0) as usize {
            back.push(*extents.add(i));
        }
        for i in 0..npages.max(0) as usize {
            back.push(CExtent {
                start: *pages.add(i),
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
            let _ = crate::f2::storage::abi::base::sift_f2d_fsm_release_try(
                rel,
                opt_slice(back.as_ptr(), (back.len() as i32) as usize),
                back.len() as i32,
                &mut eb,
            );
        }
        crate::f2::storage::abi::granule_gp::sift_r3_mcxt_switch(old);
    }
}
pub unsafe fn sift_r3_bs_release_one_part_quiet(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    hdr_blk: u32,
    part_gen: u64,
) {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let mut part = ptr::null_mut();
        if crate::f2::storage::part::base::sift_r3_part_open(
            rel,
            hdr_blk,
            part_gen,
            part_id as u32,
            &mut part,
            &mut eb,
        ) != SiftStatus::Ok
        {
            return;
        }
        let mut nb = 0;
        let mut blocks = ptr::null_mut();
        if crate::guard::run_ffi(&mut eb, || {
            crate::f2::storage::part::base::read::sift_r3_part_blocks(part, &mut nb, &mut blocks)
        }) != SiftStatus::Ok
        {
            return;
        }
        if nb > 0 {
            let _ = crate::f2::storage::abi::base::sift_f2d_fsm_release_try(
                rel,
                opt_slice(blocks, nb as usize),
                nb,
                &mut eb,
            );
        }
        if !blocks.is_null() {
            crate::c::sift_host_free(blocks);
        }
    }
}
#[inline]
unsafe fn sift_bulk_run_abort(run: *mut SiftBulkRun) {
    unsafe { crate::f2::manifest::rt::bulk::sift_bulk_run_abort(run.cast()) };
}
pub use crate::f2::storage::build::core::pg::build::{
    SiftR3BsPreaggAddGranuleTryArgs, sift_r3_bs_alloc_grow_try, sift_r3_bs_bulk_abort,
    sift_r3_bs_bulk_begin_try, sift_r3_bs_bulk_end_try, sift_r3_bs_bulk_extend_try,
    sift_r3_bs_bulk_run_end_try, sift_r3_bs_count_stream_part, sift_r3_bs_derived_add_try,
    sift_r3_bs_derived_begin_try, sift_r3_bs_derived_finish_try, sift_r3_bs_dsa_alloc_try,
    sift_r3_bs_dsa_free_try, sift_r3_bs_dsa_get_address, sift_r3_bs_emit_page_io_try,
    sift_r3_bs_fsm_alloc_bulk_extent_try, sift_r3_bs_fuse_attach_try, sift_r3_bs_fuse_begin_try,
    sift_r3_bs_fuse_can_begin_try, sift_r3_bs_fuse_decide_try, sift_r3_bs_fuse_end_try,
    sift_r3_bs_fuse_finish_try, sift_r3_bs_fuse_flush_try, sift_r3_bs_fuse_part_try,
    sift_r3_bs_manifest_commit_many_try, sift_r3_bs_needs_unique_sort_try,
    sift_r3_bs_preagg_add_granule_try, sift_r3_bs_preagg_begin_try,
    sift_r3_bs_shred_reset_keys_try,
};
#[inline]
unsafe fn sift_derived_list_abort(d: *mut c_void) {
    unsafe { crate::f2::storage::lookup::build_read::finish::sift_derived_list_abort(d.cast()) };
}
