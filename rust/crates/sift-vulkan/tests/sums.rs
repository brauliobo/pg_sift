//! A sum that is not finite may be the overflow of finite values, which is an error, or the sum of an infinity that the
//! table holds, which is an answer. The device cannot tell, so the CPU runs such a scan.
use sift_gpu::job::JobSpec;
use sift_gpu::vk_consts::*;
use sift_vulkan::sums_are_finite;

const ROWS_AND_SUM: [u8; 2] = [SIFT_VK_AK_COUNT_STAR, SIFT_VK_AK_SUM_F];

fn spec(mode: u32, finish: u32, nkeys: u32, kinds: [u8; 2]) -> JobSpec {
    let mut spec = JobSpec { mode, finish, nkeys, naggs: 2, ..JobSpec::default() };
    spec.agg.iter_mut().zip(kinds).for_each(|(agg, kind)| agg.kind = kind);
    spec
}
/// Whether three groups pass whose words are zero but for `value` at `word` of the last one.
fn passes(spec: &JobSpec, group_words: usize, word: usize, value: f64) -> bool {
    let mut words = vec![0i64; 3 * group_words];
    words[2 * group_words + word] = value.to_bits() as i64;
    sums_are_finite(spec, group_words as u32, &words)
}
#[test]
fn a_sum_that_is_not_finite_is_refused() {
    let ungrouped = spec(SIFT_VK_UNGROUPED, SIFT_VK_FIN_GROUPS, 0, ROWS_AND_SUM);
    let dense = spec(SIFT_VK_DENSE, SIFT_VK_FIN_GROUPS, 1, ROWS_AND_SUM);
    let hash = spec(SIFT_VK_HASH, SIFT_VK_FIN_GROUPS, 2, ROWS_AND_SUM);
    let best = spec(SIFT_VK_HASH, SIFT_VK_FIN_TOPK, 2, ROWS_AND_SUM);
    for (spec, words, sum) in [(ungrouped, 7, 4), (dense, 7, 4), (hash, 10, 7), (best, 10, 7)] {
        assert!(passes(&spec, words, sum, -1e308));
        for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            assert!(!passes(&spec, words, sum, value), "{value} in mode {}", spec.mode);
        }
    }
    assert!(passes(&hash, 10, 0, f64::INFINITY), "a key is no sum");
}
#[test]
fn other_words_are_no_sums_of_floats() {
    let kinds = [SIFT_VK_AK_SUM_I, SIFT_VK_AK_MIN_F];
    let other = spec(SIFT_VK_UNGROUPED, SIFT_VK_FIN_GROUPS, 0, kinds);
    assert!(passes(&other, 7, 1, f64::INFINITY) && passes(&other, 7, 4, f64::INFINITY));
    let counts = [f64::INFINITY.to_bits() as i64; 4];
    assert!(sums_are_finite(&spec(SIFT_VK_HASH, SIFT_VK_FIN_DENSE_COUNT, 1, ROWS_AND_SUM), 0, &counts));
    assert!(sums_are_finite(&spec(SIFT_VK_HASH, SIFT_VK_FIN_COUNT, 1, ROWS_AND_SUM), 0, &[]));
    assert!(sums_are_finite(&JobSpec { mode: SIFT_VK_TOPN, ..JobSpec::default() }, 0, &counts));
}
