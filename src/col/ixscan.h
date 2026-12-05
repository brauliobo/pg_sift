/*
 * col/ixscan.h - the rows of a btree, read as PostgreSQL reads an index only scan when the btree can return every column the reader asks for and the relation is a heap under an MVCC
 * snapshot: from the index tuple on an all-visible page (whose heap page the read locks for SERIALIZABLE), else from the visible row of the heap.
 */
#ifndef SIFT_IXSCAN_H
#define SIFT_IXSCAN_H

#include "access/genam.h"
#include "access/skey.h"
#include "executor/tuptable.h"
#include "storage/buf.h"
#include "utils/rel.h"
#include "utils/snapshot.h"

#define SIFT_IXSCAN_ATTS 2
/* natts of a reader of the whole row: the heap row always */
#define SIFT_IXSCAN_ROW (-1)

typedef struct SiftIxScan
{
	Relation	rel;
	Relation	ix;
	Snapshot	snap;
	int			nkeys;
	int			natts;
	AttrNumber	att[SIFT_IXSCAN_ATTS];
	int			pos[SIFT_IXSCAN_ATTS];
	bool		ios;
	IndexScanDesc scan;
	TupleTableSlot *slot;		/* the heap row */
	TupleTableSlot *islot;		/* an index only row: the asked columns of the index tuple, every other column NULL */
	Buffer		vmbuf;
} SiftIxScan;

/* The position of att in the btree (a key or INCLUDE column it can return), 0: none */
extern int	sift_ix_att_pos(Relation ix, AttrNumber att);
/* The reader asks for the columns atts[0..natts) of rel and no other; nothing opens until the first rescan */
extern void sift_ixscan_init(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, const AttrNumber *atts, int natts);
/* ... the reader asks for (a, b) */
extern void sift_ixscan_init2(SiftIxScan *s, Relation rel, Relation ix, Snapshot snap, int nkeys, AttrNumber a, AttrNumber b);
extern void sift_ixscan_rescan(SiftIxScan *s, ScanKey keys);
/* The next visible row (NULL: none), valid until the next call */
extern TupleTableSlot *sift_ixscan_next_slot(SiftIxScan *s);
/* ... its columns (a, b) of sift_ixscan_init2 */
extern bool sift_ixscan_next(SiftIxScan *s, Datum *a, bool *na, Datum *b, bool *nb);
extern void sift_ixscan_end(SiftIxScan *s);

#endif							/* SIFT_IXSCAN_H */
