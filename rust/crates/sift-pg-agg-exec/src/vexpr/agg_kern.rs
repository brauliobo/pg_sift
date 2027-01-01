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
pub unsafe fn sift_aggk_hash_str_batch(h: *mut u64, v: *const SiftStrView, valid: *const u64, sel: *const u16, n: u16) {
    let n_u = usize::from(n);
    if n_u == 0 {
        return;
    }
    // SAFETY: caller passes `n`-element `h` and optional `sel`, and `v`/`valid` covering `max_row`.
    let (h_out, sel_s, views, valid_s) = unsafe {
        let h_out = crate::guard::opt_slice_mut(h, n_u);
        let sel_s = (!sel.is_null()).then(|| crate::guard::opt_slice(sel, n_u));
        let max_row = match sel_s {
            Some(s) => s.iter().copied().map(usize::from).max().map_or(0, |m| m + 1),
            None => n_u,
        };
        let views = crate::guard::opt_slice(v, max_row);
        let valid_s = (!valid.is_null()).then(|| crate::guard::opt_slice(valid, max_row.div_ceil(64)));
        (h_out, sel_s, views, valid_s)
    };
    for (k, out_h) in h_out.iter_mut().enumerate() {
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
            let bytes = unsafe { crate::guard::opt_slice(core::ptr::with_exposed_provenance(s.u as usize), slen) };
            hash_lenpfx(bytes)
        };
        *out_h = hash1(hv);
    }
}
