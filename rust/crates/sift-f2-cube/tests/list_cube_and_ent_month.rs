mod common;

use common::TestLz4Host;
use sift_f2_cube::list_cube::{
    ListCubeBuilder, ListCubeReader, SLC_CELL_SIZE, SLC_GROUP_SIZE, SLC_HDR_SIZE, SLC_KEY_ENTRY_SIZE,
    SiftScopeListCubeGroup, SlcRangeSource, merge_list_cubes,
};

#[test]
fn slc1_list_cube_build_read_invalidate_and_merge() {
    let host = TestLz4Host::default();
    assert_eq!(SLC_GROUP_SIZE, 22);
    assert_eq!(SLC_HDR_SIZE, 64);
    assert_eq!(SLC_KEY_ENTRY_SIZE, 32);
    assert_eq!(SLC_CELL_SIZE, 96);

    let groups = [
        SiftScopeListCubeGroup {
            parent_leaf: 3,
            nstr: 2,
            nval: 1,
            complete: 1,
            str_leaf: [4, 5, 0],
            val_leaf: [6, 0],
            val_is_float: [1, 0],
        },
        SiftScopeListCubeGroup {
            parent_leaf: 8,
            nstr: 1,
            nval: 1,
            complete: 1,
            str_leaf: [9, 0, 0],
            val_leaf: [10, 0],
            val_is_float: [1, 0],
        },
    ];

    // Source 1
    let mut b1 = ListCubeBuilder::new(&groups);
    for i in 0..40 {
        let tag = if i % 2 == 0 { b"breakfast".as_slice() } else { b"pool".as_slice() };
        let sent = b"positive".as_slice();
        b1.add(0, 100, 312, &[Some(tag), Some(sent)], &[Some(4.5)]);
        b1.add(0, 200, 312, &[Some(tag), None], &[Some(3.0)]);
    }
    b1.add(1, 100, 312, &[Some(b"wifi")], &[Some(2.0)]);
    let slc1 = b1.finish(Some(&host)).unwrap().unwrap();

    // Source 2 (overlapping key 100 + new key 300; group 1 sees NaN -> invalidated!)
    let mut b2 = ListCubeBuilder::new(&groups);
    b2.add(0, 100, 312, &[Some(b"breakfast"), Some(b"positive")], &[Some(5.5)]);
    b2.add(0, 300, 313, &[Some(b"spa"), Some(b"neutral")], &[Some(4.0)]);
    b2.add(1, 100, 312, &[Some(b"wifi")], &[Some(f64::NAN)]); // invalidates group 1
    let slc2 = b2.finish(Some(&host)).unwrap().unwrap();

    let merged = merge_list_cubes(&[&slc1, &slc2], Some(&host)).unwrap().unwrap();
    let reader = ListCubeReader::open(&merged).unwrap();
    assert_eq!(reader.groups[0].complete, 1);
    assert_eq!(reader.groups[1].complete, 0); // ANDed across sources!
    let dict = reader.read_dict().unwrap();
    assert!(dict.iter().any(|s| s.as_slice() == b"breakfast"));
    assert!(dict.iter().any(|s| s.as_slice() == b"spa"));

    let cells_100 = reader.read_key(100, Some(&host)).unwrap();
    assert_eq!(cells_100.len(), 2); // breakfast + pool for group 0 (group 1 dropped)
    let bf_id = dict.iter().position(|s| s == b"breakfast").unwrap() as i32;
    let bf_cell = cells_100.iter().find(|c| c.str_id[0] == bf_id).unwrap();
    assert_eq!(bf_cell.elem_count, 21); // 20 from src1 + 1 from src2
    assert_eq!(bf_cell.val_count[0], 21);
    assert!((bf_cell.val_sum[0] - (20.0 * 4.5 + 5.5)).abs() < 1e-9);
    assert!((bf_cell.val_min[0] - 4.5).abs() < 1e-9);
    assert!((bf_cell.val_max[0] - 5.5).abs() < 1e-9);

    let cells_300 = reader.read_key(300, Some(&host)).unwrap();
    assert_eq!(cells_300.len(), 1);
    assert_eq!(cells_300[0].month, 313);
}

