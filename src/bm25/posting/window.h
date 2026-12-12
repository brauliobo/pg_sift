#ifndef SIFT_POSTING_WINDOW_H
#define SIFT_POSTING_WINDOW_H
#include "core/bounds.h"

static void
metadata_read(SiftPostingCursor *c, uint64 off, Size bytes, void *dst)
{
	POST_STAT(metadata_bytes, bytes);
	post_read(c->sr, off, bytes, dst);
}

static void
metadata_decoded(uint32 n)
{
	POST_STAT(metadata_groups, n);
	POST_STAT(metadata_windows, 1);
}

static uint32
window_scores(SiftPostingCursor *c, SiftPostWindow *w, uint32 first)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, window_scores_visits, count));
	SiftPostStream *s = c->stream;

	w->first = first;
	w->n = Min(SIFT_POST_WINDOW, c->ng - first);
	w->loaded = false;
	w->rows = 0;
	metadata_read(c, s->scores + (uint64) first * sizeof(SiftGroupScore), w->n * sizeof(SiftGroupScore), w->score);
	for (uint32 i = 0; i < w->n; i++)
		w->rows += (w->score[i].flags & SIFT_GS_BLKBOUND) != 0;
#ifdef SIFT_TESTING
	sift_post_stats.resident_groups = Max(sift_post_stats.resident_groups, s->win[0].n + s->win[1].n);
#endif
	return w->rows;
}

/* Count the packed rows to locate the TF stream. Reading backwards leaves the first windows ready. */
static void
stream_scores(SiftPostingCursor *c)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, stream_scores_visits, count));
	SiftPostStream *s = c->stream;

	for (uint32 end = c->ng; end > 0;)
	{
		uint32		first = (end - 1) / SIFT_POST_WINDOW * SIFT_POST_WINDOW;
		SiftPostWindow *w = &s->win[first / SIFT_POST_WINDOW % 2];

		CHECK_FOR_INTERRUPTS();
		s->nrows += window_scores(c, w, first);
		metadata_decoded(w->n);
		w->row = s->nrows;
		end = first;
	}
	for (int i = 0; i < 2; i++)
		s->win[i].row = s->nrows - s->win[i].row;
}

static void
window_seek(SiftPostingCursor *c, SiftPostWindow *w, uint32 first)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, window_seek_visits, count));
	SiftPostStream *s = c->stream;
	uint32		at = 0, row = 0;

	if (s->nrows == c->ng || !s->nrows)
	{
		at = first;
		row = s->nrows ? first : 0;
	}
	else
		for (int i = 0; i < 2; i++)
		{
			const SiftPostWindow *prev = &s->win[i];
			uint32		end = prev->first + prev->n;

			if (end > at && end <= first)
			{
				at = end;
				row = prev->row + prev->rows;
			}
		}
	while (at < first)
	{
		CHECK_FOR_INTERRUPTS();
		row += window_scores(c, w, at);
		metadata_decoded(w->n);
		at += w->n;
	}
	window_scores(c, w, first);
	w->row = row;
}

static void
expand_bounds(SiftGroupBounds *bounds, const uint32 *keys, const SiftGroupScore *score, const uint8 *row, uint32 n)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, expand_bounds_visits, count));
	for (uint32 j = 0; j < n; j++)
	{
		SiftGroupBounds *b = &bounds[j];

		b->gid = keys[j] >> 8;
		b->bound = score[j].bound;
		if (score[j].flags & SIFT_GS_BLKBOUND)
		{
			memcpy(b->blk_bound, row, SIFT_BLKS_PER_SB);
			row += SIFT_BLKS_PER_SB;
		}
		else
			memset(b->blk_bound, b->bound, SIFT_BLKS_PER_SB);
	}
}

static SiftPostWindow *
post_window(SiftPostingCursor *c, uint32 i)
{
	SiftPostStream *s = c->stream;
	uint32		first = i / SIFT_POST_WINDOW * SIFT_POST_WINDOW;
	SiftPostWindow *w = &s->win[first / SIFT_POST_WINDOW % 2];
	uint8		rows[SIFT_POST_WINDOW * SIFT_BLKS_PER_SB];
	uint32		width = s->wide ? 8 : 4;

	if (w->first != first || !w->n)
		window_seek(c, w, first);
	if (w->loaded)
		return w;
	metadata_read(c, c->info.post_off + 12 + 4 * first, 4 * w->n, w->key);
	metadata_read(c, s->bases + 4 * first, 4 * (w->n + 1), w->base);
	metadata_read(c, s->offsets + width * first, width * (w->n + 1), &w->poff);
	if (first + w->n < c->ng)
	{
		uint32		next[2];

		metadata_read(c, s->scores + (uint64) (first + w->n) * sizeof(SiftGroupScore), sizeof(next), next);
		w->next_nib = next[0];
		w->next_esc = next[1];
	}
	if (w->rows)
		metadata_read(c, s->blkrows + (uint64) w->row * SIFT_BLKS_PER_SB, w->rows * SIFT_BLKS_PER_SB, rows);
	expand_bounds(w->bounds, w->key, w->score, rows, w->n);
	metadata_decoded(w->n);
	w->loaded = true;
	return w;
}

#endif
