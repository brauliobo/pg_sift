use crate::abi::bridges::sift_rs_win_spill_cmp_fixed;
use crate::common::opt_slice;
use core::ffi::{c_int, c_void};
use sift_agg_exec::win::spill_codec::{
    SpillKeyKind, WinSpillCodec, spill_key_kind, spill_value_op, spill_value_type,
};
pub fn sift_rs_win_spill_key_kind(vec_type: u32) -> u8 {
    spill_key_kind(vec_type) as u8
}
pub fn sift_rs_win_spill_value_type(kind: u8, datum_ktype: u32) -> u32 {
    spill_value_type(kind_from_u8(kind), datum_ktype)
}
pub fn sift_rs_win_spill_value_op(kind: u8, desc: bool, klt: u32, kgt: u32) -> u32 {
    spill_value_op(kind_from_u8(kind), desc, klt, kgt)
}
#[inline]
const fn kind_from_u8(k: u8) -> SpillKeyKind {
    match k {
        0 => SpillKeyKind::Int8,
        1 => SpillKeyKind::Float8,
        2 => SpillKeyKind::Text,
        3 => SpillKeyKind::Numeric,
        4 => SpillKeyKind::Datum,
        _ => SpillKeyKind::Bytea,
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_win_spill_codec_new(
    ncols: c_int,
    types: *const u32,
    esz: *const usize,
    typbyval: *const bool,
    n_ord: c_int,
    ord_slots: *const c_int,
    ord_desc: *const bool,
    ord_nulls_first: *const bool,
    can_raw_keys: bool,
    raw_keys_out: *mut bool,
) -> *mut WinSpillCodec {
    unsafe {
        let nc = ncols.max(0) as usize;
        let no = n_ord.max(0) as usize;
        let codec = {
            let slots_u: Vec<usize> = opt_slice(ord_slots, no)
                .iter()
                .map(|&s| s.max(0) as usize)
                .collect();
            WinSpillCodec::new(
                opt_slice(types, nc),
                opt_slice(esz, nc),
                opt_slice(typbyval, nc),
                &slots_u,
                opt_slice(ord_desc, no),
                opt_slice(ord_nulls_first, no),
                can_raw_keys,
            )
        };
        sift_pg_base::guard::write_opt(raw_keys_out, codec.raw_keys);
        Box::into_raw(Box::new(codec))
    }
}
pub unsafe extern "C" fn sift_rs_win_spill_codec_drop(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<WinSpillCodec>()) });
    }
}
pub unsafe fn sift_rs_win_spill_codec_cmp(
    codec: &WinSpillCodec,
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
) -> c_int {
    unsafe {
        sift_rs_win_spill_cmp_fixed(
            a,
            alen,
            ak0,
            b,
            blen,
            bk0,
            codec.ord.len() as c_int,
            codec.ord_is_float.as_ptr(),
            codec.ord_desc.as_ptr(),
        )
    }
}
