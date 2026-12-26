//! Live Rust FFI implementation replacing `src/col/f2/scope/chunk_em.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{ScopeEmSpan, decode_em_span};
use sift_host::SiftError;

use super::chunk_part_pack::sift_f2b_hook_write_mark;
use super::chunk_planes_io::{
    bytes_read, le_u16, le_u32, le_u64, sift_f2b_hook_chunk_stats_add, sift_f2b_hook_cow_has_range,
    sift_f2b_hook_ctree_em_info, sift_f2b_hook_ctree_has_cow, sift_f2b_hook_scope_write,
    sift_f2b_hook_scpool_find_source, sift_f2b_hook_scpool_same_source, sift_f2b_hook_write_meta,
};
use super::{
    CScopeEmSpan, CSiftScopeEntityMonthEntry, CSiftScopeSection, SEC_SCOPE_COW_CHUNK,
    SEC_SCOPE_COW_EM, SIFT_SCOPE_CHUNK_BYTES,
};
use crate::ffi_guard;

const EM_MEMBER_RANGE: u64 = 64;
const EM_ENTRY_SIZE: usize = size_of::<CSiftScopeEntityMonthEntry>();
const EM_ENTRY_WINDOW: u32 = (SIFT_SCOPE_CHUNK_BYTES / EM_ENTRY_SIZE) as u32;
const SIFT_SCOPE_BULK_LEVEL: i32 = 3;

/* ---- chunk_em.c ---- */

#[inline]
fn wire_put_var(dst: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        dst.push((v as u8) | 0x80);
        v >>= 7;
    }
    dst.push(v as u8);
}

#[inline]
fn wire_zig(v: i64) -> u64 {
    ((v as u64) << 1) ^ ((v >> 63) as u64)
}

#[inline]
fn member_range(member: i64) -> u64 {
    ((member as u64) ^ (1u64 << 63)) / EM_MEMBER_RANGE
}

struct EmPackCtx<'a> {
    raw: *const CSiftScopeSection,
    old_ctree: *mut c_void,
    old_has_cow: bool,
    old_em_start: u64,
    old_em_off: u64,
    old_spans: &'a [CScopeEmSpan],
    old_cubes_off: u64,
    old_ent_lo: usize,
    old_ent_hi: usize,
    out: *mut c_void,
    em_start: u64,
    packed_start: u64,
    tag: u16,
    spans: Vec<CScopeEmSpan>,
}

impl<'a> EmPackCtx<'a> {
    fn out_len(&self) -> u64 {
        let mut len = 0u64;
        let mut hm = false;
        let mut hmr = false;
        let mut rr = false;
        // SAFETY: `self.out` is a valid `SiftScopeWrite *`.
        unsafe {
            sift_f2b_hook_write_meta(self.out, &mut len, &mut hm, &mut hmr, &mut rr);
        }
        len
    }

    fn out_has_mark_reused(&self) -> bool {
        let mut len = 0u64;
        let mut hm = false;
        let mut hmr = false;
        let mut rr = false;
        // SAFETY: `self.out` is a valid `SiftScopeWrite *`.
        unsafe {
            sift_f2b_hook_write_meta(self.out, &mut len, &mut hm, &mut hmr, &mut rr);
        }
        hmr
    }

    fn old_span_at(
        &self,
        old_raw_off: u64,
        raw_len: u32,
        want_entries: bool,
    ) -> Option<CScopeEmSpan> {
        let idx = self.old_spans.partition_point(|s| s.raw_off < old_raw_off);
        let s = *self.old_spans.get(idx)?;
        if s.raw_off == old_raw_off && s.raw_len == raw_len && (s.entries != 0) == want_entries {
            Some(s)
        } else {
            None
        }
    }

    fn old_entry_by_cube(&self, old_cube_base: u64, raw_len: u32) -> Option<CScopeEmSpan> {
        if self.old_ent_lo >= self.old_ent_hi {
            return None;
        }
        let slice = &self.old_spans[self.old_ent_lo..self.old_ent_hi];
        let idx = slice.partition_point(|s| s.cube_base < old_cube_base);
        let s = *slice.get(idx)?;
        if s.entries != 0 && s.cube_base == old_cube_base && s.raw_len == raw_len {
            Some(s)
        } else {
            None
        }
    }

