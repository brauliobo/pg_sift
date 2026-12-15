/*
 * agg/hybrid/hybrid.c - the cost choice and the two drivers of Sift Hybrid Scan (agg/hybrid/hybrid.h): what is portable of it, the executor and the planner of PostgreSQL are
 * hybrid_exec.c and hybrid_plan.c.
 *
 * check-memory: allow-allocs every array here follows one chunk of hits or one batch of rows, which the byte budget of the bridge and the granule bound
 */
#include "core/host.h"

#include <float.h>
#include <math.h>

#include "agg/hybrid/hybrid.h"
#include "core/memtrack.h"

/* The cost of one row or granule of each step, on the scale the aggregate scan runs at (300 units a millisecond of a warm backend, 0.0003 a nanosecond), measured on F2 by the best of 11 runs of each
 * direction forced over 50,000 and 200,000 rows (terms in 1/2 to 1/1000 of the rows, a key that keeps 1/1000 to 6/10 of them) and on the tables of the plan gate */
#define HYB_F2_ROW			0.002		/* a predicate on the compressed chunks of a row of a surviving granule, its column decoded: 6.5 ns */
#define HYB_BRIDGE_ADD		0.005		/* the TID of a hit into the bridge: 16 ns */
#define HYB_A_KEPT			0.015		/* a row the structured quals keep into the bridge of direction A: 50 ns (16 on narrow frozen rows, 50 to 74 on the tables of the plan gate and agg/search_key_first) */
#define HYB_POSTING			0.003		/* a posting of a term of the query walked, unscored: 10 ns */
#define HYB_SCORE			0.05		/* a hit the ranker hands over with its score: its term frequencies decoded and weighed, the hits ordered by it: 165 ns */
#define HYB_SCORE_BLOCK		0.9			/* a block of heap pages the ranker opens for the hits in it: its terms' cursors, bounds and kernels, 3 us */
#define HYB_TABLE_ROW		0.01		/* a row of a sift_table read by its TID */
#define HYB_POINT_TID		0.14		/* a TID read directly (bridge of at most SIFT_TIDB_POINT_MAX), its heap row with it: 470 ns */
#define HYB_TIX_GRANULE		0.00002		/* the TID index test of a granule */
#define HYB_TID_DECODE		0.005		/* the _tid and the folded columns of a row of a surviving granule: 16 ns */
#define HYB_TABLE_BATCH_ROW	0.01		/* ... of a sift_table, vetted and probed against the bridge one by one: 33 ns */
#define HYB_B_HIT			0.021		/* a hit of the bridge of direction B that the structured quals keep, from the page record to the fold: 70 ns */
#define HYB_B_PASSES		2			/* passes over the store of a ranked scan that stops after a LIMIT: the first chunk of hits seldom holds the rows */
#define HYB_SORT_CMP		0.0025		/* one comparison of the sort of the rows of a chunk */
#define HYB_PAYLOAD_ROW		0.0003		/* the other columns of a row the bridge kept */
#define HYB_SETUP			10.0		/* what a hybrid scan costs before its first row: it opens the text index, the store and the heap visibility, 0.03 ms (an empty bridge) */
#define HYB_HIT_BYTES		64			/* what the ranked search holds for one hit that no LIMIT bounds */

/* Bytes of the byte budget one hit of a chunk takes at the most: a page record, an ARRAY slot, its pending score, the map of the pages at its fullest */
#define HYB_B_BYTES_PER_HIT	192
#define HYB_B_FIRST_HITS(k)	Max((uint64) 4 * (k), 256)	/* hits of the first chunk of a ranked scan that stops after k rows */

double
sift_hybrid_granule_hit(double sel, double rows_per_granule)
{
	return 1.0 - pow(1.0 - Min(Max(sel, 0.0), 1.0), Max(rows_per_granule, 1.0));
}

/* The ranker scores hits a block of heap pages at a time: each block that holds one of the hits, then each hit */
static double
score_cost(const SiftHybridEst *e, double hits)
{
	const double blocks = Max(e->heap_blocks, 1.0);

	return blocks * (1.0 - exp(-hits / blocks)) * HYB_SCORE_BLOCK + hits * HYB_SCORE;
}

