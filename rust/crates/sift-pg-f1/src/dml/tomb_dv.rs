use crate::c::sift_host_free;
use crate::dml::common::host_alloc_in;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
pub use sift_abi::ffi::CSiftTomb;
use sift_f1_store::tomb::{
    SIFT_DV_BITMAP, SIFT_DV_DATA_MAX, SIFT_DV_SLOT_BYTES, SiftDvDesc as RsDvDesc, SiftDvRec as RsDvRec,
    SiftTomb as RsTomb, dv_count_slots, dv_decode_opt, dv_encode, dv_header_slots, dv_rekey_slots,
};
use sift_host::SiftError;
const _: () = assert!(size_of::<CSiftTomb>() == 32);
const _: () = assert!(offset_of!(CSiftTomb, key) == 0);
const _: () = assert!(offset_of!(CSiftTomb, xid) == 8);
const _: () = assert!(offset_of!(CSiftTomb, cid) == 12);
const _: () = assert!(offset_of!(CSiftTomb, succ) == 16);
const _: () = assert!(offset_of!(CSiftTomb, kind) == 24);
const _: () = assert!(offset_of!(CSiftTomb, flags) == 26);
const _: () = assert!(offset_of!(CSiftTomb, seq) == 28);
pub use sift_pg_col::host::types::{CSiftDvDesc, CSiftDvRec};
const _: () = assert!(size_of::<CSiftDvDesc>() == SIFT_DV_SLOT_BYTES);
const _: () = assert!(size_of::<CSiftDvRec>() == 4072);
const _: () = assert!(SIFT_DV_DATA_MAX == 4032);
const _: () = assert!(offset_of!(CSiftDvRec, desc) == 16);
const _: () = assert!(offset_of!(CSiftDvRec, bitmap) == 32);
const _: () = assert!(offset_of!(CSiftDvRec, data) == 33);
#[inline]
fn from_rs_tomb(r: RsTomb) -> CSiftTomb {
    CSiftTomb { key: r.key, xid: r.xid, cid: r.cid, succ: r.succ, kind: r.kind, flags: r.flags, seq: r.seq }
}
#[inline]
fn to_rs_dv_rec(c: &CSiftDvRec) -> RsDvRec {
    let bytes = if c.bitmap { (c.desc.span as usize).div_ceil(8) } else { (c.desc.count as usize).saturating_mul(2) }
        .min(SIFT_DV_DATA_MAX);
    RsDvRec {
        generation: c.generation,
        xid: c.xid,
        cid: c.cid,
        desc: RsDvDesc { part: c.desc.part, row_lo: c.desc.row_lo, count: c.desc.count, span: c.desc.span },
        bitmap: c.bitmap,
        data: c.data[..bytes].to_vec(),
    }
}
pub fn sift_dv_count(rows: &[u32]) -> u32 {
    if rows.is_empty() { 0 } else { dv_count_slots(rows) as u32 }
}
#[derive(Debug)]
pub struct DeletionSlots<'a> {
    data: Option<ptr::NonNull<CSiftTomb>>,
    len: u32,
    cap: u32,
    cxt: Option<&'a HostMemCtx>,
}
impl Drop for DeletionSlots<'_> {
    fn drop(&mut self) {
        if let Some(data) = self.data {
            // SAFETY: the buffer belongs to this value and its context is still live.
            unsafe { sift_host_free(data.as_ptr()) };
        }
    }
}
impl<'a> DeletionSlots<'a> {
    pub fn new(cxt: Option<&'a HostMemCtx>) -> Self {
        Self { data: None, len: 0, cap: 0, cxt }
    }
    pub fn capacity(&self) -> usize {
        self.cap as usize
    }
    pub fn slots(&mut self) -> &mut [CSiftTomb] {
        // SAFETY: encode publishes only initialized slots and the buffer has one owner.
        unsafe {
            crate::guard::opt_slice_mut(self.data.map_or(ptr::null_mut(), ptr::NonNull::as_ptr), self.len as usize)
        }
    }
    pub fn encode(&mut self, generation: u64, part: u32, xid: u32, cid: u32, rows: &[u32]) -> Result<u32, SiftError> {
        unsafe {
            if rows.is_empty() {
                return Ok(0);
            }
            let encoded = dv_encode(generation, part, xid, cid, rows)?;
            let added = encoded.len();
            if added == 0 {
                return Ok(0);
            }
            let (cur_n, cur_cap) = (self.len as usize, self.capacity());
            let need = cur_n
                .checked_add(added)
                .filter(|n| u32::try_from(*n).is_ok())
                .ok_or_else(|| SiftError::oom("sift: too many deletion records", ""))?;
            let mut buf = self.data.map_or(ptr::null_mut(), ptr::NonNull::as_ptr);
            if need > cur_cap {
                let new_cap = cur_cap.saturating_mul(2).max(64).max(need).min(u32::MAX as usize);
                let new_bytes = new_cap * size_of::<CSiftTomb>();
                let new_ptr = core::ptr::NonNull::from(
                    host_alloc_in(self.cxt, new_bytes, false)
                        .ok_or_else(|| SiftError::oom("sift: no memory for deletion records", ""))?,
                )
                .cast::<CSiftTomb>();
                if !buf.is_null() {
                    // SAFETY: the old buffer has cur_n initialized slots and is exclusively owned.
                    sift_pg_base::guard::copy_opt(buf, new_ptr.as_ptr(), cur_n);
                    sift_host_free(buf);
                }
                buf = new_ptr.as_ptr();
                self.data = Some(new_ptr);
                self.cap = new_cap as u32;
            }
            for (i, tomb) in encoded.into_iter().enumerate() {
                // SAFETY: the reserved tail has one slot per encoded record.
                ptr::write(buf.add(cur_n + i), from_rs_tomb(tomb));
            }
            self.len = need as u32;
            Ok(added as u32)
        }
    }
}
pub unsafe extern "C" fn sift_dv_slots_of(e: *const CSiftTomb, avail: u32) -> u32 {
    let head = unsafe { crate::guard::opt_slice(e, (avail as usize).min(2)) };
    dv_header_slots(head).filter(|&n| n <= avail as usize).unwrap_or(0) as u32
}
pub fn sift_dv_rekey_slots(slots: &mut [CSiftTomb], generation: u64, part: u32) {
    if slots.len() < 2 {
        return;
    }
    let mut rs: Vec<RsTomb> = slots.iter().copied().map(RsTomb::from).collect();
    if dv_rekey_slots(&mut rs, generation, part).is_ok() {
        for (dst, src) in slots.iter_mut().zip(rs) {
            *dst = from_rs_tomb(src);
        }
    }
}
pub unsafe extern "C" fn sift_dv_decode(e: *const CSiftTomb, nslots: u32, r: *mut CSiftDvRec) {
    let (slots, out) = unsafe { (crate::guard::opt_slice(e, nslots as usize), r.as_mut()) };
    if let Some(out) = out {
        dv_decode_slots(slots, out);
    }
}
pub(crate) fn dv_decode_slots(slots: &[CSiftTomb], out: &mut CSiftDvRec) {
    if slots.len() < 2 {
        return;
    }
    let rs: Vec<RsTomb> = slots.iter().copied().map(RsTomb::from).collect();
    if let Some(dec) = dv_decode_opt(&rs) {
        out.generation = dec.generation;
        out.xid = dec.xid;
        out.cid = dec.cid;
        out.desc =
            CSiftDvDesc { part: dec.desc.part, row_lo: dec.desc.row_lo, count: dec.desc.count, span: dec.desc.span };
        out.bitmap = dec.bitmap;
        let copy_len = dec.data.len().min(SIFT_DV_DATA_MAX);
        out.data[..copy_len].copy_from_slice(&dec.data[..copy_len]);
    } else {
        out.generation = rs[0].succ;
        out.xid = rs[0].xid;
        out.cid = rs[0].cid;
        out.bitmap = (rs[0].flags & SIFT_DV_BITMAP) != 0;
        let desc = RsDvDesc::from_bytes(&rs[1].body_payload());
        out.desc = CSiftDvDesc { part: desc.part, row_lo: desc.row_lo, count: desc.count, span: desc.span };
        for (idx, s) in rs[2..].iter().enumerate() {
            let off = idx * SIFT_DV_SLOT_BYTES;
            if off + SIFT_DV_SLOT_BYTES <= SIFT_DV_DATA_MAX {
                out.data[off..off + SIFT_DV_SLOT_BYTES].copy_from_slice(&s.body_payload());
            }
        }
    }
}
pub fn sift_dv_or_bits(r: &CSiftDvRec, bits: &mut [u64]) -> Result<(), SiftError> {
    to_rs_dv_rec(r).or_bits(bits)
}
pub fn sift_dv_rows(r: &CSiftDvRec, rows: &mut [u32]) -> Result<(), SiftError> {
    let expanded = to_rs_dv_rec(r).rows()?;
    let dst = rows
        .get_mut(..expanded.len())
        .ok_or_else(|| SiftError::invariant("deletion record row buffer shorter than decoded rows"))?;
    dst.copy_from_slice(&expanded);
    Ok(())
}
