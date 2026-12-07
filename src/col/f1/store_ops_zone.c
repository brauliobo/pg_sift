/*
 * col/f1/store_ops_zone.c - SiftZoneOps and SiftDictOps of Format 1: the aggregate scan of a sift_col index or a sift_table of Format 1 (col/source_fold.h folds the batches of its source into the
 * groups of Sift Aggregate), and the predicates of the statement's quals a sift_table decides. The source skips the units whose zone of an integer column lies outside the bounds of the quals, vets the rows
 * against the tombstones and the snapshot, and decides the quals on the rows of the batches; the write buffers are units like the others. A text leaf is given as SVEC_STRVIEW: Format 1 keeps no
 * dictionary a batch aggregates by its codes, so it has none to offer (has_dict32 is false).
 */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_type_d.h"
#include "common/int.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/star/run.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/pg.h"
#include "col/source_fold.h"
#include "col/f1/point.h"
#include "col/f1/store_ops.h"
#include "core/memtrack.h"
#include "core/store/ops.h"

typedef struct F1Open
{
	MemoryContext cx;
	Snapshot	snap;
	const SiftF1Scan *scan;
	const SiftF1UnitSink *cube;
} F1Open;

static SiftAggSource *
open_source(void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts)
{
	const F1Open *o = arg;
	SiftF1Scan	scan = o->scan != NULL ? *o->scan : (SiftF1Scan) {0};

	scan.cube = o->cube;
	scan.texts = texts;
	return sift_f1_source_open(o->cx, o->snap, in, quals, &scan);
}

static struct SiftStoreQuals *
zone_compile_quals(Relation heap, List *indexqual, List *jsonqual, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	struct SiftStoreQuals *q = palloc0(sizeof(struct SiftStoreQuals));

	Assert(jsonqual == NIL);

	q->clauses = sift_srcfold_heap_quals(heap, indexqual);
	MemoryContextSwitchTo(old);
	return q;
}

static void
zone_bind_quals(Relation heap, struct SiftStoreQuals *q, ExprContext *econtext)
{
	q->estate = econtext->ecxt_estate;
}

/* a sift_table is not read as an index scan: its quals are no scan keys */
static bool
zone_quals_keys(const struct SiftStoreQuals *q, ScanKey *keys, int *nkeys)
{
	return false;
}

SiftF1Scan
sift_f1_spec_scan(const SiftF1Scan *scan, const struct SiftAggSpec *spec)
{
	SiftF1Scan	out = scan != NULL ? *scan : (SiftF1Scan) {0};

	out.tid_range = spec->tid_range;
	out.tid_lo = spec->tid_lo;
	out.tid_hi = spec->tid_hi;
	return out;
}

/* One fold for the whole scan: its pipe keeps which rows of the dimensions matched across the chunks, and gives the rows no chunk matched once, at the end */
static void
fold_run(const SiftSrcFoldArgs *a, Snapshot snap, const SiftF1Scan *keys, bool (*next_chunk) (void *arg, const struct SiftTidBridge **bridge), void *chunk_arg)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 zone scan");
	SiftF1Scan	scan = sift_f1_spec_scan(keys, a->spec);
	F1Open		o = {.cx = cx,.snap = snap,.scan = &scan,.cube = next_chunk == NULL ?
		sift_f1_range_count_begin(a, &scan, cx, sift_f1_dict_count_begin(a, &scan, cx, sift_f1_ktab_begin(a, cx, sift_f1_cube_begin(a, &scan, cx)))) : NULL};
	SiftSrcFold *f = sift_srcfold_new(a, sift_mem_allocset_create(cx, "sift f1 zone fold"));
	const struct SiftTidBridge *bridge = NULL;

	if (next_chunk == NULL)
		sift_srcfold_run(f, open_source, &o);
	while (next_chunk != NULL && next_chunk(chunk_arg, &bridge))
	{
		sift_srcfold_count_chunk(a->stats, bridge);
		scan.bridge = bridge;
		sift_srcfold_run(f, open_source, &o);
	}
	sift_srcfold_finish(f);
	MemoryContextDelete(cx);
}

