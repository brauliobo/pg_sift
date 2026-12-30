use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaStage, CSiftStageColDelta, SIFT_CDENT_FLAG_SUBXID, hdr_tid,
};
use crate::manifest::SIFT_FIB64;
use crate::manifest::col_delta::*;
use crate::manifest::{
    internal_err, sift_r3_current_mcxt, sift_r3_gen_mcxt_create_try, sift_r3_mcxt_delete,
    sift_r3_mcxt_reset, sift_r3_pfree, sift_r3_top_xact_mcxt, try_alloc, try_realloc,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_host::SiftError;
/* ---- per-transaction stage ---- */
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
            sift_r3_top_xact_mcxt(),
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
fn part_bytes_grow(st: &mut CSiftColDeltaStage) -> Result<(), SiftError> {
    let cap = (st.part_bytes_cap * 2).max(16);
    let tab = unsafe {
        grow_open_hash_table(
            st.part_bytes_tab.cast::<CSiftCdPartBytes>(),
            st.part_bytes_cap,
            cap,
            |dst, e| {
                if e.used {
                    let idx = part_slot_idx(dst, e.part_id);
                    dst[idx] = e;
                }
            },
        )?
    };
    st.part_bytes_tab = tab.cast();
    st.part_bytes_cap = cap;
    Ok(())
}
fn stage_book_inner(
    st: &mut CSiftColDeltaStage,
    it: &CSiftStageColDelta,
    bytes: i64,
    items: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if (st.part_bytes_n + 1) * 2 > st.part_bytes_cap {
            part_bytes_grow(st)?;
        }
        let tab = {
            let ptr: *mut CSiftCdPartBytes = st.part_bytes_tab.cast();
            sift_pg_base::guard::opt_slice_mut(ptr, st.part_bytes_cap as usize)
        };
        let idx = part_slot_idx(tab, it.part_id);
        let ent = &mut tab[idx];
        if !ent.used {
            ent.used = true;
            ent.part_id = it.part_id;
            st.part_bytes_n += 1;
        }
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
fn tids_add(st: &mut CSiftColDeltaStage, tid: u64) -> Result<(), SiftError> {
    unsafe {
        if (st.tids_n + 1) * 2 > st.tids_cap {
            let cap = (st.tids_cap * 2).max(64);
            st.tids = grow_open_hash_table(st.tids, st.tids_cap, cap, |dst, v| {
                if v != 0 {
                    let slot = tid_slot_idx(dst, v - 1);
                    dst[slot] = v;
                }
            })?;
            st.tids_cap = cap;
        }
        let tids = sift_pg_base::guard::opt_slice_mut(st.tids, st.tids_cap as usize);
        let i = tid_slot_idx(tids, tid);
        if tids[i] == 0 {
            st.tids_n += 1;
        }
        tids[i] = tid + 1;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_col_delta_stage_holds_in(
    stage: *const c_void,
    lo: u64,
    hi: u64,
) -> bool {
    unsafe {
        let st = &*stage.cast::<CSiftColDeltaStage>();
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
unsafe fn stage_add_inner(
    st: &mut CSiftColDeltaStage,
    part_id: u64,
    key_lo: *const u8,
    subxid: u32,
    rec: *const u8,
) -> Result<*mut CSiftStageColDelta, SiftError> {
    unsafe {
        let mut h = SiftColDeltaEntryHdr::default();
        sift_pg_base::guard::copy_opt(
            rec,
            (&raw mut h).cast::<u8>(),
            size_of::<SiftColDeltaEntryHdr>(),
        );
        if st.n == st.cap {
            st.cap = (st.cap * 2).max(16);
            let bytes = (st.cap as usize) * size_of::<CSiftStageColDelta>();
            st.items = if st.items.is_null() {
                try_alloc(sift_r3_top_xact_mcxt(), bytes, false, false)?.cast()
            } else {
                try_realloc(st.items.cast(), bytes, false)?.cast()
            };
        }
        let it_ptr = st.items.add(st.n as usize);
        st.n += 1;
        let it = &mut *it_ptr;
        it.part_id = part_id;
        it.manifest_gen = 0;
        it.anchor_tid = hdr_tid(&h);
        sift_pg_base::guard::copy_opt(key_lo, it.key_lo.as_mut_ptr(), SIFT_BOUND_BYTES);
        it.subxid = subxid;
        if st.records.is_null() {
            st.records = sift_r3_gen_mcxt_create_try(
                sift_r3_top_xact_mcxt(),
                c"sift staged column delta records".as_ptr(),
            )?;
        }
        let rbuf = try_alloc(st.records, h.rec_bytes as usize, false, false)?;
        sift_pg_base::guard::copy_opt(rec, rbuf, h.rec_bytes as usize);
        it.rec = rbuf;
        tids_add(st, hdr_tid(&h))?;
        stage_book_inner(st, &*it_ptr, i64::from(h.rec_bytes), 1)?;
        Ok(it_ptr)
    }
}
pub unsafe fn sift_rs_col_delta_stage_add(
    st: &mut CSiftColDeltaStage,
    part_id: u64,
    key_lo: *const u8,
    subxid: u32,
    rec: *const u8,
    out_it: &mut *mut CSiftStageColDelta,
) -> Result<(), SiftError> {
    let p = unsafe { stage_add_inner(st, part_id, key_lo, subxid, rec)? };
    *out_it = p;
    Ok(())
}
fn stage_release_inner(st: &mut CSiftColDeltaStage, i: c_int) -> Result<(), SiftError> {
    unsafe {
        let it_ptr = st.items.add(i as usize);
        let it = &mut *it_ptr;
        let mut h = SiftColDeltaEntryHdr::default();
        sift_pg_base::guard::copy_opt(
            it.rec,
            (&raw mut h).cast::<u8>(),
            size_of::<SiftColDeltaEntryHdr>(),
        );
        let rec_ptr = it.rec;
        let it_copy = *it;
        stage_book_inner(st, &it_copy, -i64::from(h.rec_bytes), -1)?;
        sift_r3_pfree(rec_ptr);
        it.rec = ptr::null_mut();
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_stage_release(
    st: *mut CSiftColDeltaStage,
    i: c_int,
) -> Result<(), SiftError> {
    unsafe { stage_release_inner(&mut *st, i) }
}
pub unsafe fn sift_rs_col_delta_stage_drop_sub(
    st: *mut CSiftColDeltaStage,
    sub: u32,
) -> Result<(), SiftError> {
    unsafe {
        let stage = &mut *st;
        if stage.sub_items <= 0 {
            return Ok(());
        }
        let mut i = stage.n;
        while i > 0 {
            let it = &*stage.items.add((i - 1) as usize);
            if !(it.rec.is_null() || it.subxid == sub) {
                break;
            }
            i -= 1;
        }
        for k in i..stage.n {
            let it = &*stage.items.add(k as usize);
            if !it.rec.is_null() {
                stage_release_inner(stage, k)?;
            }
        }
        stage.n = i;
        if !stage.tids.is_null() {
            stage.tids_n = 0;
            sift_pg_base::guard::opt_slice_mut(stage.tids, stage.tids_cap as usize)
                .fill(sift_pg_base::zero::FromZeros::new_zeroed());
            for it in sift_pg_base::guard::opt_slice(stage.items, stage.n.max(0) as usize) {
                if !it.rec.is_null() {
                    let mut h = SiftColDeltaEntryHdr::default();
                    sift_pg_base::guard::copy_opt(
                        it.rec,
                        (&raw mut h).cast::<u8>(),
                        size_of::<SiftColDeltaEntryHdr>(),
                    );
                    tids_add(stage, hdr_tid(&h))?;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_col_delta_stage_promote_sub(st: *mut CSiftColDeltaStage, sub: u32, parent: u32) {
    let (stage, items) = unsafe {
        let stage = &mut *st;
        if stage.sub_items == 0 || stage.n <= 0 {
            return;
        }
        let items = sift_pg_base::guard::opt_slice_mut(stage.items, stage.n.max(0) as usize);
        (stage, items)
    };
    for it in items.iter_mut().rev() {
        if !(it.rec.is_null() || it.subxid == sub) {
            break;
        }
        if !it.rec.is_null() {
            it.subxid = parent;
            if parent == ROOT_SUBTRANSACTION_ID {
                stage.sub_items -= 1;
            }
        }
    }
}
pub unsafe fn sift_col_delta_stage_normalize_top(st: *mut CSiftColDeltaStage, top_xid: u32) {
    unsafe {
        let items = {
            let stage = &*st;
            if stage.n <= 0 {
                return;
            }
            sift_pg_base::guard::opt_slice(stage.items, stage.n.max(0) as usize)
        };
        for it in items {
            if it.rec.is_null() {
                continue;
            }
            let mut h = SiftColDeltaEntryHdr::default();
            sift_pg_base::guard::copy_opt(
                it.rec,
                (&raw mut h).cast::<u8>(),
                size_of::<SiftColDeltaEntryHdr>(),
            );
            h.xmin = top_xid;
            h.flags &= !SIFT_CDENT_FLAG_SUBXID;
            sift_pg_base::guard::copy_opt(
                (&raw const h).cast::<u8>(),
                it.rec,
                size_of::<SiftColDeltaEntryHdr>(),
            );
        }
    }
}
pub unsafe fn sift_col_delta_stage_part_bytes(st: *const CSiftColDeltaStage, part_id: u64) -> u64 {
    let tab = unsafe {
        let stage = &*st;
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
    st: *const CSiftColDeltaStage,
    pressure: bool,
    nlive: *mut c_int,
    out_ord: *mut *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let stage = &*st;
        let cap = (stage.n.max(1) as usize) * size_of::<c_int>();
        let ord: *mut c_int = try_alloc(sift_r3_current_mcxt(), cap, false, false)?.cast();
        let mut live = 0usize;
        let mut largest = 0u64;
        for i in 0..stage.n {
            let it = &*stage.items.add(i as usize);
            let bytes = if pressure {
                sift_col_delta_stage_part_bytes(st, it.part_id)
            } else {
                0
            };
            if it.rec.is_null() {
                continue;
            }
            if bytes > largest {
                live = 0;
                largest = bytes;
            }
            if bytes == largest {
                *ord.add(live) = i;
                live += 1;
            }
        }
        let ord_slice = sift_pg_base::guard::opt_slice_mut(ord, live);
        sift_host::sort::sort_by(&mut ord_slice[..], &mut |&a, &b| {
            let (ia, ib) = (
                (*stage.items.add(a as usize)).part_id,
                (*stage.items.add(b as usize)).part_id,
            );
            ia.cmp(&ib).then_with(|| a.cmp(&b))
        });
        *nlive = live as i32;
        *out_ord = ord;
        Ok(())
    }
}
pub unsafe fn sift_rs_col_delta_stage_compact(
    stage: &mut CSiftColDeltaStage,
) -> Result<(), SiftError> {
    unsafe {
        let records: *mut HostMemCtx = stage.records;
        let n = stage.n;
        stage.n = 0;
        stage.sub_items = 0;
        stage.tids_n = 0;
        stage.part_bytes_n = 0;
        if !stage.tids.is_null() {
            sift_pg_base::guard::opt_slice_mut(stage.tids, stage.tids_cap as usize)
                .fill(sift_pg_base::zero::FromZeros::new_zeroed());
        }
        if !stage.part_bytes_tab.is_null() {
            {
                let ptr: *mut CSiftCdPartBytes = stage.part_bytes_tab.cast();
                sift_pg_base::guard::opt_slice_mut(ptr, stage.part_bytes_cap as usize)
            }
            .fill(Default::default());
        }
        if stage.bytes == 0 {
            if !records.is_null() {
                sift_r3_mcxt_reset(records);
            }
            return Ok(());
        }
        stage.bytes = 0;
        stage.records = ptr::null_mut();
        for &it in sift_pg_base::guard::opt_slice(stage.items, n.max(0) as usize) {
            if !it.rec.is_null() {
                let d = stage_add_inner(stage, it.part_id, it.key_lo.as_ptr(), it.subxid, it.rec)?;
                (*d).anchor_tid = it.anchor_tid;
                (*d).manifest_gen = it.manifest_gen;
            }
        }
        if !records.is_null() {
            sift_r3_mcxt_delete(records);
        }
        Ok(())
    }
}
pub unsafe fn sift_col_delta_stage_free(st: *mut CSiftColDeltaStage) {
    unsafe {
        let stage = &mut *st;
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
        sift_pg_base::guard::opt_slice_mut(
            st.cast::<u8>(),
            core::mem::size_of::<CSiftColDeltaStage>(),
        )
        .fill(0);
    }
}
