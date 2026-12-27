/*
 * bm25/semi_cache.h - the key sets of the small tables a ranked scan tests an INCLUDE column against (SIFT_PRIV_SEMI), kept by the backend for the next statement.
 */
#ifndef SIFT_SEMI_CACHE_H
#define SIFT_SEMI_CACHE_H

#include "postgres.h"

#include "access/attnum.h"
#include "utils/snapshot.h"

/* the nset of an entry for a table that holds more keys than a scan tests (SIFT_SEMI_MAX_SET): there is no set to test */
#define SIFT_SEMI_OVER	(-1)

#ifdef SIFT_TESTING
extern uint64 sift_semi_cache_hits;
#endif

#endif							/* SIFT_SEMI_CACHE_H */
