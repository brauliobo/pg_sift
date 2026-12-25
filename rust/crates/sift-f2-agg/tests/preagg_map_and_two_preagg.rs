//! Behavioral & parity tests for `sift-f2-agg::{preagg, map_preagg, two_preagg}`:
//! - PAG2 v8/v9 SoA folding + `SIFT_PCUBE_ELEM_ENUM` & 5-bin folding
//! - Stored + live L0 overlay (additions, MVCC delete subtractions, fallback)
//! - `map_preagg` hybrid month/day splitting, zone classification, stitching & dim LEFT JOIN
//! - `two_preagg` typestate `TwoPreaggBuilder -> TwoPreaggCtx`, `SpineKeyKind::from_oid`
//! - `two_preagg` >20-partition (24 parts!) `SharedDimCache` + differing `SharedSelId`s
//!   (explicitly verifying no >16-partition overflow UAF and zero mask aliasing!)
//! - `Arc<DerivedListPart>` MVCC validation + parallel preagg worker absorption.

use std::collections::BTreeMap;
use std::sync::Arc;

use sift_agg_group::{AggCallSpec, AggGroup, GroupSpec, GroupVal, KeySpec};
use sift_f2_agg::{
    DerivedMvccVerdict, MapDimLookupCache, MapRangeSubSpan, PreaggAggSource, PreaggFoldPlan,
    RangeDimState, SharedDimKey, SharedSelSpec, SpineProbeCache, StarDim, TwoPreaggBuilder,
    TwoSharedScan, apply_live_preagg_overlay, classify_range_zone, fold_preagg_cells,
    fold_soa_granule, fold_stitched_month_day, merge_parallel_preagg_groups,
    split_range_dim_month_day, stitch_month_day_cells,
};
use sift_f2_derived::DerivedListPart;
use sift_f2_part::SiftZone;
use sift_f2_preagg::wire::{SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_PER_FACT, enum_hash};
use sift_f2_preagg::{
    DimKind, MeasKind, PreaggBins, PreaggCell, PreaggCubeDesc, PreaggElemEnum, PreaggMeasure,
    PreaggSoaGran, date_month, month_first_day,
};
use sift_f2_wire::epoch_wire::SiftConnStamp;
use sift_host::{MemHost, SiftError};
use sift_vec::{ColData, ColVec, OwnedColVec, SpineKeyKind, VecTag};

fn make_int_measure(cnt: u64, sum: i64, mn: i64, mx: i64) -> PreaggMeasure {
    let mut pm = PreaggMeasure::default_for_kind(MeasKind::Int64);
    pm.count_nonnull = cnt;
    pm.set_int_parts(sum, if sum < 0 { -1 } else { 0 }, mn, mx);
    pm
}