/* The hits of direction B and of the standard plan come from the ranker when the query orders by the score or reads it; else from the unordered evaluation, which scores nothing. */
static bool
scores_hits(const SiftHybridEst *e)
{
	return e->ranked || e->reads_score;
}

/* The text scan that hands over hits of the matches: the postings of the query's terms it walks for them (a share of the postings for a share of the matches), and the scores of the ranker
 * when it ranks them */
static double
text_cost(const SiftHybridEst *e, double hits, double postings_share, bool ranks)
{
	return e->postings * Min(postings_share, 1.0) * HYB_POSTING + (ranks ? score_cost(e, hits) : 0.0);
}

static double
matches(const SiftHybridEst *e)
{
	return Max(e->rows * e->sel_bm25, 1.0);
}

/* The rows of the heap's pages that are not all visible, vetted one by one (a sift_table vets each row of a granule it reads: HYB_TABLE_BATCH_ROW) */
static double
vet_cost(const SiftHybridEst *e, double rows)
{
	return (1.0 - e->allvisfrac) * rows * e->heap_fetch;
}

/* A sift_table gives each row of a scan that returns rows from its store by its TID (row_fetch) */
static bool
gives_rows(const SiftHybridEst *e)
{
	return e->host == SIFT_HYB_HOST_TABLE && !e->agg_mode;
}

/* A pass of the store over a bridge of hits spread over granules of the store: each hit into the bridge, each that the structured quals keep to its fold, the TID index test of each granule,
 * and every row of the granules that hold a hit (granule_batch) */
static double
bridge_pass(const SiftHybridEst *e, double hits, double kept, double passes, double granules)
{
	const double rpg = e->rows / Max(e->granules, 1.0),
				read = granules * sift_hybrid_granule_hit(hits / Max(granules * rpg, 1.0), rpg) * rpg;

	return hits * HYB_BRIDGE_ADD + kept * HYB_B_HIT + passes * (e->granules * HYB_TIX_GRANULE + read * ((e->host == SIFT_HYB_HOST_TABLE ? HYB_TABLE_BATCH_ROW : HYB_TID_DECODE) + (e->has_col_quals ? HYB_F2_ROW : 0.0)));
}

/* The bridge limits posting evaluation to pages with candidates. Score only their matches; an aggregate folds the hits in a second columnar pass. */
static double
cost_col_to_bm25(const SiftHybridEst *e)
{
	double		rpg = e->rows / Max(e->granules, 1.0),
				kept = e->rows * e->sel_col,
				matched = kept * e->sel_bm25,
				wanted = e->limit > 0 ? Min(matched, e->limit) : matched,
				scan = e->col_granules * rpg * HYB_F2_ROW,
				pages = Max(e->heap_blocks * SIFT_BLK_PAGES, 1.0),
				posting_share = Min(kept / pages, 1.0),
				search = text_cost(e, matched, posting_share, scores_hits(e)),
				fold = kept <= SIFT_TIDB_POINT_MAX ? 0.0 : bridge_pass(e, matched, matched, 1, e->col_granules) + matched * HYB_PAYLOAD_ROW + (e->has_residual ? matched * e->row_fetch : 0.0),
				verify = !e->agg_mode ? wanted * e->row_fetch : fold;

	return HYB_SETUP + e->bm25_dict_cost + scan + kept * HYB_A_KEPT + search + verify + (e->agg_mode && kept <= SIFT_TIDB_POINT_MAX ? matched * HYB_POINT_TID : 0.0);
}

/* The rows of the bridge that the store keeps; only these are fetched when the heap has a column or a qual the store does not */
static double
cost_bm25_to_col(const SiftHybridEst *e)
{
	const double matched = e->rows * e->sel_bm25;
	/* The point row scan returns heap tuples even when the store covers the columns. */
	const bool	point = matched <= SIFT_TIDB_POINT_MAX;
	double		hits = e->ranked && e->limit > 0 ? Min(matched, 2.0 * e->limit / Max(e->sel_col, 1e-6)) : matched,
				kept = hits * e->sel_col,
				fetch = !e->covered || e->has_residual || gives_rows(e) || (point && !e->agg_mode) ? (e->limit > 0 ? Min(kept, e->limit) : kept) * e->row_fetch : 0.0,
				vis = fetch > 0 || e->host == SIFT_HYB_HOST_TABLE ? 0.0 : vet_cost(e, kept),
				passes = e->ranked && e->limit > 0 ? HYB_B_PASSES : 1,
				sort = e->ranked && !e->agg_mode ? kept * log2(Max(kept, 2.0)) * HYB_SORT_CMP : 0.0;

	if (point)
		return HYB_SETUP + e->bm25_dict_cost + text_cost(e, matched, 1.0, true) + matched * HYB_POINT_TID + fetch;
	return HYB_SETUP + e->bm25_dict_cost + text_cost(e, hits, hits / matches(e), scores_hits(e)) + bridge_pass(e, hits, kept, passes, e->granules) + kept * HYB_PAYLOAD_ROW + fetch + vis + sort;
}

