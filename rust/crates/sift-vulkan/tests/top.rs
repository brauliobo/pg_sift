//! The first rows of an order.
mod common;
use common::chunks::Encoding;
use common::oracle::{compare_top, place, sort_key};
use common::program::*;
use common::*;
use sift_codec::f8_key;
use sift_gpu::job::Status;
use sift_gpu::vk_consts::SIFT_VK_TOPN;
use sift_gpu::vk_types::*;

const LIMITS: [u32; 5] = [10, 100, 256, 300, 1000];
#[derive(Default)]
struct Order {
    register: u32,
    is_float: bool,
    is_desc: bool,
    has_nulls: bool,
}
fn check(gpu: &mut Gpu, data: &Data, name: &str, ops: &[Op], filter: Option<u32>, order: &Order) {
    let mut case = Case::new(SIFT_VK_TOPN, data.granules[0].columns.len(), ops);
    case.spec.where_slot = filter.unwrap_or(NONE.into());
    case.spec.sort_reg = order.register;
    (case.spec.sort_float, case.spec.topn_desc, case.spec.topn_nulls) =
        (order.is_float, order.is_desc, order.has_nulls);
    for limit in LIMITS {
        case.spec.topn_k = limit;
        data.run(gpu, &case, |out| compare_top(&format!("{name}, the first {limit}"), data, &case, &out));
    }
}
use sift_vulkan::Gpu;

#[test]
fn the_first_rows_of_each_kind_of_key() {
    let mut gpu = open(64);
    let gpu = &mut gpu;
    let data = base(&mut Rng(0x66), &[8192, 8192, 8192, 4099, 5001]);
    let (integer, double) = ([load(0, V32, I64)], load(0, DOUBLE, F64));
    let desc = || Order { is_desc: true, ..Order::default() };
    check(gpu, &data, "integers, greatest first", &integer, None, &desc());
    check(gpu, &data, "integers, least first", &integer, None, &Order::default());
    check(gpu, &data, "integers with NULLs", &integer, None, &Order { has_nulls: true, ..desc() });
    check(gpu, &data, "doubles, greatest first", &[double], None, &Order { is_float: true, ..desc() });
    let flagged = [double, load(1, FLAG, I64), compare_constant(I64, 1, 1, 1, EQ)];
    check(gpu, &data, "doubles with WHERE", &flagged, Some(1), &Order { is_float: true, ..Order::default() });
    let computed = [load(2, V32, I64), with_constant(op::MUL, I64, 3, 2, 3), with_constant(op::ADD, I64, 3, 3, 1)];
    check(gpu, &data, "an expression", &computed, None, &Order { register: 3, ..desc() });
}
#[test]
fn a_sample_leaves_out_rows_that_cannot_be_first() {
    let mut rng = Rng(0x67);
    let column = |rng: &mut Rng| -> Column {
        (0..SIFT_VK_GRANULE_ROWS).map(|_| (!rng.one_in(17)).then_some(rng.range(-50_000, 50_000))).collect()
    };
    let granules = (0..40).map(|_| vec![column(&mut rng)]).collect();
    let data = Data::new(granules, |_, _| Encoding::any(&mut rng, V32));
    let order = Order { is_desc: true, ..Order::default() };
    check(&mut open(64), &data, "40 granules", &[load(0, 0, I64)], None, &order);
}
#[test]
fn both_zeros_are_one_key() {
    // The granules of the sample are the even ones, so 0.0 is the key to reach, and -0.0 is in another granule.
    let value = |granule| match granule {
        0 => 5.0,
        1 => -0.0,
        2 => 0.0,
        odd if odd % 2 == 1 => -2.0,
        _ => -1.0,
    };
    let granules = (0..16).map(|granule| vec![vec![Some(f8_key(value(granule)))]]).collect();
    let data = Data::new(granules, |_, _| Encoding::new("", SIFT_VK_ENC_FLOAT_RAW));
    let mut case = Case::new(SIFT_VK_TOPN, 1, &[load(0, 0, F64)]);
    (case.spec.sort_float, case.spec.topn_desc, case.spec.topn_k) = (true, true, 2);
    data.run(&mut open(64), &case, |out| {
        assert_eq!((out.status, out.candidates.len()), (Status::Ok, 2), "{}", out.why);
        let [key, tag] = out.candidates[1];
        assert_eq!((key, place(tag).1), (sort_key(0.0), 1), "-0.0 is as great as 0.0, and its granule is first");
    });
}
