use super::dist::{sift_dist_bytes, sift_dist_next, sift_dist_next_bytes};
use super::{dist, table};
use crate::abi::pg_leaves::{c_try, check_interrupts, fn_ptr};
use crate::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftRecOrderKey,
    CSiftSaltedHT, PG_MAX_ALLOC_SIZE, SIFT_HT_NO_EXT, align_up, sift_host_current_mcxt,
};
use crate::abi::vec::{allocate, resize};
use crate::group::dist_tiered::sift_ht_ext_ptr as ht_ext_ptr;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
const REC_STATE: u32 = 1;
const REC_DISTINCT: u32 = 2;
const REC_DISTINCT_BYTES: u32 = 3;
use crate::consts::SIFT_REC_OWN;
const REC_HDR_SIZE: usize = 8;
const REC_STATE_FIXED: usize = REC_HDR_SIZE + size_of::<CSiftAggSlot64>(); // 72
const REC_DIST_FIXED: usize = REC_HDR_SIZE + 8 + 16 + 8; // 40
#[inline]
fn slot_key_bytes(ht: &CSiftSaltedHT, s: &CSiftAggSlot64) -> (*const u8, u32) {
    unsafe {
        if !ht.key_is_wide {
            return (ptr::null(), 0);
        }
        let wk = crate::abi::pg_leaves::u64_p::<u32>(s.key[0]).cast_const();
        let klen = *wk;
        let kb = wk.cast::<u8>().add(4);
        (kb, klen)
    }
}
fn rec_buf_reserve(b: &mut CSiftRecBuf, len: usize) -> Result<(), SiftError> {
    unsafe {
        if len <= b.cap as usize {
            return Ok(());
        }
        let mut cap = (b.cap as usize)
            .max(512)
            .max(len.checked_next_power_of_two().unwrap_or(usize::MAX));
        if cap > PG_MAX_ALLOC_SIZE {
            if len > PG_MAX_ALLOC_SIZE {
                return Err(SiftError::limit(
                    "the record of a group of an aggregate exceeds 1 GB",
                    "Group by or aggregate shorter values.",
                ));
            }
            cap = PG_MAX_ALLOC_SIZE;
        }
        let new_p = if b.p.is_null() {
            let cx = sift_host_current_mcxt();
            allocate(cx, cap, 8, false)?
        } else {
            resize(b.p.cast(), cap)?
        }
        .cast::<u8>();
        b.p = new_p;
        b.cap = cap as u32;
        Ok(())
    }
}
unsafe fn build_state(
    b: &mut CSiftRecBuf,
    ht: &CSiftSaltedHT,
    sh: &CSiftRadixShape,
    s: *const CSiftAggSlot64,
) -> Result<u32, SiftError> {
    unsafe {
        let sr = &*s;
        let (kb, klen) = slot_key_bytes(ht, sr);
        let len = align_up(
            REC_STATE_FIXED + (ht.ext_stride as usize) + (klen as usize),
            8,
        );
        rec_buf_reserve(b, len)?;
        let buf = sift_pg_base::guard::opt_slice_mut(b.p, len);
        buf.fill(0);
        let mut cur = crate::common::ByteCursor::new(buf);
        cur.put_u32(len as u32);
        cur.put_u32(REC_STATE);
        cur.put_pod(sr);
        if ht.key_is_wide {
            buf[REC_HDR_SIZE + 8..REC_HDR_SIZE + 16]
                .copy_from_slice(&u64::from(klen).to_ne_bytes());
        }
        let mut at = REC_STATE_FIXED;
        if ht.ext_stride != 0 {
            let stride = ht.ext_stride as usize;
            buf[at..at + stride]
                .copy_from_slice(sift_pg_base::guard::opt_slice(ht_ext_ptr(ht, s), stride));
            if sh.ext_dist_off != SIFT_HT_NO_EXT {
                let off = at + sh.ext_dist_off as usize;
                buf[off..off + size_of::<*mut u8>()].fill(0);
            }
            at += stride;
        }
        if klen > 0 && !kb.is_null() {
            buf[at..at + klen as usize]
                .copy_from_slice(sift_pg_base::guard::opt_slice(kb, klen as usize));
        }
        Ok(len as u32)
    }
}
unsafe fn build_distinct(
    b: &mut CSiftRecBuf,
    ht: &CSiftSaltedHT,
    sr: &CSiftAggSlot64,
    kind: u32,
    v: u64,
    vbytes: *const u8,
    vlen: u32,
) -> Result<u32, SiftError> {
    unsafe {
        let (kb, klen) = slot_key_bytes(ht, sr);
        let len = align_up(REC_DIST_FIXED + (klen as usize) + (vlen as usize), 8);
        rec_buf_reserve(b, len)?;
        sift_pg_base::guard::opt_slice_mut(b.p, len).fill(0);
        let mut at = b.p;
        sift_pg_base::guard::copy_opt((len as u32).to_ne_bytes().as_ptr(), at, 4);
        sift_pg_base::guard::copy_opt(kind.to_ne_bytes().as_ptr(), at.add(4), 4);
        at = at.add(REC_HDR_SIZE);
        sift_pg_base::guard::copy_opt(sr.hash64.to_ne_bytes().as_ptr(), at, 8);
        at = at.add(8);
        sift_pg_base::guard::copy_opt(sr.key.as_ptr().cast::<u8>(), at, 16);
        if ht.key_is_wide {
            let klen64 = u64::from(klen);
            sift_pg_base::guard::copy_opt(klen64.to_ne_bytes().as_ptr(), at, 8);
        }
        at = at.add(16);
        sift_pg_base::guard::copy_opt(v.to_ne_bytes().as_ptr(), at, 8);
        at = at.add(8);
        if klen > 0 && !kb.is_null() {
            sift_pg_base::guard::copy_opt(kb, at, klen as usize);
        }
        if vlen > 0 && !vbytes.is_null() {
            sift_pg_base::guard::copy_opt(vbytes, at.add(klen as usize), vlen as usize);
        }
        Ok(len as u32)
    }
}
pub(crate) unsafe fn flush(
    ht: *const CSiftSaltedHT,
    sh: *const CSiftRadixShape,
    buf: *mut CSiftRecBuf,
    put: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        if !(*sh).flush.is_null() {
            let flush: unsafe extern "C" fn(
                *const CSiftRadixShape,
                *const CSiftSaltedHT,
                *mut CSiftRecBuf,
                *const c_void,
                *mut c_void,
            ) = fn_ptr((*sh).flush.cast());
            return c_try(|| flush(sh, ht, buf, put, arg));
        }
        let (t, shape, b) = (&*ht, &*sh, &mut *buf);
        let mut records = 0u32;
        let mut emit = |hash, bytes: *const u8, len| {
            records = records.wrapping_add(1);
            if records % 1024 == 0 {
                check_interrupts()?;
            }
            let send: unsafe extern "C" fn(*mut c_void, u64, *const u8, u32) = fn_ptr(put.cast());
            c_try(|| send(arg, hash, bytes, len))
        };
        for i in 0..t.capacity as usize {
            if *t.ctrl.add(i) & 0x80 == 0 {
                continue;
            }
            let slot = t.slots.add(i);
            let hash = (*slot).hash64;
            let len = build_state(b, t, shape, slot)?;
            emit(hash, b.p, len)?;
            if shape.ext_dist_off == SIFT_HT_NO_EXT {
                continue;
            }
            let set = *ht_ext_ptr(t, slot)
                .add(shape.ext_dist_off as usize)
                .cast::<*const CSiftDistSet>();
            if set.is_null() {
                continue;
            }
            let mut pos = 0;
            if (*set).wide {
                let (mut bytes, mut size) = (ptr::null(), 0);
                while sift_dist_next_bytes(&*set, &mut pos, &mut bytes, &mut size) {
                    let len = build_distinct(
                        b,
                        t,
                        &*slot,
                        REC_DISTINCT_BYTES,
                        u64::from(size),
                        bytes,
                        size,
                    )?;
                    emit(hash, b.p, len)?;
                }
            } else {
                let mut value = 0;
                while sift_dist_next(&*set, &mut pos, &mut value) {
                    let len = build_distinct(b, t, &*slot, REC_DISTINCT, value, ptr::null(), 0)?;
                    emit(hash, b.p, len)?;
                }
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_rec_order_key(sh: &CSiftRadixShape, rec: *const u8) -> CSiftRecOrderKey {
    unsafe {
        let (shape, kind, key_at) = (
            sh,
            rec.add(4).cast::<u32>().read_unaligned(),
            rec.add(REC_HDR_SIZE + 8),
        );
        let key_words = key_at.cast::<[u64; 2]>().read_unaligned();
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
            out.key = rec.add(off);
        }
        if kind == REC_DISTINCT {
            out.value = key_at.add(16);
            out.vlen = 8;
        } else if kind == REC_DISTINCT_BYTES {
            let vlen = (key_at.add(16).cast::<u64>().read_unaligned()) as u32;
            let voff = REC_DIST_FIXED + if shape.wide_key { out.klen as usize } else { 0 };
            out.value = rec.add(voff);
            out.vlen = vlen;
        }
        out
    }
}
pub(crate) unsafe fn set_distinct_count(
    merge: &CSiftRecMerge,
    slot: *mut CSiftAggSlot64,
    count: u64,
) -> Result<(), SiftError> {
    unsafe {
        let (ht, offset) = (&*merge.ht, (*merge.shape).ext_dist_off as usize);
        let set = allocate(ht.cxt, size_of::<CSiftDistSet>(), 8, true)?.cast::<CSiftDistSet>();
        (*set).final_count = count;
        *ht_ext_ptr(ht, slot).add(offset).cast::<*mut CSiftDistSet>() = set;
    }
    Ok(())
}
unsafe fn aligned_ext(m: &mut CSiftRecMerge, ext: *const u8) -> Result<*const u8, SiftError> {
    unsafe {
        let ht = &*m.ht;
        let stride = ht.ext_stride as usize;
        if stride == 0 {
            return Ok(ptr::null());
        }
        if m.ext_copy.is_null() {
            m.ext_copy = allocate(ht.cxt, stride, 16, false)?.cast();
        }
        sift_pg_base::guard::copy_opt(ext, m.ext_copy, stride);
        Ok(m.ext_copy)
    }
}
unsafe fn upsert(
    m: &CSiftRecMerge,
    hash: u64,
    key: &[u64; 2],
    bytes: *const u8,
) -> Result<(*mut CSiftAggSlot64, *mut u8, bool), SiftError> {
    let (mut found, mut slot) = (false, ptr::null_mut());
    unsafe {
        let ht = &mut *m.ht;
        if (*m.shape).wide_key {
            let key = table::InsertKey::Wide(bytes, key[0] as u32, ptr::null(), 0, key[1]);
            table::ht_probe_insert(ht, hash, key, false, &mut found, &mut slot)?;
        } else {
            table::upsert_inline(ht, hash, key, &mut found, &mut slot)?;
        }
        let dst = if ht.ext_stride == 0 {
            ptr::null_mut()
        } else {
            ht_ext_ptr(ht, slot)
        };
        Ok((slot, dst, !found))
    }
}
unsafe fn initialize(
    shape: &CSiftRadixShape,
    slot: *mut CSiftAggSlot64,
    dst: *mut u8,
) -> Result<(), SiftError> {
    if !shape.init.is_null() {
        unsafe {
            let init: unsafe extern "C" fn(*const CSiftRadixShape, *mut CSiftAggSlot64, *mut u8) =
                fn_ptr(shape.init.cast());
            c_try(|| init(shape, slot, dst))?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn merge_state(
    m: &mut CSiftRecMerge,
    rec: *const u8,
) -> Result<*mut CSiftAggSlot64, SiftError> {
    unsafe {
        let shape = &*m.shape;
        let src = rec
            .add(REC_HDR_SIZE)
            .cast::<CSiftAggSlot64>()
            .read_unaligned();
        let ext = rec.add(REC_STATE_FIXED);
        let bytes = ext.add((*m.ht).ext_stride as usize);
        let (slot, dst, fresh) = upsert(m, src.hash64, &src.key, bytes)?;
        let src_ext = if shape.merge.is_null() {
            ptr::null()
        } else {
            aligned_ext(m, ext)?
        };
        if fresh {
            initialize(shape, slot, dst)?;
        }
        if !shape.merge.is_null() {
            let merge: unsafe extern "C" fn(
                *const CSiftRadixShape,
                *mut CSiftAggSlot64,
                *mut u8,
                *const CSiftAggSlot64,
                *const u8,
            ) = fn_ptr(shape.merge.cast());
            c_try(|| merge(shape, slot, dst, &src, src_ext))?;
        }
        Ok(slot)
    }
}
pub(crate) unsafe fn merge(m: *mut CSiftRecMerge, rec: *const u8) -> Result<(), SiftError> {
    unsafe {
        let shape = &*(*m).shape;
        let kind = rec.add(4).cast::<u32>().read_unaligned();
        if kind >= SIFT_REC_OWN {
            let merge: unsafe extern "C" fn(*const CSiftRadixShape, *mut CSiftRecMerge, *const u8) =
                fn_ptr(shape.merge_rec.cast());
            return c_try(|| merge(shape, m, rec));
        }
        if kind == REC_STATE {
            return merge_state(&mut *m, rec).map(|_| ());
        }
        let m = &mut *m;
        let [hash, lo, hi, value] = rec.add(REC_HDR_SIZE).cast::<[u64; 4]>().read_unaligned();
        let bytes = rec.add(REC_DIST_FIXED);
        let (slot, dst, fresh) = upsert(m, hash, &[lo, hi], bytes)?;
        if fresh {
            initialize(shape, slot, dst)?;
        }
        let ht = &*m.ht;
        let set = &mut *ht_ext_ptr(ht, slot)
            .add(shape.ext_dist_off as usize)
            .cast::<*mut CSiftDistSet>();
        let before = if set.is_null() {
            *set = dist::new_set(ht.cxt)?;
            0
        } else {
            sift_dist_bytes(*set)
        };
        if kind == REC_DISTINCT_BYTES {
            let key_len = if shape.wide_key { lo as usize } else { 0 };
            let payload = crate::guard::opt_slice(bytes.add(key_len), value as u32 as usize);
            dist::add_hashed(&mut **set, sift_ht::hash::hash_bytes(payload), payload)?;
        } else {
            dist::add(&mut **set, value)?;
        }
        m.dist_bytes += sift_dist_bytes(*set).saturating_sub(before);
        Ok(())
    }
}
