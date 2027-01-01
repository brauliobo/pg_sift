use super::*;
use crate::{SIFT_CT_ARRAY, SIFT_CT_PACKED, SIFT_GROUPED, SIFT_LIST};
use std::collections::BTreeSet;

struct Set {
    tids: Vec<u64>,
    tf: Vec<u8>,
    blob: Option<Vec<u8>>,
}
impl Set {
    fn generate(rng: &mut Random) -> Self {
        let width = rng.pick(&[1, 7, 8, 9, 16, 17, 32, 33, 64, 65, 100, 180, 255, 256, 257, 291, 400, 450, 512]);
        let span = if rng.below(2) == 0 { 100000 } else { 600 };
        let span = 1 + rng.below(span);
        let limit = if rng.below(10) == 0 {
            3
        } else if rng.below(3) == 0 {
            60000
        } else {
            3000
        };
        let n = rng.below(limit);
        let full = rng.below(8) == 0;
        let mut base = rng.pick(&[0u64, 12345, u32::MAX as u64 - 3000, 0xfffffe00, 1 << 24]);
        let n = if full {
            (1 + rng.below(300)) * width
        } else {
            base += rng.below(1000) as u64;
            n
        };
        let mut tids: Vec<_> = (0..n)
            .map(|i| {
                let page = if full { i / width } else { rng.below(span) };
                let off = if full {
                    i % width + 1
                } else if rng.below(4) == 0 {
                    width
                } else {
                    1 + rng.below(width)
                };
                ((base + page as u64).min(u32::MAX as u64) << 16) | off as u64
            })
            .collect();
        tids.sort_unstable();
        tids.dedup();
        let tf = tids
            .iter()
            .map(|_| {
                if full {
                    1 + rng.below(20) as u8
                } else if rng.below(8) == 0 {
                    rng.next() as u8
                } else {
                    1 + rng.below(3) as u8
                }
            })
            .collect();
        Self { tids, tf, blob: None }
    }
    fn prepare(&mut self, mode: usize) {
        let (kind, ctype) = match mode {
            0 => (0, 0),
            1 => (SIFT_LIST, 0),
            2 => (SIFT_GROUPED, 1),
            3 => (SIFT_GROUPED, SIFT_CT_ARRAY),
            4 => (SIFT_GROUPED, SIFT_CT_PACKED),
            _ => return,
        };
        let opts = SiftEncOpts { kind, ctype, tf: i32::from(mode != 3), ..Default::default() };
        self.blob = Some(encode(&self.tids, &self.tf, &self.tf, opts));
    }
    fn input(&self) -> Input<'_> {
        self.blob.as_deref().map_or(Input::Raw(&self.tids), Input::Blob)
    }
    fn keylist(&self, out: &mut [u64]) {
        let n = self.tids.len() as u32;
        let mut bytes = vec![0; sift_encode_bound(n)];
        unsafe {
            let len = sift_keylist_encode(self.tids.as_ptr(), n, bytes.as_mut_ptr());
            assert!(len > 0 && len <= bytes.len());
            assert_eq!(sift_keylist_decode(bytes.as_ptr(), len, out.as_mut_ptr()), n);
        }
        assert_eq!(&out[..n as usize], self.tids);
    }
    fn seeks(&self, rng: &mut Random, out: &mut [u64]) {
        let Some(&last) = self.tids.last() else { return };
        let mut c = Cursor::open(self.input());
        let mut target = 0;
        for _ in 0..20 {
            target += rng.below(((gid(last) - target) / 4 + 2) as usize) as u32;
            let at = self.tids.partition_point(|&t| gid(t) < target);
            let group = c.seek(target);
            if at == self.tids.len() {
                assert!(group.is_none());
                break;
            }
            let g = group.unwrap();
            target = gid(self.tids[at]);
            assert_eq!(g.gid, target);
            let tail = &self.tids[at..];
            let expected = &tail[..tail.partition_point(|&t| gid(t) == target)];
            let n = group_tids(&g, None, out);
            assert_eq!(&out[..n], expected);
            assert_eq!(unsafe { crate::chunk::sift_grp_count(&g) } as usize, n);
            let mask = [rng.next() & rng.next(), rng.next(), rng.next() | rng.next(), rng.pick(&[0, u64::MAX])];
            let n = group_tids(&g, Some(&mask), out);
            assert!(out[..n].iter().eq(expected.iter().filter(|&&t| {
                let pg = ((t >> 16) & 255) as usize;
                mask[pg / 64] >> (pg % 64) & 1 != 0
            })));
        }
        assert!(c.seek(gid(last) + 1).is_none());
    }
}
fn verify(mut cursor: Cursor<'_>, expected: &[u64], out: &mut [u64]) {
    let n = unsafe { sift_tids(&mut cursor.raw, out.as_mut_ptr()) };
    assert_eq!(&out[..n], expected);
}
fn check_groups(sets: &[Set; 3], out: &mut [u64], rank: &mut [u32]) {
    let mut both = join(Op::And, &[sets[0].input(), sets[1].input()]);
    while let Some(g) = both.next() {
        let n = group_tids(&g, None, out);
        for (i, (child, set)) in both.children.iter().zip(sets).enumerate() {
            let src = &child.raw;
            if src.tf.bound() {
                assert_eq!(ranks(&src.g, &g, rank), n);
                for (&r, &tid) in rank[..n].iter().zip(&out[..n]) {
                    let r = r as usize;
                    assert_eq!(set.tids[r], tid);
                    let value = src.tf[r / 2] >> ((r % 2) * 4) & 15;
                    assert_eq!(u32::from(value), sift_tf_quant(u32::from(set.tf[r])));
                }
            }
            if i == 0 && src.ub.bound() {
                let start = src.g.base as usize;
                let expected = set.tf[start..][..src.g.n as usize].iter().copied().max().unwrap_or(0);
                assert_eq!(src.ub[unsafe { src.u.gr.i } as usize], expected);
            }
        }
    }
}
fn round(rng: &mut Random, out: &mut [u64], rank: &mut [u32]) {
    let mut sets: [Set; 3] = std::array::from_fn(|_| Set::generate(rng));
    if rng.below(3) == 0 {
        sets[1].tids = sets[0].tids.clone();
        sets[1].tf.resize(sets[0].tids.len(), 1);
    }
    for s in &mut sets {
        s.prepare(rng.below(6));
    }
    let inputs = sets.each_ref().map(Set::input);
    let [a, b, c] = sets.each_ref().map(|s| s.tids.iter().copied().collect::<BTreeSet<_>>());
    verify(Cursor::open(inputs[0]), &sets[0].tids, out);
    assert_eq!(Cursor::open(inputs[0]).count(), a.len());
    for (op, expected) in OPS.into_iter().zip([&a & &b, &a | &b, &a - &b]) {
        let expected: Vec<_> = expected.into_iter().collect();
        verify(join(op, &inputs[..2]), &expected, out);
        assert_eq!(join(op, &inputs[..2]).count(), expected.len());
    }
    check_groups(&sets, out, rank);
    let triple = |op, expected: BTreeSet<u64>, out: &mut [u64]| {
        verify(join(op, &inputs), &expected.into_iter().collect::<Vec<_>>(), out)
    };
    triple(Op::And, &(&a & &b) & &c, out);
    triple(Op::Or, &(&a | &b) | &c, out);
    let nested = Cursor::join(Op::And, vec![Cursor::open(inputs[0]), join(Op::Or, &inputs[1..])]);
    verify(nested, &(&a & &(&b | &c)).into_iter().collect::<Vec<_>>(), out);
    sets[0].seeks(rng, out);
    sets[0].keylist(out);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_codec_properties(iterations: u32) {
    sift_init();
    let mut rng = Random(SIFT_FIB64);
    let mut out = vec![0u64; 4 * 200000];
    let mut rank = vec![0u32; MAX_GROUP];
    for isa in isas() {
        for _ in 0..iterations {
            round(&mut rng, &mut out, &mut rank);
        }
        println!("{isa}: {iterations} rounds, 0 failures");
    }
}
