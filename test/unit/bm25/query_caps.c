/*
 * test/unit/bm25/query_caps.c - BM25 query & plan expansion boundary tests:
 *   1. SIFT_MAX_LEAVES closed in sift_query_weigh() across 14 weighted fields (at_limit vs over_limit).
 *   2. SIFT_QUERY_ANY_MAX_BYTES aggregate byte limit in sift_query_parse_any() (at_limit vs over_limit).
 *   3. SIFT_PLAN_MAX_EXPANSIONS global budget across resolve_leaf() / plan_bind() (at_limit vs over_limit + bounded growth).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "core/limits.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/query/query.c"
#include "bm25/query/analyze.c"
#include "bm25/eval/eval.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
int			sift_max_expansions = 1000;
volatile sig_atomic_t InterruptPending = 0;

bool
pg_verify_mbstr(int encoding, const char *mbstr, int len, bool noError)
{
	(void) encoding;
	(void) mbstr;
	(void) len;
	(void) noError;
	return true;
}

void
check_stack_depth(void)
{
}

List *
lappend(List *list, void *datum)
{
	if (list == NIL)
	{
		list = palloc0(sizeof(List));
		list->type = T_List;
		list->max_length = 8;
		list->elements = palloc(list->max_length * sizeof(ListCell));
	}
	else if (list->length >= list->max_length)
	{
		list->max_length *= 2;
		list->elements = repalloc(list->elements, list->max_length * sizeof(ListCell));
	}
	list->elements[list->length++].ptr_value = datum;
	return list;
}

void
list_free(List *list)
{
	if (list != NIL)
	{
		if (list->elements != list->initial_elements)
			pfree(list->elements);
		pfree(list);
	}
}

void
sift_codec_corrupt(const char *what)
{
	ereport(ERROR, (errcode(ERRCODE_DATA_CORRUPTED), errmsg("corrupt codec: %s", what)));
}

static void
reset_limits(void)
{
	sift_limit_eff[SIFT_LIM_query_leaves] = SIFT_MAX_LEAVES;
	sift_limit_eff[SIFT_LIM_query_bytes] = SIFT_QUERY_MAX_BYTES;
	sift_limit_eff[SIFT_LIM_query_any_bytes] = SIFT_QUERY_ANY_MAX_BYTES;
	sift_limit_eff[SIFT_LIM_query_depth] = SIFT_MAX_DEPTH;
	sift_limit_eff[SIFT_LIM_phrase_terms] = SIFT_MAX_PHRASE;
	sift_limit_eff[SIFT_LIM_boost] = SIFT_MAX_BOOST;
	sift_limit_eff[SIFT_LIM_regex_bytes] = SIFT_MAX_REGEX_BYTES;
	sift_limit_eff[SIFT_LIM_plan_expansions] = SIFT_PLAN_MAX_EXPANSIONS;
}

typedef struct WeighArg
{
	SiftQuery  *raw;
	int			nf;
	const char *const *names;
	const double *weights;
} WeighArg;

static void
do_weigh(void *arg)
{
	WeighArg   *a = arg;

	(void) sift_query_weigh(a->raw, a->nf, a->names, a->weights);
}

static void
test_weigh_max_leaves(void)
{
	enum { NF = 14 };
	const char *names[NF] = {"f0", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12", "f13"};
	double		weights[NF];
	StringInfoData buf;
	SiftQuery  *q;

	for (int i = 0; i < NF; i++)
		weights[i] = 1.0;

	/* Lowered limit: 28 = 2 * 14 passes, 3 * 14 = 42 fails */
	reset_limits();
	sift_limit_eff[SIFT_LIM_query_leaves] = 28;
	q = sift_query_parse("t1 OR t2", 8);
	SIFT_CHECK(pgshim_try(do_weigh, &(WeighArg) {q, NF, names, weights}));
	SIFT_CHECK(q->nleaves == 28);
	q = sift_query_parse("t1 OR t2 OR t3", 14);
	SIFT_CHECK(!pgshim_try(do_weigh, &(WeighArg) {q, NF, names, weights}));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED);
	pgshim_reset();

	/* Full default SIFT_MAX_LEAVES (65535): 4681 * 14 = 65534 passes, 4682 * 14 = 65548 fails */
	reset_limits();
	initStringInfo(&buf);
	for (int i = 0; i < 4681; i++)
		appendStringInfo(&buf, "%sw%d", i ? " " : "", i);
	q = sift_query_parse(buf.data, buf.len);
	SIFT_CHECK(pgshim_try(do_weigh, &(WeighArg) {q, NF, names, weights}));
	SIFT_CHECK(q->nleaves == 4681 * NF);

	appendStringInfoString(&buf, " extra");
	q = sift_query_parse(buf.data, buf.len);
	SIFT_CHECK(!pgshim_try(do_weigh, &(WeighArg) {q, NF, names, weights}));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED);
	pgshim_reset();
}

typedef struct AnyArg
{
	const char *const *srcs;
	const int  *lens;
	int			n;
} AnyArg;

static void
do_parse_any(void *arg)
{
	AnyArg	   *a = arg;

	(void) sift_query_parse_any(a->srcs, a->lens, a->n);
}

static void
test_parse_any_bytes_cap(void)
{
	const char *ok_srcs[2] = {"abcdefghij", "klmnopqrst"};
	const int	ok_lens[2] = {10, 10};
	const char *over_srcs[2] = {"abcdefghij", "klmnopqrstu"};
	const int	over_lens[2] = {10, 11};

	reset_limits();
	sift_limit_eff[SIFT_LIM_query_any_bytes] = 20;
	SIFT_CHECK(pgshim_try(do_parse_any, &(AnyArg) {ok_srcs, ok_lens, 2}));
	SIFT_CHECK(!pgshim_try(do_parse_any, &(AnyArg) {over_srcs, over_lens, 2}));
	SIFT_CHECK(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED);
	pgshim_reset();
}

