//! Live C-ABI exports for `src/agg/ht/rec.h`, replacing `src/agg/ht/rec.c`.
//!
//! All record serialization, deserialization, order-key extraction, and distinct-set merging
//! run in Rust; C callbacks (`SiftRecPut`, `sh->init`, `sh->merge`, `sh->flush`, `sh->merge_rec`)
//! execute strictly in `src/host_pg/agg_exec_shells.c` via pull/step inversion.

use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::write_err_buf;
use crate::c_host::sift_host_free;

use crate::agg::exec::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftRecOrderKey,
    CSiftSaltedHT, PG_MAX_ALLOC_SIZE, SIFT_HT_NO_EXT, align_up, host_alloc_huge, host_realloc_huge,
    sift_host_current_mcxt,
};
use crate::agg::exec::hash::dist::{
    sift_dist_bytes, sift_dist_next, sift_dist_next_bytes, sift_rs_dist_add,
    sift_rs_dist_add_bytes, sift_rs_dist_new,
};
use crate::agg::exec::hash::table::{sift_rs_ht_upsert, sift_rs_ht_upsert_wide};

const REC_STATE: u32 = 1;
const REC_DISTINCT: u32 = 2;
const REC_DISTINCT_BYTES: u32 = 3;
use crate::agg::exec::consts::SIFT_REC_OWN;

const REC_HDR_SIZE: usize = 8;
const REC_STATE_FIXED: usize = REC_HDR_SIZE + size_of::<CSiftAggSlot64>(); // 72
const REC_DIST_FIXED: usize = REC_HDR_SIZE + 8 + 16 + 8; // 40

/// Pull-iterator state for `sift_rec_flush_ht` so `put` callback runs strictly in C.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecFlushState {
    pub slot_idx: u32,
    pub in_dist: bool,
    pub dist_pos: u32,
}

/// Action returned by `sift_rs_rec_merge_step` so C invokes `sh->init` / `sh->merge` / `sh->merge_rec`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecMergeAction {
    /// 0 = done, 1 = call `sh->merge_rec`, 2 = call `sh->init` (and `sh->merge` if `has_merge`),
    /// 3 = call `sh->merge` only.
    pub action: u32,
    pub has_merge: bool,
    pub slot: *mut CSiftAggSlot64,
    pub dst_ext: *mut u8,
    pub src_ext: *const u8,
    pub src_slot: CSiftAggSlot64,
}

#[inline]
unsafe fn slot_key_bytes(ht: &CSiftSaltedHT, s: &CSiftAggSlot64) -> (*const u8, u32) {
    if !ht.key_is_wide {
        return (ptr::null(), 0);
    }
    let wk = s.key[0] as usize as *const u32;
    // SAFETY: `wk` points to a valid `SiftWideKey { len, bytes[] }`.
    let klen = unsafe { *wk };
    // SAFETY: payload follows 4-byte length.
    let kb = unsafe { wk.cast::<u8>().add(4) };
    (kb, klen)
}

#[inline]
unsafe fn ht_ext_ptr(ht: &CSiftSaltedHT, s: *const CSiftAggSlot64) -> *mut u8 {
    if ht.inline_ext {
        // SAFETY: `s` is valid.
        unsafe { ptr::addr_of!((*s).agg_raw).cast::<u8>().cast_mut() }
    } else {
        // SAFETY: `s.ext_idx < ht.ext_used`.
        unsafe {
            ht.ext_slab
                .add(((*s).ext_idx as usize) * (ht.ext_stride as usize))
        }
    }
}