#[test]
fn preagg_soa_bins_enum_and_live_overlay_parity() -> Result<(), SiftError> {
    let host = MemHost::new();

    // 1) PAG2 v8/v9 SoA granule folding into AggGroup.
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        bin_meas: 1,
        flags: SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM,
        ..PreaggCubeDesc::default()
    };
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_kind[0] = MeasKind::Int64 as u8;

    let mut soa = PreaggSoaGran {
        ncells: 3,
        row_count: vec![4, 2, 3],
        dim_mask: 1,
        meas_mask: 1,
        ..PreaggSoaGran::default()
    };
    soa.dim_i64[0] = vec![10, 20, 10];
    soa.meas[0] = vec![
        make_int_measure(4, 100, 10, 40),
        make_int_measure(2, 50, 20, 30),
        make_int_measure(3, 60, 15, 25),
    ];

    let spec = GroupSpec::new(
        vec![KeySpec::i64_col(0)],
        vec![
            AggCallSpec::count_star(),
            AggCallSpec::sum(1, VecTag::I64),
            AggCallSpec::min(1, VecTag::I64),
            AggCallSpec::max(1, VecTag::I64),
        ],
    );
    let mut grp = AggGroup::new(spec)?;
    let plan = PreaggFoldPlan {
        key_dims: vec![0],
        agg_sources: vec![
            PreaggAggSource::RowCount { per_fact: false },
            PreaggAggSource::Measure {
                meas_idx: 0,
                per_fact: false,
            },
            PreaggAggSource::Measure {
                meas_idx: 0,
                per_fact: false,
            },
            PreaggAggSource::Measure {
                meas_idx: 0,
                per_fact: false,
            },
        ],
        enum_filter_hash: None,
    };
    let st = fold_soa_granule(&host, &cd, &soa, &plan, &mut grp)?;
    assert_eq!(st.cells_folded, 3);

    let rows = grp.finalize(&host)?;
    let by_k: BTreeMap<i64, (i64, i64, i64, i64)> = rows
        .into_iter()
        .filter_map(
            |r| match (&r.keys[0], &r.aggs[0], &r.aggs[1], &r.aggs[2], &r.aggs[3]) {
                (GroupVal::I64(k), GroupVal::I64(c), s, GroupVal::I64(mn), GroupVal::I64(mx)) => {
                    s.as_i64().map(|sv| (*k, (*c, sv, *mn, *mx)))
                }
                _ => None,
            },
        )
        .collect();
    assert_eq!(by_k.get(&10), Some(&(7, 160, 10, 40)));
    assert_eq!(by_k.get(&20), Some(&(2, 50, 20, 30)));

    // 2) AoS cells with SIFT_PCUBE_ELEM_ENUM, PreaggBins, and Live L0 overlay (add + delete).
    let h_wifi = enum_hash(b"wifi");
    let mut c_base = PreaggCell::empty_for_cube(&cd);
    c_base.hdr.row_count = 10;
    c_base.hdr.keys[0] = 100;
    c_base.measures[0] = make_int_measure(10, 500, 10, 90);
    c_base.fact_measures[0] = make_int_measure(10, 500, 10, 90);
    c_base.bins = Some(PreaggBins {
        n: [1, 2, 3, 2, 1],
        pad: 0,
    });
    c_base.fact_bins = c_base.bins;
    c_base.fact_count = 10;
    c_base.fact_enum = Some(PreaggElemEnum {
        hash: [h_wifi, 0, 0, 0],
        cnt: [6, 0, 0, 0],
    });

    let mut c_add = PreaggCell::empty_for_cube(&cd);
    c_add.hdr.row_count = 3;
    c_add.hdr.keys[0] = 100;
    c_add.measures[0] = make_int_measure(3, 150, 40, 60);
    c_add.fact_measures[0] = make_int_measure(3, 150, 40, 60);
    c_add.bins = Some(PreaggBins {
        n: [0, 1, 1, 0, 1],
        pad: 0,
    });
    c_add.fact_bins = c_add.bins;
    c_add.fact_count = 3;
    c_add.fact_enum = Some(PreaggElemEnum {
        hash: [h_wifi, 0, 0, 0],
        cnt: [2, 0, 0, 0],
    });

    let mut c_del = PreaggCell::empty_for_cube(&cd);
    c_del.hdr.row_count = 1;
    c_del.hdr.keys[0] = 100;
    c_del.measures[0] = make_int_measure(1, 50, 50, 50); // strictly interior -> exact subtract!
    c_del.fact_measures[0] = make_int_measure(1, 50, 50, 50);
    c_del.bins = Some(PreaggBins {
        n: [0, 0, 1, 0, 0],
        pad: 0,
    });
    c_del.fact_bins = c_del.bins;
    c_del.fact_count = 1;
    c_del.fact_enum = Some(PreaggElemEnum {
        hash: [h_wifi, 0, 0, 0],
        cnt: [1, 0, 0, 0],
    });

    let overlay = apply_live_preagg_overlay(&cd, &[c_base], &[c_add], &[c_del]);
    assert!(!overlay.needs_raw_fallback);
    assert_eq!(overlay.cells.len(), 1);
    assert_eq!(overlay.cells[0].hdr.row_count, 12);

    let bin_spec = GroupSpec::new(
        vec![KeySpec::i64_col(0)],
        vec![
            AggCallSpec::count_star(), // bins 0..2 + overflow bit 5
            AggCallSpec::count_star(), // enum count for "wifi"
        ],
    );
    let mut bgrp = AggGroup::new(bin_spec)?;
    let bplan = PreaggFoldPlan {
        key_dims: vec![0],
        agg_sources: vec![
            PreaggAggSource::BinMask {
                bin_mask: 0b0010_0011, // bin0 + bin1 + overflow(bit5)
                per_fact: false,
            },
            PreaggAggSource::ElemEnum {
                enum_hash: h_wifi,
                nonnull_only: false,
            },
        ],
        enum_filter_hash: Some(h_wifi),
    };
    let _ = fold_preagg_cells(&host, &cd, &overlay.cells, &bplan, &mut bgrp)?;
    let brows = bgrp.finalize(&host)?;
    assert_eq!(brows.len(), 1);
    // bins = [1, 3, 3, 2, 2], sum = 11, row_count = 12 -> overflow = 1; bin0(1)+bin1(3)+ovf(1) = 5
    assert_eq!(brows[0].aggs[0], GroupVal::I64(5));
    // wifi enum: 6 + 2 - 1 = 7
    assert_eq!(brows[0].aggs[1], GroupVal::I64(7));
    Ok(())
}

