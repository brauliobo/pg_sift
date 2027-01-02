use super::dist::DistSet;
use super::table;
use crate::abi::pg_leaves::{c_try, check_interrupts, fn_ptr};
use crate::abi::vec::{
    CSiftAggSlot64, CSiftRadixShape, CSiftRecBuf, CSiftRecMerge, CSiftRecOrderKey, CSiftSaltedHT, PG_MAX_ALLOC_SIZE,
    SIFT_HT_NO_EXT, align_up, sift_host_current_mcxt,
};
use crate::abi::vec::{allocate, resize};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
const REC_STATE: u32 = 1;
const REC_DISTINCT: u32 = 2;
const REC_DISTINCT_BYTES: u32 = 3;
use crate::consts::SIFT_REC_OWN;
const REC_HDR_SIZE: usize = 8;
const REC_STATE_FIXED: usize = REC_HDR_SIZE + size_of::<CSiftAggSlot64>(); // 72
const REC_DIST_FIXED: usize = REC_HDR_SIZE + 8 + 16 + 8; // 40
crate::pg_safe_fns! {
    rec_buf_reserve(b: &mut CSiftRecBuf, len: usize) -> Result<(), SiftError> => {
        if len <= b.cap as usize {
            return Ok(());
        }
        let mut cap = (b.cap as usize).max(512).max(len.checked_next_power_of_two().unwrap_or(usize::MAX));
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
    };
    build_state(
    b: &mut CSiftRecBuf,
    ht: &CSiftSaltedHT,
    sh: &CSiftRadixShape,
    sr: &CSiftAggSlot64,
) -> Result<u32, SiftError> => {
        let kb = ht.wide_key_bytes(sr);
        let len = align_up(REC_STATE_FIXED + (ht.ext_stride as usize) + kb.len(), 8);
        rec_buf_reserve(b, len)?;
        let buf = sift_pg_base::guard::opt_slice_mut(b.p, len);
        buf.fill(0);
        let mut cur = crate::common::ByteCursor::new(buf);
        cur.put_u32(len as u32);
        cur.put_u32(REC_STATE);
        cur.put_pod(sr);
        if ht.key_is_wide {
            buf[REC_HDR_SIZE + 8..REC_HDR_SIZE + 16].copy_from_slice(&(kb.len() as u64).to_ne_bytes());
        }
        let mut at = REC_STATE_FIXED;
        if ht.ext_stride != 0 {
            let stride = ht.ext_stride as usize;
            buf[at..at + stride].copy_from_slice(ht.state(sr));
            if sh.ext_dist_off != SIFT_HT_NO_EXT {
                let off = at + sh.ext_dist_off as usize;
                buf[off..off + size_of::<*mut u8>()].fill(0);
            }
            at += stride;
        }
        buf[at..at + kb.len()].copy_from_slice(kb);
        Ok(len as u32)
    };
    build_distinct(
    b: &mut CSiftRecBuf,
    ht: &CSiftSaltedHT,
    sr: &CSiftAggSlot64,
    kind: u32,
    v: u64,
    bytes: &[u8],
) -> Result<u32, SiftError> => {
        let kb = ht.wide_key_bytes(sr);
        let len = align_up(REC_DIST_FIXED + kb.len() + bytes.len(), 8);
        rec_buf_reserve(b, len)?;
        let buf = sift_pg_base::guard::opt_slice_mut(b.p, len);
        buf.fill(0);
        let mut cur = crate::common::ByteCursor::new(buf);
        cur.put_u32(len as u32);
        cur.put_u32(kind);
        cur.put_u64(sr.hash64);
        cur.put_u64(if ht.key_is_wide { kb.len() as u64 } else { sr.key[0] });
        cur.put_u64(sr.key[1]);
        cur.put_u64(v);
        cur.put_bytes(kb);
        cur.put_bytes(bytes);
        Ok(len as u32)
    };
}
pub(crate) unsafe fn flush(
    ht: *const CSiftSaltedHT,
    sh: *const CSiftRadixShape,
    buf: *mut CSiftRecBuf,
    put: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let sh = &*sh;
        if !sh.flush.is_null() {
            let flush: unsafe extern "C" fn(
                *const CSiftRadixShape,
                *const CSiftSaltedHT,
                *mut CSiftRecBuf,
                *const c_void,
                *mut c_void,
            ) = fn_ptr(sh.flush.cast());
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
        for slot in t.groups() {
            let hash = slot.hash64;
            let len = build_state(b, t, shape, slot)?;
            emit(hash, b.p, len)?;
            if shape.ext_dist_off == SIFT_HT_NO_EXT {
                continue;
            }
            let set = *(*t).state_ptr(slot).add(shape.ext_dist_off as usize).cast::<*const DistSet>();
            if set.is_null() {
                continue;
            }
            let set = &*set;
            if set.is_wide() {
                for bytes in set.strings() {
                    let len = build_distinct(b, t, &*slot, REC_DISTINCT_BYTES, bytes.len() as u64, bytes)?;
                    emit(hash, b.p, len)?;
                }
            } else {
                for value in set.words() {
                    let len = build_distinct(b, t, &*slot, REC_DISTINCT, value, &[])?;
                    emit(hash, b.p, len)?;
                }
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_rec_order_key(sh: &CSiftRadixShape, rec: *const u8) -> CSiftRecOrderKey {
    unsafe {
        let (shape, kind, key_at) = (sh, rec.add(4).cast::<u32>().read_unaligned(), rec.add(REC_HDR_SIZE + 8));
        let key_words = key_at.cast::<[u64; 2]>().read_unaligned();
        let mut out = CSiftRecOrderKey { kind, nulls: 0, key: key_at, klen: 16, value: ptr::null(), vlen: 0 };
        if shape.wide_key {
            out.nulls = key_words[1];
            out.klen = key_words[0] as u32;
            let off = if kind == REC_STATE { REC_STATE_FIXED + shape.ext_stride as usize } else { REC_DIST_FIXED };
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
        *(*ht).state_ptr(slot).add(offset).cast() = DistSet::counted(McxtRef::from_raw(ht.cxt), count)?;
    }
    Ok(())
}
crate::pg_safe_fns! {
    aligned_ext(m: &mut CSiftRecMerge, ext: &[u8]) -> Result<*const u8, SiftError> => {
    if ext.is_empty() {
        return Ok(ptr::null());
    }
    {
        let ht = &*m.ht;
        if m.ext_copy.is_null() {
            m.ext_copy = allocate(ht.cxt, ext.len(), 16, false)?.cast();
        }
        sift_pg_base::guard::write_slice(m.ext_copy, ext);
        Ok(m.ext_copy)
    }
};
}
unsafe fn upsert(
    m: &CSiftRecMerge,
    hash: u64,
    key: &[u64; 2],
    bytes: *const u8,
) -> Result<(*mut CSiftAggSlot64, *mut u8, bool), SiftError> {
    unsafe {
        let ht = &mut *m.ht;
        let (slot, found) = if (*m.shape).wide_key {
            let key = table::InsertKey::Wide(bytes, key[0] as u32, ptr::null(), 0, key[1]);
            table::ht_probe_insert(ht, hash, key, false)?
        } else {
            table::upsert_inline(ht, hash, key)?
        };
        let dst = if ht.ext_stride == 0 { ptr::null_mut() } else { (*ht).state_ptr(slot) };
        Ok((slot, dst, !found))
    }
}
unsafe fn initialize(shape: &CSiftRadixShape, slot: *mut CSiftAggSlot64, dst: *mut u8) -> Result<(), SiftError> {
    if !shape.init.is_null() {
        unsafe {
            let init: unsafe extern "C" fn(*const CSiftRadixShape, *mut CSiftAggSlot64, *mut u8) =
                fn_ptr(shape.init.cast());
            c_try(|| init(shape, slot, dst))?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn merge_state(m: &mut CSiftRecMerge, rec: *const u8) -> Result<*mut CSiftAggSlot64, SiftError> {
    unsafe {
        let shape = &*m.shape;
        let src = rec.add(REC_HDR_SIZE).cast::<CSiftAggSlot64>().read_unaligned();
        let stride = (*m.ht).ext_stride as usize;
        let ext = rec.add(REC_STATE_FIXED);
        let bytes = ext.add(stride);
        let (slot, dst, fresh) = upsert(m, src.hash64, &src.key, bytes)?;
        let src_ext = if shape.merge.is_null() {
            ptr::null()
        } else {
            aligned_ext(m, sift_pg_base::guard::opt_slice(ext, stride))?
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
        let set = &mut *(*ht).state_ptr(slot).add(shape.ext_dist_off as usize).cast::<*mut DistSet>();
        let before = if set.is_null() {
            *set = DistSet::create(McxtRef::from_raw(ht.cxt))?;
            0
        } else {
            (**set).bytes()
        };
        if kind == REC_DISTINCT_BYTES {
            let key_len = if shape.wide_key { lo as usize } else { 0 };
            let payload = crate::guard::opt_slice(bytes.add(key_len), value as u32 as usize);
            (**set).add_hashed(sift_ht::hash::hash_bytes(payload), payload)?;
        } else {
            (**set).add(value)?;
        }
        m.dist_bytes += (**set).bytes().saturating_sub(before);
        Ok(())
    }
}
