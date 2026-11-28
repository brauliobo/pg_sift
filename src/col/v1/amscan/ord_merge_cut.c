/*
 * col/v1/amscan/ord_merge_cut.c - the cut of an OFFSET over the merge of the global order (col/v1/amscan/ord_merge.h, sift_ordm_skip): the entries at the front of every source that are
 * certainly among the first k of the scan are taken off without their keys, those of rows the heap need not confirm counted, the others listed for the caller to confirm.
 */
#include "postgres.h"

#include "col/am.h"
#include "col/v1/amscan/ord_merge_int.h"
#include "core/limits.h"

/* The cut is taken again while this many rows of the OFFSET are left to take, at most this many times */
#define GORD_SKIP_LEFT		32
#define GORD_SKIP_PASSES	3

/* An OFFSET of a text key shorter than this is walked: the cut below costs about as many string fetches as the walk of 2,000 entries */
#define GORD_TEXT_SKIP_MIN	2048

/* The cut of an OFFSET counts the entries of the whole range: the ends the cursors did not seek are sought now */
static void
seek_far(SiftOrdMerge *g)
{
	for (int i = 0; i < g->ncur; i++)
	{
		OrdMergeCur *c = g->cur[i];

		if (!c->lazy)
			continue;
		c->lazy = false;
		if (g->desc)
			c->vs = sift_col_gorder_seek(g->src, c->src, g->leaf, c->vs, c->ve, g->far, false, NULL);
		else
			c->ve = sift_col_gorder_seek(g->src, c->src, g->leaf, c->vs, c->ve, g->far, true, NULL);
	}
}

/* The sum over the cursors of how many of their entries possibly come before v in the scan: the entries a scan that skips the n first cannot reach all of if this is at most n */
static bool
skip_count(SiftOrdMerge *g, int64 v, uint32 k, uint32 *clo)
{
	uint64		total = 0;

	for (int i = 0; i < g->ncur; i++)
	{
		OrdMergeCur *c = g->cur[i];
		uint32		lo,
					hi;

		/* a source that cannot say may have all its entries before v, and none of them is taken off */
		if (!sift_col_gorder_before(g->src, c->src, g->leaf, c->vs, c->ve, v, g->desc, &lo, &hi, c->buf))
			lo = 0, hi = c->ve - c->vs;
		total += hi;
		if (clo != NULL)
			clo[i] = lo;
	}
	return total <= k;
}

/* How many entries of the cursor come before the string s in the scan: the strings below it (ascending), above it (descending) */
static uint32
cur_before_str(const SiftOrdMerge *g, const OrdMergeCur *c, const char *s, uint32 len)
{
	uint32		rank = sift_col_gorder_strrank(g->src, c->src, g->leaf, s, len, g->desc);
	uint32		pos = sift_col_gorder_seek(g->src, c->src, g->leaf, c->vs, c->ve, rank, false, NULL);

	return g->desc ? c->ve - pos : pos - c->vs;
}

/* The string of the m-th entry of the cursor in the order of the scan, in str */
static uint32
cur_nth_str(SiftOrdMerge *g, OrdMergeCur *c, uint32 m, char *str)
{
	int64		key;
	uint64		addr;
	uint32		len;
	const char *s;

	cur_at(g, c, g->desc ? c->ve - 1 - m : c->vs + m, &key, &addr);
	s = sift_col_gorder_str(g->src, c->src, g->leaf, key, &len);
	memcpy(str, s, len);
	return len;
}

/* The entries of the sources that come before the string s in the scan, at most k of them (false: more) */
static bool
text_cut(SiftOrdMerge *g, const char *s, uint32 len, uint32 k, uint32 *clo)
{
	uint64		total = 0;

	for (int i = 0; i < g->ncur; i++)
	{
		clo[i] = cur_before_str(g, g->cur[i], s, len);
		total += clo[i];
	}
	return total <= k;
}

/*
 * The cut of a text key: a string v that at most k entries of the sources come before (clo: how many of each), as late in the scan as a few rounds find. A round takes the string at the
 * fraction f of what is left to take of each source's remaining entries (the sources hold alike strings), tries the latest of those first, and moves the cut there when at most k come
 * before it; the rounds take 90% of what is left, then half, then a fifth, and the walk that follows reads the rest. Every cut is counted over all the sources (text_cut), so a skew in
 * them costs a shorter cut, never a wrong one. At most `rounds` rounds, from the cut clo already holds when `resume` (the entries a dead row left over are cut by one more round). false when nothing comes before the first string.
 */
