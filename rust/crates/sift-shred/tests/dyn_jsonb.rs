//! Dynamic JSON subcolumns: promotion, mixed types, large values, the residual, zones, and the stored form.

use sift_host::MemHost;
use sift_shred::dyn_jsonb::{DynBuilder, DynConfig, DynPart, DynTypeTag, DynValue};
use sift_shred::jsonb::JsonbContainer;

const ROWS: u32 = 512;
const GRANULE_ROWS: u32 = 64;
const KEYS: u32 = 2000;

fn dynamic_key(id: u32) -> Vec<u8> {
    format!("dyn_{:04}", id % KEYS).into_bytes()
}

fn blob(row: u32) -> Vec<u8> {
    let mut value = vec![b'Z'; 10_240];
    value[0] = b'A' + (row % 26) as u8;
    value
}

fn put_score(b: &mut DynBuilder, row: u32) {
    match row {
        r if r % 23 == 0 => b.put_str(b"score", format!("err_str_{r}").as_bytes()),
        r if r % 37 == 0 => b.put_bool(b"score", r & 1 != 0),
        r => b.put_i64(b"score", i64::from(r) * 10),
    }
}

fn put_dynamic(b: &mut DynBuilder, row: u32, nth: u32) {
    let id = row * 5 + nth;
    let key = dynamic_key(id);
    match nth % 3 {
        0 => b.put_i64(&key, i64::from(row * 100 + nth)),
        1 => b.put_str(&key, format!("val_{}_{}", id % KEYS, row % 19).as_bytes()),
        _ => b.put_f64(&key, f64::from(row) * 0.25 + f64::from(nth)),
    }
}

fn messy_part() -> DynPart {
    let mut b = DynBuilder::new(DynConfig { max_subcols: 128, granule_rows: GRANULE_ROWS, ..DynConfig::default() });
    for row in 0..ROWS {
        b.begin_row();
        put_score(&mut b, row);
        let payload = if row % 32 == 0 { blob(row) } else { format!("small_{row}").into_bytes() };
        b.put_str(b"payload", &payload);
        (0..6).for_each(|nth| put_dynamic(&mut b, row, nth));
        b.end_row();
    }
    let part = b.finish();
    DynPart::deserialize_with_host(&part.serialize_with_host(&MemHost::new()), &MemHost::new()).unwrap()
}

#[test]
fn two_thousand_keys_promote_the_hot_ones_and_store_nothing_twice() {
    let part = messy_part();
    let st = part.stats();
    assert_eq!((st.nrows, st.ngranules, st.n_subcols), (ROWS, ROWS / GRANULE_ROWS, 128));
    assert!(st.n_distinct_keys >= KEYS && st.mixed_type_subcols >= 1, "{st:?}");
    assert_eq!(st.blob_values, ROWS / 32);
    assert!(st.subcol_bytes + st.residual_bytes < st.raw_input_bytes * 2, "{st:?}");
    let mask = |key: &[u8]| part.subcol_type_mask(part.find_subcol(key).unwrap());
    let score = DynTypeTag::Int64.bit() | DynTypeTag::String.bit();
    assert_eq!(mask(b"score") & score, score);
    assert_ne!(mask(b"payload") & DynTypeTag::Blob.bit(), 0);
}

#[test]
fn zones_skip_granules_in_spite_of_mixed_types_and_large_values() {
    let part = messy_part();
    let (score, payload) = (part.find_subcol(b"score").unwrap(), part.find_subcol(b"payload").unwrap());
    let skipped = |hit: &dyn Fn(u32) -> bool| (0..part.stats().ngranules).filter(|&g| !hit(g)).count();
    assert!(skipped(&|g| part.subcol_zone(score, g).unwrap().may_hold_range(4500, 5000)) >= 6);
    assert!(skipped(&|g| part.subcol_zone(payload, g).unwrap().may_hold_str(b"never_present_token")) >= 6);
    for row in (0..ROWS).filter(|r| r % 23 != 0 && r % 37 != 0) {
        assert!(part.subcol_zone(score, row / GRANULE_ROWS).unwrap().may_hold_i64(i64::from(row) * 10), "row {row}");
    }
}

#[test]
fn promoted_and_residual_keys_read_back_as_written() {
    let part = messy_part();
    for row in (0..ROWS).step_by(16) {
        let text = format!("err_str_{row}");
        let score = match row {
            r if r % 23 == 0 => DynValue::String(text.as_bytes()),
            r if r % 37 == 0 => DynValue::Bool(r & 1 != 0),
            r => DynValue::Int64(i64::from(r) * 10),
        };
        assert_eq!(part.get_value(row, b"score"), Some(score), "row {row}");
        let (large, small) = (blob(row), format!("small_{row}"));
        let payload = if row % 32 == 0 { DynValue::Blob(&large) } else { DynValue::String(small.as_bytes()) };
        assert_eq!(part.get_value(row, b"payload"), Some(payload), "row {row}");
        let residual = DynValue::Float64(f64::from(row) * 0.25 + 5.0);
        assert_eq!(part.get_value(row, &dynamic_key(row * 5 + 5)), Some(residual), "row {row}");
    }
}

/// A JSON array of one entry, which is how a scalar is stored when `scalar` is set.
fn one_entry(scalar: bool, entry: u32, data: &[u8]) -> Vec<u8> {
    let header = 0x4000_0001 | if scalar { 0x1000_0000 } else { 0 };
    [&u32::to_le_bytes(header)[..], &(entry | data.len() as u32).to_le_bytes(), data].concat()
}

#[test]
fn a_stored_value_keeps_its_type() {
    let number = |header: u16, digit: i16| {
        let body = [&header.to_le_bytes()[..], &digit.to_le_bytes()].concat();
        [&(8u32 << 2).to_le_bytes()[..], &body].concat()
    };
    let list = one_entry(false, 0x2000_0000, b"");
    let cases = [
        (one_entry(true, 0x4000_0000, b""), DynValue::Null),
        (one_entry(true, 0x3000_0000, b""), DynValue::Bool(true)),
        (one_entry(true, 0, b"text"), DynValue::String(b"text")),
        (one_entry(true, 0x1000_0000, &number(0x8000, 7)), DynValue::Int64(7)),
        (one_entry(true, 0x1000_0000, &number(0x8080, 7)), DynValue::Float64(7.0)),
        (list.clone(), DynValue::Array(&list)),
    ];
    let mut b = DynBuilder::new(DynConfig { min_rows_promote: 1, ..DynConfig::default() });
    for (stored, _) in &cases {
        b.begin_row();
        b.put_jsonb(b"k", &JsonbContainer::parse(stored).unwrap()).unwrap();
        b.end_row();
    }
    let part = b.finish();
    for (row, (_, want)) in cases.iter().enumerate() {
        assert_eq!(part.get_value(row as u32, b"k").as_ref(), Some(want), "row {row}");
    }
}
