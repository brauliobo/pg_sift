/*
 * col/f2/scope/ixscan.h - the rows (a, b) of a btree of a scope relation, read as PostgreSQL reads an index only scan when the btree holds both columns and the relation is a heap under an MVCC
 * snapshot: from the index tuple on an all-visible page (whose heap page the read locks for SERIALIZABLE), else from the visible row of the heap.
 */
#ifndef SIFT_F2_SCOPE_IXSCAN_H
#define SIFT_F2_SCOPE_IXSCAN_H

#include "access/genam.h"
#include "access/skey.h"
#include "executor/tuptable.h"
#include "storage/buf.h"
#include "utils/rel.h"
#include "utils/snapshot.h"

typedef struct SiftF2sIxScan
{
	Relation	rel;
	Relation	ix;
	Snapshot	snap;
	int			nkeys;
	AttrNumber	att[2];
	int			pos[2];
	bool		ios;
	IndexScanDesc scan;
	TupleTableSlot *slot;
	Buffer		vmbuf;
} SiftF2sIxScan;

/* The position of att in the btree (a key or INCLUDE column it can return), 0: none */
extern int	sift_f2s_ix_att_pos(Relation ix, AttrNumber att);
/* Nothing opens until the first rescan */
extern void sift_f2s_ixscan_init(SiftF2sIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, AttrNumber a, AttrNumber b);
extern void sift_f2s_ixscan_rescan(SiftF2sIxScan *s, ScanKey keys);
extern bool sift_f2s_ixscan_next(SiftF2sIxScan *s, Datum *a, bool *na, Datum *b, bool *nb);
extern void sift_f2s_ixscan_end(SiftF2sIxScan *s);

#endif							/* SIFT_F2_SCOPE_IXSCAN_H */
