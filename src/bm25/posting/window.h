/*
 * bm25/posting/window.h - Streaming window helpers moved into `#![forbid(unsafe_code)]`
 * Rust (`sift_bm25::posting::stream_driver`). Kept for `src/portable.list`.
 */
#ifndef SIFT_POSTING_WINDOW_H
#define SIFT_POSTING_WINDOW_H

extern void sift_rs_post_expand_bounds(SiftGroupBounds *bounds, const uint32 *keys,
									   const SiftGroupScore *score, const uint8 *row, uint32 n);

#endif