#[test]
fn slc2_day_bucketed_per_fact_and_merge() {
    let host = TestLz4Host::default();
    let groups = [SiftScopeListCubeGroup {
        parent_leaf: 3,
        nstr: 3,
        nval: 1,
        complete: 1,
        str_leaf: [4, 5, 6],
        val_leaf: [7, 0],
        val_is_float: [1, 0],
    }];

    let mut b1 = ListCubeBuilder::new(&groups);
    b1.set_day_bucketed(true);
    b1.set_group_bins(0, 0, [6.0, 8.0]);
    // Fact 1 (member 10, day 100): two elements in same (G0, S0) with vals 5.0 and 7.0 -> fact avg = 6.0 (bin 1: ==6.0)
    b1.add_fact(
        0,
        10,
        101,
        100,
        &[[Some(b"G0"), Some(b"S0"), Some(b"pos")], [Some(b"G0"), Some(b"S0"), Some(b"neg")]],
        &[[Some(5.0), None], [Some(7.0), None]],
    );
    // Fact 2 (member 102, day 101): (G0, S0, pos, 9.0) -> fact avg = 9.0 (bin 4: >8.0)
    b1.add_fact(0, 10, 102, 101, &[[Some(b"G0"), Some(b"S0"), Some(b"pos")]], &[[Some(9.0), None]]);
    let s1 = b1.finish(Some(&host)).unwrap().unwrap();

    let mut b2 = ListCubeBuilder::new(&groups);
    b2.set_day_bucketed(true);
    b2.set_group_bins(0, 0, [6.0, 8.0]);
    // Fact 3 (member 101 again, day 101): (G0, S0, pos, 7.0) -> fact avg = 7.0 (bin 2: (6,8))
    b2.add_fact(0, 10, 101, 101, &[[Some(b"G0"), Some(b"S0"), Some(b"pos")]], &[[Some(7.0), None]]);
    let s2 = b2.finish(Some(&host)).unwrap().unwrap();

    let merged = merge_list_cubes(&[&s1, &s2], Some(&host)).unwrap().unwrap();
    let r = ListCubeReader::open(&merged).unwrap();
    assert!(r.is_day_bucketed());
    assert!(r.has_per_fact());
    let pg = r.pf_groups().unwrap();
    assert_eq!(pg[0].val_has_null[0], 0);
    assert_eq!(pg[0].has_bins[0], 1);
    assert_eq!(pg[0].bin_cut[0], [6.0, 8.0]);

    let pk = r.read_pf_key(10, Some(&host)).unwrap().unwrap();
    assert_eq!(pk.members, vec![101, 102]);
    // Mask 0b011 = (G0, S0) across days 100 and 101:
    let m011: Vec<_> = pk.cells.iter().filter(|c| c.str_mask == 0b011).collect();
    assert_eq!(m011.len(), 2);
    let total_facts: u64 = m011.iter().map(|c| c.fact_count).sum();
    let total_vsum: f64 = m011.iter().map(|c| c.val_fact_sum[0]).sum();
    let total_vcnt: u64 = m011.iter().map(|c| c.val_fact_count[0]).sum();
    assert_eq!(total_facts, 3);
    assert_eq!(total_vcnt, 3);
    assert!((total_vsum - (6.0 + 9.0 + 7.0)).abs() < 1e-9);
}

