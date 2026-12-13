/*
 * agg/topn/tourn.c - the Top-N tournament of agg/topn/tourn.h. The queue of units is a binary heap with the best bound at the root; the rows kept are a binary heap
 * with the worst of them at the root (theta), and for WITH TIES the rows that tie theta are kept aside while theta stays as it is.
 *
 * Whether a unit can be skipped is decided on its best value of the leading key and, when the leading keys tie, of the second: a bound of NULLs and numbers
 * is a class (2: NULLs come first and the unit may hold one, 1: a number, 0: NULLs come last and the unit holds nothing else) and a value, and theta is the same
 * pair. A unit strictly below theta on the leading key ends the current heap, because every unit still queued in it is below it too; below on the second key it is only
 * skipped.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"
#include "storage/buffile.h"
#include "utils/memutils.h"

#include "agg/scalar.h"
#include "agg/topn/tourn.h"
#include "core/compat.h"
#include "core/host.h"
#include "core/progress.h"

typedef enum Verdict
{
	V_BEAT,						/* the unit may hold a row that is better than theta, or that ties it where ties are kept */
	V_CANNOT,					/* it cannot, by the second key */
	V_CANNOT_KEY0				/* it cannot, by the leading key: nor can any unit behind it */
} Verdict;

struct SiftTournament
{
	SiftTournSpec spec;
	uint64		k;
	uint64		max_tie_rows;
	SiftMorselQueue *queue;
	MemoryContext cxt;

	SiftTopNSchedTok *sched;
	uint32		sched_len;
	uint32		sched_cap;
	uint32		sched_base;
	uint32		depth;
	SiftTopNWinRow *win;
	uint32		win_len;
	SiftTopNWinRow *tie;
	uint32		tie_len;
	uint32		tie_cap;
	BufFile    *tie_spill;		/* the rows that tie theta past max_tie_rows, in the order they came */
	uint64		tie_spilled;
	uint64		result_at;

	SiftTournStats st;
};

static uint64
tournament_bytes(uint64 rows)
{
	const uint64 tokens = SIFT_TOPN_FRONTIER;

	return sizeof(SiftTournament) + tokens * sizeof(SiftTopNSchedTok) + rows * sizeof(SiftTopNWinRow);
}

bool
sift_tourn_fits(uint64 rows, uint64 budget)
{
	return tournament_bytes(rows) <= budget;
}

SiftTournament *
sift_tourn_create(MemoryContext cxt, const SiftTournSpec *spec, uint64 max_bytes, SiftMorselQueue *queue)
{
	SiftTournament *t;
	const uint64 k = spec->offset + spec->limit;

	if (spec->nkeys < 1 || spec->nkeys > SIFT_TOURN_MAX_KEYS)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a Top-N of %d sort keys is not run by the tournament", spec->nkeys),
						errhint("Use at most %d sort keys.", SIFT_TOURN_MAX_KEYS)));
	if (k < spec->offset || k > SIFT_TOURN_MAX_K)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a Top-N of more than %d rows is not run by the tournament", SIFT_TOURN_MAX_K),
						errhint("Use a smaller LIMIT plus OFFSET.")));
	t = MemoryContextAllocZero(cxt, sizeof(SiftTournament));
	t->spec = *spec;
	t->k = spec->limit == 0 ? 0 : k;
	const uint64 reserved = tournament_bytes(t->k);

	t->max_tie_rows = reserved >= max_bytes ? 0 : Min(max_bytes - reserved, MaxAllocSize) / sizeof(SiftTopNWinRow);
	t->queue = queue;
	t->cxt = cxt;
	return t;
}

void
sift_tourn_free(SiftTournament *t)
{
	if (t->sched)
		pfree(t->sched);
	if (t->win)
		pfree(t->win);
	if (t->tie)
		pfree(t->tie);
	if (t->tie_spill)
		BufFileClose(t->tie_spill);
	pfree(t);
}

SiftTournStats *
sift_tourn_stats(SiftTournament *t)
{
	return &t->st;
}

/* ---- the order of the keys ---- */

