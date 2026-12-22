/*
 * bm25/eval/eval.c - binds SiftQL queries to an index snapshot and evaluates them
 * over the segments' codec cursors.
 *
 * Bind relaxes each query to something the bitmaps can answer exactly or as
 * a superset (phrases), resolves every leaf to dictionary terms per segment
 * and keeps the term infos. The iterator builds a codec cursor tree per
 * segment (OR of a leaf's terms, AND of positives, ANDNOT of the negatives)
 * and merges the segments' superblock groups into heap-ordered pages. The
 * ranker walks the same trees in score-bound order and the count reuses the
 * iterator.
 */
#include "core/host.h"

#include <math.h>

#include "bm25/analyze/analyze.h"
#include "bm25/eval/eval.h"
#include "bm25/eval/int.h"
#include "bm25/prefix.h"
#include "bm25/segment/segment.h"
#include "bm25/wmemo.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/f1/store/store.h"

static EvalNode nothing = {EN_NOTHING, .phrase = -1};
static EvalNode all = {EN_ALL, .phrase = -1};

static SiftIndexState *
state_open(Relation index, MemoryContext mcxt, const SiftDirSnapshot *dir)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	SiftIndexState *st = palloc0(sizeof(SiftIndexState));
	SiftAnalyzerConfig cfg;

	st->index = index;
	st->mcxt = mcxt;
	st->dir = dir ? sift_dir_copy(dir) : sift_dir_read_memo(index);
	sift_analyzer_config_from_index(index, &cfg);
	if (sift_dir_layout_differs(st->dir, cfg.hash))
		sift_lane_layout_error(index, "analyzer options");
	st->nfields = cfg.nfields;
	st->analyzer = sift_analyzer_create(&cfg, mcxt);
	st->priv = palloc0(Max(st->dir->nsegs, 1) * sizeof(SiftSegment *));
	MemoryContextSwitchTo(old);
	return st;
}

SiftIndexState *
sift_state_open_dir(Relation index, MemoryContext mcxt, const SiftDirSnapshot *dir)
{
	return state_open(index, mcxt, dir);
}

SiftIndexState *
sift_state_open(Relation index, MemoryContext mcxt)
{
	return state_open(index, mcxt, NULL);
}

void
sift_state_close(SiftIndexState *st)
{
	SiftSegment **segs = st->priv;

	for (int i = 0; i < st->dir->nsegs; i++)
		if (segs[i])
			sift_seg_close(segs[i]);
}

SiftQuery *
sift_state_query(SiftIndexState *st, const char *q, int len)
{
	return sift_query_analyze(sift_query_parse(q, len), st->analyzer);
}

SiftQuery *
sift_state_query_any(SiftIndexState *st, text *const *texts, int n)
{
	const char **srcs = palloc(n * sizeof(char *));
	int		   *lens = palloc(n * sizeof(int));

	for (int i = 0; i < n; i++)
	{
		srcs[i] = VARDATA_ANY(texts[i]);
		lens[i] = VARSIZE_ANY_EXHDR(texts[i]);
	}
	return sift_query_analyze(sift_query_parse_any(srcs, lens, n), st->analyzer);
}

static SiftQuery *
sift_state_query_src(SiftIndexState *st, const SiftQuerySrc *src)
{
	if (src->any)
		return sift_state_query_any(st, src->texts, src->ntexts);
	return sift_state_query(st, VARDATA_ANY(src->texts[0]), VARSIZE_ANY_EXHDR(src->texts[0]));
}

static SiftSegment *
state_segment(SiftIndexState *st, int i)
{
	SiftSegment **segs = st->priv;

	if (segs[i] == NULL)
	{
		segs[i] = sift_seg_open(st->index, &st->dir->segs[i], st->mcxt);
		sift_sr_release(&segs[i]->sr);
	}
	return segs[i];
}

static EvalNode *
en_make(SiftPlan *p, EvalKind kind, int nchild, EvalNode **child)
{
	EvalNode   *n;

	if (nchild == 1 && kind != EN_NOT)
		return child[0];
	n = MemoryContextAlloc(p->mcxt, sizeof(EvalNode));
	n->kind = kind;
	n->leaf = -1;
	n->nchild = nchild;
	n->child = child;
	n->phrase = -1;
	return n;
}

/* Where a node sits: under a NOT (negative) and on a path of ANDs from the root (required) */
typedef struct Place
{
	bool		positive;
	bool		required;
} Place;

static EvalNode *
en_leaf(SiftPlan *p, const SiftQNode *node, Place at, const SiftQNode *phrase, int field)
{
	EvalNode   *n = en_make(p, EN_LEAF, 0, NULL);

	if (p->nleaves == p->maxleaves)
	{
		p->maxleaves = Max(8, 2 * p->maxleaves);
		SIFT_REGROW_IN(p->mcxt, p->leaves, p->maxleaves * sizeof(EvalLeaf));
	}
	p->leaves[p->nleaves] = (EvalLeaf) {.node = node,.field = field,.scoring = at.positive,.phrase = phrase,
	.optional = -1};
	if (field && at.positive)
		p->fmask |= 1U << (field - 1);
	p->rescore |= phrase && at.positive && !at.required;
	n->leaf = p->nleaves++;
	return n;
}

