/*
 * col/f2/build/loser.c - cache-resident Knuth loser tree (K <= 64) with inline 16-byte
 * big-endian key prefix for Phase 2 k-way merge.
 */
#include "postgres.h"

#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "col/f2/build/stage_int.h"

static inline int
loser_cmp_nodes(const SiftLoserTree *lt, const SiftLoserNode *a, const SiftLoserNode *b)
{
	if (a->cursor_idx < 0)
		return b->cursor_idx < 0 ? 0 : 1;
	if (b->cursor_idx < 0)
		return -1;
	if (a->epoch != b->epoch)
		return a->epoch < b->epoch ? -1 : 1;
	if (a->key_hi != b->key_hi)
		return a->key_hi < b->key_hi ? -1 : 1;
	if (a->key_lo != b->key_lo)
		return a->key_lo < b->key_lo ? -1 : 1;
	return sift_f2_stage_cursor_cmp_tail(lt->cursors[a->cursor_idx], lt->cursors[b->cursor_idx], lt->keys_cover_order);
}

static int64
cursor_epoch_id(const SiftCompactCut *cut, const SiftPartSpec *spec, const StageSliceCursor *cur)
{
	int			tc = spec->time_cols[cut->slot] - 1;
	const StageColView *cv;

	if (tc < 0)
		return SIFT_EPOCH_NULL;
	cv = &cur->cols[tc];
	if (cv->all_null || (cv->isnull != NULL && cv->isnull[cur->row]))
		return SIFT_EPOCH_NULL;
	return sift_epoch_of(cut, cv->i[cur->row]);
}

static inline SiftLoserNode
node_for_cursor(const SiftLoserTree *lt, int32 idx)
{
	const StageSliceCursor *cur = idx >= 0 ? lt->cursors[idx] : NULL;

	if (cur == NULL || cur->done)
		return (SiftLoserNode) {.cursor_idx = -1,.key_hi = UINT64_MAX,.key_lo = UINT64_MAX};
	return (SiftLoserNode) {
		.cursor_idx = idx,.key_hi = cur->key_hi,.key_lo = cur->key_lo,
		.epoch = lt->cut ? cursor_epoch_id(lt->cut, cur->spec, cur) : 0
	};
}

static void
replay_from_leaf(SiftLoserTree *lt, SiftLoserNode cand, int leaf_idx)
{
	int			p = (lt->k_pow2 + leaf_idx) >> 1;

	while (p >= 1)
	{
		if (loser_cmp_nodes(lt, &cand, &lt->tree[p]) > 0)
		{
			SiftLoserNode tmp = lt->tree[p];

			lt->tree[p] = cand;
			cand = tmp;
		}
		p >>= 1;
	}
	lt->tree[0] = cand;
}

SiftLoserTree *
sift_loser_tree_create(MemoryContext cx, StageSliceCursor **cursors, int k, bool keys_cover_order, const SiftCompactCut *cut)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftLoserTree *lt = palloc0(sizeof(SiftLoserTree));
	int			kp2 = (int) pg_nextpower2_32((uint32) Max(k, 1));
	SiftLoserNode *win = palloc((Size) (2 * kp2) * sizeof(SiftLoserNode));

	lt->k = k;
	lt->k_pow2 = kp2;
	lt->cursors = cursors;
	lt->keys_cover_order = keys_cover_order;
	lt->cut = cut;
	lt->tree = palloc((Size) kp2 * sizeof(SiftLoserNode));
	for (int i = 0; i < kp2; i++)
		win[kp2 + i] = node_for_cursor(lt, i < k ? i : -1);
	for (int p = kp2 - 1; p >= 1; p--)
	{
		SiftLoserNode *l = &win[2 * p];
		SiftLoserNode *r = &win[2 * p + 1];

		if (loser_cmp_nodes(lt, l, r) <= 0)
		{
			win[p] = *l;
			lt->tree[p] = *r;
		}
		else
		{
			win[p] = *r;
			lt->tree[p] = *l;
		}
	}
	lt->tree[0] = win[1];
	pfree(win);
	MemoryContextSwitchTo(old);
	return lt;
}

StageSliceCursor *
sift_loser_tree_winner(const SiftLoserTree *lt)
{
	int32		idx = lt->tree[0].cursor_idx;

	return idx >= 0 ? lt->cursors[idx] : NULL;
}

void
sift_loser_tree_advance(SiftLoserTree *lt, int *exhausted_idx)
{
	int32		idx = lt->tree[0].cursor_idx;
	StageSliceCursor *cur = lt->cursors[idx];
	SiftLoserNode cand;

	*exhausted_idx = -1;
	if (sift_f2_stage_cursor_advance(cur))
		cand = node_for_cursor(lt, idx);
	else
	{
		*exhausted_idx = idx;
		cand = (SiftLoserNode) {.cursor_idx = -1,.key_hi = UINT64_MAX,.key_lo = UINT64_MAX};
	}
	replay_from_leaf(lt, cand, idx);
}
