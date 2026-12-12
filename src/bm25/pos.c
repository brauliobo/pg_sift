/*
 * bm25/pos.c - position records of a term blob: the checkpoints, the windowed reads and the record decoder
 * (layout in bm25/posting/posting.h).
 */

#include "bm25/posting/posting.h"
#include "bm25/posting/int.h"
#include "core/alloc_simd.h"
#include "core/damage.h"

static void
corrupt_pos(const SiftPostingCursor *c)
{
	SIFT_DAMAGE_INDEX(NULL, errmsg("sift: position stream of the term blob at %llu is malformed",
					(unsigned long long) c->info.post_off));
}

/* End of the record at p and what it holds; NULL when it is cut off by end */
static const uint8 *
pos_next(const uint8 *p, const uint8 *end, uint32 *n, uint32 *last)
{
	uint32		v,
				cnt = 1,
				pos;

	if (!get_v32(&p, end, &v))
		return NULL;
	pos = v >> 1;
	if (v & 1)
	{
		if (!get_v32(&p, end, &v) || (uint64) v + 1 > (uint64) (end - p))
			return NULL;
		cnt = v + 2;
	}
	for (uint32 i = 1; i < cnt; i++)
	{
		if (!get_v32(&p, end, &v))
			return NULL;
		pos += v + 1;
	}
	*n = cnt;
	*last = pos;
	return p;
}

const uint8 *
sift_pos_skip(const uint8 *p, const uint8 *end, uint32 *n, uint32 *last)
{
	const uint8 *q = pos_next(p, end, n, last);

	if (q == NULL)
		SIFT_DAMAGE_INDEX(NULL, errmsg("sift: truncated position record"));
	return q;
}

bool
sift_post_has_positions(const SiftPostingCursor *c)
{
	return c->poslen > 0;
}

/* Reads len bytes of the position stream at off into dst, and unlocks the page (its pin stays in the reader's ring for the next block) */
static void
pos_read(const SiftPostingCursor *c, uint64 off, size_t len, void *dst)
{
	const void *src = sift_sr_get(c->sr, c->posoff + off, len, dst);

	if (src != dst)
		memcpy(dst, src, len);
	sift_sr_unlock(c->sr);
}

#define POS_WINDOW	4096
#define POS_SLACK	8

static inline uint64
pos_ckpt_size(const SiftPostingCursor *c)
{
	return (c->info.flags & SIFT_TERM_POS64) ? sizeof(uint64) : sizeof(uint32);
}

static inline uint64
pos_ckpt_bytes(const SiftPostingCursor *c)
{
	return (uint64) c->nck * pos_ckpt_size(c);
}

/*
 * The bytes [off, off + want) of the records in w, read from off when they are not there (the window grows to hold a record
 * longer than itself); avail: the bytes from off in the window
 */
static const uint8 *
pos_window(const SiftPostingCursor *c, PosWin *w, uint64 off, Size want, Size *avail)
{
	uint64		ckbytes = pos_ckpt_bytes(c);
	uint64		recs = c->poslen - ckbytes;

	if (off > recs)
		corrupt_pos(c);
	if (w->buf == NULL || want > w->cap)
	{
		const Size	cap = Max(want, w->cap ? w->cap : POS_WINDOW);

		/* check-memory: allow bounded by one term's position block (<= SIFT_BLOB_MAX) */
		sift_window_grow_safe(c->mcxt, w->buf, w->cap, cap, 1, POS_SLACK, MAXIMUM_ALIGNOF);
		w->len = 0;
	}
	if (w->len == 0 || off < w->lo || (off + want > w->lo + w->len && w->lo + w->len < recs))
	{
		uint64		have = Min(recs - off, w->cap);

		pos_read(c, ckbytes + off, have, w->buf);
		w->lo = off;
		w->len = have;
	}
	*avail = w->lo + w->len - off;
	return w->buf + (off - w->lo);
}

static void
pos_ckpt(const SiftPostingCursor *c, uint32 blk, uint64 *offsets, int n)
{
#ifdef SIFT_TESTING
	sift_post_stats.pos_ckpt_bytes += n * pos_ckpt_size(c);
#endif
	if (c->info.flags & SIFT_TERM_POS64)
		pos_read(c, (uint64) blk * sizeof(uint64), n * sizeof(uint64), offsets);
	else
	{
		uint32		tmp[2];

		pos_read(c, (uint64) blk * sizeof(uint32), n * sizeof(uint32), tmp);
		for (int i = 0; i < n; i++)
			offsets[i] = tmp[i];
	}
}

