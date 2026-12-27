/*
 * bm25/prefix.h - postings of a prefix with more terms than sift.max_expansions.
 */
#ifndef SIFT_PREFIX_H
#define SIFT_PREFIX_H

#include "bm25/segment/segment.h"

/* kB of postings one pass of a wide prefix gathers: past it the superblocks are built in windows that fit (a test GUC) */
extern PGDLLIMPORT int sift_prefix_gather_kb;

#endif							/* SIFT_PREFIX_H */
