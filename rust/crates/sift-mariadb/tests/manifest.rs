use sift_abi::engine::CSiftSegEntry;
use sift_udf::definition::Definition;
use sift_udf::manifest::{Manifest, Segment};

fn segment(generation: u64, slot: u32) -> Segment {
    let entry = CSiftSegEntry {
        generation,
        kind: 1,
        format: 1,
        flags: 2,
        header_blk: 7,
        sb_lo: 3,
        sb_hi: 9,
        ndocs: 100,
        sum_dl: 1234,
        bytes: 8192 * 40,
        ..CSiftSegEntry::default()
    };
    Segment { entry, slot }
}

fn some_manifest() -> (Manifest, Definition) {
    let mut manifest = Manifest::new(32);
    manifest.version = 12;
    manifest.next_generation = 300;
    manifest.log_len = 4800;
    manifest.drained = 200;
    manifest.doc_base = -3;
    manifest.log = 4;
    manifest.segments = vec![segment(5, 0), segment(299, 253)];
    let Ok(definition) = Definition::parse("ix", "dpp=32\nk1=1.5".into()) else { panic!("refused") };
    (manifest, definition)
}

fn message(bytes: &[u8]) -> String {
    Manifest::decode("ix", "MANIFEST", bytes).map_or_else(|why| why.to_string(), |_| "accepted".to_owned())
}

#[test]
fn a_manifest_comes_back_as_it_was_written() {
    let (manifest, definition) = some_manifest();
    let bytes = manifest.encode(&definition);
    assert_eq!(bytes.len(), 80 + 2 * 112 + definition.text().len());
    assert_eq!((&bytes[..8], &bytes[80 + 64..80 + 76]), (&b"SIFTMDB2"[..], &b"seg-5.sift\0\0"[..]));
    let Ok((read, text)) = Manifest::decode("ix", "MANIFEST", &bytes) else { panic!("refused") };
    assert_eq!(text.text(), definition.text());
    assert_eq!(format!("{read:?}"), format!("{manifest:?}"));
}

#[test]
fn a_damaged_manifest_is_refused() {
    let (manifest, definition) = some_manifest();
    let bytes = manifest.encode(&definition);
    (0..bytes.len()).for_each(|len| assert_eq!(message(&bytes[..len]), "sift: manifest MANIFEST is corrupted"));
    let cases: &[(usize, &[u8], &str)] = &[
        (0, b"X", "is corrupted"),
        (7, b"1", "incompatible version of sift for MariaDB (manifest format 1, this build reads 2)"),
        (14, &[2, 0], "has page format 2.1, this build reads up to 1.11"),
        (16, &[1, 0, 0, 0], "has page layout 1, this build uses 2097152"),
        (20, &[0, 0, 0, 0], "is corrupted"),
        (20, &[1, 1, 0, 0], "is corrupted"),
        (64, &[121, 0, 0, 0], "is corrupted"),
        (80 + 56, &[254, 0, 0, 0], "is corrupted"),
        (80 + 56, &[253, 0, 0, 0], "is corrupted"),
        (80 + 64, b"../", "is corrupted"),
        (80 + 74, b"x", "is corrupted"),
    ];
    for (at, damage, expected) in cases {
        let mut damaged = bytes.clone();
        damaged[*at..at + damage.len()].copy_from_slice(damage);
        let found = message(&damaged);
        assert!(found.contains(expected), "{at}: {found}");
    }
}