static EvalNode *
en_not(SiftPlan *p, EvalNode *child)
{
	EvalNode  **kid = MemoryContextAlloc(p->mcxt, sizeof(EvalNode *));

	kid[0] = child;
	return en_make(p, EN_NOT, 1, kid);
}

static EvalNode *
term_leaf(SiftPlan *p, const SiftQNode *n, const char *text, int len, Place at, const SiftQNode *phrase)
{
	SiftQNode  *t = MemoryContextAllocZero(p->mcxt, sizeof(SiftQNode));

	t->kind = SQ_TERM;
	t->boost = n->boost;
	t->text = (char *) text;
	t->textlen = len;
	return en_leaf(p, t, at, phrase, n->field);
}

/*
 * A word of a field, or a prefix of at most prefix_index characters, is one
 * term of the index: [field byte] [SEP] text
 */
static EvalNode *
indexed_leaf(SiftPlan *p, const SiftQNode *n, Place at)
{
	char	   *term = MemoryContextAlloc(p->mcxt, Max(n->textlen + 2, SIFT_MAX_TERM_BYTES + 1));
	int			len = 0;
	EvalNode   *e;

	if (n->kind == SQ_TERM)
		return term_leaf(p, n, term, sift_term_encode_field(term, n->field, n->text, n->textlen), at, NULL);
	if (n->field)
		term[len++] = SIFT_FIELD_BYTE(n->field);
	term[len++] = SIFT_PREFIX_SEP;
	memcpy(term + len, n->text, n->textlen);
	e = term_leaf(p, n, term, len + n->textlen, at, NULL);
	p->leaves[e->leaf].gram = true;
	return e;
}

/* A phrase with more terms than this finds its repeated terms by hash, not by comparing every pair */
#define PHRASE_PAIRWISE_MAX	16

static bool
same_phrase_term(const SiftQNode *n, int i, int j)
{
	return n->termlens[j] == n->termlens[i] && memcmp(n->terms[j], n->terms[i], n->termlens[i]) == 0;
}

/* first[i]: the first term of the phrase equal to term i */
static void
phrase_first_terms(const SiftQNode *n, int *first)
{
	uint32		size = 32,
				mask;
	int		   *slot;

	if (n->nterms <= PHRASE_PAIRWISE_MAX)
	{
		for (int i = 0; i < n->nterms; i++)
			for (first[i] = 0; first[i] < i && !same_phrase_term(n, i, first[i]); first[i]++)
				;
		return;
	}
	while (size < 2 * (uint32) n->nterms)
		size *= 2;
	mask = size - 1;
	slot = palloc0(size * sizeof(int));
	for (int i = 0; i < n->nterms; i++)
	{
		uint32		h = (uint32) sift_term_hash(n->terms[i], n->termlens[i]) & mask;

		while (slot[h] && !same_phrase_term(n, i, slot[h] - 1))
			h = (h + 1) & mask;
		if (slot[h] == 0)
			slot[h] = i + 1;
		first[i] = slot[h] - 1;
	}
	pfree(slot);
}

/*
 * A phrase read as the AND of its distinct terms, each scoring with the
 * phrase's boost
 */
static EvalNode *
relax_phrase(SiftPlan *p, const SiftQNode *n, Place at, bool over, bool positions)
{
	EvalNode  **kids = MemoryContextAlloc(p->mcxt, n->nterms * sizeof(EvalNode *));
	int			nk = 0;
	int		   *leaf = MemoryContextAlloc(p->mcxt, n->nterms * sizeof(int));
	int		   *first = palloc(n->nterms * sizeof(int));
	EvalNode   *and;

	phrase_first_terms(n, first);
	for (int i = 0; i < n->nterms; i++)
	{
		if (first[i] < i)
		{
			leaf[i] = leaf[first[i]];
			continue;
		}
		if (n->field)
		{
			char	   *term = MemoryContextAlloc(p->mcxt, n->termlens[i] + 1);

			kids[nk++] = term_leaf(p, n, term, sift_term_encode_field(term, n->field, n->terms[i], n->termlens[i]), at, n);
		}
		else
			kids[nk++] = term_leaf(p, n, n->terms[i], n->termlens[i], at, n);
		leaf[i] = kids[nk - 1]->leaf;
	}
	pfree(first);
	and = en_make(p, EN_AND, nk, kids);
	if (!positions)
		return and;
	if (p->nphr == p->phrcap)
	{
		p->phrcap = Max(4, 2 * p->phrcap);
		SIFT_REGROW_IN(p->mcxt, p->phr, (Size) p->phrcap * sizeof(PhraseCheck));
	}
	p->phr[p->nphr] = (PhraseCheck) {.nterms = n->nterms,.leaf = leaf,.offs = n->offs,
		.required = at.required,.exclude = !over,.node = and};
	if (!at.required)
	{
		and->phrase = p->nphr;
		for (int i = 0; at.positive && i < n->nterms; i++)
			p->leaves[leaf[i]].optional = p->nphr;
	}
	p->nphr++;
	return and;
}

