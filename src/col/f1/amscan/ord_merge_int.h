#ifndef SIFT_COL_F1_AMSCAN_ORD_MERGE_INT_H
#define SIFT_COL_F1_AMSCAN_ORD_MERGE_INT_H

#include "postgres.h"
#include "storage/itemptr.h"
#include "col/col.h"
#include "col/f1/gorder/gorder.h"
#include "col/f1/portable.h"
#include "col/am/ffi.h"

typedef struct SiftOrdMerge SiftOrdMerge;

/* An entry sift_ordm_skip took off the front that the heap has to confirm: the address, and its key when the block has it exactly (check) */
typedef struct SiftOrdPend
{
	uint64		tid;
	int64		key;
	bool		check;
	int			cur;			/* a text key: the source of the entry, whose string the key is the rank of (sift_ordm_pend_str) */
} SiftOrdPend;

/* A cursor over one source: the entries in the order of the scan, one chunk decoded at a time */
typedef struct OrdMergeCur
{
	int			src;
	int			slot;			/* its place in the cursors of the scan (the leaf of the tournament of a text key) */
	uint32		entries;
	uint32		values;
	uint32		vs;				/* the values in the range of the scan: [vs, ve) */
	uint32		ve;
	uint32		rvs;			/* the range of all the values of the source: the window [vs, ve) is cut from it */
	uint32		rve;
	uint32		ns;				/* the NULL rows of the group of the scan: [ns, ne) */
	uint32		ne;
	uint32		sk;				/* the entries sift_ordm_skip took off the front of [vs, ve) (the back, descending) */
	int			region;			/* 0, 1: the regions in the order of the scan; 2: done */
	uint32		pos;			/* the next entry of the region (a group of a descending scan: pos in [gs, ge)) */
	uint32		end;
	uint32		gs;
	uint32		ge;
	bool		ends;			/* the source is the ends of a segment's order (cuts says where they stop being its own) */
	bool		lazy;			/* the end of [vs, ve) the scan comes to last is not sought (it is the end of the segment's values): the scan stops at the first entry past SiftOrdMerge.far */
	bool		gm;				/* the source lists its rows group after group, from the second order of another leaf: the key of an entry is its group (cur_next_g) */
	bool		gnull;			/* ... the NULL-key entries [ns, ne) of the group have been (or are being) read */
	uint32		ngrp;
	uint32		gnext;			/* ... the groups taken so far */
	uint32		gskip;			/* ... the groups sift_ordm_skip took off the front */
	int64		gval;
	SiftCGOrdCuts cuts;
	bool		have;			/* cls, k and tid are the cursor's entry */
	int			cls;			/* 0: NULL rows first, 1: values, 2: NULL rows last */
	int64		k;
	uint64		tid;
	uint32		slen;			/* a text key: the string of k (str, slen bytes) */
	int64		skey;			/* ... and the key str is the string of (-1: none yet) */
	int8		clean;			/* every entry of the source is exact (sift_col_gorder_clean): 1 yes, 2 no, 0 not asked */
	SiftCGOrdBuf *buf;			/* from the pool: the chunk of the entry in buf->key / buf->addr (a seek may have left it): the first buf->cm entries, the scan asks for more when it goes past them */
	char		str[SIFT_CGORD_STR_MAX];	/* last: a cursor clears the fields before it */
} OrdMergeCur;

