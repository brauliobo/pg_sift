/*
 * bm25/posting/posting.c - term blob reader: the posting cursor over a term blob (layout in bm25/posting/posting.h;
 * the writer is postw/, the position records pos.c).
 */

#include "bm25/kernels/kernels.h"
#include "core/bounds.h"
#include "bm25/posting/posting.h"
#include "bm25/posting/int.h"
#include "bm25/segment/segment.h"
#include "core/cmp.h"
#include "core/damage.h"
#include "core/limits.h"

/* the L1 bit and nibble bytes of a term, from counts the dictionary stores as uint32: the sums wrap in 32 bits when a count is near 2^32 */
#define L1_BYTES(info)	(((uint64) (info)->df + 7) / 8)
#define NIB_BYTES(info)	(((uint64) (info)->nnib + 1) / 2)
#define BLOB_NG(blob)	(*(const uint32 *) ((blob) + 8))
#define BLOB_KEYS(blob)	((const uint32 *) ((blob) + 12))
/* the blob of a term is kept by the backend (bm25/segcache.c) from this size on */
#define BLOB_KEEP_MIN	8192

uint8
sift_bound_u8(const SiftScoreRef *ref, uint32 tf, uint32 dl)
{
	SiftBm25	bm = {.k1 = ref->k1,.b = ref->b,.avgdl = ref->avgdl};

	return sift_kern_bound_u8(&bm, tf, dl);
}

/* the codec of the portable core (bm25/bitmap/bitmap.c) raises through the host */
void
sift_codec_corrupt(const char *what)
{
	SIFT_DAMAGE_DATA(NULL, errmsg("sift: corrupt posting data: %s", what));
}

static void
corrupt_blob(const SiftTermInfo *info)
{
	SIFT_DAMAGE_INDEX(NULL, errmsg("sift: term blob at %llu does not match its dictionary entry",
					(unsigned long long) info->post_off));
}

/* The length of the blob without its position stream */
static Size
blob_len(const SiftTermInfo *info)
{
	Size		poslen = (info->flags & SIFT_TERM_POS) ? info->pos_len : 0;

	if (poslen > info->post_len)
		corrupt_blob(info);
	return info->post_len - poslen;
}

static bool
post_stream_preferred(const SiftTermInfo *info, Size len)
{
	return !(info->flags & (SIFT_TERM_INLINE | SIFT_TERM_SPARSE)) && len >= sift_limit(blob_keep_min, BLOB_KEEP_MIN) &&
		!sift_segcache_can_keep(len + SIFT_KERN_PAD);
}

bool
sift_post_blob_range(const SiftTermInfo *info, uint64 *off, uint64 *len)
{
	if (info->flags & SIFT_TERM_INLINE)
		return false;
	*off = info->post_off;
	*len = blob_len(info);
	return !post_stream_preferred(info, *len);
}

bool
sift_post_blob_cached(const SiftStreamReader *sr, const SiftTermInfo *info)
{
	uint64		off,
				len;

	return sift_post_blob_range(info, &off, &len) && len >= sift_limit(blob_keep_min, BLOB_KEEP_MIN) &&
		sift_segcache_has(sr, SIFT_SEGCACHE_BLOB, off, len + SIFT_KERN_PAD);
}

#ifdef SIFT_TESTING
SiftPostStats sift_post_stats;
#define POST_STAT(f, v)		(sift_post_stats.f += (v))
#else
#define POST_STAT(f, v)		((void) 0)
#endif

/*
 * The buffer a cursor decodes its groups into: the rows of one group (the second group of SIFT_CUR_BUF is the operators'). A sparse term
 * (a LIST blob or inline keys) has a row per page of a group, at most as many as it has postings (post_attach bounds their width)
 */
static uint8 *
cursor_buf(MemoryContext mcxt, const SiftTermInfo *info)
{
	Size		size = SIFT_GRP_BYTES + SIFT_KERN_PAD;

	if (info->flags & (SIFT_TERM_INLINE | SIFT_TERM_SPARSE))
		size = Min(size, (Size) Min(info->df, SIFT_GROUP_PAGES) * SIFT_MAX_W + SIFT_KERN_PAD);
	POST_STAT(cursors, 1);
	POST_STAT(curbuf_bytes, size);
	return MemoryContextAllocAligned(mcxt, size, SIFT_SIMD_ALIGN, 0);
}