static SiftTermMatcher *stub_matcher = (SiftTermMatcher *) 1;
static int	widen_calls;

SiftTermMatcher *
sift_matcher_create(const SiftQNode *n)
{
	(void) n;
	return stub_matcher;
}

void
sift_matcher_bounds(const SiftTermMatcher *m, const char **lo, int *lolen, const char **hi, int *hilen)
{
	(void) m;
	*lo = "";
	*lolen = 0;
	*hi = "";
	*hilen = 0;
}

bool
sift_matcher_skips(const SiftTermMatcher *m)
{
	(void) m;
	return false;
}

bool
sift_matcher_match(const SiftTermMatcher *m, const char *term, int len)
{
	(void) m;
	(void) term;
	(void) len;
	return true;
}

void
sift_dict_scan_matcher(SiftDict *dict, SiftTermMatcher *matcher, SiftDictVisit visit, void *arg)
{
	static const char *const terms[4] = {"t0", "t1", "t2", "t3"};
	SiftTermInfo info = {.df = 10, .ldf = 10, .max_bound = 1};

	(void) dict;
	(void) matcher;
	for (int i = 0; i < 4; i++)
		if (!visit(arg, terms[i], 2, &info))
			break;
}

void
sift_seg_term_stats(SiftSegment *seg, SiftTermInfo *info)
{
	(void) seg;
	(void) info;
}

void
sift_sr_release(SiftStreamReader *sr)
{
	(void) sr;
}

void
tail_widen_leaf(SiftPlan *p, EvalLeaf *l)
{
	(void) p;
	widen_calls++;
	l->wide = "x";
	l->widelen = 1;
	l->nterms[0] = 0;
}

void
tail_defer_leaf(SiftPlan *p, EvalLeaf *l)
{
	(void) p;
	l->deferred = true;
}

int
tail_wide_key(const SiftQNode *n, char *buf)
{
	(void) n;
	(void) buf;
	return 0;
}

void
tail_conj_sb_span(SiftPlan *p, const EvalLeaf *l, int s, uint32 *lo_out, uint32 *hi_out)
{
	(void) p;
	(void) l;
	(void) s;
	*lo_out = 0;
	*hi_out = UINT32_MAX;
}

bool
sift_wide_memo_check(const SiftPlan *p, const char *key, int keylen, int lim)
{
	(void) p;
	(void) key;
	(void) keylen;
	(void) lim;
	return false;
}

bool
sift_prefix_cache_has(const SiftSegment *seg, const char *key, int keylen, bool scoring,
					  int min_bound, uint32 sb_lo, uint32 sb_hi, int lim)
{
	(void) seg;
	(void) key;
	(void) keylen;
	(void) scoring;
	(void) min_bound;
	(void) sb_lo;
	(void) sb_hi;
	(void) lim;
	return false;
}

static int
count_kept_terms(int n_wild_leaves, int budget)
{
	SiftSegHeaderData hdr = {0};
	SiftSegment seg = {.hdr = &hdr};
	SiftSegment *segs[1] = {&seg};
	SiftPlan	p = {.mcxt = CurrentMemoryContext, .nsegs = 1, .seg = segs, .exp_budget = budget};
	int			kept = 0;

	widen_calls = 0;
	for (int i = 0; i < n_wild_leaves; i++)
	{
		SiftQNode	node = {.kind = SQ_WILDCARD, .text = "t*", .textlen = 2};
		EvalLeaf	l = {.node = &node};

		resolve_leaf(&p, &l);
		kept += l.nterms[0];
	}
	return kept;
}

static void
test_plan_expansion_budget(void)
{
	int			kept_n,
				kept_4n;

	reset_limits();
	sift_max_expansions = 100;

	/* At limit (8 terms across 2 wildcard leaves): neither widens */
	kept_n = count_kept_terms(2, 8);
	SIFT_CHECKF(kept_n == 8 && widen_calls == 0, "expected 8 kept and 0 widen, got %d / %d", kept_n, widen_calls);

	/* Budget = 6 with 2 leaves of 4 terms each: leaf 0 keeps 4, leaf 1 hits budget (rem=2 < 4) and widens */
	kept_n = count_kept_terms(2, 6);
	SIFT_CHECKF(kept_n == 4 && widen_calls == 1, "expected 4 kept and 1 widen, got %d / %d", kept_n, widen_calls);

	/* Scale 4N (8 leaves vs 2 leaves) stays bounded under budget = 8 */
	kept_n = count_kept_terms(2, 8);
	kept_4n = count_kept_terms(8, 8);
	SIFT_CHECKF(kept_4n <= 8 && widen_calls == 6 && kept_4n <= 2 * kept_n,
				"4N kept terms (%d) must stay capped at budget 8 (widen=%d)", kept_4n, widen_calls);
	pgshim_reset();
}

int
main(void)
{
	test_weigh_max_leaves();
	test_parse_any_bytes_cap();
	test_plan_expansion_budget();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
bool sift_seg_lookup(SiftSegment *seg, const char *term, int len, SiftTermInfo *info) { pgshim_unreached("sift_seg_lookup"); }
bool sift_seg_term_live(SiftSegment *seg, const SiftTermInfo *info) { pgshim_unreached("sift_seg_term_live"); }
