/*
 * agg/win/dict.h - partition-owned string dictionary for repeated window text arguments.
 *
 * Each distinct non-NULL string in a partition is stored once in the partition's memory context
 * and referenced from buffered frame rows by its 32-bit dictionary code.
 */
#ifndef SIFT_AGG_WIN_DICT_H
#define SIFT_AGG_WIN_DICT_H

#include "postgres.h"
#include "storage/buffile.h"
#include "utils/memutils.h"

typedef struct SiftWinVarLoc
{
	int64		off;
	uint32		len;
} SiftWinVarLoc;

typedef struct SiftWinDict
{
	text	  **vals;
	uint32	   *len;
	uint64	   *hashes;
	uint32	   *ht;				/* 0 = empty, code + 1 = occupied */
	uint32		n;
	uint32		cap;
	uint32		ht_cap;
	uint64		bytes;
	uint64		hits;			/* cumulative code reuses across partitions */
	uint64		entries;		/* cumulative distinct entries inserted across partitions */
} SiftWinDict;

/* Clear per-partition table pointers (memory owned by part_cx); preserves cumulative stats */
extern void sift_win_dict_reset(SiftWinDict *d);

/* Estimated additional bytes needed if (p, len) were interned (0 if already present) */
extern uint64 sift_win_dict_extra_bytes(const SiftWinDict *d, const uint8 *p, uint32 len);

/* Intern (p, len) in cx, returning its 32-bit code and adding newly allocated bytes to *added */
extern uint32 sift_win_dict_intern(SiftWinDict *d, MemoryContext cx, const uint8 *p, uint32 len, uint64 *added);

/* Write each unique dict string once to var_spill, returning code -> VarLoc in cx */
extern SiftWinVarLoc *sift_win_dict_spill(const SiftWinDict *d, MemoryContext cx, BufFile *var_spill, int64 *var_off);

/* Serialize a varlena Datum (or text when is_str) to var_spill, opening it in cxt if needed */
extern SiftWinVarLoc sift_win_var_write(MemoryContext cxt, BufFile **var_spill, int64 *var_off,
										bool is_str, bool typbyval, int16 typlen, Datum d, bool seek);

/* Restore a spilled varlena Datum (or text when is_str) from var_spill into tmp_cx */
extern Datum sift_win_var_read(BufFile *var_spill, const SiftWinVarLoc *loc, bool is_str, MemoryContext tmp_cx);

static inline text *
sift_win_dict_get(const SiftWinDict *d, uint32 code)
{
	return d->vals[code];
}

#endif							/* SIFT_AGG_WIN_DICT_H */