/*
 * The tree the bitmaps evaluate: over = true yields a superset of the
 * matches (positive phrases become ANDs of their terms), false a subset (a
 * phrase matches nothing). NOT flips the direction, so what a NOT excludes
 * is never more than the exact exclusion. A NOT of nothing is every document,
 * which an AND leaves out and an OR keeps (it matches the documents no leaf hits).
 */
static EvalNode *
relax(SiftPlan *p, const SiftQNode *n, bool over, Place at, bool sure)
{
	EvalNode  **kids;
	EvalNode   *e;
	bool		and = n->kind == SQ_AND,
				any_all = false;
	int			nk = 0;

	check_stack_depth();
	switch (n->kind)
	{
		case SQ_NOTHING:
			return &nothing;
		case SQ_ALL:
			return &all;
		case SQ_NOT:
			e = relax(p, n->child[0], !over, (Place) {false, false}, sure);
			return e->kind == EN_NOTHING ? &all : e->kind == EN_ALL ? &nothing : en_not(p, e);
		case SQ_PHRASE:
			if (sure)
				return over ? relax_phrase(p, n, at, over, false) : &nothing;
			p->recheck |= !(at.required && at.positive);
			return relax_phrase(p, n, at, over, true);
		case SQ_AND:
		case SQ_OR:
			kids = MemoryContextAlloc(p->mcxt, n->nchild * sizeof(EvalNode *));
			for (int i = 0; i < n->nchild; i++)
			{
				e = relax(p, n->child[i], over, (Place) {at.positive, at.required && and}, sure);
				if (e->kind == EN_NOTHING && and)
					return &nothing;
				any_all |= e->kind == EN_ALL;
				if (e->kind != EN_NOTHING && !(e->kind == EN_ALL && and))
					kids[nk++] = e;
			}
			if (nk == 0)
				return and && any_all ? &all : &nothing;
			return en_make(p, and ? EN_AND : EN_OR, nk, kids);
		case SQ_TERM:
		case SQ_PREFIX:
			if (n->kind == SQ_TERM ? n->field : n->gram)
				return indexed_leaf(p, n, at);
			return en_leaf(p, n, at, NULL, n->field);
		default:
			return en_leaf(p, n, at, NULL, n->field);
	}
}

/* Whether the query matches when no posting leaf does. */
static bool
complement_branch(const EvalNode *n)
{
	check_stack_depth();
	switch (n->kind)
	{
		case EN_ALL:
			return true;
		case EN_NOT:
			return !complement_branch(n->child[0]);
		case EN_AND:
		case EN_OR:
			for (int i = 0; i < n->nchild; i++)
				if (complement_branch(n->child[i]) == (n->kind == EN_OR))
					return n->kind == EN_OR;
			return n->kind == EN_AND;
		default:
			return false;
	}
}

static EvalNode *
scoring_root(SiftPlan *p)
{
	EvalNode  **pos = MemoryContextAlloc(p->mcxt, Max(1, p->nleaves) * sizeof(*pos));
	int			n = 0;

	for (int i = 0; i < p->nleaves; i++)
		if (p->leaves[i].scoring && p->leaves[i].node->boost > 0)
		{
			pos[n] = en_make(p, EN_LEAF, 0, NULL);
			pos[n++]->leaf = i;
		}
	return n ? en_make(p, EN_OR, n, pos) : NULL;
}

/*
 * The matches the bitmaps decide without the text: the same relaxation read from below, where a phrase the
 * index cannot decide matches nothing and a NOT excludes the superset of what it names. They are a subset
 * of the matches, so a page's other candidates are the only ones to recheck. NULL when no query has any.
 */
static EvalNode *
sure_tree(SiftPlan *p)
{
	EvalNode  **roots = MemoryContextAlloc(p->mcxt, p->nqueries * sizeof(EvalNode *));
	bool		rescore = p->rescore,
				any = true;

	for (int i = 0; i < p->nqueries; i++)
	{
		roots[i] = relax(p, p->queries[i]->root, false, (Place) {true, true}, true);
		any &= roots[i]->kind != EN_NOTHING;
	}
	p->rescore = rescore;
	return any ? en_make(p, EN_AND, p->nqueries, roots) : NULL;
}

