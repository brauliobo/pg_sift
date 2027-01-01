use crate::cube::abi::Section;
use crate::f2::consts::{SEC_SCOPE_COW_DIR, SIFT_PART_HDR_SIZE};
use crate::f2::preagg::derived::abi::SiftDerivedRecord;
use crate::f2::scope::common::SIFT_SEC_FLAG_REQUIRED;
use crate::host::maxalign64 as maxalign;
use crate::preagg::derived::abi::SiftDerivedBuild;
use crate::scope::store::Phase;
use crate::scope::store::chunk::cow::{
    CScopeCowDir, CScopeCowSpan, encode_directory, open_directory, sift_scope_cow_size,
};
use crate::scope::store::chunk::cow_plan::{cow_dir_write_cost_rs, sift_rs_f2b_cow_write_from};
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, range_within};
use crate::scope::store::delta::journal::journal_header;
use crate::scope::store::pg::part_manifest::open_derived_part;
use crate::scope::store::pg_leaf::{
    count_cow_bytes, sift_pg_frozen_fxid, sift_pg_maint_can_write_since, sift_pg_maint_objects,
    sift_pg_manifest_new_gen, sift_pg_part_open, sift_pg_part_read_sec_bytes, sift_pg_part_section,
    sift_pg_part_set_read_page_if_unset, sift_pg_part_write_cost, sift_pg_part_write_one, sift_pg_seg_corrupt,
};
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
use crate::scope::store::{INVALID_BLOCK_NUMBER, SEC_SCOPE_HDR, SIFT_PAGE_PAYLOAD};
use crate::shared::CSecInput;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::format::SIFT_PART_FLAG_SCOPE;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::mcxt::host_mcxt_delete;

use crate::scope::store::common::mcxt_create_child;
unsafe fn with_directory_context<T>(
    name: &core::ffi::CStr,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    unsafe {
        let cx = mcxt_create_child(name, false)?;
        let prev = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let result = f();
        drop(prev);
        let deleted = host_mcxt_delete(cx);
        result.and_then(|v| deleted.map(|()| v))
    }
}
#[inline]
const fn payload_pages(len: u64) -> u64 {
    let p = SIFT_PAGE_PAYLOAD as u64;
    if len == 0 { 0 } else { len.div_ceil(p) }
}

unsafe fn cow_payload_sec(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    span: &CScopeCowSpan,
) -> Result<*const CSiftSecDirEntry, SiftError> {
    unsafe {
        let sec = sift_pg_part_section(part, span.tag);
        let len = if span.part_len > 0 { u64::from(span.part_len) } else { span.len };
        if sec.is_null() {
            sift_pg_seg_corrupt(rel.as_ptr(), span.part_gen, c"Invalid scope chunk payload.".as_ptr())?;
            return Err(sift_host::SiftError::corrupt_index("Invalid scope chunk payload."));
        }
        let sec_len = (*sec).len;
        if sec_len != len || !range_within(u64::from(span.part_off), span.len, len) {
            sift_pg_seg_corrupt(rel.as_ptr(), span.part_gen, c"Invalid scope chunk payload.".as_ptr())?;
            return Err(sift_host::SiftError::corrupt_index("Invalid scope chunk payload."));
        }
        Ok(sec)
    }
}

