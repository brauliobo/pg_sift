/*
 * col/f2/sink/ext_int.h - the state of a pull (col/f2/sink/ext.h) and its host: an index walks the partitions, parts, granules and slabs of its manifest and leaves the visibility of its rows to the
 * consumer (ext.c); a sift_table reads the granules of its store, whose versions, column deltas and deletes decide what the snapshot sees (ext_table.c). Both give a granule the same way: its rows,
 * those live, those poison and the layout and element columns of each group, from which the slices are cut.
 */
#ifndef SIFT_COL_F2_SINK_EXT_INT_H
#define SIFT_COL_F2_SINK_EXT_INT_H

#include "postgres.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/del/pend.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/pull_prune.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/sink/ext.h"
#include "agg/unnest/unnest.h"
#include "core/xid_cache.h"

/* the elements of one array column of the granule being read (a group of the spec) */
typedef struct PullGroup
{
	bool		has_layout;
	SiftArrayLayout lay;
	uint64	   *doc_valid;
	void	   *child_data[SIFT_F2_PULL_MAX_CHILD];
	uint64	   *child_valid[SIFT_F2_PULL_MAX_CHILD];
	SiftVecType child_type[SIFT_F2_PULL_MAX_CHILD];
	SiftGranuleDict *child_dict[SIFT_F2_PULL_MAX_CHILD];
	uint32		n_elems;
	uint32		(*runs)[2];		/* the elements [runs[k][0], runs[k][1]) the rows the consumer may keep hold, ascending; the element columns decode no other */
	int			nruns;
	bool		every_elem;		/* the runs are every element of the granule */
} PullGroup;

/* How the pull reaches the granules of its host: the next one (false at the end), the columns of a slice of it and the payload of an exception of a row of it (at: the row in the granule) */
typedef struct SiftF2PullHost
{
	bool		(*advance) (SiftF2Pull *p);
	void		(*fill_slice) (SiftF2Pull *p, uint16 off, uint16 cnt);
	const char *(*payload) (SiftF2Pull *p, int i, uint32 at, uint32 *len);
	void		(*end) (SiftF2Pull *p);	/* NULL: nothing to give back */
	bool		visible;		/* the rows of live are those the snapshot sees: the consumer asks no heap about them */
} SiftF2PullHost;

typedef struct PullTable PullTable;

struct SiftF2Pull
{
	Relation	index;			/* the index, or the sift_table */
	const SiftF2PullHost *host;
	PullTable  *tbl;			/* a sift_table: its scan and the granule it gives */
	const SiftCellKind *kinds;	/* per leaf of the host */
	const bool *key_leaf;		/* per leaf: the leaf of a top-level key of a jsonb document */
	Snapshot	snap;
	SiftXidCache xc;
	const SiftPlanSnapshot *plan;
	SiftF2PullSpec spec;
	MemoryContext cx;			/* the scan */
	MemoryContext ecx;			/* the partition entry: its pending deletes and its slab */
	MemoryContext pcx;			/* the part: its header, directory and deletion vector */
	MemoryContext gcx;			/* the granule or the slab: its record, ids and decoded elements */
	uint64		gcx_gen;		/* the reset of gcx that began the granule: no two granules of any pull of the process share one */
	const SiftPendDelIndex *staged_px;

	int			ent;			/* the next partition entry */
	int			pi;				/* the next part of its list */
	bool		slab_pending;
	BlockNumber l0_head;
	const SiftPartitionEntry *e;
	const SiftPlanPartList *list;
	SiftPendDelIndex *px;

	SiftF2PartPin *pin;
	SiftPart   *part;
	const SiftPartDesc *pd;
	SiftGranuleDesc *dir;
	const SiftDv *dv;
	const SiftTidIndexEntry *tix;
	SiftColDeltaPartMap *cd;	/* what the column deltas of the part say the snapshot sees of it */
	const SiftColDeltaGranMap *gm;	/* of the granule being read: NULL when the snapshot sees no patch of it, and for a slab */
	uint32		g;				/* the granule being read */
	SiftF2PullPrune prune;
	uint32		ahead[SIFT_PF_WINDOW_GRANULES];	/* the granules of the open part read next, that the predicates leave and the sink did not answer */
	int			ahead_n;
	int			ahead_at;
	SiftPartitionEntry unit_e;	/* a pull of units: the partition and the part of the unit being read, the part kept open for the next unit of it */
	SiftPartTailView unit_tv;
	const SiftPartTailView *tv;
	uint64		manifest_ver;
	SiftPlanPartList unit_list;
	SiftPartDesc unit_pd;
	SiftPart   *unit_part;
	SiftF2PullStats stats;

	uint32		n;				/* the rows of the granule or slab being sliced, and the next slice's first */
	uint32		off;
	bool		is_slab;
	bool		slab_visible;	/* href slab already resolved against p->snap */
	SiftLazyGranule lg;
	SiftGranuleView gv;
	SiftRowBuf *rb;
	const uint64 *tids;
	uint64	   *live;
	uint64	   *poison;
	PullGroup  *grp;			/* [spec.ngroups] */
	SiftGranVecCursor *cur;		/* [spec.ncols]: the cursor of each column of the granule, opened by its first slice: the chunk is opened once for all of them */
	bool	   *cur_on;			/* [spec.ncols] */
	SiftGranVecCursor *child_cur;	/* [spec.ngroups * SIFT_F2_PULL_MAX_CHILD]: the strings of an element column live as long as its cursor */
	int			nchild_cur;

