/*
 * agg/dictseen.h - the distinct strings of a column that the parts code by a dictionary, counted without expanding a row: a row of a batch is one bit of the dictionary of its part, and when the
 * scan leaves the part the strings of the bits that are set join the set of the strings seen so far (a hash table, the bytes in an arena), which holds each string once
 * whatever the number of parts that name it and the order of their dictionaries. What reaches the exact set of agg/distinct/distinct.h is that set, a string once, not a row of the scan.
 */
#ifndef SIFT_AGG_DICTSEEN_H
#define SIFT_AGG_DICTSEEN_H

#include "core/host.h"

/* A dictionary of a part: gen names the part (a generation is never reused), code c is the string bytes[off[c] .. off[c + 1]); it is valid for the call that gives it */
typedef struct SiftDictSrc
{
	uint64		gen;
	uint32		n;
	const uint32 *off;
	const char *bytes;
} SiftDictSrc;

/* A dictionary of more codes, or of more bytes, is not taken: the caller reads its rows as strings */

typedef struct SiftDictSeen SiftDictSeen;
typedef void (*SiftDictSeenEmit) (void *arg, const void *bytes, uint32 len);

#endif							/* SIFT_AGG_DICTSEEN_H */
