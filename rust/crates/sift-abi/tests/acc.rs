use sift_abi::acc::{Acc, AccOp, FoldErr};
use sift_abi::float::{NanRule, f8_is_signaling, f8_quiet, f8_takes};

const FIRST: NanRule = NanRule(0);

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 8) % n
    }

    fn float(&mut self) -> f64 {
        let bits = self.next();
        match self.below(16) {
            0 => 0.0,
            1 => -0.0,
            2 => f64::from_bits(bits & 0x000f_ffff_ffff_ffff),
            3..=7 => (bits as i32) as f64 / 64.0,
            _ => f64::from_bits((bits & 0x800f_ffff_ffff_ffff) | ((1023 - 60 + self.below(120)) << 52)),
        }
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.below(i as u64 + 1) as usize);
        }
    }
}

fn float_sum(xs: &[f64]) -> Acc {
    let mut acc = Acc::default();
    for &x in xs {
        acc.add_f64(x, FIRST);
        acc.n += 1;
    }
    acc
}

fn merged(op: AccOp, parts: &[Acc]) -> Acc {
    let mut acc = Acc::default();
    for part in parts {
        acc.merge(op, FIRST, part).unwrap();
    }
    acc
}

#[test]
fn float_sum_does_not_depend_on_order_or_split() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for _ in 0..500 {
        let len = 1 + random.below(60) as usize;
        let mut xs: Vec<f64> = (0..len).map(|_| random.float()).collect();
        let expected = float_sum(&xs);
        random.shuffle(&mut xs);
        let mut parts: Vec<Acc> = xs.chunks(1 + random.below(9) as usize).map(float_sum).collect();
        random.shuffle(&mut parts);
        assert_eq!(float_sum(&xs).fsum_total().to_bits(), expected.fsum_total().to_bits(), "{xs:?}");
        assert_eq!(merged(AccOp::SumF64, &parts).fsum_total().to_bits(), expected.fsum_total().to_bits(), "{xs:?}");
        assert_eq!(expected.fsum_rows(), len as i64);
    }
}

#[test]
fn float_sum_of_a_batch_equals_the_sum_of_its_rows() {
    let mut random = Random(7);
    for _ in 0..500 {
        let bin = 2 + random.below(77) as i32;
        let unit = 2f64.powi((bin * 26 - 1074).max(-1022));
        let xs: Vec<f64> = (0..40).map(|_| (random.below(1 << 20) as f64 + 1.0) * unit).collect();
        let mut batch = Acc::default();
        batch.fsum_add_bin(xs.iter().sum(), bin, false, xs.len() as i64);
        assert_eq!(batch.fsum_total().to_bits(), float_sum(&xs).fsum_total().to_bits(), "bin {bin}");
    }
}

#[test]
fn float_sum_is_exact_where_rows_cancel() {
    assert_eq!(float_sum(&[1e20, 1.0, -1e20]).fsum_total(), 1.0);
    assert_eq!(float_sum(&[f64::from_bits(1), f64::from_bits(2)]).fsum_total(), f64::from_bits(3));
    assert_eq!(Acc::of_f64_sum(12.5, 3).fsum_value(), Ok(12.5));
    assert_eq!(Acc::of_f64_sum(12.5, 0), Acc::default());
}

#[test]
fn float_sum_keeps_special_values() {
    let bits = |xs: &[f64]| float_sum(xs).fsum_total().to_bits();
    assert_eq!(bits(&[-0.0, -0.0]), (-0.0f64).to_bits());
    assert_eq!(bits(&[-0.0, 0.0]), 0.0f64.to_bits());
    assert_eq!(bits(&[f64::INFINITY, 1.0]), f64::INFINITY.to_bits());
    assert!(float_sum(&[f64::INFINITY, f64::NEG_INFINITY]).fsum_total().is_nan());
    assert!(float_sum(&[1.0, f64::NAN, 2.0]).fsum_total().is_nan());
    assert_eq!(float_sum(&[f64::MAX, f64::MAX]).fsum_value(), Err(FoldErr::FloatOverflow));
    assert_eq!(float_sum(&[f64::MAX, f64::MAX, -f64::MAX]).fsum_value(), Ok(f64::MAX));
}