	SiftVec	   *vec;			/* [spec.ncols] */
	uint64	  **valid;			/* [spec.ncols] */
	uint64	  **nan;			/* [spec.ncols]: the NaN cells of a numeric column (SiftF2PullCol.nan) */
	int64	  **bools;			/* [spec.ncols]: a text column of a bool leaf: the booleans of the slice its `->>` texts are made of (NULL: any other column) */
	SiftVexprMaskIn *masks;		/* [spec.nmasks] */
	uint64	  **mbits;			/* [spec.nmasks] */
	SiftGranVecCursor *mcur;	/* [spec.nmasks]: the rows of the key of each mask of the granule, its chunk opened by the first slice */
	bool	   *mcur_on;
	SiftF2ElemStream *es;		/* [spec.ngroups] */
	SiftF2ExtBatch out;
	uint16		slice_off;		/* the first row of the slice in the granule or the slab */
	uint8	  **xtag;			/* [spec.ncols]: the JSON type each row of the granule holds of a leaf of a key of a document, read when a payload is asked of the column */
	int		   *chunks;			/* scratch chunk list for lazy granule loading */
};

/* ext_slice.c: element j of the data of a vector of the type holds the cell (as the `->>` text of a boolean with bools); a type no cell is held in makes the granule unholdable */
extern void sift_f2_pull_put_cell(SiftF2Pull *p, SiftVecType type, void *data, uint32 j, const SiftCell *c, bool bools);
extern SiftStrView sift_f2_pull_jtype_view(uint8 tag, bool isnull, uint8 jbase, bool *ok);
extern SiftVecType sift_f2_pull_jtype_raw(const SiftF2Pull *p, int leaf);
extern void sift_f2_pull_fill_jtype(SiftF2Pull *p, int i, const uint8 *tags, uint16 off, uint16 cnt);
/* ext_nan.c: cell j of the slice of column i is a NaN (a null cell tagged SIFT_COLTAG_UNSURE of a numeric column) or not; nan_reset before the first cell of a slice */
extern void sift_f2_pull_nan_reset(SiftF2Pull *p, int i);
extern void sift_f2_pull_put_nan(SiftF2Pull *p, int i, uint32 j, bool isnull, uint8 tag);
/* ext.c: a value a vector of a column cannot hold: the rows of the granule are the consumer's when it reads arrays, else the scan has no answer */
extern void sift_f2_pull_unholdable(SiftF2Pull *p);
/* ext_slice.c: the columns and masks of the slice [off, off + cnt) of the granule or slab of an index, and the payload of the exception of row at of column i (NULL: none) */
extern void sift_f2_pull_index_fill_slice(SiftF2Pull *p, uint16 off, uint16 cnt);
extern const char *sift_f2_pull_index_payload(SiftF2Pull *p, int i, uint32 at, uint32 *len);
/* ext.c: the only reset of gcx: closes the cursors, frees what the last granule or slab read and forgets every pointer into it, under a new gcx_gen */
extern void sift_f2_pull_reset_granule(SiftF2Pull *p);
/* ext.c: group g of a granule that keeps no layout of it: every row poison, with no element */
extern void sift_f2_pull_no_layout(SiftF2Pull *p, int g);
/*
 * The tag of a row's slot of the lengths leaf of an array says the leaves cannot hold the row: a value of another JSON type or a JSON null there, on which PostgreSQL raises. To a consumer that
 * takes the array through -> (absent_empty) a path that leads to no value (SIFT_COLTAG_NONE, SIFT_COLTAG_ROOTKEY: a document that is no object) is a document without the array, as a missing
 * key is: no element and nothing to read again
 */
static inline bool
sift_f2_pull_array_unheld(uint8 tag, bool absent_empty)
{
	return tag != SIFT_COLTAG_UNKNOWN && !(absent_empty && (tag == SIFT_COLTAG_NONE || tag == SIFT_COLTAG_ROOTKEY));
}

/* ext_child.c: the element columns of array group g of the granule, decoded into p->grp[g]; element column c read as the integers of its jsonb cast, its NULLs poison when they raise */
extern void sift_f2_pull_decode_groups(SiftF2Pull *p);
extern void sift_f2_pull_decode_children(SiftF2Pull *p, int g);
extern void sift_f2_pull_empty_children(SiftF2Pull *p, int g);
extern void sift_f2_pull_child_ints(SiftF2Pull *p, int g, int c);
extern bool sift_f2_pull_read_slab(SiftF2Pull *p, const SiftF2Rel *f);

/* ext_image.c: the layout and the elements of image group g of the granule (SiftF2PullGroup.image), from its head chunk loaded or from the images of the head and their tags */
extern void sift_f2_pull_image_group(SiftF2Pull *p, int g);
extern void sift_f2_pull_image_elems(SiftF2Pull *p, int g, const SiftStrCell *img, const uint8 *tag);

/*
 * ext_ahead.c: the next granule of the open part to read (p->g), false after the last. A window of the granules the predicates leave is offered to the sink of the spec first, and the chunks of
 * those it did not answer are asked of the storage ahead of the read; ahead_reset forgets the window when the part or the range of granules to read changes
 */
extern bool sift_f2_pull_next_granule(SiftF2Pull *p);
extern void sift_f2_pull_ahead_reset(SiftF2Pull *p);

/* ext_table.c: the host of a sift_table (p->host), its store scan opened on the leaves of the spec */
extern void sift_f2_pull_table_begin(SiftF2Pull *p);

#endif							/* SIFT_COL_F2_SINK_EXT_INT_H */
