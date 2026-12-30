use sift_f2_wire::rdep::{RdepBuilder, RdepDir, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY as ENTITY};

const HEADER: usize = 32;
const ENTRY: usize = 32;
const ENC: usize = 23;
const POST_OFF: usize = 24;
const POST_LEN: usize = 28;

/// Key 0 has one slice, key 1 a delta list, key 2 runs and key 3 a bitmap.
fn directory() -> Vec<u8> {
    let mut builder = RdepBuilder::new(0);
    let runs = (0..200).chain(100_000..100_200);
    let bitmap = (0..400).filter(|s| s % 3 != 0);
    for (key, slices) in [vec![7], vec![5, 5_000, 90_000], runs.collect(), bitmap.collect()].into_iter().enumerate() {
        slices.into_iter().for_each(|slice| builder.add_hash(ENTITY, 1, key as u64, slice));
    }
    let data = builder.finish(100_200).unwrap().unwrap();
    assert_eq!([0, 1, 2, 3].map(|key| data[at(key, ENC)]), [0, 1, 2, 3]);
    data
}

fn at(key: usize, field: usize) -> usize {
    HEADER + key * ENTRY + field
}

fn lookup(data: &[u8], key: usize) -> Option<Vec<u32>> {
    let mut slices = Vec::new();
    let read = RdepDir::open(data).ok()?.lookup(ENTITY, 1, key as u64, |slice| slices.push(slice));
    read.ok().map(|_| slices)
}

#[test]
fn a_lookup_reports_a_damaged_posting() {
    for key in 0..4 {
        for (field, value) in [(ENC, 9), (POST_LEN, 0xFF), (POST_LEN + 3, 0xFF), (POST_OFF + 3, 0xFF)] {
            let mut data = directory();
            data[at(key, field)] = value;
            if key == 0 && field == POST_OFF + 3 {
                continue;
            }
            assert_eq!(lookup(&data, key), None, "key {key}, byte {field}");
            assert!(RdepDir::open(&data).unwrap().for_each(|_, _, _, _| ()).is_err());
            assert!(RdepDir::open_checked(&data).is_err());
            (0..4)
                .filter(|&other| other != key)
                .for_each(|other| assert_eq!(lookup(&data, other), lookup(&directory(), other)));
        }
    }
}

#[test]
fn no_single_damaged_byte_makes_a_checked_directory_fail_a_lookup() {
    let good = directory();
    for byte in 0..good.len() {
        for flip in [0x01, 0x80, 0xFF] {
            let mut data = good.clone();
            data[byte] ^= flip;
            if let Ok(dir) = RdepDir::open_checked(&data) {
                (0..4).for_each(|key| assert!(dir.lookup(ENTITY, 1, key, |_| ()).is_ok(), "byte {byte}"));
                assert!(dir.for_each(|_, _, _, _| ()).is_ok());
            }
        }
    }
}
