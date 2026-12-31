use crate::abi::vec::{
    SVEC_BOOL, SVEC_DICT32, SVEC_I32, SVEC_INTERVAL, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::abi::consts::SIFT_GATHER_NONE;
use sift_vec::VEC_WORDS;
pub extern "C" fn sift_gather_width(t: u32) -> usize {
    match t {
        SVEC_BOOL => 1,
        SVEC_I32 | SVEC_DICT32 => 4,
        SVEC_NUM128 | SVEC_UUID | SVEC_INTERVAL | SVEC_STRVIEW => 16,
        SVEC_NUM256 => 32,
        _ => 8,
    }
}
pub unsafe extern "C" fn sift_vec_gather(
    out: *mut CSiftVec,
    out_valid: *mut u64,
    out_data: *mut c_void,
    src: *const CSiftVec,
    idx: *const u32,
    n: u32,
) {
    unsafe {
        if out.is_null() || out_valid.is_null() || src.is_null() {
            return;
        }
        let s = &*src;
        let w = sift_gather_width(s.ty());
        let n_usize = n as usize;
        let valid_out = crate::guard::opt_slice_mut(out_valid, VEC_WORDS);
        valid_out[n_usize.div_ceil(64)..].fill(0);
        if n_usize > 0 && !idx.is_null() && !out_data.is_null() {
            {
                let indices = crate::guard::opt_slice(idx, n_usize);
                match w {
                    1 => gather::<1>(s, indices, out_data.cast(), valid_out),
                    4 => gather::<4>(s, indices, out_data.cast(), valid_out),
                    8 => gather::<8>(s, indices, out_data.cast(), valid_out),
                    16 => gather::<16>(s, indices, out_data.cast(), valid_out),
                    _ => gather::<32>(s, indices, out_data.cast(), valid_out),
                }
            }
        } else {
            valid_out[..n_usize.div_ceil(64)].fill(0);
        }
        if let Ok(v) = CSiftVec::from_parts(CSiftVecParts {
            data: out_data.cast(),
            valid: out_valid,
            sel: ptr::null_mut(),
            len: n as u16,
            all_valid: false,
            dense: true,
            r#type: s.ty(),
            scale: s.scale,
            dict: s.dict_ptr(),
            nan: ptr::null(),
            typid: s.typid,
            typlen: s.typlen,
            typbyval: s.typbyval,
        }) {
            *out = v;
        }
    }
}
unsafe fn gather<const W: usize>(s: &CSiftVec, indices: &[u32], dst: *mut u8, valid: &mut [u64]) {
    let from = s.data_mut_ptr().cast::<[u8; W]>();
    let mut dst = dst.cast::<[u8; W]>();
    for (word, rows) in valid.iter_mut().zip(indices.chunks(64)) {
        let mut bits = 0;
        for (i, &r) in rows.iter().enumerate() {
            unsafe {
                let ok = r != SIFT_GATHER_NONE && s.valid_at(r as usize);
                let lane = dst.add(i);
                if ok && !from.is_null() {
                    sift_pg_base::guard::copy_opt(from.add(r as usize), lane, 1);
                } else {
                    lane.write([0; W]);
                }
                bits |= u64::from(ok) << i;
            }
        }
        *word = bits;
        dst = unsafe { dst.add(rows.len()) };
    }
}
pub unsafe fn sift_vec_gather_nan(
    out: *mut CSiftVec,
    out_nan: *mut u64,
    src: *const CSiftVec,
    idx: *const u32,
    n: u32,
) {
    unsafe {
        if out.is_null() || src.is_null() {
            return;
        }
        let (s, o) = (&*src, &mut *out);
        o.clear_nan();
        if s.nan_ptr().is_null() || out_nan.is_null() {
            return;
        }
        let n_usize = n as usize;
        let nan_out = crate::guard::opt_slice_mut(out_nan, VEC_WORDS);
        nan_out.fill(0);
        if n_usize > 0 && !idx.is_null() {
            let indices = crate::guard::opt_slice(idx, n_usize);
            for (i, &src_r) in indices.iter().enumerate() {
                if src_r != SIFT_GATHER_NONE {
                    let r = src_r as usize;
                    let bit = ((*s.nan_ptr().add(r >> 6)) >> (r & 63)) & 1;
                    nan_out[i >> 6] |= bit << (i & 63);
                }
            }
        }
        if let Ok(next) = CSiftVec::from_parts(CSiftVecParts { nan: out_nan, ..o.parts() }) {
            *o = next;
        }
    }
}
