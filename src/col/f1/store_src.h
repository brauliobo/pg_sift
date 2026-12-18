/*
 * col/f1/store_src.h - the source of the unified scan of Format 1 (col/f1/store_ops.c): the state of a scan, and what the files of col/f1_engine/ that read the heap row of the rows a batch keeps share.
 */
#ifndef SIFT_COL_F1_STORE_SRC_H
#define SIFT_COL_F1_STORE_SRC_H

#include "postgres.h"

#include "access/tableam.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"

#include "agg/batch_source.h"
#include "col/f1/reader.h"
#include "col/f1/store_ops.h"
#include "core/tidbridge.h"
#include "core/f1/tomb/tomb.h"
#include "table/f1/rel.h"

/* A text qual of the fold over a dictionary leaf: pass holds, for the strings of dictionary dict, whether each passes it */
typedef struct SiftF1TextTest
{
	int			leaf;
	const struct SiftTextQual *q;
	const void *dict;
	bool	   *pass;
} SiftF1TextTest;

#define SIFT_F1_MAX_TEXT_TESTS	8

/* A shredded array of the scan: its reader, the slots of read_vec of its lengths leaf and of its element columns */
typedef struct SiftF1SrcElems
{
	SiftF1Elems *elems;
	int			group;
	int			nchild;
	int			child[SIFT_F1_MAX_ELEM_COLS];
} SiftF1SrcElems;

