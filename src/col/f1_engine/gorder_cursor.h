/*
 * col/f1_engine/gorder_cursor.h - the global order of a leaf of a Format 1 index (col/f1/gorder/gorder.h) as the rows a snapshot sees, in the order of an ORDER BY on the leaf.
 * The entries of the stored segments and of the write buffers are (key, heap address) of rows as of the build: the merge of them (col/f1/amscan/ord_merge.h) gives them in order and the cursor has each
 * confirmed. A row that is live on a page every snapshot sees is exact and the heap is not read (the units hold its values); a row the unit holds on another page, or one a write buffer holds, is fetched
 * for the snapshot and must hold the key of its entry (an UPDATE that changed the key leaves the old entry on the version that is no longer the row); a row the segment lost is fetched the same way,
 * as a delete that aborted leaves it lost and live.
 */
#ifndef SIFT_COL_F1_ENGINE_F1_GORDER_CURSOR_H
#define SIFT_COL_F1_ENGINE_F1_GORDER_CURSOR_H

#include "postgres.h"

#include "access/attnum.h"
#include "executor/tuptable.h"
#include "storage/itemptr.h"
#include "utils/palloc.h"
#include "utils/relcache.h"
#include "utils/snapshot.h"

#include "col/f1/amscan/ord_merge.h"

typedef struct SiftF1GOrd SiftF1GOrd;

/* The key leaf of an index: the column of the index that holds the attribute alone, the attribute of the heap, and its type (int2, int4, int8, date, timestamp, timestamptz, or text under collid) */
typedef struct SiftF1GOrdSpec
{
	Relation	heap;
	Relation	index;
	Snapshot	snapshot;
	int			leaf;
	AttrNumber	heap_att;
	Oid			typid;
	Oid			collid;			/* a text key: the collation of the order (InvalidOid for a key of integers) */
	bool		desc;
	bool		nulls_first;
	uint32		rows;			/* the rows the scan will take: the order of the write buffers is sorted for so many */
	uint64		budget;			/* the entries the walk may examine: past them it ends (sift_f1_gord_over) */
	uint64		fetches;		/* the heap rows it may fetch to confirm or test an entry: past them it ends; an exact entry it passes over is not fetched */
	const SiftOrdBound *bound;	/* the range of the key the conditions of the query give (NULL: none) */
} SiftF1GOrdSpec;

typedef struct SiftF1GRow
{
	ItemPointerData tid;		/* the address of the entry: the row the snapshot sees hangs from it */
	int64		key;			/* the key; of a text key, its rank in the source (str is the string) */
	bool		isnull;
	bool		held;			/* the heap row is in the slot of the cursor */
	bool		exact;			/* live and visible to every snapshot: the units hold the values of the row (sift_f1_gord_values) */
	int			src;
	const char *str;			/* a text key: the string of the key, valid until the next call */
	uint32		slen;
} SiftF1GRow;

/*
 * The index reader of the walks of one statement over one index (the probes of a LATERAL): a walk reads through the reader the walk before it left, which keeps the exactness of its units, as long
 * as it has the same snapshot and its segments stand in the directory; otherwise through a new one. Made in cx, the reader closed by sift_f1_gord_keep_end
 */
typedef struct SiftF1GOrdKeep SiftF1GOrdKeep;
extern SiftF1GOrdKeep *sift_f1_gord_keep_new(MemoryContext cx);
extern void sift_f1_gord_keep_end(SiftF1GOrdKeep *k);

/*
 * NULL when the stored orders cannot answer (a segment lacks the order of the leaf, a write buffer holds a value the order cannot, the arrays are grouped by a leaf the bound pins no value of);
 * keep: the reader to read through (NULL: one of its own)
 */
extern SiftF1GOrd *sift_f1_gord_open(MemoryContext cx, const SiftF1GOrdSpec *spec, SiftF1GOrdKeep *keep);
/* The next entry, in order: exact, or for sift_f1_gord_confirm to have the heap say whether the snapshot sees its row; false at the end, or where the order is not known any further (sift_f1_gord_short) */
extern bool sift_f1_gord_next(SiftF1GOrd *g, SiftF1GRow *row);
/* The heap has a version of the row of the entry that the snapshot sees and that holds the key of the entry (an UPDATE that changed the key leaves the old entry on a version that is no longer the row): it is held */
extern bool sift_f1_gord_confirm(SiftF1GOrd *g, SiftF1GRow *row);
/* Before the first sift_f1_gord_next: takes off the front of the order entries that are certainly among the first n rows, without their keys, and returns the rows the snapshot sees among them (those of
 * exact entries, and those of the others the heap confirms); 0 when the order cannot be cut (sift.test_col_gorder_noskip, the ends of an order, NULL rows first) */
extern uint64 sift_f1_gord_skip(SiftF1GOrd *g, uint64 n);
/* The heap row of the entry sift_f1_gord_next gave last (held), or of an exact entry it gave before, in a slot of the cursor until the next call */
extern TupleTableSlot *sift_f1_gord_row(SiftF1GOrd *g, SiftF1GRow *row);
/* The values of integer leaf of exact rows read from the units: val[k] for tid[k] of source src[k], st[k] 1 a value, 2 a NULL, 0 not read (sift_col_gorder_values) */
extern void sift_f1_gord_values(SiftF1GOrd *g, int leaf, const int *src, const SiftKey *tid, uint32 n, int64 *val, uint8 *st);
/* The heap rows the cursor fetched that the snapshot sees */
extern uint64 sift_f1_gord_fetched(const SiftF1GOrd *g);
/* The entries examined so far, and whether the walk ended because it examined more than its budget: the rows given are the order's first, those it would give next are not known */
extern uint64 sift_f1_gord_examined(const SiftF1GOrd *g);
extern bool sift_f1_gord_over(const SiftF1GOrd *g);
/* A segment that keeps the ends of its order only has more entries after the last it gave: the rows given are the order's first, those it would give next are not known */
extern bool sift_f1_gord_short(const SiftF1GOrd *g);
/* The heap rows the walk may fetch from now on (SiftF1GOrdSpec.fetches) */
extern void sift_f1_gord_fetches(SiftF1GOrd *g, uint64 fetches);
/* The rows a Top-N of the walk's rows reads from the units of the index after the zones of the tests (sift_col_zone_rows) */
extern uint64 sift_f1_gord_zone_rows(const SiftF1GOrd *g, const SiftColZoneTest *tests, int ntests);
/* The leaf of the pins whose groups the walk reads (-1: it reads the plain order, the pins say nothing of its rows) */
extern int	sift_f1_gord_grouped(const SiftF1GOrd *g);
extern void sift_f1_gord_close(SiftF1GOrd *g);

#endif							/* SIFT_COL_F1_ENGINE_F1_GORDER_CURSOR_H */
