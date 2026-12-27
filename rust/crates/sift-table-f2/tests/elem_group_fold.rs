#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Safe atomic `LeafStorage` + `ElemGroup` `col_delta` fold regression & stress
//! tests targeting the C `fold_group.c:143` NULL-leaf / sibling-drift bug class,
//! plus `SpilledFoldStore` LRU eviction/reload verification.

use sift_f2_manifest::{ColDeltaPatch, ColDeltaValue};
use sift_granule::ColKind;
use sift_table_f2::{
    ElemGroup, ElemRowWrite, FoldKey, FoldRowBuf, FoldValue, LeafStorage, SpilledFoldStore,
    TypedCell,
};

#[test]
fn all_null_leaf_unchanged_count_update_never_panics_or_drifts() {
    // Reproduces the exact C `fold_group.c:143` crash condition:
    // 1. Sibling child leaves start completely ALL-NULL (in C, `isnull[c]`, `i[c]`, `f[c]` were NULL!).
    // 2. Row 1 already has 3 elements (all NULLs).
    // 3. A group patch updates row 1 with the SAME element count (`new_cnt == old_cnt == 3`),
    //    so C skipped `fold_resize_elem_col` and dereferenced NULL at `rb->isnull[leaf][idx]`.
    let mut grp = ElemGroup::new_empty(
        0,
        3,
        &[(1, ColKind::Int), (2, ColKind::F8), (3, ColKind::Str)],
    );
    // First give row 1 three all-NULL elements (no non-null writes yet).
    grp.replace_row_elems(1, 3, &[]).unwrap();
    grp.assert_invariants();
    assert_eq!(grp.estart, vec![0, 0, 3, 3]);

    // Now update row 1 with the SAME element count (3 == 3), writing Int/Float/Bytes + tag + xpay.
    grp.replace_row_elems(
        1,
        3,
        &[
            ElemRowWrite {
                leaf_idx: 1,
                elem_idx: 0,
                cell: TypedCell::Int {
                    val: 101,
                    tag: 2,
                    xpay: Some(b"exc0".to_vec().into_boxed_slice()),
                },
            },
            ElemRowWrite {
                leaf_idx: 2,
                elem_idx: 1,
                cell: TypedCell::float(3.25),
            },
            ElemRowWrite {
                leaf_idx: 3,
                elem_idx: 2,
                cell: TypedCell::bytes(b"hello"),
            },
        ],
    )
    .unwrap();
    grp.assert_invariants();

    assert_eq!(
        grp.child(1).unwrap().storage.get(0).unwrap(),
        TypedCell::Int {
            val: 101,
            tag: 2,
            xpay: Some(b"exc0".to_vec().into_boxed_slice()),
        }
    );
    assert!(grp.child(1).unwrap().storage.get(1).unwrap().is_null());
    assert_eq!(
        grp.child(2).unwrap().storage.get(1).unwrap(),
        TypedCell::float(3.25)
    );
    assert_eq!(
        grp.child(3).unwrap().storage.get(2).unwrap(),
        TypedCell::bytes(b"hello")
    );
}

#[test]
fn variable_length_json_array_resizing_and_atomic_error_rollback() {
    let grp = ElemGroup::new_empty(
        0,
        4,
        &[(1, ColKind::Int), (2, ColKind::F8), (3, ColKind::Str)],
    );
    let mut buf =
        FoldRowBuf::new_all_null(vec![1, 2, 3, 4], &[ColKind::Int, ColKind::Str], vec![grp]);

    // Grow row 0: 0 -> 2 elements.
    buf.apply_group_patch(
        0,
        0,
        2,
        &[
            ElemRowWrite {
                leaf_idx: 1,
                elem_idx: 0,
                cell: TypedCell::int(10),
            },
            ElemRowWrite {
                leaf_idx: 1,
                elem_idx: 1,
                cell: TypedCell::int(20),
            },
            ElemRowWrite {
                leaf_idx: 3,
                elem_idx: 0,
                cell: TypedCell::bytes(b"a"),
            },
        ],
    )
    .unwrap();

    // Grow row 2: 0 -> 3 elements.
    buf.apply_group_patch(
        0,
        2,
        3,
        &[
            ElemRowWrite {
                leaf_idx: 2,
                elem_idx: 0,
                cell: TypedCell::float(1.5),
            },
            ElemRowWrite {
                leaf_idx: 2,
                elem_idx: 2,
                cell: TypedCell::float(2.5),
            },
        ],
    )
    .unwrap();
    buf.assert_invariants();
    assert_eq!(buf.groups[0].estart, vec![0, 2, 2, 5, 5]);
    // Parent length scalar column kept synchronized!
    assert_eq!(buf.scalars[0].get(0).unwrap(), TypedCell::int(2));
    assert_eq!(buf.scalars[0].get(2).unwrap(), TypedCell::int(3));

    // Shrink row 0: 2 -> 1 element (must shift row 2's elements cleanly without corrupting them).
    buf.apply_group_patch(
        0,
        0,
        1,
        &[ElemRowWrite {
            leaf_idx: 1,
            elem_idx: 0,
            cell: TypedCell::int(99),
        }],
    )
    .unwrap();
    buf.assert_invariants();
    assert_eq!(buf.groups[0].estart, vec![0, 1, 1, 4, 4]);
    let r2_range = buf.groups[0].row_range(2).unwrap();
    assert_eq!(r2_range, 1..4);
    assert_eq!(
        buf.groups[0].child(2).unwrap().storage.get(1).unwrap(),
        TypedCell::float(1.5)
    );
    assert_eq!(
        buf.groups[0].child(2).unwrap().storage.get(3).unwrap(),
        TypedCell::float(2.5)
    );

    // Shrink row 2 to 0 elements (empty JSON array).
    buf.apply_group_patch(0, 2, 0, &[]).unwrap();
    buf.assert_invariants();
    assert_eq!(buf.groups[0].estart, vec![0, 1, 1, 1, 1]);

    // Kind mismatch MUST return Err(CorruptData) and leave ElemGroup completely untouched!
    let snapshot = buf.clone();
    let bad_kind = buf.apply_group_patch(
        0,
        1,
        4,
        &[
            ElemRowWrite {
                leaf_idx: 1,
                elem_idx: 0,
                cell: TypedCell::int(7),
            },
            ElemRowWrite {
                leaf_idx: 1, // Int leaf given Bytes cell!
                elem_idx: 1,
                cell: TypedCell::bytes(b"wrong-kind"),
            },
        ],
    );
    assert!(bad_kind.is_err());
    assert_eq!(buf, snapshot);

    // Out-of-bounds elem_idx MUST also fail atomically without modifying estart or siblings.
    let bad_idx = buf.apply_group_patch(
        0,
        1,
        2,
        &[ElemRowWrite {
            leaf_idx: 1,
            elem_idx: 5,
            cell: TypedCell::int(1),
        }],
    );
    assert!(bad_idx.is_err());
    assert_eq!(buf, snapshot);
}