/* The standard plan reads the rows of the match (the text index first), or those of the key set the tenant's EXISTS gives, whichever are fewer where an index reaches them */
static double
cost_standard(const SiftHybridEst *e)
{
	double		matched = e->rows * e->sel_bm25,
				fetched = e->ranked && e->limit > 0 ? Min(matched, e->limit / Max(e->sel_col, 1e-6)) : matched,
				text_first = text_cost(e, fetched, fetched / matches(e), scores_hits(e)) + fetched * e->row_fetch,
				probe = (e->probe_rows + 1.0) * e->row_fetch + (scores_hits(e) ? score_cost(e, e->probe_rows + 1.0) : 0.0);

	return e->bm25_dict_cost + (e->probeable ? Min(text_first, probe) : text_first);
}

bool
sift_hybrid_beats(double cost, const SiftHybridCosts *c)
{
	return cost < c->standard * SIFT_HYB_WIN;
}

SiftHybridDir
sift_hybrid_choose(const SiftHybridEst *e, SiftHybridCosts *costs)
{
	SiftHybridCosts c = {DBL_MAX, DBL_MAX, cost_standard(e)};
	SiftHybridDir dir = SIFT_HYB_NONE;
	bool		bounded = e->limit > 0 || e->hit_budget <= 0,
				quals = e->has_col_quals || e->sel_acl < 1.0;

	if (quals && (!scores_hits(e) || bounded || e->rows * e->sel_col * e->sel_bm25 * HYB_HIT_BYTES <= e->hit_budget))
		c.col_to_bm25 = cost_col_to_bm25(e);
	if ((quals ? e->covered || e->host == SIFT_HYB_HOST_COL : (e->agg_mode || e->wide_scan) && e->covered) &&
		(!scores_hits(e) || bounded || e->rows * e->sel_bm25 * HYB_HIT_BYTES <= e->hit_budget))
		c.bm25_to_col = cost_bm25_to_col(e);
	if (sift_hybrid_beats(c.col_to_bm25, &c) || sift_hybrid_beats(c.bm25_to_col, &c))
	{
		if (c.col_to_bm25 == c.bm25_to_col)
			dir = e->sel_col <= e->sel_bm25 ? SIFT_HYB_COL_TO_BM25 : SIFT_HYB_BM25_TO_COL;
		else
			dir = c.col_to_bm25 < c.bm25_to_col ? SIFT_HYB_COL_TO_BM25 : SIFT_HYB_BM25_TO_COL;
	}
	if (costs)
		*costs = c;
	return dir;
}

bool
sift_hybrid_both_apply(const SiftHybridEst *e)
{
	SiftHybridCosts c;

	sift_hybrid_choose(e, &c);
	return c.col_to_bm25 < DBL_MAX && c.bm25_to_col < DBL_MAX;
}

SiftHybridDir
sift_hybrid_pick(const SiftHybridEst *e)
{
	SiftHybridCosts c;

	sift_hybrid_choose(e, &c);
	if (c.col_to_bm25 == c.bm25_to_col)
		return e->sel_col <= e->sel_bm25 ? SIFT_HYB_COL_TO_BM25 : SIFT_HYB_BM25_TO_COL;
	return c.col_to_bm25 < c.bm25_to_col ? SIFT_HYB_COL_TO_BM25 : SIFT_HYB_BM25_TO_COL;
}

