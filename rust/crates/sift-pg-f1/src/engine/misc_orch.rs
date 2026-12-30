use crate::engine::preagg_orch::SiftStrViewC;
use core::ffi::{c_char, c_int, c_void};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) unsafe fn sift_rs_eng_tid_narrow_loop(
    n: c_int,
    mask: *mut u64,
    tags: *const u64,
    keeps_cb: unsafe fn(ctx: *mut c_void, tag: u64) -> bool,
    ctx: *mut c_void,
) -> bool {
    unsafe {
        let nu = n.max(0) as usize;
        let words = (nu + 63) / 64;
        let mask_sl = opt_slice_mut(mask, words);
        let tags_sl = opt_slice(tags, nu);
        for (r, &tag) in tags_sl.iter().enumerate() {
            let w = r >> 6;
            let b = r & 63;
            if ((mask_sl[w] >> b) & 1) != 0 && !(keeps_cb(ctx, tag)) {
                mask_sl[w] &= !(1u64 << b);
            }
        }
        mask_sl.iter().any(|&w| w != 0)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_eng_filter_key_loop(
    nrow: u32,
    given: *const u64,
    bits: *mut u64,
    ovf: *const u64,
    known: bool,
    rootless: bool,
    vec_len: usize,
    flush_cb: unsafe fn(ctx: *mut c_void, rows: *const u32, n: c_int),
    ctx: *mut c_void,
) -> bool {
    unsafe {
        let words = (nrow as usize).div_ceil(64);
        let given_sl = opt_slice(given, words);
        let ovf_sl = opt_slice(ovf, words);
        let mut rows = Vec::with_capacity(vec_len);
        for r in 0..nrow {
            let w = (r >> 6) as usize;
            let b = r & 63;
            if ((given_sl[w] >> b) & 1) == 0 || ((opt_slice(bits, words)[w] >> b) & 1) != 0 {
                continue;
            }
            if known && !rootless && (ovf_sl.is_empty() || ((ovf_sl[w] >> b) & 1) == 0) {
                continue;
            }
            if rows.len() == vec_len {
                flush_cb(ctx, rows.as_ptr(), rows.len() as i32);
                rows.clear();
            }
            rows.push(r);
        }
        if !rows.is_empty() {
            flush_cb(ctx, rows.as_ptr(), rows.len() as i32);
        }
        opt_slice(bits, words).iter().any(|&w| w != 0)
    }
}
pub(crate) unsafe fn sift_rs_eng_lut_to_pass(
    ndict: u32,
    lut: *const u64,
    negate: bool,
    pass: *mut bool,
) {
    unsafe {
        let n = ndict as usize;
        let lut_sl = opt_slice(lut, n.div_ceil(64));
        let pass_sl = opt_slice_mut(pass, n);
        for (c, slot) in pass_sl.iter_mut().enumerate() {
            let bit = ((lut_sl[c >> 6] >> (c & 63)) & 1) != 0;
            *slot = bit != negate;
        }
    }
}
pub(crate) unsafe fn sift_rs_eng_text_pass_rows(
    nrow: u32,
    bits: *mut u64,
    ovf: *const u64,
    isnull: *const u8,
    codes: *const u32,
    pass: *const bool,
) -> bool {
    unsafe {
        let nr = nrow as usize;
        let words = nr.div_ceil(64);
        let bits_sl = opt_slice_mut(bits, words);
        let ovf_sl = opt_slice(ovf, words);
        let isnull_sl = opt_slice(isnull, nr);
        let codes_sl = opt_slice(codes, nr);
        let mut left = false;
        for r in 0..nr {
            let w = r >> 6;
            let b = r & 63;
            if ((bits_sl[w] >> b) & 1) == 0 {
                continue;
            }
            let is_ovf = !ovf_sl.is_empty() && ((ovf_sl[w] >> b) & 1) != 0;
            let code = codes_sl[r] as usize;
            let drop_row = !is_ovf
                && ((!isnull_sl.is_empty() && isnull_sl[r] != 0)
                    || !opt_slice(pass, code + 1)[code]);
            if drop_row {
                bits_sl[w] &= !(1u64 << b);
            } else {
                left = true;
            }
        }
        left
    }
}
pub(crate) unsafe fn sift_rs_eng_hyb_unpack_vec(
    n: c_int,
    valid: *const u64,
    isnull_out: *mut bool,
    str_views: *const SiftStrViewC,
    s_out: *mut *const c_char,
    slen_out: *mut u32,
) {
    unsafe {
        let nu = n.max(0) as usize;
        if !isnull_out.is_null() && !valid.is_null() {
            let valid_sl = opt_slice(valid, nu.div_ceil(64));
            let isnull_sl = opt_slice_mut(isnull_out, nu);
            for (r, slot) in isnull_sl.iter_mut().enumerate() {
                let bit = (valid_sl[r >> 6] >> (r & 63)) & 1;
                *slot = bit == 0;
            }
        }
        if !str_views.is_null() {
            let s_sl = opt_slice_mut(s_out, nu);
            let slen_sl = opt_slice_mut(slen_out, nu);
            for (r, sv) in opt_slice(str_views, nu).iter().enumerate() {
                let ptr = if sv.len <= 12 {
                    sv.prefix.as_ptr().cast::<c_char>()
                } else {
                    usize::from_ne_bytes(sv.u) as *const c_char
                };
                s_sl[r] = ptr;
                slen_sl[r] = sv.len;
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_eng_hyb_fold_mask(
    off: c_int,
    n: c_int,
    live: *const u64,
    maybe: *const u64,
    tid: *const u64,
    recheck_cb: Option<unsafe extern "C" fn(arg: *mut c_void, tag: u64) -> bool>,
    recheck_arg: *mut c_void,
    mask_out: *mut u64,
) {
    unsafe {
        let nu = n.max(0) as usize;
        let offu = off.max(0) as usize;
        let words = (nu + 63) / 64;
        let live_off = offu / 64;
        let mask_sl = opt_slice_mut(mask_out, words);
        mask_sl.copy_from_slice(opt_slice(live.add(live_off), words));
        if !maybe.is_null()
            && let Some(rc) = recheck_cb
        {
            let tot = offu + nu;
            let maybe_sl = opt_slice(maybe, tot.div_ceil(64));
            let tid_sl = opt_slice(tid, tot);
            for r in 0..nu {
                let idx = offu + r;
                if ((maybe_sl[idx >> 6] >> (idx & 63)) & 1) != 0 && rc(recheck_arg, tid_sl[idx]) {
                    mask_sl[r >> 6] |= 1u64 << (r & 63);
                }
            }
        }
        if (nu & 63) != 0 && words > 0 {
            mask_sl[words - 1] &= (1u64 << (nu & 63)) - 1;
        }
    }
}
pub(crate) unsafe fn sift_rs_eng_isnull_to_valid(
    off: c_int,
    n: c_int,
    isnull: *const bool,
    valid: *mut u64,
    vec_words: usize,
) {
    unsafe {
        let valid_sl = opt_slice_mut(valid, vec_words);
        valid_sl.fill(0);
        let offu = off.max(0) as usize;
        let nu = n.max(0) as usize;
        for (r, &is_null) in opt_slice(isnull.add(offu), nu).iter().enumerate() {
            if !is_null {
                valid_sl[r >> 6] |= 1u64 << (r & 63);
            }
        }
    }
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_rs_eng_group_tids_by_block(
    blks: *const u32,
    offs: *const u16,
    nt: c_int,
    offmask_words: usize,
    add_page_cb: unsafe fn(ctx: *mut c_void, blk: u32, offmask: *const u64),
    ctx: *mut c_void,
) {
    unsafe {
        let n = nt.max(0) as usize;
        let blks_s = sift_pg_base::guard::opt_slice(blks, n);
        let offs_s = sift_pg_base::guard::opt_slice(offs, n);
        let mut offmask = vec![0u64; offmask_words];
        let mut i = 0usize;
        for grp in blks_s.chunk_by(|a, b| a == b) {
            offmask.fill(0);
            for &o in &offs_s[i..i + grp.len()] {
                let bit = usize::from(o.saturating_sub(1));
                if (bit >> 6) < offmask_words {
                    offmask[bit >> 6] |= 1u64 << (bit & 63);
                }
            }
            add_page_cb(ctx, grp[0], offmask.as_ptr());
            i += grp.len();
        }
    }
}
