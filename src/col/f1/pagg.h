/*
 * col/f1/pagg.h - the pre-aggregates of a unit through the column source (docs/COL-PREAGG.md): what a consumer may ask of the unit it
 * holds from sift_col_next, with the visibility rule built in. PostgreSQL side of src/col/f1/preagg/preagg.h (the formats, portable).
 */
#ifndef SIFT_COL_PAGG_H
#define SIFT_COL_PAGG_H

#include "nodes/bitmapset.h"

#include "col/col.h"
#include "col/f1/preagg/preagg.h"
#include "col/f1/seg/seg.h"

/* The stored unit behind a source unit; false for an in-memory one (write buffer, delta batch), which has no sidecar (col/f1/scan/unit.c) */
extern bool sift_col_unit_stored(const SiftColUnit *unit, SiftColSegment **seg, uint32 *u);
/* A group of units (sift_col_super): its segment and the index of its group there; false for any other unit */
extern bool sift_col_unit_super(const SiftColUnit *unit, SiftColSegment **seg, uint32 *k);

extern int	sift_col_unit_net_rows(const SiftColUnit *unit);
extern uint32 sift_col_unit_net_dead(const SiftColUnit *unit);

/* A range of the keys of a leaf: [lo, hi] of an integer leaf, or for a text leaf the strings from slo to shi (NULL: no bound; excl: the bound itself is out) under the collation collid */
typedef struct SiftColRange
{
	bool		str;
	int64		lo;
	int64		hi;
	const char *slo;
	const char *shi;
	uint32		slolen;
	uint32		shilen;
	bool		slo_excl;
	bool		shi_excl;
	Oid			collid;
} SiftColRange;

/* Per leaf of the index definition: the dims and measures a default or configured spec asks for (planner side, docs/COL-PREAGG.md section 3) */
struct RelationData;
extern void sift_col_pagg_spec(struct RelationData *index, SiftCPaggSpec *spec);

#endif							/* SIFT_COL_PAGG_H */