    fn try_reuse_span(
        &mut self,
        old_s: Option<CScopeEmSpan>,
        raw_off: u64,
        raw_len: u32,
        cube_base: u64,
    ) -> Result<bool, SiftError> {
        let Some(old_s) = old_s else {
            return Ok(false);
        };
        if !self.out_has_mark_reused() || !self.old_has_cow {
            return Ok(false);
        }
        let off = self.out_len();
        if !self.check_or_mark_old(&old_s, true)? {
            return Ok(false);
        }
        // SAFETY: `self.out` is a valid `SiftScopeWrite *`.
        unsafe {
            sift_f2b_hook_chunk_stats_add(1, 1);
        }
        self.spans.push(CScopeEmSpan {
            raw_off,
            blob_off: off - self.packed_start,
            cube_base,
            raw_len,
            blob_len: old_s.blob_len,
            encoded_len: old_s.encoded_len,
            entries: old_s.entries,
        });
        Ok(true)
    }

    fn emit_span(
        &mut self,
        raw_off: u64,
        raw_len: u32,
        encoded: Option<&[u8]>,
        cube_base: u64,
    ) -> Result<(), SiftError> {
        let off = self.out_len();
        let mut enc_sec = CSiftScopeSection {
            p: ptr::null(),
            len: 0,
            off: 0,
            read: None,
            arg: ptr::null_mut(),
        };
        let (src, src_off, len, is_entries) = match encoded {
            Some(buf) => {
                enc_sec.p = buf.as_ptr();
                enc_sec.len = buf.len() as u64;
                (
                    &enc_sec as *const CSiftScopeSection,
                    0u64,
                    buf.len() as u32,
                    1u32,
                )
            }
            None => (self.raw, self.em_start + raw_off, raw_len, 0u32),
        };
        let mut packed = Vec::new();
        let plen = super::pack_par::pack_subs_core(
            src,
            src_off,
            u64::from(len),
            ptr::null(),
            0,
            SIFT_SCOPE_BULK_LEVEL,
            Some(&mut packed),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )?;
        let packed_len = plen as u32;
        crate::guard::host_try(|eb| {
            // SAFETY: writes packed bytes to `self.out` under `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_scope_write(self.out, packed.as_ptr().cast(), plen, eb) }
        })?;
        crate::guard::host_try(|eb| {
            // SAFETY: marks written range on `self.out` under `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_write_mark(self.out, off, plen, self.tag, eb) }
        })?;
        self.spans.push(CScopeEmSpan {
            raw_off,
            blob_off: off - self.packed_start,
            cube_base,
            raw_len,
            blob_len: packed_len,
            encoded_len: len,
            entries: is_entries,
        });
        // SAFETY: updates optional testing counter.
        unsafe { sift_f2b_hook_chunk_stats_add(2, 1) };
        Ok(())
    }