/* The cursor over a term blob with SIFT_KERN_PAD zero bytes behind it (NULL for an inline term); sr reads the positions */
static SiftPostingCursor *
post_attach(const SiftTermInfo *info, MemoryContext mcxt, const uint8 *blob, SiftStreamReader *sr, bool verify)
{
	SiftPostingCursor *c = MemoryContextAllocZero(mcxt, sizeof(SiftPostingCursor));
	const char *detail;

	c->info = *info;
	c->mcxt = mcxt;
	c->curbuf = cursor_buf(mcxt, info);
	if (blob == NULL)
	{
		if (!(info->flags & SIFT_TERM_INLINE) || info->df == 0 || info->df > SIFT_INLINE_MAX)
			corrupt_blob(info);
		for (uint32 i = 0; i < info->df; i++)
			if (SIFT_OFF(info->inline_keys[i]) - 1 >= SIFT_MAX_OFF)
				corrupt_blob(info);
		if (info->flags & SIFT_TERM_POS)
		{
			c->poslen = info->pos_len;
			c->info.inline_pos = memcpy(MemoryContextAlloc(mcxt, info->pos_len), info->inline_pos, info->pos_len);
		}
		sift_post_rewind(c);
		return c;
	}
	if (info->flags & SIFT_TERM_POS)
	{
		uint64		ckpt_sz = (info->flags & SIFT_TERM_POS64) ? sizeof(uint64) : sizeof(uint32);

		c->poslen = info->pos_len;
		c->nck = ((uint64) info->df + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;
		if ((uint64) c->nck * ckpt_sz > info->pos_len)
			corrupt_blob(info);
	}
	c->bloblen = blob_len(info);
	c->sr = sr;
	c->posoff = info->post_off + c->bloblen;
	c->blob = blob;
	/* the header and group table of a GROUPED blob are read before verify looks at anything: they lie inside the codec whether verify runs or not */
	if (info->codec_len > c->bloblen || info->codec_len < 4 ||
		sift_blob_kind(blob) != ((info->flags & SIFT_TERM_SPARSE) ? SIFT_LIST : SIFT_GROUPED) ||
		(!(info->flags & SIFT_TERM_SPARSE) &&
		 (info->codec_len < SIFT_GROUPED_TABLE_BYTES(0) || SIFT_GROUPED_TABLE_BYTES(BLOB_NG(blob)) > info->codec_len)) ||
		sift_blob_n(blob) != info->df || ((info->flags & SIFT_TERM_SPARSE) && blob[1] > SIFT_LIST_OB_MAX))
		corrupt_blob(info);
	/* the codec follows the blob's own lengths, so verify checks them before any cursor does */
	if (verify && (detail = sift_blob_check(blob, info->codec_len)) != NULL)
		SIFT_DAMAGE_INDEX(NULL, errmsg("sift: term blob at %llu is malformed", (unsigned long long) info->post_off),
				 errdetail_internal("%s.", detail));
	if (c->bloblen > info->codec_len)
	{
		const uint8 *p = blob + ALIGN4(info->codec_len);
		uint64		blk_bytes = 0;

		if (!(info->flags & SIFT_TERM_SPARSE))
		{
			c->ng = BLOB_NG(blob);
			if (ALIGN4(info->codec_len) > c->bloblen || (uint64) c->ng * sizeof(SiftGroupScore) > c->bloblen - ALIGN4(info->codec_len))
				corrupt_blob(info);
			c->gs = (const SiftGroupScore *) p;
			c->blkrows = p + c->ng * sizeof(SiftGroupScore);
			for (uint32 i = 0; i < c->ng; i++)
				blk_bytes += (c->gs[i].flags & SIFT_GS_BLKBOUND) ? SIFT_BLKS_PER_SB : 0;
			if (blk_bytes > (uint64) (blob + c->bloblen - c->blkrows))
				corrupt_blob(info);
			p = c->blkrows + blk_bytes;
		}
		if (info->flags & SIFT_TERM_BMW128)
		{
			uint64		nbmw = SIFT_BMW128_COUNT(info->df);

			if (p > blob + c->bloblen || nbmw * sizeof(SiftBmw128) > (uint64) (blob + c->bloblen - p))
				corrupt_blob(info);
			c->bmw = (const SiftBmw128 *) p;
			c->nbmw = (uint32) nbmw;
			p += nbmw * sizeof(SiftBmw128);
		}
		c->l1 = p;
		c->nib = p + L1_BYTES(info);
		c->esc = c->nib + NIB_BYTES(info);
		/* a term with a tf stream has its L1 bits and nibbles inside the blob (the escape bytes are the rest); one without has none */
		if (p > blob + c->bloblen ||
			(!(info->flags & SIFT_TERM_ALL_TF1) &&
			 (info->nnib == 0 || (uint64) (blob + c->bloblen - p) < L1_BYTES(info) + NIB_BYTES(info))))
			corrupt_blob(info);
	}
	else if (!(info->flags & SIFT_TERM_SPARSE) || !(info->flags & SIFT_TERM_ALL_TF1) || (info->flags & SIFT_TERM_BMW128))
		corrupt_blob(info);
	sift_post_rewind(c);
	return c;
}

typedef enum PostOpen
{
	POST_CACHED,
	POST_UNCACHED,
	POST_VERIFIED
} PostOpen;

static SiftPostingCursor *
post_open(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt, PostOpen mode)
{
	uint8	   *blob = NULL;
	void	   *handle = NULL;
	SiftPostingCursor *c;

	if (!(info->flags & SIFT_TERM_INLINE))
	{
		Size		len = blob_len(info);
		bool		kept = false;
		const void *src;

		/* sift.verify reads the pages; a blob under a page costs less to copy than to look up; a segment read once is not kept */
		if (mode != POST_CACHED || len < sift_limit(blob_keep_min, BLOB_KEEP_MIN))
			blob = MemoryContextAllocAligned(mcxt, len + SIFT_KERN_PAD, SIFT_SIMD_ALIGN, MCXT_ALLOC_HUGE);
		else
			kept = sift_segcache_get(sr, SIFT_SEGCACHE_BLOB, info->post_off, len + SIFT_KERN_PAD, mcxt, (void **) &blob, &handle);
		if (kept)
			POST_STAT(blob_hits, 1);
		else
		{
			POST_STAT(blobs, 1);
			POST_STAT(blob_bytes, len + SIFT_KERN_PAD);
			src = sift_sr_get(sr, info->post_off, len, blob);
			if (src != blob)
				memcpy(blob, src, len);
			sift_sr_unlock(sr);
			memset(blob + len, 0, SIFT_KERN_PAD);
		}
	}
	c = post_attach(info, mcxt, blob, sr, mode == POST_VERIFIED);
	c->uncached = mode == POST_UNCACHED;
	sift_segcache_ready(handle);
	return c;
}

SiftPostingCursor *
sift_post_open(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt)
{
	if (!(info->flags & SIFT_TERM_INLINE) && post_stream_preferred(info, blob_len(info)))
		return sift_post_open_stream(sr, info, mcxt);
	return post_open(sr, info, mcxt, POST_CACHED);
}

SiftPostingCursor *
sift_post_open_uncached(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt)
{
	return post_open(sr, info, mcxt, POST_UNCACHED);
}

SiftPostingCursor *
sift_post_open_blob(const SiftTermInfo *info, const uint8 *blob, MemoryContext mcxt)
{
	return post_attach(info, mcxt, blob, NULL, false);
}

SiftPostingCursor *
sift_post_open_verified(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt)
{
	return post_open(sr, info, mcxt, POST_VERIFIED);
}

static void
post_read(SiftStreamReader *sr, uint64 off, Size bytes, void *out)
{
	const void *src = sift_sr_get(sr, off, bytes, out);

	if (src != out)
		memcpy(out, src, bytes);
	sift_sr_unlock(sr);
}

#include "bm25/posting/window.h"

const SiftGroupBounds *
sift_post_window_bound(SiftPostingCursor *c, uint32 i)
{
	SiftPostWindow *w = post_window(c, i);

	return &w->bounds[i - w->first];
}

uint32
sift_post_window_count(const SiftPostingCursor *c)
{
	return c->stream ? c->stream->nwin : 0;
}

int
sift_post_window_max_bound(const SiftPostingCursor *c, uint32 win)
{
	if (!c->stream || win >= c->stream->nwin)
		return -1;
	return (int) c->stream->wins[win].max_score_bound;
}

static uint32
stream_key(SiftPostingCursor *c, uint32 i)
{
	uint32		key;

	metadata_read(c, c->info.post_off + 12 + 4 * i, sizeof(key), &key);
	return key >> 8;
}

uint32
sift_post_window_seek(SiftPostingCursor *c, uint32 start, uint32 gid)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, post_window_seek_visits, count));
	SiftPostStream *s = c->stream;
	uint32		lo = start, hi = c->ng;

	for (int i = 0; i < 2; i++)
	{
		SiftPostWindow *w = &s->win[i];

		if (!w->loaded || w->first + w->n <= start)
			continue;
		if (gid > w->bounds[w->n - 1].gid)
			lo = Max(lo, w->first + w->n);
		else if (gid < w->bounds[0].gid)
			hi = Min(hi, w->first);
		else
		{
			uint32		j = Max(start, w->first) - w->first;

			while (w->bounds[j].gid < gid)
				j++;
			return w->first + j;
		}
	}
	if (lo < hi && gid > lo)
	{
		if (stream_key(c, lo) >= gid)
			return lo;
		lo++;
		SIFT_BISECT(uint32, mid, lo, hi, stream_key(c, mid) < gid);
	}
	return lo;
}

