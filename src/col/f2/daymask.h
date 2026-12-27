/*
 * col/f2/daymask.h - SEC_TIME_DAYMASK (0x0223): per-granule day-presence bitset
 * for the primary time column (time_cols[0]). Enables O(1) granule pruning on
 * short-window date/timestamp range queries when the table is ordered by a
 * non-time leading key (e.g. key_order = 'ent_id, dt').
 */
#ifndef SIFT_COL_F2_DAYMASK_H
#define SIFT_COL_F2_DAYMASK_H

#include "core/host.h"
#include "col/granule/granule.h"

typedef struct SiftDaymaskHdr
{
	uint32		magic;
	uint16		version;
	uint16		col;			/* 0-based leaf index of time_cols[0] */
	uint32		ngranules;
	uint32		flags;
	uint32		payload_len;
	uint32		pad;
} SiftDaymaskHdr;

StaticAssertDecl(sizeof(SiftDaymaskHdr) == 24, "SiftDaymaskHdr must be 24 bytes");

typedef struct SiftDaymaskGran
{
	int32		base_day;		/* min_day of granule */
	uint16		span;			/* max_day - min_day */
	uint8		mode;			/* SiftDaymaskMode */
	uint8		count;			/* SPARSE: n uint16 offsets (1..32); BITSET: n uint64 words (1..64) */
	uint64		data;			/* INLINE: 64-bit mask; SPARSE/BITSET: byte offset in payload */
} SiftDaymaskGran;

StaticAssertDecl(sizeof(SiftDaymaskGran) == 16, "SiftDaymaskGran must be 16 bytes");

typedef struct SiftDaymask
{
	const SiftDaymaskGran *grans;
	const uint8 *payload;
	uint32		ngranules;
	uint32		payload_len;
	uint16		col;
	bool		is_usec;
} SiftDaymask;

typedef struct SiftDaymaskBuilder SiftDaymaskBuilder;

extern SiftDaymaskBuilder *sift_daymask_begin(uint16 col, bool is_usec);
extern void sift_daymask_add_granule(SiftDaymaskBuilder *b, const SiftColIn *col, int nrows);

#endif							/* SIFT_COL_F2_DAYMASK_H */