#[test]
fn slc2_merge_intersects_optional_lookup_group_and_preserves_kind_on_invalidate() {
    let host = TestLz4Host::default();
    let raw = SiftScopeListCubeGroup {
        parent_leaf: 3,
        nstr: 2,
        nval: 1,
        complete: 1,
        str_leaf: [4, 5, 0],
        val_leaf: [6, 0],
        val_is_float: [1, 0],
    };
    let lookup = SiftScopeListCubeGroup {
        parent_leaf: 3,
        nstr: 2,
        nval: 1,
        complete: 3, // complete (1) | list_lookup (2)
        str_leaf: [4, 5, 0],
        val_leaf: [6, 0],
        val_is_float: [1, 0],
    };

    // Case 1: source 1 has [raw, lookup], source 2 has only [raw] -> intersect to [raw].
    let mut b1 = ListCubeBuilder::new(&[raw, lookup]);
    b1.set_day_bucketed(true);
    b1.add_fact(0, 10, 101, 100, &[[Some(b"dining"), Some(b"breakfast"), None]], &[[Some(8.0), None]]);
    b1.add_fact(1, 10, 101, 100, &[[Some(b"food_drink"), Some(b"breakfast"), None]], &[[Some(8.0), None]]);
    let s1 = b1.finish(Some(&host)).unwrap().unwrap();

    let mut b2 = ListCubeBuilder::new(&[raw]);
    b2.set_day_bucketed(true);
    b2.add_fact(0, 10, 102, 100, &[[Some(b"dining"), Some(b"breakfast"), None]], &[[Some(6.0), None]]);
    let s2 = b2.finish(Some(&host)).unwrap().unwrap();

    let merged = merge_list_cubes(&[&s1, &s2], Some(&host)).unwrap().unwrap();
    let r = ListCubeReader::open(&merged).unwrap();
    assert_eq!(r.groups.len(), 1);
    assert_eq!(r.groups[0].complete, 1);
    let pk = r.read_pf_key(10, Some(&host)).unwrap().unwrap();
    assert_eq!(pk.members, vec![101, 102]);
    let m011: Vec<_> = pk.cells.iter().filter(|c| c.str_mask == 0b011).collect();
    assert_eq!(m011.len(), 1);
    assert_eq!(m011[0].fact_count, 2);
    assert!((m011[0].val_fact_sum[0] - 14.0).abs() < 1e-9);

    // Case 2: source 3 invalidates its lookup group (bit 1 preserved -> complete == 2);
    // merging with source 1 succeeds and marks lookup group incomplete while keeping raw.
    let mut b3 = ListCubeBuilder::new(&[raw, lookup]);
    b3.set_day_bucketed(true);
    b3.add_fact(0, 10, 103, 100, &[[Some(b"dining"), Some(b"breakfast"), None]], &[[Some(10.0), None]]);
    b3.invalidate(1);
    let s3 = b3.finish(Some(&host)).unwrap().unwrap();

    let merged2 = merge_list_cubes(&[&s1, &s3], Some(&host)).unwrap().unwrap();
    let r2 = ListCubeReader::open(&merged2).unwrap();
    assert_eq!(r2.groups.len(), 2);
    assert!(r2.groups[0].is_complete());
    assert!(!r2.groups[1].is_complete());
    assert_eq!(r2.groups[1].complete, 2);
}

