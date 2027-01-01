use crate::cube::abi::Section;
use crate::cube::abi::SiftScopeMetaC;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    EmSlotHdrC, SIFT_EM_DM_WIDE_LEN, SIFT_EM_DM_WIRE_BYTES, SIFT_SCOPE_MEAS_CAP, SIFT_SCOPE_NO_MONTH,
    SiftEmDayMaskHdrC, SiftEmDayMasksC, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeEntityMonthEntryC,
    sift_f2a_em_presence_done,
};
use crate::f2::cube::cube::scope_month_of;
use crate::f2::cube::dayblock::{
    sift_day_time_ok, sift_scope_day_of, sift_scope_day_start, sift_scope_month_end, sift_scope_month_start,
};
use crate::f2::cube::ent_month_read::{cursor::cube_offset, em_seek};
use crate::f2::cube::extrema::{mm_and, mm_andnot, mm_any, mm_or, mm_popcount, mm_set};
use crate::f2::cube::wire::put_pod;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_f2_wire::meas_mask::SIFT_SCOPE_MEAS_WORDS;
#[inline]
fn mm_next(m: &mut SiftMeasMaskC) -> Option<u32> {
    let mut w = m.to_wire();
    let r = w.next_bit();
    *m = SiftMeasMaskC::from_wire(w);
    r
}
pub fn sift_rs_f2a_em_dm_encode(
    dmr: &SiftEmDayMasksC,
    nmeas: u32,
    out: &mut dyn ScopeOut,
) -> Result<u8, sift_host::SiftError> {
    if !dmr.valid || dmr.day_mask == 0 {
        return Ok(0);
    }
    let lim = nmeas.min(SIFT_SCOPE_MEAS_CAP);
    let mut full = SiftMeasMaskC::default();
    let mut part = SiftMeasMaskC::default();
    let skip = dmr.skip_mask;
    for m in 0..lim {
        let mm = dmr.meas_day_mask[m as usize] & dmr.day_mask;
        if mm == 0 {
            continue;
        }
        if mm == dmr.day_mask {
            mm_set(&mut full, m);
        } else {
            mm_set(&mut part, m);
        }
    }
    let has_hi = full.to_wire().has_high32() || part.to_wire().has_high32() || skip.to_wire().has_high32();
    let mut buf = Vec::with_capacity(64);
    let ret_len = if !has_hi {
        let hdr = SiftEmDayMaskHdrC {
            day_mask: dmr.day_mask,
            full_meas_mask: full.to_wire().low32(),
            part_meas_mask: part.to_wire().low32(),
            skip_mask: skip.to_wire().low32(),
        };
        put_pod(&mut buf, &hdr);
        let mut pm = hdr.part_meas_mask;
        while pm != 0 {
            let m = pm.trailing_zeros() as usize;
            let v = dmr.meas_day_mask[m] & dmr.day_mask;
            buf.extend_from_slice(&v.to_ne_bytes());
            pm &= pm - 1;
        }
        buf.len() as u8
    } else {
        let nwords = SIFT_SCOPE_MEAS_WORDS as u16;
        let total_len = (size_of::<u16>()
            + size_of::<u32>()
            + size_of::<u16>()
            + 3 * size_of::<[u64; SIFT_SCOPE_MEAS_WORDS]>()
            + (mm_popcount(part) as usize) * size_of::<u32>()) as u16;
        buf.extend_from_slice(&total_len.to_ne_bytes());
        buf.extend_from_slice(&dmr.day_mask.to_ne_bytes());
        buf.extend_from_slice(&nwords.to_ne_bytes());
        put_pod(&mut buf, &full.w);
        put_pod(&mut buf, &part.w);
        put_pod(&mut buf, &skip.w);
        let mut pm = part;
        while let Some(m) = mm_next(&mut pm) {
            let v = dmr.meas_day_mask[m as usize] & dmr.day_mask;
            buf.extend_from_slice(&v.to_ne_bytes());
        }
        SIFT_EM_DM_WIDE_LEN
    };
    out.append(&buf)?;
    Ok(ret_len)
}
pub(crate) unsafe fn em_dm_wire_len_inner(
    sec: Section<'_>,
    off: u64,
    entry_dmlen: u8,
    len_out: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    let slen = sec.len();
    if entry_dmlen < SIFT_EM_DM_WIDE_LEN {
        *len_out = u32::from(entry_dmlen);
        return Ok(entry_dmlen == 0 || (off <= slen && u64::from(entry_dmlen) <= slen - off));
    }
    if off > slen || 2 > slen - off {
        return Ok(false);
    }
    let mut wlen = 0u16;
    sec.read(off).map(|v| wlen = v)?;
    let min_hdr = (size_of::<u16>() + size_of::<u32>() + size_of::<u16>()) as u16;
    if wlen < min_hdr || usize::from(wlen) > SIFT_EM_DM_WIRE_BYTES || u64::from(wlen) > slen - off {
        return Ok(false);
    }
    *len_out = u32::from(wlen);
    Ok(true)
}
pub unsafe fn sift_em_dm_decode(sl: &[u8], wide: bool, out: &mut SiftEmDayMasksC) -> bool {
    unsafe {
        {
            *out = sift_pg_base::zero::FromZeros::new_zeroed()
        };
        let or = &mut *out;

        if !wide {
            let hdr_sz = size_of::<SiftEmDayMaskHdrC>();
            if sl.len() < hdr_sz {
                return false;
            }
            let mut hdr = SiftEmDayMaskHdrC::default();
            {
                sift_pg_base::guard::copy_opt(sl.as_ptr(), ptr::from_mut(&mut hdr).cast::<u8>(), hdr_sz);
            }
            let npart = hdr.part_meas_mask.count_ones() as usize;
            if sl.len() != hdr_sz + npart * size_of::<u32>() {
                return false;
            }
            or.valid = true;
            or.day_mask = hdr.day_mask;
            or.skip_mask = SiftMeasMaskC { w: [u64::from(hdr.skip_mask), 0] };
            let mut fm = hdr.full_meas_mask;
            while fm != 0 {
                or.meas_day_mask[fm.trailing_zeros() as usize] = hdr.day_mask;
                fm &= fm - 1;
            }
            let mut pos = hdr_sz;
            let mut pm = hdr.part_meas_mask;
            while pm != 0 {
                let v = u32::from_ne_bytes([sl[pos], sl[pos + 1], sl[pos + 2], sl[pos + 3]]);
                pos += 4;
                or.meas_day_mask[pm.trailing_zeros() as usize] = v;
                pm &= pm - 1;
            }
            return true;
        }
        if sl.len() < 8 {
            return false;
        }
        let total_len = u16::from_ne_bytes([sl[0], sl[1]]);
        let day_mask = u32::from_ne_bytes([sl[2], sl[3], sl[4], sl[5]]);
        let nwords = u16::from_ne_bytes([sl[6], sl[7]]) as usize;
        if usize::from(total_len) != sl.len() || nwords == 0 || nwords > SIFT_SCOPE_MEAS_WORDS {
            return false;
        }
        let hdr_sz = 8 + 3 * nwords * size_of::<u64>();
        if sl.len() < hdr_sz {
            return false;
        }
        let mut full = SiftMeasMaskC::default();
        let mut part = SiftMeasMaskC::default();
        let mut skip = SiftMeasMaskC::default();
        let mut pos = 8usize;
        for mask in [&mut full, &mut part, &mut skip] {
            for w in &mut mask.w[..nwords] {
                *w = u64::from_ne_bytes(sl[pos..pos + 8].try_into().unwrap_or([0; 8]));
                pos += 8;
            }
        }
        if sl.len() != hdr_sz + (mm_popcount(part) as usize) * size_of::<u32>() {
            return false;
        }
        or.valid = true;
        or.day_mask = day_mask;
        or.skip_mask = skip;
        while let Some(m) = mm_next(&mut full) {
            or.meas_day_mask[m as usize] = day_mask;
        }
        while let Some(m) = mm_next(&mut part) {
            let v = u32::from_ne_bytes([sl[pos], sl[pos + 1], sl[pos + 2], sl[pos + 3]]);
            pos += 4;
            or.meas_day_mask[m as usize] = v;
        }
        true
    }
}
pub fn sift_em_dm_merge(dr: &mut SiftEmDayMasksC, sr: &SiftEmDayMasksC) {
    dr.valid &= sr.valid;
    if !dr.valid {
        return;
    }
    dr.day_mask |= sr.day_mask;
    dr.skip_mask = mm_or(dr.skip_mask, sr.skip_mask);
    for (d, s) in dr.meas_day_mask.iter_mut().zip(&sr.meas_day_mask) {
        *d |= *s;
    }
}
#[inline]
fn em_dm_day_bit(h: &mut EmSlotHdrC, day: i32) -> Option<u32> {
    let d = day - sift_scope_day_of(sift_scope_month_start(h.k.month_id));
    if !(0..31).contains(&d) {
        h.set_day_unknown(true);
        return None;
    }
    let bit = 1u32 << (d as u32);
    h.day_mask |= bit;
    Some(bit)
}
pub fn sift_em_dm_add_row(h: &mut EmSlotHdrC, dm: &mut [u32], valid: &[bool], ts: i64) {
    if h.k.month_id == SIFT_SCOPE_NO_MONTH || !sift_day_time_ok(ts) {
        h.set_day_unknown(true);
        return;
    }
    if let Some(bit) = em_dm_day_bit(h, sift_scope_day_of(ts)) {
        for (mask, &ok) in dm.iter_mut().zip(valid) {
            if ok {
                *mask |= bit;
            }
        }
    }
}
pub unsafe fn sift_em_dm_add_cube(h: &mut EmSlotHdrC, dm: &mut [u32], src: &SiftScopeCubeAccC) {
    if h.k.month_id == SIFT_SCOPE_NO_MONTH
        || !src.has_time
        || !sift_day_time_ok(src.time_min)
        || !sift_day_time_ok(src.time_max)
        || sift_scope_day_of(src.time_min) != sift_scope_day_of(src.time_max)
    {
        h.set_day_unknown(true);
        return;
    }
    if let Some(bit) = em_dm_day_bit(h, sift_scope_day_of(src.time_min)) {
        let leaves = unsafe { sift_pg_base::guard::opt_slice(src.leaf, dm.len()) };
        for (mask, leaf) in dm.iter_mut().zip(leaves) {
            if src.row_count > leaf.nnull {
                *mask |= bit;
            }
        }
    }
}
pub fn sift_em_dm_merge_slot(dst: &mut EmSlotHdrC, ddm: &mut [u32], src: &EmSlotHdrC, sdm: &[u32]) {
    dst.day_mask |= src.day_mask;
    if src.day_unknown() {
        dst.set_day_unknown(true);
    }
    for (d, s) in ddm.iter_mut().zip(sdm) {
        *d |= *s;
    }
}
pub fn sift_em_dm_from_slot(h: &EmSlotHdrC, dm: &[u32], out: &mut SiftEmDayMasksC) {
    *out = sift_pg_base::zero::FromZeros::new_zeroed();
    if h.day_unknown() || h.day_mask == 0 || h.k.month_id == SIFT_SCOPE_NO_MONTH {
        return;
    }
    out.valid = true;
    out.day_mask = h.day_mask;
    out.skip_mask = h.skip_mask;
    out.meas_day_mask[..dm.len()].copy_from_slice(dm);
}
pub unsafe fn sift_rs_f2a_scope_entity_month_day_presence(
    m: *const c_void,
    entity_id: i64,
    day_lo: i32,
    day_hi: i32,
    include_live: bool,
    include_excl: bool,
    meas_mask: SiftMeasMaskC,
    grp_masks: *const SiftMeasMaskC,
    ngrps: i32,
    any_row_out: &mut bool,
    present_mask_out: *mut SiftMeasMaskC,
    skip_mask_out: *mut SiftMeasMaskC,
    unknown_out: *mut bool,
    ret_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        {
            *any_row_out = false;
            *present_mask_out = SiftMeasMaskC::default();
            *skip_mask_out = SiftMeasMaskC::default();
            *unknown_out = false;
            *ret_out = false;
        }
        let m = &*m.cast::<SiftScopeMetaC>();
        let em_sec = m.entity_month.get();
        let Some((hdr, at)) = em_seek(m, entity_id)? else {
            return Ok(());
        };
        let mo_lo = scope_month_of(sift_scope_day_start(day_lo));
        let mo_hi = scope_month_of(sift_scope_day_start(day_hi));
        let mut present = SiftMeasMaskC::default();
        let mut skip = SiftMeasMaskC::default();
        let mut any_row = false;
        let ent_sz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
        for at in at..hdr.nentries {
            let e: SiftScopeEntityMonthEntryC = (em_sec.read(hdr.entries_off + u64::from(at) * ent_sz))?;
            if e.entity_id != entity_id {
                break;
            }
            if (e.is_excl == 0 && !include_live) || (e.is_excl != 0 && !include_excl) {
                continue;
            }
            if e.month_id < mo_lo || e.month_id > mo_hi {
                continue;
            }
            let mo_d0 = sift_scope_day_of(sift_scope_month_start(e.month_id));
            let mo_d1 = sift_scope_day_of(sift_scope_month_end(e.month_id) - 1);
            let w0 = day_lo.max(mo_d0);
            let w1 = day_hi.min(mo_d1);
            if w0 > w1 {
                continue;
            }
            let want_bits = (2u32 << ((w1 - mo_d0) as u32)).wrapping_sub(1u32 << ((w0 - mo_d0) as u32));
            if e.day_mask_len > 0 {
                let mut dmbuf = [0u8; SIFT_EM_DM_WIRE_BYTES];
                let mut dm_bytes = 0u32;
                let dm_off = cube_offset(&hdr, &e)? + u64::from(e.cube_len);
                let fit = (em_dm_wire_len_inner(em_sec, dm_off, e.day_mask_len, &mut dm_bytes))?;
                if !fit || dm_bytes as usize > dmbuf.len() || u64::from(dm_bytes) > hdr.fences_off - dm_off {
                    return Err(sift_host::SiftError::corrupt_index("damaged entity-month day mask"));
                }
                { em_sec.read_slice(dm_off, &mut dmbuf[..dm_bytes as usize]) }?;
                let mut dm: SiftEmDayMasksC = sift_pg_base::zero::FromZeros::new_zeroed();
                if !{ sift_em_dm_decode(&dmbuf[..dm_bytes as usize], e.day_mask_len == SIFT_EM_DM_WIDE_LEN, &mut dm) } {
                    {
                        *unknown_out = true
                    };
                    return Ok(());
                }
                if (dm.day_mask & want_bits) != 0 {
                    let mut rem = mm_andnot(meas_mask, present);
                    any_row = true;
                    skip = mm_or(skip, mm_and(dm.skip_mask, meas_mask));
                    while let Some(att) = mm_next(&mut rem) {
                        if (dm.meas_day_mask[att as usize] & want_bits) != 0 {
                            mm_set(&mut present, att);
                        }
                    }
                }
            } else if w0 == mo_d0 && w1 == mo_d1 {
                {
                    crate::f2::cube::ent_month_read::cursor::sift_rs_f2a_em_read_cube_presence(
                        &*ptr::from_ref(m).cast(),
                        &hdr,
                        &e,
                        meas_mask,
                        true,
                        &mut any_row,
                        &mut present,
                        &mut skip,
                    )
                }?;
            } else {
                {
                    *unknown_out = true
                };
                return Ok(());
            }
            if mm_any(mm_and(skip, meas_mask)) {
                break;
            }
            if any_row {
                let done = !mm_any(meas_mask) || { sift_f2a_em_presence_done(present, meas_mask, grp_masks, ngrps) };
                if done {
                    break;
                }
            }
        }
        {
            *any_row_out = any_row;
            *present_mask_out = present;
            *skip_mask_out = skip;
            *ret_out = any_row;
        }
        Ok(())
    }
}
