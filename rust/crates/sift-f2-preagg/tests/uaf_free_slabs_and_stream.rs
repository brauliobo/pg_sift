#![forbid(unsafe_code)]

use std::sync::Arc;

use sift_f2_preagg::assemble::assemble_section;
use sift_f2_preagg::reader::{
    PartDict, PreaggPartReader, SharedDimCacheEntry, SharedPreaggScanCache,
};
use sift_f2_preagg::soa_pack::SoaPackOptions;
use sift_f2_preagg::spec::PreaggPlan;
use sift_f2_preagg::stream::{ColInput, PreaggStream};
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggCell, PreaggCubeDesc, SIFT_PAG_HAS_FLOAT, SIFT_PCUBE_ELEMENTS,
    SIFT_PCUBE_LIST, SIFT_PCUBE_PER_FACT, SIFT_PCUBE_ROLLUP_ELIDED,
};

fn build_single_part_pag2(part_idx: i64) -> Result<Arc<[u8]>, Box<dyn std::error::Error>> {
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 1;
    cd.meas_kind[0] = MeasKind::Int64 as u8;

    let mut cells = Vec::with_capacity(40);
    for g in 0..40i64 {
        let mut c = PreaggCell::empty_for_cube(&cd);
        c.hdr.row_count = 3;
        c.hdr.keys[0] = part_idx * 100 + g;
        c.measures[0].add_i64(part_idx * 1000 + g);
        c.measures[0].add_i64(part_idx * 1000 + g + 1);
        c.measures[0].add_i64(part_idx * 1000 + g + 2);
        cells.push(c);
    }
    let bytes = assemble_section(
        &[cd],
        &[Vec::new()],
        &[vec![cells]],
        0,
        &[],
        SoaPackOptions::default(),
    )?;
    Ok(Arc::from(bytes))
}

#[test]
fn arc_preagg_cell_slab_multi_arm_cache_overflow_has_zero_uaf()
-> Result<(), Box<dyn std::error::Error>> {
    // Regression test mirroring C commit `342e540bfb` (TwoSharedScan overflowing
    // `part_cache[16]`): parts 17..24 open transient per-arm readers that drop
    // immediately after reading, while their `Arc<PreaggCellSlab>` remains cached
    // and shared safely across query arms.
    let mut cache = SharedPreaggScanCache::new(16);
    let mut arm1_grans = Vec::new();

    for p in 0..24u64 {
        let bytes = build_single_part_pag2(p as i64)?;
        let dict = Arc::new(PartDict::from_strings([
            format!("p{p}_a"),
            format!("p{p}_b"),
        ]));
        cache.insert_dim_cache(
            p + 1,
            0,
            SharedDimCacheEntry {
                dict,
                codes: vec![0, 1],
            },
        );
        let gran = cache.read_granule_cached(p + 1, bytes, 2, 0, 0, 0, None)?;
        assert_eq!(gran.ncells(), 40);
        arm1_grans.push(gran);
        // `bytes` is dropped here; for p >= 16 the transient reader is also already dropped!
    }

    assert_eq!(cache.cached_parts_len(), 16);
    assert_eq!(cache.cached_granules_len(), 24);

    // Arm 2 reads all 24 parts again (including overflow parts 17..24) and receives
    // `Arc`-cloned handles to the exact same immutable slabs.
    for (p, arm1) in arm1_grans.iter().enumerate() {
        let dummy: Arc<[u8]> = Arc::from([]);
        let arm2 = cache.read_granule_cached((p as u64) + 1, dummy, 2, 0, 0, 0, None)?;
        let slab1 = arm1.cells.shared_slab().ok_or("arm1 missing shared slab")?;
        let slab2 = arm2.cells.shared_slab().ok_or("arm2 missing shared slab")?;
        assert!(Arc::ptr_eq(slab1, slab2));
        assert_eq!(arm2.slice().len(), 40);
        assert_eq!(arm2.slice()[0].hdr.keys[0], (p as i64) * 100);
        assert_eq!(
            arm2.slice()[0].measures[0].sum_i128(),
            i128::from((p as i64) * 3000 + 3)
        );
        let dim_entry = cache
            .get_dim_cache((p as u64) + 1, 0)
            .ok_or("missing shared dim cache")?;
        assert_eq!(dim_entry.dict.get(0), Some(format!("p{p}_a").as_bytes()));
    }

    // Even after dropping the entire `SharedPreaggScanCache`, arm1's `Arc<PreaggCellSlab>`
    // handles remain 100% live and readable with zero dangling references!
    drop(cache);
    for (p, arm1) in arm1_grans.iter().enumerate() {
        assert_eq!(arm1.slice()[39].hdr.keys[0], (p as i64) * 100 + 39);
        assert_eq!(arm1.slice()[39].hdr.row_count, 3);
    }

    Ok(())
}

