use crate::abi::vec::{
    SVEC_BOOL, SVEC_DICT32, SVEC_I32, SVEC_INTERVAL, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;
use sift_pg_base::abi::consts::SIFT_GATHER_NONE;
use sift_pg_base::pg::borrow::PgRef;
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
fn source_len(indices: &[u32]) -> usize {
    indices.iter().copied().filter(|&r| r != SIFT_GATHER_NONE).max().map_or(0, |r| r as usize + 1)
}
fn gather<const W: usize>(
    src: Option<&[[u8; W]]>,
    src_valid: Option<&[u64]>,
    indices: &[u32],
    dst: &mut [MaybeUninit<[u8; W]>],
    valid: &mut [MaybeUninit<u64>],
) {
    for ((word, rows), dst_chunk) in valid.iter_mut().zip(indices.chunks(64)).zip(dst.chunks_mut(64)) {
        let mut bits = 0u64;
        for (i, (&r, lane)) in rows.iter().zip(dst_chunk).enumerate() {
            let ok = r != SIFT_GATHER_NONE && src_valid.is_none_or(|vs| ((vs[(r as usize) >> 6] >> (r & 63)) & 1) != 0);
            lane.write(if ok && let Some(from) = src { from[r as usize] } else { [0; W] });
            bits |= u64::from(ok) << i;
        }
        word.write(bits);
    }
}
#[inline]
pub fn gather_len(n: u32) -> Result<usize, sift_host::SiftError> {
    if n as usize <= sift_vec::VEC_LEN {
        Ok(n as usize)
    } else {
        Err(sift_host::SiftError::invariant("invalid gather batch"))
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
    crate::common::pg_run_void(|| unsafe {
        let indices = opt_slice(idx, gather_len(n)?);
        gather_rows(
            out.cast::<MaybeUninit<_>>().as_mut(),
            out_valid.cast::<[_; _]>().as_mut(),
            PgRef::from_raw(out_data.cast()),
            src.as_ref(),
            indices,
            n,
        )
    });
}
pub unsafe fn gather_rows(
    out: Option<&mut MaybeUninit<CSiftVec>>,
    out_valid: Option<&mut [MaybeUninit<u64>; VEC_WORDS]>,
    out_data: Option<PgRef<'_, MaybeUninit<u8>>>,
    src: Option<&CSiftVec>,
    indices: &[u32],
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let invalid = || sift_host::SiftError::invariant("invalid gather batch");
        let (Some(out), Some(valid_out), Some(s)) = (out, out_valid, src) else { return Err(invalid()) };
        let n_usize = gather_len(n)?;
        if !indices.is_empty() && indices.len() != n_usize {
            return Err(invalid());
        }
        let w = sift_gather_width(s.ty());
        let v = CSiftVec::from_parts(CSiftVecParts {
            data: out_data.map_or(ptr::null_mut(), |d| d.as_ptr().cast()),
            valid: valid_out.as_mut_ptr().cast(),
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
        if let Some(out_data) = out_data
            && !indices.is_empty()
        {
            valid_out[n_usize.div_ceil(64)..].fill(MaybeUninit::new(0));
            let max_r = source_len(indices);
            let src_valid = (!s.all_valid && !s.valid_mut_ptr().is_null())
                .then(|| opt_slice(s.valid_mut_ptr(), max_r.div_ceil(64)));
            macro_rules! run_gather {
                ($w:literal) => {
                    gather::<$w>(
                        (!s.data_mut_ptr().is_null()).then(|| opt_slice(s.data_mut_ptr().cast::<[u8; $w]>(), max_r)),
                        src_valid,
                        indices,
                        opt_slice_mut(out_data.as_ptr().cast(), n_usize),
                        valid_out,
                    )
                };
            }
            match w {
                1 => run_gather!(1),
                4 => run_gather!(4),
                8 => run_gather!(8),
                16 => run_gather!(16),
                _ => run_gather!(32),
            }
        } else {
            valid_out.fill(MaybeUninit::new(0));
        }
        out.write(v);
    }
    Ok(())
}
pub fn sift_vec_gather_nan(
    out: Option<&mut CSiftVec>,
    out_nan: Option<&mut [u64; VEC_WORDS]>,
    src: &CSiftVec,
    indices: &[u32],
) -> Result<(), sift_host::SiftError> {
    let Some(out) = out else { return Ok(()) };
    out.clear_nan();
    let Some(bits) = out_nan else { return Ok(()) };
    if src.nan_ptr().is_null() {
        return Ok(());
    }
    if indices.len() > sift_vec::VEC_LEN {
        return Err(sift_host::SiftError::invariant("gather_nan indices exceed VEC_LEN"));
    }
    let src_len = source_len(indices);
    if src_len > usize::from(src.len()) {
        return Err(sift_host::SiftError::invariant("gather_nan index exceeds source length"));
    }
    let nan = unsafe { opt_slice(src.nan_ptr(), src_len.div_ceil(64)) };
    bits.fill(0);
    for (i, &row) in indices.iter().enumerate() {
        if row != SIFT_GATHER_NONE {
            let word = nan[row as usize >> 6];
            bits[i >> 6] |= ((word >> (row & 63)) & 1) << (i & 63);
        }
    }
    *out = unsafe { CSiftVec::from_parts(CSiftVecParts { nan: bits.as_ptr(), ..out.parts() }) }?;
    Ok(())
}