unsafe fn rec_buf_reserve(
    b: &mut CSiftRecBuf,
    len: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if len <= b.cap as usize {
        return Ok(());
    }
    let mut cap = (b.cap as usize).max(512);
    while cap < len {
        cap = cap.saturating_mul(2);
    }
    if cap > PG_MAX_ALLOC_SIZE {
        if len > PG_MAX_ALLOC_SIZE {
            write_err_buf(
                err,
                SiftStatus::ErrLimit,
                "the record of a group of an aggregate exceeds 1 GB",
                None,
                Some("Group by or aggregate shorter values."),
            );
            return Err(SiftStatus::ErrLimit);
        }
        cap = PG_MAX_ALLOC_SIZE;
    }
    let new_p = if b.p.is_null() {
        // SAFETY: allocates in `CurrentMemoryContext`.
        let cx = unsafe { sift_host_current_mcxt() };
        // SAFETY: allocates record buffer via `SIFT_HOST_TRY`.
        unsafe { host_alloc_huge(cx, cap, 8, false, err) }?
    } else {
        // SAFETY: reallocates existing record buffer via `SIFT_HOST_TRY`.
        unsafe { host_realloc_huge(b.p.cast(), cap, err) }?
    }
    .cast::<u8>();
    b.p = new_p;
    b.cap = cap as u32;
    Ok(())
}

unsafe fn build_state(
    b: &mut CSiftRecBuf,
    ht: &CSiftSaltedHT,
    sh: &CSiftRadixShape,
    s: *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `s` is an occupied slot in `ht`.
    let sr = unsafe { &*s };
    // SAFETY: extracts wide key bytes if wide.
    let (kb, klen) = unsafe { slot_key_bytes(ht, sr) };
    let len = align_up(
        REC_STATE_FIXED + (ht.ext_stride as usize) + (klen as usize),
        8,
    );
    // SAFETY: ensures `b.p` has `len` bytes.
    unsafe { rec_buf_reserve(b, len, err) }?;
    // SAFETY: `b.p` has `len` writable bytes.
    unsafe {
        ptr::write_bytes(b.p, 0, len);
        ptr::copy_nonoverlapping((len as u32).to_ne_bytes().as_ptr(), b.p, 4);
        ptr::copy_nonoverlapping(REC_STATE.to_ne_bytes().as_ptr(), b.p.add(4), 4);
        ptr::copy_nonoverlapping(
            s.cast::<u8>(),
            b.p.add(REC_HDR_SIZE),
            size_of::<CSiftAggSlot64>(),
        );
        if ht.key_is_wide {
            let klen64 = u64::from(klen);
            ptr::copy_nonoverlapping(klen64.to_ne_bytes().as_ptr(), b.p.add(REC_HDR_SIZE + 8), 8);
        }
        let mut at = b.p.add(REC_STATE_FIXED);
        if ht.ext_stride != 0 {
            ptr::copy_nonoverlapping(ht_ext_ptr(ht, s), at, ht.ext_stride as usize);
            if sh.ext_dist_off != SIFT_HT_NO_EXT {
                ptr::write_bytes(at.add(sh.ext_dist_off as usize), 0, size_of::<*mut u8>());
            }
            at = at.add(ht.ext_stride as usize);
        }
        if klen > 0 && !kb.is_null() {
            ptr::copy_nonoverlapping(kb, at, klen as usize);
        }
    }
    Ok(len as u32)
}

unsafe fn build_distinct(
    b: &mut CSiftRecBuf,
    ht: &CSiftSaltedHT,
    s: *const CSiftAggSlot64,
    kind: u32,
    v: u64,
    vbytes: *const u8,
    vlen: u32,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `s` is occupied.
    let sr = unsafe { &*s };
    // SAFETY: extracts wide key bytes if wide.
    let (kb, klen) = unsafe { slot_key_bytes(ht, sr) };
    let len = align_up(REC_DIST_FIXED + (klen as usize) + (vlen as usize), 8);
    // SAFETY: ensures `b.p` has `len` bytes.
    unsafe { rec_buf_reserve(b, len, err) }?;
    // SAFETY: `b.p` has `len` writable bytes.
    unsafe {
        ptr::write_bytes(b.p, 0, len);
        let mut at = b.p;
        ptr::copy_nonoverlapping((len as u32).to_ne_bytes().as_ptr(), at, 4);
        ptr::copy_nonoverlapping(kind.to_ne_bytes().as_ptr(), at.add(4), 4);
        at = at.add(REC_HDR_SIZE);
        ptr::copy_nonoverlapping(sr.hash64.to_ne_bytes().as_ptr(), at, 8);
        at = at.add(8);
        ptr::copy_nonoverlapping(sr.key.as_ptr().cast::<u8>(), at, 16);
        if ht.key_is_wide {
            let klen64 = u64::from(klen);
            ptr::copy_nonoverlapping(klen64.to_ne_bytes().as_ptr(), at, 8);
        }
        at = at.add(16);
        ptr::copy_nonoverlapping(v.to_ne_bytes().as_ptr(), at, 8);
        at = at.add(8);
        if klen > 0 && !kb.is_null() {
            ptr::copy_nonoverlapping(kb, at, klen as usize);
        }
        if vlen > 0 && !vbytes.is_null() {
            ptr::copy_nonoverlapping(vbytes, at.add(klen as usize), vlen as usize);
        }
    }
    Ok(len as u32)
}

