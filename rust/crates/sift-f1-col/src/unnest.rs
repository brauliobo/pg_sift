//! Pure Format 1 unnest need-bitmask predicates (`#![forbid(unsafe_code)]`).

pub fn apply_need(
    need: i32,
    nullable: bool,
    words: u32,
    held: &[u64],
    yes: &[u64],
    known: &[u64],
    mask: &mut [u64],
) {
    let w = words as usize;
    for i in 0..w {
        let pass = match need {
            0 => u64::MAX,
            1 => yes[i],
            _ => {
                if nullable {
                    known[i] & !yes[i]
                } else {
                    !yes[i]
                }
            }
        };
        mask[i] &= !held[i] | pass;
    }
}

pub fn need_met(need: i32, nullable: bool, yes: bool, known: bool) -> bool {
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
