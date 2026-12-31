use sift_f1_store::conn_keys_probe_records::{KeySet, KeySetBuilder, KeyStats};

fn set_of(keys: &[i64]) -> (KeyStats, KeySet) {
    let mut stats = KeyStats::default();
    keys.iter().for_each(|&key| stats.add(key));
    let mut builder = KeySetBuilder::new(&stats);
    keys.iter().for_each(|&key| builder.add(key));
    (stats, builder.finish())
}

#[test]
fn a_key_counts_only_when_one_row_has_it() {
    let sets: [(&str, &[i64], &[i64]); 6] = [
        ("empty", &[], &[]),
        ("dense", &[5, 6, 7, 6, 69, 6], &[5, 7, 69]),
        ("one key", &[-3], &[-3]),
        ("negative range", &[-70, -1, 0, -70], &[-1, 0]),
        ("sparse", &[1, 1 << 40, -(1 << 40), 1], &[1 << 40, -(1 << 40)]),
        ("whole range", &[i64::MIN, i64::MAX, 0, 0], &[i64::MIN, i64::MAX]),
    ];
    for (name, keys, once) in sets {
        let set = set_of(keys).1;
        let around = keys.iter().flat_map(|&key| [key.wrapping_sub(1), key, key.wrapping_add(1)]);
        for key in around.chain([0, i64::MIN, i64::MAX]) {
            assert_eq!(set.has_one(key), once.contains(&key), "{name}: {key}");
        }
    }
}

#[test]
fn a_dense_range_takes_a_bit_for_each_slot_and_a_sparse_one_nine_bytes_for_each_row() {
    assert_eq!(set_of(&(0..128).collect::<Vec<_>>()).0.bytes(), 16);
    assert_eq!(set_of(&[0, 1 << 50]).0.bytes(), 18);
    assert_eq!(KeyStats::default().bytes(), 0);
}