#[test]
fn the_server_rule_picks_the_nan() {
    let (first, second) = (f64::from_bits(0x7ff8_0000_0000_0001), f64::from_bits(0x7ff8_0000_0000_0002));
    for (rule, expected) in [(NanRule(0), first), (NanRule(1), second)] {
        let mut acc = Acc::default();
        for x in [first, 1.0, second] {
            acc.add_f64(x, rule);
            acc.n += 1;
        }
        assert_eq!(acc.fsum_total().to_bits(), expected.to_bits());
        assert_eq!(rule.add(first, second).unwrap().to_bits(), expected.to_bits());
    }
    assert_eq!(FIRST.add(f64::MAX, f64::MAX), None);
}

#[test]
fn integer_sums_equal_wide_arithmetic() {
    let mut random = Random(11);
    for _ in 0..200 {
        let xs: Vec<i128> = (0..50).map(|_| i128::from(random.next() as i64) << random.below(60)).collect();
        let total: i128 = xs.iter().sum();
        let (mut sum, mut wide) = (Acc::default(), Acc::default());
        for part in xs.chunks(7) {
            let (mut part_sum, mut part_wide) = (Acc::default(), Acc::default());
            for &x in part {
                part_sum.add_int(x);
                part_wide.add_wide_int(x).unwrap();
            }
            sum.merge(AccOp::SumInt, FIRST, &part_sum).unwrap();
            wide.merge(AccOp::SumWide, FIRST, &part_wide).unwrap();
        }
        let low = |acc: &Acc| (i128::from(acc.v1) << 64) | i128::from(acc.v0);
        assert_eq!((low(&sum), sum.aux), (total, 0));
        assert_eq!((low(&wide), wide.aux), (total, (total >> 127) as i64));
    }
}

#[test]
fn a_wide_sum_reports_overflow_and_keeps_nan() {
    let mut full = Acc { aux: i64::MAX, ..Acc::default() };
    assert_eq!(full.add_wide([0, 0, 1]), Err(FoldErr::WideOverflow));
    let mut nan = Acc::default();
    nan.add_nan_rows(true, 1);
    let mut sum = Acc::default();
    sum.add_wide_int(5).unwrap();
    sum.merge(AccOp::SumWide, FIRST, &nan).unwrap();
    assert_eq!(sum.aux, nan.aux);
    sum.add_wide([0, 0, 1]).unwrap();
    assert_eq!(sum.aux, nan.aux);
}

#[test]
fn minimum_and_maximum_do_not_depend_on_split() {
    let mut random = Random(13);
    for _ in 0..200 {
        let xs: Vec<f64> = (0..30).map(|_| if random.below(20) == 0 { f64::NAN } else { random.float() }).collect();
        for (op, is_min) in [(AccOp::MinF64, true), (AccOp::MaxF64, false)] {
            let fold = |xs: &[f64]| {
                let mut acc = Acc::default();
                for &x in xs {
                    acc.offer_f64(is_min, x);
                    acc.n += 1;
                }
                acc
            };
            let parts: Vec<Acc> = [&xs[..0], &xs[..11], &xs[11..]].map(fold).to_vec();
            assert_eq!(merged(op, &parts), fold(&xs));
        }
    }
    assert!(f8_takes(f64::NAN, f64::INFINITY, false) && !f8_takes(f64::NAN, f64::INFINITY, true));
}

#[test]
fn the_first_of_equal_rows_stays_in_arg_max() {
    let mut acc = Acc::default();
    for (order, value, null) in [(5, 100, false), (9, 200, true), (9, 300, false)] {
        acc.offer(true, order, value, null);
    }
    assert_eq!((acc.n, acc.v1, acc.aux), (3, 200, 1));
    assert_eq!(merged(AccOp::ArgMax, &[Acc::default(), acc]), acc);
}

#[derive(Clone, Copy)]
struct Server {
    arm: bool,
    next_first: bool,
    name: &'static str,
}

impl Server {
    fn pl(self, prev: f64, next: f64) -> f64 {
        let (a, b) = if self.next_first { (next, prev) } else { (prev, next) };
        if !a.is_nan() && !b.is_nan() {
            return a + b;
        }
        let picked = if !a.is_nan() {
            b
        } else if !b.is_nan() || !(self.arm && !f8_is_signaling(a) && f8_is_signaling(b)) {
            a
        } else {
            b
        };
        f8_quiet(picked)
    }

    fn rule(self) -> NanRule {
        let mut bits = 0u8;
        for k in 0..4u8 {
            let prev = f64::from_bits(if k & 2 != 0 { 0x7ff0_0000_0000_0001 } else { 0x7ff8_0000_0000_0001 });
            let next = f64::from_bits(if k & 1 != 0 { 0x7ff0_0000_0000_0002 } else { 0x7ff8_0000_0000_0002 });
            if self.pl(prev, next).to_bits() == f8_quiet(next).to_bits() {
                bits |= 1 << k;
            }
        }
        NanRule(bits)
    }