typedef struct Expand
{
	SiftPlan   *plan;
	SiftTermMatcher *matcher;
	SiftQKind	kind;			/* of the leaf */
	SiftSegment *seg;
	SiftSegment *live_in;		/* when set, terms without a live posting in it are skipped */
	LeafTerm   *terms;
	int			n;
	int			cap;
	bool		over;
	int			limit;			/* terms kept before the leaf is over */
	int			min_bound;		/* terms with a smaller bound are left out */
	uint8		left_out;		/* the largest bound of those */
	double		tail_none;		/* a capped prefix: what the terms past the limit add to the estimate */
	double		tail_postings;
	double		tail_terms;
} Expand;

static void
expand_add(Expand *e, const char *term, int len, const SiftTermInfo *info)
{
	LeafTerm   *t;

	if (e->n == e->cap)
	{
		e->cap = Max(4, 2 * e->cap);
		SIFT_REGROW_IN(e->plan->mcxt, e->terms, e->cap * sizeof(LeafTerm));
	}
	t = &e->terms[e->n++];
	*t = (LeafTerm) {.len = len,.info = *info};
	t->term = MemoryContextAlloc(e->plan->mcxt, len);
	memcpy(t->term, term, len);
	if (info->flags & SIFT_TERM_INLINE && info->pos_len > 0)
		t->info.inline_pos = memcpy(MemoryContextAlloc(e->plan->mcxt, info->pos_len), info->inline_pos, info->pos_len);
}

static bool
expand_visit(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	Expand	   *e = arg;
	SiftTermInfo live = *info;

	if ((e->n & 1023) == 0)
		CHECK_FOR_INTERRUPTS();

	if ((len > 0 && term[0] == '\0') || !sift_matcher_match(e->matcher, term, len) || (e->live_in && !sift_seg_term_live(e->live_in, info)))
		return true;
	sift_seg_term_stats(e->seg, &live);
	if (live.max_bound < e->min_bound)
	{
		e->left_out = Max(e->left_out, live.max_bound);
		return true;
	}
	if (e->n == e->limit)
	{
		e->over = true;
		/* an estimate of a prefix reads on, from the dictionary only: the terms it keeps are the first ones, not the typical ones */
		if (!e->plan->capped || e->kind != SQ_PREFIX)
			return false;
		e->tail_none *= 1.0 - Min(1.0, live.ldf / Max((double) e->plan->stats.ndocs, 1.0));
		e->tail_postings += live.ldf;
		e->tail_terms++;
		return true;
	}
	expand_add(e, term, len, &live);
	return true;
}

/* Terms across segments are distinct only once */
static int64
distinct_terms(const SiftPlan *p, const EvalLeaf *l)
{
	LeafTerm  **all;
	int64		n = 0,
				distinct = 0;

	for (int s = 0; s < p->nsegs; s++)
		n += l->nterms[s];
	if (p->nsegs == 1 || n <= sift_max_expansions)
		return n;
	/* check-memory: allow bounded by query leaf expansions across segments */
	all = MemoryContextAllocHuge(CurrentMemoryContext, (Size) n * sizeof(LeafTerm *));
	n = 0;
	for (int s = 0; s < p->nsegs; s++)
		for (int i = 0; i < l->nterms[s]; i++)
			all[n++] = &l->terms[s][i];
	qsort(all, n, sizeof(LeafTerm *), leaf_term_cmp);
	for (int64 i = 0; i < n; i++)
		distinct += i == 0 || leaf_term_cmp(&all[i - 1], &all[i]) != 0;
	pfree(all);
	return distinct;
}

static bool
segment_dirty(const SiftPlan *p, int s)
{
	return (p->seg[s]->entry.flags & SIFT_SEG_DIRTY) != 0;
}

/* The leaf's terms in segment s with a bound of at least min_bound; true when they exceed limit */
static bool
expand_bounded(SiftPlan *p, EvalLeaf *l, int s, bool live_only, int limit, int min_bound, uint8 *left_out)
{
	SiftSegment *seg = p->seg[s];
	Expand		e = {.plan = p, .matcher = l->m, .kind = l->node->kind, .seg = seg, .live_in = live_only ? seg : NULL,
					 .limit = limit, .min_bound = min_bound, .tail_none = 1.0};
	SiftTermInfo info;

	if (l->m == NULL)
	{
		if (sift_seg_lookup(seg, l->node->text, l->node->textlen, &info))
			expand_add(&e, l->node->text, l->node->textlen, &info);
	}
	else
		sift_dict_scan_matcher(seg->dict, l->m, expand_visit, &e);
	sift_sr_release(&seg->sr);
	l->nterms[s] = e.n;
	l->terms[s] = e.terms;
	l->tail_none *= e.tail_none;
	l->tail_postings += e.tail_postings;
	l->tail_terms += e.tail_terms;
	if (left_out)
		*left_out = e.left_out;
	return e.over;
}

/* The leaf's terms in segment s; true when they exceed sift.max_expansions */
static bool
expand_segment(SiftPlan *p, EvalLeaf *l, int s, bool live_only, int limit)
{
	return expand_bounded(p, l, s, live_only, limit, 0, NULL);
}