#[test]
fn slc2_spill_matches_in_memory_and_isolates_group_dicts() {
    let host = TestLz4Host::default();
    let groups = [
        SiftScopeListCubeGroup {
            parent_leaf: 3,
            nstr: 3,
            nval: 1,
            complete: 1,
            str_leaf: [4, 5, 6],
            val_leaf: [7, 0],
            val_is_float: [1, 0],
        },
        SiftScopeListCubeGroup {
            parent_leaf: 3,
            nstr: 3,
            nval: 1,
            complete: 3, // complete (1) | list_lookup (2)
            str_leaf: [4, 5, 6],
            val_leaf: [7, 0],
            val_is_float: [1, 0],
        },
    ];

    let mut b_mem = ListCubeBuilder::new(&groups);
    b_mem.set_day_bucketed(true);
    b_mem.set_group_bins(0, 0, [6.0, 8.0]);
    b_mem.set_group_bins(1, 0, [6.0, 8.0]);

    let mut b_spill = ListCubeBuilder::new(&groups);
    b_spill.set_day_bucketed(true);
    b_spill.set_group_bins(0, 0, [6.0, 8.0]);
    b_spill.set_group_bins(1, 0, [6.0, 8.0]);
    b_spill.set_spill_cells(24);

    // Feed interleaved scope keys across multiple days so spills split keys across runs.
    for i in 0..200i64 {
        let sk = 10 + (i % 7);
        let mid = 100 + (i % 13);
        let day = 20000 + (i % 9) as i32;
        let c0 = format!("C{}", i % 4);
        let s0 = format!("S{}", i % 3);
        let t0 = if i % 2 == 0 { "pos" } else { "neg" };
        let v0 = 4.5 + (i % 6) as f64;
        let elems = [
            [Some(c0.as_bytes()), Some(s0.as_bytes()), Some(t0.as_bytes())],
            [Some(b"C0".as_slice()), Some(b"S0".as_slice()), Some(b"pos".as_slice())],
        ];
        let vals = [[Some(v0), None], [Some(v0 + 1.0), None]];
        b_mem.add_fact(0, sk, mid, day, &elems, &vals);
        b_spill.add_fact(0, sk, mid, day, &elems, &vals);

        let mc0 = format!("M{}", i % 2);
        let ms0 = format!("MS{}", i % 2);
        let melems = [[Some(mc0.as_bytes()), Some(ms0.as_bytes()), Some(t0.as_bytes())]];
        let mvals = [[Some(v0), None]];
        b_mem.add_fact(1, sk, mid, day, &melems, &mvals);
        b_spill.add_fact(1, sk, mid, day, &melems, &mvals);
    }

    let raw_mem = b_mem.finish(Some(&host)).unwrap().unwrap();
    let raw_spill = b_spill.finish(Some(&host)).unwrap().unwrap();

    let r_mem = ListCubeReader::open(&raw_mem).unwrap();
    let r_spill = ListCubeReader::open(&raw_spill).unwrap();
    assert_eq!(r_mem.groups, r_spill.groups);
    assert_eq!(r_mem.hdr.nkeys, r_spill.hdr.nkeys);
    assert_eq!(r_mem.read_dict().unwrap(), r_spill.read_dict().unwrap());
    for sk in 10..17 {
        let cm = r_mem.read_key(sk, Some(&host)).unwrap();
        let cs = r_spill.read_key(sk, Some(&host)).unwrap();
        assert_eq!(cm.len(), cs.len());
        for (a, b) in cm.iter().zip(cs.iter()) {
            assert_eq!(a.group_idx, b.group_idx);
            assert_eq!(a.month, b.month);
            assert_eq!(a.str_id, b.str_id);
            assert_eq!(a.elem_count, b.elem_count);
            assert_eq!(a.val_count, b.val_count);
            assert!((a.val_sum[0] - b.val_sum[0]).abs() < 1e-9);
            assert!((a.val_min[0] - b.val_min[0]).abs() < 1e-9);
            assert!((a.val_max[0] - b.val_max[0]).abs() < 1e-9);
        }
        let pm = r_mem.read_pf_key(sk, Some(&host)).unwrap().unwrap();
        let ps = r_spill.read_pf_key(sk, Some(&host)).unwrap().unwrap();
        assert_eq!(pm.members, ps.members);
        assert_eq!(pm.cells.len(), ps.cells.len());
        for (a, b) in pm.cells.iter().zip(ps.cells.iter()) {
            assert_eq!(a.group_idx, b.group_idx);
            assert_eq!(a.str_mask, b.str_mask);
            assert_eq!(a.day, b.day);
            assert_eq!(a.str_id, b.str_id);
            assert_eq!(a.fact_count, b.fact_count);
            assert_eq!(a.val_fact_count, b.val_fact_count);
            assert!((a.val_fact_sum[0] - b.val_fact_sum[0]).abs() < 1e-9);
            assert_eq!(a.val_fact_bins, b.val_fact_bins);
            assert_eq!(a.member_ords, b.member_ords);
        }
    }

    // Per-group dictionary isolation: overflowing group 0 must not invalidate group 1.
    let mut b_iso = ListCubeBuilder::new(&groups);
    b_iso.set_day_bucketed(true);
    b_iso.add_fact(1, 10, 101, 20000, &[[Some(b"M0"), Some(b"MS0"), Some(b"pos")]], &[[Some(7.5), None]]);
    for i in 0..65_540u32 {
        let s = format!("u{i}");
        b_iso.add_fact(0, 10, 101, 20000, &[[Some(s.as_bytes()), None, None]], &[[Some(5.0), None]]);
    }
    let iso_bytes = b_iso.finish(Some(&host)).unwrap().unwrap();
    let r_iso = ListCubeReader::open(&iso_bytes).unwrap();
    assert!(!r_iso.groups[0].is_complete());
    assert!(r_iso.groups[1].is_complete());
    let dict = r_iso.read_dict().unwrap();
    assert_eq!(dict.len(), 3); // Only group 1's strings ("M0", "MS0", "pos")!
    let c10 = r_iso.read_key(10, Some(&host)).unwrap();
    assert_eq!(c10.len(), 1);
    assert_eq!(c10[0].group_idx, 1);
}

