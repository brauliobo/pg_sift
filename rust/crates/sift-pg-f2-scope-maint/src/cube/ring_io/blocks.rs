use super::*;
use crate::cube::abi::Section;
use crate::cube::abi::SectionRead;
use sift_pg_base::colz;
pub(crate) struct TopKBlocks {
    disk: Section<'static>,
    cx: *mut HostMemCtx,
    parent_cx: *mut HostMemCtx,
    meta: *const SiftScopeMetaC,
    count: u32,
    cap: u32,
    wide: bool,
    loaded: bool,
    clock: u64,
    fences: *mut SiftScopeTopKBlock64C,
    cache: [TopKCache; TOPK_CACHE_SLOTS],
}
fn bad_fences() -> SiftError {
    crate::err_of(SiftStatus::ErrCorruptOtherData, "invalid scope ring block fences")
}
pub(crate) fn topk_blocks(sec: Section<'_>) -> Option<*mut TopKBlocks> {
    sec.reader().map(core::cell::UnsafeCell::get)
}
impl TopKBlocks {
    unsafe fn of<'s>(sec: Section<'_>) -> Option<&'s mut Self> {
        sec.reader::<Self>().map(core::cell::UnsafeCell::get).map(|blocks| unsafe { &mut *blocks })
    }
    fn fences(&self) -> &[SiftScopeTopKBlock64C] {
        unsafe { sift_pg_base::guard::opt_slice(self.fences, self.count as usize + 1) }
    }
    fn block(&self, i: u32) -> (SiftScopeTopKBlock64C, SiftScopeTopKBlock64C) {
        let fences = self.fences();
        (fences[i as usize], fences[i as usize + 1])
    }
    fn raw_len(&self) -> u64 {
        self.fences()[self.count as usize].raw_off
    }
    fn publish(&mut self, m: &SiftScopeMetaC) {
        unsafe { m.topk.set(Section::shared(self, self.raw_len())) };
        m.topk_cx.set(self.cx);
        m.topk_stored.set(self.disk.len());
        m.topk_packed.set(false);
    }
    fn ensure_loaded(&mut self) -> Result<bool, SiftError> {
        if self.loaded {
            return Ok(true);
        }
        unsafe {
            sift_f2a_allocset_create(
                sift_pg_base::pg::context(self.parent_cx),
                c"sift scope ring blocks",
                &mut self.cx,
            )?;
            let loaded = self.load_fences();
            if !matches!(loaded, Ok(true)) {
                sift_f2a_mcxt_delete(core::mem::replace(&mut self.cx, ptr::null_mut()));
                self.fences = ptr::null_mut();
                return loaded;
            }
            if let Some(m) = self.meta.as_ref()
                && m.topk
                    .get()
                    .reader::<Self>()
                    .map(core::cell::UnsafeCell::get)
                    .is_some_and(|blocks| ptr::eq(blocks, self))
            {
                self.publish(m);
            }
        }
        Ok(true)
    }
    fn load_fences(&mut self) -> Result<bool, SiftError> {
        let n = self.count as usize + 1;
        let entry_sz = if self.wide { size_of::<SiftScopeTopKBlock64C>() } else { size_of::<SiftScopeTopKBlockC>() };
        let Some(dir) = self.disk.len().checked_sub((n * entry_sz) as u64).filter(|_| self.count >= 2) else {
            return Ok(false);
        };
        let fences = unsafe {
            self.fences =
                palloc_in(sift_pg_base::pg::context(self.cx), n * size_of::<SiftScopeTopKBlock64C>(), true).cast();
            sift_pg_base::guard::opt_slice_mut(self.fences, n)
        };
        if self.wide {
            self.disk.read_slice(dir, fences)?;
        } else {
            let mut small = vec![SiftScopeTopKBlockC::default(); n];
            self.disk.read_slice(dir, &mut small)?;
            for (fence, sm) in fences.iter_mut().zip(&small) {
                fence.raw_off = u64::from(sm.raw_off);
                fence.stored_off = u64::from(sm.stored_off);
            }
        }
        if fences[0].raw_off != 0 || fences[0].stored_off != 0 || fences[n - 1].stored_off != dir {
            return Ok(false);
        }
        for w in fences.windows(2) {
            let (a, z) = (w[0], w[1]);
            if z.raw_off < a.raw_off || z.stored_off < a.stored_off {
                return Ok(false);
            }
            let (raw, stored) = (z.raw_off - a.raw_off, z.stored_off - a.stored_off);
            if raw > u64::from(self.cap) || stored > raw || raw > stored.saturating_mul(255) {
                return Ok(false);
            }
            if stored < raw {
                require_lz4()?;
            }
        }
        self.loaded = true;
        Ok(true)
    }
    fn unpack(&mut self, i: u32) -> Result<&[u8], SiftError> {
        unsafe {
            let (a, z) = self.block(i);
            let raw = (z.raw_off - a.raw_off) as usize;
            self.clock += 1;
            let slot = if let Some(hit) = self.cache.iter().position(|s| s.used != 0 && s.block == i) {
                hit
            } else {
                let mut victim = 0;
                for s in 1..TOPK_CACHE_SLOTS {
                    if self.cache[s].used < self.cache[victim].used {
                        victim = s;
                    }
                }
                let packed = self.disk.view(a.stored_off, z.stored_off - a.stored_off)?;
                require_lz4()?;
                let slot = &mut self.cache[victim];
                slot.used = 0;
                let dst = {
                    if slot.cap < raw {
                        slot.raw = regrow_in(self.cx, slot.raw, raw);
                        slot.cap = raw;
                    }
                    sift_pg_base::guard::opt_slice_mut(slot.raw, raw)
                };
                if !lz4_decompress_exact(&packed, dst) {
                    return Err(crate::err_of(SiftStatus::ErrCorruptOtherData, "invalid compressed scope ring block"));
                }
                slot.block = i;
                victim
            };
            self.cache[slot].used = self.clock;
            Ok({ sift_pg_base::guard::opt_slice(self.cache[slot].raw, raw) })
        }
    }
}
impl SectionRead for TopKBlocks {
    fn read_at(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.ensure_loaded()? {
            return Err(bad_fences());
        }
        let lo = self.fences()[1..self.count as usize].partition_point(|f| f.raw_off <= off) as u32;
        let (a, z) = self.block(lo);
        if off + dst.len() as u64 > z.raw_off {
            return Err(crate::err_of(SiftStatus::ErrCorruptOtherData, "scope ring crosses its key block"));
        }
        let at = off - a.raw_off;
        if z.stored_off - a.stored_off == z.raw_off - a.raw_off {
            return self.disk.read_into(a.stored_off + at, dst);
        }
        let at = at as usize;
        dst.copy_from_slice(&self.unpack(lo)?[at..at + dst.len()]);
        Ok(())
    }
}
pub(in crate::cube) fn sift_rs_f2a_scope_topk_open_blocks(m: &SiftScopeMetaC, wide: bool) -> Result<bool, SiftError> {
    unsafe {
        let disk = m.topk.get();
        if let Some(b) = TopKBlocks::of(disk) {
            b.meta = m;
            let loaded = b.ensure_loaded()?;
            if loaded {
                b.publish(m);
            }
            return Ok(loaded);
        }
        let count = m.hdr.nkeys.div_ceil(SIFT_SCOPE_KEY_BLOCK);
        let entry_sz = if wide { size_of::<SiftScopeTopKBlock64C>() } else { size_of::<SiftScopeTopKBlockC>() };
        let stored = disk.len();
        if count < 2 || stored < ((count as usize + 1) * entry_sz) as u64 {
            return Ok(false);
        }
        let blocks = palloc(size_of::<TopKBlocks>(), true).cast::<TopKBlocks>();
        blocks.write(TopKBlocks {
            disk: disk.unbound(),
            cx: ptr::null_mut(),
            parent_cx: sift_host_current_mcxt(),
            meta: m,
            count,
            cap: SIFT_SCOPE_KEY_BLOCK
                * m.ntopk_rings
                * SIFT_SCOPE_TOPK_CAP as u32
                * size_of::<SiftScopeTopKEntryWideC>() as u32,
            wide,
            loaded: false,
            clock: 0,
            fences: ptr::null_mut(),
            cache: [TopKCache { block: 0, used: 0, raw: ptr::null_mut(), cap: 0 }; TOPK_CACHE_SLOTS],
        });
        m.topk.set(Section::shared(&mut *blocks, stored));
        m.topk_cx.set(ptr::null_mut());
        m.topk_stored.set(stored);
        if m.topk_packed.get() {
            return Ok(true);
        }
        let loaded = (*blocks).ensure_loaded();
        if !matches!(loaded, Ok(true)) {
            m.topk.clear();
            pfree(blocks);
        }
        loaded
    }
}
pub fn sift_rs_f2a_scope_topk_can_append(old: &SiftScopeMetaC, add_len: u64) -> Result<bool, SiftError> {
    if !old.topk_raw.get().is_null() {
        return Ok(false);
    }
    let Some(b) = (unsafe { TopKBlocks::of(old.topk.get()) }) else {
        return Ok(!old.topk_packed.get());
    };
    if !b.ensure_loaded()? || b.count == 0 {
        return Ok(false);
    }
    let (last, end) = b.block(b.count - 1);
    Ok(end.raw_off - last.raw_off + add_len <= u64::from(b.cap))
}
fn topk_ranges(sec: Section<'_>) -> Result<Vec<(u64, u64)>, SiftError> {
    let mut ranges = match unsafe { TopKBlocks::of(sec) } {
        None => vec![(0, sec.len())],
        Some(_) if sec.is_empty() => Vec::new(),
        Some(b) => {
            if !b.ensure_loaded()? {
                return Err(bad_fences());
            }
            b.fences().windows(2).map(|w| (w[0].raw_off, w[1].raw_off - w[0].raw_off)).collect()
        }
    };
    ranges.retain(|r| r.1 != 0);
    Ok(ranges)
}
pub(in crate::cube) fn sift_rs_f2a_scope_topk_append_blocks(
    old: &SiftScopeMetaC,
    pat: Section<'_>,
    out: &mut dyn ScopeOut,
) -> Result<(u16, u64), SiftError> {
    unsafe {
        let old_topk = old.topk.get();
        let Some(b) = TopKBlocks::of(old_topk) else {
            if !old_topk.is_empty() {
                sift_f2a_scope_stream_range(out, old_topk, 0, old_topk.len())?;
            }
            for (off, len) in topk_ranges(pat)? {
                sift_f2a_scope_stream_range(out, pat, off, len)?;
            }
            return Ok((0, old_topk.len()));
        };
        let n = b.count;
        let (la, lz) = b.block(n - 1);
        let (last_raw, last_stored) = (lz.raw_off - la.raw_off, lz.stored_off - la.stored_off);
        if pat.is_empty() {
            sift_f2a_scope_stream_range(out, b.disk, 0, b.disk.len())?;
            let flags = if b.wide { SIFT_SEC_TOPK_BLOCKS64 } else { SIFT_SEC_TOPK_BLOCKS };
            return Ok((flags as u16, lz.raw_off));
        }
        if la.stored_off > 0 {
            sift_f2a_scope_stream_range(out, b.disk, 0, la.stored_off)?;
        }
        let new_raw = last_raw + pat.len();
        let mut raw = vec![0u8; new_raw as usize];
        let (kept, added) = raw.split_at_mut(last_raw as usize);
        if last_stored == last_raw {
            b.disk.read_into(la.stored_off, kept)?;
        } else {
            kept.copy_from_slice(b.unpack(n - 1)?);
        }
        for (off, len) in topk_ranges(pat)? {
            pat.read_into(off, &mut added[off as usize..(off + len) as usize])?;
        }
        let packed = (last_stored < last_raw && colz::available(SIFT_CC_ALG_LZ4))
            .then(|| lz4_try_compress(&raw))
            .flatten()
            .filter(|c| new_raw <= (c.len() as u64).saturating_mul(255));
        let bytes = packed.as_deref().unwrap_or(&raw);
        out.append(bytes)?;
        let mut fences = b.fences().to_vec();
        fences[n as usize] =
            SiftScopeTopKBlock64C { raw_off: lz.raw_off + pat.len(), stored_off: la.stored_off + bytes.len() as u64 };
        Ok((write_topk_fences_dir(out, &fences)? as u16, lz.raw_off))
    }
}
pub(super) fn write_topk_fences_dir(
    out: &mut dyn ScopeOut,
    fences: &[SiftScopeTopKBlock64C],
) -> Result<u32, SiftError> {
    let end = fences.last().copied().unwrap_or_default();
    if end.raw_off > u64::from(u32::MAX) || end.stored_off > u64::from(u32::MAX) {
        out.put_all(fences)?;
        return Ok(SIFT_SEC_TOPK_BLOCKS64);
    }
    let small: Vec<_> = fences
        .iter()
        .map(|f| SiftScopeTopKBlockC { raw_off: f.raw_off as u32, stored_off: f.stored_off as u32 })
        .collect();
    out.put_all(&small)?;
    Ok(SIFT_SEC_TOPK_BLOCKS)
}