    fn find_source(&self, off: u64, len: u64) -> Result<Option<u64>, SiftError> {
        if self.old_ctree.is_null() || self.old_spans.is_empty() {
            return Ok(None);
        }
        let mut src_off = 0u64;
        let mut found = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_scpool_find_source` guards the C call in `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_scpool_find_source(
                    self.raw,
                    off,
                    len,
                    self.old_ctree,
                    &mut src_off,
                    &mut found,
                    eb,
                )
            }
        })?;
        Ok(found.then_some(src_off))
    }

    fn emit_raw(&mut self, mut lo: u64, hi: u64, is_cube: bool) -> Result<(), SiftError> {
        let max_step = (16 * SIFT_SCOPE_CHUNK_BYTES) as u64;
        while lo < hi {
            let n = (hi - lo).min(max_step) as u32;
            if let Some(src_off) = self.find_source(self.em_start + lo, u64::from(n))?
                && src_off >= self.old_em_start
            {
                let old_s = self.old_span_at(src_off - self.old_em_start, n, false);
                if self.try_reuse_span(old_s, lo, n, 0)? {
                    lo += u64::from(n);
                    continue;
                }
            }
            self.emit_span(lo, n, None, 0)?;
            if is_cube {
                // SAFETY: updates optional testing counter.
                unsafe { sift_f2b_hook_chunk_stats_add(3, 1) };
            }
            lo += u64::from(n);
        }
        Ok(())
    }

    fn entry_at(
        &self,
        entries_off: u64,
        idx: u32,
    ) -> Result<CSiftScopeEntityMonthEntry, SiftError> {
        let mut buf = [0u8; EM_ENTRY_SIZE];
        bytes_read(
            self.raw,
            self.em_start + entries_off + u64::from(idx) * (EM_ENTRY_SIZE as u64),
            &mut buf,
        )?;
        Ok(CSiftScopeEntityMonthEntry {
            entity_id: i64::from_le_bytes(buf[0..8].try_into().unwrap_or([0; 8])),
            month_id: i32::from_le_bytes(buf[8..12].try_into().unwrap_or([0; 4])),
            cube_len: le_u32(&buf, 12),
            cube_off: le_u64(&buf, 16),
            is_excl: buf[24],
            day_mask_len: buf[25],
            pad: le_u16(&buf, 26),
            part_slot: le_u32(&buf, 28),
        })
    }

    fn check_or_mark_old(&self, old_s: &CScopeEmSpan, mark: bool) -> Result<bool, SiftError> {
        let abs_off = self.old_em_off + old_s.blob_off;
        let len = u64::from(old_s.blob_len);
        if mark {
            return super::scope_write_try_mark_reused(self.out, abs_off, len, self.tag);
        }
        let mut ok = false;
        super::call_eb(|eb| {
            // SAFETY: `sift_f2b_hook_cow_has_range` guards the C call in `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_cow_has_range(self.old_ctree, abs_off, len, self.tag, &mut ok, eb)
            }
        })?;
        Ok(ok)
    }

    fn encode_em_entry(
        encoded: &mut Vec<u8>,
        e: CSiftScopeEntityMonthEntry,
        member: &mut u64,
        month: &mut i64,
    ) {
        let cur = e.entity_id as u64;
        let month_base = if cur == *member { *month } else { 0 };
        wire_put_var(encoded, cur.wrapping_sub(*member));
        wire_put_var(encoded, wire_zig(i64::from(e.month_id) - month_base));
        wire_put_var(encoded, (u64::from(e.cube_len) << 1) | u64::from(e.is_excl));
        *member = cur;
        *month = i64::from(e.month_id);
    }

    fn emit_entries(
        &mut self,
        cubes_off: u64,
        entries_off: u64,
        nentries: u32,
    ) -> Result<(), SiftError> {
        let mut encoded = Vec::with_capacity(4096);
        let mut i = 0u32;
        while i < nentries {
            let first = i;
            let mut e = self.entry_at(entries_off, i)?;
            let mut last_e;
            let cube_base = e.cube_off;
            let range = member_range(e.entity_id);
            let mut member = 0u64;
            let mut month = 0i64;
            let mut has_part = false;
            encoded.clear();
            loop {
                last_e = e;
                has_part |= e.part_slot != 0;
                if !has_part {
                    Self::encode_em_entry(&mut encoded, e, &mut member, &mut month);
                }
                i += 1;
                if i == nentries {
                    break;
                }
                e = self.entry_at(entries_off, i)?;
                if i - first >= EM_ENTRY_WINDOW || member_range(e.entity_id) != range {
                    break;
                }
            }
            let raw_off = entries_off + u64::from(first) * (EM_ENTRY_SIZE as u64);
            let raw_len = (i - first) * (EM_ENTRY_SIZE as u32);
            let cubes_len = (last_e.cube_off + u64::from(last_e.cube_len)).wrapping_sub(cube_base);
            if has_part {
                if let Some(src_off) =
                    self.find_source(self.em_start + raw_off, u64::from(raw_len))?
                    && src_off >= self.old_em_start
                {
                    let old_s = self.old_span_at(src_off - self.old_em_start, raw_len, false);
                    if self.try_reuse_span(old_s, raw_off, raw_len, 0)? {
                        continue;
                    }
                }
                self.emit_span(raw_off, raw_len, None, 0)?;
            } else {
                if cubes_len > 0
                    && let Some(src_off) =
                        self.find_source(self.em_start + cubes_off + cube_base, cubes_len)?
                    && src_off >= self.old_em_start + self.old_cubes_off
                {
                    let old_cube_base = src_off - self.old_em_start - self.old_cubes_off;
                    let old_s = self.old_entry_by_cube(old_cube_base, raw_len);
                    if self.try_reuse_span(old_s, raw_off, raw_len, cube_base)? {
                        continue;
                    }
                }
                let slice_copy = encoded.clone();
                self.emit_span(raw_off, raw_len, Some(&slice_copy), cube_base)?;
            }
        }
        Ok(())
    }

    fn try_reuse_whole_em(&mut self, section_len: u64) -> Result<bool, SiftError> {
        if self.old_ctree.is_null()
            || !self.old_has_cow
            || self.old_spans.is_empty()
            || !self.out_has_mark_reused()
        {
            return Ok(false);
        }
        let mut same = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_f2b_hook_scpool_same_source` guards the C call in `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_scpool_same_source(
                    self.raw,
                    self.em_start,
                    section_len,
                    self.old_ctree,
                    self.old_em_start,
                    &mut same,
                    eb,
                )
            }
        })?;
        if !same {
            return Ok(false);
        }
        let mut covered = 0u64;
        for &old_s in self.old_spans {
            if covered >= section_len {
                break;
            }
            if old_s.raw_off != covered
                || old_s.raw_off + u64::from(old_s.raw_len) > section_len
                || !self.check_or_mark_old(&old_s, false)?
            {
                return Ok(false);
            }
            covered += u64::from(old_s.raw_len);
        }
        if covered != section_len {
            return Ok(false);
        }
        for i in 0..self.old_spans.len() {
            let old_s = self.old_spans[i];
            if old_s.raw_off >= section_len {
                break;
            }
            if !self.try_reuse_span(Some(old_s), old_s.raw_off, old_s.raw_len, old_s.cube_base)? {
                return Err(SiftError::CorruptIndex {
                    msg: "entity-month pack: verified cow span missing".to_owned(),
                    detail: String::new(),
                });
            }
        }
        Ok(true)
    }

    fn finish(
        &mut self,
        mut entries_end: u64,
        len: u64,
        section_len: u64,
        pair_data: u64,
    ) -> Result<u64, SiftError> {
        if pair_data != 0 {
            if entries_end < section_len {
                self.emit_raw(entries_end, section_len, false)?;
            }
            self.tag = SEC_SCOPE_COW_CHUNK;
            self.emit_raw(section_len, pair_data - self.em_start, false)?;
            entries_end = pair_data - self.em_start;
        }
        self.emit_raw(entries_end, len, false)?;
        let n = self.spans.len() as u32;
        let span_bytes = (self.spans.len() * size_of::<CScopeEmSpan>()) as u64;
        if span_bytes > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: `sift_f2b_hook_scope_write` guards PG write in `SIFT_HOST_TRY`.
                unsafe {
                    sift_f2b_hook_scope_write(
                        self.out,
                        self.spans.as_ptr().cast::<c_void>(),
                        span_bytes,
                        eb,
                    )
                }
            })?;
        }
        crate::guard::host_try(|eb| {
            // SAFETY: writes 4-byte `n` trailer via `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_scope_write(self.out, (&raw const n).cast::<c_void>(), 4, eb) }
        })?;
        Ok(self.out_len() - self.packed_start)
    }
}

