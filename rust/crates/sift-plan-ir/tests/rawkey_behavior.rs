use sift_plan_ir::rawkey::RawKeysCore;

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[test]
fn rawkeys_inline_arena_rehash_and_reset() {
    let mut rk = RawKeysCore::new();
    assert!(rk.is_empty());
    rk.presize(128);
    assert!(rk.memory_bytes() > 0);

    // Inline (<= 8 bytes) and arena (> 8 bytes) keys, including empty slice.
    *rk.code_mut(b"", fnv1a64).expect("insert empty") = 10;
    *rk.code_mut(b"short", fnv1a64).expect("insert short") = 20;
    *rk.code_mut(b"exact8ch", fnv1a64).expect("insert 8b") = 30;
    *rk.code_mut(b"longer-than-eight-bytes-key", fnv1a64)
        .expect("insert long") = 40;

    assert_eq!(*rk.code_mut(b"", fnv1a64).expect("lookup empty"), 10);
    assert_eq!(*rk.code_mut(b"short", fnv1a64).expect("lookup short"), 20);
    assert_eq!(*rk.code_mut(b"exact8ch", fnv1a64).expect("lookup 8b"), 30);
    assert_eq!(
        *rk.code_mut(b"longer-than-eight-bytes-key", fnv1a64)
            .expect("lookup long"),
        40
    );

    // Trigger multiple table growths.
    for i in 0u32..300 {
        let key = format!("k_{i:04}_payload");
        let slot = rk.code_mut(key.as_bytes(), fnv1a64).expect("insert");
        *slot = i + 100;
    }
    assert_eq!(rk.len(), 304);
    for i in 0u32..300 {
        let key = format!("k_{i:04}_payload");
        assert_eq!(
            *rk.code_mut(key.as_bytes(), fnv1a64).expect("lookup"),
            i + 100
        );
    }

    rk.reset();
    assert!(rk.is_empty());
    assert_eq!(*rk.code_mut(b"short", fnv1a64).expect("fresh"), 0);
}
