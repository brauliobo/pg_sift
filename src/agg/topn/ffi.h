#ifndef SIFT_AGG_TOPN_FFI_H
#define SIFT_AGG_TOPN_FFI_H
#include <math.h>
#include "core/par/ffi.h"
#include "postgres.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"
#include "agg/ext.h"
#include "agg/engine.h"
#include "executor/executor.h"
#include "agg/group/ffi.h"
#include "executor/tuptable.h"
#include "nodes/execnodes.h"
#include "agg/ffi.h"
#define SIFT_TOURN_MAX_KEYS		4
#define SIFT_TOURN_MAX_K		100000
#define SIFT_TOPN_FRONTIER		64
typedef enum SiftTournKind
{
	STOK_L0_SLAB,				/* rows not yet in a part: read first, they tighten theta before a part is opened */
	STOK_PARTITION,				/* expands into parts */
	STOK_PART,					/* expands into granules, or into the frontier granule of a part sorted by the leading key */
	STOK_GRANULE,				/* read */
	STOK_KEY_FRONTIER			/* a granule of a part sorted by the leading key: queues the next one, then is read */
} SiftTournKind;
typedef struct SiftTournKey
{
	bool		desc;
	bool		nulls_first;
} SiftTournKey;
typedef struct SiftTournBound
{
	bool		known;
	bool		has_null;
	bool		all_null;
	int64		min;
	int64		max;
} SiftTournBound;
typedef struct SiftTournSpec
{
	uint8		nkeys;
	SiftTournKey keys[SIFT_TOURN_MAX_KEYS];
	uint64		offset;
	uint64		limit;
	bool		with_ties;
} SiftTournSpec;
typedef struct SiftTopNSchedTok
{
	int64		best_val;
	int64		best_tie;
	uint32		part_slot;
	uint32		local_g;
	uint32		part_idx;
	uint8		kind;
	uint8		null_prio;
	uint8		tie_prio;		/* like null_prio for the second key; SIFT_TOURN_NO_TIE: no bound */
	uint8		pad;
} SiftTopNSchedTok;
StaticAssertDecl(sizeof(SiftTopNSchedTok) == 32, "SiftTopNSchedTok is 32 bytes");
typedef struct SiftTopNWinRow
{
	int64		key[SIFT_TOURN_MAX_KEYS];
	uint64		tid;
	uint32		part_slot;
	uint16		local_g;
	uint16		row_ord;
	uint8		nulls;			/* bit k: key k is NULL */
	uint8		pad[7];
} SiftTopNWinRow;
typedef struct SiftTournament SiftTournament;
typedef struct SiftTournOps
{
	void		(*expand) (void *src, SiftTournament *t, const SiftTopNSchedTok *tok);
	void		(*frontier_next) (void *src, SiftTournament *t, const SiftTopNSchedTok *tok);
	void		(*scan) (void *src, SiftTournament *t, const SiftTopNSchedTok *tok);
} SiftTournOps;
extern SiftTournament *sift_tourn_create(MemoryContext cxt, const SiftTournSpec *spec, uint64 max_bytes, SiftMorselQueue *queue);
extern void sift_tourn_free(SiftTournament *t);
extern void sift_tourn_page_frontier(SiftTournament *t, uint32 capacity);
extern bool sift_tourn_push(SiftTournament *t, SiftTournKind kind, uint32 part_slot, uint32 local_g, uint32 part_idx, const SiftTournBound *k0, const SiftTournBound *k1);
extern bool sift_tourn_offer(SiftTournament *t, const SiftTopNWinRow *row);
extern void sift_tourn_run(SiftTournament *t, const SiftTournOps *ops, void *src);
extern void sift_tourn_finish(SiftTournament *t);
extern bool sift_tourn_next(SiftTournament *t, SiftTopNWinRow *row);
typedef struct SiftAggTopNSpec
{
	Oid			indexoid;		/* the index, or the sift_table when is_table */
	bool		is_table;
	Index		rti;			/* of the table in the query the plan was made for: the Vars of its clauses */
	int			nkeys;
	SiftAggCol	key[SIFT_TOURN_MAX_KEYS];
	SiftTournKey order[SIFT_TOURN_MAX_KEYS];
	Oid			sortop[SIFT_TOURN_MAX_KEYS];
	Oid			collation[SIFT_TOURN_MAX_KEYS];
	Node	   *keyexpr[SIFT_TOURN_MAX_KEYS];	/* a key PostgreSQL computes from the row (a member of a jsonb document, or a cast of it), whose Vars are of rti; NULL: the column of key */
	Node	   *limit;			/* of the query: an int8 Const or external Param; a NULL value is LIMIT ALL */
	Node	   *offset;			/* NULL: none */
	uint64		rows;			/* offset + limit, when a run found them small enough for the tournament */
	uint64		skip;			/* the OFFSET rows of rows the run passes over (skips_offset): a source may pass over the first of them unread */
	bool		with_ties;
	bool		skips_offset;	/* the node passes over the OFFSET rows itself: the Limit above it has none */
	List	   *desc;			/* EXPLAIN: the sort keys */
	const char *serial_because;	/* EXPLAIN VERBOSE: the rule that keeps the scan in one process while the session allows workers (NULL: none) */
} SiftAggTopNSpec;
typedef struct SiftAggSkipStats
{
	uint64		partitions;
	uint64		parts;
	uint64		granules;
} SiftAggSkipStats;
typedef struct SiftAggTopNDevice
{
	const struct SiftGpuCand *cand;
	uint32		ncand;
	const uint64 *skip;
	int			nskip;
} SiftAggTopNDevice;
typedef struct SiftAggTopNSource
{
	SiftTournOps ops;
	void	   *src;
	void		(*device) (void *src, const SiftAggTopNDevice *dev);
	void		(*seed) (void *src, SiftTournament *t);
	bool		(*fetch) (void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
	void		(*close) (void *src);
	uint64		(*fetches) (void *src);
	const SiftAggSkipStats *skips;
	uint64		skipped;		/* the first rows of the order the source passed over unread, of SiftAggTopNSpec.skip: the tournament has rows - skipped */
	bool		unsorted_f2;
	bool		global_order;	/* the winners are read off an order of the key the store keeps (the order arrays of Format 1), not off its parts */
} SiftAggTopNSource;
extern PGDLLIMPORT const CustomScanMethods sift_agg_topn_plan_methods;
extern void sift_agg_topn_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
extern int64 sift_agg_topn_bound(const Node *limit, const Node *offset);
#define SIFT_AGG_ROWS_ALL		PG_UINT32_MAX
extern void sift_agg_rows_explain(ExplainState *es, const SiftAggSpec *spec);
extern uint32 sift_agg_rows_given_k(const List *count, ExprContext *ec);
extern int64 sift_agg_offset_value(ExprState *offset, ExprContext *ec);
extern SiftAggRows *sift_agg_rows_new(MemoryContext cx, const SiftAggSpec *spec);
extern void sift_agg_rows_update(SiftAggRows *r, const SiftBatchSel *bs, SiftVec *const *keyvec, const uint64 *tid);
extern void sift_agg_rows_put(SiftAggRows *r, const Datum *values, const bool *isnull, uint64 tid);
extern void sift_agg_rows_put_raw(SiftAggRows *r, const int64 *ival, const char *const *str, const uint32 *slen, const bool *isnull, uint64 tid);
extern void sift_agg_rows_finish(SiftAggRows *r);
extern bool sift_agg_rows_next(SiftAggRows *r, uint32 *source, uint64 *tid);
extern SiftAggGroup *sift_agg_rows_totals_new(MemoryContext cx, const SiftAggSpec *spec);
typedef struct SiftAggTopKRun SiftAggTopKRun;
extern SiftAggTopKRun *sift_agg_topk_run_new(MemoryContext cx, const SiftAggSpec *spec, TupleDesc desc);
extern void sift_agg_topk_run_groups(SiftAggTopKRun *r, SiftAggGroup *g, ExprState *qual, ExprContext *ec, TupleTableSlot *slot);
extern bool sift_agg_topk_run_next(SiftAggTopKRun *r, Datum *values, bool *isnull);
/* Bounded batch of SiftAggRows winners with block-ordered fact & dim row-ref heap fetches */
typedef struct SiftAggRowBatch SiftAggRowBatch;
extern SiftAggRowBatch *sift_agg_row_batch_new(MemoryContext parent, const SiftAggSpec *spec, const List *tlist, EState *estate);
extern void sift_agg_row_batch_end(SiftAggRowBatch *b);
extern bool sift_agg_row_batch_next(SiftAggRowBatch *b, SiftAggRows *rows, const SiftAggSpec *spec,
									SiftAggScanSrc *sources, const Datum *totals, const bool *totals_null,
									const List *tlist, Snapshot snap, SiftAggScanStats *stats, TupleTableSlot *slot);
#endif	/* SIFT_AGG_TOPN_FFI_H */