bool
expand_tail(SiftPlan *p, EvalLeaf *l, int s, int limit, int min_bound, uint8 *left_out)
{
	return expand_bounded(p, l, s, segment_dirty(p, s), limit, min_bound, left_out);
}

/* Expands again without the terms of vacuumed docs; false when no segment has any */
static bool
expand_live(SiftPlan *p, EvalLeaf *l, int limit)
{
	bool		any = false;

	for (int s = 0; s < p->nsegs; s++)
		if (segment_dirty(p, s))
		{
			expand_segment(p, l, s, true, limit);
			any = true;
		}
	return any;
}

static int64
leaf_term_count(const SiftPlan *p, const EvalLeaf *l)
{
	int64		n = 0;

	for (int s = 0; s < p->nsegs; s++)
		n += l->nterms[s];
	return n;
}

/*
 * True when leaf l is inside a top-level EN_AND with a selective required plain-term sibling
 * (already resolved before matcher leaves), so keeping > WIDE_TOP_MAX separate cursors would
 * re-scan dictionary blocks and posting blobs instead of using a superblock-pruned cached union.
 */
static bool
conj_selective_sibling(const SiftPlan *p, const EvalLeaf *l)
{
	if (p->root == NULL || p->root->kind != EN_AND || p->nsegs == 0)
		return false;
	for (int c = 0; c < p->root->nchild; c++)
	{
		const EvalNode *ch = p->root->child[c];
		const EvalLeaf *sib;
		uint64		df = 0;
		bool		multi_sb = false;

		if (ch->kind != EN_LEAF)
			continue;
		sib = &p->leaves[ch->leaf];
		if (sib == l || sib->node->kind != SQ_TERM)
			continue;
		for (int s = 0; s < p->nsegs; s++)
		{
			if (sib->nterms[s] == 0)
				return true;
			df += sib->terms[s][0].info.df;
			multi_sb |= p->seg[s]->hdr->sb_hi > p->seg[s]->hdr->sb_lo;
		}
		if (multi_sb && df <= Max(p->seg_ndocs / 16, (uint64) 1))
			return true;
	}
	return false;
}

/*
 * A dictionary keeps the terms of vacuumed docs until its segment is rewritten.
 * They match nothing, so the limit applies to terms with a live posting;
 * a leaf over sift.max_expansions or the global plan expansion budget widens.
 */
static void
resolve_leaf(SiftPlan *p, EvalLeaf *l)
{
	const SiftQNode *node = l->node;
	const int	rem = p->exp_budget > p->exp_used ? p->exp_budget - p->exp_used : 0;
	bool		conj_narrow;
	int			leaf_lim,
				lim;
	bool		over,
				hit_plan;

	l->m = node->kind == SQ_TERM ? NULL : sift_matcher_create(node);
	if (l->m == NULL)
		l->hash = sift_term_hash(node->text, node->textlen);
	conj_narrow = l->m != NULL && !p->capped && l->phrase == NULL && conj_selective_sibling(p, l);
	leaf_lim = conj_narrow ? Min(sift_max_expansions, WIDE_TOP_MAX) : sift_max_expansions;
	lim = l->m == NULL ? sift_max_expansions : Min(leaf_lim, rem);
	over = l->m != NULL && !p->capped && lim == 0 && p->nsegs > 0;
	hit_plan = over;
	l->nterms = MemoryContextAllocZero(p->mcxt, p->nsegs * sizeof(int));
	l->terms = MemoryContextAllocZero(p->mcxt, p->nsegs * sizeof(LeafTerm *));
	l->tail_none = 1.0;

	/* Probe backend wide memo / prefix union cache before scanning the dictionary. */
	if (l->m != NULL && !p->capped && l->phrase == NULL && !over && p->nsegs > 0)
	{
		char		key[SIFT_PREFIX_KEY_MAX];
		int			keylen = tail_wide_key(node, key);

		if (keylen > 0)
		{
			if (p->scoring && !p->recheck && l->scoring)
			{
				if (sift_wide_memo_check(p, key, keylen, lim))
				{
					tail_defer_leaf(p, l);
					return;
				}
			}
			else
			{
				bool		all_cached = true;

				for (int s = 0; s < p->nsegs && all_cached; s++)
				{
					uint32		sb_lo,
								sb_hi;

					tail_conj_sb_span(p, l, s, &sb_lo, &sb_hi);
					if (sb_lo <= sb_hi &&
						!sift_prefix_cache_has(p->seg[s], key, keylen, p->scoring && l->scoring, 0, sb_lo, sb_hi, lim))
						all_cached = false;
				}
				if (all_cached)
				{
					tail_widen_leaf(p, l);
					return;
				}
			}
		}
	}

	for (int s = 0; s < p->nsegs && !over; s++)
	{
		CHECK_FOR_INTERRUPTS();
		over = expand_segment(p, l, s, false, lim) && l->m != NULL && !p->capped &&
			   (!segment_dirty(p, s) || expand_segment(p, l, s, true, lim));
	}
	if (l->m != NULL && !p->capped && !over && distinct_terms(p, l) > lim)
		over = !expand_live(p, l, lim) || distinct_terms(p, l) > lim;
	if (over && lim < leaf_lim)
		hit_plan = true;
	if (l->m != NULL && !over)
	{
		const int64 added = leaf_term_count(p, l);

		if (!p->capped && added > rem)
			over = hit_plan = true;
		else
			p->exp_used += (int) Min(added, (int64) rem);
	}
	if (over && p->scoring && !p->recheck && l->scoring && l->phrase == NULL && !hit_plan)
		tail_defer_leaf(p, l);
	else if (over)
		tail_widen_leaf(p, l);
}