/* negative: a sorts before b on key j */
static int
key_cmp(const SiftTournKey *k, const SiftTopNWinRow *a, const SiftTopNWinRow *b, int j)
{
	const bool	an = (a->nulls >> j) & 1,
				bn = (b->nulls >> j) & 1;

	if (an != bn)
		return an == k->nulls_first ? -1 : 1;
	if (an)
		return 0;
	return k->desc ? sift_i64_cmp(b->key[j], a->key[j]) : sift_i64_cmp(a->key[j], b->key[j]);
}

static int
keys_cmp(const SiftTournament *t, const SiftTopNWinRow *a, const SiftTopNWinRow *b)
{
	for (int j = 0; j < t->spec.nkeys; j++)
	{
		const int	c = key_cmp(&t->spec.keys[j], a, b, j);

		if (c)
			return c;
	}
	return 0;
}

static int
row_cmp(const SiftTournament *t, const SiftTopNWinRow *a, const SiftTopNWinRow *b)
{
	const int	c = keys_cmp(t, a, b);

	return c ? c : (a->tid > b->tid) - (a->tid < b->tid);
}

static int
row_cmp_arg(const void *a, const void *b, void *arg)
{
	return row_cmp(arg, a, b);
}

/* ---- the bound of a unit against theta ---- */

static void
best_of(const SiftTournKey *k, const SiftTournBound *b, int64 *val, uint8 *prio)
{
	*val = k->desc ? INT64_MAX : INT64_MIN;
	if (!b || !b->known)
		*prio = k->nulls_first ? 2 : 1;
	else if (b->all_null)
		*prio = k->nulls_first ? 2 : 0;
	else
	{
		*val = k->desc ? b->max : b->min;
		*prio = b->has_null && k->nulls_first ? 2 : 1;
	}
}

static uint8
class_of(const SiftTournKey *k, bool is_null)
{
	return is_null ? (k->nulls_first ? 2 : 0) : 1;
}

/* a unit of this class and best value against a row: -1 below it, 0 equal, 1 above */
static int
bound_cmp(const SiftTournKey *k, uint8 prio, int64 val, bool row_null, int64 row_val)
{
	const uint8 row_prio = class_of(k, row_null);

	if (prio != row_prio)
		return prio < row_prio ? -1 : 1;
	if (prio != 1)
		return 0;
	return k->desc ? sift_i64_cmp(val, row_val) : sift_i64_cmp(row_val, val);
}

/* the class and value of a leading key as one integer that grows with the key's rank, 0 = worst possible (used by the participants that share a bound) */
static uint64
goodness(const SiftTournKey *k, uint8 prio, int64 val)
{
	uint64		u;

	if (prio != 1)
		return prio == 2 ? UINT64_MAX : 0;
	u = (uint64) val ^ (UINT64CONST(1) << 63);
	if (!k->desc)
		u = ~u;
	return Max(UINT64CONST(1), Min(u, UINT64_MAX - 1));
}

static Verdict
local_verdict(const SiftTournament *t, const SiftTopNSchedTok *tok)
{
	const SiftTopNWinRow *th = &t->win[0];
	const SiftTournKey *keys = t->spec.keys;
	const Verdict tied = t->spec.with_ties ? V_BEAT : V_CANNOT;
	int			c = bound_cmp(&keys[0], tok->null_prio, tok->best_val, th->nulls & 1, th->key[0]);

	if (c)
		return c < 0 ? V_CANNOT_KEY0 : V_BEAT;
	if (t->spec.nkeys == 1)
		return tied;
	if (tok->tie_prio == SIFT_TOURN_NO_TIE)
		return V_BEAT;
	c = bound_cmp(&keys[1], tok->tie_prio, tok->best_tie, (th->nulls >> 1) & 1, th->key[1]);
	if (c)
		return c < 0 ? V_CANNOT : V_BEAT;
	return t->spec.nkeys > 2 ? V_BEAT : tied;
}

static Verdict
tok_verdict(const SiftTournament *t, const SiftTopNSchedTok *tok)
{
	const uint64 shared = t->queue ? sift_morsel_theta_load(t->queue) : 0;

	if (t->k == 0)
		return V_CANNOT;
	if (shared && goodness(&t->spec.keys[0], tok->null_prio, tok->best_val) < shared)
		return V_CANNOT_KEY0;
	return t->win_len < t->k ? V_BEAT : local_verdict(t, tok);
}

