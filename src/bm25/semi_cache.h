/*
 * bm25/semi_cache.h - the key sets of the small tables a ranked scan tests an INCLUDE column against (SIFT_PRIV_SEMI), kept by the backend for the next statement.
 */
#ifndef SIFT_SEMI_CACHE_H
#define SIFT_SEMI_CACHE_H

#include "postgres.h"

#include "access/attnum.h"
#include "utils/snapshot.h"

#ifdef SIFT_TESTING
extern uint64 sift_semi_cache_hits;
#endif

#endif							/* SIFT_SEMI_CACHE_H */
