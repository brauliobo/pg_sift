use super::hot_cache_mvcc::{sift_scope_exact_cache_get, sift_scope_exact_cache_put};
use super::scratch::HeaderBatch;
use super::slot_abi::{
    CGranViewWrap, SiftScopeRowsFullC, sift_pg_w5a_batch_alloc, sift_pg_w5a_batch_room, sift_pg_w5a_corrupt,
    sift_pg_w5a_mcxt_alloc_huge, sift_pg_w5a_part_granule_hdrlen, sift_pg_w5a_part_read_granule_into,
    sift_pg_w5a_part_read_ranges, sift_pg_w5a_part_read_section, sift_pg_w5a_part_section,
    sift_pg_w5a_scope_build_em_live, slot_part_open,
};
use super::slot_meta_rt::sift_f2s_slot_gdesc;
use super::structs::{CScopeParts, CScopeSlot};
use crate::cube::abi::SiftScopePairProbeC;
use crate::f2::consts::{SIFT_PART_DESC_KNOWN_SECTIONS, SIFT_PART_DESC_VARIANT_EXC};
use crate::f2::cube::abi::SiftScopeOwnersC;
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners};
use crate::guard::opt_slice_mut;
use crate::host::{granule_head_ok, granule_section};
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::{CChunkRef, CGranuleView};
use crate::scope::store::dv_rt::slot_dirty;
use sift_f2_scope_store::ent_slot_alg::bisect_slot_range;

