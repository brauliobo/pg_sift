//! Every encoding of the storage, decoded on the device row by row.
mod common;
use common::chunks::{Encoding, Nulls};
use common::program::{Case, F64, I64, load};
use common::*;
use sift_codec::f8_key;
use sift_gpu::vk_consts::SIFT_VK_TOPN;
use sift_gpu::vk_types::*;

#[derive(Clone, Copy)]
enum Values {
    One,
    Small,
    Wide,
    Rising,
    Runs,
    Few,
    Negative,
    Flags,
    Hundredths,
    Doubles,
    /// Doubles with the same leading bits, and `true` for some low bits that are zero.
    Close(bool),
    Numerics,
}
fn column(rng: &mut Rng, kind: Values, rows: usize, is_null: impl Fn(&mut Rng, usize) -> bool) -> Column {
    let few: [i64; 6] = std::array::from_fn(|_| rng.range(-4_000_000_000_000, 4_000_000_000_000));
    let (mut rising, mut run, mut left) = (rng.range(-1000, 1000), 0, 0);
    let value = |row| {
        let value = match kind {
            Values::One => 424_242,
            Values::Small => rng.range(100, 130),
            Values::Wide => rng.next() as i64,
            Values::Rising => {
                rising += rng.range(0, 9);
                rising
            }
            Values::Runs => {
                if left == 0 {
                    (run, left) = (rng.range(-50_000, 50_000), rng.range(1, 400));
                }
                left -= 1;
                run
            }
            Values::Few => few[rng.below(6)],
            Values::Negative => rng.range(-70_000, -3),
            Values::Flags => rng.range(0, 1),
            Values::Hundredths => f8_key(rng.range(-99_999, 99_999) as f64 / 100.0),
            Values::Doubles => f8_key(rng.unit() * 1e6 - 5e5),
            Values::Close(false) => f8_key(1.0 + rng.unit()),
            Values::Close(true) => f8_key((rng.range(1, 1 << 20) * 256) as f64 / 1024.0),
            Values::Numerics => rng.range(-9_999_999, 9_999_999),
        };
        (!is_null(rng, row)).then_some(value)
    };
    (0..rows).map(value).collect()
}
fn check(cases: &[(Encoding, Values)]) {
    let mut gpu = open(64);
    let mut rng = Rng(0x1111);
    for &(encoding, kind) in cases {
        for rows in [8192, 5000, 1000, 64, 37, 1] {
            for with_nulls in [false, true] {
                let is_null = |rng: &mut Rng, row: usize| {
                    with_nulls
                        && match encoding.nulls {
                            Nulls::Bitmap => rng.one_in(5),
                            Nulls::Nulls => row % 331 == 7,
                            Nulls::Values => row % 331 != 7,
                        }
                };
                let granules = (0..2).map(|_| vec![column(&mut rng, kind, rows, is_null)]).collect();
                let data = Data::new(granules, |_, _| encoding);
                let is_float = matches!(encoding.enc, SIFT_VK_ENC_ALP | SIFT_VK_ENC_ALP_RD | SIFT_VK_ENC_FLOAT_RAW);
                let read = load(1, 0, if is_float { F64 } else { I64 });
                let found = every_row(&mut gpu, &data, Case::new(SIFT_VK_TOPN, 1, &[read]), is_float);
                for (granule, found) in data.granules.iter().zip(found) {
                    let wrong = (0..rows).find(|&row| found[row] != granule.columns[0][row]);
                    assert_eq!(
                        wrong, None,
                        "{encoding:?}, {rows} rows, NULLs {with_nulls}: the first row that differs"
                    );
                }
            }
        }
    }
}

#[test]
fn integers_and_flags() {
    let constant = Encoding::new("", SIFT_VK_ENC_INT_CONST);
    let packed = Encoding::new("for", SIFT_VK_ENC_INT_FOR);
    let flags = Encoding::new("", SIFT_VK_ENC_BOOL_BITS);
    check(&[
        (constant, Values::One),
        (Encoding { is_base_only: true, ..constant }, Values::One),
        (packed, Values::Small),
        (packed, Values::Wide),
        (packed, Values::Negative),
        (packed.nulls(Nulls::Nulls), Values::Small),
        (packed.nulls(Nulls::Values), Values::Small),
        (packed.packed(), Values::Small),
        (Encoding::new("for+lz4", SIFT_VK_ENC_INT_FOR), Values::Small),
        (flags, Values::Flags),
        (flags.packed(), Values::Flags),
    ]);
}
#[test]
fn deltas_runs_and_dictionaries() {
    let runs = Encoding::new("rle", SIFT_VK_ENC_RLE);
    let words = Encoding::new("dict", SIFT_VK_ENC_DICT_CODE);
    check(&[
        (Encoding::new("delta", SIFT_VK_ENC_INT_DELTA), Values::Rising),
        (Encoding::new("delta+for", SIFT_VK_ENC_INT_DELTA).packed(), Values::Rising),
        (runs, Values::Runs),
        (Encoding::new("rle+for", SIFT_VK_ENC_RLE).packed(), Values::Runs),
        (words, Values::Few),
        (words.packed(), Values::Few),
    ]);
}
#[test]
fn numerics_and_doubles() {
    let numeric = Encoding::new("for", SIFT_VK_ENC_NUM64);
    let decimal = Encoding::new("alp", SIFT_VK_ENC_ALP);
    let raw = Encoding::new("", SIFT_VK_ENC_FLOAT_RAW);
    let split = Encoding::new("", SIFT_VK_ENC_ALP_RD);
    check(&[
        (numeric, Values::Numerics),
        (Encoding::new("scale+for", SIFT_VK_ENC_NUM64).packed(), Values::Numerics),
        (decimal, Values::Hundredths),
        (decimal.packed(), Values::Hundredths),
        (decimal, Values::Doubles),
        (raw, Values::Doubles),
        (raw.packed(), Values::Doubles),
        (split, Values::Close(false)),
        (split, Values::Close(true)),
        (split.nulls(Nulls::Nulls).packed(), Values::Close(false)),
    ]);
}
