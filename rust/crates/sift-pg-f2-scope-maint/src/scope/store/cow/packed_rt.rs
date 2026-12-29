use crate::c::{sift_host_alloc, sift_host_free};
use crate::f2::consts::{SEC_SCOPE_ROOT, SIFT_SCOPE_CTREE_MAX_CHUNKS, SIFT_SMETA_L1_MEAS_ONLY};
use crate::f2::scope::common::{
    SEC_SCOPE_CHUNK, SIFT_F21_L1_MEAS_ONLY, SIFT_F23_PAIR_JOURNAL, SIFT_F23_SCOPE_NATIVE,
    SIFT_F24_SMP2, SIFT_F25_SCOPE_OPT_SPLIT, SIFT_SCOPE_COW_TARGET_PACKED, SIFT_SCOPE_CTREE_VER,
    SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SEC_FLAG_REQUIRED, SIFT_SMETA_NATIVE_V3,
};
use crate::scope::store::chunk::cow::{CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_copy_spans};
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopeChunkTreeHdr, CScopePackedRange,
};
use crate::scope::store::cow::root::{
    CScopeChunkExtent, sift_rs_f2b_cow_logical_to_phys, sift_rs_f2b_cow_root_crc,
};
use crate::scope::store::dj_rt::sift_pg_col_meta_upgrade_minor;
use crate::scope::store::impact_members::CScopeKeyRangeChunk;
use crate::scope::store::pack_open::{
    CSiftManifestScopeRef, sift_rs_f2b_scope_file_read, sift_rs_f2b_scope_file_seek,
};
use crate::scope::store::pg_leaf::sift_host_pg_mcxt_delete;
#[cfg(feature = "testing")]
use crate::scope::store::pg_leaf::{
    count_extent_bytes, count_extent_payload, count_extent_reuses, count_extent_writes,
    count_root_payload,
};
use crate::scope::store::pg_leaf::{
    sift_pg_col_meta_caps, sift_pg_invariant_fail, sift_pg_maint_can_write_since,
    sift_pg_manifest_new_gen, sift_pg_mcxt_switch, sift_pg_part_open, sift_pg_part_read_sec_bytes,
    sift_pg_part_write_cost, sift_pg_seg_corrupt,
};
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
#[cfg(feature = "testing")]
use crate::scope::store::types::CSiftPart;
use crate::scope::store::types::{
    CPartHeaderData, CScopeWrite, CSecInput, CSiftExtent, extent_slots, payload_pages,
    sift_pg_buffile_close, sift_pg_buffile_create_temp, sift_pg_buffile_write,
    sift_pg_col_meta_compat_flags, sift_pg_maint_step_active, sift_pg_maint_step_spent,
    sift_pg_meta_is_f2, sift_pg_rel_nblocks,
};
use crate::scope::store::{SIFT_PAGE_PAYLOAD, SIFT_SCOPE_EXTENT_BIT};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::format::{SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
#[cfg(feature = "testing")]
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
const F2B_ROOT_MAGIC: u32 = 0x5343_5232;
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct RootHdr {
    pub magic: u32,
    pub nextents: u32,
    pub crc: u32,
    pub reserved: u32,
    pub owner_gen: u64,
    pub first_gen: u64,
}
pub(crate) struct PackedOut {
    pub bytes: Vec<u8>,
    pub file: *mut sift_abi::HostBufFile,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub limit: u64,
    pub phys_len: u64,
    pub borrowed_total: u64,
    pub file_at_end: bool,
    pub prior: *const CScopeCowDir,
    pub spans: *mut CScopeCowSpan,
    pub span_borrowed: *mut u64,
    pub nspans: u32,
    pub cap: u32,
}
impl PackedOut {
    unsafe fn physical(&self, off: u64) -> u64 {
        unsafe {
            let spans = opt_slice(self.spans, self.nspans as usize);
            sift_rs_f2b_cow_logical_to_phys(
                spans,
                self.span_borrowed,
                self.nspans,
                self.borrowed_total,
                off,
            )
        }
    }
    pub(crate) fn new(
        limit: u64,
        mcxt: *mut sift_abi::HostMemCtx,
        prior: *const CScopeCowDir,
    ) -> Self {
        Self {
            bytes: Vec::new(),
            file: ptr::null_mut(),
            mcxt,
            limit,
            phys_len: 0,
            borrowed_total: 0,
            file_at_end: false,
            prior,
            spans: ptr::null_mut(),
            span_borrowed: ptr::null_mut(),
            nspans: 0,
            cap: 0,
        }
    }
    pub(crate) unsafe fn close(&mut self, unwind: bool, err: *mut SiftErrBuf) {
        if !self.file.is_null() {
            let _ = unsafe { crate::status_of(err, sift_pg_buffile_close(&mut self.file, unwind)) };
        }
        self.bytes.clear();
        self.bytes.shrink_to_fit();
        if !self.spans.is_null() {
            unsafe { sift_host_free(self.spans) };
            self.spans = ptr::null_mut();
        }
        if !self.span_borrowed.is_null() {
            unsafe { sift_host_free(self.span_borrowed) };
            self.span_borrowed = ptr::null_mut();
        }
    }
}
pub(crate) unsafe extern "C" fn pmark_cb(arg: *mut c_void, mut off: u64, mut len: u64, tag: u16) {
    let o = unsafe { &mut *arg.cast::<PackedOut>() };
    while len > 0 {
        let tk = len.min(SIFT_SCOPE_COW_TARGET_PACKED);
        if o.nspans == o.cap {
            let new_cap = (o.cap.saturating_mul(2)).max(o.nspans + 1).max(16);
            unsafe {
                pg_global::call(|eb| {
                    let s_sz = (new_cap as usize) * size_of::<CScopeCowSpan>();
                    let b_sz = (new_cap as usize) * size_of::<u64>();
                    let ns = sift_host_alloc(o.mcxt, ptr::null_mut(), s_sz, 0, false, eb)
                        .cast::<CScopeCowSpan>();
                    if ns.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    let nb =
                        sift_host_alloc(o.mcxt, ptr::null_mut(), b_sz, 0, false, eb).cast::<u64>();
                    if nb.is_null() {
                        sift_host_free(ns);
                        return SiftStatus::ErrOom;
                    }
                    if o.nspans > 0 {
                        ptr::copy_nonoverlapping(o.spans, ns, o.nspans as usize);
                        ptr::copy_nonoverlapping(o.span_borrowed, nb, o.nspans as usize);
                    }
                    if !o.spans.is_null() {
                        sift_host_free(o.spans);
                    }
                    if !o.span_borrowed.is_null() {
                        sift_host_free(o.span_borrowed);
                    }
                    o.spans = ns;
                    o.span_borrowed = nb;
                    o.cap = new_cap;
                    SiftStatus::Ok
                });
            }
        }
        unsafe {
            *o.spans.add(o.nspans as usize) = CScopeCowSpan {
                off,
                len: tk,
                header_blk: crate::scope::store::INVALID_BLOCK_NUMBER,
                tag,
                ..CScopeCowSpan::default()
            };
            *o.span_borrowed.add(o.nspans as usize) = o.borrowed_total;
        }
        o.nspans += 1;
        off += tk;
        len -= tk;
    }
}
pub(crate) unsafe extern "C" fn pmark_reused_cb(
    arg: *mut c_void,
    oo: u64,
    len: u64,
    tag: u16,
) -> bool {
    let o = unsafe { &mut *arg.cast::<PackedOut>() };
    if o.prior.is_null() || len == 0 {
        return false;
    }
    let mut ok = false;
    unsafe {
        pg_global::result(|| {
            sift_rs_f2b_cow_copy_spans(
                o.prior,
                oo,
                len,
                tag,
                o.phys_len + o.borrowed_total,
                &mut o.spans,
                &mut o.span_borrowed,
                &mut o.nspans,
                &mut o.cap,
                &mut o.borrowed_total,
                o.mcxt,
                &mut ok,
            )
        });
    }
    ok
}
pub(crate) unsafe extern "C" fn pappend_cb(arg: *mut c_void, bs: *const c_void, len: u64) {
    let o = unsafe { &mut *arg.cast::<PackedOut>() };
    unsafe {
        pg_global::call(|eb| {
            if o.file.is_null()
                && (len > o.limit || (o.bytes.len() as u64) > o.limit.saturating_sub(len))
            {
                crate::try_status!(crate::status_of(
                    eb,
                    sift_pg_buffile_create_temp(o.mcxt, &mut o.file)
                ));
                if !o.bytes.is_empty() {
                    crate::try_status!(crate::status_of(
                        eb,
                        sift_pg_buffile_write(
                            o.file,
                            o.bytes.as_ptr().cast(),
                            o.bytes.len() as u64
                        )
                    ));
                    o.bytes.clear();
                    o.bytes.shrink_to_fit();
                }
                o.file_at_end = true;
            }
            if !o.file.is_null() {
                if !o.file_at_end {
                    crate::try_status!(crate::status_of(
                        eb,
                        sift_rs_f2b_scope_file_seek(o.file, o.phys_len)
                    ));
                    o.file_at_end = true;
                }
                crate::try_status!(crate::status_of(
                    eb,
                    sift_pg_buffile_write(o.file, bs.cast(), len)
                ));
            } else if len > 0 {
                o.bytes
                    .extend_from_slice(slice::from_raw_parts(bs.cast::<u8>(), len as usize));
            }
            o.phys_len += len;
            SiftStatus::Ok
        });
    }
}
pub(crate) unsafe extern "C" fn pread_cb(arg: *mut c_void, off: u64, len: u64, dst: *mut c_void) {
    let o = unsafe { &mut *arg.cast::<PackedOut>() };
    let ph = unsafe { o.physical(off) };
    if !o.file.is_null() {
        o.file_at_end = false;
        unsafe {
            pg_global::result(|| sift_rs_f2b_scope_file_read(o.file, ph, len, dst.cast()));
        }
    } else if len > 0 {
        unsafe {
            ptr::copy_nonoverlapping(
                o.bytes.as_ptr().add(ph as usize),
                dst.cast::<u8>(),
                len as usize,
            );
        }
    }
}
pub(crate) unsafe extern "C" fn pwrite_at_cb(
    arg: *mut c_void,
    off: u64,
    bs: *const c_void,
    n: u64,
) {
    let o = unsafe { &mut *arg.cast::<PackedOut>() };
    let ph = unsafe { o.physical(off) };
    if !o.file.is_null() {
        o.file_at_end = false;
        unsafe {
            pg_global::call(|eb| {
                crate::try_status!(crate::status_of(
                    eb,
                    sift_rs_f2b_scope_file_seek(o.file, ph)
                ));
                crate::status_of(eb, sift_pg_buffile_write(o.file, bs.cast(), n))
            });
        }
    } else if n > 0 {
        unsafe {
            ptr::copy_nonoverlapping(
                bs.cast::<u8>(),
                o.bytes.as_mut_ptr().add(ph as usize),
                n as usize,
            );
        }
    }
}
pub(crate) unsafe extern "C" fn spent_cb() -> bool {
    sift_pg_maint_step_spent()
}
pub(crate) unsafe extern "C" fn file_read_fill_cb(
    arg: *mut c_void,
    off: u64,
    len: u64,
    out: *mut c_char,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_scope_file_read(arg.cast(), off, len, out.cast()));
    }
}
#[inline]
pub(crate) fn fits_inl(l: u64) -> bool {
    let aligned = (l + 7) & !7;
    aligned
        <= (SIFT_PAGE_PAYLOAD - size_of::<CPartHeaderData>() - size_of::<CSiftSecDirEntry>()) as u64
}
#[inline]
pub(crate) unsafe fn part_cost(rel: *mut HostRel, l: u64, inl: bool) -> u64 {
    let np = if inl { 0 } else { payload_pages(l) };
    let ninline =
        ((SIFT_PAGE_PAYLOAD - size_of::<CPartHeaderData>() - size_of::<CSiftSecDirEntry>())
            / size_of::<CSiftExtent>()) as u32;
    unsafe { sift_pg_part_write_cost(rel, np, ninline) }
}
#[inline]
unsafe fn ne_cost(rel: *mut HostRel, off: u64, len: u64) -> u64 {
    if len == 0 || (off & SIFT_SCOPE_EXTENT_BIT) != 0 {
        0
    } else {
        unsafe { part_cost(rel, len, fits_inl(len)) }
    }
}
pub(crate) unsafe fn enable_meas_only(
    rel: *mut HostRel,
    fl: u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut add = if (fl & SIFT_SMETA_L1_MEAS_ONLY) != 0 {
            SIFT_F21_L1_MEAS_ONLY
        } else {
            0
        };
        if unsafe { sift_pg_rel_nblocks(rel) } == 0 || !unsafe { sift_pg_meta_is_f2(rel) } {
            return SiftStatus::Ok;
        }
        let (mut _is_sc, mut mn, mut _ext, mut _f25) = (false, 0u16, false, false);
        unsafe { sift_pg_col_meta_caps(rel, &mut _is_sc, &mut mn, &mut _ext, &mut _f25) };
        if (fl & SIFT_SMETA_NATIVE_V3) != 0 {
            add |= SIFT_F23_SCOPE_NATIVE;
        }
        if mn >= SIFT_F2_FMT_2_3 || (add & SIFT_F23_SCOPE_NATIVE) != 0 {
            let nm = if mn >= SIFT_F2_FMT_2_4 {
                SIFT_F2_FMT_2_4
            } else {
                SIFT_F2_FMT_2_3
            };
            add |= SIFT_F23_PAIR_JOURNAL
                | if mn >= SIFT_F2_FMT_2_4 {
                    SIFT_F24_SMP2
                } else {
                    0
                };
            if mn < nm || (unsafe { sift_pg_col_meta_compat_flags(rel) } & add) != add {
                unsafe { sift_pg_col_meta_upgrade_minor(rel, nm, add, err) };
                if err.status != SiftStatus::Ok as u32 {
                    return SiftStatus::ErrCorruptIndex;
                }
            }
        } else if add != 0 && (unsafe { sift_pg_col_meta_compat_flags(rel) } & add) != add {
            unsafe { sift_pg_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_1, add, err) };
            if err.status != SiftStatus::Ok as u32 {
                return SiftStatus::ErrCorruptIndex;
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn read_root_hdr(
    rel: *mut HostRel,
    part_ptr: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSiftSecDirEntry,
    out: *mut *mut CScopeChunkExtent,
    err: &mut SiftErrBuf,
) -> Result<RootHdr, SiftStatus> {
    unsafe {
        let (part, se) = (&*part_ptr, &*sec);
        if se.len < size_of::<RootHdr>() as u64 {
            return Err(crate::status_of(
                err,
                sift_pg_seg_corrupt(rel, part.hdr.part_gen, c"Truncated scope root.".as_ptr()),
            ));
        }
        let mut h = RootHdr::default();
        crate::check_status(crate::status_of(
            err,
            sift_pg_part_read_sec_bytes(
                rel,
                part_ptr,
                sec,
                0,
                size_of::<RootHdr>() as u64,
                (&raw mut h).cast(),
            ),
        ))?;
        let rc = sift_f2_scope_store::hooks_exec2::cow_validate_root_hdr(
            h.magic,
            F2B_ROOT_MAGIC,
            h.nextents,
            5,
            2 * SIFT_SCOPE_CTREE_MAX_CHUNKS as u32 + 6,
            h.first_gen,
            h.owner_gen,
            size_of::<RootHdr>() as u64,
            size_of::<CScopeChunkExtent>() as u64,
            se.len,
        );
        if rc == 1 {
            return Err(crate::status_of(
                err,
                sift_pg_seg_corrupt(rel, part.hdr.part_gen, c"Invalid scope root.".as_ptr()),
            ));
        }
        if rc == 2 {
            return Err(crate::status_of(
                err,
                sift_pg_seg_corrupt(
                    rel,
                    part.hdr.part_gen,
                    c"Truncated scope extent directory.".as_ptr(),
                ),
            ));
        }
        let len = (h.nextents as usize) * size_of::<CScopeChunkExtent>();
        let ex = crate::f2::scope::store::common::host_alloc_cur(len.max(1), false, err)
            .cast::<CScopeChunkExtent>();
        if ex.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        let st = crate::status_of(
            err,
            sift_pg_part_read_sec_bytes(
                rel,
                part_ptr,
                sec,
                size_of::<RootHdr>() as u64,
                len as u64,
                ex.cast(),
            ),
        );
        if st != SiftStatus::Ok {
            sift_host_free(ex);
            return Err(st);
        }
        if sift_rs_f2b_cow_root_crc(h.owner_gen, h.first_gen, ex, h.nextents) != h.crc {
            sift_host_free(ex);
            return Err(crate::status_of(
                err,
                sift_pg_seg_corrupt(
                    rel,
                    part.hdr.part_gen,
                    c"Scope extent directory checksum mismatch.".as_ptr(),
                ),
            ));
        }
        *out = ex;
        Ok(h)
    }
}
#[repr(C)]
struct PSlice {
    pk: *const CScopeWrite,
    st: u64,
}
unsafe extern "C" fn fill_slice_cb(a: *mut c_void, o: u64, l: u64, d: *mut c_char) {
    let s = unsafe { &*a.cast::<PSlice>() };
    let pk = unsafe { &*s.pk };
    if let Some(rfn) = pk.read {
        unsafe { rfn(pk.arg, s.st + o, l, d.cast()) };
    }
}
#[cfg(feature = "testing")]
unsafe fn note_part_blocks(p: &CSiftPart) {
    let mut b = 1u64 + (p.nextlist_pages as u64);
    for i in 0..(p.hdr.total_extents as usize) {
        b += u64::from(unsafe { (*p.extents.add(i)).nblocks });
    }
    count_extent_bytes(b * (BLCKSZ as u64));
}
unsafe fn store_extent(
    rel: *mut HostRel,
    ord: i32,
    gen_base: u64,
    sl: u32,
    ex: *mut CScopeChunkExtent,
    pk: *const CScopeWrite,
    old_ptr: *const CScopeChunkReader,
    off: &mut u64,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        if len == 0 {
            *off = 0;
            return SiftStatus::Ok;
        }
        if (*off & SIFT_SCOPE_EXTENT_BIT) != 0 {
            let pv = ((*off & !SIFT_SCOPE_EXTENT_BIT) >> 32) as u32;
            let ok = !old_ptr.is_null() && {
                let o = &*old_ptr;
                pv < o.nextents && (*o.extents.add(pv as usize)).len == len
            };
            if !ok {
                return crate::status_of(
                    err,
                    sift_pg_invariant_fail(c"invalid scope chunk reuse".as_ptr()),
                );
            }
            let src = *(*old_ptr).extents.add(pv as usize);
            *ex.add(sl as usize) = CScopeChunkExtent {
                chunk_gen: src.chunk_gen,
                len: src.len,
                header_blk: src.header_blk,
                extent_count: src.extent_count,
            };
            #[cfg(feature = "testing")]
            {
                count_extent_reuses(1);
            }
        } else {
            let mut slc = PSlice { pk, st: *off };
            let mut sec = CSecInput {
                tag: SEC_SCOPE_CHUNK,
                flags: SIFT_SEC_FLAG_REQUIRED,
                _pad0: 0,
                data: ptr::null(),
                len,
                inline_in_header: false,
                _pad1: [0; 7],
                fill: Some(fill_slice_cb),
                fill_arg: (&raw mut slc).cast(),
            };
            let cx = match crate::f2::scope::store::common::mcxt_create_child(
                c"sift scope extent write",
                false,
                err,
            ) {
                Ok(c) => c,
                Err(st) => return st,
            };
            let pv = sift_pg_mcxt_switch(cx);
            if fits_inl(len) {
                let b = sift_host_alloc(cx, ptr::null_mut(), len as usize, 0, false, err);
                if b.is_null() {
                    let _ = sift_pg_mcxt_switch(pv);
                    let _ = sift_host_pg_mcxt_delete(cx, err);
                    return SiftStatus::ErrOom;
                }
                fill_slice_cb((&raw mut slc).cast(), 0, len, b.cast());
                sec.data = b.cast();
                sec.fill = None;
            }
            let mut rf = CSiftManifestScopeRef::default();
            let st = crate::status_of(
                err,
                sift_rs_f2b_write_sections(
                    rel,
                    ord,
                    &raw const sec,
                    1,
                    gen_base + u64::from(sl),
                    0,
                    ptr::null_mut(),
                    &mut rf,
                ),
            );
            let mut pt = ptr::null_mut();
            let st = if st == SiftStatus::Ok {
                crate::status_of(
                    err,
                    sift_pg_part_open(rel, rf.header_blk, rf.meta_gen, 0, &mut pt),
                )
            } else {
                st
            };
            if st == SiftStatus::Ok {
                #[cfg(feature = "testing")]
                {
                    count_extent_writes(1);
                    count_extent_payload(len);
                    note_part_blocks(&*pt);
                }
                let total_ext = (*pt).hdr.total_extents;
                *ex.add(sl as usize) = CScopeChunkExtent {
                    chunk_gen: rf.meta_gen,
                    len,
                    header_blk: rf.header_blk,
                    extent_count: total_ext,
                };
            }
            let _ = sift_pg_mcxt_switch(pv);
            let _ = sift_host_pg_mcxt_delete(cx, err);
            sift_pg_base::try_status!(st);
        }
        *off = SIFT_SCOPE_EXTENT_BIT | (u64::from(sl) << 32);
        SiftStatus::Ok
    })
}
#[repr(C)]
struct RootOut {
    hdr: RootHdr,
    exts: *mut CScopeChunkExtent,
    pk: *const CScopeWrite,
}
unsafe extern "C" fn fill_root_cb(
    a: *mut c_void,
    mut off: u64,
    mut len: u64,
    mut dst: *mut c_char,
) {
    let r = unsafe { &*a.cast::<RootOut>() };
    let hdr_sz = size_of::<RootHdr>() as u64;
    let pfx = hdr_sz + u64::from(r.hdr.nextents) * (size_of::<CScopeChunkExtent>() as u64);
    if off < hdr_sz {
        let n = len.min(hdr_sz - off);
        unsafe {
            ptr::copy_nonoverlapping(
                (&raw const r.hdr).cast::<u8>().add(off as usize),
                dst.cast::<u8>(),
                n as usize,
            );
            dst = dst.add(n as usize);
        }
        off += n;
        len -= n;
    }
    if len > 0 && off < pfx {
        let n = len.min(pfx - off);
        unsafe {
            ptr::copy_nonoverlapping(
                r.exts.cast::<u8>().add((off - hdr_sz) as usize),
                dst.cast::<u8>(),
                n as usize,
            );
            dst = dst.add(n as usize);
        }
        off += n;
        len -= n;
    }
    if len > 0 {
        let pk = unsafe { &*r.pk };
        if let Some(rfn) = pk.read {
            unsafe { rfn(pk.arg, off - pfx, len, dst.cast()) };
        }
    }
}
pub(crate) unsafe fn write_root_object(
    rel: *mut HostRel,
    ord: i32,
    pk: &CScopeWrite,
    old: *const CScopeChunkReader,
    mut gen_id: u64,
    nk: u32,
    fl: u32,
    pt: *mut c_void,
    st_t: u64,
    mut tree: CScopeChunkTreeHdr,
    ref_out: *mut CSiftManifestScopeRef,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let nch = usize::from(tree.nchunks);
        let mut chs = vec![<CScopeKeyRangeChunk as FromZeros>::new_zeroed(); nch];
        let aat = tree.chunks_off
            + (nch * size_of::<CScopeKeyRangeChunk>()) as u64
            + 5 * (size_of::<u64>() as u64)
            + (size_of::<i32>() as u64);
        let oat = aat + 5 * (size_of::<u64>() as u64);
        let mut aux = [[0u64; 2]; 2];
        let nopt: usize = if tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            3
        } else if tree.version >= SIFT_SCOPE_CTREE_VER {
            2
        } else {
            0
        };
        let mut orng = [CScopePackedRange::default(); 3];
        let nextents = extent_slots(tree.version, tree.nchunks);
        let mut rt = RootOut {
            hdr: RootHdr {
                magic: F2B_ROOT_MAGIC,
                nextents,
                ..RootHdr::default()
            },
            exts: ptr::null_mut(),
            pk,
        };
        let sec_len = size_of::<RootHdr>() as u64
            + u64::from(nextents) * (size_of::<CScopeChunkExtent>() as u64)
            + u64::from(tree.hot_hdr_off)
            + u64::from(tree.hot_hdr_len);
        let rfn = (*pk).read.unwrap();
        let wfn = (*pk).write_at.unwrap();
        let pk_arg = (*pk).arg;
        rfn(
            pk_arg,
            tree.chunks_off,
            (nch * size_of::<CScopeKeyRangeChunk>()) as u64,
            chs.as_mut_ptr().cast(),
        );
        for (i, a) in aux.iter_mut().enumerate() {
            rfn(pk_arg, aat + (i as u64) * 24, 16, a.as_mut_ptr().cast());
        }
        if nopt > 0 {
            rfn(
                pk_arg,
                oat,
                (nopt * size_of::<CScopePackedRange>()) as u64,
                orng.as_mut_ptr().cast(),
            );
        }
        if sift_pg_maint_step_active() {
            let mut cost =
                part_cost(rel, sec_len, false) + ne_cost(rel, tree.reserved[0], tree.reserved[1]);
            for ch in &chs {
                cost += ne_cost(rel, ch.hot_off, u64::from(ch.hot_len))
                    + ne_cost(rel, ch.cold_off, u64::from(ch.cold_len));
            }
            for a in &aux {
                cost += ne_cost(rel, a[0], a[1]);
            }
            for o in orng.iter().take(nopt) {
                cost += ne_cost(rel, o.blob_off, o.blob_len);
            }
            if !sift_pg_maint_can_write_since(cost, true, st_t) {
                *ref_out = CSiftManifestScopeRef::default();
                return SiftStatus::Ok;
            }
        }
        crate::try_status!(crate::status_of(err, enable_meas_only(rel, fl)));
        if gen_id == 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_pg_manifest_new_gen(rel, 1, &mut gen_id)
            ));
        }
        rt.hdr.owner_gen = gen_id;
        sift_pg_base::try_status!(crate::status_of(
            err,
            sift_pg_manifest_new_gen(rel, u64::from(nextents), &mut rt.hdr.first_gen)
        ));
        let mut exts = vec![CScopeChunkExtent::default(); nextents as usize];
        rt.exts = exts.as_mut_ptr();
        let (mut _is_sc, mut mn, mut _ext, mut f25_ok) = (false, 0u16, false, false);
        sift_pg_col_meta_caps(rel, &mut _is_sc, &mut mn, &mut _ext, &mut f25_ok);
        if mn >= SIFT_F2_FMT_2_3
            && (sift_pg_col_meta_compat_flags(rel) & SIFT_F23_PAIR_JOURNAL) == 0
        {
            sift_pg_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_3, SIFT_F23_PAIR_JOURNAL, err);
            if err.status != SiftStatus::Ok as u32 {
                return SiftStatus::ErrCorruptIndex;
            }
        }
        for (c, ch) in chs.iter_mut().enumerate() {
            let cu = c as u32;
            crate::try_status!(crate::status_of(
                err,
                store_extent(
                    rel,
                    ord,
                    rt.hdr.first_gen,
                    2 * cu,
                    rt.exts,
                    pk,
                    old,
                    &mut ch.hot_off,
                    u64::from(ch.hot_len)
                )
            ));
            crate::try_status!(crate::status_of(
                err,
                store_extent(
                    rel,
                    ord,
                    rt.hdr.first_gen,
                    2 * cu + 1,
                    rt.exts,
                    pk,
                    old,
                    &mut ch.cold_off,
                    u64::from(ch.cold_len)
                )
            ));
        }
        wfn(
            pk_arg,
            tree.chunks_off,
            chs.as_ptr().cast(),
            (nch * size_of::<CScopeKeyRangeChunk>()) as u64,
        );
        for (i, a) in aux.iter_mut().enumerate() {
            let alen = a[1];
            crate::try_status!(crate::status_of(
                err,
                store_extent(
                    rel,
                    ord,
                    rt.hdr.first_gen,
                    2 * (nch as u32) + (i as u32),
                    rt.exts,
                    pk,
                    old,
                    &mut a[0],
                    alen
                )
            ));
            wfn(pk_arg, aat + (i as u64) * 24, a.as_ptr().cast(), 16);
        }
        let rlen = tree.reserved[1];
        crate::try_status!(crate::status_of(
            err,
            store_extent(
                rel,
                ord,
                rt.hdr.first_gen,
                2 * (nch as u32) + 2,
                rt.exts,
                pk,
                old,
                &mut tree.reserved[0],
                rlen
            )
        ));
        if nopt > 0 {
            for (i, o) in orng.iter_mut().take(nopt).enumerate() {
                crate::try_status!(crate::status_of(
                    err,
                    store_extent(
                        rel,
                        ord,
                        rt.hdr.first_gen,
                        2 * (nch as u32) + 3 + (i as u32),
                        rt.exts,
                        pk,
                        old,
                        &mut o.blob_off,
                        o.blob_len
                    )
                ));
            }
            wfn(
                pk_arg,
                oat,
                orng.as_ptr().cast(),
                (nopt * size_of::<CScopePackedRange>()) as u64,
            );
        }
        if tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            let tgt = if f25_ok {
                SIFT_F2_FMT_2_5
            } else {
                SIFT_F2_FMT_2_4
            };
            sift_pg_col_meta_upgrade_minor(rel, tgt, SIFT_F25_SCOPE_OPT_SPLIT, err);
            if err.status != SiftStatus::Ok as u32 {
                return SiftStatus::ErrCorruptIndex;
            }
        }
        wfn(
            pk_arg,
            0,
            (&raw const tree).cast(),
            size_of::<CScopeChunkTreeHdr>() as u64,
        );
        rt.hdr.crc =
            sift_rs_f2b_cow_root_crc(rt.hdr.owner_gen, rt.hdr.first_gen, rt.exts, rt.hdr.nextents);
        let sec = CSecInput::from_fill(
            SEC_SCOPE_ROOT,
            SIFT_SEC_FLAG_REQUIRED,
            sec_len,
            fill_root_cb,
            (&raw mut rt).cast(),
        );
        let mut rf = CSiftManifestScopeRef::default();
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2b_write_sections(rel, ord, &raw const sec, 1, gen_id, nk, pt.cast(), &mut rf)
        ));
        #[cfg(feature = "testing")]
        {
            count_root_payload(sec_len);
            let mut op = ptr::null_mut();
            if crate::status_of(
                err,
                sift_pg_part_open(rel, rf.header_blk, rf.meta_gen, 0, &mut op),
            ) == SiftStatus::Ok
            {
                note_part_blocks(&*op);
            }
        }
        *ref_out = rf;
        SiftStatus::Ok
    })
}