static void
zone_scan_table(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation rel, const struct SiftStoreQuals *quals, Snapshot snap, const uint64 *skip, int nskip,
				struct SiftAggScanStats *stats, struct SiftAggStarRun *star,
				bool (*next_chunk) (void *arg, const struct SiftTidBridge **bridge), void *chunk_arg)
{
	SIFT_INVARIANT(nskip == 0, "Format 1 has no device parts to leave out of the scan of table %u", RelationGetRelid(rel));
	fold_run(&(SiftSrcFoldArgs) {.spec = spec,.group = g,.stats = stats,.star = star,.host = rel,.is_table = true,.quals = quals->clauses,.estate = quals->estate}, snap, NULL, next_chunk,
			 chunk_arg);
}

/* `column = 'text'` or `column = ANY ('{..}'::text[])` of a top-level text leaf, under a collation that compares bytes: its strings, as the dictionaries of a segment hold them */
static bool
str_key(Relation index, const SiftSrcLayout *lay, const ScanKeyData *k, SiftSrcPrune *out)
{
	const SiftSrcLeaf *l = sift_f1_att_leaf(lay, k->sk_attno);
	Datum		one = k->sk_argument;
	Datum	   *vals = &one;
	bool	   *nulls;
	int			n;

	if (l == NULL || l->vtype != SCV_CODE || l->wide || l->lossy || l->astext || l->parent >= 0 || l->path != NIL || k->sk_strategy != BTEqualStrategyNumber ||
		k->sk_subtype != TEXTOID || (k->sk_flags & SK_ISNULL) || !OidIsValid(k->sk_collation) || !get_collation_isdeterministic(k->sk_collation))
		return false;
	if (k->sk_flags & SK_SEARCHARRAY)
		deconstruct_array_builtin(DatumGetArrayTypeP(k->sk_argument), TEXTOID, &vals, &nulls, &n);
	else
	{
		nulls = NULL;
		n = 1;
	}
	*out = (SiftSrcPrune) {.leaf = l->id,.strs = palloc(Max(n, 1) * sizeof(SiftColValue))};
	for (int i = 0; i < n; i++)
		if (nulls == NULL || !nulls[i])
		{
			const text *t = DatumGetTextPP(vals[i]);

			out->strs[out->nvals++] = (SiftColValue) {.v.s = VARDATA_ANY(t),.len = VARSIZE_ANY_EXHDR(t)};
		}
	return out->nvals > 0;
}

static int
cmp_int64(const void *a, const void *b)
{
	return pg_cmp_s64(*(const int64 *) a, *(const int64 *) b);
}

/* a test of a lane of a containment operator (col/shape.c) as the zone it keeps; false for one no zone says */
static bool
lane_entry(const SiftColPred *p, SiftSrcPrune *out)
{
	const int64 v = p->nvals > 0 ? p->vals[0].v.i : 0;
	int64	   *set;

	*out = (SiftSrcPrune) {.leaf = p->col,.lo = PG_INT64_MIN,.hi = PG_INT64_MAX};
	switch (p->op)
	{
		case SIFT_COLOP_LE:
			out->hi = v;
			return true;
		case SIFT_COLOP_GE:
			out->lo = v;
			return true;
		case SIFT_COLOP_LT:
			return !pg_sub_s64_overflow(v, 1, &out->hi);
		case SIFT_COLOP_GT:
			return !pg_add_s64_overflow(v, 1, &out->lo);
		case SIFT_COLOP_EQ:
			out->lo = out->hi = v;
			return true;
		case SIFT_COLOP_IN:
			/* check-memory: allow the nodes on the way to a network, at most 63 (col/shape.c net_ancestors) */
			set = palloc(p->nvals * sizeof(int64));
			for (int i = 0; i < p->nvals; i++)
				set[i] = p->vals[i].v.i;
			qsort(set, p->nvals, sizeof(int64), cmp_int64);
			*out = (SiftSrcPrune) {.leaf = p->col,.lo = set[0],.hi = set[p->nvals - 1],.nvals = p->nvals,.vals = set};
			return p->nvals > 0;
		default:
			return false;
	}
}

/* the index column of heap attribute att, -1: none */
static int
index_col(Relation index, AttrNumber att)
{
	for (int i = 0; i < index->rd_index->indnatts; i++)
		if (index->rd_index->indkey.values[i] == att)
			return i;
	return -1;
}

