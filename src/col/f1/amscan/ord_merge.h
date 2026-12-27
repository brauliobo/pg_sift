/*
 * col/f1/amscan/ord_merge.h - the merge of the global order of a leaf (col/f1/gorder/gorder.h) over the sources of a scan: the entries (key, heap address) of the stored segments and the
 * rows of the write buffers, in the order of an ORDER BY on the leaf. The entries are of rows that may have died or changed since: whoever reads them has the
 * heap say which are live and what they hold.
 */
#ifndef SIFT_COL_F1_AMSCAN_ORD_MERGE_H
#define SIFT_COL_F1_AMSCAN_ORD_MERGE_H

#include "postgres.h"

#include "storage/itemptr.h"

#include "col/col.h"
#include "col/f1/gorder/gorder.h"

typedef struct SiftOrdMerge SiftOrdMerge;

/* An entry sift_ordm_skip took off the front that the heap has to confirm: the address, and its key when the block has it exactly (check) */
typedef struct SiftOrdPend
{
	uint64		tid;
	int64		key;
	bool		check;
	int			cur;			/* a text key: the source of the entry, whose string the key is the rank of (sift_ordm_pend_str) */
} SiftOrdPend;

#endif