static uint32
post_locate(sift_cur *cur, uint32 start, uint32 gid)
{
	SiftPostingCursor *c = (SiftPostingCursor *) ((char *) cur - offsetof(SiftPostingCursor, cur));
	uint32		i = sift_post_window_seek(c, start, gid);

	if (i < c->ng)
	{
		SiftPostWindow *w = post_window(c, i);

		cur->gr.first = w->first;
		cur->gr.key = w->key;
		cur->gr.base = w->base;
		cur->gr.poff_is_64 = c->stream->wide;
		cur->gr.poff = w->poff.short_off;
		cur->gr.poff64 = (const uint8 *) w->poff.long_off;
	}
	return i;
}

static uint8 *
stream_buffer(SiftPostingCursor *c, uint8 **buf, Size *cap, Size n)
{
#ifdef SIFT_TESTING
	SiftPostStream *s = c->stream;
	Size		old = *buf && n + SIFT_KERN_PAD > *cap ? GetMemoryChunkSpace(*buf) : 0;
#endif
	uint8	   *data = sift_simd_window(c->mcxt, buf, cap, n);

#ifdef SIFT_TESTING
	Size		bytes = GetMemoryChunkSpace(c) + GetMemoryChunkSpace(s) + GetMemoryChunkSpace(c->curbuf) + old +
		(s->wins ? GetMemoryChunkSpace(s->wins) : 0) +
		(s->payload ? GetMemoryChunkSpace(s->payload) : 0) + (s->tf ? GetMemoryChunkSpace(s->tf) : 0) +
		(s->decoded ? GetMemoryChunkSpace(s->decoded) : 0) + SIFT_POST_WINDOW * SIFT_BLKS_PER_SB;

	sift_post_stats.stream_cursor_bytes = Max(bytes, sift_post_stats.stream_cursor_bytes);
#endif
	return data;
}