#[test]
fn slc2_dim_trailer_roundtrip_spill_and_merge() {
    use sift_f2_cube::list_cube_dim::{SLCD_KIND_INT, SLCD_KIND_TEXT, SiftScopeListCubeDimDesc, SlcDimVal};

    let host = TestLz4Host::default();
    let g = SiftScopeListCubeGroup {
        parent_leaf: 1,
        nstr: 2,
        nval: 1,
        complete: 1,
        str_leaf: [2, 3, 0],
        val_leaf: [4, 0],
        val_is_float: [1, 0],
    };
    let dims = [
        SiftScopeListCubeDimDesc { dim_idx: 0, dim_kind: SLCD_KIND_INT, complete: 1, pad: 0, leaf: 10 },
        SiftScopeListCubeDimDesc { dim_idx: 1, dim_kind: SLCD_KIND_TEXT, complete: 1, pad: 0, leaf: 11 },
    ];

    let mut b1 = ListCubeBuilder::new(&[g]);
    b1.set_day_bucketed(true);
    b1.set_group_bins(0, 0, [6.0, 8.0]);
    b1.set_spill_cells(2);
    b1.configure_dims(&dims);
    b1.add_fact_with_dims(
        0,
        10,
        1,
        100,
        &[[Some(b"C0"), Some(b"S0"), None]],
        &[[Some(7.0), None]],
        &[(0, SlcDimVal::Int(Some(42))), (1, SlcDimVal::Text(Some(b"alpha")))],
    );
    b1.add_fact_with_dims(
        0,
        10,
        2,
        100,
        &[[Some(b"C0"), Some(b"S0"), None]],
        &[[Some(9.0), None]],
        &[(0, SlcDimVal::Int(None)), (1, SlcDimVal::Text(None))],
    );
    let s1 = b1.finish(Some(&host)).unwrap().unwrap();

    let r1 = ListCubeReader::open(&s1).unwrap();
    assert!(r1.has_per_fact());
    assert!(r1.has_dim());
    assert_eq!(r1.dim_descs().unwrap().len(), 2);
    assert_eq!(r1.read_dim_dict().unwrap(), vec![b"alpha".to_vec()]);
    assert_eq!(r1.read_dim_elem_key(10, Some(&host)).unwrap().len(), 4);
    let pf = r1.read_dim_pf_key(10, Some(&host)).unwrap().unwrap();
    assert_eq!(pf.members, vec![1, 2]);
    assert!(!pf.cells.is_empty());

    let mut b2 = ListCubeBuilder::new(&[g]);
    b2.set_day_bucketed(true);
    b2.set_group_bins(0, 0, [6.0, 8.0]);
    b2.configure_dims(&dims);
    b2.add_fact_with_dims(
        0,
        10,
        3,
        100,
        &[[Some(b"C0"), Some(b"S0"), None]],
        &[[Some(5.0), None]],
        &[(0, SlcDimVal::Int(Some(42))), (1, SlcDimVal::Text(Some(b"beta")))],
    );
    let s2 = b2.finish(Some(&host)).unwrap().unwrap();

    let merged = merge_list_cubes(&[s1.as_slice(), s2.as_slice()], Some(&host)).unwrap().unwrap();
    let rm = ListCubeReader::open(&merged).unwrap();
    assert!(rm.has_dim());
    assert_eq!(rm.read_dim_dict().unwrap().len(), 2);
    let mpf = rm.read_dim_pf_key(10, Some(&host)).unwrap().unwrap();
    assert_eq!(mpf.members, vec![1, 2, 3]);
}

