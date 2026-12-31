use crate::c::sift_host_free;
use crate::dml::common::host_alloc_in;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
pub use sift_abi::ffi::CSiftTomb;
use sift_f1_store::tomb::{
    SIFT_DV_BITMAP, SIFT_DV_DATA_MAX, SIFT_DV_SLOT_BYTES, SiftDvDesc as RsDvDesc, SiftDvRec as RsDvRec,
    SiftTomb as RsTomb, dv_count_slots, dv_decode, dv_encode, dv_rekey_slots, dv_slots_of,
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
    out: &'a mut *mut CSiftTomb,
    nout: &'a mut u32,
    cap: &'a mut u32,
    cxt: Option<&'a HostMemCtx>,
}
impl<'a> DeletionSlots<'a> {
    /// # Safety
    /// The output is empty or exclusively owns a host allocation of `cap` slots,
    /// with its first `nout` slots initialized. Its context must remain live.
    pub unsafe fn borrow(
        out: &'a mut *mut CSiftTomb,
        nout: &'a mut u32,
        cap: &'a mut u32,
        cxt: Option<&'a HostMemCtx>,
    ) -> Self {
        Self { out, nout, cap, cxt }
    }
    pub fn encode(self, generation: u64, part: u32, xid: u32, cid: u32, rows: &[u32]) -> Result<u32, SiftError> {
        let Self { out, nout, cap, cxt } = self;
        if rows.is_empty() {
            return Ok(0);
        }
        let encoded = dv_encode(generation, part, xid, cid, rows)?;
        let added = encoded.len();
        if added == 0 {
            return Ok(0);
        }
        let (cur_n, cur_cap) = ((*nout) as usize, (*cap) as usize);
        let need = cur_n
            .checked_add(added)
            .filter(|n| u32::try_from(*n).is_ok())
            .ok_or_else(|| SiftError::oom("sift: too many deletion records", ""))?;
        let mut buf = *out;
        if need > cur_cap {
            let new_cap = cur_cap.saturating_mul(2).max(64).max(need).min(u32::MAX as usize);
            let new_bytes = new_cap * size_of::<CSiftTomb>();
            let new_ptr = host_alloc_in(cxt, new_bytes, false).cast::<CSiftTomb>();
            if new_ptr.is_null() {
                return Err(SiftError::oom("sift: no memory for deletion records", ""));
            }
            if !buf.is_null() {
                // SAFETY: the old buffer has cur_n initialized slots and is exclusively owned.
                unsafe {
                    sift_pg_base::guard::copy_opt(buf, new_ptr, cur_n);
                    sift_host_free(buf);
                }
            }
            buf = new_ptr;
            *out = buf;
            *cap = new_cap as u32;
        }
        for (i, tomb) in encoded.into_iter().enumerate() {
            // SAFETY: the reserved tail has one slot per encoded record.
            unsafe { ptr::write(buf.add(cur_n + i), from_rs_tomb(tomb)) };
        }
        *nout = need as u32;
        Ok(added as u32)
    }
}
pub unsafe extern "C" fn sift_dv_slots_of(e: *const CSiftTomb, avail: u32) -> u32 {
    unsafe {
        if avail < 2 || e.is_null() {
            return 0;
        }
        let inspect = (avail as usize).min(2);
        let head = crate::guard::opt_slice(e, inspect);
        let pair = [RsTomb::from(head[0]), RsTomb::from(head[1])];
        if pair[0].kind != sift_f1_store::tomb::SiftTombKind::Dvec as u16
            || pair[1].kind != sift_f1_store::tomb::SiftTombKind::DvecBody as u16
        {
            return 0;
        }
        let desc = RsDvDesc::from_bytes(&pair[1].body_payload());
        let bitmap = (pair[0].flags & SIFT_DV_BITMAP) != 0;
        let bytes = if bitmap { u64::from(desc.span).div_ceil(8) } else { u64::from(desc.count) * 2 };
        if desc.count == 0 || desc.span == 0 || bytes > SIFT_DV_DATA_MAX as u64 {
            return 0;
        }
        let total = 2 + (bytes as usize).div_ceil(SIFT_DV_SLOT_BYTES);
        if total <= avail as usize {
            let full = crate::guard::opt_slice(e, total);
            let rs_full: Vec<RsTomb> = full.iter().copied().map(RsTomb::from).collect();
            dv_slots_of(&rs_full).unwrap_or(0) as u32
        } else {
            0
        }
    }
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
    unsafe {
        if nslots < 2 || e.is_null() || r.is_null() {
            return;
        }
        let raw = crate::guard::opt_slice(e, nslots as usize);
        let rs: Vec<RsTomb> = raw.iter().copied().map(RsTomb::from).collect();
        let out = &mut *r;
        if let Ok(dec) = dv_decode(&rs) {
            out.generation = dec.generation;
            out.xid = dec.xid;
            out.cid = dec.cid;
            out.desc = CSiftDvDesc {
                part: dec.desc.part,
                row_lo: dec.desc.row_lo,
                count: dec.desc.count,
                span: dec.desc.span,
            };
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
