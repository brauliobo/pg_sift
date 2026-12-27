/*
 * bm25/score_fallback.h - Sift BM25 Score Scan: sift.score() and sift.max_score() of a relation that no sift index scan serves.
 */
#ifndef SIFT_SCORE_FALLBACK_H
#define SIFT_SCORE_FALLBACK_H

#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

extern PGDLLIMPORT const CustomPathMethods sift_fallback_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_fallback_plan_methods;

#endif							/* SIFT_SCORE_FALLBACK_H */