#[test]
fn map_preagg_hybrid_month_day_split_stitch_and_left_join_parity() -> Result<(), SiftError> {
    let host = MemHost::new();

    // Period 0: 2025-01-15 ..= 2025-04-10
    // Interior full months: Feb 2025 (m=301) and Mar 2025 (m=302) = 59 days.
    // Boundary edge days: Jan 15..=31 (17 days) + Apr 1..=10 (10 days) = 27 days (< 59!).
    let m_jan = (2025 - 2000) * 12;
    let jan1 = month_first_day(m_jan);
    let apr1 = month_first_day(m_jan + 3);
    let period = MapRangeSubSpan {
        lo: jan1 + 14, // Jan 15
        hi: apr1 + 9,  // Apr 10
        row: 0,
    };

    let split = split_range_dim_month_day(&[period]).ok_or_else(|| SiftError::Invariant {
        msg: "expected beneficial hybrid month/day split".to_owned(),
    })?;
    assert_eq!(split.interior_full_months, 2);
    assert_eq!(split.interior.len(), 1);
    assert_eq!(split.boundary.len(), 2);
    assert_eq!(split.boundary_days, 27);

    // Zone classification checks.
    let z_feb = SiftZone::from_ints(&[i64::from(month_first_day(m_jan + 1))], None);
    assert!(classify_range_zone(&split, &z_feb).prefer_month);
    let z_jan_edge = SiftZone::from_ints(&[i64::from(jan1 + 15), i64::from(jan1 + 20)], None);
    assert!(classify_range_zone(&split, &z_jan_edge).skip_month);
    let z_straddle = SiftZone::from_ints(&[i64::from(jan1 + 20), i64::from(apr1 + 5)], None);
    assert!(classify_range_zone(&split, &z_straddle).try_combine);

    // Build month-grain cells (Jan..Apr) and day-grain cells (edge days + interior day)
    // and verify stitching picks ONLY interior months + boundary days (zero double-count!).
    let mut cd = PreaggCubeDesc {
        ndims: 2, // dim 0 = time, dim 1 = entity_id
        nmeasures: 1,
        ..PreaggCubeDesc::default()
    };
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.dim_kind[1] = DimKind::Int64 as u8;
    cd.meas_kind[0] = MeasKind::Int64 as u8;

    let make_cell = |t: i64, ent: i64, cnt: u64, sum: i64| {
        let mut c = PreaggCell::empty_for_cube(&cd);
        c.hdr.row_count = cnt;
        c.hdr.keys[0] = t;
        c.hdr.keys[1] = ent;
        c.measures[0] = make_int_measure(cnt, sum, sum, sum);
        c
    };

    let month_cells = vec![
        make_cell(i64::from(m_jan), 1, 99, 9999), // Jan (partial) -> MUST skip!
        make_cell(i64::from(m_jan + 1), 1, 10, 1000), // Feb (full) -> kept!
        make_cell(i64::from(m_jan + 2), 2, 20, 2000), // Mar (full) -> kept!
        make_cell(i64::from(m_jan + 3), 1, 88, 8888), // Apr (partial) -> MUST skip!
    ];
    let day_cells = vec![
        make_cell(i64::from(jan1 + 10), 1, 5, 500), // Jan 11 (outside) -> MUST skip!
        make_cell(i64::from(jan1 + 20), 1, 3, 300), // Jan 21 (boundary) -> kept!
        make_cell(i64::from(month_first_day(m_jan + 1) + 5), 1, 7, 700), // Feb 6 (interior) -> MUST skip!
        make_cell(i64::from(apr1 + 5), 2, 4, 400), // Apr 6 (boundary) -> kept!
    ];
    assert_eq!(date_month(month_first_day(m_jan + 1) + 5), m_jan + 1);

    let stitched = stitch_month_day_cells(&split, 0, &month_cells, &day_cells);
    assert_eq!(stitched.len(), 4); // Feb + Mar + Jan21 + Apr6

    // Entity LEFT JOIN dim cache: entity 1 -> group 77, entity 2 -> missing (NULL).
    let mut dim_cache = MapDimLookupCache::new();
    dim_cache.insert_entity_i64(1, 77);
    let grp_spec = GroupSpec::new(
        vec![KeySpec::i64_col(0), KeySpec::i64_col(1)],
        vec![AggCallSpec::count_star(), AggCallSpec::sum(2, VecTag::I64)],
    );
    let mut grp = AggGroup::new(grp_spec)?;
    let _ = fold_stitched_month_day(
        &host,
        &cd,
        &stitched,
        Some(1),
        Some(&dim_cache),
        &[
            PreaggAggSource::RowCount { per_fact: false },
            PreaggAggSource::Measure {
                meas_idx: 0,
                per_fact: false,
            },
        ],
        &mut grp,
    )?;

    let rows = grp.finalize(&host)?;
    assert_eq!(rows.len(), 2);
    let mut found_77 = false;
    let mut found_null = false;
    for r in rows {
        match (&r.keys[1], &r.aggs[0], r.aggs[1].as_i64()) {
            (GroupVal::I64(77), GroupVal::I64(c), Some(s)) => {
                assert_eq!((*c, s), (13, 1300)); // Feb(10,1000) + Jan21(3,300)
                found_77 = true;
            }
            (GroupVal::Null, GroupVal::I64(c), Some(s)) => {
                assert_eq!((*c, s), (24, 2400)); // Mar(20,2000) + Apr6(4,400)
                found_null = true;
            }
            other => {
                return Err(SiftError::Invariant {
                    msg: format!("unexpected map_preagg row: {other:?}"),
                });
            }
        }
    }
    assert!(found_77 && found_null);
    Ok(())
}

