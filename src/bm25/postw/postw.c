/* bm25/postw/postw.c - term blob writer: encodes the postings of a term, staging large terms in spools (spool.c)
 * (layout in bm25/posting/posting.h).
 */
#include "bm25/postw/int.h"
#include "bm25/bitmap/kern.h"

int			sift_grouped_min_df = SIFT_GROUPED_MIN_DF;
#ifdef SIFT_TESTING
int			sift_test_blob_max = 0;
#endif

void
sift_postw_field(SiftPostingWriter *w, int field)
{
	float4		avg = field < 0 ? w->avgdl : w->avgdl_ref[field];

	w->field_length_unknown = field >= 0 && avg <= 0;
	if (avg <= 0 || avg == w->ref.avgdl)
		return;
	w->ref.avgdl = avg;
	if (w->bound1)
		memset(w->bound1, 0, w->nbound1);
}

SiftPostingWriter *
sift_postw_begin(SiftStreamWriter *sw, const SiftScoreRef *ref, MemoryContext mcxt)
{
	SiftPostingWriter *w = MemoryContextAllocZero(mcxt, sizeof(SiftPostingWriter));

	w->sw = sw;
	w->mcxt = mcxt;
	w->ref.k1 = ref->k1;
	w->ref.b = ref->b;
	w->ref.avgdl = ref->avgdl;
	memcpy(w->avgdl_ref, ref->avgdl_ref, sizeof(w->avgdl_ref));
	w->avgdl = ref->avgdl;
	w->grouped_min = (uint32) sift_grouped_min_df;
	w->ctype = SIFT_CT_AUTO;
	return w;
}

static pg_noinline void
bound1_grow(SiftPostingWriter *w, uint16 dl)
{
	uint32		n = Min(Max(256, pg_nextpower2_32((uint32) dl + 1)), SIFT_MAX_DL + 1);

	w->bound1 = w->bound1 ? repalloc(w->bound1, n) : MemoryContextAlloc(w->mcxt, n);
	memset(w->bound1 + w->nbound1, 0, n - w->nbound1);
	w->nbound1 = n;
}

static inline uint8
bound_of(SiftPostingWriter *w, uint8 tf, uint16 dl)
{
	if (tf > 1)
		return sift_kern_bound_u8(&w->ref, tf, dl);
	if (unlikely(dl >= w->nbound1))
		bound1_grow(w, dl);
	if (w->bound1[dl] == 0)
		w->bound1[dl] = sift_kern_bound_u8(&w->ref, 1, dl);
	return w->bound1[dl];
}

void
postw_blob_too_big(bool fmt64)
{
	ereport(ERROR,
			(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
			 errmsg("sift: postings of one term exceed %s", fmt64 ? "256 GB" : "4 GB"),
			 errhint("Partition the table so that each index holds fewer documents with the term.")));
}

static void
bmw_emit(SiftPostingWriter *w, bool staged)
{
	if (staged && w->sp)
	{
		sift_spool_write(w->sp->bmw, &w->bmw_cur, sizeof(w->bmw_cur));
		w->sp->nbmw++;
	}
	else
	{
		if (w->nbmw == w->bmwcap)
		{
			const uint32 cap = Max(64, w->bmwcap * 2);
			sift_regrow_safe(w->mcxt, w->bmw, w->bmwcap, cap, sizeof(SiftBmw128));
		}
		w->bmw[w->nbmw++] = w->bmw_cur;
	}
	w->bmw_in = 0;
}

static pg_attribute_always_inline void
bmw_put(SiftPostingWriter *w, uint8 tf, uint16 dl, bool staged)
{
	if (w->bmw_in == 0)
		w->bmw_cur = (SiftBmw128) {.max_tf = tf, .flags = 0, .min_dl = dl};
	else
	{
		if (tf > w->bmw_cur.max_tf)
			w->bmw_cur.max_tf = tf;
		if (dl < w->bmw_cur.min_dl)
			w->bmw_cur.min_dl = dl;
	}
	if (++w->bmw_in == SIFT_BMW128_SIZE)
		bmw_emit(w, staged);
}

