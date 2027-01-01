use crate::f2::manifest::col_delta_types::{CSiftColDeltaStage, CSiftStageColDelta, SIFT_CDENT_FLAG_SUBXID, hdr_tid};
use crate::manifest::SIFT_FIB64;
use crate::manifest::col_delta::*;
use crate::manifest::{
    internal_err, sift_r3_gen_mcxt_create_try, sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_pfree, try_alloc,
    try_realloc,
};
use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::col_delta::{SiftColDeltaEntryHdr, split_record};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps as _, McxtRef};

/* ---- per-transaction stage ---- */
const RECORDS_NAME: &core::ffi::CStr = c"sift staged column delta records";
#[inline]
const fn part_slot_of(part_id: u64, mask: u32) -> u32 {
    ((part_id.wrapping_mul(SIFT_FIB64) >> 32) as u32) & mask
}
fn part_slot_idx(tab: &[CSiftCdPartBytes], part_id: u64) -> usize {
    let mask = (tab.len() - 1) as u32;
    let mut p = part_slot_of(part_id, mask) as usize;
    loop {
        let e = &tab[p];
        if !e.used || e.part_id == part_id {
            return p;
        }
        p = (p + 1) & (mask as usize);
    }
}
unsafe fn grow_open_hash_table<T: Copy>(
    old_ptr: *mut T,
    old_cap: u32,
    new_cap: u32,
    mut insert: impl FnMut(&mut [T], T),
) -> Result<*mut T, SiftError> {
    unsafe {
        let p: *mut T = try_alloc(
            McxtRef::from_raw(crate::manifest::core_f2::TopTransactionContext),
            (new_cap as usize) * size_of::<T>(),
            true,
            false,
        )?
        .cast();
        let dst = sift_pg_base::guard::opt_slice_mut(p, new_cap as usize);
        if !old_ptr.is_null() {
            for &entry in sift_pg_base::guard::opt_slice(old_ptr, old_cap as usize) {
                insert(dst, entry);
            }
            sift_r3_pfree(old_ptr);
        }
        Ok(p)
    }
}
#[inline]
fn stage_allocation(tag: &core::ffi::CStr) -> Result<(), SiftError> {
    if cfg!(feature = "testing") && crate::storage::l0::ops::pg::calls::test_fails(tag) {
        return Err(crate::manifest::common::oom_err());
    }
    Ok(())
}
fn items_mut(st: &mut CSiftColDeltaStage) -> &mut [CSiftStageColDelta] {
    unsafe { sift_pg_base::guard::opt_slice_mut(st.items, st.n.max(0) as usize) }
}
fn tids_mut(st: &mut CSiftColDeltaStage) -> &mut [u64] {
    unsafe { sift_pg_base::guard::opt_slice_mut(st.tids, st.tids_cap as usize) }
}
fn parts_mut(st: &mut CSiftColDeltaStage) -> &mut [CSiftCdPartBytes] {
    unsafe { sift_pg_base::guard::opt_slice_mut(st.part_bytes_tab.cast(), st.part_bytes_cap as usize) }
}
/// The record of a staged item that is not released, as long as its header says.
fn record_of(it: &CSiftStageColDelta) -> &[u8] {
    unsafe {
        let len = ptr::read_unaligned(it.rec.cast::<SiftColDeltaEntryHdr>()).rec_bytes;
        sift_pg_base::guard::opt_slice(it.rec, usize::from(len))
    }
}
fn record_mut(it: &mut CSiftStageColDelta) -> &mut [u8] {
    let len = record_of(it).len();
    unsafe { sift_pg_base::guard::opt_slice_mut(it.rec, len) }
}
fn header_of(record: &[u8]) -> Result<SiftColDeltaEntryHdr, SiftError> {
    let short = || internal_err("a staged column delta record is shorter than its header");
    split_record(record).map(|(h, _)| h).ok_or_else(short)
}
fn stage_book_inner(
    st: &mut CSiftColDeltaStage,
    it: &CSiftStageColDelta,
    bytes: i64,
    items: c_int,
) -> Result<(), SiftError> {
    let idx = part_slot_idx(parts_mut(st), it.part_id);
    st.part_bytes_n += u32::from(!parts_mut(st)[idx].used);
    let ent = &mut parts_mut(st)[idx];
    ent.used = true;
    ent.part_id = it.part_id;
    if bytes < 0 && ent.bytes < bytes.unsigned_abs() {
        return Err(internal_err(format!(
            "the books of a column delta stage hold fewer bytes for partition {} than a record leaving it",
            it.part_id
        )));
    }
    ent.bytes = ent.bytes.wrapping_add(bytes as u64);
    st.bytes = st.bytes.wrapping_add(bytes as u64);
    if it.subxid != ROOT_SUBTRANSACTION_ID {
        st.sub_items += items;
    }
    Ok(())
}
pub fn sift_rs_col_delta_stage_book(
    st: &mut CSiftColDeltaStage,
    it: &CSiftStageColDelta,
    bytes: i64,
    items: c_int,
) -> Result<(), SiftError> {
    stage_book_inner(st, it, bytes, items)
}
#[inline]
fn tid_slot_idx(tab: &[u64], tid: u64) -> usize {
    let mask = tab.len() - 1;
    let mut i = ((tid.wrapping_mul(SIFT_FIB64) >> 40) as usize) & mask;
    loop {
        let v = tab[i];
        if v == 0 || v == tid + 1 {
            return i;
        }
        i = (i + 1) & mask;
    }
}
fn tids_put(st: &mut CSiftColDeltaStage, tid: u64) {
    let tids = tids_mut(st);
    let i = tid_slot_idx(tids, tid);
    let new = tids[i] == 0;
    tids[i] = tid + 1;
    st.tids_n += u32::from(new);
}
pub unsafe extern "C" fn sift_col_delta_stage_holds_in(stage: *const CSiftColDeltaStage, lo: u64, hi: u64) -> bool {
    unsafe {
        let st = &*stage;
        if st.flushing || st.tids_n == 0 || lo > hi {
            return false;
        }
        let tids = sift_pg_base::guard::opt_slice(st.tids, st.tids_cap as usize);
        if hi - lo >= u64::from(st.tids_n) {
            return tids.iter().any(|&v| v != 0 && v > lo && v - 1 <= hi);
        }
        let mut tid = lo;
        loop {
            if tids[tid_slot_idx(tids, tid)] != 0 {
                return true;
            }
            if tid == hi {
                return false;
            }
            tid += 1;
        }
    }
}
/// Makes every allocation an append needs. A failure leaves the staged records as they were.
fn stage_reserve(st: &mut CSiftColDeltaStage) -> Result<(), SiftError> {
    unsafe {
        if st.n == st.cap {
            stage_allocation(c"cd_stage_items")?;
            let cap = (st.cap * 2).max(16);
            let bytes = (cap as usize) * size_of::<CSiftStageColDelta>();
            st.items = if st.items.is_null() {
                try_alloc(McxtRef::from_raw(crate::manifest::core_f2::TopTransactionContext), bytes, false, false)?
                    .cast()
            } else {
                try_realloc(st.items.cast(), bytes, false)?.cast()
            };
            st.cap = cap;
        }
        if (st.tids_n + 1) * 2 > st.tids_cap {
            stage_allocation(c"cd_stage_tids")?;
            let cap = (st.tids_cap * 2).max(64);
            st.tids = grow_open_hash_table(st.tids, st.tids_cap, cap, |dst, v| {
                if v != 0 {
                    let slot = tid_slot_idx(dst, v - 1);
                    dst[slot] = v;
                }
            })?;
            st.tids_cap = cap;
        }
        if (st.part_bytes_n + 1) * 2 > st.part_bytes_cap {
            stage_allocation(c"cd_stage_parts")?;
            let cap = (st.part_bytes_cap * 2).max(16);
            let old = st.part_bytes_tab.cast::<CSiftCdPartBytes>();
            let tab = grow_open_hash_table(old, st.part_bytes_cap, cap, |dst, e| {
                if e.used {
                    let idx = part_slot_idx(dst, e.part_id);
                    dst[idx] = e;
                }
            })?;
            st.part_bytes_tab = tab.cast();
            st.part_bytes_cap = cap;
        }
        if st.records.is_null() {
            stage_allocation(c"cd_stage_context")?;
            st.records = sift_r3_gen_mcxt_create_try(
                McxtRef::from_raw(crate::manifest::core_f2::TopTransactionContext),
                RECORDS_NAME.as_ptr(),
            )?;
        }
        Ok(())
    }
}
/// `it` with a copy of `record` in the records context of the stage.
fn with_record(
    st: &CSiftColDeltaStage,
    it: CSiftStageColDelta,
    record: &[u8],
) -> Result<CSiftStageColDelta, SiftError> {
    unsafe {
        let rec = try_alloc(McxtRef::from_raw(st.records), record.len(), false, false)?;
        sift_pg_base::guard::copy_opt(record.as_ptr(), rec, record.len());
        Ok(CSiftStageColDelta { rec, ..it })
    }
}
/// Enters a staged record into the books. Its tid and partition slots are reserved, so nothing here allocates.
fn stage_index(st: &mut CSiftColDeltaStage, it: &CSiftStageColDelta) -> Result<(), SiftError> {
    let h = header_of(record_of(it))?;
    tids_put(st, hdr_tid(&h));
    stage_book_inner(st, it, i64::from(h.rec_bytes), 1)
}
pub unsafe fn sift_rs_col_delta_stage_add(
    st: &mut CSiftColDeltaStage,
    part_id: u64,
    key_lo: *const u8,
    subxid: u32,
    rec: *const u8,
    out_it: &mut *mut CSiftStageColDelta,
) -> Result<(), SiftError> {
    stage_allocation(c"cd_stage_add")?;
    stage_reserve(st)?;
    unsafe {
        let len = ptr::read_unaligned(rec.cast::<SiftColDeltaEntryHdr>()).rec_bytes;
        let record = sift_pg_base::guard::opt_slice(rec, usize::from(len));
        let anchor_tid = hdr_tid(&header_of(record)?);
        let mut key = [0; SIFT_BOUND_BYTES];
        sift_pg_base::guard::copy_opt(key_lo, key.as_mut_ptr(), SIFT_BOUND_BYTES);
        let blank =
            CSiftStageColDelta { part_id, manifest_gen: 0, anchor_tid, key_lo: key, subxid, rec: ptr::null_mut() };
        stage_allocation(c"cd_stage_record")?;
        let it = with_record(st, blank, record)?;
        stage_index(st, &it)?;
        let at = st.items.add(st.n as usize);
        at.write(it);
        st.n += 1;
        *out_it = at;
        Ok(())
    }
}
pub(crate) fn stage_release_inner(st: &mut CSiftColDeltaStage, i: c_int) -> Result<(), SiftError> {
    let it = items_mut(st)[i as usize];
    let h = header_of(record_of(&it))?;
    stage_book_inner(st, &it, -i64::from(h.rec_bytes), -1)?;
    unsafe { sift_r3_pfree(it.rec) };
    items_mut(st)[i as usize].rec = ptr::null_mut();
    Ok(())
}
pub unsafe fn sift_rs_col_delta_stage_release(st: *mut CSiftColDeltaStage, i: c_int) -> Result<(), SiftError> {
    unsafe { stage_release_inner(&mut *st, i) }
}
pub fn sift_rs_col_delta_stage_drop_sub(stage: &mut CSiftColDeltaStage, sub: u32) -> Result<(), SiftError> {
    if stage.sub_items <= 0 {
        return Ok(());
    }
    let keep = items_mut(stage).iter().rposition(|it| !(it.rec.is_null() || it.subxid == sub)).map_or(0, |at| at + 1);
    for k in keep..stage.n as usize {
        if !items_mut(stage)[k].rec.is_null() {
            stage_release_inner(stage, k as c_int)?;
        }
    }
    stage.n = keep as i32;
    stage.tids_n = 0;
    tids_mut(stage).fill(0);
    for k in 0..keep {
        let it = items_mut(stage)[k];
        if !it.rec.is_null() {
            tids_put(stage, hdr_tid(&header_of(record_of(&it))?));
        }
    }
    Ok(())
}
pub fn sift_col_delta_stage_promote_sub(stage: &mut CSiftColDeltaStage, sub: u32, parent: u32) {
    if stage.sub_items == 0 {
        return;
    }
    let mut promoted = 0;
    for it in items_mut(stage).iter_mut().rev() {
        if !(it.rec.is_null() || it.subxid == sub) {
            break;
        }
        if !it.rec.is_null() {
            it.subxid = parent;
            promoted += 1;
        }
    }
    if parent == ROOT_SUBTRANSACTION_ID {
        stage.sub_items -= promoted;
    }
}
pub fn sift_col_delta_stage_normalize_top(stage: &mut CSiftColDeltaStage, top_xid: u32) {
    for it in items_mut(stage).iter_mut().filter(|it| !it.rec.is_null()) {
        let record = record_mut(it);
        record[offset_of!(SiftColDeltaEntryHdr, xmin)..][..4].copy_from_slice(&top_xid.to_ne_bytes());
        record[offset_of!(SiftColDeltaEntryHdr, flags)] &= !SIFT_CDENT_FLAG_SUBXID;
    }
}
pub unsafe fn sift_col_delta_stage_part_bytes(stage: &CSiftColDeltaStage, part_id: u64) -> u64 {
    let tab = unsafe {
        if stage.part_bytes_cap == 0 {
            return 0;
        }
        {
            let ptr: *const CSiftCdPartBytes = stage.part_bytes_tab.cast();
            sift_pg_base::guard::opt_slice(ptr, stage.part_bytes_cap as usize)
        }
    };
    let ent = &tab[part_slot_idx(tab, part_id)];
    if ent.used { ent.bytes } else { 0 }
}
pub unsafe fn sift_rs_col_delta_stage_by_part(
    stage: &CSiftColDeltaStage,
    pressure: bool,
) -> Result<Vec<c_int>, sift_host::SiftError> {
    unsafe {
        let mut ord = Vec::new();
        ord.try_reserve_exact(stage.n as usize)
            .map_err(|_| sift_host::SiftError::oom("allocating column delta order", String::new()))?;
        let mut largest = 0u64;
        for i in 0..stage.n {
            let it = &*stage.items.add(i as usize);
            let bytes = if pressure { sift_col_delta_stage_part_bytes(stage, it.part_id) } else { 0 };
            if it.rec.is_null() {
                continue;
            }
            if bytes > largest {
                ord.clear();
                largest = bytes;
            }
            if bytes == largest {
                ord.push(i);
            }
        }
        sift_host::sort::sort_by(&mut ord, &mut |&a, &b| {
            let (ia, ib) = ((*stage.items.add(a as usize)).part_id, (*stage.items.add(b as usize)).part_id);
            ia.cmp(&ib).then_with(|| a.cmp(&b))
        });
        Ok(ord)
    }
}
fn stage_forget_index(stage: &mut CSiftColDeltaStage) {
    stage.bytes = 0;
    stage.sub_items = 0;
    stage.tids_n = 0;
    stage.part_bytes_n = 0;
    tids_mut(stage).fill(0);
    parts_mut(stage).fill(Default::default());
}
/// The live items, their records copied to the records context of the stage.
fn moved_items(stage: &mut CSiftColDeltaStage) -> Result<Vec<CSiftStageColDelta>, SiftError> {
    let mut moved = Vec::new();
    moved.try_reserve_exact(stage.n.max(0) as usize).map_err(|_| crate::manifest::common::oom_err())?;
    moved.extend(items_mut(stage).iter().filter(|it| !it.rec.is_null()).copied());
    for it in &mut moved {
        let old = *it;
        stage_allocation(c"cd_stage_compact")?;
        *it = with_record(stage, old, record_of(&old))?;
    }
    Ok(moved)
}
/// Moves the live records to a new context. The stage changes only after every copy is made.
pub unsafe fn sift_rs_col_delta_stage_compact(stage: &mut CSiftColDeltaStage) -> Result<(), SiftError> {
    unsafe {
        if stage.bytes == 0 {
            stage.n = 0;
            stage_forget_index(stage);
            if !stage.records.is_null() {
                sift_r3_mcxt_reset(stage.records);
            }
            return Ok(());
        }
        stage_allocation(c"cd_stage_context")?;
        let fresh = sift_r3_gen_mcxt_create_try(
            McxtRef::from_raw(crate::manifest::core_f2::TopTransactionContext),
            RECORDS_NAME.as_ptr(),
        )?;
        let old = core::mem::replace(&mut stage.records, fresh);
        let moved = moved_items(stage).inspect_err(|_| {
            sift_r3_mcxt_delete(core::mem::replace(&mut stage.records, old));
        })?;
        sift_r3_mcxt_delete(old);
        stage.n = moved.len() as i32;
        items_mut(stage).copy_from_slice(&moved);
        stage_forget_index(stage);
        moved.iter().try_for_each(|it| stage_index(stage, it))
    }
}
pub unsafe fn sift_col_delta_stage_free(stage: &mut CSiftColDeltaStage) {
    unsafe {
        if !stage.records.is_null() {
            sift_r3_mcxt_delete(stage.records);
        }
        if !stage.items.is_null() {
            sift_r3_pfree(stage.items);
        }
        if !stage.part_bytes_tab.is_null() {
            sift_r3_pfree(stage.part_bytes_tab);
        }
        if !stage.tids.is_null() {
            sift_r3_pfree(stage.tids);
        }
        sift_pg_base::zero::zero_slice(stage, 1);
    }
}
