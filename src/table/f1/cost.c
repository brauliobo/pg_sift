/*
 * table/f1/cost.c - the price of the rows a read of a sift_table of Format 1 builds (table/fetch_price.h). A row is built from the vectors of its unit, and a read decodes
 * the vector of every column up to the last one it reads, for the window of rows it is at: a column of numbers cheaply, a string by the distinct values of the window,
 * any other type (numeric, jsonb) for its whole unit. An index scan fetches its rows in the order of the index, so it pays by how far that order follows the table's: a row
 * out of order finds its unit and decodes its vectors again. A bitmap scan fetches them in the table's order and decodes the vectors of each virtual block it touches once,
 * at every scan: the cache PostgreSQL assumes of the pages a repeated scan reads does not hold the decoded rows. An index-only scan visits the row of each entry for its
 * visibility (the table keeps no visibility map), whose cells it does not decode.
 * The two reads of one index have different prices, so each index the planner sees is split into one that offers the index scan and one that offers the bitmap.
 * A sequential scan reads the pages the table stores and builds every row from its unit, which PostgreSQL prices as a heap row: the scan pays the building on top.
 */
#include "postgres.h"

#include <math.h>

#include "access/htup_details.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type.h"
#include "nodes/pathnodes.h"
#include "nodes/pg_list.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "core/compat.h"
#include "table/dispatch.h"
#include "table/f1/cost.h"
#include "table/fetch_price.h"

#define SIFT_TBL_F1_BUILD_US		0.15	/* building a row the scan hands over from decoded vectors: 30,000 rows of a bitmap scan over 104 blocks in 4.2 ms past the index */
#define SIFT_TBL_F1_BLOCK_US		4.0		/* finding a virtual block a bitmap scan touches, nothing decoded: 1,000 rows over 640 blocks in 1.9 to 3.2 ms */
#define SIFT_TBL_F1_FETCH_US		1.2		/* finding the unit of a row fetched out of the table's order, nothing decoded: 1,000 rows in 1.2 to 1.3 ms */
#define SIFT_TBL_F1_FETCH_NEXT_US	0.5		/* ... in the table's order, the unit of the previous row: 29,190 rows in 45 ms with the index */
#define SIFT_TBL_F1_VISIT_US		1.2		/* the visibility of the row of an entry of an index-only scan: 29,190 entries in 40 ms, 1.2 us a row past the index */
#define SIFT_TBL_F1_SCAN_ROW_US		0.3		/* a row a sequential scan builds, past the price of a heap row: 300,000 rows of 5 columns in 123 ms, 44 ms from a heap */
#define SIFT_TBL_F1_NUMBER_US		1.5		/* the vector of a column of fixed width for a window: 5 int columns over 640 blocks in 5.6 ms, 1.5 us a fetch */
#define SIFT_TBL_F1_STRING_US		0.2		/* ... of a string, a distinct value of the window: unique strings over 640 blocks in 38 ms, 60 us a fetch; 4 values in 5 ms */
#define SIFT_TBL_F1_UNIT_BLOCK_US	22.0	/* ... of any other type, its whole unit, once for the blocks of the unit a bitmap scan reads: numeric over 640 blocks in 14 ms */
#define SIFT_TBL_F1_UNIT_FETCH_US	650.0	/* ... and again for each row fetched out of order: numeric, 1,000 rows in 650 ms */

static set_rel_pathlist_hook_type prev_pathlist_hook;

/* the price of the vectors a window of rows decodes, read in the table's order (a block) and for a row fetched out of it */
typedef struct
{
	double		block_us;
	double		fetch_us;
} VectorPrice;

/* the last attribute the reads of rel use, for its target and its quals (all for a whole-row Var); 0: none */
static AttrNumber
last_attr_read(const RelOptInfo *rel)
{
	Bitmapset  *used = NULL;
	int			last;

	pull_varattnos((Node *) rel->reltarget->exprs, rel->relid, &used);
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		pull_varattnos((Node *) ri->clause, rel->relid, &used);
	if (bms_is_member(-FirstLowInvalidHeapAttributeNumber, used))
		return rel->max_attr;
	last = bms_prev_member(used, -1);
	return last < 0 ? 0 : Max(0, last + FirstLowInvalidHeapAttributeNumber);
}

/* the distinct values of attribute att among the rows of a window: all of them without statistics */
static double
window_distinct(Oid relid, AttrNumber att, double tuples)
{
	const double window = Max(1.0, Min(tuples, MaxHeapTuplesPerPage));
	HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(relid), Int16GetDatum(att), BoolGetDatum(false));
	double		nd;

	if (!HeapTupleIsValid(tp))
		return window;
	nd = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
	ReleaseSysCache(tp);
	nd = nd < 0 ? -nd * tuples : nd;
	return nd <= 1.0 ? 1.0 : nd * (1.0 - pow(1.0 - 1.0 / nd, window));
}

static VectorPrice
vector_price(PlannerInfo *root, const RelOptInfo *rel)
{
	const Oid	relid = planner_rt_fetch(rel->relid, root)->relid;
	const AttrNumber last = last_attr_read(rel);
	VectorPrice v = {0, 0};

	for (AttrNumber a = 1; a <= last; a++)
	{
		HeapTuple	tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(relid), Int16GetDatum(a));
		Form_pg_attribute att;

		if (!HeapTupleIsValid(tp))
			continue;
		att = (Form_pg_attribute) GETSTRUCT(tp);
		if (att->attisdropped)
			;
		else if (att->attlen > 0)
		{
			v.block_us += SIFT_TBL_F1_NUMBER_US;
			v.fetch_us += SIFT_TBL_F1_NUMBER_US;
		}
		else if (TypeCategory(att->atttypid) == TYPCATEGORY_STRING)
		{
			const double s = SIFT_TBL_F1_STRING_US * window_distinct(relid, a, rel->tuples);

			v.block_us += s;
			v.fetch_us += s;
		}
		else
		{
			v.block_us += SIFT_TBL_F1_UNIT_BLOCK_US;
			v.fetch_us += SIFT_TBL_F1_UNIT_FETCH_US;
		}
		ReleaseSysCache(tp);
	}
	return v;
}

