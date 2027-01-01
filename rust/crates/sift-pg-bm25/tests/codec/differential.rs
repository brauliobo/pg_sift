use super::*;
use sift_bm25::bitmap::check_blob_cstr;

fn sample(r: &mut Random, first_tf: &mut u8) -> Vec<u8> {
    let width = r.pick(&[1, 7, 8, 9, 17, 33, 65, 100, 255, 257, 291, 450, 512]);
    let span = r.pick(&[200000, 700]);
    let span = 1 + r.below(span);
    let limit = if r.below(8) == 0 {
        4
    } else if r.below(3) == 0 {
        20000
    } else {
        400
    };
    let n = r.below(limit);
    let base = if r.below(4) == 0 { u32::MAX as usize - 3000 } else { r.below(5000) };
    let mut tids: Vec<_> = (0..n)
        .map(|_| {
            let block = (base + r.below(span)).min(u32::MAX as usize);
            (block as u64) << 16 | (1 + r.below(width)) as u64
        })
        .collect();
    tids.sort_unstable();
    tids.dedup();
    let mut tf: Vec<u8> = tids
        .iter()
        .map(|_| {
            let lim = if r.below(8) == 0 { 255 } else { 3 };
            (1 + r.below(lim)) as u8
        })
        .collect();
    if tids.is_empty() {
        tids.push(65537);
        tf.push(*first_tf);
    } else {
        *first_tf = tf[0];
    }
    let bounds: Vec<u8> = tids.iter().map(|_| r.next() as u8).collect();
    let kind = if r.below(3) == 0 { 0 } else { 1 + r.below(2) as i32 };
    encode(
        &tids,
        &tf,
        &bounds,
        SiftEncOpts { kind, ctype: r.below(4) as i32, tf: r.below(2) as i32, ..Default::default() },
    )
}
fn mutate(r: &mut Random, bytes: &mut Vec<u8>, other: &[u8]) {
    const WORDS: [u32; 13] =
        [0, 1, 2, 127, 128, 255, 256, 65535, 65536, 0x7fffffff, 0x80000000, 0xffffffff, 0xfffffff0];
    for _ in 0..=r.below(4) {
        let len = bytes.len();
        let i = r.below(len);
        match r.below(9) {
            0 => bytes[i] ^= 1 << r.below(8),
            1 => bytes[i] = r.next() as u8,
            2 => bytes[i] = r.pick(&[255, 0]),
            3 if i + 4 <= len => {
                let v = r.pick(&WORDS).wrapping_add(r.below(3) as u32).wrapping_sub(1);
                bytes[i..i + 4].copy_from_slice(&v.to_ne_bytes());
            }
            4 if len > 8 => {
                let max = r.pick(&[len / 2, 4]);
                bytes.truncate(len - 1 - r.below(max));
            }
            5 => {
                let j = r.below(other.len());
                let n = 16.min(len - i).min(other.len() - j);
                bytes[i..i + n].copy_from_slice(&other[j..j + n]);
            }
            6 => {
                for b in bytes[i..].iter_mut().take(8) {
                    *b = r.next() as u8;
                }
            }
            7 if i + 8 <= len => bytes[i..i + 8].fill(r.pick(&[0, 255])),
            8 => bytes[i % 16] ^= 1 << r.below(8),
            _ => {}
        }
    }
}
fn drain(mut cursor: Cursor<'_>, out: &mut [u64]) -> usize {
    let mut last = None;
    let mut n = 0;
    while let Some(g) = cursor.next() {
        assert!(last.is_none_or(|id| g.gid > id));
        last = Some(g.gid);
        let got = group_tids(&g, None, &mut out[n..]);
        assert_eq!(got, unsafe { crate::chunk::sift_grp_count(&g) } as usize);
        assert_eq!(got, unsafe { (active_kernels().count_mask)(&g, [u64::MAX; 4].as_ptr()) } as usize);
        n += got;
    }
    n
}
fn exercise(r: &mut Random, blob: &[u8], other: Option<&[u8]>) {
    let mut out = vec![0; MAX_GROUP * 4 + 8];
    let mut reference = None;
    let input = Input::Blob(blob);
    for isa in isas() {
        let n = drain(Cursor::open(input), &mut out);
        assert_eq!(n, sift_rs_blob_n(blob).unwrap() as usize);
        let ids = &out[..n];
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
        assert!(ids.iter().all(|&t| (1..=512).contains(&(t & 65535))));
        assert_eq!(reference.get_or_insert_with(|| ids.to_vec()), ids, "{isa}");
        let mut cursor = Cursor::open(input);
        for _ in 0..6 {
            let target = if n == 0 { 0 } else { gid(r.pick(ids)) };
            if let Some(g) = cursor.seek(target + r.below(2) as u32) {
                assert!(g.gid >= target);
            }
        }
        assert_eq!(Cursor::open(input).count(), n);
        if let Some(other) = other {
            let pair = [input, Input::Blob(other)];
            let [and, or, except] = OPS.map(|op| {
                let got = drain(join(op, &pair), &mut out);
                assert_eq!(got, join(op, &pair).count(), "{op:?}");
                got
            });
            assert!(and <= or && except <= n);
        }
        let mut cursor = Cursor::open(input);
        if let Some(g) = cursor.next() {
            let mut rank = vec![0; MAX_GROUP];
            let k = ranks(&g, &g, &mut rank);
            assert!(rank[..k].iter().copied().eq(0..k as u32));
        }
    }
    sift_set_isa(0);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_codec_sample(seed: u64, iter: u64, first_tf: &mut u8) -> bool {
    let mut r = Random((seed.wrapping_mul(SIFT_FIB64) ^ iter.wrapping_add(1).wrapping_mul(0xbf58476d1ce4e5b9)) | 1);
    for _ in 0..4 {
        r.next();
    }
    let (a, b) = (sample(&mut r, first_tf), sample(&mut r, first_tf));
    let (mut left, mut right) = (a.clone(), b.clone());
    let changed = r.below(8) != 0;
    if changed {
        mutate(&mut r, &mut left, &b);
    }
    if r.below(3) == 0 {
        mutate(&mut r, &mut right, &a);
    }
    let valid = check_blob_cstr(&left).is_none();
    assert!(changed || valid, "valid blob rejected at seed {seed}, iteration {iter}");
    if valid {
        let (n, m) = (left.len(), right.len());
        let other = check_blob_cstr(&right).is_none();
        left.resize(n + 64, 0);
        right.resize(m + 64, 0);
        exercise(&mut r, &left[..n], other.then_some(&right[..m]));
    }
    valid
}