use crate::scope::store::list::meas_rt::CVariantExcSummary;
use crate::scope::store::pg::sift_pg_w4_granule_open_part;
use crate::scope::store::types::sift_pg_rel_locator_copy;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::ffi::{CByteRange, CRelFileLocator, CSiftGranuleDesc};
use sift_f2_scope_store::dims_slot_ent_exec::plan_header_batch;
use sift_f2_scope_store::ent_slot_alg::plan_chunk_project;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::PartViewRef;
const SIFT_PART_DESC_EXACT_MASK: u32 = 4;
use crate::f2::consts::SLOT_BATCH_MAX_GRANS;
const SLOT_BATCH_MAX_BYTES: usize = 131_072;
use crate::abi::consts::SEC_GRANULES;
use crate::f2::consts::SEC_VARIANT_EXC;
#[cfg(feature = "testing")]
pub(crate) static SIFT_F2S_META_PROBE_STEPS: super::PgBackendRaw<i64> = super::PgBackendRaw::new(0);
impl CScopeParts {
    fn loaded_granule(&self, gidx: u32) -> Option<(&CScopeSlot, u32)> {
        let slots = self.base_slots();
        let order = self.lazy_v3.then(|| unsafe { opt_slice(self.slot_order, slots.len()) });
        let (idx, g) = bisect_slot_range(slots.len(), gidx, |mid| {
            let idx = order.map_or(mid, |o| o[mid] as usize);
            let s = &slots[idx];
            (idx, s.base, s.ng, s.phys_first)
        })?;
        Some((&slots[idx], g))
    }
    pub(crate) fn granule(&self, gidx: u32) -> Result<(&CScopeSlot, u32), sift_host::SiftError> {
        if let Some(found) = self.loaded_granule(gidx) {
            return Ok(found);
        }
        unsafe { super::v3_rt::load_partition(self, gidx)? };
        self.loaded_granule(gidx)
            .ok_or_else(|| sift_host::SiftError::invariant("lazy v3 scope partition already loaded"))
    }
    pub(crate) unsafe fn require_granule(&self, gidx: u32) -> (&CScopeSlot, u32) {
        unsafe { crate::pg_result_val(self.base_relation(), || self.granule(gidx)) }
    }
}
#[repr(C)]
#[derive(Debug, Default)]
pub(crate) struct CGenMap {
    gen_arr: *mut u64,
    val_arr: *mut u32,
    mask: u32,
    _pad: u32,
}
sift_pg_base::from_zeros!(CGenMap);
impl CGenMap {
    pub(crate) fn new(expected: u32) -> Result<Self, SiftError> {
        let cap = sift_f2_scope_store::slot_dims::gen_map_capacity(expected);
        let gen_arr = super::common::host_palloc(cap as usize * size_of::<u64>(), true)?.cast();
        let val_arr = super::common::host_palloc(cap as usize * size_of::<u32>(), true)?.cast();
        Ok(Self { gen_arr, val_arr, mask: cap - 1, _pad: 0 })
    }
    pub(crate) fn from_summary(m: &crate::cube::abi::SiftScopeMetaC) -> Result<Self, SiftError> {
        let mut map = Self::new(m.hdr.nparts)?;
        for i in 0..m.hdr.nparts {
            let g = crate::cube::object::part_at(m, i)?.part_gen;
            if g != 0 && map.find(g).is_none() {
                map.insert(g, i);
            }
        }
        Ok(map)
    }
    pub(crate) unsafe fn from_manifest(mr: &super::types::CManifestRead) -> Result<Self, SiftError> {
        let entries = unsafe { opt_slice(mr.entries, mr.n.max(0) as usize) };
        let mut map = Self::new(entries.len() as u32)?;
        for (k, entry) in entries.iter().enumerate() {
            map.insert(entry.part_id + 1, k as u32);
        }
        Ok(map)
    }
    pub(crate) fn generations(&self) -> impl Iterator<Item = u64> + '_ {
        unsafe { opt_slice(self.gen_arr, self.mask as usize + 1) }.iter().copied().filter(|g| *g != 0)
    }
    pub(crate) unsafe fn release(self) {
        unsafe {
            super::common::host_pfree(self.gen_arr);
            super::common::host_pfree(self.val_arr);
        }
    }
    pub(crate) fn insert(&mut self, part_gen: u64, val: u32) {
        let cap = self.mask as usize + 1;
        let steps = unsafe {
            sift_f2_scope_store::slot_dims::gen_map_put(
                opt_slice_mut(self.gen_arr, cap),
                opt_slice_mut(self.val_arr, cap),
                self.mask,
                part_gen,
                val,
            )
        };
        #[cfg(feature = "testing")]
        unsafe {
            *SIFT_F2S_META_PROBE_STEPS.as_ptr() += i64::from(steps);
        }
        let _ = steps;
    }
    pub(crate) fn find(&self, part_gen: u64) -> Option<u32> {
        if part_gen == 0 || self.gen_arr.is_null() {
            return None;
        }
        let cap = self.mask as usize + 1;
        unsafe {
            sift_f2_scope_store::slot_dims::gen_map_find(
                opt_slice(self.gen_arr, cap),
                opt_slice(self.val_arr, cap),
                self.mask,
                part_gen,
            )
        }
    }
}
impl CScopeParts {
    pub(crate) unsafe fn slot_of_gen(&self, part_gen: u64) -> Result<Option<&CScopeSlot>, SiftError> {
        let slots = self.base_slots();
        let mut map = self.gen_map.take();
        let mut start = self.gen_map_n.replace(0) as usize;
        if start != slots.len() {
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.cx) };
            if map.gen_arr.is_null() || slots.len() * 2 > map.mask as usize + 1 {
                map = CGenMap::new(slots.len().max(1) as u32 * 2)?;
                start = 0;
            }
            for (i, slot) in slots.iter().enumerate().skip(start) {
                let g = slot.part_gen;
                if g == 0 {
                    continue;
                }
                if let Some(at) = map.find(g)
                    && (unsafe { slot_dirty(self, &slots[at as usize])? || !slot_dirty(self, slot)? })
                {
                    continue;
                }
                map.insert(g, i as u32);
            }
        }
        self.gen_map_n.set(slots.len() as i32);
        let slot = map.find(part_gen).map(|at| &slots[at as usize]);
        self.gen_map.set(map);
        Ok(slot)
    }
}
pub(crate) unsafe fn exceptions<'a>(p_ptr: &'a CScopeParts, s: &'a CScopeSlot) -> &'a [CVariantExcSummary] {
    unsafe {
        if (s.d.section_flags & (SIFT_PART_DESC_KNOWN_SECTIONS | SIFT_PART_DESC_VARIANT_EXC))
            == SIFT_PART_DESC_KNOWN_SECTIONS
        {
            return &[];
        }
        if !s.exc_read.get() {
            let part = slot_part_open(p_ptr, s);
            let (mut raw, mut len) = (ptr::null_mut(), 0u64);
            let (rel, mcxt) = (p_ptr.relation().as_ptr(), p_ptr.cx);
            crate::pg_result(rel, || {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcxt);
                sift_pg_w5a_part_read_section(
                    sift_pg_base::pg::held(rel),
                    &mut *part,
                    SEC_VARIANT_EXC,
                    &mut raw,
                    &mut len,
                )
            });
            s.exc.set(raw.cast());
            s.nexc.set(if raw.is_null() { 0 } else { (len / (size_of::<CVariantExcSummary>() as u64)) as u32 });
            s.exc_read.set(true);
        }
        opt_slice(s.exc.get(), s.nexc.get() as usize)
    }
}
pub(crate) unsafe fn sift_f2s_slot_leaf_exact(p_ptr: &CScopeParts, s: &CScopeSlot, phys: i32) -> bool {
    unsafe {
        if phys < 0 {
            return false;
        }
        if (s.d.section_flags & (SIFT_PART_DESC_KNOWN_SECTIONS | SIFT_PART_DESC_VARIANT_EXC))
            == SIFT_PART_DESC_KNOWN_SECTIONS
        {
            return true;
        }
        if (s.d.section_flags & SIFT_PART_DESC_EXACT_MASK) != 0 && phys < 64 {
            return ((s.d.variant_exact_mask >> phys) & 1) != 0;
        }
        let mut loc = CRelFileLocator::default();
        sift_pg_rel_locator_copy(p_ptr.relation().as_ptr(), &mut loc);
        if phys < 64
            && let Some(mask) = sift_scope_exact_cache_get(&loc, s.part_gen)
        {
            return ((mask >> phys) & 1) != 0;
        }
        let (mask, exact) = sift_f2_scope_store::slot_dims::compute_exact_mask(
            exceptions(p_ptr, s).iter().map(|e| e.col as u32),
            phys as u32,
        );
        sift_scope_exact_cache_put(&loc, s.part_gen, mask);
        exact
    }
}
unsafe fn read_headers(p: &CScopeParts, s: &CScopeSlot, g: u32, hdrlen: u32) {
    unsafe {
        let dir = super::slot_meta_rt::granule_window(p, s, g);
        let part = PartViewRef::from_ptr(s.part.get());
        let gs = sift_pg_w5a_part_section(&*s.part.get(), SEC_GRANULES);
        let end = (s.first.get() + s.count.get()).min(s.phys_first + s.ng);
        let room = sift_pg_w5a_batch_room(p.batch_mem, SLOT_BATCH_MAX_BYTES);
        let avail = (end - g).min(SLOT_BATCH_MAX_GRANS as u32);
        Phase::ReadHeaders.visit();
        let (off, entries) = ((*gs).off, &dir[..avail as usize]);
        let mut headers = [(0, 0, false); SLOT_BATCH_MAX_GRANS];
        for (dst, di) in headers.iter_mut().zip(entries) {
            let fits = part.is_some_and(|p| granule_section(p, &*ptr::from_ref(di).cast()).is_some());
            *dst = (di.data_off, di.data_len, fits);
        }
        let planned = plan_header_batch(off, hdrlen, entries.len(), room, &headers[..entries.len()]);
        let mut ranges = [CByteRange::default(); SLOT_BATCH_MAX_GRANS];
        let count = planned.map(|batch| {
            for (dst, &(off, len, dst_off)) in ranges.iter_mut().zip(&batch) {
                *dst = CByteRange { off, len, dst_off };
            }
            batch.len() as u32
        });
        crate::pg_result(p.relation().as_ptr(), || -> Result<(), sift_host::SiftError> {
            p.batch.set(HeaderBatch { slot: 0, first: 0, end: 0, headers: ptr::null_mut() });
            let cx = p.batch_cx.reset(p, c"sift scope batch headers")?;
            let Ok(n) = count else {
                return sift_pg_w5a_corrupt(
                    p.relation().as_ptr(),
                    c"Granule of the scope base lies outside its section.".as_ptr(),
                );
            };
            let hdrs = sift_pg_w5a_batch_alloc(p, sift_pg_base::pg::context(cx), (n as usize) * (hdrlen as usize))?;
            sift_pg_w5a_part_read_ranges(p.relation(), s.part.get(), ranges.as_ptr(), n as i32, hdrs)?;
            #[cfg(feature = "testing")]
            {
                let pid = sift_pg_base::pg::externs::MyProcPid;
                let generation = s.part_gen;
                super::pg_leaf::span(&format!("batch {pid} {generation} {g} {n} {}", n * hdrlen));
                for (i, r) in ranges.iter().take(n as usize).enumerate() {
                    super::pg_leaf::span(&format!("read {pid} {generation} {} -1 {} {}", g as usize + i, r.off, r.len));
                }
            }
            let slot = p.slot_index(s);
            p.batch.set(HeaderBatch { slot, first: g, end: g + n, headers: hdrs });
            Ok(())
        });
    }
}
pub(crate) unsafe fn sift_f2s_build_view(
    p: &CScopeParts,
    s: &CScopeSlot,
    g: u32,
    gd_out: &mut CSiftGranuleDesc,
) -> CGranuleView {
    unsafe {
        let hdrlen = sift_pg_w5a_part_granule_hdrlen(s.part.get());
        Phase::BuildView.visit();
        let slot_idx = p.slot_index(s);
        if !p.batch.get().covers(slot_idx, g) {
            read_headers(p, s, g, hdrlen);
        }
        let gd = *sift_f2s_slot_gdesc(p, s, g);
        *gd_out = gd;
        let batch = p.batch.get();
        let rec = batch.headers.add(((g - batch.first) as usize) * (hdrlen as usize));
        let mut gv: CGranuleView = FromZeros::new_zeroed();
        crate::pg_try_fn(p.relation().as_ptr(), || {
            let head = opt_slice(rec.cast::<u8>(), 8);
            let desc = &*(&raw const gd).cast();
            if !PartViewRef::from_ptr(s.part.get()).is_some_and(|part| granule_head_ok(part, head, desc)) {
                return sift_pg_w5a_corrupt(
                    p.relation().as_ptr(),
                    c"Granule of the scope base does not start with its header.".as_ptr(),
                );
            }
            sift_pg_w4_granule_open_part(p.relation().as_ptr(), s.part.get(), rec, gd.data_len, &gd, &mut gv)
        });
        #[cfg(feature = "testing")]
        {
            let pid = sift_pg_base::pg::externs::MyProcPid;
            let generation = s.part_gen;
            let base = (*sift_pg_w5a_part_section(&*s.part.get(), SEC_GRANULES)).off + gd.data_off;
            let count = usize::from((*gv.hdr).nchunks);
            let chunks = {
                let ptr: *const CChunkRef = gv.hdr.add(1).cast();
                opt_slice(ptr, count)
            };
            super::pg_leaf::span(&format!("record {pid} {generation} {g} {base} {} {count}", gd.data_len));
            for (i, c) in chunks.iter().enumerate().skip(1) {
                super::pg_leaf::span(&format!(
                    "chunk {pid} {generation} {g} {i} {} {}",
                    base + u64::from(c.off),
                    c.len
                ));
            }
        }
        gv
    }
}
pub(crate) unsafe fn sift_f2s_project(
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    g: u32,
    view: &mut CGranuleView,
    want: *mut bool,
) {
    unsafe {
        let (p, s, refs, want) = {
            let n = usize::from((*view.hdr).nchunks);
            (
                p_ptr,
                s,
                {
                    let ptr: *const CChunkRef = view.hdr.add(1).cast();
                    sift_pg_base::guard::opt_slice(ptr, n)
                },
                opt_slice_mut(want, n.saturating_sub(1)),
            )
        };
        let nchunks = refs.len();
        let base =
            (*sift_pg_w5a_part_section(&*s.part.get(), SEC_GRANULES)).off + sift_f2s_slot_gdesc(p_ptr, s, g).data_off;
        let old = crate::guard::opt_slice(view.chunks, nchunks);
        Phase::Project.visit();
        crate::pg_try_fn(p.relation().as_ptr(), || {
            let chunks =
                crate::f2::scope::store::common::host_palloc(nchunks.max(1) * size_of::<*const c_char>(), true)?
                    .cast::<*const c_char>();
            if chunks.is_null() {
                return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
            }
            let out = sift_pg_base::guard::opt_slice_mut(chunks, nchunks);
            if !old.is_empty() {
                out[1..].copy_from_slice(&old[1..]);
            }
            let columns =
                refs.iter().zip(out.iter()).skip(1).map(|(cr, ptr)| (cr.off, cr.len, cr.flags, !ptr.is_null()));
            let (planned, bytes) = plan_chunk_project(base, columns, want);
            if !planned.is_empty() {
                let ranges: Vec<_> =
                    planned.iter().map(|r| CByteRange { off: r.off, len: r.len, dst_off: r.dst_off as u32 }).collect();
                let cur_cx = super::pg_leaf::sift_host_current_mcxt();
                let buf = sift_pg_w5a_batch_alloc(p_ptr, sift_pg_base::pg::context(cur_cx), bytes)?;
                sift_pg_w5a_part_read_ranges(p.relation(), s.part.get(), ranges.as_ptr(), ranges.len() as i32, buf)?;
                for r in planned {
                    #[cfg(feature = "testing")]
                    super::pg_leaf::span(&format!(
                        "read {} {} {g} {} {} {}",
                        core::ptr::read(&raw const sift_pg_base::pg::externs::MyProcPid),
                        s.part_gen,
                        r.chunk_idx,
                        r.off,
                        r.len
                    ));
                    out[r.chunk_idx as usize] = buf.add(r.dst_off);
                }
            }
            view.chunks = chunks;
            Ok(())
        });
    }
}
pub(crate) unsafe fn sift_f2s_em_needed(p: &CScopeParts) -> bool {
    unsafe { if !p.build.is_null() { sift_pg_w5a_scope_build_em_live(&*p.build) } else { p.cfg().time_leaf >= 0 } }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_f2s_member_owned(p: &CScopeParts, member: i64) -> bool {
    unsafe {
        if p.pm.get().is_null() {
            return true;
        }
        let mut has = false;
        crate::pg_try_fn(p.relation().as_ptr(), || {
            let mut it = SiftScopeOwnersC::default();
            sift_rs_f2a_spm_owners(&*p.pm.get(), member, &mut it)?;
            let mut ord = 0u32;
            sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has)
        });
        has
    }
}
pub(crate) unsafe fn sift_f2s_members_any_owned(
    p: &CScopeParts,
    member: *const i64,
    member_null: *const u8,
    n: u32,
    r_ptr: *mut SiftScopeRowsFullC,
) -> bool {
    unsafe {
        if p.pm.get().is_null() {
            return true;
        }
        let pm = &*p.pm.get();
        let mut found = false;
        crate::pg_try_fn(p.relation().as_ptr(), || {
            let (mut have, mut prev) = (false, 0i64);
            let member_s = sift_pg_base::guard::opt_slice(member, n as usize);
            for i in 0..n as usize {
                if !member_null.is_null() && *member_null.add(i) != 0 {
                    continue;
                }
                let m = member_s[i];
                if have && m == prev {
                    continue;
                }
                have = true;
                prev = m;
                let mut it = SiftScopeOwnersC::default();
                sift_rs_f2a_spm_owners(&*p.pm.get(), m, &mut it)?;
                let orig = it;
                let mut ok = it.pos < it.end;
                if ok && !pm.probe.is_null() && !pm.scope_keys.is_null() {
                    let mut ord = 0u32;
                    sift_rs_f2a_spm_next(&mut it, &mut ord, &mut ok)?;
                }
                if ok {
                    let lookup_null = pm
                        .probe
                        .cast::<SiftScopePairProbeC>()
                        .as_ref()
                        .is_none_or(|probe| probe.lookup_member.is_none());
                    if !r_ptr.is_null() && orig.pm == p.pm.get() && lookup_null && pm.base.is_null() {
                        let r = &mut *r_ptr;
                        r.first_owned_row = i as u32;
                        r.has_first_owners = true;
                        r.first_owners_pm = orig.pm.cast();
                        r.first_owners_pos = orig.pos;
                        r.first_owners_end = orig.end;
                    }
                    found = true;
                    return Ok(());
                }
            }
            Ok(())
        });
        found
    }
}
unsafe fn view_open_inner(
    gv_ptr: *mut CGranViewWrap,
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    g: u32,
    want: *mut bool,
    batch: bool,
    member_first: bool,
    member_phys: i32,
    excl_phys: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let part = slot_part_open(p_ptr, s);
        let ncols = ((*part).hdr().ncols) as usize;
        *gv_ptr = sift_pg_base::zero::FromZeros::new_zeroed();
        let gv = &mut *gv_ptr;
        gv.p = p_ptr;
        gv.s = s;
        gv.g = g;
        gv.want = want;
        gv.batch = batch;
        if batch {
            gv.v = sift_f2s_build_view(p_ptr, s, g, &mut gv.gd);
            let mut first_buf = Vec::new();
            let first_ptr = if let Some(predicate) = p_ptr.predicate() {
                first_buf.resize(ncols.max(1), false);
                predicate.mark_read(p_ptr, s, &mut first_buf)?;
                if excl_phys >= 0 {
                    first_buf[excl_phys as usize] = true;
                }
                first_buf.as_mut_ptr()
            } else if member_first {
                first_buf.resize(ncols.max(1), false);
                if member_phys >= 0 {
                    first_buf[member_phys as usize] = true;
                }
                if excl_phys >= 0 {
                    first_buf[excl_phys as usize] = true;
                }
                first_buf.as_mut_ptr()
            } else {
                gv.projected_all = true;
                want
            };
            sift_f2s_project(p_ptr, s, g, &mut gv.v, first_ptr);
        } else {
            if let Some(predicate) = p_ptr.predicate() {
                let want = opt_slice_mut(want, ncols.max(1));
                predicate.mark_read(p_ptr, s, want)?;
            }
            let rec = sift_f2s_slot_granule_cols(p_ptr, s, g, want, &mut gv.gd);
            sift_pg_w4_granule_open_part(p_ptr.relation().as_ptr(), part, rec, gv.gd.data_len, &gv.gd, &mut gv.v)?;
            gv.projected_all = true;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_f2s_view_open(
    gv_ptr: *mut CGranViewWrap,
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    g: u32,
    want: *mut bool,
    batch: bool,
    member_first: bool,
    member_phys: i32,
    excl_phys: i32,
) {
    unsafe {
        let rel = p_ptr.relation().as_ptr();
        crate::pg_result(rel, || {
            view_open_inner(gv_ptr, p_ptr, s, g, want, batch, member_first, member_phys, excl_phys)
        });
    }
}
pub(crate) fn sift_f2s_view_project_member(gv: &mut CGranViewWrap, member_phys: i32) {
    unsafe {
        if gv.projected_all || !gv.batch || member_phys < 0 {
            return;
        }
        let chunks = gv.v.chunks;
        if !chunks.is_null() && !(*chunks.add((member_phys + 1) as usize)).is_null() {
            return;
        }
        let part = slot_part_open(&*gv.p, &*gv.s);
        let ncols = ((*part).hdr().ncols) as usize;
        let mut mw = vec![false; ncols.max(1)];
        mw[member_phys as usize] = true;
        sift_f2s_project(&*gv.p, &*gv.s, gv.g, &mut gv.v, mw.as_mut_ptr());
    }
}
pub(crate) unsafe fn sift_f2s_view_project_all(gv_ptr: &mut CGranViewWrap) {
    unsafe {
        let gv = &mut *gv_ptr;
        if gv.projected_all || !gv.batch {
            return;
        }
        sift_f2s_project(&*gv.p, &*gv.s, gv.g, &mut gv.v, gv.want);
        gv.projected_all = true;
    }
}
pub(crate) unsafe fn sift_f2s_slot_granule_cols(
    p_ptr: &CScopeParts,
    s: &CScopeSlot,
    g: u32,
    want: *const bool,
    gd_out: &mut CSiftGranuleDesc,
) -> *mut c_char {
    unsafe {
        let part = slot_part_open(p_ptr, s);
        Phase::SlotGranuleCols.visit();
        let gd = *sift_f2s_slot_gdesc(p_ptr, s, g);
        *gd_out = gd;
        let mut rec = ptr::null_mut();
        let p_ptr = p_ptr;
        crate::pg_try_fn(p_ptr.relation().as_ptr(), || {
            sift_pg_w5a_mcxt_alloc_huge(gd.data_len as usize, &mut rec)?;
            sift_pg_w5a_part_read_granule_into(p_ptr.relation().as_ptr(), part, g, want, &gd, rec.cast())
        });
        rec.cast()
    }
}
