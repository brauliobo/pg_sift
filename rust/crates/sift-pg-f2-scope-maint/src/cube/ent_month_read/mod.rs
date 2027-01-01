use crate::cube::abi::Section;
use crate::f2::cube::abi::{
    EM_FENCE, EmKeyC, SIFT_EM_DM_WIDE_LEN, SIFT_ENT_MONTH_MAGIC, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_NO_MONTH,
    SIFT_SLA_SKIP, SIFT_SMETA_ENTITY_MONTH, SiftEmDayMasksC, SiftMeasMaskC, SiftScopeCubeAccC,
    SiftScopeEntityMonthEntryC, SiftScopeEntityMonthHeaderC, SiftScopeMetaC, SiftScopePoolBudgetC, SiftScopePoolC,
    SiftScopeShapeC, record_bytes, sift_f2a_em_default_pool_limit, sift_f2a_merge_job_em_metas,
    sift_f2a_phase_visit_em_read, sift_f2a_scope_meta_fit, sift_f2a_scope_stream_range,
};
use crate::f2::cube::cube::{sift_rs_f2a_scube_merge, sift_scope_shape_compatible, sift_scube_free};
use crate::f2::cube::cubewire::{
    scube_fold_bytes_into, sift_rs_f2a_scube_read_bytes, sift_rs_f2a_scube_read_leaf_nn, sift_rs_f2a_scube_write,
};
use crate::f2::cube::dirty::mm_zero;
use crate::f2::cube::emit_stream::sift_rs_f2a_scpool_stream_and_close;
use crate::f2::cube::ent_month_day::{
    em_dm_wire_len_inner, sift_em_dm_decode, sift_em_dm_merge, sift_rs_f2a_em_dm_encode,
};
use crate::f2::cube::ent_month_part::em_key_cmp;
use crate::f2::cube::extrema::{mm_and, mm_any, mm_eq, mm_or, mm_set, mm_test};
use crate::f2::cube::out::ScopeOut;
use crate::f2::cube::pool::{sift_scpool_attach_budget, sift_scpool_close};
use crate::host::sift_host_current_mcxt;
use core::cell::RefCell;
use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::EntityMonthPos;

sift_pg_base::pg_backend_local! {
    static EM_CUBE_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}