struct SiftOrdMerge
{
	SiftColSource *src;
	int			leaf;
	bool		desc;
	bool		nulls_first;
	int			grouped;		/* the leaf the arrays are grouped by (the scan reads the group of its condition), -1 */
	bool		bounded;		/* a range of the key: the rows with no value are not in it */
	uint32		nin;			/* an IN list on the key: its values (in, ascending), the one the cursors are in is the iin-th of the scan (the last first, descending) */
	uint32		iin;
	int64	   *in;
	int64		far;			/* the bound of the key at the end of the scan (the upper one ascending, the lower one descending), where a cursor with lazy set stops */
	uint32		head;			/* the entries of a chunk decoded when the scan enters it (the rows asked for, shared by the sources, at least GORD_HEAD_MIN) */
	int			ncur;
	OrdMergeCur	  **cur;
	bool		started;
	OrdMergeCur	   *prev;			/* the source of the last entry given, and the best of the others at that time (NULL: the sources are scanned) */
	OrdMergeCur	   *runner;
	int		   *tree;			/* a text key: the tournament of the cursors, tree[0] the winner and tree[1..] the loser of each match (log2 of the sources compares a step, where the scan of them compares each) */
	bool		ends;			/* some source is the ends of a segment's order */
	bool		gm;				/* some source lists its rows group after group (no skip of an OFFSET) */
	bool		short_;			/* a source of the ends is spent: the order is not known past the last entry given */
	MemoryContext cxt;
	SiftOrdPend  *pend;			/* the entries sift_ordm_skip took off the front that need the heap's word (sift_ordm_pending) */
	uint32		npend;
	uint32		cpend;
	bool		last_set;
	bool		repeat;			/* the last sift_ordm_next dropped an entry that repeated the one before it */
	int			last_cls;
	int64		last_key;
	uint64		last_tid;
	uint32		collid;			/* the keys are ranks of strings (a text key under this collation): entries compare by their strings, across sources */
	uint32		last_len;
	char		last_str[SIFT_CGORD_STR_MAX];
	MemoryContextCallback release;
};

typedef struct ColScanOpaque
{
	SiftColScanHeader hdr;		/* first: the routing of the scan callbacks (col/am/format_ops.h) */
	MemoryContext cxt;
	MemoryContext batch;		/* the values of the unit being returned */
	MemoryContext scx;			/* the source, which a rescan keeps for the next probe while the snapshot and the segments are the same (col_scan_source) */
	Relation	heap;
	int64		dirty_rows;		/* the rows of units with a dead row that the ordered sources read (the other source keeps its own count): counted in sift.stats */
	SiftColSource *src;
	Snapshot	ssnap;			/* the snapshot the source was opened with, and the flags */
	uint32		sflags;
	SiftColPred *preds;
	SiftKeyRange keys;			/* the keys the predicates confine the scan to, when they do (col_scan_begin) */
	int			npreds;
	bool		started;
	bool		unsat;			/* a key no row can satisfy */
	bool		recheck;
	int		   *first;			/* first[attno]: the leaf of attribute attno */
	int			natts;
	SiftColDef *defs;
	uint32		n,				/* the rows of the unit */
				pos,
				cap;
	ItemPointerData *tids;
	ItemPointerData *dtids;		/* the rows a point directory of heap addresses lists, returned before the units' (no unit read for them) */
	uint32		ndtids;
	ItemPointerData *ltids;		/* the addresses of the lookup handed over as the scan asks (SIFT_COLO_POINT_LAZY), nlazy of them in the last chunk; NULL once all are */
	uint32		nlazy;
	Datum	   *vals;			/* n * natts, only when the executor wants index tuples */
	bool	   *nulls;
	IndexTuple	itup;
	bool		project;		/* an index-only scan forms its tuples from the columns of want (the attribute numbers of the index the plan reads) only (sift_col_ioss_want) */
	Bitmapset  *want;
	bool		ordered;		/* the plan wants the rows in the order of the first column, in the direction of the scan (ordered.c) */
	bool		ordpair;		/* ... in the order of the first and the second column (ordered: set as well) */
	IndexFetchTableData *fetch;	/* the heap, for a string the index could not keep (an overflow value) */
	TupleTableSlot *slot;
	/*
	 * The index tuple of every row of an index-only scan whose returned columns are all fixed-size and by value is one tuple, formed once (the other columns NULL),
	 * whose values are replaced for each row: nothing is allocated or formed for a row. fast: 0 not decided, 1 yes, -1 no.
	 */
	int			fast;
	IndexTuple	ftup;
	int			nfast;			/* the returned columns: attribute, offset in the tuple, vector of the unit being returned */
	int			fatt[INDEX_MAX_KEYS];
	uint16		foff[INDEX_MAX_KEYS];
	SiftColVec	fvec[INDEX_MAX_KEYS];
	bool		funit;			/* the unit being returned is in fvec (no NULL-valued overflow in it) */
	struct ColOrd *ord;			/* an index-only scan in the order of the first column (ordered.c) */
	struct SiftTombLog *log;	/* the tombstone log of an index with track_changes, as of the start of the scan, when the snapshot is an MVCC one and the log has entries (amscan.c, col_tomb_hides) */
} ColScanOpaque;

#endif	/* SIFT_COL_F1_AMSCAN_ORD_MERGE_INT_H */
