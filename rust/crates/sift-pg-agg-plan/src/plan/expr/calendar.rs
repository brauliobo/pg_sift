use crate::guard::opt_slice;
use core::ffi::c_int;
use sift_agg_vexpr::cal::{
    VxField, VxUnit, ZoneOff, ZonePiece, vcal_date_to_ts, vcal_date_trunc, vcal_extract_date, vcal_extract_ts,
};
use sift_vec::{BitMask2048, VEC_LEN, vec_word_count};
fn load_mask(chk: Option<&[u64]>) -> BitMask2048 {
    let mut mask = BitMask2048::ZERO;
    if let Some(src) = chk {
        mask.words[..src.len()].copy_from_slice(src);
    }
    mask
}
fn build_zone(from: &[i64], off: &[i64]) -> Option<ZoneOff> {
    if from.is_empty() || off.is_empty() {
        return None;
    }
    Some(ZoneOff::from_pieces(
        from.iter().zip(off).map(|(&from_us, &offset_us)| ZonePiece { from_us, offset_us }).collect(),
    ))
}
fn unit_from_c(u: c_int) -> VxUnit {
    match u {
        0 => VxUnit::Second,
        1 => VxUnit::Minute,
        2 => VxUnit::Hour,
        3 => VxUnit::Day,
        4 => VxUnit::Week,
        5 => VxUnit::Month,
        6 => VxUnit::Quarter,
        _ => VxUnit::Year,
    }
}
fn field_from_c(f: c_int) -> VxField {
    match f {
        0 => VxField::Year,
        1 => VxField::Quarter,
        2 => VxField::Month,
        3 => VxField::Day,
        4 => VxField::Dow,
        5 => VxField::IsoDow,
        6 => VxField::Doy,
        7 => VxField::Hour,
        8 => VxField::Minute,
        _ => VxField::Epoch,
    }
}
pub fn vcal_extract_scale(field: c_int, is_date: bool) -> c_int {
    c_int::from(field_from_c(field).scale(is_date))
}
pub unsafe fn sift_rs_vcal_date_to_ts(
    d: *mut i64,
    a: *const i32,
    n: u16,
    zone_from: *const i64,
    zone_off: *const i64,
    zone_n: c_int,
    chk: *const u64,
) -> c_int {
    unsafe {
        let count = usize::from(n).min(VEC_LEN);
        if count == 0 || d.is_null() || a.is_null() {
            return -1;
        }
        let (src, dst) = (crate::guard::opt_slice(a, count), crate::guard::opt_slice_mut(d, count));
        let mask = load_mask((!chk.is_null()).then(|| opt_slice(chk, vec_word_count(count as u16))));
        let zn = zone_n.max(0) as usize;
        let zone = if zn > 0 && !zone_from.is_null() && !zone_off.is_null() {
            build_zone(opt_slice(zone_from, zn), opt_slice(zone_off, zn))
        } else {
            None
        };
        vcal_date_to_ts(src, count as u16, zone.as_ref(), &mask, dst).map_or(-1, |r| r as c_int)
    }
}
#[derive(Debug)]
pub struct SiftRsVcalDateTruncArgs {
    pub d: *mut i64,
    pub a: *const i64,
    pub n: u16,
    pub unit: c_int,
    pub zone_from: *const i64,
    pub zone_off: *const i64,
    pub zone_n: c_int,
    pub chk: *const u64,
}
pub unsafe fn sift_rs_vcal_date_trunc(
    SiftRsVcalDateTruncArgs { d, a, n, unit, zone_from, zone_off, zone_n, chk }: SiftRsVcalDateTruncArgs,
) -> c_int {
    unsafe {
        let count = usize::from(n).min(VEC_LEN);
        if count == 0 || d.is_null() || a.is_null() {
            return -1;
        }
        let mut input = [0i64; VEC_LEN];
        input[..count].copy_from_slice(crate::guard::opt_slice(a, count));
        let dst = crate::guard::opt_slice_mut(d, count);
        let mask = load_mask((!chk.is_null()).then(|| opt_slice(chk, vec_word_count(count as u16))));
        let zn = zone_n.max(0) as usize;
        let zone = if zn > 0 && !zone_from.is_null() && !zone_off.is_null() {
            build_zone(opt_slice(zone_from, zn), opt_slice(zone_off, zn))
        } else {
            None
        };
        vcal_date_trunc(&input[..count], count as u16, unit_from_c(unit), zone.as_ref(), &mask, dst)
            .map_or(-1, |r| r as c_int)
    }
}
#[derive(Debug)]
pub struct SiftRsVcalExtractArgs {
    pub out: *mut sift_abi::PgNode,
    pub a: *const sift_abi::PgNode,
    pub is_date: bool,
    pub n: u16,
    pub field: c_int,
    pub zone_from: *const i64,
    pub zone_off: *const i64,
    pub zone_n: c_int,
    pub chk: *const u64,
    pub special: *mut u64,
}
pub unsafe fn sift_rs_vcal_extract(
    SiftRsVcalExtractArgs {
        out,
        a,
        is_date,
        n,
        field,
        zone_from,
        zone_off,
        zone_n,
        chk,
        special,
    }: SiftRsVcalExtractArgs,
) {
    unsafe {
        let count = usize::from(n).min(VEC_LEN);
        if count == 0 || out.is_null() || a.is_null() || special.is_null() {
            return;
        }
        let fld = field_from_c(field);
        let nw = vec_word_count(count as u16);
        let res = if is_date {
            let mut in_dt = [0i32; VEC_LEN];
            let src: *const i32 = a.cast();
            in_dt[..count].copy_from_slice(crate::guard::opt_slice(src, count));
            vcal_extract_date(&in_dt[..count], count as u16, fld)
        } else {
            let mut in_ts = [0i64; VEC_LEN];
            let src: *const i64 = a.cast();
            in_ts[..count].copy_from_slice(crate::guard::opt_slice(src, count));
            let mask = load_mask((!chk.is_null()).then(|| opt_slice(chk, nw)));
            let zn = zone_n.max(0) as usize;
            let zone = if zn > 0 && !zone_from.is_null() && !zone_off.is_null() {
                build_zone(opt_slice(zone_from, zn), opt_slice(zone_off, zn))
            } else {
                None
            };
            vcal_extract_ts(&in_ts[..count], count as u16, fld, zone.as_ref(), &mask)
        };
        match res {
            sift_agg_vexpr::cal::ExtractOutput::I64 { vals, null_special } => {
                let out_ptr: *mut i64 = out.cast();
                let dst = sift_pg_base::guard::opt_slice_mut(out_ptr, count);
                dst.copy_from_slice(&vals[..dst.len()]);
                let sp_dst = sift_pg_base::guard::opt_slice_mut(special, nw);
                sp_dst.copy_from_slice(&null_special.words[..sp_dst.len()]);
            }
            sift_agg_vexpr::cal::ExtractOutput::I128 { vals, null_special } => {
                let dst_bytes = sift_pg_base::guard::opt_slice_mut(out.cast::<u8>(), count * 16);
                for (chunk, &v) in dst_bytes.chunks_exact_mut(16).zip(vals.iter()) {
                    chunk.copy_from_slice(&v.to_le_bytes());
                }
                let sp_dst = sift_pg_base::guard::opt_slice_mut(special, nw);
                sp_dst.copy_from_slice(&null_special.words[..sp_dst.len()]);
            }
        }
    }
}
