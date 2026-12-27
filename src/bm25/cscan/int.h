/*
 * bm25/cscan/int.h - shared between cscan.c and cscan_keyed.c.
 */
#ifndef SIFT_CSCAN_INT_H
#define SIFT_CSCAN_INT_H

#include "utils/sortsupport.h"

#include "bm25/eval/eval.h"
#include "bm25/hitspill.h"
#include "bm25/planner/planner.h"

typedef enum SiftColKind
{
	COL_VAR,					/* heap column attno (0: whole row, < 0: system column) */
	COL_SCORE,
	COL_MAX_SCORE,
	COL_COUNT
} SiftColKind;

typedef struct SiftCol
{
	SiftColKind kind;
	int			attno;
	int			gidx;			/* SIFT_MODE_COUNT: index into gcol[] for COL_VAR */
} SiftCol;

/* Heap pages of an unordered scan read ahead, and the gap from the previous page that is worth a read of its own */
#define PREFETCH_PAGES	16
#define PREFETCH_GAP	8
/*
 * A match of a keyed scan that is among the rows of the best leading keys: its index entry, its keys (those
 * of the boundary row for the rows tied with it) and the score the ranker gives it
 */
typedef struct KeyRow
{
	ItemPointerData tid;
	float4		score;
	Datum	   *key;
	bool	   *isnull;
} KeyRow;

/* A hint larger than this makes the ranker keep more hits than it is likely to hand out: it grows its search past it */
#define LIMIT_HINT_MAX	(1 << 20)

#endif