static bool
text_skip(SiftOrdMerge *g, uint32 k, uint32 *clo, int rounds, bool resume)
{
	static const double frac[] = {0.9, 0.5, 0.2};
	char	   *cand = palloc((Size) g->ncur * SIFT_CGORD_STR_MAX);
	uint32	   *tmp = palloc(g->ncur * sizeof(uint32)),
			   *clen = palloc(g->ncur * sizeof(uint32));
	int		   *ord = palloc(g->ncur * sizeof(int));
	uint32		total = 0;

	if (!resume)
		memset(clo, 0, g->ncur * sizeof(uint32));
	for (int i = 0; i < g->ncur; i++)
		total += clo[i];
	for (int round = 0, f = 0; round < rounds && f < lengthof(frac) && k - total > 32; round++)
	{
		uint64		rem = 0;
		int			nc = 0;
		bool		moved = false;

		for (int i = 0; i < g->ncur; i++)
			rem += (g->cur[i]->ve - g->cur[i]->vs) - clo[i];
		for (int i = 0; rem > 0 && i < g->ncur; i++)
		{
			OrdMergeCur	   *c = g->cur[i];
			uint64		left = (c->ve - c->vs) - clo[i],
						q = clo[i] + (uint64) (frac[f] * (k - total) * ((double) left / rem));

			if (q >= (uint64) (c->ve - c->vs))
				continue;
			clen[nc] = cur_nth_str(g, c, (uint32) q, cand + (size_t) nc * SIFT_CGORD_STR_MAX);
			ord[nc] = nc;
			nc++;
		}
		/* latest in the scan first: insertion sort, the candidates are as many as the sources */
		for (int i = 1; i < nc; i++)
			for (int j = i; j > 0; j--)
			{
				int			x = ord[j - 1],
							y = ord[j],
							cmp = sift_cgord_str_order(cand + (size_t) x * SIFT_CGORD_STR_MAX, clen[x], cand + (size_t) y * SIFT_CGORD_STR_MAX, clen[y], g->collid);

				if (g->desc ? cmp <= 0 : cmp >= 0)
					break;
				ord[j - 1] = y, ord[j] = x;
			}
		for (int i = 0; i < nc && !moved; i++)
			if (text_cut(g, cand + (size_t) ord[i] * SIFT_CGORD_STR_MAX, clen[ord[i]], k, tmp))
			{
				uint32		t2 = 0;

				for (int j = 0; j < g->ncur; j++)
					t2 += tmp[j];
				if (t2 > total)
				{
					memcpy(clo, tmp, g->ncur * sizeof(uint32));
					total = t2;
					moved = true;
				}
			}
		if (!moved)
			f++;
	}
	pfree(cand);
	pfree(tmp);
	pfree(clen);
	pfree(ord);
	return total > 0;
}

/* The cut of a numeric key: the largest v (ascending) before which at most k entries may come, the smallest above which (descending); clo is how many of each source's entries that is */
static bool
num_skip(SiftOrdMerge *g, uint32 k, uint32 *clo)
{
	uint64		lo = 0,
				hi = UINT64_MAX;

	if (!skip_count(g, g->desc ? PG_INT64_MAX : PG_INT64_MIN, k, NULL))
		return false;
	while (lo < hi)
	{
		uint64		mid = lo + (hi - lo) / 2 + (g->desc ? 0 : (hi - lo) & 1);

		if (skip_count(g, (int64) (mid + (uint64) PG_INT64_MIN), k, NULL))
		{
			if (g->desc)
				hi = mid;
			else
				lo = mid;
		}
		else
		{
			if (g->desc)
				lo = mid + 1;
			else
				hi = mid - 1;
		}
	}
	(void) skip_count(g, (int64) (lo + (uint64) PG_INT64_MIN), k, clo);
	return true;
}

/*
 * Takes the first entries off the front of every cursor, as many as can be said to be among the first k of the scan without reading their keys: those whose bucket (a compact
 * block keeps the bucket of a key, not the key; a whole one its key, a bucket of one) is before v, the largest v before which at most k entries may come. They are all among the
 * first k (fewer than k entries have a key before v). An entry stands for a row if the page of its address is all-visible and the unit's row live (sift_col_gorder_exact): those are
 * counted (returned); the others are kept for the caller (sift_ordm_pending) to confirm in the heap, as the scan would have, and to count the ones that stand for a row. The scan then goes on
 * with the rest and throws away the other k less the rows counted; the result is the same as the throwing away of the first k. A source that cannot say (a write buffer) counts all its
 * entries as possibly first and gives none up. A text key is cut at a string instead of a bucket (text_skip), and an entry the heap must confirm is confirmed by its string. Before the first sift_ordm_next; 0 (nothing skipped) for the ends of an order, or when the scan starts with NULL rows.
 */