/*
 * The live docs and tokens of the immutable segments, which every participant of a parallel scan takes from the one that
 * exported the bind: a VACUUM running meanwhile must not give the workers other statistics than the leader's
 */
static void
bind_segment_totals(SiftPlan *p, const void *shared)
{
	if (shared)
	{
		const SharedBind *h = shared;

		p->seg_ndocs = h->seg_ndocs;
		p->seg_sum_dl = h->seg_sum_dl;
	}
	else
		for (int s = 0; s < p->nsegs; s++)
		{
			uint64		n,
						sum;

			sift_seg_live_totals(p->seg[s], &n, &sum);
			p->seg_ndocs += n;
			p->seg_sum_dl += sum;
			sift_sr_release(&p->seg[s]->sr);
		}
	p->stats.ndocs = p->seg_ndocs;
	p->stats.avgdl = p->seg_sum_dl;
}

typedef struct PhraseOrder
{
	const uint64 *df;
	const int  *leaf;
} PhraseOrder;

/* Terms by ascending df of their leaf, equal dfs by position in the phrase */
static int
phrase_order_cmp(const void *a, const void *b, void *arg)
{
	const PhraseOrder *po = arg;
	int			x = *(const int *) a,
				y = *(const int *) b;
	uint64		dx = po->df[po->leaf[x]],
				dy = po->df[po->leaf[y]];

	if (dx != dy)
		return dx < dy ? -1 : 1;
	return x < y ? -1 : x > y;
}

/* Orders the terms of every phrase by df over the segments and finds where the positions decide */
static void
phrase_prepare(SiftPlan *p)
{
	uint64	   *df = MemoryContextAllocZero(p->mcxt, Max(p->nleaves, 1) * sizeof(uint64));
	bool	   *seen = palloc0(Max(p->nleaves, 1) * sizeof(bool));

	if (p->nphr == 0)
	{
		pfree(seen);
		return;
	}
	p->pleaf = MemoryContextAlloc(p->mcxt, p->nleaves * sizeof(int));
	for (int i = 0; i < p->nphr; i++)
		for (int j = 0; j < p->phr[i].nterms; j++)
		{
			int			leaf = p->phr[i].leaf[j];

			if (df[leaf] == 0)
				for (int s = 0; s < p->nsegs; s++)
					df[leaf] += p->leaves[leaf].nterms[s] ? p->leaves[leaf].terms[s][0].info.df : 0;
			if (!seen[leaf] && p->phr[i].required)
				p->pleaf[p->npleaf++] = leaf;
			seen[leaf] |= p->phr[i].required;
		}
	/* check-memory: allow bounded by query phrases times segments */
	p->phok = MemoryContextAllocHuge(p->mcxt, Max((Size) p->nsegs * (Size) p->nphr, 1) * sizeof(bool));
	p->segheap = MemoryContextAllocZero(p->mcxt, Max(p->nsegs, 1) * sizeof(bool));
	for (int i = 0; i < p->nphr; i++)
	{
		PhraseCheck *ph = &p->phr[i];

		ph->order = MemoryContextAlloc(p->mcxt, ph->nterms * sizeof(int));
		for (int j = 0; j < ph->nterms; j++)
		{
			int			k = j;

			if (ph->nterms > PHRASE_PAIRWISE_MAX)
			{
				ph->order[j] = j;
				continue;
			}
			for (; k > 0 && df[ph->leaf[ph->order[k - 1]]] > df[ph->leaf[j]]; k--)
				ph->order[k] = ph->order[k - 1];
			ph->order[k] = j;
		}
		if (ph->nterms > PHRASE_PAIRWISE_MAX)
		{
			PhraseOrder po = {df, ph->leaf};

			qsort_arg(ph->order, ph->nterms, sizeof(int), phrase_order_cmp, &po);
		}
		for (int s = 0; s < p->nsegs; s++)
		{
			bool		ok = true;

			for (int j = 0; j < ph->nterms; j++)
			{
				const EvalLeaf *l = &p->leaves[ph->leaf[j]];

				ok &= l->nterms[s] == 0 || (l->terms[s][0].info.flags & SIFT_TERM_POS) != 0;
			}
			p->phok[(Size) s * p->nphr + i] = ok;
			p->segheap[s] |= !ok;
		}
	}
	p->heap |= p->wbuf_heap;
	for (int s = 0; s < p->nsegs; s++)
		p->heap |= p->segheap[s];
	pfree(seen);
}

