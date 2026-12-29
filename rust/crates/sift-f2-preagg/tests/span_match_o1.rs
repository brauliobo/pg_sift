#![forbid(unsafe_code)]

use sift_f2_preagg::soa_read::soa_gran_unpack_projected_into;
use sift_f2_preagg::wire::{DimKind, MeasKind, PreaggCell, PreaggCubeDesc};
use sift_f2_preagg::{
    DimBound, PreaggReadSpec, soa_decode_planned_blocks_into, soa_gran_pack, soa_plan_blocks,
};

fn linear_key_matches(key: i64, uns: bool, b: &DimBound) -> bool {
    if b.has_lo
        && if uns {
            (key as u64) < (b.lo as u64)
        } else {
            key < b.lo
        }
    {
        return false;
    }
    if b.has_hi
        && if uns {
            (key as u64) > (b.hi as u64)
        } else {
            key > b.hi
        }
    {
        return false;
    }
    if !b.spans.is_empty() {
        return b.spans.iter().any(|&(slo, shi)| {
            let lo_ok = if uns {
                (key as u64) >= (slo as u64)
            } else {
                key >= slo
            };
            let hi_ok = if uns {
                (key as u64) <= (shi as u64)
            } else {
                key <= shi
            };
            lo_ok && hi_ok
        });
    }
    true
}

fn linear_cell_matches(cd: &PreaggCubeDesc, cell: &PreaggCell, spec: &PreaggReadSpec) -> bool {
    for d in 0..usize::from(cd.ndims) {
        if (spec.bound_mask & (1u16 << d)) == 0 {
            continue;
        }
        let b = &spec.dim_bound[d];
        let is_null = (cell.hdr.dim_null_mask & (1u16 << d)) != 0;
        if b.require_null {
            if !is_null {
                return false;
            }
            continue;
        }
        if is_null {
            if b.require_nonnull {
                return false;
            }
            continue;
        }
        let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
        if !linear_key_matches(cell.hdr.keys[d], uns, b) {
            return false;
        }
    }
    true
}

