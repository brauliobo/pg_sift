use super::distinct::SiftDictEnc;
use crate::f2::preagg::common::host_alloc_array;
use core::ffi::c_char;
use sift_f2_preagg::merge_plan::kway_merge_dict_order;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_storage::host::SiftPartDictC;
/// Borrows the strings of a stored part dictionary in code order.
pub(crate) unsafe fn part_dict_strings<'a>(d: &SiftPartDictC) -> Vec<&'a [u8]> {
    if d.n == 0 || d.off.is_null() {
        return Vec::new();
    }
    unsafe {
        let offs = opt_slice(d.off.cast_const(), d.n as usize + 1);
        let bytes = opt_slice(d.bytes.cast::<u8>().cast_const(), offs[d.n as usize] as usize);
        let at = |off: u32| (off as usize).min(bytes.len());
        offs.windows(2).map(|w| &bytes[at(w[0])..at(w[1])]).collect()
    }
}
/// Borrows the strings of a dictionary under construction in code order.
pub(crate) unsafe fn dict_enc_strings<'a>(d: &SiftDictEnc) -> Vec<&'a [u8]> {
    unsafe {
        let strings = opt_slice(d.p.cast_const(), d.n as usize);
        let lens = opt_slice(d.len.cast_const(), d.n as usize);
        strings.iter().zip(lens).map(|(&s, &len)| opt_slice(s.cast::<u8>(), len as usize)).collect()
    }
}
unsafe fn alloc_dict_enc(unique: &[&[u8]], row_codes: &[u32]) -> *mut SiftDictEnc {
    unsafe {
        let enc = host_alloc_array::<SiftDictEnc>(1, true);
        let p = host_alloc_array::<*const c_char>(unique.len(), true);
        let len = host_alloc_array::<u32>(unique.len(), true);
        let codes = host_alloc_array::<u32>(row_codes.len(), true);
        for ((p, len), s) in opt_slice_mut(p, unique.len()).iter_mut().zip(opt_slice_mut(len, unique.len())).zip(unique)
        {
            *p = s.as_ptr().cast();
            *len = s.len() as u32;
        }
        opt_slice_mut(codes, row_codes.len()).copy_from_slice(row_codes);
        *enc = SiftDictEnc { n: unique.len() as u32, p, len, row_codes: codes, nrows: row_codes.len() as i32 };
        enc
    }
}
/// Merges sorted part dictionaries into one whose `row_codes` map the codes of all sources in order.
/// Returns `None` if a source is not sorted or the result has more than `max_dict` strings,
/// and a null dictionary if there are no strings.
pub(crate) unsafe fn merge_part_dicts(
    sources: &[*const SiftPartDictC],
    max_dict: usize,
) -> Result<Option<*mut SiftDictEnc>, SiftError> {
    unsafe {
        let strings: Vec<Vec<&[u8]>> = sources.iter().map(|&d| part_dict_strings(&*d)).collect();
        let Some((order, row_codes)) = kway_merge_dict_order(&strings, max_dict) else {
            return Ok(None);
        };
        if order.is_empty() {
            return Ok(Some(core::ptr::null_mut()));
        }
        let unique: Vec<&[u8]> = order.iter().map(|&(part, code)| strings[part][code]).collect();
        pg_try_call(|| alloc_dict_enc(&unique, &row_codes)).map(Some)
    }
}