#[test]
fn slc_range_source_reads_only_requested_key() {
    use core::cell::Cell;
    use sift_f2_cube::list_cube_dim::{SLCD_KIND_INT, SiftScopeListCubeDimDesc, SlcDimVal};
    struct CountingSlice<'a> {
        buf: &'a [u8],
        bytes_read: Cell<u64>,
    }
    impl SlcRangeSource for &CountingSlice<'_> {
        fn len(&self) -> u64 {
            self.buf.len() as u64
        }
        fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), sift_host::SiftError> {
            self.bytes_read.set(self.bytes_read.get() + dst.len() as u64);
            self.buf.read_at(off, dst)
        }
    }

    let host = TestLz4Host::default();
    let g = SiftScopeListCubeGroup {
        parent_leaf: 1,
        nstr: 2,
        nval: 1,
        complete: 1,
        str_leaf: [2, 3, 0],
        val_leaf: [4, 0],
        val_is_float: [1, 0],
    };
    let dims = [SiftScopeListCubeDimDesc { dim_idx: 0, dim_kind: SLCD_KIND_INT, complete: 1, pad: 0, leaf: 5 }];
    let mut b = ListCubeBuilder::new(&[g]);
    b.set_day_bucketed(true);
    b.set_group_bins(0, 0, [6.0, 8.0]);
    b.configure_dims(&dims);
    for sk in 1..=40i64 {
        for day in 1..=30i32 {
            let cat = format!("C{}", (sk + i64::from(day)) % 6);
            let sub = format!("S{}", (sk * 3 + i64::from(day)) % 4);
            b.add_fact_with_dims(
                0,
                sk,
                sk * 10 + i64::from(day % 2),
                day,
                &[[Some(cat.as_bytes()), Some(sub.as_bytes()), None]],
                &[[Some(5.0 + f64::from(day % 5)), None]],
                &[(0, SlcDimVal::Int(Some(100 + i64::from(day % 3))))],
            );
        }
    }
    let raw = b.finish(Some(&host)).unwrap().unwrap();
    let src = CountingSlice { buf: &raw, bytes_read: Cell::new(0) };
    let r = ListCubeReader::open_source(&src).unwrap();
    assert!(src.bytes_read.get() < 512, "open_source read {} bytes", src.bytes_read.get());
    let _dict = r.read_dict().unwrap();
    let _dim_dict = r.read_dim_dict().unwrap();
    let cells = r.read_key(17, Some(&host)).unwrap();
    let pf = r.read_pf_key(17, Some(&host)).unwrap().unwrap();
    let de = r.read_dim_elem_key(17, Some(&host)).unwrap();
    let dp = r.read_dim_pf_key(17, Some(&host)).unwrap().unwrap();
    assert!(!cells.is_empty() && !pf.cells.is_empty() && !de.is_empty() && !dp.cells.is_empty());
    assert!(
        src.bytes_read.get() * 10 < raw.len() as u64,
        "1-key read touched {} bytes out of {} total",
        src.bytes_read.get(),
        raw.len()
    );
}