/// Replaces `sift_scope_em_pack` (`src/col/f2/scope/chunk_em.c`).
///
/// # Safety
/// `raw`, `out`, `bytes_out`, and `err` must be valid pointers; `old_ctree` may be null.
pub(crate) unsafe fn sift_rs_f2b_em_pack(
    raw: *const CSiftScopeSection,
    start: u64,
    len: u64,
    section_len: u64,
    pair_data: u64,
    old_ctree: *mut c_void,
    out: *mut c_void,
    bytes_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut old_em_start = 0u64;
        let mut old_em_off = 0u64;
        let mut old_spans_ptr: *const CScopeEmSpan = ptr::null();
        let mut old_nspans = 0u32;
        let old_has_cow = if !old_ctree.is_null() {
            // SAFETY: `old_ctree` is a valid `ScopeChunkReader *`.
            unsafe {
                sift_f2b_hook_ctree_em_info(
                    old_ctree,
                    &mut old_em_start,
                    &mut old_em_off,
                    &mut old_spans_ptr,
                    &mut old_nspans,
                );
                sift_f2b_hook_ctree_has_cow(old_ctree)
            }
        } else {
            false
        };
        let old_spans: &[CScopeEmSpan] = if !old_spans_ptr.is_null() && old_nspans > 0 {
            // SAFETY: `old_ctree->em_spans` holds `old_nspans` valid `ScopeEmSpan` records.
            unsafe { slice::from_raw_parts(old_spans_ptr, old_nspans as usize) }
        } else {
            &[]
        };
        let mut packed_start = 0u64;
        let mut hm = false;
        let mut hmr = false;
        let mut rr = false;
        // SAFETY: `out` is a valid `SiftScopeWrite *`.
        unsafe {
            sift_f2b_hook_write_meta(out, &mut packed_start, &mut hm, &mut hmr, &mut rr);
        }
        let mut ctx = EmPackCtx {
            raw,
            old_ctree,
            old_has_cow,
            old_em_start,
            old_em_off,
            old_spans,
            old_cubes_off: 0,
            old_ent_lo: 0,
            old_ent_hi: 0,
            out,
            em_start: start,
            packed_start,
            tag: SEC_SCOPE_COW_EM,
            spans: Vec::new(),
        };
        if ctx.try_reuse_whole_em(section_len)? {
            let total = ctx.finish(section_len, len, section_len, pair_data)?;
            // SAFETY: caller provides writable `bytes_out`.
            unsafe { *bytes_out = total };
            return Ok(());
        }
        if !old_spans.is_empty() {
            let mut lo = 0usize;
            while lo < old_spans.len() && old_spans[lo].entries == 0 {
                lo += 1;
            }
            ctx.old_ent_lo = lo;
            while lo < old_spans.len() && old_spans[lo].entries != 0 {
                lo += 1;
            }
            ctx.old_ent_hi = lo;
        }
        let mut hdr = [0u8; 40];
        bytes_read(raw, start + section_len - 40, &mut hdr)?;
        let nentries = le_u32(&hdr, 4);
        let entries_off = le_u64(&hdr, 24);
        let cubes_off = le_u64(&hdr, 32);
        let mut cube_start = 0u64;
        let mut cubes_end = 0u64;
        let mut range = 0u64;
        for i in 0..nentries {
            let e = ctx.entry_at(entries_off, i)?;
            let bucket = member_range(e.entity_id);
            if i > 0 && bucket != range {
                ctx.emit_raw(cube_start, cubes_off + e.cube_off, true)?;
                cube_start = cubes_off + e.cube_off;
            }
            cubes_end = cubes_off + e.cube_off + u64::from(e.cube_len);
            range = bucket;
        }
        ctx.emit_raw(cube_start, cubes_end, true)?;
        ctx.emit_raw(cubes_end.max(cube_start), entries_off, false)?;
        ctx.emit_entries(cubes_off, entries_off, nentries)?;
        let total = ctx.finish(
            entries_off + u64::from(nentries) * (EM_ENTRY_SIZE as u64),
            len,
            section_len,
            pair_data,
        )?;
        // SAFETY: caller provides writable `bytes_out`.
        unsafe { *bytes_out = total };
        Ok(())
    })
}