static void
count_pruned(SiftTournament *t, const SiftTopNSchedTok *tok)
{
	if (tok->kind == STOK_PARTITION)
		t->st.partitions_pruned++;
	else if (tok->kind == STOK_PART)
		t->st.parts_pruned++;
	else
		t->st.granules_pruned++;
}

/* ---- the queue of units: the best bound at the root ---- */

static bool
tok_before(SiftTournament *t, const SiftTopNSchedTok *a, const SiftTopNSchedTok *b)
{
	t->st.frontier_comparisons++;
	if (a->null_prio != b->null_prio)
		return a->null_prio > b->null_prio;
	if (a->null_prio == 1 && a->best_val != b->best_val)
		return t->spec.keys[0].desc ? a->best_val > b->best_val : a->best_val < b->best_val;
	if (a->kind != b->kind)
		return a->kind < b->kind;
	return a->part_slot != b->part_slot ? a->part_slot < b->part_slot : a->local_g < b->local_g;
}

void
sift_tourn_page_frontier(SiftTournament *t, uint32 capacity)
{
	sift_phase_visit(sift_resource_id(agg_topn_frontier, tourn_page_frontier_visits, count));
	if (capacity < 4)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("a Top-N frontier needs at least four tokens")));
	t->sched = MemoryContextAlloc(t->cxt, capacity * sizeof(*t->sched));
	t->sched_cap = capacity;
	t->depth = 1;
	t->st.frontier_capacity = capacity;
	t->st.frontier_bytes = GetMemoryChunkSpace(t->sched) + GetMemoryChunkSpace(t);
}

static uint32
frontier_tokens(const SiftTournament *t)
{
	return t->sched_len + t->depth;
}

static void
sched_add(SiftTournament *t, const SiftTopNSchedTok *tok)
{
	SiftTopNSchedTok *heap;
	uint32		i;

	SIFT_INVARIANT(!t->depth || frontier_tokens(t) < t->sched_cap, "Top-N frontier exceeded its token limit");

	if (t->sched_len == t->sched_cap)
	{
		t->sched_cap = t->sched_cap ? t->sched_cap * 2 : 64;
		t->sched = t->sched ? repalloc(t->sched, (Size) t->sched_cap * sizeof(*t->sched)) :
			MemoryContextAlloc(t->cxt, (Size) t->sched_cap * sizeof(*t->sched));
	}
	heap = t->sched + t->sched_base;
	for (i = t->sched_len++ - t->sched_base; i > 0 && tok_before(t, tok, &heap[(i - 1) / 2]); i = (i - 1) / 2)
		heap[i] = heap[(i - 1) / 2];
	heap[i] = *tok;
	t->st.frontier_pushes++;
	t->st.frontier_tokens = Max(t->st.frontier_tokens, frontier_tokens(t));
}

static SiftTopNSchedTok
sched_pop(SiftTournament *t)
{
	SiftTopNSchedTok *heap = t->sched + t->sched_base;
	const uint32 n = --t->sched_len - t->sched_base;
	const SiftTopNSchedTok top = heap[0], last = heap[n];
	uint32		i = 0;

	for (;;)
	{
		uint32		c = 2 * i + 1;

		if (c >= n)
			break;
		if (c + 1 < n && tok_before(t, &heap[c + 1], &heap[c]))
			c++;
		if (!tok_before(t, &heap[c], &last))
			break;
		heap[i] = heap[c];
		i = c;
	}
	if (n)
		heap[i] = last;
	t->st.frontier_pops++;
	return top;
}

bool
sift_tourn_push(SiftTournament *t, SiftTournKind kind, uint32 part_slot, uint32 local_g, uint32 part_idx, const SiftTournBound *k0, const SiftTournBound *k1)
{
	sift_phase_visit(sift_resource_id(agg_topn_execute, tourn_push_visits, count));
	SiftTopNSchedTok tok = {.part_slot = part_slot, .local_g = local_g, .part_idx = part_idx, .kind = (uint8) kind};

	if (t->k == 0)
		return false;
	best_of(&t->spec.keys[0], k0, &tok.best_val, &tok.null_prio);
	if (t->spec.nkeys > 1 && k1 && k1->known)
		best_of(&t->spec.keys[1], k1, &tok.best_tie, &tok.tie_prio);
	else
		tok.tie_prio = SIFT_TOURN_NO_TIE;
	if (tok_verdict(t, &tok) != V_BEAT)
	{
		count_pruned(t, &tok);
		return false;
	}
	sched_add(t, &tok);
	sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), frontier_tokens(t));
	return true;
}