unsafe fn cow_span_part(
    r: &mut CScopeChunkReader,
    s: &CScopeCowSpan,
) -> Result<*mut sift_pg_col::host::types::CSiftPart, SiftError> {
    unsafe {
        let slot = &mut *r.cow_parts.add(s.part_slot as usize);
        if slot.is_null() {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(r.cx);
            let opened = sift_pg_part_open(
                r.rel
                    .cast::<sift_abi::HostRel>()
                    .as_ref()
                    .ok_or_else(|| sift_host::SiftError::invariant("summary relation is not open"))?,
                s.header_blk,
                s.part_gen,
            )?
            .as_ptr();
            if !r.verify && !r.cow_read_page.is_null() {
                sift_pg_part_set_read_page_if_unset(opened, r.cow_read_page, 15);
            }
            *slot = opened;
        }
        Ok(*slot)
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_reader_read(
    r: &mut CScopeChunkReader,
    mut off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    unsafe {
        Phase::SpanIndex.visit();
        Phase::ScopeCowRead.visit();
        let mut len = dst.len() as u64;
        let dir = &*r.cow;
        let spans = {
            let ptr: *const CScopeCowSpan = r.cow.add(1).cast();
            sift_pg_base::guard::opt_slice(ptr, dir.n as usize)
        };
        if !range_within(off, len, dir.len) {
            let part_gen = (*r.part).hdr().part_gen;
            return sift_pg_seg_corrupt(r.rel, part_gen, c"Scope chunk read out of range.".as_ptr());
        }
        let lo = spans.partition_point(|s| s.off + s.len <= off);
        let mut external = if lo > 0 { *r.cow_ends.add(lo - 1) } else { 0 };
        let mut to = dst;
        for (i, s) in spans.iter().enumerate().skip(lo) {
            if len == 0 {
                break;
            }
            if off < s.off {
                let n = len.min(s.off - off);
                sift_pg_part_read_sec_bytes(
                    r.rel.cast::<sift_abi::HostRel>().as_ref(),
                    r.part,
                    r.sec.cast::<CSiftSecDirEntry>(),
                    off - external,
                    n,
                    to.as_mut_ptr(),
                )?;
                off += n;
                len -= n;
                to = &mut to[n as usize..];
            }
            if len > 0 && off < s.off + s.len {
                let n = len.min(s.off + s.len - off);
                let part = cow_span_part(r, s)?;
                let sec = cow_payload_sec(&*r.rel, &*part, s)?;
                sift_pg_part_read_sec_bytes(
                    r.rel.cast::<sift_abi::HostRel>().as_ref(),
                    part,
                    sec,
                    u64::from(s.part_off) + (off - s.off),
                    n,
                    to.as_mut_ptr(),
                )?;
                off += n;
                len -= n;
                to = &mut to[n as usize..];
            }
            external = *r.cow_ends.add(i);
        }
        if len > 0 {
            sift_pg_part_read_sec_bytes(
                r.rel.cast::<sift_abi::HostRel>().as_ref(),
                r.part,
                r.sec.cast::<CSiftSecDirEntry>(),
                off - external,
                len,
                to.as_mut_ptr(),
            )?;
        }
        Ok(())
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_same_payload(
    old_ptr: &mut CScopeChunkReader,
    s_ptr: &CScopeCowSpan,
    packed: Section<'_>,
    packed_off: u64,
) -> Result<bool, SiftError> {
    let mut same = true;
    unsafe {
        let (old, s) = (&mut *old_ptr, &*s_ptr);
        let rel = old.rel;
        let part = cow_span_part(old, s)?;
        let sec = cow_payload_sec(sift_pg_base::pg::held(rel), &*part, s)?;
        let mut a = [0u8; BLCKSZ];
        let mut b = [0u8; BLCKSZ];
        for off in (0..s.len).step_by(BLCKSZ) {
            let n = (s.len - off).min(BLCKSZ as u64);
            sift_pg_part_read_sec_bytes(
                rel.cast::<sift_abi::HostRel>().as_ref(),
                part,
                sec,
                u64::from(s.part_off) + off,
                n,
                a.as_mut_ptr().cast(),
            )?;
            packed.read_into(packed_off + off, &mut b[..n as usize])?;
            if a[..n as usize] != b[..n as usize] {
                same = false;
                break;
            }
        }
        Ok(same)
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_batch_cost(rel: &HostRel, len: u64) -> u64 {
    let room = (SIFT_PAGE_PAYLOAD as u64) - maxalign((SIFT_PART_HDR_SIZE + size_of::<CSiftSecDirEntry>()) as u64);
    let npages = if maxalign(len) <= room { 0 } else { payload_pages(len) };
    let ninline = (room / (size_of::<CSiftExtent>() as u64)) as u32;
    unsafe { sift_pg_part_write_cost(rel, npages, ninline) }
}

struct CowBatchIn<'a> {
    packed: Section<'a>,
    rel: *mut HostRel,
    src_dir: *const CScopeCowDir,
    parts: *mut *mut sift_pg_col::host::types::CSiftPart,
    idxs: *const u32,
    cur: u32,
    cur_off: u64,
}

unsafe fn read_batch_into(
    b: &mut CowBatchIn<'_>,
    mut off: u64,
    mut len: u64,
    mut to: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        if off < b.cur_off {
            b.cur = 0;
            b.cur_off = 0;
        }
        let spans = b.src_dir.add(1).cast::<CScopeCowSpan>();
        while len > 0 {
            let mut s = &*spans.add(*b.idxs.add(b.cur as usize) as usize);
            while b.cur_off + s.len <= off {
                b.cur_off += s.len;
                b.cur += 1;
                s = &*spans.add(*b.idxs.add(b.cur as usize) as usize);
            }
            let in_span = off - b.cur_off;
            let take = len.min(s.len - in_span);
            if s.part_gen == 0 {
                b.packed.read_into(s.off + in_span, opt_slice_mut(to, take as usize))?;
            } else {
                let slot = &mut *b.parts.add(s.part_slot as usize);
                if slot.is_null() {
                    *slot = sift_pg_part_open(
                        b.rel
                            .cast::<sift_abi::HostRel>()
                            .as_ref()
                            .ok_or_else(|| sift_host::SiftError::invariant("summary relation is not open"))?,
                        s.header_blk,
                        s.part_gen,
                    )?
                    .as_ptr();
                }
                let sec = cow_payload_sec(&*b.rel, &**slot, s)?;
                sift_pg_part_read_sec_bytes(
                    b.rel.cast::<sift_abi::HostRel>().as_ref(),
                    *slot,
                    sec,
                    u64::from(s.part_off) + in_span,
                    take,
                    to.cast(),
                )?;
            }
            off += take;
            len -= take;
            to = to.add(take as usize);
        }
        Ok(())
    }
}

unsafe extern "C" fn cow_read_batch_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_char) {
    unsafe {
        let b = &mut *arg.cast::<CowBatchIn<'_>>();
        let rel = b.rel;
        crate::pg_result(rel, || read_batch_into(b, off, len, dst.cast::<u8>()));
    }
}

pub(crate) unsafe fn sift_f2b_hook_cow_flush_batch(
    rel: &HostRel,
    build: *mut sift_abi::HostBuildGuard,
    packed: Section<'_>,
    src_dir: &CScopeCowDir,
    parts_cache: &mut [*mut sift_pg_col::host::types::CSiftPart],
    dir: *mut CScopeCowDir,
    tag: u16,
    idxs: &[u32],
    len: u64,
) -> Result<(), SiftError> {
    let nb = idxs.len() as u32;
    unsafe {
        let mut part_gen = 0u64;
        sift_pg_manifest_new_gen(rel.as_ptr(), 1, &mut part_gen)?;
        let mut input = CowBatchIn {
            packed,
            rel: rel.as_ptr(),
            src_dir,
            parts: parts_cache.as_mut_ptr(),
            idxs: idxs.as_ptr(),
            cur: 0,
            cur_off: 0,
        };
        let room = (SIFT_PAGE_PAYLOAD as u64) - maxalign((SIFT_PART_HDR_SIZE + size_of::<CSiftSecDirEntry>()) as u64);
        let mut inline_buf: Vec<u8> = Vec::new();
        let (data_ptr, fill_fn): (*const c_void, Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>) =
            if maxalign(len) <= room {
                inline_buf.resize(len as usize, 0);
                read_batch_into(&mut input, 0, len, inline_buf.as_mut_ptr())?;
                (inline_buf.as_ptr().cast(), None)
            } else {
                (ptr::null(), Some(cow_read_batch_cb))
            };
        let mut desc: CSiftPartDesc = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_pg_part_write_one(
            rel,
            part_gen,
            tag,
            SIFT_SEC_FLAG_REQUIRED,
            data_ptr.cast(),
            len,
            fill_fn,
            (&raw mut input).cast(),
            (&raw mut desc).cast(),
        )?;
        (*build.cast::<SiftDerivedBuild<'_>>()).guard.track_part(&*(&raw const desc).cast(), 0)?;
        sift_pg_maint_objects(desc.nbytes);
        count_cow_bytes(desc.nbytes);
        let (mut part_off, first_idx) = (0u64, idxs[0]);
        let idxs_s = idxs;
        for k in 0..(nb as usize) {
            let s = &mut *dir.add(1).cast::<CScopeCowSpan>().add(idxs_s[k] as usize);
            s.part_gen = desc.part_gen;
            s.part_bytes = desc.nbytes;
            s.header_blk = desc.header_blk;
            s.part_off = part_off as u32;
            s.part_slot = first_idx;
            s.part_len = len as u32;
            part_off += s.len;
        }
        Ok(())
    }
}

struct OldHdrSrc {
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSiftSecDirEntry,
}

unsafe extern "C" fn fill_old_hdr_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_char) {
    unsafe {
        let src = &*arg.cast::<OldHdrSrc>();
        crate::pg_result(src.rel, || {
            sift_pg_part_read_sec_bytes(
                src.rel.cast::<sift_abi::HostRel>().as_ref(),
                src.part,
                src.sec,
                off,
                len,
                dst.cast(),
            )
        });
    }
}

pub(crate) unsafe fn repack(
    rel: &HostRel,
    build: *mut sift_abi::HostBuildGuard,
    root: &mut crate::shared::SiftPartDesc,
    publication_cost: u64,
    started: u64,
) -> Result<bool, SiftError> {
    unsafe {
        with_directory_context(c"sift scope cow repack", || {
            let old_part = open_derived_part(rel, root)?.as_ptr();
            let hdr_sec = sift_pg_part_section(&*old_part, SEC_SCOPE_HDR);
            let Some(dir) = open_directory(Some(rel), &*old_part)? else { return Ok(true) };
            let old_dir = dir.raw;
            let n = dir.spans.len() as u32;
            if n == 0 {
                return Ok(true);
            }
            let (need, batch_cost) = cow_dir_write_cost_rs(rel, &*old_dir)?;
            if !need {
                return Ok(true);
            }
            let dir_size = sift_scope_cow_size(n);
            let hdr_len = (*hdr_sec).len;
            let ninline = ((SIFT_PAGE_PAYLOAD - SIFT_PART_HDR_SIZE - 2 * size_of::<CSecInput>())
                / size_of::<CSiftExtent>()) as u32;
            let cost = publication_cost
                + batch_cost
                + sift_pg_part_write_cost(rel, payload_pages(hdr_len + maxalign(dir_size)), ninline);
            if !sift_pg_maint_can_write_since(cost, true, started) {
                return Ok(false);
            }
            let mut dir = ptr::null_mut::<CScopeCowDir>();
            crate::call_host_ptr(|err| {
                dir = crate::f2::scope::store::common::host_alloc_cur(dir_size as usize, false, err)
                    .cast::<CScopeCowDir>();
                if dir.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
            })?;
            sift_pg_base::guard::copy_opt(old_dir.cast::<u8>(), dir.cast::<u8>(), dir_size as usize);
            sift_rs_f2b_cow_write_from(rel, build, Section::EMPTY, old_dir, dir)?;
            let (enc_ptr, enc_len) = encode_directory(dir)?;
            let mut new_gen = 0u64;
            sift_pg_manifest_new_gen(rel.as_ptr(), 1, &mut new_gen)?;
            let mut hdr_src = OldHdrSrc { rel: rel.as_ptr(), part: old_part, sec: hdr_sec };
            let secs = [
                CSecInput {
                    tag: SEC_SCOPE_HDR,
                    flags: SIFT_SEC_FLAG_REQUIRED,
                    _pad0: 0,
                    data: ptr::null(),
                    len: hdr_len,
                    inline_in_header: false,
                    _pad1: [0; 7],
                    fill: Some(fill_old_hdr_cb),
                    fill_arg: (&raw mut hdr_src).cast(),
                },
                CSecInput {
                    tag: SEC_SCOPE_COW_DIR,
                    flags: SIFT_SEC_FLAG_REQUIRED,
                    _pad0: 0,
                    data: enc_ptr.cast(),
                    len: enc_len,
                    inline_in_header: false,
                    _pad1: [0; 7],
                    fill: None,
                    fill_arg: ptr::null_mut(),
                },
            ];
            let nrows = (*old_part).hdr().nrows as u32;
            let mut sref = CSiftManifestScopeRef::default();
            sift_rs_f2b_write_sections(
                rel,
                0,
                secs.as_ptr(),
                2,
                new_gen,
                nrows,
                core::ptr::from_mut(root).cast(),
                &mut sref,
            )
            .map(|()| true)
        })
    }
}
pub(crate) unsafe fn link(
    rel: &HostRel,
    root: &crate::shared::SiftPartDesc,
    staging: Option<&crate::shared::SiftPartDesc>,
    build: &mut SiftDerivedBuild<'_>,
) -> Result<(), SiftError> {
    let mut p1 = unsafe { open_derived_part(rel, root) }?.as_ptr();
    let frozen = sift_pg_frozen_fxid();
    if let Some(dj) = journal_header(rel, unsafe { &*p1 })? {
        let mut base_rec: SiftDerivedRecord = sift_pg_base::zero::FromZeros::new_zeroed();
        base_rec.link.src_gen = dj.base_part_gen + 1;
        base_rec.link.derived_gen = dj.base_part_gen;
        base_rec.part.part_gen = dj.base_part_gen;
        base_rec.part.header_blk = dj.base_header_blk;
        base_rec.part.nbytes = u64::from(dj.base_nbytes);
        base_rec.part.flags = SIFT_PART_FLAG_SCOPE as u16;
        base_rec.part.dv_blk = INVALID_BLOCK_NUMBER;
        base_rec.part.col_delta_blk = INVALID_BLOCK_NUMBER;
        base_rec.part.min_xid = frozen;
        base_rec.part.max_xid = frozen;
        build.append(&base_rec, false)?;
        p1 = unsafe { sift_pg_part_open(rel, dj.base_header_blk, dj.base_part_gen) }?.as_ptr();
    }
    let mut all_spans = Vec::new();
    unsafe {
        if let Some(dir) = open_directory(Some(rel), &*p1)? {
            all_spans.extend_from_slice(dir.spans);
        }
        if let Some(stage) = staging {
            let p2 = open_derived_part(rel, stage)?.as_ptr();
            if let Some(dir) = open_directory(Some(rel), &*p2)? {
                all_spans.extend_from_slice(dir.spans);
            }
        }
        sift_host::sort::sort_unstable_by_key(&mut all_spans[..], |s| s.part_gen);
        let mut last_gen = 0u64;
        for s in &all_spans {
            if s.part_gen == last_gen {
                continue;
            }
            last_gen = s.part_gen;
            let mut rec = SiftDerivedRecord::default();
            rec.link.src_gen = s.part_gen + 1;
            rec.link.derived_gen = s.part_gen;
            rec.part.part_gen = s.part_gen;
            rec.part.header_blk = s.header_blk;
            rec.part.nbytes = s.part_bytes;
            rec.part.dv_blk = INVALID_BLOCK_NUMBER;
            rec.part.col_delta_blk = INVALID_BLOCK_NUMBER;
            rec.part.min_xid = frozen;
            rec.part.max_xid = frozen;
            build.append(&rec, false)?;
        }
    }
    Ok(())
}

pub(crate) unsafe fn inspect_directory<T>(
    rel: &HostRel,
    root: &crate::shared::SiftPartDesc,
    inspect: impl FnOnce(&[CScopeCowSpan]) -> T,
) -> Result<T, SiftError> {
    unsafe {
        with_directory_context(c"sift scope cow inspect", || {
            let part = open_derived_part(rel, root)?.as_ptr();
            let dir = open_directory(Some(rel), &*part)?;
            Ok(inspect(dir.map_or(&[], |d| d.spans)))
        })
    }
}
pub(crate) fn sift_f2b_phase_visit_cow_span_index() {
    Phase::SpanIndex.visit();
}
