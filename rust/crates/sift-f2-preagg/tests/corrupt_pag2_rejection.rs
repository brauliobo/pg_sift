#![forbid(unsafe_code)]

use sift_f2_preagg::assemble::assemble_section;
use sift_f2_preagg::family_meta::{PreaggCellCounts, PreaggFamilyMeta};
use sift_f2_preagg::reader::PreaggPartReader;
use sift_f2_preagg::soa_pack::{SoaPackOptions, soa_gran_pack};
use sift_f2_preagg::soa_read::soa_gran_unpack_projected;
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggCell, PreaggCubeDesc, PreaggSecHdr, SIFT_PREAGG_MAGIC,
    SIFT_PREAGG_SOA_VERSION, detect_wire_layout,
};

fn build_valid_v9_section() -> Result<(PreaggCubeDesc, Vec<u8>), Box<dyn std::error::Error>> {
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 1,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 1;
    cd.meas_kind[0] = MeasKind::Int64 as u8;

    let mut cells = Vec::with_capacity(1024);
    for e in 0..128i64 {
        for sub in 0..8i64 {
            let mut c = PreaggCell::empty_for_cube(&cd);
            c.hdr.row_count = (sub as u64) + 1;
            c.hdr.keys[0] = e * 10;
            c.measures[0].add_i64(e * 100 + sub);
            cells.push(c);
        }
    }
    let sec = assemble_section(
        &[cd],
        &[Vec::new()],
        &[vec![cells]],
        0,
        &[],
        SoaPackOptions::default(),
    )?;
    Ok((cd, sec))
}

#[test]
fn corrupt_and_truncated_pag2_headers_are_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let (_, valid) = build_valid_v9_section()?;

    // 1. Empty & truncated headers
    for len in [0usize, 4, 16, 31] {
        assert!(PreaggPartReader::open_bytes(&valid[..len], 2, 0).is_err());
        assert!(detect_wire_layout(&valid[..len]).is_err());
    }

    // 2. Corrupt magic
    let mut bad_magic = valid.clone();
    bad_magic[0] ^= 0xFF;
    assert!(PreaggPartReader::open_bytes(bad_magic, 2, 0).is_err());

    // 3. Unsupported versions (0, 1, 10, 99)
    for ver in [0u16, 1, 10, 99] {
        let mut buf = valid.clone();
        buf[4..6].copy_from_slice(&ver.to_le_bytes());
        assert!(PreaggPartReader::open_bytes(buf, 2, 0).is_err());
    }

    // 4. Zero cubes or > 48 cubes
    for nc in [0u16, 49, 255] {
        let mut buf = valid.clone();
        buf[6..8].copy_from_slice(&nc.to_le_bytes());
        assert!(PreaggPartReader::open_bytes(buf, 2, 0).is_err());
    }

    // 5. Unaligned cubes_off or cubes_off past EOF
    let mut bad_coff = valid.clone();
    bad_coff[16..24].copy_from_slice(&35u64.to_le_bytes());
    assert!(PreaggPartReader::open_bytes(bad_coff, 2, 0).is_err());

    let mut oob_dist = valid.clone();
    oob_dist[24..32].copy_from_slice(&((valid.len() as u64) + 16).to_le_bytes());
    assert!(PreaggPartReader::open_bytes(oob_dist, 2, 0).is_err());

    let cd = PreaggCubeDesc::decode_v5(&valid[PreaggSecHdr::WIRE_SIZE..])?;
    let g0 = cd.gran_dir_off as usize;
    let gran_wlen =
        u32::from_le_bytes([valid[g0 + 4], valid[g0 + 5], valid[g0 + 6], valid[g0 + 7]]) as usize;
    let payload_end = cd.cells_off as usize + gran_wlen;

    // 6. Truncated at various mid-section offsets (cubes, gran_dir, SoA payload)
    for frac in [40usize, 100, 180, payload_end - 1, payload_end - 8] {
        let truncated = valid[..frac].to_vec();
        let opened = PreaggPartReader::open_bytes(truncated, 2, 0);
        if let Ok(mut reader) = opened {
            assert!(reader.read_granule(0, 0).is_err());
        }
    }

    // 7. Out-of-bounds leaf index in CubeDesc (`ncols = 1` when meas_leaf[0] == 1)
    assert!(PreaggPartReader::open_bytes(valid.clone(), 1, 0).is_err());

    // 8. Corrupt gran_dir[0] != 0
    let mut bad_gdir = valid.clone();
    bad_gdir[g0..g0 + 4].copy_from_slice(&1u32.to_le_bytes());
    let mut r_gdir = PreaggPartReader::open_bytes(bad_gdir, 2, 0)?;
    assert!(r_gdir.read_granule(0, 0).is_err());

    // 9. Corrupt SoA stream CRC32C (1-bit flip inside the last stream payload byte)
    let mut bad_crc = valid;
    bad_crc[payload_end - 1] ^= 0x01;
    let mut r_crc = PreaggPartReader::open_bytes(bad_crc, 2, 0)?;
    assert!(r_crc.read_granule(0, 0).is_err());

    // 10. Invalid header-only synthetic buffer claiming SoA v8 with zero granules
    let mut hdr_only = Vec::new();
    PreaggSecHdr {
        magic: SIFT_PREAGG_MAGIC,
        version: SIFT_PREAGG_SOA_VERSION,
        ncubes: 1,
        ngranules: 0,
        flags: 0,
        cubes_off: 32,
        dist_off: 0,
    }
    .encode_into(&mut hdr_only);
    assert!(PreaggPartReader::open_bytes(hdr_only, 2, 0).is_err());

    Ok(())
}

#[test]
fn corrupt_soa_slice_and_companion_sections_are_rejected() -> Result<(), Box<dyn std::error::Error>>
{
    let (cd, _) = build_valid_v9_section()?;
    let mut cells = Vec::with_capacity(64);
    for i in 0..64i64 {
        let mut c = PreaggCell::empty_for_cube(&cd);
        c.hdr.row_count = 1;
        c.hdr.keys[0] = i;
        c.measures[0].add_i64(i);
        cells.push(c);
    }
    let mut wire = Vec::new();
    soa_gran_pack(&cd, &cells, false, &mut wire);

    // Bad slice_kind tag (0, 4, 255)
    for bad_kind in [0u8, 4, 255] {
        let mut w = wire.clone();
        w[0] = bad_kind;
        assert!(soa_gran_unpack_projected(&cd, &w, None).is_err());
    }

    // Truncated SoA slice
    assert!(soa_gran_unpack_projected(&cd, &wire[..wire.len() - 3], None).is_err());

    // Corrupt PACC & PAFM companion sections
    assert!(PreaggCellCounts::decode(&[0u8; 8]).is_err());
    assert!(PreaggCellCounts::decode(&[0u8; 24]).is_err());
    assert!(PreaggFamilyMeta::decode(&[0u8; 16]).is_err());
    assert!(PreaggFamilyMeta::decode(&[0u8; 104]).is_err());

    Ok(())
}
