use core::ffi::c_int;
pub(crate) fn sift_rs_eng_unnest_apply_need(
    need: c_int,
    nullable: bool,
    words: u32,
    held: &[u64],
    yes: &[u64],
    known: &[u64],
    mask: &mut [u64],
) {
    let w = words as usize;
    let (h, y, k, m) = (held, yes, known, mask);
    for i in 0..w {
        let pass = match need {
            0 => u64::MAX,
            1 => y[i],
            _ => {
                if nullable {
                    k[i] & !y[i]
                } else {
                    !y[i]
                }
            }
        };
        m[i] &= !h[i] | pass;
    }
}
pub(crate) fn sift_rs_eng_unnest_need_met(
    need: c_int,
    nullable: bool,
    yes: bool,
    known: bool,
) -> bool {
    match need {
        0 => true,
        1 => yes,
        _ => {
            if nullable {
                known && !yes
            } else {
                !yes
            }
        }
    }
}