/// Pulls the next serialized record from `ht` into `buf` for C to hand to `put`.
///
/// # Safety
/// All pointer arguments must be valid.
pub unsafe extern "C" fn sift_rs_rec_flush_next(
    ht: *const CSiftSaltedHT,
    sh: *const CSiftRadixShape,
    buf: *mut CSiftRecBuf,
    st: *mut CSiftRecFlushState,
    hash_out: *mut u64,
    len_out: *mut u32,
    has_rec: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ht` is valid.
    let t = unsafe { &*ht };
    // SAFETY: `sh` is valid.
    let shape = unsafe { &*sh };
    // SAFETY: `buf` is valid.
    let b = unsafe { &mut *buf };
    // SAFETY: `st` is valid.
    let cur = unsafe { &mut *st };

    loop {
        if cur.in_dist {
            // SAFETY: `cur.slot_idx < t.capacity` and occupied.
            let s = unsafe { t.slots.add(cur.slot_idx as usize) };
            // SAFETY: reads `SiftDistSet *` at `ext_dist_off`.
            let set_p = unsafe {
                *ht_ext_ptr(t, s)
                    .add(shape.ext_dist_off as usize)
                    .cast::<*const CSiftDistSet>()
            };
            if !set_p.is_null() {
                // SAFETY: `set_p` is valid.
                let wide = unsafe { (*set_p).wide };
                if wide {
                    let mut vbytes: *const u8 = ptr::null();
                    let mut vlen = 0u32;
                    // SAFETY: iterates wide distinct values.
                    if unsafe {
                        sift_dist_next_bytes(set_p, &mut cur.dist_pos, &mut vbytes, &mut vlen)
                    } {
                        // SAFETY: builds wide distinct value record into `b`.
                        let len = match unsafe {
                            build_distinct(
                                b,
                                t,
                                s,
                                REC_DISTINCT_BYTES,
                                u64::from(vlen),
                                vbytes,
                                vlen,
                                err,
                            )
                        } {
                            Ok(l) => l,
                            Err(e) => return e,
                        };
                        // SAFETY: outputs hash, length, and has_rec.
                        unsafe {
                            *hash_out = (*s).hash64;
                            *len_out = len;
                            *has_rec = true;
                        }
                        return SiftStatus::Ok;
                    }
                } else {
                    let mut v = 0u64;
                    // SAFETY: iterates u64 distinct values.
                    if unsafe { sift_dist_next(set_p, &mut cur.dist_pos, &mut v) } {
                        // SAFETY: builds u64 distinct value record into `b`.
                        let len = match unsafe {
                            build_distinct(b, t, s, REC_DISTINCT, v, ptr::null(), 0, err)
                        } {
                            Ok(l) => l,
                            Err(e) => return e,
                        };
                        // SAFETY: outputs hash, length, and has_rec.
                        unsafe {
                            *hash_out = (*s).hash64;
                            *len_out = len;
                            *has_rec = true;
                        }
                        return SiftStatus::Ok;
                    }
                }
            }
            cur.in_dist = false;
            cur.slot_idx += 1;
            continue;
        }

        while cur.slot_idx < t.capacity {
            // SAFETY: `cur.slot_idx < t.capacity`.
            if unsafe { (*t.ctrl.add(cur.slot_idx as usize) & 0x80) != 0 } {
                // SAFETY: slot is occupied.
                let s = unsafe { t.slots.add(cur.slot_idx as usize) };
                // SAFETY: encodes state record into `b`.
                let len = match unsafe { build_state(b, t, shape, s, err) } {
                    Ok(l) => l,
                    Err(e) => return e,
                };
                if shape.ext_dist_off != SIFT_HT_NO_EXT {
                    cur.in_dist = true;
                    cur.dist_pos = 0;
                } else {
                    cur.slot_idx += 1;
                }
                // SAFETY: writes outputs.
                unsafe {
                    *hash_out = (*s).hash64;
                    *len_out = len;
                    *has_rec = true;
                }
                return SiftStatus::Ok;
            }
            cur.slot_idx += 1;
        }
        // SAFETY: finished all slots.
        unsafe { *has_rec = false };
        return SiftStatus::Ok;
    }
}

/// Extracts sort order key from a serialized record (`sift_rec_order_key`).
///
/// # Safety
/// `sh` and `rec` must be valid pointers.
pub unsafe extern "C" fn sift_rec_order_key(
    sh: *const CSiftRadixShape,
    rec: *const u8,
) -> CSiftRecOrderKey {
    // SAFETY: `sh` and `rec` are valid.
    let shape = unsafe { &*sh };
    let mut kind_bytes = [0u8; 4];
    // SAFETY: reads `RecHdr.kind` at offset 4.
    unsafe { ptr::copy_nonoverlapping(rec.add(4), kind_bytes.as_mut_ptr(), 4) };
    let kind = u32::from_ne_bytes(kind_bytes);
    // SAFETY: `key_at` is at offset 16 (after RecHdr + hash64).
    let key_at = unsafe { rec.add(REC_HDR_SIZE + 8) };
    let mut key_words = [0u64; 2];
    // SAFETY: copies 16-byte `SiftInlineKey16`.
    unsafe { ptr::copy_nonoverlapping(key_at, key_words.as_mut_ptr().cast::<u8>(), 16) };

    let mut out = CSiftRecOrderKey {
        kind,
        nulls: 0,
        key: key_at,
        klen: 16,
        value: ptr::null(),
        vlen: 0,
    };
    if shape.wide_key {
        out.nulls = key_words[1];
        out.klen = key_words[0] as u32;
        let off = if kind == REC_STATE {
            REC_STATE_FIXED + shape.ext_stride as usize
        } else {
            REC_DIST_FIXED
        };
        // SAFETY: wide key starts at `off`.
        out.key = unsafe { rec.add(off) };
    }
    if kind == REC_DISTINCT {
        // SAFETY: value sits right after key.
        out.value = unsafe { key_at.add(16) };
        out.vlen = 8;
    } else if kind == REC_DISTINCT_BYTES {
        let mut len_bytes = [0u8; 8];
        // SAFETY: reads 8-byte value length.
        unsafe { ptr::copy_nonoverlapping(key_at.add(16), len_bytes.as_mut_ptr(), 8) };
        let vlen = u64::from_ne_bytes(len_bytes) as u32;
        let voff = REC_DIST_FIXED + if shape.wide_key { out.klen as usize } else { 0 };
        // SAFETY: value bytes follow key bytes.
        out.value = unsafe { rec.add(voff) };
        out.vlen = vlen;
    }
    out
}

/// Sets a finalized distinct count on a slot's `SiftDistSet` (`sift_rec_distinct_count`).
///
/// # Safety
/// `m`, `slot`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_rec_distinct_count(
    m: *mut CSiftRecMerge,
    slot: *mut CSiftAggSlot64,
    count: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let merge = unsafe { &mut *m };
    // SAFETY: `m->ht` is valid.
    let ht = unsafe { &*merge.ht };
    // SAFETY: `m->shape` is valid.
    let shape = unsafe { &*merge.shape };
    // SAFETY: allocates zeroed `SiftDistSet` in `ht->cxt`.
    let set_p = match unsafe { host_alloc_huge(ht.cxt, size_of::<CSiftDistSet>(), 8, true, err) } {
        Ok(p) => p.cast::<CSiftDistSet>(),
        Err(st) => return st,
    };
    // SAFETY: initializes `final_count` and stores pointer in state block.
    unsafe {
        (*set_p).final_count = count;
        let dst_p = ht_ext_ptr(ht, slot)
            .add(shape.ext_dist_off as usize)
            .cast::<*mut CSiftDistSet>();
        *dst_p = set_p;
    }
    SiftStatus::Ok
}

unsafe fn aligned_ext(
    m: &mut CSiftRecMerge,
    ext: *const u8,
    err: *mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    // SAFETY: `m.ht` is valid.
    let ht = unsafe { &*m.ht };
    if ht.ext_stride == 0 {
        return Ok(ptr::null());
    }
    if m.ext_copy.is_null() {
        // SAFETY: allocates 16-byte aligned ext copy buffer in `ht.cxt`.
        m.ext_copy =
            unsafe { host_alloc_huge(ht.cxt, ht.ext_stride as usize, 16, false, err) }?.cast();
    }
    // SAFETY: copies `ext_stride` bytes into aligned scratch buffer.
    unsafe { ptr::copy_nonoverlapping(ext, m.ext_copy, ht.ext_stride as usize) };
    Ok(m.ext_copy)
}

unsafe fn merge_group_upsert(
    m: &mut CSiftRecMerge,
    hash: u64,
    key: &[u64; 2],
    kbytes: *const u8,
    klen: u32,
    found_out: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftAggSlot64, SiftStatus> {
    // SAFETY: `m.shape` is valid.
    let wide = unsafe { (*m.shape).wide_key };
    let mut slot: *mut CSiftAggSlot64 = ptr::null_mut();
    let st = if wide {
        // SAFETY: upserts wide group key.
        unsafe {
            sift_rs_ht_upsert_wide(
                m.ht,
                hash,
                kbytes.cast(),
                klen,
                key[1],
                false,
                found_out,
                &mut slot,
                err,
            )
        }
    } else {
        // SAFETY: upserts inline group key.
        unsafe { sift_rs_ht_upsert(m.ht, hash, key, found_out, &mut slot, err) }
    };
    if st.is_ok() { Ok(slot) } else { Err(st) }
}

/// Prepares state-record merge (upserts group + aligns ext); returns action for C to call `init`/`merge`.
///
/// # Safety
/// `m`, `rec`, `act`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_rec_merge_state_prep(
    m: *mut CSiftRecMerge,
    rec: *const u8,
    act: *mut CSiftRecMergeAction,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let merge = unsafe { &mut *m };
    // SAFETY: `m->shape` is valid.
    let shape = unsafe { &*merge.shape };
    let mut src_slot = CSiftAggSlot64 {
        hash64: 0,
        key: [0, 0],
        flags: 0,
        ext_idx: 0,
        agg_raw: [0; 32],
    };
    // SAFETY: copies 64-byte `SiftAggSlot64` from record offset 8.
    unsafe {
        ptr::copy_nonoverlapping(
            rec.add(REC_HDR_SIZE),
            ptr::addr_of_mut!(src_slot).cast::<u8>(),
            size_of::<CSiftAggSlot64>(),
        );
    }
    // SAFETY: `ext` starts at `REC_STATE_FIXED`.
    let ext = unsafe { rec.add(REC_STATE_FIXED) };
    // SAFETY: `merge.ht` is valid.
    let stride = unsafe { (*merge.ht).ext_stride } as usize;
    // SAFETY: wide key follows state block.
    let kbytes = unsafe { ext.add(stride) };
    let klen = if shape.wide_key {
        src_slot.key[0] as u32
    } else {
        0
    };
    let mut found = false;
    // SAFETY: upserts group into `merge.ht`.
    let slot = match unsafe {
        merge_group_upsert(
            merge,
            src_slot.hash64,
            &src_slot.key,
            kbytes,
            klen,
            &mut found,
            err,
        )
    } {
        Ok(s) => s,
        Err(st) => return st,
    };
    let dst_ext = if stride != 0 {
        // SAFETY: `merge.ht` and `slot` are valid.
        unsafe { ht_ext_ptr(&*merge.ht, slot) }
    } else {
        ptr::null_mut()
    };
    let has_merge = !shape.merge.is_null();
    let src_ext = if has_merge {
        // SAFETY: aligns source ext bytes for `sh->merge`.
        match unsafe { aligned_ext(merge, ext, err) } {
            Ok(p) => p,
            Err(st) => return st,
        }
    } else {
        ptr::null()
    };
    let need_init = !found && !shape.init.is_null();
    let action = if need_init {
        2
    } else if has_merge {
        3
    } else {
        0
    };
    // SAFETY: writes action struct for C shell.
    unsafe {
        *act = CSiftRecMergeAction {
            action,
            has_merge,
            slot,
            dst_ext,
            src_ext,
            src_slot,
        };
    }
    SiftStatus::Ok
}

/// Processes one record in `sift_rec_merge`; returns action if C must invoke `sh->init`/`sh->merge`/`sh->merge_rec`.
///
/// # Safety
/// `m`, `rec`, `act`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_rec_merge_step(
    m: *mut CSiftRecMerge,
    rec: *const u8,
    act: *mut CSiftRecMergeAction,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut kind_bytes = [0u8; 4];
    // SAFETY: reads `RecHdr.kind`.
    unsafe { ptr::copy_nonoverlapping(rec.add(4), kind_bytes.as_mut_ptr(), 4) };
    let kind = u32::from_ne_bytes(kind_bytes);

    if kind >= SIFT_REC_OWN {
        // SAFETY: `act` is writable.
        unsafe {
            ptr::write_bytes(act, 0, 1);
            (*act).action = 1;
        }
        return SiftStatus::Ok;
    }
    if kind == REC_STATE {
        // SAFETY: delegates to state merge prep.
        return unsafe { sift_rs_rec_merge_state_prep(m, rec, act, err) };
    }

    // Distinct value record (`REC_DISTINCT` or `REC_DISTINCT_BYTES`).
    // SAFETY: `m` is valid.
    let merge = unsafe { &mut *m };
    // SAFETY: `m->shape` is valid.
    let shape = unsafe { &*merge.shape };
    let mut hash_b = [0u8; 8];
    let mut key = [0u64; 2];
    let mut v_b = [0u8; 8];
    // SAFETY: `rec` has at least `REC_DIST_FIXED` bytes.
    unsafe {
        let at = rec.add(REC_HDR_SIZE);
        ptr::copy_nonoverlapping(at, hash_b.as_mut_ptr(), 8);
        ptr::copy_nonoverlapping(at.add(8), key.as_mut_ptr().cast::<u8>(), 16);
        ptr::copy_nonoverlapping(at.add(24), v_b.as_mut_ptr(), 8);
    }
    let hash = u64::from_ne_bytes(hash_b);
    let _v = u64::from_ne_bytes(v_b);
    let klen = if shape.wide_key { key[0] as u32 } else { 0 };
    // SAFETY: key bytes start at `REC_DIST_FIXED`.
    let kbytes = unsafe { rec.add(REC_DIST_FIXED) };
    let mut found = false;
    // SAFETY: upserts group.
    let slot = match unsafe { merge_group_upsert(merge, hash, &key, kbytes, klen, &mut found, err) }
    {
        Ok(s) => s,
        Err(st) => return st,
    };
    // SAFETY: `merge.ht` is valid.
    let ht = unsafe { &*merge.ht };
    let dst_ext = if ht.ext_stride != 0 {
        // SAFETY: `slot` is valid.
        unsafe { ht_ext_ptr(ht, slot) }
    } else {
        ptr::null_mut()
    };

    // Note: if `!found && !shape.init.is_null()`, C must call `sh->init` BEFORE we touch `ext_dist_off`
    // only if `sh->init` overwrites `ext_dist_off`! So return action=4 to let C call `sh->init`,
    // then C calls `sift_rs_rec_merge_distinct_finish` to add the value!
    if !found && !shape.init.is_null() {
        // SAFETY: writes action 4 (call `sh->init`, then finish distinct value).
        unsafe {
            ptr::write_bytes(act, 0, 1);
            (*act).action = 4;
            (*act).slot = slot;
            (*act).dst_ext = dst_ext;
        }
        return SiftStatus::Ok;
    }

    // SAFETY: adds distinct value directly.
    let st = unsafe { sift_rs_rec_merge_distinct_finish(m, slot, rec, err) };
    if st.is_ok() {
        // SAFETY: marks done.
        unsafe {
            ptr::write_bytes(act, 0, 1);
            (*act).action = 0;
        }
    }
    st
}

/// Completes distinct-value insertion for a `REC_DISTINCT*` record after optional `sh->init`.
///
/// # Safety
/// `m`, `slot`, `rec`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_rec_merge_distinct_finish(
    m: *mut CSiftRecMerge,
    slot: *mut CSiftAggSlot64,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let merge = unsafe { &mut *m };
    // SAFETY: `m->shape` is valid.
    let shape = unsafe { &*merge.shape };
    // SAFETY: `m->ht` is valid.
    let ht = unsafe { &*merge.ht };

    let mut kind_b = [0u8; 4];
    let mut key0_b = [0u8; 8];
    let mut v_b = [0u8; 8];
    // SAFETY: `rec` has at least `REC_DIST_FIXED` bytes.
    unsafe {
        ptr::copy_nonoverlapping(rec.add(4), kind_b.as_mut_ptr(), 4);
        ptr::copy_nonoverlapping(rec.add(REC_HDR_SIZE + 8), key0_b.as_mut_ptr(), 8);
        ptr::copy_nonoverlapping(rec.add(REC_HDR_SIZE + 24), v_b.as_mut_ptr(), 8);
    }
    let kind = u32::from_ne_bytes(kind_b);
    let klen = if shape.wide_key {
        u64::from_ne_bytes(key0_b) as usize
    } else {
        0
    };
    let v = u64::from_ne_bytes(v_b);

    // SAFETY: reads `SiftDistSet **` inside state block.
    let set_pp = unsafe {
        ht_ext_ptr(ht, slot)
            .add(shape.ext_dist_off as usize)
            .cast::<*mut CSiftDistSet>()
    };
    // SAFETY: reads current set pointer.
    let mut set_p = unsafe { *set_pp };
    let before = if set_p.is_null() {
        0
    } else {
        // SAFETY: `set_p` is valid.
        unsafe { sift_dist_bytes(set_p) }
    };
    if set_p.is_null() {
        // Allocate new SiftDistSet in `ht.cxt`.
        // SAFETY: allocates set struct in `ht.cxt`.
        let new_set =
            match unsafe { host_alloc_huge(ht.cxt, size_of::<CSiftDistSet>(), 8, true, err) } {
                Ok(p) => p.cast::<CSiftDistSet>(),
                Err(st) => return st,
            };
        // SAFETY: allocates initial cells array in `ht.cxt`.
        let cells = match unsafe { host_alloc_huge(ht.cxt, 16 * size_of::<u64>(), 8, true, err) } {
            Ok(p) => p.cast::<u64>(),
            Err(st) => {
                // SAFETY: frees partially constructed set.
                unsafe { sift_host_free(new_set.cast()) };
                return st;
            }
        };
        // SAFETY: initializes new set in `ht.cxt`.
        unsafe {
            (*new_set).cxt = ht.cxt;
            (*new_set).cap = 16;
            (*new_set).cells = cells;
            *set_pp = new_set;
        }
        set_p = new_set;
        let _ = sift_rs_dist_new;
    }
    let mut added = false;
    let st = if kind == REC_DISTINCT_BYTES {
        // SAFETY: value bytes start at `REC_DIST_FIXED + klen`.
        let vptr = unsafe { rec.add(REC_DIST_FIXED + klen) };
        // SAFETY: adds wide value to `set_p`.
        unsafe { sift_rs_dist_add_bytes(set_p, vptr.cast(), v as u32, &mut added, err) }
    } else {
        // SAFETY: adds u64 value to `set_p`.
        unsafe { sift_rs_dist_add(set_p, v, &mut added, err) }
    };
    if !st.is_ok() {
        return st;
    }
    // SAFETY: updates `dist_bytes` delta.
    let after = unsafe { sift_dist_bytes(set_p) };
    merge.dist_bytes += after.saturating_sub(before);
    SiftStatus::Ok
}