const char *
sift_hybrid_dir_name(SiftHybridDir dir)
{
	return dir == SIFT_HYB_COL_TO_BM25 ? "Columnar filter first" : dir == SIFT_HYB_BM25_TO_COL ? "BM25 search first" : dir == SIFT_HYB_OR ? "Union of matches" : NULL;
}

double
sift_hybrid_or_cost(const SiftHybridEst *e)
{
	double		rpg = e->rows / Max(e->granules, 1.0),
				kept = e->rows * e->sel_col,
				matched = e->rows * e->sel_bm25,
				kept_fetch = e->host == SIFT_HYB_HOST_TABLE ? HYB_TABLE_ROW : e->covered ? HYB_F2_ROW + (1 - e->allvisfrac) * e->heap_fetch : e->heap_fetch;

	return HYB_SETUP + e->bm25_dict_cost + e->col_granules * rpg * HYB_F2_ROW + kept * (HYB_BRIDGE_ADD + kept_fetch) + e->postings * HYB_POSTING + matched * e->heap_fetch;
}

double
sift_hybrid_or_agg_cost(const SiftHybridEst *e)
{
	double		rpg = e->rows / Max(e->granules, 1.0),
				matched = e->rows * e->sel_bm25;

	return HYB_SETUP + e->bm25_dict_cost + e->col_granules * rpg * HYB_F2_ROW + e->postings * HYB_POSTING + matched * e->heap_fetch;
}

SiftHybridRun *
sift_hybrid_begin(MemoryContext parent, SiftHybridDir dir, const SiftHybridStore *store, Size budget_bytes, SiftHybridHeapCheck heap_check, void *check_arg)
{
	MemoryContext cx = sift_mem_allocset_create(parent, "sift hybrid");
	SiftHybridRun *r = MemoryContextAllocZero(cx, sizeof(SiftHybridRun));

	SIFT_INVARIANT(dir == SIFT_HYB_COL_TO_BM25 || dir == SIFT_HYB_BM25_TO_COL, "sift: a hybrid run has a direction");
	SIFT_INVARIANT(store->host == SIFT_HYB_HOST_TABLE || heap_check != NULL, "sift: a store on a heap needs the heap's check");
	r->dir = dir;
	r->store = store;
	r->mcxt = cx;
	r->budget = budget_bytes;
	r->heap_check = heap_check;
	r->check_arg = check_arg;
	r->stats = (SiftHybridStats) {.dir = dir,.host = store->host};
	return r;
}

void
sift_hybrid_end(SiftHybridRun *run)
{
	MemoryContextDelete(run->mcxt);
}

void
sift_hybrid_set_limit(SiftHybridRun *run, int64 limit)
{
	run->limit = limit;
}

void
sift_hybrid_set_batch_check(SiftHybridRun *run, SiftHybridBatchCheck check)
{
	run->batch_check = check;
}

static void
account(SiftHybridRun *r)
{
	const SiftTidBridge *br = r->br;

	r->stats.chunks++;
	r->stats.bridge_tids += br->ntids;
	r->stats.peak_bytes = Max(r->stats.peak_bytes, sift_tidbridge_bytes(br));
	for (uint32 i = 0; i < br->nsbs; i++)
		for (int w = 0; w < SIFT_PAGEMASK_WORDS; w++)
		{
			int			lossy = pg_popcount64(br->sbs[i].lossy_mask[w]);

			r->stats.pages_lossy += lossy;
			r->stats.pages_exact += pg_popcount64(br->sbs[i].page_mask[w]) - lossy;
		}
}

typedef struct BuildArg
{
	SiftHybridRun *run;
	bool		rowloc;
} BuildArg;

static void
build_sink(void *arg, const SiftHybridBatch *b)
{
	BuildArg   *ba = arg;
	SiftHybridRun *r = ba->run;

	r->exact_vis &= b->exact_vis;
	for (int w = 0; b->maybe != NULL && w < (b->n + 63) / 64; w++)
		r->exact_quals &= b->maybe[w] == 0;
	for (int i = 0; i < b->n; i++)
	{
		if (b->live && !(b->live[i / 64] >> (i % 64) & 1))
			continue;
		if (ba->rowloc)
			sift_tidbridge_add_rowloc(r->br, b->tid[i], (SiftTidRowLoc) {.local_g = b->local_g,.part_slot = b->part_slot,.row_ord = (uint16) i});
		else
			sift_tidbridge_add_tid(r->br, b->tid[i]);
	}
}