static void
post_group_peek(const sift_cur *cur, uint64_t off, uint8_t out[32])
{
	const SiftPostingCursor *c = (const SiftPostingCursor *) ((const char *) cur - offsetof(SiftPostingCursor, cur));

	post_read(c->sr, c->stream->groups + off, 32, out);
}

static const uint8_t *
post_group_read(sift_cur *cur, uint64_t off, uint32_t len)
{
	SiftPostingCursor *c = (SiftPostingCursor *) ((char *) cur - offsetof(SiftPostingCursor, cur));
	SiftPostStream *s = c->stream;
	uint8	   *dst;

	if (len > 4 * SIFT_GROUP_PAGES * SIFT_MAX_OFF + 32)
		corrupt_blob(&c->info);
	dst = stream_buffer(c, &s->payload, &s->payload_cap, len);
	POST_STAT(stream_groups, 1);
	post_read(c->sr, s->groups + off, len, dst);
	return dst;
}

static void
stream_directory(SiftPostingCursor *c, uint64 tables)
{
	const SiftTermInfo *info = &c->info;
	SiftPostStream *s = c->stream;
	uint64		dir = info->post_off + 12 + 4 * c->ng;
	uint32		width = s->wide ? 8 : 4;
	uint64		initial = 0;
	uint32		base, last;

	s->offsets = dir + (s->wide ? 4 * (c->ng + 1) : 0);
	s->bases = dir + (s->wide ? 0 : 4 * (c->ng + 1));
	metadata_read(c, s->offsets, width, &initial);
	metadata_read(c, s->offsets + width * c->ng, width, &s->plen);
	metadata_read(c, s->bases, sizeof(base), &base);
	metadata_read(c, s->bases + 4 * c->ng, sizeof(last), &last);
	if (initial || base || last != info->df || s->plen > info->codec_len - tables)
		corrupt_blob(info);
}

SiftPostingCursor *
sift_post_open_stream(SiftStreamReader *sr, const SiftTermInfo *info, MemoryContext mcxt)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, post_open_stream_visits, count));
	uint32		head[3];
	Size		len;
	uint64		tables;
	SiftPostingCursor *c;
	SiftPostStream *s;

	if (info->flags & (SIFT_TERM_INLINE | SIFT_TERM_SPARSE))
		return sift_post_open_uncached(sr, info, mcxt);
	len = blob_len(info);
	if (len < sift_limit(blob_keep_min, BLOB_KEEP_MIN))
		return sift_post_open_uncached(sr, info, mcxt);
	if (info->codec_len < sizeof(head) || info->codec_len > len)
		corrupt_blob(info);
	POST_STAT(metadata_bytes, sizeof(head));
	post_read(sr, info->post_off, sizeof(head), head);
	tables = SIFT_GROUPED_BLOB_TABLE_BYTES(head, head[2]);
	if (sift_blob_kind((const uint8 *) head) != SIFT_GROUPED || (((const uint8 *) head)[0] >> 4 & ~SIFT_F_POFF64) ||
		head[1] != info->df || head[2] > Min(info->df, (UINT32_MAX >> SIFT_GROUP_SHIFT) + 1) || tables > info->codec_len ||
		ALIGN4(info->codec_len) + (uint64) head[2] * sizeof(SiftGroupScore) > len)
		corrupt_blob(info);

	c = MemoryContextAllocZero(mcxt, sizeof(SiftPostingCursor));
	s = MemoryContextAllocZero(mcxt, sizeof(SiftPostStream));
	c->info = *info;
	c->mcxt = mcxt;
	c->sr = sr;
	c->stream = s;
	c->bloblen = len;
	c->curbuf = cursor_buf(mcxt, info);
	c->ng = head[2];
	s->wide = (((const uint8 *) head)[0] >> 4 & SIFT_F_POFF64) != 0;
	s->groups = info->post_off + tables;
	s->scores = info->post_off + ALIGN4(info->codec_len);
	s->blkrows = s->scores + (uint64) c->ng * sizeof(SiftGroupScore);
	stream_directory(c, tables);
	stream_scores(c);
	s->l1 = s->blkrows + (uint64) s->nrows * SIFT_BLKS_PER_SB;
	if (info->flags & SIFT_TERM_BMW128)
	{
		s->bmw = s->l1;
		c->nbmw = (uint32) SIFT_BMW128_COUNT(info->df);
		s->l1 += (uint64) c->nbmw * sizeof(SiftBmw128);
	}
	s->nib = s->l1 + L1_BYTES(info);
	s->esc = s->nib + NIB_BYTES(info);
	s->end = c->posoff = info->post_off + len;
	if (s->l1 > s->end || (!(info->flags & SIFT_TERM_ALL_TF1) && s->esc > s->end))
		corrupt_blob(info);
	if (info->flags & SIFT_TERM_POS)
	{
		uint64		ckpt_sz = (info->flags & SIFT_TERM_POS64) ? sizeof(uint64) : sizeof(uint32);

		c->poslen = info->pos_len;
		c->nck = ((uint64) info->df + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;
		if ((uint64) c->nck * ckpt_sz > c->poslen)
			corrupt_blob(info);
	}
	sift_post_rewind(c);
	return c;
}