static void
bmw_put_batch(SiftPostingWriter *w, const uint8 *tf, const uint16 *dl, int n, bool staged)
{
	int			i = 0;

	while (i < n)
	{
		uint32		chunk = Min((uint32) (n - i), SIFT_BMW128_SIZE - w->bmw_in);

		if (chunk >= 16)
		{
			uint8		mtf;
			uint16		mdl;

			sift_k->bmw_minmax(tf + i, dl + i, chunk, w->field_length_unknown, &mtf, &mdl);
			if (w->bmw_in == 0)
				w->bmw_cur = (SiftBmw128) {.max_tf = mtf, .flags = 0, .min_dl = mdl};
			else
			{
				if (mtf > w->bmw_cur.max_tf)
					w->bmw_cur.max_tf = mtf;
				if (mdl < w->bmw_cur.min_dl)
					w->bmw_cur.min_dl = mdl;
			}
			w->bmw_in += chunk;
			if (w->bmw_in == SIFT_BMW128_SIZE)
				bmw_emit(w, staged);
			i += (int) chunk;
		}
		else
		{
			for (uint32 j = 0; j < chunk; j++, i++)
				bmw_put(w, tf[i], w->field_length_unknown ? 0 : dl[i], staged);
		}
	}
}

/* The checkpoint of the posting at rank (a multiple of SIFT_POS_EVERY) in the term: the record bytes before it */
static pg_attribute_always_inline void
ckpt_put(SiftPostingWriter *w, uint64 rank, uint64 at)
{
	check_blob_size(w, at);
	if (w->sp)
		ckpt_write_one(w->sp->ckpt, at, w->fmt64);
	else
		w->ckpt[rank / SIFT_POS_EVERY] = at, w->nck = rank / SIFT_POS_EVERY + 1;
}

static void
pos_append(SiftPostingWriter *w, const uint8 *pos, Size len)
{
	check_blob_size(w, (uint64) w->poslen + len);
	if (w->sp)
		sift_spool_write(w->sp->pos, pos, len);
	else
	{
		if (w->poslen + len > w->poscap)
		{
			const Size	cap = Max(w->poslen + len, Max(4096, w->poscap * 2));

			sift_regrow_safe(w->mcxt, w->pos, w->poscap, cap, 1);
		}
		if (len)
			memcpy(w->pos + w->poslen, pos, len);
	}
	w->poslen += len;
}

static void
pos_block_put(SiftPostingWriter *w, const uint8 *pos, Size len, uint64 rank, uint32 n)
{
	w->blk.len = 0;
	sift_posblk_put(pos, len, n, &w->blk);
	ckpt_put(w, rank, w->poslen);
	pos_append(w, w->blk.data, w->blk.len);
	w->raw.len = 0;
}

/* The records of the current block move to rawfile once the term is staged and they exceed a page, or a streamed record joins them */
static void
pos_raw_stream(SiftPostingWriter *w)
{
	if (w->rawstream)
		return;
	if (w->rawfile == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(w->mcxt);

		w->rawfile = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
	}
	SIFT_INVARIANT(BufFileSeek(w->rawfile, 0, 0, SEEK_SET) == 0, "sift: could not rewind the raw position block");
	BufFileWrite(w->rawfile, w->raw.data, w->raw.len);
	w->rawlen = w->raw.len;
	w->raw.len = 0;
	w->rawstream = true;
}

static void
pos_raw_add(SiftPostingWriter *w, const uint8 *pos, Size len)
{
	Size		need = w->raw.len + len;

	if (w->sp && need > BLCKSZ)
		pos_raw_stream(w);
	if (w->rawstream)
	{
		check_blob_size(w, (uint64) w->poslen + w->rawlen + len);
		BufFileWrite(w->rawfile, pos, len);
		w->rawlen += len;
		return;
	}
	if (need > w->raw.cap)
	{
		const Size	cap = TYPEALIGN(BLCKSZ, need);

		/* check-memory: allow bounded by the raw records of one position block */
		sift_regrow_safe(w->mcxt, w->raw.data, w->raw.cap, cap, 1);
	}
	memcpy(w->raw.data + w->raw.len, pos, len);
	w->raw.len = need;
}

