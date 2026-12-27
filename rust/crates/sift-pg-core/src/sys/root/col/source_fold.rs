pub unsafe fn sift_rs_srcfold_and_gate(mask: *mut u64, allowed: *const u64, words: usize) -> u16 {
    unsafe {
        if mask.is_null() || allowed.is_null() {
            return 0;
        }
        let dst = core::slice::from_raw_parts_mut(mask, words);
        let src = core::slice::from_raw_parts(allowed, words);
        let mut active = 0u32;
        for (d, &a) in dst.iter_mut().zip(src.iter()) {
            *d &= a;
            active += d.count_ones();
        }
        active as u16
    }
}
