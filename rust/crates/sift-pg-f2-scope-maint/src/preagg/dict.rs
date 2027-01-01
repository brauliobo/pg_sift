use super::distinct::SiftDictEnc;
use crate::f2::preagg::common::{SIFT_DICT_KIND_STR, sift_part_dict_load};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_preagg::merge_plan::kway_merge_dict_order;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_col::host::types::CSiftPart;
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
/// The string of a code of a dictionary under construction.
pub(crate) unsafe fn dict_enc_string<'a>(d: &SiftDictEnc, code: u32) -> Option<&'a [u8]> {
    // SAFETY: the caller has the dictionary open, and it has a string for each code below `n`.
    (code < d.n).then(|| unsafe { opt_slice((*d.p.add(code as usize)).cast(), *d.len.add(code as usize) as usize) })
}
/// Makes a dictionary of `strings`, which stay where they are.
pub(crate) fn dict_enc<'a>(
    cx: McxtRef<'a>,
    strings: &[&[u8]],
    row_codes: &[u32],
) -> Result<&'a mut SiftDictEnc, SiftError> {
    let starts: Vec<*const c_char> = strings.iter().map(|string| string.as_ptr().cast()).collect();
    let lengths: Vec<u32> = strings.iter().map(|string| string.len() as u32).collect();
    cx.alloc(SiftDictEnc {
        n: strings.len() as u32,
        p: cx.alloc_slice(&starts)?.as_mut_ptr(),
        len: cx.alloc_slice(&lengths)?.as_mut_ptr(),
        row_codes: if row_codes.is_empty() { ptr::null_mut() } else { cx.alloc_slice(row_codes)?.as_mut_ptr() },
        nrows: row_codes.len() as i32,
    })
}
/// The stored dictionary of a part for the strings of a column, or null. It raises errors.
///
/// # Safety
/// As for [`part_dictionary`].
pub(crate) unsafe fn load_part_dict(
    rel: Option<&HostRel>,
    part: *const CSiftPart,
    leaf: c_int,
) -> *const SiftPartDictC {
    // SAFETY: the caller upholds the same contract.
    unsafe {
        sift_part_dict_load(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), part, leaf, SIFT_DICT_KIND_STR as i32)
    }
    .cast()
}
/// The dictionary that a stored part has for a column, or null. It stays valid as long as the current context.
///
/// # Safety
/// The part is one of `rel`, and stays open as long.
pub(crate) unsafe fn part_dictionary(
    rel: &HostRel,
    part: *const CSiftPart,
    leaf: c_int,
) -> Result<*mut SiftDictEnc, SiftError> {
    // SAFETY: the caller upholds the same contract.
    unsafe {
        let Some(stored) = guard(|| load_part_dict(Some(rel), part, leaf))?.as_ref() else {
            return Ok(ptr::null_mut());
        };
        Ok(dict_enc(McxtRef::from_raw(ptr::null_mut()), &part_dict_strings(stored), &[])?)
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
            return Ok(Some(ptr::null_mut()));
        }
        let unique: Vec<&[u8]> = order.iter().map(|&(part, code)| strings[part][code]).collect();
        Ok(Some(dict_enc(McxtRef::from_raw(ptr::null_mut()), &unique, &row_codes)?))
    }
}