/* ---- the rows kept ---- */

static void
win_up(SiftTournament *t, uint32 i, const SiftTopNWinRow *row)
{
	for (; i > 0 && row_cmp(t, row, &t->win[(i - 1) / 2]) > 0; i = (i - 1) / 2)
		t->win[i] = t->win[(i - 1) / 2];
	t->win[i] = *row;
}

static void
win_down(SiftTournament *t, const SiftTopNWinRow *row)
{
	uint32		i = 0;

	for (;;)
	{
		uint32		c = 2 * i + 1;

		if (c >= t->win_len)
			break;
		if (c + 1 < t->win_len && row_cmp(t, &t->win[c + 1], &t->win[c]) > 0)
			c++;
		if (row_cmp(t, &t->win[c], row) <= 0)
			break;
		t->win[i] = t->win[c];
		i = c;
	}
	t->win[i] = *row;
}

static void
win_add(SiftTournament *t, const SiftTopNWinRow *row)
{
	sift_phase_visit(sift_resource_id(agg_topn_winners, win_add_visits, count));
	if (!t->win)
		t->win = MemoryContextAlloc(t->cxt, (Size) t->k * sizeof(*t->win));
	win_up(t, t->win_len++, row);
}

static void
tie_add(SiftTournament *t, const SiftTopNWinRow *row)
{
	if (t->tie_len >= t->max_tie_rows)
	{
		if (t->tie_spill == NULL)
		{
			MemoryContext old = MemoryContextSwitchTo(t->cxt);

			t->tie_spill = BufFileCreateTemp(false);
			MemoryContextSwitchTo(old);
		}
		BufFileWrite(t->tie_spill, row, sizeof(*row));
		t->tie_spilled++;
		return;
	}
	if (t->tie_len == t->tie_cap)
	{
		t->tie_cap = (uint32) Min(Max((uint64) t->tie_cap * 2, 64), t->max_tie_rows);
		t->tie = t->tie ? repalloc(t->tie, (Size) t->tie_cap * sizeof(*t->tie)) : MemoryContextAlloc(t->cxt, (Size) t->tie_cap * sizeof(*t->tie));
		t->st.tie_bytes = GetMemoryChunkSpace(t->tie);
	}
	t->tie[t->tie_len++] = *row;
}

/* theta moved: the rows that tied the one it left are not ties any more */
static void
tie_reset(SiftTournament *t)
{
	t->tie_len = 0;
	t->tie_spilled = 0;
	if (t->tie_spill)
		BufFileClose(t->tie_spill);
	t->tie_spill = NULL;
}

/* the rows of the file, in the order they were written, to fn: the tournament is done taking rows */
static void
tie_spilled_each(const SiftTournament *t, void (*fn) (void *, const SiftTopNWinRow *), void *arg)
{
	SiftTopNWinRow row;

	if (t->tie_spill == NULL)
		return;
	BufFileSeek(t->tie_spill, 0, 0, SEEK_SET);
	for (uint64 i = 0; i < t->tie_spilled; i++)
	{
		CHECK_FOR_INTERRUPTS();
		BufFileReadExact(t->tie_spill, &row, sizeof(row));
		fn(arg, &row);
	}
}

static void
publish_theta(SiftTournament *t)
{
	const SiftTournKey *k = &t->spec.keys[0];
	const bool	is_null = t->win[0].nulls & 1;

	if (t->queue)
		sift_morsel_theta_raise(t->queue, goodness(k, class_of(k, is_null), t->win[0].key[0]));
}

bool
sift_tourn_offer(SiftTournament *t, const SiftTopNWinRow *row)
{
	SiftTopNWinRow evicted;
	int			c;

	if (t->win_len < t->k)
	{
		win_add(t, row);
		if (t->win_len == t->k)
			publish_theta(t);
		return true;
	}
	if (t->k == 0)
		return false;
	c = keys_cmp(t, row, &t->win[0]);
	if (c > 0 || (c == 0 && !t->spec.with_ties))
		return false;
	if (c == 0)
	{
		tie_add(t, row);
		return true;
	}
	evicted = t->win[0];
	win_down(t, row);
	if (t->spec.with_ties)
	{
		if (keys_cmp(t, &t->win[0], &evicted) == 0)
			tie_add(t, &evicted);
		else
			tie_reset(t);
	}
	publish_theta(t);
	return true;
}