typedef struct SiftF1Src
{
	SiftAggSource base;
	MemoryContext cx;
	MemoryContext unit_cx;		/* what one unit needs: the bits of its rows, reset when the next one starts */
	MemoryContext batch_cx;		/* the bytes of the long strings and the datums of one batch, reset when the next one starts */
	SiftF1Rel	rels;
	Snapshot	snap;
	SiftDeltaReader delta;
	const SiftF1ReaderOps *rd;
	void	   *src;
	uint64		units_read;		/* the units whose leaves the source decoded */
	uint64		units_search;	/* the units skipped unread: the bridge holds no TID of their rows */
	uint64		rows_bridge;	/* the rows of the units read that the bridge keeps */
	uint64		rows_read;		/* ... and their rows */
	uint64		rows_reread;	/* ... and the rows of the batches whose value of a JSON key or member the leaves could not hold, read again from the heap row */
	uint64		reread[SIFT_VEC_WORDS];	/* those rows of the batch in hand */
	SiftAggInput in;
	const SiftSrcLayout *lay;
	const SiftSrcLeaf *col_leaf[SIFT_AGG_MAX_COLS];
	int			col_read[SIFT_AGG_MAX_COLS];		/* of each column and boolean of the input, the entry of read_vec that holds its leaf */
	SiftF1Member *col_mem[SIFT_AGG_MAX_COLS];	/* of each column of the input that is the float8 of a member of a map of a document, its reader: the heap row gives the rows the leaves cannot hold */
	AttrNumber	mem_att[SIFT_AGG_MAX_COLS];
	uint8		jkind[SIFT_AGG_MAX_COLS];	/* of a column that is the leaf of a key of a document: SIFT_F1_JSON_VALUE, whose rows the leaf cannot hold are read from the heap row if the batch keeps them, SIFT_F1_JSON_TYPE, its JSON type, SIFT_F1_JSON_PRESENT, doc ? 'k', or SIFT_F1_JSON_HELD, the value the leaf holds (NULL where it could not) */
	const SiftSrcLeaf *jleaf[SIFT_AGG_MAX_COLS];
	uint64	   *unheld[SIFT_AGG_MAX_COLS];	/* the rows of the batch whose leaf could not hold the value */
	bool		has_unheld[SIFT_AGG_MAX_COLS];
	uint64	   *raises[SIFT_AGG_MAX_COLS];	/* of a JSON value column, the rows of the batch whose value the cast raises for (SiftAggBatch.raises) */
	bool		has_raises;
	uint8	   *jtag[SIFT_AGG_MAX_COLS];	/* the JSON type of each row of the unit (the index of json_types), or of a presence column 1 where the document has the key */
	bool		jrootless[SIFT_AGG_MAX_COLS];	/* SiftF1TypeTest.rootless of a presence column */
	int			ndocs;			/* the columns of the input that are a jsonb document, read from the heap row of each row the batch keeps */
	int			doc_col[SIFT_AGG_MAX_COLS];
	AttrNumber	doc_att[SIFT_AGG_MAX_COLS];
	const SiftSrcLeaf *mask_leaf[SIFT_AGG_MAX_MASKS];
	int			mask_read[SIFT_AGG_MAX_MASKS];
	int			nread;
	int			read_leaf[SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + SIFT_F1_MAX_ELEM_ARRAYS * (SIFT_F1_MAX_ELEM_COLS + 1)];	/* the distinct leaves of a unit that are read: one read of a leaf is valid until the next of the same leaf */
	SiftSrcVec	read_vec[SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + SIFT_F1_MAX_ELEM_ARRAYS * (SIFT_F1_MAX_ELEM_COLS + 1)];
	int			nelem;			/* the shredded arrays of the scan */
	SiftF1SrcElems elem[SIFT_F1_MAX_ELEM_ARRAYS];
	const SiftF1ElemBatch *elem_batch[SIFT_F1_MAX_ELEM_ARRAYS];
	SiftSrcUnit unit;
	bool		in_unit;
	bool		vet_unit;		/* the unit has rows on a heap page that is not all-visible: its rows end the batch, which checks the ones its quals keep (sift_f1_src_vet) */
	int			vet_from;		/* the first row of the batch that is of a unit to vet, the last unit of the batch; -1 when the batch has none */
	uint64	   *bits;			/* the rows of the unit the tombstones leave and nothing has been taken of */
	int			pos;
	SiftAggVexpr *quals;
	const SiftSrcPrune *prune;	/* what the quals and the scan say of the units, for every range the source begins */
	int			nprune;
	const void *view;			/* the directory view the reader was opened on (SiftF1Range.view) */
	const SiftTidBridge *bridge;
	const SiftTombLog *hot;		/* a sift_table with HOT chains: the bridge holds a row by the TID of its chain's root */
	const SiftF1UnitSink *cube;
	bool		tid_range;		/* SiftF1Scan.tid_range */
	uint64		tid_lo;
	uint64		tid_hi;
	int			ntypes;
	SiftF1TypeTest types[SIFT_F1_MAX_TYPE_TESTS];
	int			ntexts;
	SiftF1TextTest texts[SIFT_F1_MAX_TEXT_TESTS];
	int			score_col;		/* the column of the input that holds the scores of the bridge, -1 for none */
	uint64		kept[SIFT_VEC_WORDS];
	float4		score[SIFT_VEC_LEN];
	SiftVexprCtx *vctx;
	TupleTableSlot *fslot;
	EState	   *doc_estate;
	ExprState **doc_expr;
	IndexFetchTableData *index_fetch;	/* an index entry names the root of a chain of versions of the heap row; a sift_table row is its own */
	SiftVec		vec[SIFT_AGG_MAX_COLS];
	void	   *data[SIFT_AGG_MAX_COLS];
	uint64	   *valid[SIFT_AGG_MAX_COLS];
	uint64	   *nan[SIFT_AGG_MAX_COLS];
	bool		has_nan[SIFT_AGG_MAX_COLS];
	int16		typlen[SIFT_AGG_MAX_COLS];
	bool		typbyval[SIFT_AGG_MAX_COLS];
	SiftVexprMaskIn masks[SIFT_AGG_MAX_MASKS];
	uint64	   *mbits[SIFT_AGG_MAX_MASKS];
	uint64	   *mvalid[SIFT_AGG_MAX_MASKS];
	uint64		mask[SIFT_VEC_WORDS];
	uint64		tag[SIFT_VEC_LEN];
	uint32		ords[SIFT_VEC_LEN];
	ItemPointerData tids[SIFT_VEC_LEN];
} SiftF1Src;

extern const SiftDeltaOps sift_f1_delta_ops;
extern void *sift_f1_open_reader(SiftF1Src *s, const SiftF1Range *range);

#define SIFT_F1_JSON_VALUE	1
#define SIFT_F1_JSON_TYPE	2
#define SIFT_F1_JSON_PRESENT	3
#define SIFT_F1_JSON_HELD	4
#define SIFT_F1_JSON_NUM_MATCH	5

/* The heap row of a tag the source gave: false when the snapshot does not see it */
extern bool sift_f1_src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull);

/* The heap row of tag into fslot: the version the snapshot sees of the chain an index entry names, or the row of a sift_table; false when it sees none */
extern bool sift_f1_src_fetch_row(SiftF1Src *s, uint64 tag);

extern bool sift_f1_src_fetch_doc(SiftF1Src *s, uint64 tag, int att, Datum *doc, bool *isnull);