/* The current block, of the n postings from rank, encoded into the term's positions */
void
postw_pos_block_end(SiftPostingWriter *w, uint64 rank, uint32 n)
{
	if (!w->rawstream)
	{
		pos_block_put(w, w->raw.data, w->raw.len, rank, n);
		return;
	}
	ckpt_put(w, rank, w->poslen);
	w->poslen += sift_posblk_stream(w->rawfile, w->sp->pos, w->rawlen, n);
	check_blob_size(w, w->poslen);
	w->rawstream = false;
}

/* Appends the n postings' records (their lengths in poslen) to the term's, encoding each position block as it completes */
static void
pos_put(SiftPostingWriter *w, const uint8 *pos, const uint32 *poslen, int n, uint64 rank)
{
	if (!w->posblk)
	{
		uint64		len = 0;

		for (int i = 0; i < n; len += poslen[i++])
			if ((rank + i) % SIFT_POS_EVERY == 0)
				ckpt_put(w, rank + i, w->poslen + len);
		pos_append(w, pos, len);
		return;
	}
	for (int i = 0; i < n;)
	{
		uint32		part = rank % SIFT_POS_EVERY;
		int			k = Min(n - i, SIFT_POS_EVERY - part);
		Size		len = 0;

		for (int j = 0; j < k; j++)
			len += poslen[i + j];
		if (part == 0 && k == SIFT_POS_EVERY && (w->sp == NULL || len <= BLCKSZ))
			pos_block_put(w, pos, len, rank, k);
		else
		{
			pos_raw_add(w, pos, len);
			if (part + k == SIFT_POS_EVERY)
				postw_pos_block_end(w, rank - part, SIFT_POS_EVERY);
		}
		pos += len;
		i += k;
		rank += k;
	}
}

/* The record of the posting at rank, read from its source a piece at a time */
static void
pos_source(SiftPostingWriter *w, uint64 rank, const uint8 *prefix, Size len, SiftPositionRead read, void *arg)
{
	uint8		buf[BLCKSZ];

	if (w->posblk)
		pos_raw_stream(w);
	else if (rank % SIFT_POS_EVERY == 0)
		ckpt_put(w, rank, w->poslen);
	do
	{
		if (w->posblk)
			pos_raw_add(w, prefix, len);
		else
			pos_append(w, prefix, len);
		prefix = buf;
		CHECK_FOR_INTERRUPTS();
	} while ((len = read(arg, buf, sizeof(buf))) > 0);
	if (w->posblk && (rank + 1) % SIFT_POS_EVERY == 0)
		postw_pos_block_end(w, rank + 1 - SIFT_POS_EVERY, SIFT_POS_EVERY);
}

/* Bound staging by the posting buffers: the LIST/GROUPED threshold applies to terms encoded in memory. */
#define POSTW_POS_BYTES		24

static inline uint32
spool_limit(const SiftPostingWriter *w, bool haspos)
{
	return haspos ? Max(SIFT_INLINE_MAX + 1, (uint64) w->spool_min * SIFT_POSTW_BYTES / POSTW_POS_BYTES) : w->spool_min;
}

static inline uint64
spool_pos_limit(const SiftPostingWriter *w)
{
	return Max(w->pos_share, (Size) SIFT_INLINE_POS_MAX + 1);
}

/*
 * The postings of a term in memory (staged false), or a term that is staged in files or reaches the size from which it is
 * (staged true, out of line so that the common case keeps its own small frame: the address of a local in it, a stack
 * protector and a larger frame are some 30 instructions for each of the terms of a segment). Records without their
 * lengths come from a source (sift_postw_add_source).
 */