bool
sift_tourn_theta(const SiftTournament *t, int64 *key0, bool *null0)
{
	if (t->k == 0 || t->win_len < t->k)
		return false;
	*key0 = t->win[0].key[0];
	*null0 = t->win[0].nulls & 1;
	return true;
}

static void
offer_cb(void *dst, const SiftTopNWinRow *row)
{
	sift_tourn_offer(dst, row);
}

void
sift_tourn_merge(SiftTournament *dst, const SiftTournament *src)
{
	for (uint32 i = 0; i < src->win_len; i++)
		sift_tourn_offer(dst, &src->win[i]);
	for (uint32 i = 0; i < src->tie_len; i++)
		sift_tourn_offer(dst, &src->tie[i]);
	tie_spilled_each(src, offer_cb, dst);
}

void
sift_tourn_rewind(SiftTournament *t, uint64 skip)
{
	t->result_at = Min((uint64) t->win_len, t->spec.offset + skip);
	if (t->tie_spill != NULL && BufFileSeek(t->tie_spill, 0, 0, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind the Top-N ties file")));
}

void
sift_tourn_finish(SiftTournament *t)
{
	if (t->win_len > 1)
		qsort_arg(t->win, t->win_len, sizeof(*t->win), row_cmp_arg, t);
	sift_tourn_rewind(t, 0);
}

bool
sift_tourn_next(SiftTournament *t, SiftTopNWinRow *row)
{
	uint64		at = t->result_at;

	if (at < t->win_len)
		*row = t->win[at];
	else if ((at -= t->win_len) < t->tie_len)
		*row = t->tie[at];
	else if (at - t->tie_len < t->tie_spilled)
		BufFileReadExact(t->tie_spill, row, sizeof(*row));
	else
		return false;
	t->result_at++;
	return true;
}

/* ---- the tournament ---- */

bool
sift_tourn_step(SiftTournament *t, const SiftTournOps *ops, void *src)
{
	SiftTopNSchedTok tok;
	Verdict		v;

	if (t->sched_len == t->sched_base)
		return false;
	tok = sched_pop(t);
	v = tok_verdict(t, &tok);
	if (v == V_CANNOT_KEY0)
	{
		count_pruned(t, &tok);
		for (uint32 i = t->sched_base; i < t->sched_len; i++)
			count_pruned(t, &t->sched[i]);
		t->sched_len = t->sched_base;
		t->st.early_terminated = t->depth == 0;
		return false;
	}
	if (v == V_CANNOT)
	{
		count_pruned(t, &tok);
		return true;
	}
	switch (tok.kind)
	{
		case STOK_PARTITION:
		case STOK_PART:
			{
				const uint32 base = t->sched_base;

				if (t->depth)
				{
					t->sched_base = t->sched_len;
					t->depth++;
				}
				ops->expand(src, t, &tok);
				if (t->depth)
				{
					Assert(t->sched_len == t->sched_base);
					t->sched_base = base;
					t->depth--;
				}
				break;
			}
		case STOK_KEY_FRONTIER:
			ops->frontier_next(src, t, &tok);
			sift_fallthrough;
		case STOK_GRANULE:
			t->st.granules_scanned++;
			sift_fallthrough;
		default:
			ops->scan(src, t, &tok);
	}
	return true;
}

void
sift_tourn_run(SiftTournament *t, const SiftTournOps *ops, void *src)
{
	sift_progress_value(sift_resource_id(agg_topn_f2_expand, winners_rows, rows), t->win_len);
	while (sift_tourn_step(t, ops, src))
	{
		sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), frontier_tokens(t));
		sift_progress_value(sift_resource_id(agg_topn_f2_expand, winners_rows, rows), t->win_len);
		sift_progress_pass(SIFT_PHASE_agg_topn_f2_expand);
	}
	sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), frontier_tokens(t));
}