/* Appends the n occurrences of the record at p (fully inside end) to out */
static void
pos_decode(const uint8 *p, const uint8 *end, uint32 n, SiftPosBuf *out)
{
	uint32		v = 0,
				pos;

	sift_posbuf_reserve(out, n);
	get_v32(&p, end, &v);
	pos = v >> 1;
	if (v & 1)
		get_v32(&p, end, &v);
	out->v[0] = pos;
	for (uint32 i = 1; i < n; i++)
	{
		get_v32(&p, end, &v);
		out->v[i] = pos += v + 1;
	}
	out->n = n;
}

/* The block blk of the term (its postings: *k), in w: the checkpoints are the offsets of the blocks */
static const uint8 *
pos_block(SiftPostingCursor *c, PosWin *w, uint32 blk, uint32 *k, uint32 *len)
{
	uint64		recs = c->poslen - pos_ckpt_bytes(c),
				off,
				end;
	Size		avail;
	uint64		ckpt[2];
	const uint8 *p;

	pos_ckpt(c, blk, ckpt, blk + 1 < c->nck ? 2 : 1);
	off = ckpt[0];
	end = blk + 1 < c->nck ? ckpt[1] : recs;
	if (end <= off || end > recs || end - off > PG_UINT32_MAX / 2)
		corrupt_pos(c);
	*len = (uint32) (end - off);
	*k = Min(SIFT_POS_EVERY, c->info.df - blk * SIFT_POS_EVERY);
	p = pos_window(c, w, off, *len, &avail);
	if (avail < *len)
		corrupt_pos(c);
	return p;
}

static void
pos_posting_block(SiftPostingCursor *c, uint32 rank, SiftPosBuf *out)
{
	uint32		blk = rank >> SIFT_POS_SHIFT,
				i = rank & (SIFT_POS_EVERY - 1);

	if (c->cblk != blk + 1)
	{
		uint32		k,
					len;
		const uint8 *p = pos_block(c, &c->win, blk, &k, &len);

		if (!sift_posblk_open(&c->bk, p, len, k))
			corrupt_pos(c);
		c->cblk = blk + 1;
	}
	sift_posbuf_reserve(out, c->bk.cnt[i]);
	if (!sift_posblk_get(&c->bk, i, out->v))
		corrupt_pos(c);
	out->n = c->bk.cnt[i];
}

void
sift_post_positions(SiftPostingCursor *c, uint32 rank, SiftPosBuf *out)
{
	uint64		recs = c->poslen - pos_ckpt_bytes(c),
				off,
				want = 512,
				ckpt;

	Assert(c->poslen > 0 && rank < c->info.df);
	if (c->info.flags & SIFT_TERM_INLINE)
	{
		const uint8 *p = c->info.inline_pos,
				   *end = p + c->poslen;
		uint32		n,
					last;

		for (uint32 k = 0; k < rank; k++)
			p = sift_pos_skip(p, end, &n, &last);
		end = sift_pos_skip(p, end, &n, &last);
		pos_decode(p, end, n, out);
		return;
	}
	if (c->info.flags & SIFT_TERM_POS2)
	{
		pos_posting_block(c, rank, out);
		return;
	}
	pos_ckpt(c, rank >> SIFT_POS_SHIFT, &ckpt, 1);
	off = ckpt;
	for (;; want *= 2)
	{
		Size		avail;
		uint32		n = 0,
					last;
		const uint8 *p = pos_window(c, &c->win, off, Min(want, recs - off), &avail),
				   *end,
				   *q = p;

		end = p + avail;
		for (uint32 k = rank & (SIFT_POS_EVERY - 1); k > 0 && q; k--)
			q = pos_next(q, end, &n, &last);
		if (q && (end = pos_next(q, end, &n, &last)) != NULL)
		{
			pos_decode(q, end, n, out);
			return;
		}
		if (avail >= recs - off)
			corrupt_pos(c);
	}
}

struct SiftPosReader
{
	SiftPostingCursor *c;
	MemoryContext mcxt;			/* the reader's, where its window grows: the cursor's may be a shorter one */
	uint8	   *buf;			/* the window; the records of an inline term themselves */
	Size		cap;
	Size		pos;			/* of the next record in the window */
	Size		len;			/* bytes in the window */
	uint64		next;			/* offset in the records of the byte after the window */
	uint64		recs;			/* bytes of records */
	/* position blocks: the one decoded, as records */
	PosWin		win;
	SiftPosBytes leb;
	uint32		blk;			/* of the next block */
	SiftPosBlk	bk;
	uint32		given;			/* posting ordinal in the term */
};

