use crate::f2::consts::{SEC_SCOPE_COW_DIR, SIFT_PART_HDR_SIZE};
use crate::f2::cube::abi::SiftScopeWriteC;
use crate::f2::preagg::derived::abi::SiftDerivedRecord;
use crate::f2::scope::common::SIFT_SEC_FLAG_REQUIRED;
use crate::scope::store::Phase;
use crate::scope::store::chunk::cow::{
    CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_encode, sift_rs_f2b_cow_open, sift_scope_cow_size,
};
use crate::scope::store::chunk::cow_plan::{cow_dir_write_cost_rs, sift_rs_f2b_cow_write_from};
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, range_within};
use crate::scope::store::delta::journal::sift_rs_f2b_dj_read_hdr;
use crate::scope::store::pg_leaf::{
    PartHdrPrefix, count_cow_bytes, sift_host_current_mcxt, sift_host_pg_mcxt_delete,
    sift_pg_call_sec_read_raw, sift_pg_derived_append, sift_pg_frozen_fxid,
    sift_pg_maint_can_write_since, sift_pg_maint_objects, sift_pg_manifest_new_gen,
    sift_pg_mcxt_create, sift_pg_mcxt_switch, sift_pg_part_header_blk, sift_pg_part_open,
    sift_pg_part_open_desc, sift_pg_part_read_sec, sift_pg_part_read_sec_bytes,
    sift_pg_part_section, sift_pg_part_set_read_page_if_unset, sift_pg_part_write_cost,
    sift_pg_part_write_one, sift_pg_seg_corrupt, sift_pg_uncommitted_track_part,
};
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
use crate::scope::store::{
    CScopeDeltaJournalHdr, INVALID_BLOCK_NUMBER, MAX_ALLOC_SIZE, SEC_SCOPE_HDR, SIFT_PAGE_PAYLOAD,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::format::SIFT_PART_FLAG_SCOPE;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::frame::pg_rs_call;
pub(crate) unsafe fn enter_mcxt(
    name: *const c_char,
    small: bool,
    err: &mut SiftErrBuf,
) -> Result<(*mut HostMemCtx, *mut HostMemCtx), SiftStatus> {
    unsafe {
        let mut cx = ptr::null_mut();
        let cur = sift_host_current_mcxt();
        crate::check_status(sift_pg_mcxt_create(cur, name, small, &mut cx, err))?;
        let prev = sift_pg_mcxt_switch(cx);
        Ok((cx, prev))
    }
}
use crate::host::maxalign64 as maxalign;
use crate::shared::CSecInput;
#[inline]
const fn payload_pages(len: u64) -> u64 {
    let p = SIFT_PAGE_PAYLOAD as u64;
    if len == 0 { 0 } else { len.div_ceil(p) }
}
unsafe fn cow_payload_sec(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    span: &CScopeCowSpan,
    err: &mut SiftErrBuf,
) -> Result<*const CSiftSecDirEntry, SiftStatus> {
    unsafe {
        let sec = sift_pg_part_section(part, span.tag);
        let len = if span.part_len > 0 {
            u64::from(span.part_len)
        } else {
            span.len
        };
        if sec.is_null() {
            return Err(crate::status_of(
                err,
                sift_pg_seg_corrupt(rel, span.part_gen, c"Invalid scope chunk payload.".as_ptr()),
            ));
        }
        let sec_len = (*sec).len;
        if sec_len != len || !range_within(u64::from(span.part_off), span.len, len) {
            return Err(crate::status_of(
                err,
                sift_pg_seg_corrupt(rel, span.part_gen, c"Invalid scope chunk payload.".as_ptr()),
            ));
        }
        Ok(sec)
    }
}
unsafe fn cow_span_part(
    r: &mut CScopeChunkReader,
    s: &CScopeCowSpan,
    err: &mut SiftErrBuf,
) -> Result<*mut sift_pg_col::host::types::CSiftPart, SiftStatus> {
    unsafe {
        let slot = &mut *r.cow_parts.add(s.part_slot as usize);
        if slot.is_null() {
            let prev = sift_pg_mcxt_switch(r.cx);
            let mut opened = ptr::null_mut();
            let st = crate::status_of(
                err,
                sift_pg_part_open(r.rel, s.header_blk, s.part_gen, 0, &mut opened),
            );
            if st == SiftStatus::Ok && !r.verify && !r.cow_read_page.is_null() {
                sift_pg_part_set_read_page_if_unset(opened, r.cow_read_page, 15);
            }
            let _ = sift_pg_mcxt_switch(prev);
            if st != SiftStatus::Ok {
                return Err(st);
            }
            *slot = opened;
        }
        Ok(*slot)
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_open_raw(
    rel: *mut HostRel,
    root: *const sift_pg_col::host::types::CSiftPart,
    data_sec: *const CSiftSecDirEntry,
    root_gen_out: &mut u64,
    root_blk_out: &mut u32,
    data_len_out: &mut u64,
    sec_len_out: &mut u64,
    raw_out: &mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *raw_out = ptr::null_mut();
        let sec = sift_pg_part_section(root, SEC_SCOPE_COW_DIR);
        if sec.is_null() {
            return Ok(());
        }
        let (sec_len, root_gen) = ((*sec).len, (*root.cast::<PartHdrPrefix>()).part_gen);
        if sec_len < sift_scope_cow_size(0)
            || sec_len > (MAX_ALLOC_SIZE as u64)
            || data_sec.is_null()
        {
            return sift_pg_seg_corrupt(
                rel,
                root_gen,
                c"Invalid scope chunk directory size.".as_ptr(),
            );
        }
        let (mut bytes, mut ptr_c) = (0u64, ptr::null_mut());
        sift_pg_part_read_sec(rel, root, SEC_SCOPE_COW_DIR, &mut bytes, &mut ptr_c)?;
        *root_gen_out = root_gen;
        *root_blk_out = sift_pg_part_header_blk(root);
        *data_len_out = (*data_sec).len;
        *sec_len_out = sec_len;
        *raw_out = ptr_c.cast::<u8>();
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_reader_read(
    r_ptr: *mut CScopeChunkReader,
    mut off: u64,
    mut len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        Phase::SpanIndex.visit();
        Phase::ScopeCowRead.visit();
        let r = &mut *r_ptr;
        let dir = &*r.cow;
        let spans = slice::from_raw_parts(r.cow.add(1).cast::<CScopeCowSpan>(), dir.n as usize);
        if !range_within(off, len, dir.len) {
            let part_gen = (*r.part.cast::<PartHdrPrefix>()).part_gen;
            return crate::status_of(
                err,
                sift_pg_seg_corrupt(r.rel, part_gen, c"Scope chunk read out of range.".as_ptr()),
            );
        }
        let lo = spans.partition_point(|s| s.off + s.len <= off);
        let mut external = if lo > 0 { *r.cow_ends.add(lo - 1) } else { 0 };
        let mut to = dst.cast::<u8>();
        for (i, s) in spans.iter().enumerate().skip(lo) {
            if len == 0 {
                break;
            }
            if off < s.off {
                let n = len.min(s.off - off);
                crate::try_status!(crate::status_of(
                    err,
                    sift_pg_part_read_sec_bytes(
                        r.rel,
                        r.part,
                        r.sec.cast::<CSiftSecDirEntry>(),
                        off - external,
                        n,
                        to.cast()
                    )
                ));
                off += n;
                len -= n;
                to = to.add(n as usize);
            }
            if len > 0 && off < s.off + s.len {
                let n = len.min(s.off + s.len - off);
                let part = match cow_span_part(r, s, err) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                let sec = match cow_payload_sec(r.rel, part, s, err) {
                    Ok(sc) => sc,
                    Err(st) => return st,
                };
                crate::try_status!(crate::status_of(
                    err,
                    sift_pg_part_read_sec_bytes(
                        r.rel,
                        part,
                        sec,
                        u64::from(s.part_off) + (off - s.off),
                        n,
                        to.cast()
                    )
                ));
                off += n;
                len -= n;
                to = to.add(n as usize);
            }
            external = *r.cow_ends.add(i);
        }
        if len > 0 {
            return crate::status_of(
                err,
                sift_pg_part_read_sec_bytes(
                    r.rel,
                    r.part,
                    r.sec.cast::<CSiftSecDirEntry>(),
                    off - external,
                    len,
                    to.cast(),
                ),
            );
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_cow_plan_read_packed(
    packed: *const SiftScopeWriteC,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let w = &*packed;
        sift_pg_call_sec_read_raw(w.read, w.arg, off, len, dst.cast())
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_same_payload(
    old_ptr: *mut CScopeChunkReader,
    s_ptr: *const CScopeCowSpan,
    packed: *const c_void,
    packed_off: u64,
    same_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *same_out = true;
        let (old, s) = (&mut *old_ptr, &*s_ptr);
        let rel = old.rel;
        let part = match cow_span_part(old, s, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        let sec = match cow_payload_sec(rel, part, s, err) {
            Ok(sc) => sc,
            Err(st) => return st,
        };
        let mut a = [0u8; BLCKSZ];
        let mut b = [0u8; BLCKSZ];
        let mut off = 0u64;
        while off < s.len {
            let n = (s.len - off).min(BLCKSZ as u64);
            crate::try_status!(crate::status_of(
                err,
                sift_pg_part_read_sec_bytes(
                    rel,
                    part,
                    sec,
                    u64::from(s.part_off) + off,
                    n,
                    a.as_mut_ptr().cast()
                )
            ));
            crate::try_status!(crate::status_of(
                err,
                sift_f2b_hook_cow_plan_read_packed(
                    packed.cast(),
                    packed_off + off,
                    n,
                    b.as_mut_ptr()
                )
            ));
            if a[..n as usize] != b[..n as usize] {
                *same_out = false;
                break;
            }
            off += n;
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_cow_batch_cost(rel: *mut HostRel, len: u64) -> u64 {
    let room = (SIFT_PAGE_PAYLOAD as u64)
        - maxalign((SIFT_PART_HDR_SIZE + size_of::<CSiftSecDirEntry>()) as u64);
    let npages = if maxalign(len) <= room {
        0
    } else {
        payload_pages(len)
    };
    let ninline = (room / (size_of::<CSiftExtent>() as u64)) as u32;
    unsafe { sift_pg_part_write_cost(rel, npages, ninline) }
}
struct CowBatchIn {
    packed: *const c_void,
    rel: *mut HostRel,
    src_dir: *const CScopeCowDir,
    parts: *mut *mut sift_pg_col::host::types::CSiftPart,
    idxs: *const u32,
    cur: u32,
    cur_off: u64,
}
unsafe fn read_batch_into(
    b: &mut CowBatchIn,
    mut off: u64,
    mut len: u64,
    mut to: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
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
            let st = if s.part_gen == 0 {
                crate::status_of(
                    err,
                    sift_f2b_hook_cow_plan_read_packed(b.packed.cast(), s.off + in_span, take, to),
                )
            } else {
                let slot = &mut *b.parts.add(s.part_slot as usize);
                let st_o = if slot.is_null() {
                    crate::status_of(
                        err,
                        sift_pg_part_open(b.rel, s.header_blk, s.part_gen, 0, slot),
                    )
                } else {
                    SiftStatus::Ok
                };
                if st_o != SiftStatus::Ok {
                    st_o
                } else {
                    match cow_payload_sec(b.rel, *slot, s, err) {
                        Ok(sec) => crate::status_of(
                            err,
                            sift_pg_part_read_sec_bytes(
                                b.rel,
                                *slot,
                                sec,
                                u64::from(s.part_off) + in_span,
                                take,
                                to.cast(),
                            ),
                        ),
                        Err(e) => e,
                    }
                }
            };
            sift_pg_base::try_status!(st);
            off += take;
            len -= take;
            to = to.add(take as usize);
        }
        SiftStatus::Ok
    })
}
unsafe extern "C" fn cow_read_batch_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_char) {
    unsafe {
        let b = &mut *arg.cast::<CowBatchIn>();
        let rel = b.rel;
        pg_rs_call(rel, |eb| {
            crate::status_of(eb, read_batch_into(b, off, len, dst.cast::<u8>()))
        });
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_flush_batch(
    rel: *mut HostRel,
    build: *mut sift_abi::HostBuildGuard,
    packed: *const c_void,
    src_dir: *const CScopeCowDir,
    parts_cache: *mut *mut sift_pg_col::host::types::CSiftPart,
    dir: *mut CScopeCowDir,
    tag: u16,
    idxs: *const u32,
    nb: u32,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut part_gen = 0u64;
        crate::try_status!(crate::status_of(
            err,
            sift_pg_manifest_new_gen(rel, 1, &mut part_gen)
        ));
        let mut input = CowBatchIn {
            packed,
            rel,
            src_dir,
            parts: parts_cache,
            idxs,
            cur: 0,
            cur_off: 0,
        };
        let room = (SIFT_PAGE_PAYLOAD as u64)
            - maxalign((SIFT_PART_HDR_SIZE + size_of::<CSiftSecDirEntry>()) as u64);
        let mut inline_buf: Vec<u8> = Vec::new();
        let (data_ptr, fill_fn): (
            *const c_void,
            Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
        ) = if maxalign(len) <= room {
            inline_buf.resize(len as usize, 0);
            crate::try_status!(crate::status_of(
                err,
                read_batch_into(&mut input, 0, len, inline_buf.as_mut_ptr())
            ));
            (inline_buf.as_ptr().cast(), None)
        } else {
            (ptr::null(), Some(cow_read_batch_cb))
        };
        let mut desc: CSiftPartDesc = core::mem::zeroed();
        crate::try_status!(crate::status_of(
            err,
            sift_pg_part_write_one(
                rel,
                part_gen,
                tag,
                SIFT_SEC_FLAG_REQUIRED,
                data_ptr.cast(),
                len,
                fill_fn,
                (&raw mut input).cast(),
                (&raw mut desc).cast()
            )
        ));
        crate::try_status!(crate::status_of(
            err,
            sift_pg_uncommitted_track_part(build, (&raw const desc).cast(), 0)
        ));
        sift_pg_maint_objects(desc.nbytes);
        count_cow_bytes(desc.nbytes);
        let (mut part_off, first_idx) = (0u64, *idxs);
        for k in 0..(nb as usize) {
            let s = &mut *dir
                .add(1)
                .cast::<CScopeCowSpan>()
                .add(*idxs.add(k) as usize);
            s.part_gen = desc.part_gen;
            s.part_bytes = desc.nbytes;
            s.header_blk = desc.header_blk;
            s.part_off = part_off as u32;
            s.part_slot = first_idx;
            s.part_len = len as u32;
            part_off += s.len;
        }
        SiftStatus::Ok
    })
}
struct OldHdrSrc {
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSiftSecDirEntry,
}
unsafe extern "C" fn fill_old_hdr_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_char) {
    unsafe {
        let src = &*arg.cast::<OldHdrSrc>();
        pg_rs_call(src.rel, |eb| {
            crate::status_of(
                eb,
                sift_pg_part_read_sec_bytes(src.rel, src.part, src.sec, off, len, dst.cast()),
            )
        });
    }
}
pub(crate) unsafe fn sift_f2b_hook_cow_repack_run(
    rel: *mut HostRel,
    build: *mut sift_abi::HostBuildGuard,
    root: *mut sift_abi::HostPlannerInfo,
    publication_cost: u64,
    started: u64,
    done_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *done_out = true;
        let (cx, prev) = match enter_mcxt(c"sift scope cow repack".as_ptr(), false, err) {
            Ok(pair) => pair,
            Err(st) => return st,
        };
        let mut old_part = ptr::null_mut();
        let mut status = crate::status_of(
            err,
            sift_pg_part_open_desc(rel, root.cast(), 0, &mut old_part),
        );
        if status == SiftStatus::Ok {
            let hdr_sec = sift_pg_part_section(old_part, SEC_SCOPE_HDR);
            let mut old_dir = ptr::null();
            status = crate::status_of(
                err,
                sift_rs_f2b_cow_open(rel, old_part, hdr_sec.cast(), &mut old_dir),
            );
            if status == SiftStatus::Ok && !old_dir.is_null() && !hdr_sec.is_null() {
                let (n, mut need, mut batch_cost) = ((*old_dir).n, false, 0u64);
                if n > 0 {
                    status = crate::guard::run_ffi(err, || {
                        let (sp, bc) = cow_dir_write_cost_rs(rel, old_dir)?;
                        need = sp;
                        batch_cost = bc;
                        Ok(())
                    });
                }
                if status == SiftStatus::Ok && n > 0 && need {
                    let dir_size = sift_scope_cow_size(n);
                    let hdr_len = (*hdr_sec).len;
                    let ninline =
                        ((SIFT_PAGE_PAYLOAD - SIFT_PART_HDR_SIZE - 2 * size_of::<CSecInput>())
                            / size_of::<CSiftExtent>()) as u32;
                    let cost = publication_cost
                        + batch_cost
                        + sift_pg_part_write_cost(
                            rel,
                            payload_pages(hdr_len + maxalign(dir_size)),
                            ninline,
                        );
                    if !sift_pg_maint_can_write_since(cost, true, started) {
                        *done_out = false;
                    } else {
                        let dir = crate::f2::scope::store::common::host_alloc_cur(
                            dir_size as usize,
                            false,
                            err,
                        )
                        .cast::<CScopeCowDir>();
                        if dir.is_null() {
                            status = SiftStatus::ErrOom;
                        } else {
                            ptr::copy_nonoverlapping(
                                old_dir.cast::<u8>(),
                                dir.cast::<u8>(),
                                dir_size as usize,
                            );
                            status = crate::guard::run_ffi(err, || {
                                sift_rs_f2b_cow_write_from(rel, build, ptr::null(), old_dir, dir)
                            });
                            let mut enc_ptr = ptr::null_mut();
                            let mut enc_len = 0u64;
                            if status == SiftStatus::Ok {
                                status = crate::status_of(
                                    err,
                                    sift_rs_f2b_cow_encode(dir, &mut enc_len, &mut enc_ptr),
                                );
                            }
                            let mut new_gen = 0u64;
                            if status == SiftStatus::Ok {
                                status = crate::status_of(
                                    err,
                                    sift_pg_manifest_new_gen(rel, 1, &mut new_gen),
                                );
                            }
                            if status == SiftStatus::Ok {
                                let mut hdr_src = OldHdrSrc {
                                    rel,
                                    part: old_part,
                                    sec: hdr_sec,
                                };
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
                                let nrows = (*old_part.cast::<PartHdrPrefix>()).nrows as u32;
                                let mut sref = CSiftManifestScopeRef::default();
                                status = crate::status_of(
                                    err,
                                    sift_rs_f2b_write_sections(
                                        rel,
                                        0,
                                        secs.as_ptr(),
                                        2,
                                        new_gen,
                                        nrows,
                                        root.cast(),
                                        &mut sref,
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
        let _ = sift_pg_mcxt_switch(prev);
        let st_del = sift_host_pg_mcxt_delete(cx, err);
        if status != SiftStatus::Ok {
            status
        } else {
            st_del
        }
    })
}
pub(crate) unsafe fn sift_f2b_hook_cow_link_run(
    rel: *mut HostRel,
    root: *const sift_abi::HostPlannerInfo,
    staging: *const c_void,
    build: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut p1 = ptr::null_mut();
        crate::try_status!(unsafe {
            crate::status_of(err, sift_pg_part_open_desc(rel, root.cast(), 0, &mut p1))
        });
        let mut dj = CScopeDeltaJournalHdr::default();
        let mut is_dj = false;
        crate::try_status!(unsafe {
            crate::guard::run_ffi(err, || {
                sift_rs_f2b_dj_read_hdr(rel, p1, &mut dj, &mut is_dj)
            })
        });
        let frozen = sift_pg_frozen_fxid();
        if is_dj {
            let mut base_rec: SiftDerivedRecord = unsafe { core::mem::zeroed() };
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
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_pg_derived_append(build, (&raw const base_rec).cast()),
                )
            });
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_pg_part_open(rel, dj.base_header_blk, dj.base_part_gen, 0, &mut p1),
                )
            });
        }
        let mut d1 = ptr::null();
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                sift_rs_f2b_cow_open(
                    rel,
                    p1,
                    sift_pg_part_section(p1, SEC_SCOPE_HDR).cast(),
                    &mut d1,
                ),
            )
        });
        let mut d2 = ptr::null();
        if !staging.is_null() {
            let mut p2 = ptr::null_mut();
            crate::try_status!(unsafe {
                crate::status_of(err, sift_pg_part_open_desc(rel, staging, 0, &mut p2))
            });
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_rs_f2b_cow_open(
                        rel,
                        p2,
                        sift_pg_part_section(p2, SEC_SCOPE_HDR).cast(),
                        &mut d2,
                    ),
                )
            });
        }
        let mut all_spans: Vec<CScopeCowSpan> = Vec::new();
        unsafe {
            if !d1.is_null() {
                let n1 = (*d1).n as usize;
                all_spans.extend_from_slice(slice::from_raw_parts(
                    d1.add(1).cast::<CScopeCowSpan>(),
                    n1,
                ));
            }
            if !d2.is_null() {
                let n2 = (*d2).n as usize;
                all_spans.extend_from_slice(slice::from_raw_parts(
                    d2.add(1).cast::<CScopeCowSpan>(),
                    n2,
                ));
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
                crate::try_status!(crate::status_of(
                    err,
                    sift_pg_derived_append(build, (&raw const rec).cast())
                ));
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_cow_root_open_dir(
    rel: *mut HostRel,
    root: *const sift_abi::HostPlannerInfo,
    dir_out: &mut *const CScopeCowDir,
    cx_out: &mut *mut HostMemCtx,
    prev_out: &mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        *dir_out = ptr::null();
        *cx_out = ptr::null_mut();
        *prev_out = ptr::null_mut();
        let (cx, prev) = match unsafe { enter_mcxt(c"sift scope cow inspect".as_ptr(), false, err) }
        {
            Ok(pair) => pair,
            Err(st) => return st,
        };
        let mut part = ptr::null_mut();
        let st = unsafe {
            crate::status_of(err, sift_pg_part_open_desc(rel, root.cast(), 0, &mut part))
        };
        if st != SiftStatus::Ok {
            let _ = unsafe { sift_pg_mcxt_switch(prev) };
            let _ = unsafe { sift_host_pg_mcxt_delete(cx, err) };
            return st;
        }
        let mut dir = ptr::null();
        let st = unsafe {
            crate::status_of(
                err,
                sift_rs_f2b_cow_open(
                    rel,
                    part,
                    sift_pg_part_section(part, SEC_SCOPE_HDR).cast(),
                    &mut dir,
                ),
            )
        };
        if st != SiftStatus::Ok {
            let _ = unsafe { sift_pg_mcxt_switch(prev) };
            let _ = unsafe { sift_host_pg_mcxt_delete(cx, err) };
            return st;
        }
        *dir_out = dir;
        *cx_out = cx;
        *prev_out = prev;
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_f2b_hook_cow_root_close_cx(cx: *mut HostMemCtx, prev: *mut HostMemCtx) {
    unsafe {
        if !prev.is_null() {
            let _ = sift_pg_mcxt_switch(prev);
        }
        if !cx.is_null() {
            let mut eb = SiftErrBuf::zero();
            let _ = sift_host_pg_mcxt_delete(cx, &mut eb);
        }
    }
}
pub(crate) fn sift_f2b_phase_visit_cow_span_index() {
    Phase::SpanIndex.visit();
}
pub(crate) use crate::scope::store::ctree_open_rt::{
    sift_f2b_hook_ctree_open_run, sift_f2b_hook_scope_open_part_run,
    sift_f2b_hook_scope_open_ref_run,
};