uint32
sift_ordm_skip(SiftOrdMerge *g, uint32 k)
{
	uint32	   *clo,
			   *done;
	uint32		total = 0;
	bool		stuck = false;

#ifdef SIFT_TESTING
	if (sift_test_col_gorder_noskip)
		return 0;
#endif
	if (g->started || g->ends || g->in != NULL || k == 0 || g->ncur == 0 || (g->collid != 0 && k < GORD_TEXT_SKIP_MIN))
		return 0;
	if (g->gm)
		return g->collid == 0 && g->ncur > 0 ? ordm_group_skip(g, k) : 0;
	for (int i = 0; i < g->ncur; i++)
		if (g->cur[i]->sk != 0 || (g->nulls_first && g->cur[i]->ne > g->cur[i]->ns && !g->bounded))
			return 0;
	seek_far(g);
	clo = palloc(g->ncur * sizeof(uint32));
	done = palloc0(g->ncur * sizeof(uint32));
	/*
	 * The entries of a cut are at most its budget, so the rows among them are at most k. Entries that are no row to count (a dead row, one the heap must confirm) leave the rest of k to the
	 * walk that follows, which reads a string for each entry (a block of the dictionary to decompress): the cut of a text key is taken further for the entries it may add (as many as the rows still to take:
	 * they hold no more rows than that). An integer key walks them for less than the extra cut costs (7.0 M instructions become 8.2 M).
	 */
	for (int pass = 0; pass < (g->collid != 0 ? GORD_SKIP_PASSES : 1) && !stuck; pass++)
	{
		int64		left = (int64) k - total - g->npend;
		uint32		taken = 0;

		if (pass > 0 && left < GORD_SKIP_LEFT)
			break;
		for (int i = 0; i < g->ncur; i++)
			taken += done[i];
		memcpy(clo, done, g->ncur * sizeof(uint32));
		if (!(g->collid != 0 ? text_skip(g, taken + (uint32) left, clo, pass == 0 ? 8 : 1, pass > 0) : num_skip(g, taken + (uint32) left, clo)))
			break;
		for (int i = 0; i < g->ncur; i++)
			if (clo[i] < done[i])
				stuck = true;
		if (stuck)
			break;
		for (int i = 0; i < g->ncur; i++)
		{
			OrdMergeCur	   *c = g->cur[i];
			uint32		n = done[i];

			/* the addresses of the entries come with their chunk; one that is not exact goes to the caller to be confirmed in the heap, with its key where the block has it */
			for (; n < clo[i]; n++)
			{
				uint32		p = g->desc ? c->ve - 1 - n : c->vs + n;
				uint64		a;
				int			st;

				if (!cur_addr_ok(c->buf, p))
					sift_col_gorder_head(g->src, c->src, g->leaf, p, UINT32_MAX, c->buf);
				a = c->buf->addr[p - c->buf->at];
				st = sift_col_gorder_exact(g->src, c->src, a);
				if (st == SIFT_GORD_EXACT)
					total++;
				else if (st == SIFT_GORD_UNKNOWN || (st == SIFT_GORD_CHECK && g->npend >= (uint32) sift_limit(skip_pending, GORD_PEND_MAX)))
					break;
				else if (st == SIFT_GORD_CHECK)
				{
					if (g->npend == g->cpend)
					{
						g->cpend = Max(g->cpend * 2, 1024);
						g->pend = g->pend == NULL ? MemoryContextAlloc(g->cxt, g->cpend * sizeof(SiftOrdPend)) : repalloc(g->pend, g->cpend * sizeof(SiftOrdPend));
					}
					g->pend[g->npend].tid = a;
					g->pend[g->npend].key = c->buf->compact ? 0 : c->buf->key[p - c->buf->at];
					g->pend[g->npend].cur = i;
					g->pend[g->npend++].check = !c->buf->compact;
				}
			}
			stuck |= n < clo[i];
			done[i] = n;
		}
	}
	for (int i = 0; i < g->ncur; i++)
	{
		OrdMergeCur	   *c = g->cur[i];

		if (g->desc)
			c->ve -= done[i];
		else
			c->vs += done[i];
		c->sk = done[i];
#ifdef SIFT_TESTING
		sift_col_gdead_stat[2] += done[i];
#endif
	}
	pfree(clo);
	pfree(done);
	return total;
}

const char *
sift_ordm_pend_str(SiftOrdMerge *g, const SiftOrdPend *p, uint32 *len)
{
	return sift_col_gorder_str(g->src, g->cur[p->cur]->src, g->leaf, p->key, len);
}

const SiftOrdPend *
sift_ordm_pending(const SiftOrdMerge *g, uint32 *n)
{
	*n = g->npend;
	return g->pend;
}

void
sift_ordm_pending_done(SiftOrdMerge *g)
{
	if (g->pend != NULL)
		pfree(g->pend);
	g->pend = NULL;
	g->npend = g->cpend = 0;
}