static SiftPlan *
plan_bind(SiftIndexState *st, SiftQuery **queries, int nqueries, int flags, const void *shared, const SiftTidBridge *bridge)
{
	SiftPlan   *p = MemoryContextAllocZero(st->mcxt, sizeof(SiftPlan));
	EvalNode  **roots = MemoryContextAlloc(st->mcxt, nqueries * sizeof(EvalNode *));
	const int	max_leaves = (int) sift_limit(query_leaves, SIFT_MAX_LEAVES);
	int			total_q_leaves = 0;

	for (int i = 0; i < nqueries; i++)
		if ((total_q_leaves += queries[i]->nleaves) > max_leaves)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("sift query exceeds %d terms", max_leaves),
							errhint("Search fewer terms or split the query.")));
	p->st = st;
	p->exp_budget = (int) sift_limit(plan_expansions, SIFT_PLAN_MAX_EXPANSIONS);
	sift_plan_set_tidbridge(p, bridge);
	p->queries = queries;
	p->nqueries = nqueries;
	p->mcxt = st->mcxt;
	p->nfields = st->nfields;
	p->segno = MemoryContextAlloc(st->mcxt, Max(st->dir->nsegs, 1) * sizeof(int));
	p->wbufno = MemoryContextAlloc(st->mcxt, Max(st->dir->nsegs, 1) * sizeof(int));
	for (int i = 0; i < st->dir->nsegs; i++)
	{
		if (st->dir->segs[i].kind != SIFT_SEG_IMMUTABLE)
		{
			p->wbufno[p->nwbuf++] = i;
			continue;
		}
		p->segno[p->nsegs++] = i;
	}
	p->stats.nwbuf = p->nwbuf;
	p->capped = (flags & SIFT_BIND_CAPPED) != 0;
	p->no_reads = (flags & SIFT_BIND_NO_READS) != 0;
	p->scoring = (flags & SIFT_BIND_SCORE) != 0;
	p->seg = MemoryContextAlloc(st->mcxt, Max(p->nsegs, 1) * sizeof(SiftSegment *));
	for (int s = 0; s < p->nsegs; s++)
		p->seg[s] = state_segment(st, p->segno[s]);
	bind_segment_totals(p, shared);

	for (int i = 0; i < nqueries; i++)
	{
		roots[i] = relax(p, queries[i]->root, true, (Place) {true, true}, false);
		p->recheck |= p->rescore;
		if (roots[i]->kind == EN_NOTHING)
		{
			p->root = roots[i];
			bind_stats(p, 0, 0);
			return p;
		}
	}
	p->root = en_make(p, EN_AND, nqueries, roots);
	p->complement = complement_branch(p->root);
	if (p->recheck && !p->scoring)
		p->sure = sure_tree(p);
	/* Resolve plain terms first so conjunctive AND siblings can narrow matcher leaves. */
	for (int i = 0; i < p->nleaves; i++)
		if (p->leaves[i].node->kind == SQ_TERM)
			resolve_leaf(p, &p->leaves[i]);
	for (int i = 0; i < p->nleaves; i++)
		if (p->leaves[i].node->kind != SQ_TERM)
			resolve_leaf(p, &p->leaves[i]);
	bind_field_totals(p, shared);
	if (shared)
		import_wbuf(p, shared);
	else
		bind_wbuf(p);
	phrase_prepare(p);
	if (p->scoring && p->complement)
		p->score_root = scoring_root(p);
	if (p->scoring)
	{
		bind_scoring(p);
		if (!shared)
			score_wbuf(p);
	}
	return p;
}

SiftPlan *
sift_plan_bind(SiftIndexState *st, SiftQuery **queries, int nqueries, int flags)
{
	return plan_bind(st, queries, nqueries, flags, NULL, NULL);
}

SiftPlan *
sift_plan_bind_bridge(SiftIndexState *st, SiftQuery **queries, int nqueries, int flags, const SiftTidBridge *bridge)
{
	return plan_bind(st, queries, nqueries, flags, NULL, bridge);
}

SiftPlan *
sift_plan_bind_shared(SiftIndexState *st, SiftQuery **queries, int nqueries, int flags, const void *shared)
{
	return plan_bind(st, queries, nqueries, flags, shared, NULL);
}

/*
 * Reads the term blobs of every leaf in every segment as one plan, before the cursors open them one by one: the segments of an index share
 * its relation, so what a cold query asks of the device is one wave of reads where each (segment, term) was a wait of its own. Blobs a
 * query kept in memory, inline terms and the terms of a wide prefix (already in memory) are left out.
 */