const SiftTidBridge *
sift_hybrid_a_bridge(SiftHybridRun *r, bool want_rowloc, bool plan_recheck)
{
	BuildArg	ba = {r, want_rowloc};
	uint32		flags = (r->store->hot_chains ? SIFT_TBR_HAS_HOT_CHAINS : 0) | (want_rowloc ? SIFT_TBR_HAS_ROWLOC : 0);

	SIFT_INVARIANT(r->dir == SIFT_HYB_COL_TO_BM25 && r->br == NULL, "sift: direction A builds its bridge once");
	r->br = sift_tidbridge_create(r->mcxt, r->budget, flags);
	r->exact_vis = true;
	r->exact_quals = r->store->exact_quals;
	r->store->scan_quals(r->store->arg, build_sink, &ba);
	sift_tidbridge_finalize(r->br);
	r->br->flags |= (r->exact_quals ? SIFT_TBR_EXACT_QUALS : 0) | (r->exact_vis ? SIFT_TBR_EXACT_VIS : 0);
	r->zero_heap = !plan_recheck && (r->br->flags & (SIFT_TBR_EXACT_QUALS | SIFT_TBR_EXACT_VIS)) == (SIFT_TBR_EXACT_QUALS | SIFT_TBR_EXACT_VIS) &&
		!(r->br->flags & (SIFT_TBR_HAS_LOSSY | SIFT_TBR_HAS_HOT_CHAINS));
	r->stats.point = sift_tidbridge_is_point(r->br);
	r->stats.empty = r->br->nsbs == 0;
	account(r);
	return r->br;
}

bool
sift_hybrid_a_accept(SiftHybridRun *r, SiftKey key)
{
	SiftTidProbe p = sift_tidbridge_probe_tid(r->br, key, NULL);

	if (p == SIFT_TIDPROBE_NO)
	{
		r->stats.bridge_rejects++;
		return false;
	}
	if (p == SIFT_TIDPROBE_LOSSY)
		r->stats.lossy_rechecks++;
	else if (r->zero_heap)
	{
		r->stats.zero_heap_rows++;
		return true;
	}
	r->stats.heap_verifies++;
	return r->heap_check(r->check_arg, key, p == SIFT_TIDPROBE_LOSSY || !(r->br->flags & SIFT_TBR_EXACT_QUALS));
}

bool
sift_hybrid_b_chunk(SiftHybridRun *r, SiftHybridHitFn next, void *arg, bool with_scores)
{
	SiftKey		key;
	float4		score;
	uint64		n = 0;
	bool		by_bytes = !with_scores && r->limit <= 0;

	SIFT_INVARIANT(r->dir == SIFT_HYB_BM25_TO_COL, "sift: direction B takes chunks of hits");
	if (r->br == NULL)
	{
		r->scores = with_scores;
		r->chunk_hits = Max(1, r->budget / HYB_B_BYTES_PER_HIT);
		if (r->limit > 0)
			r->chunk_hits = Min(r->chunk_hits, HYB_B_FIRST_HITS(r->limit));
		r->br = sift_tidbridge_create(r->mcxt, by_bytes ? SIZE_MAX : r->budget, with_scores ? SIFT_TBR_HAS_SCORES : 0);
	}
	else
	{
		sift_tidbridge_reset(r->br);
		if (r->limit > 0 && r->stats.rows_emitted < (uint64) r->limit)
			r->chunk_hits = Min(r->chunk_hits * 4, Max(1, r->budget / HYB_B_BYTES_PER_HIT));
	}
	while ((by_bytes ? (n == 0 || sift_tidbridge_bytes(r->br) + HYB_B_BYTES_PER_HIT <= r->budget) : n < r->chunk_hits) && next(arg, &key, &score))
	{
		if (r->scores)
			sift_tidbridge_add_score(r->br, key, score);
		else
			sift_tidbridge_add_tid(r->br, key);
		n++;
	}
	if (n == 0)
		return false;
	sift_tidbridge_finalize(r->br);
	SIFT_INVARIANT(!(r->br->flags & SIFT_TBR_HAS_LOSSY), "sift: a chunk of %llu hits fits its byte budget", (unsigned long long) n);
	account(r);
	return true;
}

