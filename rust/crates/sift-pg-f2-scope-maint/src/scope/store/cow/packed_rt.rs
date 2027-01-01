use crate::c::{sift_host_alloc, sift_host_free};
use crate::cube::abi::{Section, SectionRead, record_bytes};
use crate::cube::out::ScopeOut;
use crate::f2::consts::{SEC_SCOPE_ROOT, SIFT_SCOPE_CTREE_MAX_CHUNKS, SIFT_SMETA_L1_MEAS_ONLY};
use crate::f2::scope::common::{
    SEC_SCOPE_CHUNK, SIFT_F21_L1_MEAS_ONLY, SIFT_F23_PAIR_JOURNAL, SIFT_F23_SCOPE_NATIVE, SIFT_F24_SMP2,
    SIFT_F25_SCOPE_OPT_SPLIT, SIFT_SCOPE_COW_TARGET_PACKED, SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
    SIFT_SEC_FLAG_REQUIRED, SIFT_SMETA_NATIVE_V3,
};
use crate::scope::store::chunk::cow::{CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_copy_spans};
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeChunkTreeHdr, CScopePackedRange};
use crate::scope::store::cow::root::{CScopeChunkExtent, sift_rs_f2b_cow_logical_to_phys, sift_rs_f2b_cow_root_crc};
use crate::scope::store::dj_rt::sift_pg_col_meta_upgrade_minor;
use crate::scope::store::impact_members::CScopeKeyRangeChunk;
use crate::scope::store::pack_open::{CSiftManifestScopeRef, sift_rs_f2b_scope_file_read, sift_rs_f2b_scope_file_seek};
#[cfg(feature = "testing")]
use crate::scope::store::pg_leaf::{
    count_extent_bytes, count_extent_payload, count_extent_reuses, count_extent_writes, count_root_payload,
};
use crate::scope::store::pg_leaf::{
    sift_pg_col_meta_caps, sift_pg_invariant_fail, sift_pg_maint_can_write_since, sift_pg_manifest_new_gen,
    sift_pg_part_open, sift_pg_part_read_sec_bytes, sift_pg_part_write_cost, sift_pg_seg_corrupt,
};
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
#[cfg(feature = "testing")]
use crate::scope::store::types::CSiftPart;
use crate::scope::store::types::{
    CPartHeaderData, CSecInput, CSiftExtent, extent_slots, payload_pages, sift_pg_buffile_close,
    sift_pg_buffile_create_temp, sift_pg_buffile_write, sift_pg_col_meta_compat_flags, sift_pg_maint_step_active,
    sift_pg_maint_step_spent, sift_pg_meta_is_f2, sift_pg_rel_nblocks,
};
use crate::scope::store::{SIFT_PAGE_PAYLOAD, SIFT_SCOPE_EXTENT_BIT};
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::format::{SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
#[cfg(feature = "testing")]
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_cube::section::outside;
use sift_host::SiftError;
use sift_pg_base::guard::{call_host, opt_slice, opt_slice_mut};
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
    /// Whether the packed units are recorded in `spans`.
    pub marks: bool,
    pub refers_to_reused: bool,
    /// Whether packing ends when the maintenance step has no budget left.
    pub budgeted: bool,
}
impl PackedOut {
    unsafe fn physical(&self, off: u64) -> u64 {
        unsafe {
            let spans = opt_slice(self.spans, self.nspans as usize);
            sift_rs_f2b_cow_logical_to_phys(spans, self.span_borrowed, self.nspans, self.borrowed_total, off)
        }
    }
    pub(crate) fn new(limit: u64, mcxt: *mut sift_abi::HostMemCtx, prior: *const CScopeCowDir) -> Self {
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
            marks: false,
            refers_to_reused: false,
            budgeted: false,
        }
    }
    pub(crate) unsafe fn close(&mut self, unwind: bool, _err: *mut SiftErrBuf) {
        if !self.file.is_null() {
            let _ = unsafe { sift_pg_buffile_close(&mut self.file, unwind) };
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
impl PackedOut {
    unsafe fn grow_spans(&mut self) -> Result<(), SiftError> {
        let new_cap = (self.cap.saturating_mul(2)).max(self.nspans + 1).max(16);
        unsafe {
            call_host(|eb| {
                let s_sz = (new_cap as usize) * size_of::<CScopeCowSpan>();
                let b_sz = (new_cap as usize) * size_of::<u64>();
                let ns = sift_host_alloc(self.mcxt, ptr::null_mut(), s_sz, 0, false, eb).cast::<CScopeCowSpan>();
                if ns.is_null() {
                    return SiftStatus::ErrOom;
                }
                let nb = sift_host_alloc(self.mcxt, ptr::null_mut(), b_sz, 0, false, eb).cast::<u64>();
                if nb.is_null() {
                    sift_host_free(ns);
                    return SiftStatus::ErrOom;
                }
                if self.nspans > 0 {
                    sift_pg_base::guard::copy_opt(self.spans, ns, self.nspans as usize);
                    sift_pg_base::guard::copy_opt(self.span_borrowed, nb, self.nspans as usize);
                }
                if !self.spans.is_null() {
                    sift_host_free(self.spans);
                }
                if !self.span_borrowed.is_null() {
                    sift_host_free(self.span_borrowed);
                }
                self.spans = ns;
                self.span_borrowed = nb;
                self.cap = new_cap;
                SiftStatus::Ok
            })
        }
    }
}
impl ScopeOut for PackedOut {
    fn append(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        let len = bytes.len() as u64;
        unsafe {
            if self.file.is_null() && (len > self.limit || (self.bytes.len() as u64) > self.limit - len) {
                sift_pg_buffile_create_temp(self.mcxt, &mut self.file)?;
                if !self.bytes.is_empty() {
                    sift_pg_buffile_write(self.file, self.bytes.as_ptr().cast(), self.bytes.len() as u64)?;
                    self.bytes = Vec::new();
                }
                self.file_at_end = true;
            }
            if self.file.is_null() {
                self.bytes.extend_from_slice(bytes);
            } else {
                if !self.file_at_end {
                    sift_rs_f2b_scope_file_seek(self.file, self.phys_len)?;
                    self.file_at_end = true;
                }
                sift_pg_buffile_write(self.file, bytes.as_ptr().cast(), len)?;
            }
        }
        self.phys_len += len;
        Ok(())
    }
    fn len(&self) -> u64 {
        self.phys_len + self.borrowed_total
    }
    fn takes_marks(&self) -> bool {
        self.marks
    }
    fn takes_reused_marks(&self) -> bool {
        self.marks && !self.prior.is_null()
    }
    fn refers_to_reused(&self) -> bool {
        self.refers_to_reused
    }
    fn mark(&mut self, off: u64, len: u64, tag: u16) -> Result<(), SiftError> {
        if !self.marks {
            return Ok(());
        }
        for at in (0..len).step_by(SIFT_SCOPE_COW_TARGET_PACKED as usize) {
            if self.nspans == self.cap {
                unsafe { self.grow_spans() }?;
            }
            let span = CScopeCowSpan {
                off: off + at,
                len: (len - at).min(SIFT_SCOPE_COW_TARGET_PACKED),
                header_blk: crate::scope::store::INVALID_BLOCK_NUMBER,
                tag,
                ..CScopeCowSpan::default()
            };
            // SAFETY: `grow_spans` made room for the span at `nspans`.
            unsafe {
                *self.spans.add(self.nspans as usize) = span;
                *self.span_borrowed.add(self.nspans as usize) = self.borrowed_total;
            }
            self.nspans += 1;
        }
        Ok(())
    }
    fn mark_reused(&mut self, old_off: u64, len: u64, tag: u16) -> Result<bool, SiftError> {
        if !self.takes_reused_marks() || len == 0 {
            return Ok(false);
        }
        let (at, mut ok) = (self.len(), false);
        unsafe {
            sift_rs_f2b_cow_copy_spans(
                self.prior,
                old_off,
                len,
                tag,
                at,
                &mut self.spans,
                &mut self.span_borrowed,
                &mut self.nspans,
                &mut self.cap,
                &mut self.borrowed_total,
                self.mcxt,
                &mut ok,
            )
        }?;
        Ok(ok)
    }
    fn write_at(&mut self, off: u64, bytes: &[u8]) -> Result<(), SiftError> {
        let at = unsafe { self.physical(off) };
        if self.file.is_null() {
            return self.bytes.write_at(at, bytes);
        }
        self.file_at_end = false;
        unsafe {
            sift_rs_f2b_scope_file_seek(self.file, at)?;
            sift_pg_buffile_write(self.file, bytes.as_ptr().cast(), bytes.len() as u64)
        }
    }
    fn stopped(&self) -> bool {
        self.budgeted && sift_pg_maint_step_spent()
    }
}
impl SectionRead for PackedOut {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
        let ph = unsafe { self.physical(off) };
        if !self.file.is_null() {
            self.file_at_end = false;
            return unsafe { sift_rs_f2b_scope_file_read(self.file, ph, dst.len() as u64, dst.as_mut_ptr()) };
        }
        dst.copy_from_slice(self.bytes.get(ph as usize..).and_then(|b| b.get(..dst.len())).ok_or_else(outside)?);
        Ok(())
    }
}
pub(crate) unsafe extern "C" fn file_read_fill_cb(arg: *mut c_void, off: u64, len: u64, out: *mut c_char) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_scope_file_read(arg.cast(), off, len, out.cast()));
    }
}
#[inline]
pub(crate) fn fits_inl(l: u64) -> bool {
    let aligned = (l + 7) & !7;
    aligned <= (SIFT_PAGE_PAYLOAD - size_of::<CPartHeaderData>() - size_of::<CSiftSecDirEntry>()) as u64
}
#[inline]
pub(crate) unsafe fn part_cost(rel: *mut HostRel, l: u64, inl: bool) -> u64 {
    unsafe {
        let np = if inl { 0 } else { payload_pages(l) };
        let ninline = ((SIFT_PAGE_PAYLOAD - size_of::<CPartHeaderData>() - size_of::<CSiftSecDirEntry>())
            / size_of::<CSiftExtent>()) as u32;
        sift_pg_part_write_cost(rel, np, ninline)
    }
}
#[inline]
unsafe fn ne_cost(rel: *mut HostRel, off: u64, len: u64) -> u64 {
    unsafe { if len == 0 || (off & SIFT_SCOPE_EXTENT_BIT) != 0 { 0 } else { part_cost(rel, len, fits_inl(len)) } }
}
unsafe fn upgrade_minor(rel: *mut HostRel, mn: u16, add: u64) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        sift_pg_col_meta_upgrade_minor(rel, mn, add, err);
        if err.status != SiftStatus::Ok as u32 { SiftStatus::ErrCorruptIndex } else { SiftStatus::Ok }
    })
}
pub(crate) unsafe fn enable_meas_only(rel: *mut HostRel, fl: u32) -> Result<(), sift_host::SiftError> {
    let mut add = if (fl & SIFT_SMETA_L1_MEAS_ONLY) != 0 { SIFT_F21_L1_MEAS_ONLY } else { 0 };
    if unsafe { sift_pg_rel_nblocks(rel) } == 0 || !unsafe { sift_pg_meta_is_f2(rel) } {
        return Ok(());
    }
    let (mut _is_sc, mut mn, mut _ext, mut _f25) = (false, 0u16, false, false);
    unsafe { sift_pg_col_meta_caps(rel, &mut _is_sc, &mut mn, &mut _ext, &mut _f25) };
    if (fl & SIFT_SMETA_NATIVE_V3) != 0 {
        add |= SIFT_F23_SCOPE_NATIVE;
    }
    if mn >= SIFT_F2_FMT_2_3 || (add & SIFT_F23_SCOPE_NATIVE) != 0 {
        let nm = if mn >= SIFT_F2_FMT_2_4 { SIFT_F2_FMT_2_4 } else { SIFT_F2_FMT_2_3 };
        add |= SIFT_F23_PAIR_JOURNAL | if mn >= SIFT_F2_FMT_2_4 { SIFT_F24_SMP2 } else { 0 };
        if mn < nm || (unsafe { sift_pg_col_meta_compat_flags(rel) } & add) != add {
            unsafe { upgrade_minor(rel, nm, add)? };
        }
    } else if add != 0 && (unsafe { sift_pg_col_meta_compat_flags(rel) } & add) != add {
        unsafe { upgrade_minor(rel, SIFT_F2_FMT_2_1, add)? };
    }
    Ok(())
}
pub(crate) unsafe fn read_root_hdr(
    rel: *mut HostRel,
    part_ptr: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSiftSecDirEntry,
    out: *mut *mut CScopeChunkExtent,
) -> Result<RootHdr, sift_host::SiftError> {
    unsafe {
        let (part, se) = (&*part_ptr, &*sec);
        if se.len < size_of::<RootHdr>() as u64 {
            sift_pg_seg_corrupt(rel, part.hdr().part_gen, c"Truncated scope root.".as_ptr())?;
        }
        let mut h = RootHdr::default();
        sift_pg_part_read_sec_bytes(rel, part_ptr, sec, 0, size_of::<RootHdr>() as u64, (&raw mut h).cast())?;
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
            sift_pg_seg_corrupt(rel, part.hdr().part_gen, c"Invalid scope root.".as_ptr())?;
        }
        if rc == 2 {
            sift_pg_seg_corrupt(rel, part.hdr().part_gen, c"Truncated scope extent directory.".as_ptr())?;
        }
        let len = (h.nextents as usize) * size_of::<CScopeChunkExtent>();
        let ex = crate::f2::scope::store::common::host_palloc(len.max(1), false)?.cast::<CScopeChunkExtent>();
        if let Err(e) =
            sift_pg_part_read_sec_bytes(rel, part_ptr, sec, size_of::<RootHdr>() as u64, len as u64, ex.cast())
        {
            sift_host_free(ex);
            return Err(e);
        }
        if sift_rs_f2b_cow_root_crc(h.owner_gen, h.first_gen, ex, h.nextents) != h.crc {
            sift_host_free(ex);
            sift_pg_seg_corrupt(rel, part.hdr().part_gen, c"Scope extent directory checksum mismatch.".as_ptr())?;
        }
        *out = ex;
        Ok(h)
    }
}
unsafe extern "C" fn fill_section_cb(section: *mut c_void, off: u64, len: u64, dst: *mut c_char) {
    unsafe {
        pg_global::result(|| (*section.cast::<Section<'_>>()).read_into(off, opt_slice_mut(dst.cast(), len as usize)));
    }
}
#[cfg(feature = "testing")]
#[inline]
unsafe fn note_part_blocks(p: &CSiftPart) {
    let mut b = 1u64 + (p.nextlist_pages() as u64);
    for ex in p.extents() {
        b += u64::from(ex.nblocks);
    }
    count_extent_bytes(b * (BLCKSZ as u64));
}
unsafe fn store_extent(
    rel: *mut HostRel,
    ord: i32,
    gen_base: u64,
    sl: u32,
    ex: *mut CScopeChunkExtent,
    pk: Section<'_>,
    old_ptr: *const CScopeChunkReader,
    off: &mut u64,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if len == 0 {
            *off = 0;
            return Ok(());
        }
        if (*off & SIFT_SCOPE_EXTENT_BIT) != 0 {
            let pv = ((*off & !SIFT_SCOPE_EXTENT_BIT) >> 32) as u32;
            let ok = !old_ptr.is_null() && {
                let o = &*old_ptr;
                pv < o.nextents && (*o.extents.add(pv as usize)).len == len
            };
            if !ok {
                return sift_pg_invariant_fail(c"invalid scope chunk reuse".as_ptr());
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
            let mut slc = pk.range(*off, len)?;
            let mut sec = CSecInput {
                tag: SEC_SCOPE_CHUNK,
                flags: SIFT_SEC_FLAG_REQUIRED,
                _pad0: 0,
                data: ptr::null(),
                len,
                inline_in_header: false,
                _pad1: [0; 7],
                fill: Some(fill_section_cb),
                fill_arg: (&raw mut slc).cast(),
            };
            let cx = crate::f2::scope::store::common::mcxt_create_child(c"sift scope extent write", false)?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            if fits_inl(len) {
                let mut b: *mut u8 = ptr::null_mut();
                if let Err(e) = crate::call_host_ptr(|err| {
                    b = sift_host_alloc(cx, ptr::null_mut(), len as usize, 0, false, err);
                    if b.is_null() { SiftStatus::ErrOom } else { SiftStatus::Ok }
                }) {
                    drop(_mcxt);
                    sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
                    return Err(e);
                }
                fill_section_cb((&raw mut slc).cast(), 0, len, b.cast());
                sec.data = b.cast();
                sec.fill = None;
            }
            let mut rf = CSiftManifestScopeRef::default();
            let st = sift_rs_f2b_write_sections(
                rel,
                ord,
                &raw const sec,
                1,
                gen_base + u64::from(sl),
                0,
                ptr::null_mut(),
                &mut rf,
            );
            let mut pt = ptr::null_mut();
            let st = if st.is_ok() { sift_pg_part_open(rel, rf.header_blk, rf.meta_gen, 0, &mut pt) } else { st };
            if st.is_ok() {
                #[cfg(feature = "testing")]
                {
                    count_extent_writes(1);
                    count_extent_payload(len);
                    note_part_blocks(&*pt);
                }
                let total_ext = (*pt).hdr().total_extents;
                *ex.add(sl as usize) = CScopeChunkExtent {
                    chunk_gen: rf.meta_gen,
                    len,
                    header_blk: rf.header_blk,
                    extent_count: total_ext,
                };
            }
            drop(_mcxt);
            sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
            st?;
        }
        *off = SIFT_SCOPE_EXTENT_BIT | (u64::from(sl) << 32);
        Ok(())
    }
}
struct RootOut<'a> {
    hdr: RootHdr,
    exts: *mut CScopeChunkExtent,
    pk: Section<'a>,
}
unsafe extern "C" fn fill_root_cb(a: *mut c_void, mut off: u64, mut len: u64, mut dst: *mut c_char) {
    let r = unsafe { &*a.cast::<RootOut<'_>>() };
    let hdr_sz = size_of::<RootHdr>() as u64;
    let pfx = hdr_sz + u64::from(r.hdr.nextents) * (size_of::<CScopeChunkExtent>() as u64);
    if off < hdr_sz {
        let n = len.min(hdr_sz - off);
        unsafe {
            sift_pg_base::guard::copy_opt(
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
            sift_pg_base::guard::copy_opt(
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
        unsafe { pg_global::result(|| r.pk.read_into(off - pfx, opt_slice_mut(dst.cast(), len as usize))) };
    }
}
pub(crate) unsafe fn write_root_object(
    rel: *mut HostRel,
    ord: i32,
    out: &RefCell<PackedOut>,
    pk: Section<'_>,
    old: *const CScopeChunkReader,
    mut gen_id: u64,
    nk: u32,
    fl: u32,
    pt: *mut c_void,
    st_t: u64,
    mut tree: CScopeChunkTreeHdr,
    ref_out: *mut CSiftManifestScopeRef,
) -> Result<(), sift_host::SiftError> {
    unsafe {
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
            hdr: RootHdr { magic: F2B_ROOT_MAGIC, nextents, ..RootHdr::default() },
            exts: ptr::null_mut(),
            pk,
        };
        let sec_len = size_of::<RootHdr>() as u64
            + u64::from(nextents) * (size_of::<CScopeChunkExtent>() as u64)
            + u64::from(tree.hot_hdr_off)
            + u64::from(tree.hot_hdr_len);
        pk.read_slice(tree.chunks_off, &mut chs)?;
        for (i, a) in aux.iter_mut().enumerate() {
            pk.read_slice(aat + (i as u64) * 24, a)?;
        }
        if nopt > 0 {
            pk.read_slice(oat, &mut orng[..nopt])?;
        }
        if sift_pg_maint_step_active() {
            let mut cost = part_cost(rel, sec_len, false) + ne_cost(rel, tree.reserved[0], tree.reserved[1]);
            for ch in &chs {
                cost +=
                    ne_cost(rel, ch.hot_off, u64::from(ch.hot_len)) + ne_cost(rel, ch.cold_off, u64::from(ch.cold_len));
            }
            for a in &aux {
                cost += ne_cost(rel, a[0], a[1]);
            }
            for o in orng.iter().take(nopt) {
                cost += ne_cost(rel, o.blob_off, o.blob_len);
            }
            if !sift_pg_maint_can_write_since(cost, true, st_t) {
                *ref_out = CSiftManifestScopeRef::default();
                return Ok(());
            }
        }
        enable_meas_only(rel, fl)?;
        if gen_id == 0 {
            sift_pg_manifest_new_gen(rel, 1, &mut gen_id)?;
        }
        rt.hdr.owner_gen = gen_id;
        sift_pg_manifest_new_gen(rel, u64::from(nextents), &mut rt.hdr.first_gen)?;
        let mut exts = vec![CScopeChunkExtent::default(); nextents as usize];
        rt.exts = exts.as_mut_ptr();
        let (mut _is_sc, mut mn, mut _ext, mut f25_ok) = (false, 0u16, false, false);
        sift_pg_col_meta_caps(rel, &mut _is_sc, &mut mn, &mut _ext, &mut f25_ok);
        if mn >= SIFT_F2_FMT_2_3 && (sift_pg_col_meta_compat_flags(rel) & SIFT_F23_PAIR_JOURNAL) == 0 {
            upgrade_minor(rel, SIFT_F2_FMT_2_3, SIFT_F23_PAIR_JOURNAL)?;
        }
        for (c, ch) in chs.iter_mut().enumerate() {
            let cu = c as u32;
            store_extent(rel, ord, rt.hdr.first_gen, 2 * cu, rt.exts, pk, old, &mut ch.hot_off, u64::from(ch.hot_len))?;
            store_extent(
                rel,
                ord,
                rt.hdr.first_gen,
                2 * cu + 1,
                rt.exts,
                pk,
                old,
                &mut ch.cold_off,
                u64::from(ch.cold_len),
            )?;
        }
        out.borrow_mut().write_at(tree.chunks_off, record_bytes(&chs))?;
        for (i, a) in aux.iter_mut().enumerate() {
            let alen = a[1];
            store_extent(rel, ord, rt.hdr.first_gen, 2 * (nch as u32) + (i as u32), rt.exts, pk, old, &mut a[0], alen)?;
            out.borrow_mut().write_at(aat + (i as u64) * 24, record_bytes(a))?;
        }
        let rlen = tree.reserved[1];
        store_extent(rel, ord, rt.hdr.first_gen, 2 * (nch as u32) + 2, rt.exts, pk, old, &mut tree.reserved[0], rlen)?;
        if nopt > 0 {
            for (i, o) in orng.iter_mut().take(nopt).enumerate() {
                store_extent(
                    rel,
                    ord,
                    rt.hdr.first_gen,
                    2 * (nch as u32) + 3 + (i as u32),
                    rt.exts,
                    pk,
                    old,
                    &mut o.blob_off,
                    o.blob_len,
                )?;
            }
            out.borrow_mut().write_at(oat, record_bytes(&orng[..nopt]))?;
        }
        if tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            let tgt = if f25_ok { SIFT_F2_FMT_2_5 } else { SIFT_F2_FMT_2_4 };
            upgrade_minor(rel, tgt, SIFT_F25_SCOPE_OPT_SPLIT)?;
        }
        out.borrow_mut().write_at(0, record_bytes(core::slice::from_ref(&tree)))?;
        rt.hdr.crc = sift_rs_f2b_cow_root_crc(rt.hdr.owner_gen, rt.hdr.first_gen, rt.exts, rt.hdr.nextents);
        let sec =
            CSecInput::from_fill(SEC_SCOPE_ROOT, SIFT_SEC_FLAG_REQUIRED, sec_len, fill_root_cb, (&raw mut rt).cast());
        let mut rf = CSiftManifestScopeRef::default();
        sift_rs_f2b_write_sections(rel, ord, &raw const sec, 1, gen_id, nk, pt.cast(), &mut rf)?;
        #[cfg(feature = "testing")]
        {
            count_root_payload(sec_len);
            let mut op = ptr::null_mut();
            if sift_pg_part_open(rel, rf.header_blk, rf.meta_gen, 0, &mut op).is_ok() {
                note_part_blocks(&*op);
            }
        }
        *ref_out = rf;
        Ok(())
    }
}
