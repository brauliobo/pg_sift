use crate::engine::preagg_orch::SiftStrViewC;
use core::ffi::{c_char, c_int, c_void};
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
        for r in 0..nu {
            let w = r >> 6;
            let b = r & 63;
            if ((*mask.add(w) >> b) & 1) != 0 && !(keeps_cb(ctx, *tags.add(r))) {
                *mask.add(w) &= !(1u64 << b);
            }
        }
        let mut left = 0u64;
        for w in 0..words {
            left |= *mask.add(w);
        }
        left != 0
    }
}
pub(crate) struct SiftRsEngFilterKeyLoopArgs {
    pub(crate) nrow: u32,
    pub(crate) given: *const u64,
    pub(crate) bits: *mut u64,
    pub(crate) ovf: *const u64,
    pub(crate) known: bool,
    pub(crate) rootless: bool,
    pub(crate) vec_len: usize,
    pub(crate) flush_cb: unsafe fn(ctx: *mut c_void, rows: *const u32, n: c_int),
    pub(crate) ctx: *mut c_void,
}
pub(crate) unsafe fn sift_rs_eng_filter_key_loop(
    SiftRsEngFilterKeyLoopArgs {
        nrow,
        given,
        bits,
        ovf,
        known,
        rootless,
        vec_len,
        flush_cb,
        ctx,
    }: SiftRsEngFilterKeyLoopArgs,
) -> bool {
    unsafe {
        let mut rows = Vec::with_capacity(vec_len);
        for r in 0..nrow {
            let w = (r >> 6) as usize;
            let b = r & 63;
            if ((*given.add(w) >> b) & 1) == 0 || ((*bits.add(w) >> b) & 1) != 0 {
                continue;
            }
            if known && !rootless && (ovf.is_null() || ((*ovf.add(w) >> b) & 1) == 0) {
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
        let words = ((nrow + 63) / 64) as usize;
        for w in 0..words {
            if *bits.add(w) != 0 {
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn sift_rs_eng_lut_to_pass(
    ndict: u32,
    lut: *const u64,
    negate: bool,
    pass: *mut bool,
) {
    unsafe {
        for c in 0..ndict {
            let bit = ((*lut.add((c >> 6) as usize) >> (c & 63)) & 1) != 0;
            *pass.add(c as usize) = bit != negate;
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
        let mut left = false;
        for r in 0..nrow {
            let w = (r >> 6) as usize;
            let b = r & 63;
            if ((*bits.add(w) >> b) & 1) == 0 {
                continue;
            }
            let is_ovf = !ovf.is_null() && ((*ovf.add(w) >> b) & 1) != 0;
            let drop_row = !is_ovf
                && ((!isnull.is_null() && *isnull.add(r as usize) != 0)
                    || !(*pass.add(*codes.add(r as usize) as usize)));
            if drop_row {
                *bits.add(w) &= !(1u64 << b);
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
            for r in 0..nu {
                let bit = (*valid.add(r >> 6) >> (r & 63)) & 1;
                *isnull_out.add(r) = bit == 0;
            }
        }
        if !str_views.is_null() {
            for (r, sv) in sift_pg_base::guard::opt_slice(str_views, nu)
                .iter()
                .enumerate()
            {
                let ptr = if sv.len <= 12 {
                    sv.prefix.as_ptr().cast::<c_char>()
                } else {
                    usize::from_ne_bytes(sv.u) as *const c_char
                };
                *s_out.add(r) = ptr;
                *slen_out.add(r) = sv.len;
            }
        }
    }
}
pub(crate) struct SiftRsEngHybFoldMaskArgs {
    pub(crate) off: c_int,
    pub(crate) n: c_int,
    pub(crate) live: *const u64,
    pub(crate) maybe: *const u64,
    pub(crate) tid: *const u64,
    pub(crate) recheck_cb: Option<unsafe extern "C" fn(arg: *mut c_void, tag: u64) -> bool>,
    pub(crate) recheck_arg: *mut c_void,
    pub(crate) mask_out: *mut u64,
}
pub(crate) unsafe fn sift_rs_eng_hyb_fold_mask(
    SiftRsEngHybFoldMaskArgs {
        off,
        n,
        live,
        maybe,
        tid,
        recheck_cb,
        recheck_arg,
        mask_out,
    }: SiftRsEngHybFoldMaskArgs,
) {
    unsafe {
        let nu = n.max(0) as usize;
        let offu = off.max(0) as usize;
        let words = (nu + 63) / 64;
        let live_off = offu / 64;
        for w in 0..words {
            *mask_out.add(w) = *live.add(live_off + w);
        }
        if !maybe.is_null() {
            if let Some(rc) = recheck_cb {
                for r in 0..nu {
                    let idx = offu + r;
                    if ((*maybe.add(idx >> 6) >> (idx & 63)) & 1) != 0
                        && rc(recheck_arg, *tid.add(idx))
                    {
                        *mask_out.add(r >> 6) |= 1u64 << (r & 63);
                    }
                }
            }
        }
        if (nu & 63) != 0 && words > 0 {
            *mask_out.add(words - 1) &= (1u64 << (nu & 63)) - 1;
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
        for w in 0..vec_words {
            *valid.add(w) = 0;
        }
        let offu = off.max(0) as usize;
        for r in 0..(n.max(0) as usize) {
            if !(*isnull.add(offu + r)) {
                *valid.add(r >> 6) |= 1u64 << (r & 63);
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
        let mut offmask = vec![0u64; offmask_words];
        let mut i = 0usize;
        while i < n {
            offmask.fill(0);
            let blk = *blks.add(i);
            while i < n && *blks.add(i) == blk {
                let bit = usize::from((*offs.add(i)).saturating_sub(1));
                if (bit >> 6) < offmask_words {
                    offmask[bit >> 6] |= 1u64 << (bit & 63);
                }
                i += 1;
            }
            add_page_cb(ctx, blk, offmask.as_ptr());
        }
    }
}
