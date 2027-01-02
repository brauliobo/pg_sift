use core::ffi::c_void;
use sift_abi::agg::SiftStrView;
use sift_ht::hash::{hash_bytes, hash_lenpfx, hash1};
pub unsafe extern "C" fn sift_aggk_hash_bytes(p: *const c_void, len: u32) -> u64 {
    let bytes =
        if len == 0 || p.is_null() { &[] } else { unsafe { crate::guard::opt_slice(p.cast::<u8>(), len as usize) } };
    hash_bytes(bytes)
}
pub unsafe extern "C" fn sift_aggk_hash_lenpfx(p: *const c_void, len: u32) -> u64 {
    let bytes =
        if len == 0 || p.is_null() { &[] } else { unsafe { crate::guard::opt_slice(p.cast::<u8>(), len as usize) } };
    hash_lenpfx(bytes)
}
crate::pg_safe_fns! {
    pub sift_aggk_hash_str_batch(
    hashes: &mut [u64],
    views: &[SiftStrView],
    valid_s: Option<&[u64]>,
    sel_s: Option<&[u16]>,
) => {
    for (k, out_h) in hashes.iter_mut().enumerate() {
        let r = sel_s.map_or(k, |s| usize::from(s[k]));
        if let Some(val) = valid_s
            && ((val[r >> 6] >> (r & 63)) & 1) == 0
        {
            continue;
        }
        let s = &views[r];
        let slen = s.len as usize;
        let hv = if slen <= 12 {
            let mut inline = [0u8; 12];
            inline[0..4].copy_from_slice(&s.prefix);
            inline[4..12].copy_from_slice(&s.u.to_le_bytes());
            hash_lenpfx(&inline[..slen])
        } else {
            let bytes = { crate::guard::opt_slice(core::ptr::with_exposed_provenance(s.u as usize), slen) };
            hash_lenpfx(bytes)
        };
        *out_h = hash1(hv);
    }
};
}
