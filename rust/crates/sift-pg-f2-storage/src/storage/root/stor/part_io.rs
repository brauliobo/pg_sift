use crate::c::sift_host_free;
use crate::f2::manifest::core_ext_vis::sift_rs_extlist_read;
use crate::f2::manifest::fsm::release_guard::{
    sift_fsm_release_blocks_quiet, sift_fsm_release_quiet, sift_rs_uncommitted_guard_alloc_meta,
};
use crate::f2::manifest::fsm::rt::alloc_stream_into_inner;
use crate::f2::manifest::fsm::rt_release::alloc_meta_page_top_inner;
use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
use crate::f2::manifest::mf::rt_parts::new_gen_inner;
use crate::f2::storage::abi::base::{CExtent, CPartDesc, CRelFileLocator};
use crate::f2::storage::build::du::{res_to_status, unit_to_status};
use crate::f2::storage::compact::runner::vac::maint_api::sift_maint_page_write_cost;
use crate::f2::storage::granule::part::write_abi::{CPartAdmission, CSecInput};
use crate::f2::storage::part::base::read::sift_part_page_block;
use crate::f2::storage::part::base::{
    CBlockReq, CCopySlice, part_header_blk, part_part_gen, part_part_id,
};
use crate::f2::storage::part::preferred::{sift_part_preferred_of, sift_part_take_preferred};
use crate::f2::storage::root::stor::hooks::sift_f2d_rel_locator;
use crate::f2::storage::root::stor::{
    PartitionTier, StorageAccess, StoreLayout, sql_err, stor_globals, stor_rel_info,
};
use crate::host::sift_rs_r3_meta_resolve_minor;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const TEMP_RELATION_KIND: i32 = b't' as i32;
use crate::f2::storage::abi::consts::SIFT_EXTLIST_CAP;
use sift_pg_col::host::types::CSiftPartReadPage;
#[inline]
unsafe fn part_rp_slot(
    part: *const sift_pg_col::host::types::CSiftPart,
    block: u32,
) -> *mut CSiftPartReadPage {
    unsafe {
        let rp = (*part).read_page;
        if rp.is_null() {
            return ptr::null_mut();
        }
        let mask = u32::from((*part).read_page_mask);
        rp.add((block & mask) as usize)
    }
}
unsafe fn rp_find(part: *const sift_pg_col::host::types::CSiftPart, block: u32) -> *const u8 {
    unsafe {
        let slot = part_rp_slot(part, block);
        if slot.is_null() {
            return ptr::null();
        }
        let s = &*slot;
        if ptr::eq(s.part, part) && s.block == block {
            s.data.as_ptr()
        } else {
            ptr::null()
        }
    }
}
unsafe fn rp_store(part: *const sift_pg_col::host::types::CSiftPart, block: u32, data: *const u8) {
    unsafe {
        let slot = part_rp_slot(part, block);
        if slot.is_null() {
            return;
        }
        (*slot).part = part;
        (*slot).block = block;
        ptr::copy_nonoverlapping(data, (*slot).data.as_mut_ptr(), SIFT_PAGE_PAYLOAD);
    }
}
unsafe fn read_page_cached_into(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    block: u32,
    buf: &mut [u8; SIFT_PAGE_PAYLOAD],
) -> Result<*const u8, SiftError> {
    unsafe {
        let hit = { rp_find(part, block) };
        if !hit.is_null() {
            return Ok(hit);
        }
        let mut r = PartitionTier {
            partition: (buf.as_mut_ptr()).cast(),
            oid: block,
            block: part_part_id(part),
            value: part_part_gen(part),
            ..PartitionTier::new(8, 0, rel.cast())
        };
        {
            r.partition_result()?
        };
        {
            rp_store(part, block, buf.as_ptr())
        };
        Ok(buf.as_ptr())
    }
}
pub fn sift_f2d_phase_visit(which: c_int) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 7, mode: which);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_part_read_page_cached_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    blk: u32,
    in_page: u64,
    n: u64,
    out: *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut scratch = [0u8; SIFT_PAGE_PAYLOAD];
        let res = (|| -> Result<(), SiftError> {
            let data = { read_page_cached_into(rel, part, blk, &mut scratch)? };
            {
                ptr::copy_nonoverlapping(data.add(in_page as usize), out.cast::<u8>(), n as usize)
            };
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_part_read_streamed_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    mut off: u64,
    mut len: u64,
    mut out: *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let pay = SIFT_PAGE_PAYLOAD as u64;
            let p0 = off / pay;
            let blk0 = { sift_part_page_block(part, p0) };
            let hit = { rp_find(part, blk0) };
            if !hit.is_null() {
                let ip = off % pay;
                let n = len.min(pay - ip);
                {
                    ptr::copy_nonoverlapping(hit.add(ip as usize), out.cast::<u8>(), n as usize)
                };
                out = out.add(n as usize);
                off += n;
                len -= n;
                if len == 0 {
                    return Ok(());
                }
                if off / pay == (off + len - 1) / pay {
                    let mut scratch = [0u8; SIFT_PAGE_PAYLOAD];
                    let blk1 = { sift_part_page_block(part, off / pay) };
                    let data = { read_page_cached_into(rel, part, blk1, &mut scratch)? };
                    {
                        ptr::copy_nonoverlapping(
                            data.add((off % pay) as usize),
                            out.cast::<u8>(),
                            len as usize,
                        );
                    }
                    return Ok(());
                }
            }
            let mut ios = [0u64; 64];
            let mut br = PartitionTier {
                partition: part.cast_mut().cast(),
                data: (ios.as_mut_ptr()).cast(),
                value: off / pay,
                size: (off + len - 1) / pay + 1,
                ..PartitionTier::new(9, 0, rel.cast())
            };
            {
                br.partition_result()?
            };
            let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
            let loop_res = (|| -> Result<(), SiftError> {
                while len > 0 {
                    let mut nr = sift_pg_base::req!(PartitionTier; kind: 9, mode: 1);
                    nr.data = ios.as_mut_ptr().cast();
                    nr.source = page_buf.as_mut_ptr().cast();
                    {
                        nr.partition_result()?
                    };
                    if nr.result_code == 0 {
                        break;
                    }
                    let ip = off % pay;
                    let n = len.min(pay - ip);
                    {
                        ptr::copy_nonoverlapping(
                            page_buf.as_ptr().add(ip as usize),
                            out.cast::<u8>(),
                            n as usize,
                        );
                    }
                    if n == len {
                        {
                            rp_store(part, nr.oid, page_buf.as_ptr())
                        };
                    }
                    out = out.add(n as usize);
                    off += n;
                    len -= n;
                }
                Ok(())
            })();
            let mut er = sift_pg_base::req!(PartitionTier; kind: 9, mode: 2);
            er.data = ios.as_mut_ptr().cast();
            let _ = { er.partition_result() };
            loop_res
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_part_read_single_req_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    req: *const CBlockReq,
    slices: *const CCopySlice,
    dst_base: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut scratch = [0u8; SIFT_PAGE_PAYLOAD];
        let res = (|| -> Result<(), SiftError> {
            let rq = { &*req };
            let data = { read_page_cached_into(rel, part, rq.blkno, &mut scratch)? };
            for s in rq.slice_first..rq.slice_first + rq.slice_count {
                let sl = { &*slices.add(s as usize) };
                {
                    ptr::copy_nonoverlapping(
                        data.add(usize::from(sl.page_off)),
                        dst_base.cast::<u8>().add(sl.dst_off as usize),
                        usize::from(sl.len),
                    );
                }
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
#[derive(Debug)]
pub struct SiftR3PartIosExecSlicesTryArgs {
    pub rel: *mut HostRel,
    pub reqs: *const CBlockReq,
    pub nreqs: u32,
    pub slices: *const CCopySlice,
    pub dst_base: *mut c_char,
    pub part_gen: u64,
    pub part_id: u32,
    pub mode: c_int,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_part_ios_exec_slices_try(
    SiftR3PartIosExecSlicesTryArgs {
        rel,
        reqs,
        nreqs,
        slices,
        dst_base,
        part_gen,
        part_id,
        mode,
        err,
    }: SiftR3PartIosExecSlicesTryArgs,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: reqs.cast_mut().cast(),
        ..PartitionTier::new(10, mode, rel.cast())
    };
    r.oid = nreqs;
    r.block = part_id;
    r.value = part_gen;
    r.data = slices.cast_mut().cast();
    r.source = dst_base.cast();
    unsafe { r.partition(err) }
}
pub unsafe fn sift_r3_wide_note_stream() {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 8, mode: 1);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_wide_note_disk(bytes: u64) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 8, mode: 2, value: bytes);
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_wide_colz_require_try(alg: c_int) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(PartitionTier; kind: 12, mode: alg);
    unsafe { r.partition_result() }
}
pub struct SiftR3WideReadBlockTryArgs<'a0> {
    pub rel: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub stream_id: u32,
    pub bidx: u32,
    pub boff: u32,
    pub take: u32,
    pub dst: *mut c_char,
    pub cache_put: bool,
    pub loader: unsafe extern "C" fn(*mut c_void, *mut c_char, u32) -> u32,
    pub ctx: *mut c_void,
    pub err: &'a0 mut SiftErrBuf,
}
impl core::fmt::Debug for SiftR3WideReadBlockTryArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftR3WideReadBlockTryArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_r3_wide_read_block_try(
    SiftR3WideReadBlockTryArgs {
        rel,
        part,
        stream_id,
        bidx,
        boff,
        take,
        dst,
        cache_put,
        loader,
        ctx,
        err,
    }: SiftR3WideReadBlockTryArgs<'_>,
) -> SiftStatus {
    let ri = unsafe { stor_rel_info(rel, ptr::null_mut()) };
    let hblk = part_header_blk(part);
    let pgen = part_part_gen(part);
    let cacheable = ri.mode != TEMP_RELATION_KIND && hblk != INVALID_BLOCK_NUMBER && pgen != 0;
    let mut r = PartitionTier {
        result_code: i32::from(cache_put),
        oid: hblk,
        block: part_part_id(part),
        part_id: stream_id,
        xid: bidx,
        flags: boff,
        length: take,
        value: pgen,
        partition: dst.cast(),
        data: (loader as *const ()).cast_mut().cast(),
        source: ctx.cast(),
        ..PartitionTier::new(11, i32::from(cacheable), rel.cast())
    };
    unsafe { r.partition(err) }
}
pub unsafe fn sift_r3_cf_cc_note(tag: u8, handled: bool) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 8, result_code: i32::from(handled), oid: u32::from(tag));
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_raise_disk_full_try(msg: *const c_char, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let s = if msg.is_null() {
            "disk full".to_owned()
        } else {
            CStr::from_ptr(msg).to_string_lossy().into_owned()
        };
        unit_to_status(Err(sql_err(b"53100", s, "", "")), err)
    }
}
pub unsafe fn sift_r3_retry_tries() -> c_int {
    stor_globals().result_code
}
/* ---- Part write & Dyn JSONB hooks (f2_storage_pg_part_write.c) ---- */
pub unsafe fn sift_r3_pf_desc_set_exact_mask(
    d: *mut CPartDesc,
    exc_data: *const c_void,
    exc_len: u64,
    has_exc: bool,
) {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 8, mode: 12, result_code: i32::from(has_exc), store: d.cast(), host: exc_data.cast_mut().cast(), value: exc_len);
    unsafe { r.inspect() };
}
pub fn sift_r3_pf_temp_file_limit() -> c_int {
    stor_globals().mode
}
pub unsafe fn sift_r3_pf_relname(rel: *mut HostRel) -> *const c_char {
    unsafe { stor_rel_info(rel, ptr::null_mut()).name.cast() }
}
pub unsafe fn sift_r3_pf_holdoff_count() -> u32 {
    stor_globals().part_id
}
pub unsafe fn sift_r3_pf_point_hit_try(name: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = PartitionTier::new(0, 0, name.cast_mut().cast());
    unsafe { r.read(err) }
}
pub unsafe fn sift_r3_pf_call_fill_try(
    fill: unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char),
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: arg.cast(),
        data: dst.cast(),
        value: off,
        size: len,
        ..PartitionTier::new(1, 0, (fill as *const ()).cast_mut().cast())
    };
    unsafe { r.read(err) }
}
pub unsafe fn sift_r3_pf_write_hdr_xlog_try(
    rel: *mut HostRel,
    hdr_blk: u32,
    page: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess {
        oid: hdr_blk,
        context: page.cast_mut().cast(),
        ..StorageAccess::new(6, 1, rel.cast())
    };
    unsafe { r.access(err) }
}
pub unsafe fn sift_r3_pf_meta_minor_try(
    rel: *mut HostRel,
    out: &mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_r3_meta_resolve_minor(rel, out, err) }
}
pub unsafe fn sift_r3_pf_part_write_cost_try(
    rel: *mut HostRel,
    pages: u64,
    ninline: u32,
    out: *mut u64,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    let listed = pages.saturating_sub(u64::from(ninline));
    let total = 1 + pages + listed.div_ceil(SIFT_EXTLIST_CAP as u64);
    unsafe { *out = sift_maint_page_write_cost(rel, total) };
    SiftStatus::Ok
}
pub unsafe fn sift_r3_pf_admission_accept_try(
    rel: *mut HostRel,
    adm: *const CPartAdmission,
    bytes: u64,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: adm.cast_mut().cast(),
        value: bytes,
        ..PartitionTier::new(2, 0, rel.cast())
    };
    let st = unsafe { r.read(err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.mode != 0 };
    }
    st
}
pub unsafe fn sift_r3_pf_manifest_new_gen_try(
    rel: *mut HostRel,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(new_gen_inner(rel, 1), err) };
    if let Some(g) = v {
        *out = g;
    }
    st
}
#[derive(Debug)]
pub struct SiftR3PfPartAllocTryArgs<'a0, 'a1> {
    pub rel: *mut HostRel,
    pub bulk_tail: bool,
    pub npages: u64,
    pub chunk: u64,
    pub ext: *mut CExtent,
    pub next_out: *mut c_int,
    pub taken_out: *mut c_int,
    pub pre_ext_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_pf_part_alloc_try(
    SiftR3PfPartAllocTryArgs {
        rel,
        bulk_tail,
        npages,
        chunk,
        ext,
        next_out,
        taken_out,
        pre_ext_out,
        err,
    }: SiftR3PfPartAllocTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let mut remaining = npages;
            let mut next: c_int = 0;
            while remaining > 0 && { sift_part_preferred_of(rel) } {
                let mut want = remaining;
                let got =
                    { sift_part_take_preferred(rel, &mut want, chunk, ext.add(next as usize)) };
                next += got;
                {
                    *taken_out = next;
                    *next_out = next;
                }
                remaining = want;
            }
            let mut elig = false;
            if remaining > 0 && next == 0 && bulk_tail {
                let mut er = PartitionTier::new(4, 0, rel.cast());
                {
                    er.read_result()?
                };
                elig = er.mode != 0;
            }
            *pre_ext_out = elig;
            while remaining > 0 && *pre_ext_out {
                let want = remaining.min(chunk) as u32;
                let mut tr = PartitionTier {
                    kind: 5,
                    relation: rel.cast(),
                    partition: ({ ext.add(next as usize) }).cast(),
                    oid: want,
                    ..Default::default()
                };
                {
                    tr.read_result()?
                };
                let ok = tr.mode != 0;
                *pre_ext_out = ok;
                if ok {
                    next += 1;
                    {
                        *next_out = next
                    };
                    remaining -= u64::from(want);
                }
            }
            if remaining > 0 {
                {
                    alloc_stream_into_inner(
                        rel,
                        remaining,
                        chunk as u32,
                        ext,
                        (npages + 1) as c_int,
                        next_out,
                    )?;
                }
            }
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub unsafe fn sift_r3_pf_preagg_cell_counts_try(
    hdr_ver: u16,
    secs: *mut CSecInput,
    nsec: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        oid: u32::from(hdr_ver),
        partition: nsec.cast(),
        ..PartitionTier::new(3, 0, secs.cast())
    };
    unsafe { r.read(err) }
}
pub unsafe fn sift_r3_pf_fsm_alloc_meta_try(
    rel: *mut HostRel,
    guard: *mut sift_abi::HostBuildGuard,
    out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if !guard.is_null() {
        return unsafe {
            sift_pg_base::guard::run_ffi(err, || {
                sift_rs_uncommitted_guard_alloc_meta(guard.cast(), rel, out)
            })
        };
    }
    let (v, st) = unsafe { res_to_status(alloc_meta_page_top_inner(rel), err) };
    if let Some(blk) = v {
        *out = blk;
    }
    st
}
#[derive(Debug)]
pub struct SiftR3PfAbandonQuietArgs {
    pub rel: *mut HostRel,
    pub part_gen: u64,
    pub part_id: u32,
    pub ext: *const CExtent,
    pub n: c_int,
    pub extlist: u32,
    pub nlisted: c_int,
    pub hdr_blk: u32,
    pub note_orphans: bool,
}
pub unsafe fn sift_r3_pf_abandon_quiet(
    SiftR3PfAbandonQuietArgs {
        rel,
        part_gen,
        part_id,
        ext,
        n,
        extlist,
        nlisted,
        hdr_blk,
        note_orphans,
    }: SiftR3PfAbandonQuietArgs,
) {
    unsafe {
        let mut loc = CRelFileLocator {
            spc_oid: 0,
            db_oid: 0,
            rel_number: 0,
        };
        {
            sift_f2d_rel_locator(rel, &mut loc)
        };
        if extlist == INVALID_BLOCK_NUMBER {
            {
                sift_fsm_release_quiet(rel, ext, n, 0)
            };
            if hdr_blk != INVALID_BLOCK_NUMBER {
                {
                    sift_fsm_release_blocks_quiet(rel, &hdr_blk, 1)
                };
            }
        } else {
            let mut pages = ptr::null_mut();
            let mut npages: c_int = 0;
            let mut eb = SiftErrBuf::default();
            let mut exts_unused = ptr::null_mut();
            let st = {
                sift_pg_base::guard::run_ffi(&mut eb, || {
                    sift_rs_extlist_read(crate::manifest::core_ext_vis::SiftRsExtlistReadArgs {
                        rel,
                        head: extlist,
                        part_gen,
                        part_id,
                        n: nlisted,
                        pages: &mut pages,
                        npages: &mut npages,
                        out_ext: (&raw mut exts_unused),
                    })
                })
            };
            if st == SiftStatus::Ok {
                let mut back: Vec<CExtent> =
                    { core::slice::from_raw_parts(ext, n.max(0) as usize) }.to_vec();
                let pg_sl = if pages.is_null() {
                    &[]
                } else {
                    core::slice::from_raw_parts(pages, npages.max(0) as usize)
                };
                back.extend(pg_sl.iter().map(|&start| CExtent { start, nblocks: 1 }));
                if hdr_blk != INVALID_BLOCK_NUMBER {
                    back.push(CExtent {
                        start: hdr_blk,
                        nblocks: 1,
                    });
                }
                if !back.is_empty() {
                    {
                        sift_fsm_release_quiet(rel, back.as_ptr(), back.len() as c_int, 0)
                    };
                }
                if !pages.is_null() {
                    {
                        sift_host_free(pages)
                    };
                }
                if !exts_unused.is_null() {
                    {
                        sift_host_free(exts_unused)
                    };
                }
            } else {
                {
                    sift_fsm_note_orphans((&raw const loc))
                };
            }
        }
        if note_orphans {
            {
                sift_fsm_note_orphans((&raw const loc))
            };
        }
    }
}
#[derive(Debug)]
pub struct SiftR3PfBulkOpenTryArgs<'a0, 'a1, 'a2> {
    pub rel: *mut HostRel,
    pub ext: *const CExtent,
    pub next: c_int,
    pub pre_ext: bool,
    pub bulk_tail: bool,
    pub bw_out: &'a0 mut *mut c_void,
    pub run_out: &'a1 mut *mut c_void,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_r3_pf_bulk_open_try(
    SiftR3PfBulkOpenTryArgs {
        rel,
        ext,
        next,
        pre_ext,
        bulk_tail,
        bw_out,
        run_out,
        err,
    }: SiftR3PfBulkOpenTryArgs<'_, '_, '_>,
) -> SiftStatus {
    *bw_out = ptr::null_mut();
    *run_out = ptr::null_mut();
    let mut r = PartitionTier {
        result_code: i32::from(pre_ext),
        count: i32::from(bulk_tail),
        partition: ext.cast_mut().cast(),
        ..PartitionTier::new(6, next, rel.cast())
    };
    let st = unsafe { r.read(err) };
    if st == SiftStatus::Ok {
        *bw_out = r.data.cast();
        *run_out = r.source;
    }
    st
}
pub unsafe fn sift_r3_pf_bulk_page_try(
    bw: *mut c_void,
    run: *mut c_void,
    blk: u32,
    fresh_out: &mut bool,
    page_out: &mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        oid: blk,
        partition: run.cast(),
        ..PartitionTier::new(7, 0, bw.cast())
    };
    let st = unsafe { r.read(err) };
    if st == SiftStatus::Ok {
        *fresh_out = r.mode != 0;
        *page_out = r.data.cast();
    }
    st
}
pub unsafe fn sift_r3_pf_bulk_run_write_try(
    run: *mut c_void,
    blk: u32,
    page: *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        oid: blk,
        partition: page.cast(),
        ..PartitionTier::new(8, 0, run.cast())
    };
    unsafe { r.read(err) }
}
pub unsafe fn sift_r3_pf_bulk_n(bw: *const c_void) -> c_int {
    let mut r = sift_pg_base::req!(StoreLayout; kind: 8, mode: 5, store: bw.cast_mut().cast());
    unsafe { r.inspect() };
    r.value as c_int
}
pub unsafe fn sift_r3_pf_bulk_finish_try(
    bw: *mut c_void,
    run: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: run.cast(),
        ..PartitionTier::new(9, 0, bw.cast())
    };
    unsafe { r.read(err) }
}
pub unsafe fn sift_r3_pf_bulk_abort(bw: *mut c_void, run: *mut c_void, holdoff: u32) {
    if !bw.is_null() {
        let mut r =
            sift_pg_base::req!(StoreLayout; kind: 8, mode: 3, oid: holdoff, store: bw.cast());
        unsafe {
            r.inspect();
            sift_host_free(bw);
        }
    }
    if !run.is_null() {
        let mut r = sift_pg_base::req!(StoreLayout; kind: 8, mode: 4, store: run.cast());
        unsafe { r.inspect() };
    }
}
pub unsafe fn sift_r3_pf_page_expect_try(
    rel: *mut HostRel,
    page: *const c_char,
    blk: u32,
    ptype: u16,
    part_gen: u64,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: page.cast_mut().cast(),
        ..PartitionTier::new(10, 0, rel.cast())
    };
    r.oid = blk;
    r.block = u32::from(ptype);
    r.part_id = part_id;
    r.value = part_gen;
    unsafe { r.read(err) }
}
pub unsafe fn sift_r3_pf_tier_host_open_try(
    rel: *mut HostRel,
    d: *const CPartDesc,
    img_out: *mut *mut c_char,
    len_out: *mut u32,
    remote_out: *mut *mut c_void,
    part_id_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut r = PartitionTier {
            kind: 3,
            relation: rel.cast(),
            value: { (*d).part_gen },
            ..Default::default()
        };
        let st = { r.tier(err) };
        if st == SiftStatus::Ok {
            {
                *img_out = r.partition.cast();
                *len_out = r.oid;
                *remote_out = r.data.cast();
                *part_id_out = r.block;
            }
        }
        st
    }
}
pub unsafe fn sift_r3_pf_write_moved_hdr_page_try(
    rel: *mut HostRel,
    blk: u32,
    page: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = StorageAccess {
        context: page.cast_mut().cast(),
        oid: blk,
        ..StorageAccess::new(7, 1, rel.cast())
    };
    unsafe { r.access(err) }
}
pub unsafe fn sift_r3_pf_buffile_write_try(
    bf: *mut sift_abi::HostBufFile,
    src: *const u8,
    len: usize,
    fileno: &mut c_int,
    off: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = PartitionTier {
        partition: src.cast_mut().cast(),
        value: len as u64,
        ..PartitionTier::new(11, 0, bf.cast())
    };
    let st = unsafe { r.read(err) };
    if st == SiftStatus::Ok {
        *fileno = r.mode;
        *off = r.position;
    }
    st
}