SiftPostingCursor *
sift_post_clone(const SiftPostingCursor *src, MemoryContext mcxt)
{
	SiftPostingCursor *c = MemoryContextAlloc(mcxt, sizeof(SiftPostingCursor));

	*c = *src;
	c->mcxt = mcxt;
	c->bounds = NULL;
	c->win = (PosWin) {0};
	c->cblk = 0;
	c->curbuf = cursor_buf(mcxt, &src->info);
	if (src->stream)
	{
		c->stream = MemoryContextAlloc(mcxt, sizeof(SiftPostStream));
		*c->stream = *src->stream;
		c->stream->payload = c->stream->tf = c->stream->decoded = NULL;
		c->stream->payload_cap = c->stream->tf_cap = c->stream->decoded_cap = 0;
		c->stream->decoded_group = 0;
	}
	sift_post_rewind(c);
	return c;
}

sift_cur *
sift_post_cursor(SiftPostingCursor *c)
{
	return &c->cur;
}

void
sift_post_group_stats(const SiftPostingCursor *c, uint32 *ng, uint32 *nrows)
{
	*ng = c->ng;
	*nrows = c->stream ? c->stream->nrows : 0;
	for (uint32 i = 0; c->gs && i < c->ng; i++)
		*nrows += (c->gs[i].flags & SIFT_GS_BLKBOUND) != 0;
}

bool
sift_post_has_bmw128(const SiftPostingCursor *c)
{
	return c->nbmw > 0;
}

float4
sift_post_bmw128_ub(SiftPostingCursor *c, uint32 rank_lo, uint32 rank_hi,
					float4 k1, float4 b, float4 avgdl, float4 w_scale)
{
	uint32		blo,
				bhi;
	float4		best = 0.0f,
				k1_1mb = k1 * (1.0f - b),
				k1_b_inv = avgdl > 0.0f ? (k1 * b / avgdl) : 0.0f;

	if (c->nbmw == 0 || rank_lo >= rank_hi || rank_lo >= c->info.df)
		return -1.0f;
	if (rank_hi > c->info.df)
		rank_hi = c->info.df;
	blo = rank_lo >> SIFT_BMW128_SHIFT;
	bhi = (rank_hi - 1) >> SIFT_BMW128_SHIFT;
	if (bhi >= c->nbmw)
		bhi = c->nbmw - 1;
	if (c->bmw)
	{
		for (uint32 i = blo; i <= bhi; i++)
		{
			SiftBmw128	hdr = c->bmw[i];
			float4		tf = (float4) hdr.max_tf,
						denom = tf + k1_1mb + k1_b_inv * (float4) hdr.min_dl,
						s = denom > 0.0f ? (w_scale * tf / denom) : w_scale;

			if (s > best)
				best = s;
		}
	}
	else
	{
		SiftBmw128	buf[64];

		for (uint32 i = blo; i <= bhi;)
		{
			uint32		n = Min(bhi - i + 1, (uint32) lengthof(buf));

			post_read(c->sr, c->stream->bmw + (uint64) i * sizeof(SiftBmw128),
					  (Size) n * sizeof(SiftBmw128), buf);
			for (uint32 j = 0; j < n; j++)
			{
				float4		tf = (float4) buf[j].max_tf,
							denom = tf + k1_1mb + k1_b_inv * (float4) buf[j].min_dl,
							s = denom > 0.0f ? (w_scale * tf / denom) : w_scale;

				if (s > best)
					best = s;
			}
			i += n;
		}
	}
	return best > 0.0f ? best * (1.0f + 1e-5f) : 0.0f;
}

void
sift_post_rewind(SiftPostingCursor *c)
{
	if (c->stream)
	{
		sift_cur_window(&c->cur, c->ng, c->info.df, c->stream->plen, c->curbuf, post_locate, post_group_read);
		c->cur.group_peek = post_group_peek;
	}
	else if (c->blob)
		sift_cur_blob(&c->cur, c->blob, c->info.codec_len, c->curbuf);
	else
		sift_cur_tids(&c->cur, c->info.inline_keys, c->info.df, c->curbuf);
	memset(&c->next, 0, sizeof(SiftTfPos));
}

/* Terms with at least this many groups have their bounds kept in the segment cache */
#define BOUNDS_CACHE_MIN_NG	64

uint8
sift_post_max_bound(const SiftPostingCursor *c)
{
	return c->info.max_bound;
}