bool
sift_hybrid_b_chunk_pages(SiftHybridRun *r, SiftHybridPageFn next, void *arg)
{
	BlockNumber blk;
	uint64		offmask[SIFT_OFFMASK_WORDS];
	uint64		pages = 0;

	SIFT_INVARIANT(r->dir == SIFT_HYB_BM25_TO_COL, "sift: direction B takes chunks of hits");
	if (r->br == NULL)
	{
		r->scores = false;
		r->br = sift_tidbridge_create(r->mcxt, SIZE_MAX, SIFT_TBR_COMPACT);
	}
	else
		sift_tidbridge_reset(r->br);
	while ((pages == 0 || sift_tidbridge_bytes(r->br) < r->budget) && next(arg, &blk, offmask))
	{
		sift_tidbridge_add_page_mask(r->br, blk, offmask);
		pages++;
	}
	if (pages == 0)
		return false;
	sift_tidbridge_finalize(r->br);
	SIFT_INVARIANT(!(r->br->flags & SIFT_TBR_HAS_LOSSY), "sift: a compact chunk of %llu pages fits its byte budget", (unsigned long long) pages);
	account(r);
	return true;
}

typedef struct EmitArg
{
	SiftHybridRun *run;
	SiftHybridSink sink;
	void	   *sink_arg;
} EmitArg;

static void
account_granule_sel(SiftHybridStats *stats, const SiftGranuleSel *sel)
{
	switch (sel->kind)
	{
		case SIFT_GSEL_EMPTY:
			stats->granules_empty++;
			break;
		case SIFT_GSEL_ALL:
			stats->granules_all++;
			break;
		case SIFT_GSEL_SPARSE_SELECTED:
			stats->granules_sparse_sel++;
			break;
		case SIFT_GSEL_SPARSE_EXCLUDED:
			stats->granules_sparse_excl++;
			break;
		case SIFT_GSEL_DENSE_MIXED:
			stats->granules_dense++;
			break;
	}
}

static void
emit_sink(void *arg, const SiftHybridBatch *b)
{
	EmitArg    *ea = arg;
	SiftHybridRun *r = ea->run;
	size_t		nw = (size_t) (b->n + 63) / 64;
	uint64	   *live = palloc(Max(nw, (size_t) 1) * sizeof(uint64));
	float4	   *score = palloc(Max(b->n, 1) * sizeof(float4));
	SiftHybridBatch out = *b;
	SiftGranuleSel gsel;
	int			kept;

	r->stats.rows_probed += b->n;
	if (b->score != NULL)		/* the scan probed the bridge before it decoded a column: live holds the rows of the bridge */
	{
		memcpy(live, b->live, nw * sizeof(uint64));
		memcpy(score, b->score, Max(b->n, 1) * sizeof(float4));
		kept = 1;
	}
	else
		kept = sift_tidbridge_probe_vec(r->br, b->tid, b->live, b->n, live, score);
	if (kept > 0)
	{
		if (!b->exact_vis && r->batch_check)
			r->batch_check(r->check_arg, b, live);
		else if (!b->exact_vis)
			for (int i = 0; i < b->n; i++)
				if ((live[i / 64] >> (i % 64) & 1) && !r->heap_check(r->check_arg, b->tid[i], false))
					live[i / 64] &= ~(UINT64CONST(1) << (i % 64));
		sift_granule_sel_compose(&gsel, (uint32) b->n, live, b->maybe, NULL, NULL,
								 b->exact_vis, false, NULL);
		account_granule_sel(&r->stats, &gsel);
		if (gsel.kind != SIFT_GSEL_EMPTY)
		{
			out.live = live;
			out.score = r->scores ? score : NULL;
			out.sel = &gsel;
			r->stats.rows_emitted += gsel.nselected;
			ea->sink(ea->sink_arg, &out);
		}
	}
	else
		r->stats.granules_empty++;
	pfree(live);
	pfree(score);
}

void
sift_hybrid_b_emit(SiftHybridRun *r, SiftHybridSink sink, void *sink_arg)
{
	EmitArg		ea = {r, sink, sink_arg};

	r->store->scan_bridge(r->store->arg, r->br, emit_sink, &ea, &r->stats);
}
