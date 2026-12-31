use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_SCALAR};
use sift_simd::bm25::{TF_BLOCK, TF_PAD, TfPosition, TfStreams, tf_decode};
use sift_simd::cpu::{SimdMode, rebind_mode};

struct Stored {
    ones: Vec<u8>,
    nibbles: Vec<u8>,
    escapes: Vec<u8>,
}

impl Stored {
    fn of(frequencies: &[u8], pad: usize) -> Self {
        let mut ones = vec![0; frequencies.len().div_ceil(8)];
        let (mut nibbles, mut escapes) = (Vec::new(), Vec::new());
        for (i, &tf) in frequencies.iter().enumerate().filter(|(_, tf)| **tf > 1) {
            ones[i / 8] |= 1 << (i % 8);
            nibbles.push((tf - 2).min(15));
            escapes.extend((tf >= 17).then(|| tf - 17));
        }
        let mut nibbles = nibbles.chunks(2).map(|n| n[0] | n.get(1).unwrap_or(&0) << 4).collect::<Vec<_>>();
        [&mut ones, &mut nibbles, &mut escapes].into_iter().for_each(|stream| stream.resize(stream.len() + pad, 0xAA));
        Self { ones, nibbles, escapes }
    }

    fn streams(&self) -> TfStreams<'_> {
        TfStreams { ones: &self.ones, nibbles: &self.nibbles, escapes: &self.escapes }
    }
}

fn frequencies(seed: u64, len: usize, most: u64) -> Vec<u8> {
    let mut state = seed * 2 + 1;
    let mut below = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    (0..len).map(|_| below(most) as u8 + 1).collect()
}

/// Switches to a level, unless this CPU lacks it. A job that must run a level names it in `SIFT_EXPECT_SIMD`.
fn switch_to(mode: SimdMode, level: u32, name: &str) -> bool {
    let runs = rebind_mode(mode).active == level;
    if !runs {
        eprintln!("{name}: not tested, this CPU lacks it");
        assert_ne!(std::env::var("SIFT_EXPECT_SIMD").as_deref(), Ok(name), "this job must run {name}");
    }
    runs
}

#[test]
fn every_kernel_decodes_every_length_from_every_start() {
    let levels = [
        (SimdMode::Scalar, SIFT_SIMD_SCALAR, "scalar"),
        (SimdMode::Avx2, SIFT_SIMD_AVX2, "avx2"),
        (SimdMode::Avx512, SIFT_SIMD_AVX512, "avx512"),
    ];
    for (mode, level, name) in levels {
        if !switch_to(mode, level, name) {
            continue;
        }
        for (seed, most) in [1, 2, 3, 16, 17, 18, 40, 255].into_iter().enumerate() {
            let want = frequencies(seed as u64 + 1, 700, most);
            let stored = Stored::of(&want, TF_PAD);
            for start in [0, 1, 7, 8, 63, 64, 65, 130] {
                let at = tf_decode(&mut vec![0; 704], stored.streams(), TfPosition::default(), start as u32);
                for count in (0..=TF_BLOCK * 2 + 1).chain([255, 256, 257, 512]) {
                    let mut out = vec![0; count.next_multiple_of(TF_BLOCK)];
                    let end = tf_decode(&mut out, stored.streams(), at, count as u32);
                    assert_eq!(out[..count], want[start..start + count], "{mode:?} {most} {start} {count}");
                    assert_eq!(end.rank as usize, start + count);
                }
            }
        }
    }
    rebind_mode(SimdMode::Auto);
}

/// Without its padding, each stream is refused before anything is read.
#[test]
fn a_stream_without_its_padding_is_refused() {
    let stored = Stored::of(&frequencies(3, 300, 40), TF_PAD);
    let whole = stored.streams();
    let shorter = [
        TfStreams { ones: &whole.ones[1..], ..whole },
        TfStreams { nibbles: &whole.nibbles[1..], ..whole },
        TfStreams { escapes: &whole.escapes[1..], ..whole },
    ];
    let decode = |streams, room| tf_decode(&mut vec![0; room], streams, TfPosition::default(), 300);
    assert_eq!(decode(whole, 320).rank, 300);
    for (i, streams) in shorter.into_iter().enumerate() {
        assert!(std::panic::catch_unwind(|| decode(streams, 320)).is_err(), "stream {i}");
    }
    assert!(std::panic::catch_unwind(|| decode(whole, 319)).is_err());
}