#[test]
fn two_preagg_typestate_spine_oid_and_24_partition_shared_dim_cache() -> Result<(), SiftError> {
    // 1) Typestate builder prevents uninitialized elem_schema or range_dim on dead left-join dim!
    let dead_dim_err = TwoPreaggBuilder::new(0)
        .with_star_dims(vec![None]) // dead left-join dim at index 0!
        .with_range_dim(Some(RangeDimState {
            dim_idx: 0,
            periods: vec![(1, 10, 0)],
        }))
        .with_elem_schema(Box::new([VecTag::I64]))
        .with_spine_oid(SpineKeyKind::DATE_OID)
        .build();
    assert!(dead_dim_err.is_err());

    // 2) Exhaustive SpineKeyKind::from_oid prevents SVEC_I32 / SVEC_I64 width mismatches!
    let mut live_dim = StarDim::new(0, true);
    live_dim.insert_row(100, 42, b"hotel-a".as_slice());
    let mut ctx_ts = TwoPreaggBuilder::new(0)
        .with_star_dims(vec![Some(live_dim), None])
        .with_range_dim(Some(RangeDimState {
            dim_idx: 0,
            periods: vec![(1000, 2000, 7)],
        }))
        .with_elem_schema(Box::new([VecTag::I64, VecTag::Str]))
        .with_spine_oid(SpineKeyKind::TIMESTAMP_OID)
        .build()?;
    assert!(ctx_ts.star_dim(0).is_some());
    assert!(ctx_ts.star_dim(1).is_none());
    assert_eq!(ctx_ts.spine().kind(), SpineKeyKind::TimestampI64);
    ctx_ts.spine_mut().insert_i64(1_000_000, 5)?;

    // Passing ColData::I32 to a TimestampI64 spine MUST error cleanly!
    let wrong_i32 = ColVec::all_valid(ColData::I32(&[1000, 2000]), 2);
    assert!(ctx_ts.spine().probe_col(&wrong_i32).is_err());
    let right_i64 = ColVec::all_valid(ColData::I64(&[1_000_000, 999]), 2);
    assert_eq!(ctx_ts.spine().probe_col(&right_i64)?, vec![Some(5), None]);

    // And DateI32 spine rejects i64!
    let mut date_spine = SpineProbeCache::from_oid(SpineKeyKind::DATE_OID)?;
    date_spine.insert_i32(9000, 3)?;
    assert!(date_spine.probe_col(&right_i64).is_err());
    assert_eq!(
        date_spine.probe_col(&ColVec::all_valid(ColData::I32(&[9000]), 1))?,
        vec![Some(3)]
    );

    // 3) >20-partition (24 partitions!) SharedDimCache + differing SharedSelId + Arc<DerivedListPart>!
    let mut shared = TwoSharedScan::new();
    let live_ent = SiftConnStamp {
        lineage: 7,
        xmin: 100,
        reserved: 0,
    };
    let live_lkp = SiftConnStamp {
        lineage: 9,
        xmin: 200,
        reserved: 0,
    };

    let mut bindings = Vec::new();
    for p in 1u64..=24 {
        let part = Arc::new(DerivedListPart::new(
            p,
            live_ent,
            live_lkp,
            Arc::from([0u8; 8]),
        ));
        let binding = shared
            .bind_derived_part(part, 0, &live_ent, &live_lkp)
            .map_err(|v| SiftError::Invariant {
                msg: format!("unexpected MVCC reject {v:?}"),
            })?;
        bindings.push(binding);

        // Two arms on partition `p` with DIFFERENT selections (narrow vs wide)!
        let sel_narrow = shared.intern_selection(
            SharedSelSpec {
                part_gen: p,
                granule_id: 0,
                cube_idx: 0,
                pred_sig: 0xAA,
            },
            4,
            vec![0, 2],
        );
        let sel_wide = shared.intern_selection(
            SharedSelSpec {
                part_gen: p,
                granule_id: 0,
                cube_idx: 0,
                pred_sig: 0xBB,
            },
            4,
            vec![0, 1, 2, 3],
        );
        assert_ne!(sel_narrow, sel_wide);

        // Long (>12B) heap strings stored in OwnedColVec survive across all 24 partitions!
        let narrow_str = format!("narrow-partition-{p:02}-long-string-payload");
        let wide_str = format!("wide-partition-{p:02}-different-long-string");
        let v_narrow = OwnedColVec::from_str_options(&[Some(narrow_str.as_bytes()), None])?;
        let v_wide = OwnedColVec::from_str_options(&[
            Some(wide_str.as_bytes()),
            Some(b"row1-wide-payload-long".as_slice()),
        ])?;

        shared.dim_cache_mut().insert(
            SharedDimKey {
                part_gen: p,
                granule_id: 0,
                col_idx: 1,
                sel_id: sel_narrow,
            },
            v_narrow,
        );
        shared.dim_cache_mut().insert(
            SharedDimKey {
                part_gen: p,
                granule_id: 0,
                col_idx: 1,
                sel_id: sel_wide,
            },
            v_wide,
        );
    }

    // All 24 partitions (>16!) remain cached, ref-counted, non-dangling, and non-aliasing!
    assert_eq!(shared.cached_parts_len(), 24);
    assert_eq!(shared.dim_cache().len(), 48);
    for p in 1u64..=24 {
        let sel_narrow = shared.intern_selection(
            SharedSelSpec {
                part_gen: p,
                granule_id: 0,
                cube_idx: 0,
                pred_sig: 0xAA,
            },
            4,
            vec![0, 2],
        );
        let sel_wide = shared.intern_selection(
            SharedSelSpec {
                part_gen: p,
                granule_id: 0,
                cube_idx: 0,
                pred_sig: 0xBB,
            },
            4,
            vec![0, 1, 2, 3],
        );
        let cn = shared
            .dim_cache_mut()
            .get(SharedDimKey {
                part_gen: p,
                granule_id: 0,
                col_idx: 1,
                sel_id: sel_narrow,
            })
            .ok_or_else(|| SiftError::Invariant {
                msg: format!("missing narrow entry for part {p}"),
            })?;
        let cw = shared
            .dim_cache_mut()
            .get(SharedDimKey {
                part_gen: p,
                granule_id: 0,
                col_idx: 1,
                sel_id: sel_wide,
            })
            .ok_or_else(|| SiftError::Invariant {
                msg: format!("missing wide entry for part {p}"),
            })?;
        let mut s1 = Vec::new();
        let mut s2 = Vec::new();
        let mut tmp = [0u8; 12];
        assert_eq!(
            cn.as_col_vec(&mut s1).str_at(0, &mut tmp),
            Some(format!("narrow-partition-{p:02}-long-string-payload").as_bytes())
        );
        assert_eq!(
            cw.as_col_vec(&mut s2).str_at(0, &mut tmp),
            Some(format!("wide-partition-{p:02}-different-long-string").as_bytes())
        );
    }

    // MVCC stale check rejects mismatched stamp.
    let bad_part = Arc::new(DerivedListPart::new(
        99,
        SiftConnStamp {
            lineage: 7,
            xmin: 999,
            reserved: 0,
        },
        live_lkp,
        Arc::from([0u8; 8]),
    ));
    assert_eq!(
        shared
            .bind_derived_part(bad_part, 0, &live_ent, &live_lkp)
            .err(),
        Some(DerivedMvccVerdict::EntityStampMismatch)
    );

    // Parallel preagg worker absorption test.
    let host = MemHost::new();
    let gspec = GroupSpec::new(vec![KeySpec::i64_col(0)], vec![AggCallSpec::count_star()]);
    let mut leader = AggGroup::new(gspec.clone())?;
    let mut w1 = AggGroup::new(gspec.clone())?;
    let mut w2 = AggGroup::new(gspec)?;
    let mut b1 = sift_vec::ScanBatch::new(
        sift_vec::BatchSel::all(2),
        vec![sift_vec::BatchCol::ready(ColVec::all_valid(
            ColData::I64(&[1, 2]),
            2,
        ))],
    );
    let mut b2 = sift_vec::ScanBatch::new(
        sift_vec::BatchSel::all(2),
        vec![sift_vec::BatchCol::ready(ColVec::all_valid(
            ColData::I64(&[1, 3]),
            2,
        ))],
    );
    w1.update(&host, &mut b1, |_, _| Err(SiftError::Canceled))?;
    w2.update(&host, &mut b2, |_, _| Err(SiftError::Canceled))?;
    assert_eq!(
        merge_parallel_preagg_groups(&host, &mut leader, vec![w1, w2])?,
        2
    );
    let merged = leader.finalize(&host)?;
    assert_eq!(merged.len(), 3);
    assert_eq!(bindings.len(), 24);
    Ok(())
}