/* a way a containment test holds, as the lane bounds it keeps, after *ways; false when it bounds no lane */
static bool
lane_way(const SiftColPred *preds, int npreds, List **ways)
{
	SiftSrcPrune *ands = palloc(npreds * sizeof(SiftSrcPrune)),
			   *way = palloc_object(SiftSrcPrune);
	int			k = 0;

	for (int i = 0; i < npreds; i++)
		k += lane_entry(&preds[i], &ands[k]);
	*way = k == 1 ? ands[0] : (SiftSrcPrune) {.nkids = k,.kids = ands};
	*ways = lappend(*ways, way);
	return k > 0;
}

/*
 * The ways a containment test of a range or a network column of the index holds, after *ways: of a constant or an OR list of them (r @> 5, ip <<= '192.0.2.0/24', ip = ANY ('{..}')), or of each arm
 * of an OR of such tests; false when q is none, or when a way of it bounds no lane
 */
static bool
shape_ways(Relation index, const SiftSrcLayout *lay, const Node *q, List **ways)
{
	const SiftSrcLeaf *l;
	const SiftColDef *def;
	const Var  *v;
	Datum	   *vals;
	Oid			opno;
	int			nvals,
				col,
				shop;

	if (is_orclause(q))
	{
		foreach_ptr(Node, arm, ((const BoolExpr *) q)->args)
			if (!shape_ways(index, lay, arm, ways))
				return false;
		return true;
	}
	if ((v = sift_col_or_consts(q, &opno, &vals, &nvals)) == NULL || nvals == 0 || (col = index_col(index, v->varattno)) < 0 || (l = sift_f1_att_leaf(lay, col + 1)) == NULL || l->shape == 0)
		return false;
	def = &sift_col_index_defs(index)->cols[l->id];
	if ((shop = sift_col_shape_op(def, get_op_opfamily_strategy(opno, index->rd_opfamily[col]))) == 0)
		return false;
	for (int i = 0; i < nvals; i++)
	{
		const SiftColPred *alt[2];
		SiftColWTest t;
		int			npred[2];

		sift_col_shape_test(def, v->vartype, shop, vals[i], CurrentMemoryContext, &t);
		for (int a = 0, nalt = sift_colw_alts(&t, alt, npred); a < nalt; a++)
			if (!lane_way(alt[a], npred[a], ways))
				return false;
	}
	return true;
}

/* A containment test (shape_ways): the units whose lanes cannot hold a row of any way it holds are not read (the program still tests the rows) */
static bool
shape_qual(Relation index, const SiftSrcLayout *lay, const Node *q, SiftSrcPrune *out)
{
	List	   *ways = NIL;
	SiftSrcPrune *kids;

	if (!shape_ways(index, lay, q, &ways) || ways == NIL)
		return false;
	kids = palloc(list_length(ways) * sizeof(SiftSrcPrune));
	foreach_ptr(SiftSrcPrune, w, ways)
		kids[foreach_current_index(w)] = *w;
	*out = list_length(ways) == 1 ? kids[0] : (SiftSrcPrune) {.any = true,.nkids = list_length(ways),.kids = kids};
	return true;
}

/*
 * the JSON type tests of an index scan (jsonb_typeof(doc -> 'k') in the tag set of the key, and `doc ? 'k'` as every type but a missing path), its text equalities, and the containment tests of its
 * quals (SiftAggSpec.vqual)
 */
SiftF1Scan
sift_f1_key_scan(Relation index, ScanKey keys, int nkeys, const SiftAggSpec *spec)
{
	const int	nprune = spec != NULL ? spec->vqual_prune_n : 0;
	/* check-memory: allow the scan keys and quals of one statement */
	SiftF1Scan	scan = {.prunes = palloc((nkeys + nprune + SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS + 1) * sizeof(SiftSrcPrune))};
	const SiftSrcLayout *lay = sift_f1_reader_of(false)->layout(index);

	for (int i = 0; i < nkeys; i++)
	{
		const ScanKeyData *k = &keys[i];
		const int64 arg = DatumGetInt64(k->sk_argument);
		char	   *name;

		if (k->sk_strategy != COL_STRAT_JSONB_TYPE && k->sk_strategy != COL_STRAT_JSONB_EXISTS)
		{
			scan.nprunes += str_key(index, lay, k, &scan.prunes[scan.nprunes]);
			continue;
		}
		SIFT_INVARIANT(scan.ntypes < SIFT_F1_MAX_TYPE_TESTS, "an aggregate scan of index %u tests the JSON types of more than %d keys", RelationGetRelid(index), SIFT_F1_MAX_TYPE_TESTS);
		if (k->sk_strategy == COL_STRAT_JSONB_TYPE)
			scan.types[scan.ntypes++] = (SiftF1TypeTest) {.leaf = (int) (arg >> 16),.types = (uint32) (arg & 0xFFFF) >> 1};
		else
		{
			name = TextDatumGetCString(k->sk_argument);
			scan.types[scan.ntypes++] = (SiftF1TypeTest) {.leaf = f1_jsonb_ops.key_leaf(RelationGetRelid(index), false, k->sk_attno, list_make1(makeString(name))),
				.types = SIFT_SRC_JT_ALL & ~SIFT_SRC_JT_NONE,.key = true};
		}
	}
	for (int i = 0; i < nprune; i++)
		scan.nprunes += shape_qual(index, lay, list_nth(spec->vqual, i), &scan.prunes[scan.nprunes]);
	return scan;
}