pub mod cursor;
pub(crate) mod merge_sec;
pub use cursor::{
    sift_rs_f2a_scope_entity_month_cube, sift_rs_f2a_scope_entity_month_presence, sift_rs_f2a_scope_entity_months,
};
pub(crate) use merge_sec::{EmMerge, em_merge_sections, sift_rs_f2a_em_split, sift_rs_f2a_em_stitch};
const EM_SEC_BATCH: usize = 64;
#[inline]
fn mm_clear(m: &mut SiftMeasMaskC, bit: u32) {
    m.w[(bit / 64) as usize] &= !(1u64 << (bit % 64));
}
/// An entity-month section on its way out: the cubes go to `out`, the entries and fences wait in pools.
pub struct EmOut<'a> {
    pub(crate) out: &'a mut dyn ScopeOut,
    base: u64,
    entries: SiftScopePoolC,
    fences: SiftScopePoolC,
    pub(crate) n: u32,
    nfences: u32,
    part_ids: Vec<u64>,
    last_slot: u32,
}
impl core::fmt::Debug for EmOut<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EmOut").field("base", &self.base).finish_non_exhaustive()
    }
}
impl<'a> EmOut<'a> {
    pub(crate) unsafe fn new(
        out: &'a mut dyn ScopeOut,
        pool_limit: u64,
        budget: *mut SiftScopePoolBudgetC,
    ) -> Result<Self, SiftError> {
        let limit = if pool_limit == 0 { sift_f2a_em_default_pool_limit() } else { pool_limit };
        let pool = || unsafe {
            let mut pool = SiftScopePoolC::new_zeroed();
            crate::cube::pool::sift_rs_f2a_scpool_init_blk(
                &mut pool,
                sift_pg_base::pg::context(sift_host_current_mcxt()),
                limit,
                crate::f2::cube::abi::SIFT_SCOPE_POOL_BLK,
                crate::f2::cube::abi::SIFT_SCOPE_SPILL_SLOTS,
            )?;
            sift_scpool_attach_budget(&mut pool, budget);
            Ok::<_, SiftError>(pool)
        };
        let (base, entries) = (out.len(), pool()?);
        let mut eo = Self {
            out,
            base,
            entries,
            fences: SiftScopePoolC::new_zeroed(),
            n: 0,
            nfences: 0,
            part_ids: Vec::new(),
            last_slot: 0,
        };
        eo.fences = pool()?;
        Ok(eo)
    }
    /// The bytes of the section so far.
    pub(crate) fn len(&self) -> u64 {
        self.out.len() - self.base
    }
    fn part_slot(&mut self, part_id: u64) -> u32 {
        if part_id == 0 {
            return 0;
        }
        if self.last_slot == 0 || self.part_ids[self.last_slot as usize - 1] != part_id {
            let at = self.part_ids.iter().position(|&id| id == part_id).unwrap_or_else(|| {
                self.part_ids.push(part_id);
                self.part_ids.len() - 1
            });
            self.last_slot = at as u32 + 1;
        }
        self.last_slot
    }
    pub(crate) fn push(&mut self, k: &EmKeyC, cube_off: u64, cube_len: u32, day_mask_len: u8) -> Result<(), SiftError> {
        let entry = SiftScopeEntityMonthEntryC {
            entity_id: k.entity_id,
            month_id: k.month_id,
            cube_len,
            cube_off,
            is_excl: k.is_excl,
            day_mask_len,
            pad: [0; 2],
            part_slot: self.part_slot(k.part_id),
        };
        if self.n.is_multiple_of(EM_FENCE) {
            self.fences.append(&k.entity_id.to_ne_bytes())?;
            self.nfences += 1;
        }
        self.entries.append(record_bytes(core::slice::from_ref(&entry)))?;
        self.n += 1;
        Ok(())
    }
    pub(crate) unsafe fn emit_cube(
        &mut self,
        k: &EmKeyC,
        cube: &SiftScopeCubeAccC,
        dm: &SiftEmDayMasksC,
    ) -> Result<(), SiftError> {
        let off = self.len();
        unsafe { sift_rs_f2a_scube_write(self.out, cube) }?;
        let cube_len = (self.len() - off) as u32;
        let mut day_mask_len = 0u8;
        unsafe { sift_rs_f2a_em_dm_encode(Some(dm), u32::from(cube.shape.nmeas), self.out, &mut day_mask_len) }?;
        self.push(k, off, cube_len, day_mask_len)
    }
    pub(crate) fn finish(mut self) -> Result<(), SiftError> {
        self.out.pad()?;
        let fences_off = self.len();
        unsafe { sift_rs_f2a_scpool_stream_and_close(self.out, &mut self.fences) }?;
        let entries_off = self.len();
        unsafe { sift_rs_f2a_scpool_stream_and_close(self.out, &mut self.entries) }?;
        self.out.put_all(&self.part_ids)?;
        self.out.put(&SiftScopeEntityMonthHeaderC {
            magic: SIFT_ENT_MONTH_MAGIC,
            nentries: self.n,
            nfences: self.nfences,
            npart_ids: self.part_ids.len() as u32,
            fences_off,
            entries_off,
            cubes_off: 0,
        })
    }
}
impl Drop for EmOut<'_> {
    fn drop(&mut self) {
        unsafe {
            sift_scpool_close(&mut self.entries);
            sift_scpool_close(&mut self.fences);
        }
    }
}
pub fn em_read_header(sec: Section<'_>) -> Result<Option<SiftScopeEntityMonthHeaderC>, SiftError> {
    let Some(hdr) = sec.read_tail::<SiftScopeEntityMonthHeaderC>()? else {
        return Ok(None);
    };
    let body_end = sec.len() - size_of::<SiftScopeEntityMonthHeaderC>() as u64;
    let ent_bytes = u64::from(hdr.nentries) * (size_of::<SiftScopeEntityMonthEntryC>() as u64);
    let ok = hdr.magic == SIFT_ENT_MONTH_MAGIC
        && hdr.nfences == hdr.nentries.div_ceil(EM_FENCE)
        && hdr.cubes_off <= body_end
        && hdr.fences_off <= body_end
        && hdr.entries_off <= body_end
        && u64::from(hdr.nfences) * (size_of::<i64>() as u64) <= body_end - hdr.fences_off
        && ent_bytes <= body_end - hdr.entries_off
        && u64::from(hdr.npart_ids) * (size_of::<u64>() as u64) <= body_end - hdr.entries_off - ent_bytes;
    Ok(ok.then_some(hdr))
}

