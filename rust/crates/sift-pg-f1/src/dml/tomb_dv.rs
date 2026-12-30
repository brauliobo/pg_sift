use crate::c::sift_host_free;
use crate::dml::common::host_alloc_in;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
pub use sift_abi::ffi::CSiftTomb;
use sift_f1_store::tomb::{
    SIFT_DV_BITMAP, SIFT_DV_DATA_MAX, SIFT_DV_SLOT_BYTES, SiftDvDesc as RsDvDesc,
    SiftDvRec as RsDvRec, SiftTomb as RsTomb, dv_count_slots, dv_decode, dv_encode, dv_rekey_slots,
    dv_slots_of,
};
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
const _: () = assert!(offset_of!(CSiftDvRec, desc) == 16);
const _: () = assert!(offset_of!(CSiftDvRec, bitmap) == 32);
const _: () = assert!(offset_of!(CSiftDvRec, data) == 33);
#[inline]
fn to_rs_tomb(c: CSiftTomb) -> RsTomb {
    RsTomb {
        key: c.key,
        xid: c.xid,
        cid: c.cid,
        succ: c.succ,
        kind: c.kind,
        flags: c.flags,
        seq: c.seq,
    }
}
#[inline]
fn from_rs_tomb(r: RsTomb) -> CSiftTomb {
    CSiftTomb {
        key: r.key,
        xid: r.xid,
        cid: r.cid,
        succ: r.succ,
        kind: r.kind,
        flags: r.flags,
        seq: r.seq,
    }
}
#[inline]
fn to_rs_dv_rec(c: &CSiftDvRec) -> RsDvRec {
    let bytes = if c.bitmap {
        (c.desc.span as usize).div_ceil(8)
    } else {
        (c.desc.count as usize).saturating_mul(2)
    }
    .min(SIFT_DV_DATA_MAX);
    RsDvRec {
        generation: c.generation,
        xid: c.xid,
        cid: c.cid,
        desc: RsDvDesc {
            part: c.desc.part,
            row_lo: c.desc.row_lo,
            count: c.desc.count,
            span: c.desc.span,
        },
        bitmap: c.bitmap,
        data: c.data[..bytes].to_vec(),
    }
}
pub fn sift_dv_count(rows: &[u32], n: u32) -> u32 {
    if n == 0 || rows.is_empty() {
        return 0;
    }
    let slice = rows;
    dv_count_slots(slice) as u32
}
#[derive(Debug)]
pub struct SiftDvEncodeArgs<'a0, 'a1, 'a2> {
    pub out: *mut *mut CSiftTomb,
    pub nout: &'a0 mut u32,
    pub cap: &'a1 mut u32,
    pub cxt: *mut HostMemCtx,
    pub generation: u64,
    pub part: u32,
    pub xid: u32,
    pub cid: u32,
    pub rows: &'a2 [u32],
    pub n: u32,
}
pub unsafe fn sift_dv_encode(
    SiftDvEncodeArgs {
        out,
        nout,
        cap,
        cxt,
        generation,
        part,
        xid,
        cid,
        rows,
        n,
    }: SiftDvEncodeArgs<'_, '_, '_>,
) -> u32 {
    unsafe {
        if n == 0 || rows.is_empty() || out.is_null() {
            return 0;
        }
        let row_slice = rows;
        let Ok(encoded) = dv_encode(generation, part, xid, cid, row_slice) else {
            return 0;
        };
        let added = encoded.len();
        if added == 0 {
            return 0;
        }
        let (cur_n, cur_cap) = ((*nout) as usize, (*cap) as usize);
        let (need, mut buf) = (cur_n + added, *out);
        if need > cur_cap {
            let new_cap = cur_cap.saturating_mul(2).max(64).max(need);
            let new_bytes = new_cap * size_of::<CSiftTomb>();
            let new_ptr = host_alloc_in(cxt, new_bytes, false).cast::<CSiftTomb>();
            if new_ptr.is_null() {
                return 0;
            }
            if !buf.is_null() && cur_n > 0 {
                sift_pg_base::guard::copy_opt(buf, new_ptr, cur_n);
                sift_host_free(buf);
            } else if !buf.is_null() {
                sift_host_free(buf);
            }
            buf = new_ptr;
            *out = buf;
            *cap = new_cap as u32;
        }
        for (i, tomb) in encoded.into_iter().enumerate() {
            ptr::write(buf.add(cur_n + i), from_rs_tomb(tomb));
        }
        *nout = need as u32;
        added as u32
    }
}
pub unsafe extern "C" fn sift_dv_slots_of(e: *const CSiftTomb, avail: u32) -> u32 {
    unsafe {
        if avail < 2 || e.is_null() {
            return 0;
        }
        let inspect = (avail as usize).min(2);
        let head = crate::guard::opt_slice(e, inspect);
        let pair = [to_rs_tomb(head[0]), to_rs_tomb(head[1])];
        if pair[0].kind != sift_f1_store::tomb::SiftTombKind::Dvec as u16
            || pair[1].kind != sift_f1_store::tomb::SiftTombKind::DvecBody as u16
        {
            return 0;
        }
        let desc = RsDvDesc::from_bytes(&pair[1].body_payload());
        let bitmap = (pair[0].flags & SIFT_DV_BITMAP) != 0;
        let bytes = if bitmap {
            u64::from(desc.span).div_ceil(8)
        } else {
            u64::from(desc.count) * 2
        };
        if desc.count == 0 || desc.span == 0 || bytes > SIFT_DV_DATA_MAX as u64 {
            return 0;
        }
        let total = 2 + (bytes as usize).div_ceil(SIFT_DV_SLOT_BYTES);
        if total <= avail as usize {
            let full = crate::guard::opt_slice(e, total);
            let rs_full: Vec<RsTomb> = full.iter().copied().map(to_rs_tomb).collect();
            dv_slots_of(&rs_full).unwrap_or(0) as u32
        } else {
            0
        }
    }
}
pub unsafe fn sift_dv_rekey_slots(slots: *mut CSiftTomb, n: u32, generation: u64, part: u32) {
    if n < 2 || slots.is_null() {
        return;
    }
    let raw = unsafe { crate::guard::opt_slice_mut(slots, n as usize) };
    let mut rs: Vec<RsTomb> = raw.iter().copied().map(to_rs_tomb).collect();
    if dv_rekey_slots(&mut rs, generation, part).is_ok() {
        for (dst, src) in raw.iter_mut().zip(rs) {
            *dst = from_rs_tomb(src);
        }
    }
}
pub unsafe fn sift_dv_head_rows(e: *const CSiftTomb) -> u32 {
    if e.is_null() {
        return 0;
    }
    let desc_slot = to_rs_tomb(unsafe { *e.add(1) });
    RsDvDesc::from_bytes(&desc_slot.body_payload()).count
}
pub unsafe extern "C" fn sift_dv_decode(e: *const CSiftTomb, nslots: u32, r: *mut CSiftDvRec) {
    unsafe {
        if nslots < 2 || e.is_null() || r.is_null() {
            return;
        }
        let raw = crate::guard::opt_slice(e, nslots as usize);
        let rs: Vec<RsTomb> = raw.iter().copied().map(to_rs_tomb).collect();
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
            out.desc = CSiftDvDesc {
                part: desc.part,
                row_lo: desc.row_lo,
                count: desc.count,
                span: desc.span,
            };
            for (idx, s) in rs[2..].iter().enumerate() {
                let off = idx * SIFT_DV_SLOT_BYTES;
                if off + SIFT_DV_SLOT_BYTES <= SIFT_DV_DATA_MAX {
                    out.data[off..off + SIFT_DV_SLOT_BYTES].copy_from_slice(&s.body_payload());
                }
            }
        }
    }
}
pub unsafe fn sift_dv_or_bits(r: *const CSiftDvRec, bits: *mut u64) {
    unsafe {
        if r.is_null() || bits.is_null() {
            return;
        }
        let rec = to_rs_dv_rec(&*r);
        let max_row = rec
            .desc
            .row_lo
            .saturating_add(rec.desc.span)
            .saturating_add(1) as usize;
        let nwords = max_row.div_ceil(64).max(1);
        let dst = crate::guard::opt_slice_mut(bits, nwords);
        let _ = rec.or_bits(dst);
    }
}
pub unsafe fn sift_dv_rows(r: *const CSiftDvRec, rows: *mut u32) {
    unsafe {
        if r.is_null() || rows.is_null() {
            return;
        }
        let rec = to_rs_dv_rec(&*r);
        if let Ok(expanded) = rec.rows() {
            let dst = crate::guard::opt_slice_mut(rows, expanded.len());
            dst.copy_from_slice(&expanded);
        }
    }
}