/* the virtual blocks rows spread over the table touch, each holding as many rows as a heap page can */
static double
touched_blocks(const RelOptInfo *rel, double rows)
{
	double		blocks = Max(1.0, ceil(rel->tuples / MaxHeapTuplesPerPage));

	return blocks * (1.0 - pow(1.0 - 1.0 / blocks, rows));
}

static Cost
index_scan_price(PlannerInfo *root, const IndexPath *path, double rows, double correlation)
{
	const RelOptInfo *rel = path->indexinfo->rel;
	const double ordered = correlation * correlation;
	VectorPrice v;

	if (path->path.pathtype == T_IndexOnlyScan)
		return rows * (1.0 - rel->allvisfrac) * SIFT_TBL_F1_VISIT_US / SIFT_TBL_COST_UNIT_US;
	v = vector_price(root, rel);
	return (rows * (SIFT_TBL_F1_BUILD_US + ordered * SIFT_TBL_F1_FETCH_NEXT_US + (1.0 - ordered) * (SIFT_TBL_F1_FETCH_US + v.fetch_us)) +
			ordered * touched_blocks(rel, rows) * v.block_us) / SIFT_TBL_COST_UNIT_US;
}

static Cost
bitmap_price(PlannerInfo *root, const IndexPath *path, double rows, double correlation pg_attribute_unused())
{
	const RelOptInfo *rel = path->indexinfo->rel;

	return (touched_blocks(rel, rows) * (SIFT_TBL_F1_BLOCK_US + vector_price(root, rel).block_us) + rows * SIFT_TBL_F1_BUILD_US) / SIFT_TBL_COST_UNIT_US;
}

static void
index_scan_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages)
{
	sift_tbl_priced_index_cost(root, path, loop_count, startup, total, selectivity, correlation, pages, index_scan_price);
}

static void
bitmap_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages)
{
	sift_tbl_priced_index_cost(root, path, loop_count, startup, total, selectivity, correlation, pages, bitmap_price);
}

/* the bitmap half of an index that offers both reads: a copy that offers only the bitmap */
static IndexOptInfo *
bitmap_half(IndexOptInfo *index)
{
	IndexOptInfo *half = makeNode(IndexOptInfo);

	memcpy(half, index, sizeof(IndexOptInfo));
	half->amhasgettuple = false;
	half->amcostestimate = bitmap_cost;
	index->amhasgetbitmap = false;
	return half;
}

static void
price_reads(PlannerInfo *root pg_attribute_unused(), Oid relid, RelOptInfo *rel)
{
	List	   *halves = NIL;

	if (!sift_tbl_is_f1_oid(relid))
		return;
	foreach_node(IndexOptInfo, index, rel->indexlist)
	{
		if (index->amhasgettuple && index->amhasgetbitmap)
			halves = lappend(halves, bitmap_half(index));
		index->amcostestimate = index->amhasgettuple ? index_scan_cost : bitmap_cost;
	}
	rel->indexlist = list_concat(rel->indexlist, halves);
}

/* a sequential scan that pays for the rows it builds, those of each worker when partial */
static Path *
seq_scan(PlannerInfo *root, RelOptInfo *rel, Relids outer, int workers)
{
	Path	   *path = create_seqscan_path(root, rel, outer, workers);

	path->total_cost += rel->tuples * path->rows / rel->rows * SIFT_TBL_F1_SCAN_ROW_US / SIFT_TBL_COST_UNIT_US;
	return path;
}

/*
 * The paths of the relation built again as set_plain_rel_pathlist builds them, with the sequential scan that pays for its rows: add_path compared them with the
 * cheaper one, and dropped the index and bitmap paths it dominated
 */
static void
price_scan_rows(PlannerInfo *root, RelOptInfo *rel)
{
	Relids		outer = rel->lateral_relids;
	int			workers = compute_parallel_worker(rel, rel->pages, -1, max_parallel_workers_per_gather);

	rel->pathlist = rel->partial_pathlist = NIL;
#if PG_VERSION_NUM >= 180000
	if (create_tidscan_paths(root, rel))
		return;
#endif
	add_path(rel, seq_scan(root, rel, outer, 0));
	if (rel->consider_parallel && outer == NULL && workers > 0)
		add_partial_path(rel, seq_scan(root, rel, NULL, workers));
	create_index_paths(root, rel);
#if PG_VERSION_NUM < 180000
	create_tidscan_paths(root, rel);
#endif
}

/* the paths the other hooks add are priced against these */
static void
f1_set_rel_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (rte->rtekind == RTE_RELATION && !rte->inh && rte->tablesample == NULL && !IS_DUMMY_REL(rel) && sift_tbl_is_f1_oid(rte->relid))
		price_scan_rows(root, rel);
	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
}

SIFT_REL_INFO_HOOK(f1_cost, price_reads)

void
sift_tbl_f1_cost_init(void)
{
	f1_cost_install();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = f1_set_rel_pathlist;
}