/* The text bridge of the scan, which names a row of a sift_table by the root of its HOT chain (col/f1_engine/store_ops_bridge.c) */
extern void sift_f1_src_bridge_begin(SiftF1Src *s, const SiftTidBridge *bridge);
/* Narrows the mask of b to the rows the bridge holds, the scores of its hits in the score column; false when none is left */
extern bool sift_f1_src_bridge_narrow(SiftF1Src *s, SiftAggBatch *b);
/* The unit in hand may hold a row of the bridge (always without one); false counts it in units_search */
extern bool sift_f1_src_bridge_unit(SiftF1Src *s);

/* Narrows the mask of b to the rows whose heap row's ctid is in the range of the scan; false when none is left */
extern bool sift_f1_src_tid_narrow(SiftF1Src *s, SiftAggBatch *b);
/* The pages of the blocks of the ctid range (of the heap, or of the addresses of a table), every offset of each, in the source's context: the units with no row on them are not read */
extern const SiftFilter *sift_f1_src_tid_pages(SiftF1Src *s);

/* Narrows the mask of b to the rows of the unit (from vet_from) the snapshot sees, read from the heap for the pages that are not all-visible (col/f1_engine/store_ops_vet.c); false when none is left */
extern bool sift_f1_src_vet(SiftF1Src *s, SiftAggBatch *b);

/* The jsonb documents of the rows the batch keeps, read from the heap row of each (col/f1_engine/store_ops_heap.c) */
extern void sift_f1_src_fill_docs(SiftF1Src *s, const SiftAggBatch *b);
/* The columns of a batch that the leaves cannot hold, read from the heap row of each row the batch keeps (col/f1_engine/store_ops_heap.c): jsonb documents, values of keys, members of maps */
extern void sift_f1_src_fill_heap(SiftF1Src *s, SiftAggBatch *b, bool docs);
/* Convert a float8 leaf value into an integer cast column (or mark it unheld/raising for heap resolution). */
extern void sift_f1_src_put_f8_int(SiftF1Src *s, int i, int n, double f);
/* store_ops_elem.c: the elements of each array of the rows the batch keeps, from the leaves of the unit it is of (a batch of a source that reads elements never spans two) */
extern void sift_f1_src_fill_elems(SiftF1Src *s, const SiftAggBatch *b);
/* SiftAggSource.raise: PostgreSQL's error for the cast of column col at the row of the tag, one of the raises of a batch */
extern void sift_f1_src_raise(SiftAggSource *base, int col, uint64 tag);

/* The type tests of scan and the text quals of its fold that a dictionary leaf decides (col/f1_engine/store_ops_text.c) */
extern void sift_f1_src_bind_tests(SiftF1Src *s, const SiftF1Scan *scan);

/* Leaves out of s->bits the rows of the unit whose string passes no text qual, testing each string of a dictionary once; false when none is left */
extern bool sift_f1_src_text_pass(SiftF1Src *s);

/* The rows of bits of the unit whose key of leaf l has one of the JSON types (SIFT_SRC_JT_*); false when none is left */
extern bool sift_f1_src_filter_types(SiftF1Src *s, const SiftSrcLeaf *l, uint32 types, uint64 *bits);

/* The rows of bits of the unit whose document holds the key of the test t (doc ? 'k', col/f1_engine/store_ops_jsonb.c); false when none is left */
extern bool sift_f1_src_filter_key(SiftF1Src *s, const SiftF1TypeTest *t, uint64 *bits);

/* The JSON type of each row of the unit the column i reads, and of the row r in slot n of the batch */
extern void sift_f1_src_read_types(SiftF1Src *s, int i);
extern void sift_f1_src_put_type(SiftF1Src *s, int i, uint32 r, int n);
extern void sift_f1_src_put_num_match(SiftF1Src *s, int i, uint32 r, int n);
extern void sift_f1_src_put_strview(SiftF1Src *s, SiftStrView *sv, const SiftSrcVec *v, uint32 r, bool valid);
extern const SiftSrcLeaf *sift_f1_src_json_leaf(const SiftF1Src *s, const SiftAggInCol *c, int att);

/* doc ? 'k' of each row of the unit the presence column i reads (col/f1_engine/store_ops_jsonb.c), and of the row r in slot n of the batch */
extern void sift_f1_src_read_presence(SiftF1Src *s, int i);
extern void sift_f1_src_put_presence(SiftF1Src *s, int i, uint32 r, int n);

/* Begins the reader over the range (NULL: every superblock), its units pruned by the bounds and the OR sets of the quals (col/f1/store_prune.c) */
extern void sift_f1_src_prune_begin(SiftF1Src *s, const SiftF1Scan *scan);

#endif							/* SIFT_COL_F1_STORE_SRC_H */