const SiftGroupBounds *
sift_post_bounds(SiftPostingCursor *c, int *n)
{
	sift_phase_visit(sift_resource_id(bm25_rank_stream, post_bounds_visits, count));
	if (c->stream)
	{
		*n = c->ng;
		return NULL;
	}
	if (c->bounds == NULL && c->gs)
	{
		void	   *handle = NULL;
		Size		bytes = Max(c->ng, 1) * sizeof(SiftGroupBounds);
		void	   *obj = NULL;
		bool		kept = c->sr != NULL && !c->uncached && c->ng >= BOUNDS_CACHE_MIN_NG;

		/* the bounds of a long term are kept for the next query of the backend: unpacking them is a pass over the term's groups */
		if (kept && sift_segcache_get(c->sr, SIFT_SEGCACHE_BOUNDS, c->info.post_off, bytes, c->mcxt, &obj, &handle))
		{
			c->bounds = obj;
			*n = c->nbounds = c->ng;
			return c->bounds;
		}
		/* check-memory: allow at most one SiftGroupBounds per superblock of the term */
		c->bounds = kept ? obj : MemoryContextAllocHuge(c->mcxt, bytes);
		expand_bounds(c->bounds, BLOB_KEYS(c->blob), c->gs, c->blkrows, c->ng);
		if (handle)
			sift_segcache_ready(handle);
		c->nbounds = c->ng;
	}
	else if (c->bounds == NULL)
	{
		uint32		lo = 0,
					hi = 0;

		sift_post_rewind(c);
		if (c->blob && c->info.df > SIFT_SPAN_MIN_DF)
		{
			sift_cur_gid_span(&c->cur, &lo, &hi);
			if (hi < lo)
				corrupt_blob(&c->info);
		}
		if (c->blob && c->info.df > SIFT_SPAN_MIN_DF && c->info.df > hi - lo)
		{
			/* at least a posting per SB on average: every SB between the first and the last, decoding nothing */
			c->nbounds = (int) (hi - lo + 1);
			/* check-memory: allow at most one SiftGroupBounds per superblock in [lo, hi] */
			c->bounds = MemoryContextAllocHuge(c->mcxt, (Size) Max(c->nbounds, 1) * sizeof(SiftGroupBounds));
			for (uint32 i = 0; i < (uint32) c->nbounds; i++)
			{
				c->bounds[i].gid = lo + i;
				c->bounds[i].bound = c->info.max_bound;
				memset(c->bounds[i].blk_bound, c->info.max_bound, SIFT_BLKS_PER_SB);
			}
		}
		else
		{
			Size		cap = c->blob && c->info.df > SIFT_SPAN_MIN_DF ?
				Min((Size) c->info.df, (Size) hi - lo + 1) :
				Max((Size) c->info.df, 1);
			/* check-memory: allow bounded by Min(df, superblock span) */
			uint32	   *gid = MemoryContextAllocHuge(CurrentMemoryContext, cap * sizeof(uint32));

			c->nbounds = (int) sift_cur_gids(&c->cur, gid);
			/* check-memory: allow bounded by Min(df, superblock span) */
			c->bounds = MemoryContextAllocHuge(c->mcxt, (Size) Max(c->nbounds, 1) * sizeof(SiftGroupBounds));
			for (uint32 i = 0; i < (uint32) c->nbounds; i++)
			{
				c->bounds[i].gid = gid[i];
				c->bounds[i].bound = c->info.max_bound;
				memset(c->bounds[i].blk_bound, c->info.max_bound, SIFT_BLKS_PER_SB);
			}
			pfree(gid);
		}
		sift_post_rewind(c);
	}
	*n = c->nbounds;
	return c->bounds;
}

/* Escape nibbles (15) among the first n nibbles, 16 per step */
static uint32
escapes(const uint8 *nib, uint32 n)
{
	uint32		esc = 0,
				i = 0;

	for (; i + 16 <= n; i += 16)
	{
		uint64		w;

		memcpy(&w, nib + i / 2, 8);
		w &= w >> 1;
		w &= w >> 2;
		esc += sift_pc64(w & 0x1111111111111111ULL);
	}
	for (; i < n; i++)
		esc += ((nib[i >> 1] >> ((i & 1) * 4)) & 15) == 15;
	return esc;
}

/* Escape nibbles among the n nibbles from nibble index a */
static uint32
escapes_from(const uint8 *nib, uint32 a, uint32 n)
{
	uint32		esc = 0;

	if ((a & 1) && n)
		esc = ((nib[a >> 1] >> 4) & 15) == 15, a++, n--;
	return esc + escapes(nib + a / 2, n);
}

/* Set bits among the n of l1 from bit r on: the nibbles the tf stream holds for those ranks */
static uint32
l1_count(const uint8 *l1, uint32 r, uint32 n)
{
	uint32		cnt = 0,
				head = (r % 8) ? Min(8 - r % 8, n) : 0;

	if (head)
		cnt = sift_pc64((l1[r / 8] >> (r % 8)) & ((1u << head) - 1)), r += head, n -= head;
	cnt += sift_popcount(l1 + r / 8, n / 8);
	if (n % 8)
		cnt += sift_pc64(l1[(r + n) / 8] & ((1u << (n % 8)) - 1));
	return cnt;
}

/*
 * Stream position of rank r (LIST random access): counted on from the position the last decode left (c->next) when that lies
 * at or before r, from the start otherwise, so the blocks of a term in rank order cost one pass over its L1 bits in all
 */