static pg_attribute_always_inline void
postw_add(SiftPostingWriter *w, const SiftKey *keys, const uint8 *tf, const uint16 *dl, int n, const uint8 *pos,
		  const uint32 *poslen, bool staged)
{
	if (w->n + n > w->cap)
	{
		uint32		need = w->n + n;
		uint32		limit = w->spool_min ? spool_limit(w, pos != NULL) : PG_UINT32_MAX;
		uint32		grown = w->cap > PG_UINT32_MAX / 2 ? PG_UINT32_MAX : Max(1024, w->cap * 2);

		/* Cap at spool_limit while below it; grow geometrically once a dense SB exceeds spool_limit. */
		const uint32 cap = need <= limit ? Max(need, Min(grown, limit)) : Max(need, grown);

		w->keys = sift_regrow_to(w->mcxt, w->keys, (Size) cap * sizeof(SiftKey));
		w->tf = sift_regrow_to(w->mcxt, w->tf, cap);
		w->bound = sift_regrow_to(w->mcxt, w->bound, cap);
		w->ckpt = sift_regrow_to(w->mcxt, w->ckpt, (((Size) cap + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY) * sizeof(uint64));
		w->cap = cap;
	}
	if (w->n == 0)
		w->haspos = pos != NULL;
	else
		SIFT_INVARIANT(w->haspos == (pos != NULL), "sift: postings of a term must all have positions or none");
	for (int i = 0; i < n; i++)
	{
		uint16		edl = w->field_length_unknown ? 0 : dl[i];

		SIFT_INVARIANT(!((w->n > 0 || i > 0) && keys[i] <= (i > 0 ? keys[i - 1] : w->keys[w->n - 1])),
					   "sift: postings of a term must arrive in ascending key order");
		SIFT_INVARIANT(tf[i] != 0, "sift: posting with tf 0");
		w->bound[w->n + i] = bound_of(w, tf[i], edl);
		if (w->fmt64 && n < 16)
			bmw_put(w, tf[i], edl, staged);
		if (staged && w->n + i > 0 && SIFT_GID(keys[i]) != SIFT_GID(i > 0 ? keys[i - 1] : w->keys[w->n - 1]))
			w->open_start = w->n + i;
	}
	if (w->fmt64 && n >= 16)
		bmw_put_batch(w, tf, dl, n, staged);
	memcpy(w->keys + w->n, keys, (Size) n * sizeof(SiftKey));
	memcpy(w->tf + w->n, tf, (Size) n);
	if (pos && poslen)
		pos_put(w, pos, poslen, n, w->sp ? w->sp->nstaged + w->n : w->n);
	w->n += n;
	if (!staged)
		return;
	if (w->sp == NULL)
		postw_spool_begin(w);
	if (w->open_start > 0)
		postw_spool_stage(w, w->open_start);
}

static pg_noinline void
postw_add_staged(SiftPostingWriter *w, const SiftKey *keys, const uint8 *tf, const uint16 *dl, int n, const uint8 *pos,
				 const uint32 *poslen)
{
	postw_add(w, keys, tf, dl, n, pos, poslen, true);
}

void
sift_postw_add(SiftPostingWriter *w, const SiftKey *keys, const uint8 *tf, const uint16 *dl, int n,
			   const uint8 *pos, const uint32 *poslen)
{
	uint64		addpos = 0;

	if (n <= 0)
		return;
	if (w->sp == NULL && w->spool_min && pos != NULL)
		for (int i = 0; i < n; i++)
			addpos += poslen[i];
	if (unlikely(w->sp != NULL ||
				 (w->spool_min && (Max((uint64) w->n + n, w->expected) >= spool_limit(w, pos != NULL) ||
								   (pos != NULL && (uint64) w->poslen + w->raw.len + addpos >= spool_pos_limit(w))))))
		postw_add_staged(w, keys, tf, dl, n, pos, poslen);
	else
		postw_add(w, keys, tf, dl, n, pos, poslen, false);
}

void
sift_postw_add_source(SiftPostingWriter *w, SiftKey key, uint8 tf, uint16 dl, const uint8 *prefix, Size len,
					  SiftPositionRead read, void *arg)
{
	postw_add_staged(w, &key, &tf, &dl, 1, prefix, NULL);
	pos_source(w, w->sp->nstaged + w->n - 1, prefix, len, read, arg);
}

static void
out_grow(SiftPostingWriter *w, Size len)
{
	if (len > w->outcap)
	{
		const Size	cap = Max(len, Max(4096, w->outcap * 2));

		sift_regrow_safe(w->mcxt, w->out, w->outcap, cap, 1);
	}
}

uint8 *
postw_out_buf(SiftPostingWriter *w, Size len)
{
	out_grow(w, len);
	memset(w->out, 0, len);
	return w->out;
}

/* Group scores, block bound rows, and Format 11 window dir + dense TF ckpts, in codec group order */
static void
fill_groups(SiftPostingWriter *w, SiftGroupScore *gs, uint8 *rows, SiftWinDirEnt *windir, SiftTfCkpt *ckpts)
{
	uint32		nib = 0,
				esc = 0,
				nrows = 0,
				win_in = 0,
				win_row_prefix = 0,
				win_last_gid = 0;
	uint8		win_max_bound = 0;

	for (uint32 i = 0, j, g = 0; i < w->n; i = j, g++)
	{
		SiftTfCkpt	ckpt;
		bool		has_ckpt = false;

		if (windir && win_in == 0)
		{
			win_row_prefix = nrows;
			win_max_bound = 0;
		}
		if (group_score(w, i, w->n, &j, &nib, &esc, &gs[g], rows, g, &ckpt, &has_ckpt))
			rows += SIFT_BLKS_PER_SB, nrows++;
		if (has_ckpt && ckpts)
			*ckpts++ = ckpt;
		if (windir)
		{
			win_last_gid = SIFT_GID(w->keys[i]);
			win_max_bound = Max(win_max_bound, gs[g].bound);
			if (++win_in == SIFT_POST_WINDOW)
			{
				sift_put_u24(windir->last_gid, win_last_gid);
				windir->max_bound = win_max_bound;
				windir->row_prefix = win_row_prefix;
				windir++;
				win_in = 0;
			}
		}
	}
	if (windir && win_in > 0)
	{
		sift_put_u24(windir->last_gid, win_last_gid);
		windir->max_bound = win_max_bound;
		windir->row_prefix = win_row_prefix;
	}
}

/* Superblock groups of the term, those that carry a blk_bound row, and Format 11 dense TF checkpoints */
static void
count_groups(const SiftPostingWriter *w, uint32 n, uint32 *ng, uint32 *nrows, uint32 *ntf_ckpts)
{
	*ng = *nrows = *ntf_ckpts = 0;
	for (uint32 i = 0, j; i < n; i = j, ++*ng)
	{
		bool		tf1 = true;

		for (j = i; j < n && SIFT_GID(w->keys[j]) == SIFT_GID(w->keys[i]); j++)
			if (w->tf[j] > 1)
				tf1 = false;
		*nrows += j - i >= SIFT_BLKBOUND_MIN;
		if (w->fmt11 && !tf1 && j - i >= SIFT_TF_CKPT_MIN)
			(*ntf_ckpts)++;
	}
}

/* Encode a LIST codec blob and emit Format 11 SiftListRestart records every 8 Elias-Fano blocks */
static uint64
encode_list_restarts(const SiftPostingWriter *w, uint32 n, uint8 *out, uint8 *restarts)
{
	sift_list_enc e;
	uint32		maxoff = 1,
				nib = 0,
				esc = 0,
				b = 0,
				ri = 0;
	uint64		off;

	for (uint32 i = 0; i < n; i++)
		maxoff = Max(maxoff, SIFT_OFF(w->keys[i]));
	off = sift_list_head(&e, n, maxoff, out);
	for (uint32 i = 0; i < n; i += SIFT_LIST_BLOCK, b++)
	{
		uint32		k = Min(n - i, SIFT_LIST_BLOCK);

		if (b > 0 && b % SIFT_LIST_RESTART_BLOCKS == 0)
		{
			SiftListRestart r = {.codec_off = off,.prev_key = e.prev,.nib_base = nib,.esc_base = esc};

			memcpy(restarts + (Size) ri++ * sizeof(r), &r, sizeof(r));
		}
		off += sift_list_block(&e, w->keys + i, k, out + off);
		for (uint32 j = 0; j < k; j++)
			if (w->tf[i + j] > 1)
				nib++, esc += w->tf[i + j] >= 17;
	}
	return off;
}

/*
 * Is GROUPED within 10% of LIST for the term, sidecar included (a small bias kept for its seek and bound speed on dense terms)?
 * A df below SIFT_GROUPED_MIN_DF only reaches here when a test build lowered grouped_min_df to force GROUPED.
 */
static bool
grouped_pays(const SiftPostingWriter *w, uint32 n, sift_enc_opts *opts, uint32 *ng, uint32 *nrows, uint32 *ntf_ckpts)
{
	sift_enc_opts lopts = {.kind = SIFT_LIST,.ctype = opts->ctype};
	size_t		gbytes,
				lbytes;

	count_groups(w, n, ng, nrows, ntf_ckpts);
	if (n < SIFT_GROUPED_MIN_DF)
		return true;
	opts->kind = SIFT_GROUPED;
	gbytes = sift_encode(w->keys, NULL, NULL, n, opts, NULL) + (size_t) *ng * sizeof(SiftGroupScore) +
		(size_t) *nrows * SIFT_BLKS_PER_SB;
	lbytes = sift_encode(w->keys, NULL, NULL, n, &lopts, NULL);
	if (w->fmt11)
	{
		size_t		nwin = ((size_t) *ng + SIFT_POST_WINDOW - 1) / SIFT_POST_WINDOW;

		gbytes += sizeof(SiftGroupedSideHdr) + nwin * sizeof(SiftWinDirEnt) + (size_t) *ntf_ckpts * sizeof(SiftTfCkpt);
		lbytes += (size_t) SIFT_LIST_RESTART_COUNT(n) * sizeof(SiftListRestart);
	}
	return GROUPED_PAYS(gbytes, lbytes);
}

/*
 * Encodes the term's postings into w->out, filling info but for post_off;
 * returns the term blob, NULL for an inline term (which has none).
 */
static const uint8 *
postw_encode(SiftPostingWriter *w, SiftTermInfo *info)
{
	uint32		n = w->n,
				nesc = 0,
				ng = 0,
				nrows = 0,
				ntf_ckpts = 0;
	sift_enc_opts opts = {0};
	uint64		clen,
				side,
				total,
				posoff = 0,
				nck = 0;
	uint8	   *out;
	Size		inline_len = w->posblk ? w->raw.len : w->poslen;

	SIFT_INVARIANT(n != 0, "sift: term without postings");
	memset(info, 0, sizeof(SiftTermInfo));
	info->df = n;
	sift_k->postw_stats(w->bound, w->tf, n, &info->max_bound, &info->nnib, &nesc);
	if (info->nnib == 0)
		info->flags |= SIFT_TERM_ALL_TF1;
	if (n <= SIFT_INLINE_MAX && (!w->haspos || inline_len <= SIFT_INLINE_POS_MAX))
	{
		info->flags |= SIFT_TERM_INLINE;
		memcpy(info->inline_keys, w->keys, n * sizeof(SiftKey));
		memcpy(info->inline_tf, w->tf, n);
		if (w->haspos)
		{
			info->flags |= SIFT_TERM_POS;
			info->pos_len = inline_len;
			info->inline_pos = w->posblk ? w->raw.data : w->pos;
		}
		return NULL;
	}
	if (w->raw.len)
		pos_block_put(w, w->raw.data, w->raw.len, n - n % SIFT_POS_EVERY, n % SIFT_POS_EVERY);
	opts.ctype = w->ctype;
	opts.poff64 = 0;
	/* STOR[STOR-BM25-01]: cost-based LIST vs GROUPED selection (avoids 24-40B/SB metadata on sparse df>=8192) */
	opts.kind = n >= w->grouped_min && grouped_pays(w, n, &opts, &ng, &nrows, &ntf_ckpts) ? SIFT_GROUPED : SIFT_LIST;
	if (opts.kind == SIFT_LIST)
		info->flags |= SIFT_TERM_SPARSE, ng = nrows = ntf_ckpts = 0;
	clen = sift_encode(w->keys, NULL, NULL, n, &opts, NULL);
	if (opts.kind == SIFT_GROUPED && w->fmt64 && clen > PG_UINT32_MAX)
	{
		opts.poff64 = 1;
		clen = sift_encode(w->keys, NULL, NULL, n, &opts, NULL);
	}
	if (w->fmt64 && n >= SIFT_BMW128_SIZE)
		info->flags |= SIFT_TERM_BMW128;
	if (w->fmt11)
		info->flags |= SIFT_TERM_FMT11;
	{
		uint64		nbmw = (info->flags & SIFT_TERM_BMW128) ? SIFT_BMW128_COUNT(n) : 0;
		uint64		ckpt_sz = w->fmt64 ? sizeof(uint64) : sizeof(uint32);
		uint64		nwin = (w->fmt11 && ng) ? ((uint64) ng + SIFT_POST_WINDOW - 1) / SIFT_POST_WINDOW : 0;
		uint64		nlr = (w->fmt11 && opts.kind == SIFT_LIST) ? SIFT_LIST_RESTART_COUNT(n) : 0;
		uint64		fmt11_side = ng && w->fmt11 ?
			sizeof(SiftGroupedSideHdr) + nwin * sizeof(SiftWinDirEnt) + (uint64) ntf_ckpts * sizeof(SiftTfCkpt) :
			nlr * sizeof(SiftListRestart);

		side = fmt11_side + (uint64) ng * sizeof(SiftGroupScore) + (uint64) nrows * SIFT_BLKS_PER_SB + nbmw * sizeof(SiftBmw128) +
			(info->nnib ? ((uint64) n + 7) / 8 + ((uint64) info->nnib + 1) / 2 + nesc : 0);
		total = side ? ALIGN4(clen) + side : clen;
		if (w->haspos)
			posoff = total, nck = ((uint64) n + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY * ckpt_sz, total += nck + w->poslen;
		check_blob_size(w, total);
		out = postw_out_buf(w, total);
		if (nlr > 0)
			SIFT_INVARIANT(encode_list_restarts(w, n, out, out + ALIGN4(clen)) == clen, "sift: codec size mismatch");
		else
			SIFT_INVARIANT(sift_encode(w->keys, NULL, NULL, n, &opts, out) == clen, "sift: codec size mismatch");
		if (side)
		{
			uint8	   *p = out + ALIGN4(clen);

			if (ng)
			{
				SiftWinDirEnt *wd = NULL;
				SiftTfCkpt *ck = NULL;

				if (w->fmt11)
				{
					SiftGroupedSideHdr hdr = {.total_rows = nrows,.total_tf_ckpts = ntf_ckpts};

					memcpy(p, &hdr, sizeof(hdr));
					p += sizeof(hdr);
					wd = (SiftWinDirEnt *) p;
					p += nwin * sizeof(SiftWinDirEnt);
				}
				if (w->fmt11 && ntf_ckpts)
					ck = (SiftTfCkpt *) (p + (uint64) ng * sizeof(SiftGroupScore) + (uint64) nrows * SIFT_BLKS_PER_SB);
				fill_groups(w, (SiftGroupScore *) p, p + (uint64) ng * sizeof(SiftGroupScore), wd, ck);
				p += (uint64) ng * sizeof(SiftGroupScore) + (uint64) nrows * SIFT_BLKS_PER_SB + (uint64) ntf_ckpts * sizeof(SiftTfCkpt);
			}
			else if (nlr > 0)
				p += nlr * sizeof(SiftListRestart);
			if (nbmw > 0)
			{
				if (w->nbmw > 0)
					memcpy(p, w->bmw, (Size) w->nbmw * sizeof(SiftBmw128)), p += (Size) w->nbmw * sizeof(SiftBmw128);
				if (w->bmw_in > 0)
					memcpy(p, &w->bmw_cur, sizeof(SiftBmw128)), p += sizeof(SiftBmw128);
			}
			if (info->nnib)
			{
				SiftTfPos	pos = {0};
				uint8	   *nib = p + (n + 7) / 8;

				sift_kern_tf_encode(p, nib, nib + (info->nnib + 1) / 2, &pos, w->tf, n);
			}
		}
		if (w->haspos)
		{
			uint32		nc = ((uint64) n + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;

			info->flags |= SIFT_TERM_POS | (w->posblk ? SIFT_TERM_POS2 : 0) | (w->fmt64 ? SIFT_TERM_POS64 : 0);
			memcpy(out + posoff + nck, w->pos, w->poslen);
			if (w->fmt64)
				memcpy(out + posoff, w->ckpt, nck);
			else
				for (uint32 i = 0; i < nc; i++)
					memcpy(out + posoff + (Size) i * sizeof(uint32), &(uint32) {(uint32) w->ckpt[i]}, sizeof(uint32));
			info->pos_len = total - posoff;
		}
	}
	info->post_len = total;
	info->codec_len = clen;
	return out;
}

/* The position stream is written in blocks (segment format 4) */
void
sift_postw_posblk(SiftPostingWriter *w)
{
	w->posblk = true;
	w->blk.mcxt = w->mcxt;
}

/* Format 2.1: 64-bit poff/ckpt + 128-doc BMW headers */
void
sift_postw_f21(SiftPostingWriter *w)
{
	w->fmt64 = true;
}

/* Format 11: window directory, blk_mask, dense TF checkpoints, LIST restarts */
void
sift_postw_fmt11(SiftPostingWriter *w)
{
	w->fmt11 = true;
}

/* The containers of the GROUPED terms may be PACKED (segment format 3) */
void
sift_postw_pack(SiftPostingWriter *w)
{
	w->ctype = SIFT_CT_PACKED;
}

void
sift_postw_spool(SiftPostingWriter *w, Size term_bytes)
{
	if (w->sw)
	{
		w->spool_min = (uint32) Min(Max(term_bytes / SIFT_POSTW_BYTES, SIFT_INLINE_MAX + 1), PG_INT32_MAX);
		w->pos_share = term_bytes / 2;
	}
}

void
sift_postw_expect(SiftPostingWriter *w, uint64 df)
{
	w->expected = df;
}

/*
 * The term is written: its arrays start over at their first size once a term of more than POSTW_KEEP postings (a stop word) has grown them, so that the
 * rest of the segment does not hold the peak
 */
static void
term_done(SiftPostingWriter *w)
{
	/* MEM[MEM-BM25-10]: SiftPostingWriter bound1 + posting arrays (64KB inline bound1 + unshrunk high-water arrays) */
	if (w->cap > POSTW_KEEP)
	{
		pfree(w->keys);
		pfree(w->tf);
		pfree(w->bound);
		pfree(w->ckpt);
		w->keys = NULL, w->tf = w->bound = NULL, w->ckpt = NULL, w->cap = 0;
	}
	if (w->poscap > POSTW_KEEP * 4 && w->pos)
		pfree(w->pos), w->pos = NULL, w->poscap = 0;
	if (w->outcap > POSTW_KEEP * 4)
		pfree(w->out), w->out = NULL, w->outcap = 0;
	if (w->raw.cap > POSTW_KEEP * 4)
		pfree(w->raw.data), w->raw.data = NULL, w->raw.cap = 0;
	if (w->rawfile)
		BufFileClose(w->rawfile), w->rawfile = NULL;
	if (w->blk.cap > POSTW_KEEP * 4 && w->blk.data)
		pfree(w->blk.data), w->blk.data = NULL, w->blk.cap = 0;
	if (w->bmwcap > POSTW_KEEP / SIFT_BMW128_SIZE && w->bmw)
		pfree(w->bmw), w->bmw = NULL, w->bmwcap = 0;
	w->nbmw = w->bmw_in = 0;
	w->raw.len = w->blk.len = w->n = w->nck = w->poslen = w->expected = 0;
	w->rawstream = false;
}

static void
postw_end_term(SiftPostingWriter *w, SiftTermInfo *info, SiftPostingHeader header, void *arg)
{
	if (w->sp)
		postw_spool_end(w, info, header, arg);
	else
	{
		const uint8 *out = postw_encode(w, info);

		if (out)
		{
			postw_blob_begin(w, info, header, arg);
			sift_sw_write(w->sw, out, info->post_len);
		}
		else if (header)
			header(arg, info);
	}
	term_done(w);
}

void
sift_postw_end_term(SiftPostingWriter *w, SiftTermInfo *info)
{
	postw_end_term(w, info, NULL, NULL);
}

void
sift_postw_emit_term(SiftPostingWriter *w, SiftPostingHeader header, void *arg)
{
	SiftTermInfo info;

	postw_end_term(w, &info, header, arg);
}

const uint8 *
sift_postw_end_term_mem(SiftPostingWriter *w, SiftTermInfo *info, MemoryContext mcxt)
{
	const uint8 *out = postw_encode(w, info);
	uint8	   *blob = NULL;

	if (out)
	{
		blob = MemoryContextAllocAligned(mcxt, (Size) info->post_len + SIFT_KERN_PAD, SIFT_SIMD_ALIGN, MCXT_ALLOC_HUGE);
		memcpy(blob, out, info->post_len);
		memset(blob + info->post_len, 0, SIFT_KERN_PAD);
	}
	term_done(w);
	return blob;
}