    fn accum_rule(self) -> NanRule {
        let r = self.rule().0 & 3;
        NanRule(r | (r << 2))
    }

    fn sum(self, xs: &[f64]) -> f64 {
        xs[1..].iter().fold(xs[0], |acc, &x| self.pl(acc, x))
    }

    fn avg_sum(self, xs: &[f64]) -> f64 {
        xs.iter().fold(0.0, |acc, &x| self.pl(acc, x))
    }
}

fn check_bins_by(xs: &[f64], rule: NanRule, quiet_avg: bool, want: f64, label: &str) {
    let fold = |slice: &[f64]| {
        let mut a = Acc::default();
        for &x in slice {
            a.add_f64(x, rule);
            a.n += 1;
        }
        a
    };
    let val = |a: &Acc| {
        let v = a.fsum_value().unwrap();
        if quiet_avg { f8_quiet(v) } else { v }
    };
    let all = fold(xs);
    assert_eq!(val(&all).to_bits(), want.to_bits(), "{label}");
    let (mut left, right) = (fold(&xs[..xs.len() / 2]), fold(&xs[xs.len() / 2..]));
    left.fsum_merge(&right, rule);
    left.fsum_merge(&Acc::default(), rule);
    left.fsum_merge(&Acc::of_f64_sum(0.0, 0), rule);
    assert_eq!(val(&left).to_bits(), want.to_bits(), "{label} (combined)");
}

#[test]
fn fsum_zero_signs_infs_and_server_nan_rules() {
    let snan = f64::from_bits(0x7ff0_0000_0000_0001);
    let nsnan = f64::from_bits(0xfff0_0000_0000_0007);
    let payload = f64::from_bits(0xfff8_0000_0000_0456);
    check_bins_by(&[-0.0, -0.0, -0.0], FIRST, false, -0.0, "all -0.0");
    check_bins_by(&[-0.0, 0.0, -0.0], FIRST, false, 0.0, "-0.0 and +0.0");
    check_bins_by(&[-0.0, 1.5, -1.5, -0.0], FIRST, false, 0.0, "-0.0 and cancel");
    check_bins_by(&[f64::INFINITY, 1.0, f64::NEG_INFINITY], FIRST, false, f64::INFINITY - f64::INFINITY, "both infs");

    let servers = [
        Server { arm: false, next_first: true, name: "x86-64, next first" },
        Server { arm: false, next_first: false, name: "x86-64, prev first" },
        Server { arm: true, next_first: false, name: "arm64, prev first" },
        Server { arm: true, next_first: true, name: "arm64, next first" },
    ];
    let seqs: &[(&str, &[f64])] = &[
        ("a NaN", &[1.0, f64::NAN, 2.0]),
        ("a negative NaN", &[1.0, -f64::NAN, 2.0]),
        ("NaNs of both signs", &[f64::NAN, 1.0, f64::NAN, -f64::NAN, 2.0]),
        ("a NaN with a payload", &[f64::NAN, 1.0, payload, 2.0]),
        ("a signaling NaN", &[1.0, snan]),
        ("a lone signaling NaN", &[snan]),
        ("a quiet NaN, then a signaling one", &[f64::NAN, nsnan]),
        ("a signaling NaN, then a quiet one", &[snan, -f64::NAN]),
        ("two signaling NaNs", &[snan, nsnan]),
    ];
    for sv in servers {
        for &(name, xs) in seqs {
            check_bins_by(xs, sv.rule(), false, sv.sum(xs), &format!("{name} ({})", sv.name));
            check_bins_by(xs, sv.accum_rule(), true, sv.avg_sum(xs), &format!("{name}, avg ({})", sv.name));
        }
    }

    for (a, b, want) in [(-0.0_f64, -0.0_f64, -0.0_f64), (-0.0, 0.0, 0.0), (1.5, -1.5, 0.0)] {
        let row = |x: f64| {
            let mut r = Acc { n: 1, ..Acc::default() };
            r.set_f64(x);
            r
        };
        let mut d = Acc::default();
        d.merge(AccOp::SumF64Row, FIRST, &row(a)).unwrap();
        d.merge(AccOp::SumF64Row, FIRST, &Acc::default()).unwrap();
        d.merge(AccOp::SumF64Row, FIRST, &row(b)).unwrap();
        assert_eq!(d.f64().to_bits(), want.to_bits(), "row sum {a} + {b}");
    }
}