pub fn em_has_unowned(sec: Section<'_>) -> Result<bool, SiftError> {
    let Some(hdr) = em_read_header(sec)?.filter(|hdr| hdr.npart_ids > 0) else {
        return Ok(false);
    };
    let mut buf = [SiftScopeEntityMonthEntryC::default(); 64];
    let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    for pos in (0..hdr.nentries).step_by(buf.len()) {
        let entries = &mut buf[..(hdr.nentries - pos).min(64) as usize];
        sec.read_slice(hdr.entries_off + u64::from(pos) * esz, entries)?;
        if entries.iter().any(|e| e.part_slot == 0) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn em_lower_bound(sec: Section<'_>, hdr: &SiftScopeEntityMonthHeaderC, entity_id: i64) -> Result<u32, SiftError> {
    let fence = crate::f2::cube::common::lower_bound_u32(hdr.nfences, |mid| {
        Ok(sec.read_nth::<i64>(hdr.fences_off, mid)? < entity_id)
    })?;
    let start = fence.saturating_sub(1) * EM_FENCE;
    let end = hdr.nentries.min(start + EM_FENCE);
    let at = sift_host::sort::try_partition_point_usize(start as usize, end as usize, |mid| {
        Ok(sec.read_nth::<SiftScopeEntityMonthEntryC>(hdr.entries_off, mid as u64)?.entity_id < entity_id)
    })?;
    Ok(at as u32)
}

fn em_after_last(sec: Section<'_>, last: &EntityMonthPos, entity_id: i64) -> Result<Option<u32>, SiftError> {
    if last.placed == 0 || entity_id < last.last_eid {
        return Ok(None);
    }
    if entity_id == last.last_eid {
        return Ok(Some(last.last_at));
    }
    for at in last.last_at..last.last_at.saturating_add(16) {
        if at >= last.hdr.nentries
            || sec.read_nth::<SiftScopeEntityMonthEntryC>(last.hdr.entries_off, at)?.entity_id >= entity_id
        {
            return Ok(Some(at));
        }
    }
    Ok(None)
}

/// The header of the entity-month section of `m`, which is read once.
pub fn em_header(m: &SiftScopeMetaC) -> Result<Option<SiftScopeEntityMonthHeaderC>, SiftError> {
    let mut last = m.entity_month_pos.get();
    if last.hdr.magic == 0 {
        let Some(hdr) = em_read_header(m.entity_month.get())? else {
            return Ok(None);
        };
        last.hdr = hdr;
        m.entity_month_pos.set(last);
    }
    Ok(Some(last.hdr))
}

/// The header of the entity-month section of `m` and the first entry that is not before `entity_id`.
pub fn em_seek(m: &SiftScopeMetaC, entity_id: i64) -> Result<Option<(SiftScopeEntityMonthHeaderC, u32)>, SiftError> {
    if em_header(m)?.is_none() {
        return Ok(None);
    }
    let sec = m.entity_month.get();
    let mut last = m.entity_month_pos.get();
    let at = match em_after_last(sec, &last, entity_id)? {
        Some(at) => at,
        None => em_lower_bound(sec, &last.hdr, entity_id)?,
    };
    (last.last_eid, last.last_at, last.placed) = (entity_id, at, 1);
    m.entity_month_pos.set(last);
    Ok(Some((last.hdr, at)))
}

/// `EmLeafC` does not track second-extrema (`min2_pack`/`max2_pack`), so clear
/// any leaf top2 synthesized when `scube_merge` combines single-value partial
/// cubes; otherwise parallel/spilled builds diverge from in-memory serial builds.
#[inline]
pub(crate) unsafe fn em_clear_leaf_top2(acc: *mut SiftScopeCubeAccC) {
    unsafe {
        if acc.is_null() || (&*acc).leaf.is_null() {
            return;
        }
        let acc = &*acc;
        let leaf_s = sift_pg_base::guard::opt_slice_mut(acc.leaf, usize::from(acc.shape.nmeas));
        for m in 0..usize::from(acc.shape.nmeas) {
            let l = &mut leaf_s[m];
            l.min2_pack = 0;
            l.max2_pack = 0;
        }
    }
}
unsafe fn em_merge_cube(acc: *mut SiftScopeCubeAccC, c: *mut SiftScopeCubeAccC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let compat = sift_scope_shape_compatible(&(&*acc).shape, &(&*c).shape);
        if !compat {
            sift_scube_free(c);
            return Err(crate::err_of(
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: the cubes of an entity and month differ in shape",
            ));
        }
        let st = sift_rs_f2a_scube_merge(&mut *acc, &*c);
        if st.is_ok() {
            em_clear_leaf_top2(acc);
        }
        sift_scube_free(c);
        st
    }
}
