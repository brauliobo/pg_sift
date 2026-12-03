/*
 * agg/hybrid/core.h - Sift Hybrid Aggregate without the executor: the rows of a ranked text match and a structured scan, folded into groups with no heap fetch where the store decides
 * visibility, and no score computed where the query never reads one. It drives the two directions of agg/hybrid/hybrid.h and hands every batch to a fold: the executor's fold is the
 * vectors and groups of agg/, the test's a handful of accumulators. Portable (core/host.h).
 *
 * B-Agg: the text scan streams its hits (unordered, unscored when no sift.score is read) in chunks that fit the byte budget; the store scan, bound to each chunk's bridge, folds the
 * rows of the bridge that its quals keep.
 * A-Agg: the store scan fills the candidate bridge; the text scan,
 * restricted to the candidates, yields the hits among them; the store scan, bound to the bridge of those hits and still holding every structured qual, folds their rows. A candidate
 * bridge that went lossy under its byte budget yields hits that no qual of the store has seen: the third pass keeps the quals, so they are decided there, and none is counted wrongly.
 */
#ifndef SIFT_HYBRID_AGG_CORE_H
#define SIFT_HYBRID_AGG_CORE_H

#include "agg/hybrid/hybrid.h"

/* The cheaper direction of a folded scan; NONE when neither beats the standard plan. */
extern SiftHybridDir sift_hybrid_agg_choose(SiftHybridEst *est, SiftHybridCosts *costs);

/* B-Agg: every chunk of hits folded; returns the chunks */
extern uint64 sift_hybrid_agg_b(SiftHybridRun *run, SiftHybridHitFn hits, void *hits_arg, bool reads_score, SiftHybridSink fold, void *fold_arg);
/* B-Agg (unscored): folds compact page-mask chunks in a single pass when they fit work_mem */
extern uint64 sift_hybrid_agg_b_pages(SiftHybridRun *run, SiftHybridPageFn pages, void *pages_arg, SiftHybridSink fold, void *fold_arg);

#endif							/* SIFT_HYBRID_AGG_CORE_H */
