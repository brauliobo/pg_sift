/*
 * agg/star/keys.h - the scan keys of the fact index that the keys of a dimension of a star join prove: the range of an integer key, and the values themselves when the dimension holds few
 * (the in_keys_max integers of the format, SIFT_STAR_EXACT_MAX strings of text or values of a fixed-length type) as an IN list, which the zones, the marks and the point directory of the
 * parts prune by.
 */
#ifndef SIFT_AGG_V6_STAR_KEYS_H
#define SIFT_AGG_V6_STAR_KEYS_H

#include "postgres.h"

#include "access/skey.h"
#include "utils/relcache.h"

#include "agg/ext.h"
#include "agg/star/star.h"

/*
 * The scan keys of the fact column of key k of xd (of the index) that the keys of its table d prove, added at out[*n], with at most in_max integers in an IN list (SiftZoneOps.in_keys_max);
 * false when none: a type the zones or an IN list do not hold
 */
extern bool sift_v6_star_push_keys(const SiftV6XDim *xd, const SiftStarDim *d, int k, Relation index, uint32 in_max, ScanKey out, int *n);

#endif							/* SIFT_AGG_V6_STAR_KEYS_H */
