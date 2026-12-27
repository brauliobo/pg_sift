//! Unit tests for `RollupCellIndex` open-addressed hash table parity across
//! 0..=16 dimensions, null masks, duplicates, and dynamic resizes.

use std::collections::HashMap;

use sift_f2_agg::two_preagg::cohort::RollupCellIndex;

fn ref_canonical(ndims: usize, nm: u16, keys: &[i64]) -> (u16, [i64; 16]) {
    let mut arr = [0i64; 16];
    for d in 0..ndims.min(keys.len()) {
        if ((nm >> d) & 1) == 0 {
            arr[d] = keys[d];
        }
    }
    (nm, arr)
}

fn next_rng(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state ^ (*state >> 31)
}

#[test]
fn rollup_cell_index_parity_across_1_to_16_dims() {
    let mut rng = 0x5EED_CAFE_1234_5678u64;
    for ndims in 1..=16usize {
        let nrcells = 64usize;
        let mut idx = RollupCellIndex::new(ndims, nrcells);
        let mut expected: HashMap<(u16, [i64; 16]), u32> = HashMap::new();
        let mut exp_fcnt = vec![0u64; nrcells];
        let mut stored: Vec<(u16, [i64; 16])> = Vec::with_capacity(nrcells);

        let nm_mask = if ndims == 16 {
            u16::MAX
        } else {
            (1u16 << ndims) - 1
        };

        for rc in 0..nrcells as u32 {
            let mut keys = [0i64; 16];
            for slot in keys.iter_mut().take(ndims) {
                *slot = match next_rng(&mut rng) % 8 {
                    0 => i64::MIN,
                    1 => i64::MAX,
                    2 => 0,
                    3 => -1,
                    _ => (next_rng(&mut rng) as i64) % 97,
                };
            }
            let nm = if rc % 5 == 0 {
                (next_rng(&mut rng) as u16) & nm_mask
            } else {
                0
            };
            // Put garbage in null slots to confirm canonical masking ignores them.
            let mut dirty_keys = keys;
            for (d, slot) in dirty_keys.iter_mut().enumerate().take(ndims) {
                if ((nm >> d) & 1) != 0 {
                    *slot = 0x1234_5678_9ABC_DEF0_u64 as i64;
                }
            }
            idx.insert_rollup(rc, nm, &dirty_keys[..ndims]);
            let canon = ref_canonical(ndims, nm, &dirty_keys[..ndims]);
            expected.entry(canon).or_insert(rc);
            stored.push((nm, keys));
        }

        // Duplicate insert must preserve first-inserted rc.
        if let Some(&(nm0, k0)) = stored.first() {
            idx.insert_rollup(9999, nm0, &k0[..ndims]);
        }

        // Project from cd_ndims = ndims + 1 with a dropped sub_dim in the middle and reversed map.
        let cd_ndims = (ndims + 1).min(17);
        let sub_dim = ndims / 2;
        let mut dim_map = vec![-1i32; cd_ndims];
        let mut rd = (ndims - 1) as i32;
        for (d, slot) in dim_map.iter_mut().enumerate().take(cd_ndims) {
            if d == sub_dim {
                *slot = -1;
            } else if rd >= 0 {
                *slot = rd;
                rd -= 1;
            }
        }

        for (i, &(nm, keys)) in stored.iter().enumerate() {
            let mut grp_keys = vec![777i64; cd_ndims];
            let mut grp_nm = 0u16;
            for (d, &mapped) in dim_map.iter().enumerate() {
                if d == sub_dim {
                    if i % 2 == 0 && d < 16 {
                        grp_nm |= 1u16 << d;
                    }
                    grp_keys[d] = -999;
                } else if mapped >= 0 {
                    let rdu = mapped as usize;
                    if ((nm >> rdu) & 1) != 0 {
                        if d < 16 {
                            grp_nm |= 1u16 << d;
                        }
                        grp_keys[d] = 4242;
                    } else {
                        grp_keys[d] = keys[rdu];
                    }
                }
            }
            // Note: cd_ndims can be 17 when ndims == 16; skip grp_nm bit >= 16 check when ndims == 16.
            if ndims < 16 {
                let canon = ref_canonical(ndims, nm, &keys[..ndims]);
                let want = expected.get(&canon).copied();
                let got = idx.project_and_lookup(cd_ndims, grp_nm, &grp_keys, sub_dim, &dim_map);
                assert_eq!(got, want, "ndims={ndims} i={i}");
                let delta = (i as u64) + 3;
                idx.add_fcnt(cd_ndims, grp_nm, &grp_keys, sub_dim, &dim_map, delta);
                if let Some(rc) = want {
                    exp_fcnt[rc as usize] = exp_fcnt[rc as usize].wrapping_add(delta);
                }
            } else {
                // For ndims == 16, identity projection (no sub_dim in 0..16).
                let id_map: [i32; 16] = core::array::from_fn(|d| d as i32);
                let canon = ref_canonical(16, nm, &keys);
                let want = expected.get(&canon).copied();
                let got = idx.project_and_lookup(16, nm, &keys, 99, &id_map);
                assert_eq!(got, want, "ndims=16 i={i}");
                let delta = (i as u64) + 3;
                idx.add_fcnt(16, nm, &keys, 99, &id_map, delta);
                if let Some(rc) = want {
                    exp_fcnt[rc as usize] = exp_fcnt[rc as usize].wrapping_add(delta);
                }
            }
        }

        for (rc, &want_sum) in exp_fcnt.iter().enumerate() {
            assert_eq!(
                idx.sum_fcnt_of(rc as u32),
                want_sum,
                "ndims={ndims} rc={rc}"
            );
        }

        // Absent key probe must return None.
        let miss_keys = [0x7FFF_1234_5678_9ABCi64; 16];
        let id_map: [i32; 16] = core::array::from_fn(|d| d as i32);
        assert_eq!(
            idx.project_and_lookup(ndims, 0, &miss_keys[..ndims], 99, &id_map[..ndims]),
            None
        );
    }
}

#[test]
fn rollup_cell_index_dynamic_resizes_and_zero_dims() {
    // Force multiple power-of-2 table doublings starting from nrcells=0 (0 -> 16 -> 32 -> ... -> 2048).
    let mut idx = RollupCellIndex::new(3, 0);
    let total = 900u32;
    let id_map = [0i32, 1, 2];
    assert_eq!(idx.project_and_lookup(3, 0, &[1, 2, 3], 99, &id_map), None);

    for i in 0..total {
        let k = [i64::from(i), i64::from(i) * 7 - 500, i64::from(i % 13)];
        idx.insert_rollup(i, 0, &k);
        // Re-inserting with a different rc must not overwrite.
        idx.insert_rollup(i + 10_000, 0, &k);
    }
    for i in 0..total {
        let k = [i64::from(i), i64::from(i) * 7 - 500, i64::from(i % 13)];
        assert_eq!(idx.project_and_lookup(3, 0, &k, 99, &id_map), Some(i));
    }
    assert_eq!(
        idx.project_and_lookup(3, 0, &[9999, 0, 0], 99, &id_map),
        None
    );

    // Default / 0-dim edge case.
    let mut z = RollupCellIndex::default();
    assert_eq!(z.project_and_lookup(0, 0, &[], 0, &[]), None);
    z.insert_rollup(0, 0, &[]);
    assert_eq!(z.project_and_lookup(0, 0, &[], 0, &[]), Some(0));
}