void
sift_plan_prefetch_blobs(const SiftPlan *plan)
{
	SiftMultiRange *r;
	Size		n = 0,
				cap = 0;

	for (int i = 0; i < plan->nleaves; i++)
		for (int s = 0; s < plan->nsegs; s++)
			cap += plan->leaves[i].nterms[s];
	if (cap < 2)
		return;
	/* check-memory: allow bounded by query leaf term blobs across segments */
	r = MemoryContextAllocHuge(CurrentMemoryContext, cap * sizeof(SiftMultiRange));
	for (int i = 0; i < plan->nleaves; i++)
		for (int s = 0; s < plan->nsegs; s++)
			for (int j = 0; j < plan->leaves[i].nterms[s]; j++)
			{
				const LeafTerm *t = &plan->leaves[i].terms[s][j];
				uint64		off,
							len;

				if (t->blob == NULL && sift_post_blob_range(&t->info, &off, &len) && !sift_post_blob_cached(&plan->seg[s]->sr, &t->info))
					r[n++] = (SiftMultiRange) {&plan->seg[s]->sr, off, len};
			}
	if (n > 1)
		for (Size off = 0; off < n; off += PG_INT32_MAX)
			sift_sr_prefetch_multi(r + off, (int) Min(n - off, (Size) PG_INT32_MAX));
	pfree(r);
}

const SiftPlanStats *sift_plan_stats(const SiftPlan *plan) { return &plan->stats; }
void sift_plan_set_filter(SiftPlan *plan, const SiftFilter *filter) { plan->filter = filter; }

void
sift_plan_set_tidbridge(SiftPlan *plan, const SiftTidBridge *bridge)
{
	Assert(bridge == NULL || bridge->finalized);
	plan->bridge = bridge;
}

void sift_plan_set_attrs(SiftPlan *plan, const SiftAttrTest *tests, int n) { plan->attrs = tests; plan->nattrs = n; }

typedef struct Estimate
{
	double		postings;
	double		terms;
	double		range_terms;
} Estimate;

static double
leaf_prob(const SiftPlan *p, const EvalLeaf *l, Estimate *est)
{
	double		none = 1.0,
				ndocs = Max(p->stats.ndocs, 1);

	for (int s = 0; s < p->nsegs; s++)
	{
		for (int i = 0; i < l->nterms[s]; i++)
		{
			none *= 1.0 - Min(1.0, l->terms[s][i].info.ldf / ndocs);
			est->postings += l->terms[s][i].info.ldf;
			est->terms++;
		}
		est->range_terms += Max(l->nterms[s] - 1, 0);
	}
	est->postings += l->tail_postings;
	est->terms += l->tail_terms;
	est->range_terms += l->tail_terms;
	return 1.0 - none * l->tail_none;
}

static double
node_prob(const SiftPlan *p, const EvalNode *n, Estimate *est)
{
	double		prob = n->kind == EN_AND ? 1.0 : 0.0;

	check_stack_depth();
	switch (n->kind)
	{
		case EN_NOTHING:
			return 0.0;
		case EN_ALL:
			return 1.0;
		case EN_LEAF:
			return leaf_prob(p, &p->leaves[n->leaf], est);
		case EN_NOT:
			return 1.0 - node_prob(p, n->child[0], est);
		case EN_AND:
			for (int i = 0; i < n->nchild; i++)
				prob *= node_prob(p, n->child[i], est);
			return prob;
		case EN_OR:
			for (int i = 0; i < n->nchild; i++)
				prob = 1.0 - (1.0 - prob) * (1.0 - node_prob(p, n->child[i], est));
			return prob;
	}
	return 0.0;
}

uint32 sift_plan_dir_version(const SiftPlan *p) { return p->st->dir->version; }
double sift_plan_docs(const SiftPlan *p) { Estimate e = {0}; return node_prob(p, p->root, &e) * p->stats.ndocs; }
double sift_plan_est_postings(const SiftPlan *plan) { Estimate e = {0}; node_prob(plan, plan->root, &e); return e.postings; }

void
sift_eval_estimate_src(Relation index, const SiftQuerySrc *srcs, int nqueries, SiftEstimate *est)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift estimate");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftIndexState *st = sift_state_open(index, cx);
	SiftQuery **q = palloc(nqueries * sizeof(SiftQuery *));
	SiftPlan   *p;
	Estimate	e = {0};

	for (int i = 0; i < nqueries; i++)
		q[i] = sift_state_query_src(st, &srcs[i]);
	p = sift_plan_bind(st, q, nqueries, SIFT_BIND_CAPPED);
	est->docs = node_prob(p, p->root, &e) * p->stats.ndocs;
	est->postings = e.postings;
	est->terms = e.terms;
	est->range_terms = e.range_terms;
	est->ndocs = p->stats.ndocs;
	sift_state_close(st);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}
