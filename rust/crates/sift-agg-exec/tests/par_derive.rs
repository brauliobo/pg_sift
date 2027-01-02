use sift_abi::hash::splitmix64;
use sift_agg_exec::par::derive::{
    extract_active_ts, fill_active_int_extract, fill_active_int_plain, fill_active_int_with, for_each_active_bit,
    gather_active_i64, vx_extract_one,
};

const ROWS: usize = 2000;
const WORDS: usize = ROWS.div_ceil(64);
const MINUTE: i64 = 60_000_000;
const HOUR: i64 = 3_600_000_000;
const SIGN_FLIP: u64 = 1u64 << 63;

fn ref_extract(ts: i64, unit: i64, modulus: i64) -> i64 {
    let ts = i128::from(ts);
    let unit = i128::from(unit);
    let modulus = i128::from(modulus);
    let mut q = ts / unit;
    if ts % unit < 0 {
        q -= 1;
    }
    (((q % modulus) + modulus) % modulus) as i64
}

fn make_mask(pattern: usize) -> ([u64; WORDS], usize) {
    let mut mask = [0u64; WORDS];
    let mut count = 0usize;
    for r in 0..ROWS {
        let h = splitmix64((r as u64) * 31 + 57 + pattern as u64);
        let on = match pattern {
            0 => true,
            1 => (h & 1) == 0,
            2 => h.is_multiple_of(53),
            3 => r == 5,
            4 => r != 7 && r != ROWS - 1,
            _ => r < 64,
        };
        if on {
            mask[r / 64] |= 1u64 << (r % 64);
            count += 1;
        }
    }
    (mask, count)
}

#[test]
fn par_derive_extract_gather_and_case_match_reference() {
    let mut ts = vec![0i64; ROWS];
    let mut ints = [vec![0i64; ROWS], vec![0i64; ROWS], vec![0i64; ROWS]];
    let isnull = vec![0u8; ROWS];
    for r in 0..ROWS {
        let h = splitmix64((r as u64) * 31 + 7);
        let base = ((h % 4000) as i64) * MINUTE * 37 - 1_000_000 * MINUTE * 60;
        ts[r] = base + ((h >> 40) % 5) as i64 * 3 - 6
            + if h.is_multiple_of(7) { MINUTE } else { 0 }
            + if h.is_multiple_of(11) { HOUR } else { 0 }
            - if h.is_multiple_of(13) { 1 } else { 0 };
        for (j, col) in ints.iter_mut().enumerate() {
            col[r] = (splitmix64((r as u64) * 31 + 8 + j as u64) % 3) as i64 - 1;
        }
    }
    ts[7] = i64::MIN;
    ts[ROWS - 1] = i64::MAX;

    for pattern in 0..6 {
        let (mask, nact) = make_mask(pattern);
        for &(unit, modulus) in &[(MINUTE, 60), (HOUR, 24)] {
            let mut out = vec![0u64; nact];
            let ok = extract_active_ts(&mask, &ts, unit, SIGN_FLIP, &mut out);
            let mut want_ok = true;
            let mut seen = 0usize;
            for_each_active_bit(&mask, |i, r| {
                seen += 1;
                if ts[r] == i64::MIN || ts[r] == i64::MAX {
                    want_ok = false;
                    assert_eq!(vx_extract_one(ts[r], unit), None);
                } else {
                    let want = ref_extract(ts[r], unit, modulus);
                    assert_eq!(vx_extract_one(ts[r], unit), Some(want));
                    assert_eq!(out[i], (want as u64) ^ SIGN_FLIP);
                }
            });
            assert_eq!((ok, seen), (want_ok, nact));

            let mut out2 = vec![0u64; nact];
            let (ok2, saw_null) =
                fill_active_int_extract(&mask, &ts, &isnull, unit, SIGN_FLIP, &mut out2, None, 0, None);
            assert_eq!((ok2, saw_null), (want_ok, false));
            if ok2 {
                assert_eq!(out2, out);
            }
        }

        let mut gathered = vec![0u64; nact];
        gather_active_i64(&mask, &ints[0], SIGN_FLIP, &mut gathered);
        let mut plain = vec![0u64; nact];
        assert!(!fill_active_int_plain(&mask, &ints[0], &isnull, SIGN_FLIP, &mut plain, None, 0, None));
        assert_eq!(gathered, plain);

        let mut cased = vec![0u64; nact];
        let mut cond_isnull = isnull.clone();
        cond_isnull[5] = 1;
        let saw_null = fill_active_int_with(&mask, &cond_isnull, 0, &mut cased, None, 0, None, |r| {
            u64::from(ints[0][r] == 0 && ints[1][r] == 1 && ints[2][r] == 0)
        });
        assert_eq!(saw_null, pattern != 5 || (mask[0] & (1 << 5)) != 0);
        for_each_active_bit(&mask, |i, r| {
            let want = if r == 5 { 0 } else { u64::from(ints[0][r] == 0 && ints[1][r] == 1 && ints[2][r] == 0) };
            assert_eq!(cased[i], want);
        });
    }
}