#define POS_READER_WINDOW	65536

SiftPosReader *
sift_post_pos_reader(SiftPostingCursor *c, MemoryContext mcxt)
{
	SiftPosReader *r = MemoryContextAllocZero(mcxt, sizeof(SiftPosReader));

	r->c = c;
	r->mcxt = mcxt;
	if (c->info.flags & SIFT_TERM_INLINE)
	{
		r->buf = (uint8 *) c->info.inline_pos;
		r->len = r->next = r->recs = c->poslen;
		return r;
	}
	r->recs = c->poslen - pos_ckpt_bytes(c);
	if (c->info.flags & SIFT_TERM_POS2)
	{
		r->win.cap = Min(POS_READER_WINDOW, r->recs);
		r->leb.mcxt = mcxt;
		return r;
	}
	r->cap = POS_READER_WINDOW;
	r->buf = MemoryContextAlloc(mcxt, r->cap);
	return r;
}

/* Reads one posting by rank, seeking over blocks and gaps of dead postings. */
static const uint8 *
pos_block_record(SiftPosReader *r, uint32 rank, uint32 *len)
{
	uint32		blk = rank >> SIFT_POS_SHIFT;

	if (rank >= r->c->info.df)
		corrupt_pos(r->c);
	if (r->blk != blk + 1)
	{
		uint32		k,
					blen;
		const uint8 *p = pos_block(r->c, &r->win, blk, &k, &blen);

		if (!sift_posblk_open(&r->bk, p, blen, k))
			corrupt_pos(r->c);
		r->blk = blk + 1;
	}
	r->leb.len = 0;
	if (!sift_posblk_record(&r->bk, rank & (SIFT_POS_EVERY - 1), &r->leb))
		corrupt_pos(r->c);
	r->given = rank + 1;
	*len = r->leb.len;
	return r->leb.data;
}

const uint8 *
sift_post_pos_next(SiftPosReader *r, uint32 *len)
{
	if (r->c->info.flags & SIFT_TERM_POS2)
		return pos_block_record(r, r->given, len);
	for (;;)
	{
		const uint8 *rec = r->buf + r->pos;
		uint32		n,
					last;
		const uint8 *end = pos_next(rec, r->buf + r->len, &n, &last);
		Size		keep = r->len - r->pos,
					have;

		if (end)
		{
			*len = end - rec;
			r->pos += *len;
			r->given++;
			return rec;
		}
		if (r->next >= r->recs)
			corrupt_pos(r->c);
		/* the record is cut off by the window: its start moves to the front and the window is refilled (a record longer than the window grows it) */
		if (keep == r->cap)
		{
			const Size	cap = (Size) r->cap * 2;

			/* check-memory: allow bounded by one posting's position record */
			sift_regrow_safe(r->mcxt, r->buf, r->cap, cap, 1);
		}
		memmove(r->buf, r->buf + r->pos, keep);
		have = Min(r->recs - r->next, r->cap - keep);
		pos_read(r->c, pos_ckpt_bytes(r->c) + r->next, have, r->buf + keep);
		r->next += have;
		r->pos = 0;
		r->len = keep + have;
	}
}

const uint8 *
sift_post_pos_record(SiftPosReader *r, uint32 rank, uint32 *len)
{
	if (r->c->info.flags & SIFT_TERM_POS2)
		return pos_block_record(r, rank, len);
	while (r->given < rank)
		sift_post_pos_next(r, len);
	return sift_post_pos_next(r, len);
}

/* The next record starts where the checkpoint of its block says (a term with checkpoints of its own: not an inline one, nor one in position blocks) */
bool
sift_post_pos_ckpt_ok(SiftPosReader *r, uint32 rank)
{
	SiftPostingCursor *c = r->c;
	uint64		ckpt;

	if ((c->info.flags & (SIFT_TERM_INLINE | SIFT_TERM_POS2)) || rank % SIFT_POS_EVERY != 0)
		return true;
	pos_ckpt(c, rank / SIFT_POS_EVERY, &ckpt, 1);
	return ckpt == (r->next - (r->len - r->pos));
}

/* The bytes of the records (position blocks: the records and blocks) the reader has not given */
uint64
sift_post_pos_rest(const SiftPosReader *r)
{
	if (r->c->info.flags & SIFT_TERM_POS2)
		return r->c->info.df - r->given;
	return (r->len - r->pos) + (r->recs - r->next);
}