fn make_cube(dim0_kind: DimKind, dim1_kind: DimKind, dim2_kind: DimKind) -> PreaggCubeDesc {
    let mut cd = PreaggCubeDesc {
        ndims: 3,
        nmeasures: 1,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = dim0_kind as u8;
    cd.dim_leaf[1] = 1;
    cd.dim_kind[1] = dim1_kind as u8;
    cd.dim_leaf[2] = 2;
    cd.dim_kind[2] = dim2_kind as u8;
    cd.meas_leaf[0] = 3;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    cd
}

fn make_cells(cd: &PreaggCubeDesc, lead_keys: &[i64], per_lead: usize) -> Vec<PreaggCell> {
    let mut cells = Vec::with_capacity(lead_keys.len() * per_lead);
    for (ei, &k0) in lead_keys.iter().enumerate() {
        for sub in 0..per_lead {
            let mut c = PreaggCell::empty_for_cube(cd);
            c.hdr.row_count = (sub as u64) + 1;
            c.hdr.keys[0] = k0;
            if (ei + sub) % 13 == 0 {
                c.hdr.dim_null_mask |= 1u16 << 1;
            } else {
                // Mix low and high-bit unsigned values when dim 1 is Dict32.
                c.hdr.keys[1] = if sub % 2 == 0 {
                    (ei as i64) * 3 + (sub as i64)
                } else {
                    (0x8000_0000u64 + ((ei as u64) * 5 + (sub as u64))) as i64
                };
            }
            c.hdr.keys[2] = 19_000 + ((ei * 7 + sub) % 400) as i64;
            c.measures[0].add_i64((ei as i64) * 100 + (sub as i64));
            cells.push(c);
        }
    }
    cells
}

fn assert_spec_matches_linear(
    cd: &PreaggCubeDesc,
    cells: &[PreaggCell],
    wire: &[u8],
    full_aos: &[u8],
    spec: &PreaggReadSpec,
) -> Result<(usize, u32, u32), sift_host::SiftError> {
    let csize = cd.cell_size();
    let expected: Vec<u8> = cells
        .iter()
        .enumerate()
        .filter(|(_, c)| linear_cell_matches(cd, c, spec))
        .flat_map(|(i, _)| full_aos[i * csize..(i + 1) * csize].iter().copied())
        .collect();
    let expected_ncells = expected.len() / csize;

    // 1. Full-wire projected AoS decode (exercises filter_blocks + block_matches + prefilter_block_dims).
    let mut filt_aos = Vec::new();
    let filt_res = soa_gran_unpack_projected_into(cd, wire, Some(spec), |n| {
        filt_aos.resize(n, 0);
        Some(&mut filt_aos)
    })?;
    assert_eq!(filt_res.ncells, expected_ncells);
    assert_eq!(&filt_aos[..filt_res.ncells * csize], expected.as_slice());

    // 2. Selective planned micro-block decode (exercises soa_plan_blocks + decode_aos_blocks_into).
    let peek = soa_plan_blocks(cd, &wire[..wire.len().min(16)], wire.len() as u64, spec)?;
    let hdr_len = if peek.verdict.need_bytes > 0 {
        peek.verdict.need_bytes as usize
    } else {
        wire.len()
    };
    let plan = soa_plan_blocks(cd, &wire[..hdr_len], wire.len() as u64, spec)?;
    let payload_off = plan.payload_off as usize;
    let blk_slices: Vec<&[u8]> = plan
        .kept_blocks
        .iter()
        .map(|kb| {
            let s = payload_off + kb.block_off as usize;
            &wire[s..s + kb.block_len as usize]
        })
        .collect();
    let mut planned_aos = Vec::new();
    let planned_res = soa_decode_planned_blocks_into(cd, &plan, &blk_slices, Some(spec), |n| {
        planned_aos.resize(n, 0);
        Some(&mut planned_aos)
    })?;
    assert_eq!(planned_res.ncells, expected_ncells);
    assert_eq!(
        &planned_aos[..planned_res.ncells * csize],
        expected.as_slice()
    );
    Ok((
        expected_ncells,
        plan.verdict.blocks_pruned,
        plan.verdict.blocks_total,
    ))
}

#[test]
fn point_spans_100_plus_signed_and_unsigned_sorted_and_unsorted_match_linear()
-> Result<(), sift_host::SiftError> {
    // Signed lead dim (Int64) including negative keys, zero, and Fibonacci hash sentinel.
    let cd_signed = make_cube(DimKind::Int64, DimKind::Dict32, DimKind::TsDay);
    let mut signed_keys: Vec<i64> = (-120..140).map(|x| x * 7).collect();
    signed_keys.push(0x9E37_79B9_7F4A_7C15u64 as i64);
    signed_keys.sort_unstable();
    let cells_s = make_cells(&cd_signed, &signed_keys, 3);
    let mut wire_s = Vec::new();
    soa_gran_pack(&cd_signed, &cells_s, true, &mut wire_s);
    let mut full_s = Vec::new();
    soa_gran_unpack_projected_into(&cd_signed, &wire_s, None, |n| {
        full_s.resize(n, 0);
        Some(&mut full_s)
    })?;

    // 115 point spans (sorted) including negative, 0, and sentinel collision.
    let mut sorted_spans: Vec<(i64, i64)> = (-55..58).map(|x| (x * 14, x * 14)).collect();
    sorted_spans.push((0, 0));
    sorted_spans.push((0x9E37_79B9_7F4A_7C15u64 as i64, 0x9E37_79B9_7F4A_7C15u64 as i64));
    sorted_spans.sort_unstable();
    assert!(sorted_spans.len() >= 111);

    let mut spec_sorted = PreaggReadSpec {
        bound_mask: 0b001,
        ..PreaggReadSpec::default()
    };
    spec_sorted.dim_bound[0] = DimBound {
        has_lo: true,
        has_hi: true,
        lo: sorted_spans.first().unwrap().0,
        hi: sorted_spans.last().unwrap().1,
        require_nonnull: true,
        spans: sorted_spans.clone(),
        ..DimBound::default()
    };
    let (n_sorted, pruned_s, total_s) =
        assert_spec_matches_linear(&cd_signed, &cells_s, &wire_s, &full_s, &spec_sorted)?;
    assert!(n_sorted > 0 && n_sorted < cells_s.len());
    assert!(total_s > 1);
    let _ = pruned_s;

    // Unsorted + duplicate point spans (reversed/shuffled deterministically).
    let mut unsorted_spans = sorted_spans.clone();
    unsorted_spans.reverse();
    unsorted_spans.push(sorted_spans[10]);
    unsorted_spans.push(sorted_spans[50]);
    let mut spec_unsorted = spec_sorted.clone();
    spec_unsorted.dim_bound[0].spans = unsorted_spans;
    let (n_unsorted, _, _) =
        assert_spec_matches_linear(&cd_signed, &cells_s, &wire_s, &full_s, &spec_unsorted)?;
    assert_eq!(n_unsorted, n_sorted);

    // Unsigned lead dim (Dict32) with values straddling the i64 sign bit.
    let cd_uns = make_cube(DimKind::Dict32, DimKind::Dict32, DimKind::TsDay);
    let mut uns_keys: Vec<i64> = (0..130u64)
        .map(|i| i * 3)
        .chain((0..130u64).map(|i| 0x8000_0000u64 + i * 3))
        .map(|v| v as i64)
        .collect();
    uns_keys.sort_unstable_by_key(|&k| k as u64);
    let cells_u = make_cells(&cd_uns, &uns_keys, 3);
    let mut wire_u = Vec::new();
    soa_gran_pack(&cd_uns, &cells_u, true, &mut wire_u);
    let mut full_u = Vec::new();
    soa_gran_unpack_projected_into(&cd_uns, &wire_u, None, |n| {
        full_u.resize(n, 0);
        Some(&mut full_u)
    })?;

    // 120 unsigned point spans straddling 0..0x8000_0200 (both sorted and unsorted).
    let uns_spans_sorted: Vec<(i64, i64)> = (0..60u64)
        .map(|i| (i * 6) as i64)
        .chain((0..60u64).map(|i| (0x8000_0000u64 + i * 6) as i64))
        .map(|v| (v, v))
        .collect();
    let mut uns_spans_unsorted = uns_spans_sorted.clone();
    uns_spans_unsorted.reverse();

    for spans in [uns_spans_sorted, uns_spans_unsorted] {
        let mut spec_u = PreaggReadSpec {
            bound_mask: 0b001,
            ..PreaggReadSpec::default()
        };
        spec_u.dim_bound[0] = DimBound {
            has_lo: true,
            has_hi: true,
            lo: 0,
            hi: (0x8000_0000u64 + 60 * 6) as i64,
            require_nonnull: true,
            spans,
            ..DimBound::default()
        };
        let (nu, _, _) = assert_spec_matches_linear(&cd_uns, &cells_u, &wire_u, &full_u, &spec_u)?;
        assert!(nu > 0 && nu < cells_u.len());
    }
    Ok(())
}

#[test]
fn mixed_point_and_range_spans_and_multidim_ordering_match_linear()
-> Result<(), sift_host::SiftError> {
    let cd = make_cube(DimKind::Int64, DimKind::Dict32, DimKind::TsDay);
    let lead_keys: Vec<i64> = (-50..350).collect();
    let cells = make_cells(&cd, &lead_keys, 4);
    let mut wire = Vec::new();
    soa_gran_pack(&cd, &cells, true, &mut wire);
    let mut full_aos = Vec::new();
    soa_gran_unpack_projected_into(&cd, &wire, None, |n| {
        full_aos.resize(n, 0);
        Some(&mut full_aos)
    })?;

    // Mixed unsorted overlapping ranges + isolated points + clamping via lo/hi on dim 0,
    // unsigned mixed point+range spans with nullable match on dim 1,
    // and 2-period YoY spans on dim 2.
    let mut spec = PreaggReadSpec {
        bound_mask: 0b111,
        ..PreaggReadSpec::default()
    };
    spec.dim_bound[0] = DimBound {
        has_lo: true,
        has_hi: true,
        lo: -40,
        hi: 180,
        require_nonnull: true,
        spans: vec![
            (120, 120),
            (10, 25),
            (20, 35), // overlaps (10, 25)
            (-60, -35), // partially clipped by lo = -40
            (80, 80),
            (81, 81), // adjacent to (80, 80)
            (15, 15), // absorbed by (10, 25)
            (170, 210), // partially clipped by hi = 180
        ],
        ..DimBound::default()
    };
    spec.dim_bound[1] = DimBound {
        require_nonnull: false,
        spans: vec![
            (10, 40),
            ((0x8000_0000u64 + 10) as i64, (0x8000_0000u64 + 10) as i64),
            ((0x8000_0000u64 + 50) as i64, (0x8000_0000u64 + 120) as i64),
            (100, 100),
            (102, 102),
            (104, 104),
            (106, 106),
            (108, 108),
            (110, 110),
        ],
        ..DimBound::default()
    };
    spec.dim_bound[2] = DimBound {
        has_lo: true,
        has_hi: true,
        lo: 19_010,
        hi: 19_380,
        require_nonnull: true,
        spans: vec![(19_010, 19_050), (19_340, 19_380)],
        ..DimBound::default()
    };
    let (n_mixed, pruned, total) =
        assert_spec_matches_linear(&cd, &cells, &wire, &full_aos, &spec)?;
    assert!(n_mixed > 0 && n_mixed < cells.len());
    assert!(pruned > 0 && pruned < total);

    // Empty clamped span bound (all spans outside [lo, hi]) returns 0 cells.
    let mut empty_spec = PreaggReadSpec {
        bound_mask: 0b001,
        ..PreaggReadSpec::default()
    };
    empty_spec.dim_bound[0] = DimBound {
        has_lo: true,
        has_hi: true,
        lo: 500,
        hi: 600,
        require_nonnull: true,
        spans: vec![(10, 20), (30, 30)],
        ..DimBound::default()
    };
    let (n_empty, pruned_e, total_e) =
        assert_spec_matches_linear(&cd, &cells, &wire, &full_aos, &empty_spec)?;
    assert_eq!(n_empty, 0);
    assert_eq!(pruned_e, total_e);

    Ok(())
}