#[test]
fn preagg_stream_spills_preserve_member_rows_and_cube_elems_without_uaf()
-> Result<(), Box<dyn std::error::Error>> {
    // Regression test mirroring C commit `c8c32de041` (`v2.c:922` `run_cx` reset UAF):
    // force multiple run spills with a tight `run_mem_cap`, and verify cumulative
    // `member_rows()` and `cube_elems()` remain valid before, across spills, and
    // after `finish()`, and match an unspilled build bit-for-bit.
    let mut cd0 = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 2,
        ..PreaggCubeDesc::default()
    };
    cd0.dim_leaf[0] = 0;
    cd0.dim_kind[0] = DimKind::Int64 as u8;
    cd0.meas_leaf[0] = 1;
    cd0.meas_kind[0] = MeasKind::Int64 as u8;
    cd0.meas_leaf[1] = 2;
    cd0.meas_kind[1] = MeasKind::F8 as u8;

    let mut cd1 = cd0;
    cd1.ndims = 0;
    cd1.dim_leaf[0] = 0;
    cd1.dim_kind[0] = 0;

    let mut plan = PreaggPlan {
        ncols: 3,
        packed_distinct: true,
        extrema_counts: true,
        ..PreaggPlan::default()
    };
    plan.add_cube(cd0, Vec::new())?;
    plan.add_cube(cd1, Vec::new())?;

    // Tiny run_mem_cap (4 KiB) forces multiple run spills while folding 300 rows across 3 granules
    let mut spilled = PreaggStream::begin(plan.clone(), 4096, SoaPackOptions::default())?;
    let mut unspilled = PreaggStream::begin(plan, 0, SoaPackOptions::default())?;

    for g in 0..3i64 {
        let keys: Vec<i64> = (0..100).map(|i| (i * 7 + g * 3) % 60).collect();
        let m_i64: Vec<i64> = (0..100).map(|i| g * 1000 + i * 5).collect();
        let m_f64: Vec<f64> = (0..100).map(|i| (i as f64) * 1.25).collect();
        let cols = [
            ColInput::Int64 {
                vals: &keys,
                isnull: None,
                scale: 0,
            },
            ColInput::Int64 {
                vals: &m_i64,
                isnull: None,
                scale: 0,
            },
            ColInput::Float64 {
                vals: &m_f64,
                isnull: None,
            },
        ];
        spilled.add_granule(&cols, 100, None)?;
        unspilled.add_granule(&cols, 100, None)?;
        assert_eq!(spilled.member_rows(), ((g + 1) * 100) as u64);
    }

    assert!(spilled.spilled_run_count() >= 2);
    let sec_spilled = spilled.finish()?;
    let sec_unspilled = unspilled.finish()?;

    assert_eq!(spilled.member_rows(), 300);
    assert_eq!(spilled.cube_elems(), &[300, 300]);
    assert_eq!(unspilled.member_rows(), 300);
    assert_eq!(unspilled.cube_elems(), &[300, 300]);

    let mut r_sp = PreaggPartReader::open_bytes(sec_spilled, 3, 0)?;
    let mut r_un = PreaggPartReader::open_bytes(sec_unspilled, 3, 0)?;
    for k in 0..2 {
        assert_eq!(
            r_sp.read_granule(k, 0)?.slice(),
            r_un.read_granule(k, 0)?.slice()
        );
    }
    Ok(())
}

#[test]
fn per_fact_rollup_elision_fills_transparently_on_read() -> Result<(), Box<dyn std::error::Error>> {
    let mut full_cd = PreaggCubeDesc {
        ndims: 2,
        nmeasures: 1,
        flags: SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST | SIFT_PCUBE_PER_FACT,
        ..PreaggCubeDesc::default()
    };
    full_cd.dim_leaf[0] = 0;
    full_cd.dim_kind[0] = DimKind::Int64 as u8;
    full_cd.dim_leaf[1] = 1;
    full_cd.dim_kind[1] = DimKind::Int64 as u8;
    full_cd.meas_leaf[0] = 2;
    full_cd.meas_kind[0] = MeasKind::F8 as u8;

    let mut roll_cd = full_cd;
    roll_cd.ndims = 1;
    roll_cd.dim_leaf[1] = 0;
    roll_cd.dim_kind[1] = 0;

    // 40 distinct key0 groups, 38 of which have a single child in cube 0 (elidable!)
    // and 2 of which have 2 children (must stay stored in rollup cube 1).
    let mut full_cells = Vec::new();
    let mut roll_cells = Vec::new();
    for k0 in 0..40i64 {
        let mut rcell = PreaggCell::empty_for_cube(&roll_cd);
        rcell.hdr.keys[0] = k0;
        let children = if k0 < 2 { 2i64 } else { 1i64 };
        for k1 in 0..children {
            let mut fc = PreaggCell::empty_for_cube(&full_cd);
            fc.hdr.row_count = 1;
            fc.hdr.keys[0] = k0;
            fc.hdr.keys[1] = k1;
            fc.measures[0].add_f8((k0 * 10 + k1) as f64, true);
            fc.fact_count = 1;
            fc.fact_measures[0].add_f8((k0 * 10 + k1) as f64, true);
            full_cells.push(fc);

            rcell.hdr.row_count += 1;
            rcell.measures[0].add_f8((k0 * 10 + k1) as f64, true);
            rcell.fact_count += 1;
            rcell.fact_measures[0].add_f8((k0 * 10 + k1) as f64, true);
        }
        roll_cells.push(rcell);
    }

    let sec = assemble_section(
        &[full_cd, roll_cd],
        &[Vec::new(), Vec::new()],
        &[vec![full_cells.clone()], vec![roll_cells.clone()]],
        SIFT_PAG_HAS_FLOAT,
        &[],
        SoaPackOptions::default(),
    )?;
    let mut reader = PreaggPartReader::open_bytes(sec, 3, 0)?;
    assert_ne!(reader.cubes()[1].flags & SIFT_PCUBE_ROLLUP_ELIDED, 0);
    assert_eq!(reader.read_granule(0, 0)?.slice(), full_cells.as_slice());
    assert_eq!(reader.read_granule(1, 0)?.slice(), roll_cells.as_slice());
    Ok(())
}
