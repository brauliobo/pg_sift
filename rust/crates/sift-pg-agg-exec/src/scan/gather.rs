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
        let gathered = out
            .as_mut()
            .ok_or_else(|| sift_host::SiftError::invariant("invalid gather batch"))
            .and_then(|out| gather_rows(out_valid, out_data.cast(), src, idx, n).map(|v| *out = v));
        if let Err(e) = gathered {
            crate::common::pg_run_void(|| Err(e));
        }
    }
}
pub unsafe fn gather_rows(
    valid: *mut u64,
    data: *mut u8,
    src: *const CSiftVec,
    idx: *const u32,
    n: u32,
) -> Result<CSiftVec, sift_host::SiftError> {
    unsafe {
        if valid.is_null() || src.is_null() || n as usize > sift_vec::VEC_LEN {
            return Err(sift_host::SiftError::invariant("invalid gather batch"));
        }
        let s = &*src;
        let w = sift_gather_width(s.ty());
        let n_usize = n as usize;
        let v = CSiftVec::from_parts(CSiftVecParts {
            data: data.cast(),
            valid,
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
        })?;
        let valid_out = crate::guard::opt_slice_mut(valid, VEC_WORDS);
        valid_out[n_usize.div_ceil(64)..].fill(0);
        if n_usize > 0 && !idx.is_null() && !data.is_null() {
            let indices = crate::guard::opt_slice(idx, n_usize);
            macro_rules! gather_width {
                ($width:literal) => {{
                    let from = s.data_mut_ptr().cast::<[u8; $width]>();
                    let dst = crate::guard::opt_slice_mut(data.cast::<[u8; $width]>(), n_usize);
                    gather(indices, dst, valid_out, |r| {
                        let ok = r != SIFT_GATHER_NONE && s.valid_at(r as usize);
                        let lane = if ok && !from.is_null() { *from.add(r as usize) } else { [0; $width] };
                        (ok, lane)
                    });
                }};
            }
            match w {
                1 => gather_width!(1),
                4 => gather_width!(4),
                8 => gather_width!(8),
                16 => gather_width!(16),
                _ => gather_width!(32),
            }
        } else {
            valid_out[..n_usize.div_ceil(64)].fill(0);
        }
        Ok(v)
    }
}
fn gather<const W: usize>(
    indices: &[u32],
    dst: &mut [[u8; W]],
    valid: &mut [u64],
    read: impl Fn(u32) -> (bool, [u8; W]),
) {
    for ((word, rows), lanes) in valid.iter_mut().zip(indices.chunks(64)).zip(dst.chunks_mut(64)) {
        let mut bits = 0;
        for (i, (&r, lane)) in rows.iter().zip(lanes).enumerate() {
            let (ok, value) = read(r);
            *lane = value;
            bits |= u64::from(ok) << i;
        }
        *word = bits;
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
        if s.nan_ptr().is_null() || out_nan.is_null() {
            o.clear_nan();
            return;
        }
        let n_usize = n as usize;
        let next = match CSiftVec::from_parts(CSiftVecParts { nan: out_nan, ..o.parts() }) {
            Ok(v) => v,
            Err(e) => return crate::common::pg_run_void(|| Err(e)),
        };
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
        *o = next;
    }
}