void
sift_f1_star_prunes(Relation index, const SiftAggStarRun *star, SiftF1Scan *scan)
{
	const SiftSrcLayout *lay;
	int			att[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS],
				key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftAggXDim *xdim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	SiftStarPush push[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const int	np = index != NULL && star != NULL ? sift_agg_star_attr_pushes(star, att, xdim, dim, key, push) : 0;

	if (np == 0)
		return;
	lay = sift_f1_reader_of(false)->layout(index);
	for (int i = 0; i < np; i++)
	{
		const SiftSrcLeaf *l = att[i] > 0 ? sift_f1_att_leaf(lay, att[i]) : NULL;

		if (l == NULL || l->wide || (l->vtype != SCV_I32 && l->vtype != SCV_I64) || push[i].kind != SSP_RANGE_LIST)
			continue;
		SiftSrcPrune *kids = palloc(push[i].nranges * sizeof(SiftSrcPrune));

		for (int j = 0; j < push[i].nranges; j++)
			kids[j] = (SiftSrcPrune) {.leaf = l->id,.lo = push[i].ranges[j].lo,.hi = push[i].ranges[j].hi};
		scan->prunes[scan->nprunes++] = (SiftSrcPrune) {.any = true,.nkids = push[i].nranges,.kids = kids};
	}
}

static void
zone_scan_run(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const uint64 *skip, int nskip,
			  const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, bool (*next_chunk) (void *arg, const struct SiftTidBridge **bridge),
			  void *chunk_arg)
{
	SiftSrcFoldArgs a = {.spec = spec,.group = g,.stats = stats,.star = star,.host = index,.quals = sift_srcfold_scankey_quals(index, keys, nkeys)};
	SiftF1Scan	scan = sift_f1_key_scan(index, keys, nkeys, spec);

	sift_f1_star_prunes(index, star, &scan);
	SIFT_INVARIANT(nskip == 0 && router == NULL, "Format 1 has no device parts or scope summaries to scan index %u by", RelationGetRelid(index));
	fold_run(&a, snap, &scan, next_chunk, chunk_arg);
}

static void
zone_scan_arms(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 zone arms");
	SiftF1Scan	scan = index != NULL ? sift_f1_key_scan(index, keys, nkeys, NULL) : (SiftF1Scan) {0};
	F1Open		o = {.cx = cx,.snap = snap,.scan = &scan};

	sift_srcfold_arms(cohort, arms, &(SiftSrcFoldArgs) {.host = index != NULL ? index : heap,.is_table = index == NULL,
					  .quals = index != NULL ? sift_srcfold_scankey_quals(index, keys, nkeys) : NIL}, open_source, &o);
	MemoryContextDelete(cx);
}

static bool
dict_has_dict32(Oid relid, bool is_table, int att)
{
	return false;
}

const SiftZoneOps sift_f1_zone_ops = {
	.batch_cols = SIFT_VEXPR_MAX_REGS,
	.in_keys_max = SIFT_CPOINT_MAX_KEYS,
	.table_star = true,
	.table_text = true,
	.compile_quals = zone_compile_quals,
	.bind_quals = zone_bind_quals,
	.quals_keys = zone_quals_keys,
	.scan_table = zone_scan_table,
	.scan_run = zone_scan_run,
	.scan_arms = zone_scan_arms
};

const SiftDictOps sift_f1_dict_ops = {
	.has_dict32 = dict_has_dict32
};