static SiftTfPos
list_tf_seek(const SiftPostingCursor *c, uint32 r)
{
	SiftTfPos	pos = c->next.rank <= r ? c->next : (SiftTfPos) {0, 0, 0};

	if (r > pos.rank)
	{
		uint32		skip = l1_count(c->l1, pos.rank, r - pos.rank);

		if (pos.nib > c->info.nnib || skip > c->info.nnib - pos.nib)
			sift_codec_corrupt("tf stream: the L1 bits count more nibbles than the stream holds");
		pos.esc += escapes_from(c->nib, pos.nib, skip);
		pos.rank = r;
		pos.nib += skip;
	}
	return pos;
}

/*
 * The kernels read 64 bytes at the nibble and escape positions they reach, so the group's n ranks from pos must find the nibbles
 * their L1 bits count and the escape bytes of their escape nibbles inside the stream (the escapes are counted only when the
 * stream could end before them: the stream holds one escape byte per escape nibble of the term)
 */
static void
tf_check(const SiftPostingCursor *c, const SiftTfPos *pos, uint32 n)
{
	const SiftTermInfo *info = &c->info;
	uint64		elen = c->blob + c->bloblen - c->esc;
	uint32		nn;

	if (pos->nib > info->nnib)
		sift_codec_corrupt("tf stream: a group starts past the nibbles");
	nn = l1_count(c->l1, pos->rank, n);
	if (nn > info->nnib - pos->nib)
		sift_codec_corrupt("tf stream: the nibbles of a group are not inside the stream");
	if (pos->esc > elen || (nn > elen - pos->esc && escapes_from(c->nib, pos->nib, nn) > elen - pos->esc))
		sift_codec_corrupt("tf stream: the escape bytes of a group are not inside the stream");
}

bool
sift_post_group_all_tf1(SiftPostingCursor *c)
{
	if (c->info.flags & SIFT_TERM_INLINE)
		return false;
	if (c->info.flags & SIFT_TERM_ALL_TF1)
		return true;
	if (c->stream)
	{
		SiftPostWindow *w = post_window(c, c->cur.gr.i);

		return (w->score[c->cur.gr.i - w->first].flags & SIFT_GS_ALL_TF1) != 0;
	}
	return c->gs && (c->gs[c->cur.gr.i].flags & SIFT_GS_ALL_TF1);
}

static void
post_stream_tf(SiftPostingCursor *c, uint8 *tf, uint32 n)
{
	const SiftPostStream *s = c->stream;
	SiftPostWindow *w = post_window(c, c->cur.gr.i);
	uint32		i = c->cur.gr.i - w->first,
				base = c->cur.g.base,
				nb = w->score[i].nib_base,
				eb = w->score[i].esc_base,
				ne = i + 1 < w->n ? w->score[i + 1].nib_base : w->next_nib;
	uint64		ee = i + 1 < w->n ? w->score[i + 1].esc_base : w->next_esc;

	Size		lbytes = ((uint64) (base & 7) + n + 7) / 8,
				nbytes,
				ebytes;
	uint8	   *l1, *nib, *esc;
	SiftTfPos	pos = {base & 7, nb & 1, 0};

	if (c->cur.gr.i + 1 == c->ng)
	{
		ne = c->info.nnib;
		ee = s->end - s->esc;
	}
	if (nb > ne || ne > c->info.nnib || ne - nb > n || eb > ee || ee > s->end - s->esc || ee - eb > n)
		corrupt_blob(&c->info);
	nbytes = ((uint64) ne + 1) / 2 - nb / 2;
	ebytes = ee - eb;
	l1 = stream_buffer(c, &c->stream->tf, &c->stream->tf_cap, lbytes + nbytes + ebytes + 2 * SIFT_KERN_PAD);
	nib = l1 + lbytes + SIFT_KERN_PAD;
	esc = nib + nbytes + SIFT_KERN_PAD;
	memset(l1, 0, lbytes + nbytes + ebytes + 2 * SIFT_KERN_PAD);
	post_read(c->sr, s->l1 + base / 8, lbytes, l1);
	if (nbytes)
		post_read(c->sr, s->nib + nb / 2, nbytes, nib);
	if (ebytes)
		post_read(c->sr, s->esc + eb, ebytes, esc);
	if (l1_count(l1, pos.rank, n) != ne - nb || escapes_from(nib, pos.nib, ne - nb) != ebytes)
		corrupt_blob(&c->info);
	sift_kern->tf_decode(tf, l1, nib, esc, &pos, n);
}

void
sift_post_group_tf(SiftPostingCursor *c, uint8 *tf)
{
	const sift_grp *g = &c->cur.g;
	uint32		n = g->n ? g->n : (uint32) sift_grp_count(g);
	SiftTfPos	pos;

	if (c->info.flags & SIFT_TERM_INLINE)
	{
		memcpy(tf, c->info.inline_tf + g->base, n);
		return;
	}
	if (sift_post_group_all_tf1(c))
	{
		memset(tf, 1, n);
		return;
	}
	if ((uint64) g->base + n > c->info.df)
		sift_codec_corrupt("tf stream: a group lies past the last posting");
	if (c->stream)
	{
		post_stream_tf(c, tf, n);
		return;
	}
	if (c->gs)
		pos = (SiftTfPos) {g->base, c->gs[c->cur.gr.i].nib_base, c->gs[c->cur.gr.i].esc_base};
	else
		pos = list_tf_seek(c, g->base);
	tf_check(c, &pos, n);
	POST_STAT(group_tf, 1);
	sift_kern->tf_decode(tf, c->l1, c->nib, c->esc, &pos, n);
	c->next = pos;
}