#[test]
fn randomized_elem_group_fold_fuzz_maintains_all_invariants() {
    let nrows = 12usize;
    let grp = ElemGroup::new_empty(
        0,
        nrows,
        &[(10, ColKind::Int), (11, ColKind::F8), (12, ColKind::Str)],
    );
    let mut buf = FoldRowBuf::new_all_null(
        (0..nrows as u64).collect(),
        &[ColKind::Int, ColKind::F8, ColKind::Str],
        vec![grp],
    );

    let mut seed = 0xCAFE_BABE_DEAD_BEEF_u64;
    let mut next_u64 = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        seed
    };

    for step in 0..500u64 {
        let row = (next_u64() as usize) % nrows;
        if (next_u64() & 3) == 0 {
            // Scalar patch across Int / F8 / Str.
            let leaf = (next_u64() as usize) % 2 + 1; // 1 = F8, 2 = Str
            let val = if (next_u64() & 1) == 0 {
                ColDeltaValue::Null
            } else if leaf == 1 {
                ColDeltaValue::Float((step as f64) * 0.5)
            } else {
                ColDeltaValue::Bytes(format!("s-{step}").into_bytes())
            };
            buf.apply_scalar_patch(
                row as u16,
                leaf,
                &ColDeltaPatch {
                    attnum: (leaf + 1) as i16,
                    value: val,
                    tag: 0,
                    key_absent: false,
                    group_replace: false,
                },
            )
            .unwrap();
        } else {
            // Group patch: randomly grow, shrink, keep same count, or empty.
            let new_cnt = (next_u64() as u32) % 7;
            let mut writes = Vec::new();
            for elem_idx in 0..new_cnt {
                if (next_u64() & 1) == 0 {
                    writes.push(ElemRowWrite {
                        leaf_idx: 10,
                        elem_idx,
                        cell: if (next_u64() & 3) == 0 {
                            TypedCell::null()
                        } else {
                            TypedCell::int((step as i64) + i64::from(elem_idx))
                        },
                    });
                }
                if (next_u64() & 1) == 0 {
                    writes.push(ElemRowWrite {
                        leaf_idx: 11,
                        elem_idx,
                        cell: TypedCell::float(f64::from(elem_idx) + 0.125),
                    });
                }
                if (next_u64() & 1) == 0 {
                    writes.push(ElemRowWrite {
                        leaf_idx: 12,
                        elem_idx,
                        cell: TypedCell::bytes(format!("e-{step}-{elem_idx}")),
                    });
                }
            }
            buf.apply_group_patch(0, row as u16, new_cnt, &writes)
                .unwrap();
        }
        buf.assert_invariants();
    }

    // Verify LeafStorage rejects kind mismatches directly too.
    let mut leaf = LeafStorage::all_null(ColKind::Int, 2);
    assert!(leaf.set(0, TypedCell::float(1.0)).is_err());
    assert!(leaf.set(2, TypedCell::int(1)).is_err());
}

#[test]
fn spilled_fold_store_lru_eviction_and_reload_roundtrip() {
    let mut store = SpilledFoldStore::new(2);
    for g in 0..25u32 {
        for r in 0..4u16 {
            store
                .insert(
                    FoldKey {
                        granule_id: g,
                        row_ordinal: r,
                        attnum: 2,
                    },
                    FoldValue {
                        xmin: 10 + g,
                        cid: u32::from(r),
                        patch: ColDeltaPatch {
                            attnum: 2,
                            value: ColDeltaValue::Bytes(format!("g{g}-r{r}").into_bytes()),
                            tag: 1,
                            key_absent: false,
                            group_replace: false,
                        },
                    },
                )
                .unwrap();
        }
    }
    assert!(store.spill_evictions >= 20);
    assert_eq!(store.granule_ids().len(), 25);

    // Reload every granule and verify exact values (older overwrites + byte payloads intact).
    for g in 0..25u32 {
        let map = store.take_granule(g).unwrap();
        assert_eq!(map.len(), 4);
        for r in 0..4u16 {
            let fv = &map[&(r, 2)];
            assert_eq!(fv.xmin, 10 + g);
            assert_eq!(
                fv.patch.value,
                ColDeltaValue::Bytes(format!("g{g}-r{r}").into_bytes())
            );
        }
    }
    assert!(store.spill_reloads >= 20);
}
