def median_pair(pairs):
    """The (first, second) pair of back-to-back samples whose second / first ratio is the median: both samples of a pair see
    the same host state, so a pair that load slowed on one side only is an outlier."""
    return sorted(pairs, key=lambda pair: pair[1] / pair[0])[len(pairs) // 2]
