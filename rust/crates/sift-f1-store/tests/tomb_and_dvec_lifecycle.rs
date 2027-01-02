#![forbid(unsafe_code)]

use sift_f1_store::tomb::{
    SIFT_DV_BITMAP, SIFT_DV_DATA_MAX, SIFT_DV_SLOT_BYTES, SIFT_TOMB_CAP, SiftTomb, SiftTombKind, dv_count_slots,
    dv_decode, dv_encode, dv_rekey_slots, dv_slots_of, sift_dv_key,
};

#[test]
fn dvec_adaptive_list_vs_bitmap_rekey_and_corruption_rejection() {
    // Sparse rows -> position list encoding (flags == 0).
    let sparse_rows = vec![10u32, 50, 900, 12_000];
    let sparse_slots = dv_encode(42, 7, 1001, 3, &sparse_rows).unwrap();
    assert_eq!(sparse_slots.len(), dv_count_slots(&sparse_rows));
    assert_eq!(sparse_slots[0].flags & SIFT_DV_BITMAP, 0);
    let rec = dv_decode(&sparse_slots).unwrap();
    assert!(!rec.bitmap);
    assert_eq!(rec.gen_or_check(), 42);
    assert_eq!(rec.rows().unwrap(), sparse_rows);

    let mut bm = vec![0u64; 200];
    rec.or_bits(&mut bm).unwrap();
    for &r in &sparse_rows {
        assert_eq!((bm[r as usize / 64] >> (r % 64)) & 1, 1);
    }

    // Dense rows -> bitmap encoding (flags & SIFT_DV_BITMAP != 0).
    let dense_rows: Vec<u32> = (100..260).collect();
    let mut dense_slots = dv_encode(42, 7, 1002, 1, &dense_rows).unwrap();
    assert_ne!(dense_slots[0].flags & SIFT_DV_BITMAP, 0);
    let drec = dv_decode(&dense_slots).unwrap();
    assert!(drec.bitmap);
    assert_eq!(drec.rows().unwrap(), dense_rows);

    // Rekey contract: moves DVEC from (gen=42, part=7) -> (gen=99, part=3).
    dv_rekey_slots(&mut dense_slots, 99, 3).unwrap();
    let rekeyed = dv_decode(&dense_slots).unwrap();
    assert_eq!(rekeyed.generation, 99);
    assert_eq!(rekeyed.desc.part, 3);
    assert_eq!(dense_slots[0].key, sift_dv_key(99, 3));
    assert_eq!(rekeyed.rows().unwrap(), dense_rows);

    // Unsorted input rejected; truncated slots rejected.
    assert!(dv_encode(1, 0, 1, 0, &[5, 5]).is_err());
    assert_eq!(dv_slots_of(&sparse_slots[..1]), None);
    assert!(dv_decode(&sparse_slots[..2]).is_err());
}

trait DvGenExt {
    fn gen_or_check(&self) -> u64;
}
impl DvGenExt for sift_f1_store::tomb::SiftDvRec {
    fn gen_or_check(&self) -> u64 {
        self.generation
    }
}

#[test]
fn page_prefix_never_splits_a_vector_or_retries_a_damaged_header() {
    use sift_f1_store::tomb::{SIFT_TOMB_CAP, SiftTomb, SiftTombKind, tomb_page_prefix};

    for rows in [vec![1, 2048, 4096], (0..100).collect()] {
        let vector = dv_encode(7, 1, 101, 0, &rows).unwrap();
        for end in 1..vector.len() {
            assert!(tomb_page_prefix(&vector[..end], SIFT_TOMB_CAP).is_err());
        }
        let delete = SiftTomb { kind: SiftTombKind::Delete as u16, ..Default::default() };
        let batch = [&[delete][..], &vector, &[delete]].concat();
        for room in 0..=batch.len() {
            let expected = if room == 0 || room > vector.len() { room } else { 1 };
            assert_eq!(tomb_page_prefix(&batch, room).unwrap(), expected);
        }
        let mut damaged = batch;
        damaged[2] = delete;
        assert!(tomb_page_prefix(&damaged, SIFT_TOMB_CAP).is_err());
    }
}

#[test]
fn dvec_descriptor_bounds() {
    let cases = [
        (false, 8u32, 100u32, Some(3usize)),
        (true, 8, (8 * SIFT_DV_SLOT_BYTES) as u32, Some(3)),
        (false, 0, 100, None),
        (true, 5, 0, None),
        (false, 0x8000_0000, 100, None),
        (false, u32::MAX, 100, None),
        (true, 5, u32::MAX, None),
        (false, (SIFT_DV_DATA_MAX / 2 + 1) as u32, 100, None),
        (true, 5, (SIFT_DV_DATA_MAX * 8 + 1) as u32, None),
    ];
    for (bitmap, count, span, want) in cases {
        let mut slots = [SiftTomb::default(); SIFT_TOMB_CAP];
        slots[0].kind = SiftTombKind::Dvec as u16;
        slots[0].flags = if bitmap { SIFT_DV_BITMAP } else { 0 };
        slots[1] = SiftTomb {
            kind: SiftTombKind::DvecBody as u16,
            xid: 1,
            cid: 0,
            succ: u64::from(count) | (u64::from(span) << 32),
            ..SiftTomb::default()
        };
        assert_eq!(dv_slots_of(&slots), want, "bitmap={bitmap} count={count} span={span}");
    }
}
