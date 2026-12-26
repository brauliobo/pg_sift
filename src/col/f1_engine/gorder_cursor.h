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

#endif							/* SIFT_COL_F1_ENGINE_F1_GORDER_CURSOR_H */
