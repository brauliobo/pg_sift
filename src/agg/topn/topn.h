/*
 * agg/topn/topn.h - ORDER BY k0 [, k1 ..] LIMIT n OFFSET m of one table over the sorted parts of an index of format major 2, as a Sift Top-N node (UPPERREL_ORDERED): the tournament of
 * agg/topn/tourn.h reads the units whose zones can hold a better row first and stops when none can. The node gives the best offset + n rows in order (with WITH TIES, every row that ties
 * the last) and keeps the pathkeys of the sort, so that the Limit above it takes the offset and the rows; it reads nothing the query's WHERE clauses do not pass (compiled by
 * agg/vexpr.h) and is not chosen under row security or, of an index, for a key the order of whose int64 is not the order of the type (a sift_table sorts the rows it fetches with the comparator and the collation of the query, so it takes uuid, bytea, char(n), name and numeric keys too). The limit and the offset
 * may be parameters: a run whose offset + limit is no more than SIFT_TOURN_MAX_K (and that has no WITH TIES) takes the tournament, any other (a constant past it is priced as that sort) sorts the rows the source gives in a tuplesort bounded by it.
 */
#ifndef SIFT_AGG_TOPN_TOPN_H
#define SIFT_AGG_TOPN_TOPN_H

#include "postgres.h"

#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

#include "agg/topn/tourn.h"
#include "agg/vexpr.h"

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

/* What a source passed over without reading: partitions and parts whose keys or times leave no row, granules whose zones do */
typedef struct SiftAggSkipStats
{
	uint64		partitions;
	uint64		parts;
	uint64		granules;
} SiftAggSkipStats;

/* What the device took of the query: its best rows (SiftGpuCand of agg/gpu/scan.h, in order) and the generations of the parts it read, ascending, which the source leaves out */
typedef struct SiftAggTopNDevice
{
	const struct SiftGpuCand *cand;
	uint32		ncand;
	const uint64 *skip;
	int			nskip;
} SiftAggTopNDevice;

/* The units of the index as the tournament reads them, and the rows of the winners: what the format gives the node */
typedef struct SiftAggTopNSource
{
	SiftTournOps ops;
	void	   *src;
	/* the rows of the device go to the tournament as the source's own and the parts it read are not scanned; NULL: the source takes nothing of the device */
	void		(*device) (void *src, const SiftAggTopNDevice *dev);
	/* queues the partitions and the rows not yet in a part (sift_tourn_push) */
	void		(*seed) (void *src, SiftTournament *t);
	/* the columns attnos[0 .. n-1] of the table for a winner, as the Datums of their types (the heap row of its tid, or the leaves of the index) */
	bool		(*fetch) (void *src, const SiftTopNWinRow *w, const AttrNumber *attnos, int n, Datum *values, bool *isnull);
	void		(*close) (void *src);
	/* the heap rows the source read (NULL: it does not count them) */
	uint64		(*fetches) (void *src);
	const SiftAggSkipStats *skips;
	uint64		skipped;		/* the first rows of the order the source passed over unread, of SiftAggTopNSpec.skip: the tournament has rows - skipped */
	bool		global_order;	/* the winners are read off an order of the key the store keeps (the order arrays of Format 1), not off its parts */
} SiftAggTopNSource;

/* SiftOrderOps.topn_open: in is the columns the quals read; the source offers only the rows that pass quals (NULL: all), which are the clauses of the query (Vars of spec->rti) compiled */

extern PGDLLIMPORT const CustomScanMethods sift_agg_topn_plan_methods;

extern void sift_agg_topn_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);
extern Plan *sift_agg_topn_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

/* EXPLAIN of a Top-N: the first nkeys sort keys of the statement ("total DESC, id") and the rows the scan holds for its LIMIT and OFFSET */
extern List *sift_agg_topn_desc(PlannerInfo *root, int nkeys);
extern int64 sift_agg_topn_bound(const Node *limit, const Node *offset);
/* offset + limit as the planner costs them when a parameter gives them: its value is not known, a typical page of results is */
#define SIFT_AGG_PARAM_ROWS	100
extern void sift_agg_topn_explain(ExplainState *es, const List *keys, int64 bound, bool prefix, bool ties);
extern void sift_agg_topn_explain_fetches(ExplainState *es, uint64 n);

/* The keys are columns whose int64 the tournament orders (an expression key, and a key of Format 1 sift_table, sort the rows instead) */
extern bool sift_agg_topn_tournament_keys_ok(const SiftAggTopNSpec *spec);
/* The leading key reads in the order of the parts, or in the reverse of it */
extern bool sift_agg_topn_leading_key_ordered(const SiftAggTopNSpec *spec);
/* The value of a count; false: it is NULL (LIMIT ALL, no offset). A parameter has the value of this execution */
extern bool sift_agg_topn_count_value(const ParamListInfo params, const Node *n, int64 *out);

extern List *sift_agg_topn_spec_pack(const SiftAggTopNSpec *s);
extern SiftAggTopNSpec *sift_agg_topn_spec_unpack(const List *l);

/* Tournament source over a sift_table backed by sift_agg_rel_open (agg/topn/tbl_src.c) */
extern bool sift_agg_topn_table_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst);

/* The tournament over the source: the winners in order (valid until sift_tourn_free of *tp) */

#endif							/* SIFT_AGG_TOPN_TOPN_H */