void
sift_post_block_tf(SiftPostingCursor *c, uint32 blk_rank, uint32 blk_cnt, uint8 *tf)
{
	const sift_grp *g = &c->cur.g;
	uint32		n = g->n ? g->n : (uint32) sift_grp_count(g);
	SiftTfPos	pos;

	if (blk_cnt == 0)
		return;
	if ((uint64) blk_rank + blk_cnt > n)
		sift_codec_corrupt("tf stream: a block lies past its group");
	if (c->info.flags & SIFT_TERM_INLINE)
	{
		memcpy(tf, c->info.inline_tf + g->base + blk_rank, blk_cnt);
		return;
	}
	if (sift_post_group_all_tf1(c))
	{
		memset(tf, 1, blk_cnt);
		return;
	}
	if ((uint64) g->base + n > c->info.df)
		sift_codec_corrupt("tf stream: a group lies past the last posting");
	if (c->stream)
	{
		SiftPostStream *s = c->stream;
		uint32		group = c->cur.gr.i + 1;

		if (s->decoded_group != group)
		{
			stream_buffer(c, &s->decoded, &s->decoded_cap, n);
			post_stream_tf(c, s->decoded, n);
			s->decoded_group = group;
		}
		memcpy(tf, s->decoded + blk_rank, blk_cnt);
		return;
	}
	if (c->gs)
	{
		pos = (SiftTfPos) {g->base, c->gs[c->cur.gr.i].nib_base, c->gs[c->cur.gr.i].esc_base};
		if (blk_rank > 0)
		{
			uint32		skip = l1_count(c->l1, pos.rank, blk_rank);

			if (pos.nib > c->info.nnib || skip > c->info.nnib - pos.nib)
				sift_codec_corrupt("tf stream: the nibbles before a block are not inside the stream");
			pos.esc += escapes_from(c->nib, pos.nib, skip);
			pos.rank += blk_rank;
			pos.nib += skip;
		}
	}
	else
		pos = list_tf_seek(c, g->base + blk_rank);
	tf_check(c, &pos, blk_cnt);
	POST_STAT(block_tf, 1);
	sift_kern->tf_decode(tf, c->l1, c->nib, c->esc, &pos, blk_cnt);
	if (!c->gs)
		c->next = pos;
}

static inline uint32
nibble(const uint8 *nib, uint32 i)
{
	return (nib[i >> 1] >> ((i & 1) * 4)) & 15;
}

void
sift_post_check(SiftPostingCursor *c)
{
	const SiftTermInfo *info = &c->info;
	const uint8 *end = c->blob + c->bloblen;
	const uint32 *base = c->gs ? (BLOB_KEYS(c->blob) + ((c->blob[0] >> 4 & SIFT_F_POFF64) ? c->ng : 2 * c->ng + 1)) : NULL;
	uint32		nib = 0,
				esc = 0;

	if (c->blob == NULL)
	{
		for (uint32 i = 0; i < info->df; i++)
			if (info->inline_tf[i] == 0 || (i > 0 && info->inline_keys[i] <= info->inline_keys[i - 1]) ||
				((info->flags & SIFT_TERM_ALL_TF1) && info->inline_tf[i] != 1))
				corrupt_blob(info);
		return;
	}
	if ((info->flags & SIFT_TERM_ALL_TF1) ? info->nnib != 0 || (c->l1 && c->l1 != end) : c->l1 == NULL || info->nnib == 0)
		corrupt_blob(info);
	if (c->gs && BLOB_NG(c->blob) != c->ng)
		corrupt_blob(info);
	for (uint32 g = 0, r = 0; g < Max(c->ng, 1); g++)
	{
		uint32		hi = c->gs ? base[g + 1] : info->df;
		bool		tf1 = true;

		if (c->gs && (base[g] != r || hi > info->df || c->gs[g].nib_base != nib || c->gs[g].esc_base != esc))
			corrupt_blob(info);
		for (; r < hi && !(info->flags & SIFT_TERM_ALL_TF1); r++)
			if ((c->l1[r >> 3] >> (r & 7)) & 1)
			{
				if (nib >= info->nnib)
					corrupt_blob(info);
				tf1 = false;
				esc += nibble(c->nib, nib++) == 15;
			}
		r = hi;
		if (c->gs && tf1 != ((c->gs[g].flags & SIFT_GS_ALL_TF1) != 0))
			corrupt_blob(info);
	}
	if (!(info->flags & SIFT_TERM_ALL_TF1) &&
		(nib != info->nnib || c->esc + esc != end ||
		 (info->df % 8 && c->l1[info->df / 8] >> (info->df % 8)) ||
		 (info->nnib % 2 && nibble(c->nib, info->nnib) != 0)))
		corrupt_blob(info);
}