/// Replaces `sift_scope_em_decode` (`src/col/f2/scope/chunk_em.c`) directly via
/// `sift_f2_scope_store::chunk_wire::decode_em_span`.
///
/// # Safety
/// `s`, `encoded` (`s.encoded_len` bytes), and `entries` (`s.raw_len / 32` entries)
/// must be valid pointers.
pub unsafe extern "C" fn sift_scope_em_decode(
    s: *const CScopeEmSpan,
    encoded: *const u8,
    entries: *mut CSiftScopeEntityMonthEntry,
) -> bool {
    if s.is_null() || (encoded.is_null() && entries.is_null()) {
        return false;
    }
    // SAFETY: `s` is a valid `ScopeEmSpan *`.
    let cs = unsafe { *s };
    let span = ScopeEmSpan {
        raw_off: cs.raw_off,
        blob_off: cs.blob_off,
        cube_base: cs.cube_base,
        raw_len: cs.raw_len,
        blob_len: cs.blob_len,
        encoded_len: cs.encoded_len,
        entries: cs.entries,
    };
    let enc_slice = if cs.encoded_len == 0 {
        &[][..]
    } else {
        if encoded.is_null() {
            return false;
        }
        // SAFETY: caller guarantees `encoded` holds `cs.encoded_len` readable bytes.
        unsafe { slice::from_raw_parts(encoded, cs.encoded_len as usize) }
    };
    let Ok(decoded) = decode_em_span(&span, enc_slice) else {
        return false;
    };
    for (i, e) in decoded.iter().enumerate() {
        // SAFETY: caller guarantees `entries` holds `s.raw_len / 32` writable records.
        unsafe {
            *entries.add(i) = CSiftScopeEntityMonthEntry {
                entity_id: e.entity_id,
                month_id: e.month_id,
                cube_len: e.cube_len,
                cube_off: e.cube_off,
                is_excl: e.is_excl,
                day_mask_len: e.day_mask_len,
                pad: 0,
                part_slot: e.part_slot,
            };
        }
    }
    true
}
