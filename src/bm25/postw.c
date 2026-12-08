/* bm25/postw.c - term blob writer: encodes the postings of a term, staging large terms in temporary files
 * (layout in bm25/posting/posting.h).
 */
#include "core/host.h"

#include "bm25/kernels/kernels.h"
#include "bm25/posting/posting.h"
#include "bm25/posting/int.h"
#include "core/cmp.h"
#include "core/spill_gate.h"

int			sift_grouped_min_df = SIFT_GROUPED_MIN_DF;
#ifdef SIFT_TESTING
int			sift_test_blob_max = 0;
#endif

/*
 * The blob of a GROUPED term staged group by group (SiftPostingWriter.spool_min), so that the memory of a term does not
 * grow with its postings: the containers of the groups, the three parts of the tf stream and the checkpoints and records
 * of the positions are temporary files, copied into the segment when the term ends. What stays in memory is the index of
 * the blob, 36 bytes a group (a group is a superblock: up to 74,496 documents).
 */
typedef struct TermSpool
{
	BufFile    *payload;
	BufFile    *l1;
	BufFile    *nib;
	BufFile    *esc;
	BufFile    *ckpt;
	BufFile    *pos;
	BufFile    *bmw;			/* Format 2.1: completed SiftBmw128 blocks */
	uint64		npayload;
	uint64		nstaged;		/* postings staged */
	uint32		nnib;			/* L1 members and escape bytes of the groups staged */
	uint32		nesc;
	uint32		tfnib;			/* nibbles written to the tf stream (nnib once the tf of every group is) */
	uint8		pend_l1;		/* the partial last byte of the L1 bits and of the nibbles */
	uint8		pend_nib;
	uint32		ng;
	uint32		maxg;
	uint32	   *key;			/* the codec index of the blob, ng entries (poff and base ng + 1 once complete) */
	uint64	   *poff;
	uint32	   *base;
	SiftGroupScore *gs;
	uint8	   *rows;			/* the block bound rows of the groups that have one */
	uint32		nrows;
	uint32		nbmw;			/* SiftBmw128 blocks written to sp->bmw */
	uint8		max_bound;
} TermSpool;

#define TF_PIECE		4096	/* postings of the tf stream encoded at once when staging */
#define POSTW_KEEP		65536	/* postings of a term whose arrays the writer keeps for the next one */

struct SiftPostingWriter
{
	SiftStreamWriter *sw;
	MemoryContext mcxt;
	SiftBm25	ref;
	SiftKey    *keys;
	uint8	   *tf;
	uint8	   *bound;
	uint32		n;
	uint32		cap;
	uint32		grouped_min;	/* df from which the term is GROUPED */
	uint64		expected;	/* live postings when the merge already knows the count */
	uint32		spool_min;		/* GROUPED terms of this many postings or more are staged (0 = never) */
	int			ctype;			/* container choice of GROUPED terms (SIFT_CT_*) */
	uint32		open_start;		/* first posting of the last group in keys (staging keeps it) */
	TermSpool  *sp;				/* the staging of the current term, once it reached spool_min */
	uint8	   *out;
	Size		outcap;
	uint8	   *pos;			/* position records of the term's postings, back to back (not with sp) */
	Size		poslen;			/* their bytes so far, staged or not */
	Size		poscap;
	uint64	   *ckpt;			/* offset in pos of every SIFT_POS_EVERY-th posting (not with sp) */
	bool		haspos;
	bool		posblk;			/* the position stream of a term is written in blocks (segment format 4) */
	bool		fmt64;			/* Format 2.1: 64-bit poff/ckpt + 128-doc BMW headers */
	SiftBmw128 *bmw;			/* completed 128-doc BMW blocks in memory (not with sp) */
	uint32		nbmw;
	uint32		bmwcap;
	SiftBmw128	bmw_cur;		/* open 128-doc BMW block being accumulated */
	uint32		bmw_in;			/* postings in bmw_cur (0..127) */
	SiftPosBytes blk;
	uint8	   *bound1;			/* bound for tf 1 by dl, for the dls up to nbound1; 0 = not computed */
	uint32		nbound1;
	float4		avgdl;
	float4		avgdl_ref[SIFT_MAX_FIELDS];
	bool		field_length_unknown;
};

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

static void spool_begin(SiftPostingWriter *w);
static void spool_stage(SiftPostingWriter *w, uint32 upto);

static void
blob_too_big(bool fmt64)
{
	ereport(ERROR,
			(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
			 errmsg("sift: postings of one term exceed %s", fmt64 ? "256 GB" : "4 GB"),
			 errhint("Partition the table so that each index holds fewer documents with the term.")));
}

static inline void
check_blob_size(const SiftPostingWriter *w, uint64 bytes)
{
	if (unlikely(bytes > sift_blob_max(w->fmt64)))
		blob_too_big(w->fmt64);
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
	{
		if (staged && w->sp)
		{
			BufFileWrite(w->sp->bmw, &w->bmw_cur, sizeof(w->bmw_cur));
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
}

static inline void
ckpt_write_one(BufFile *f, uint64 v, bool fmt64)
{
	uint32		v32 = (uint32) v;

	BufFileWrite(f, fmt64 ? (const void *) &v : (const void *) &v32, fmt64 ? sizeof(uint64) : sizeof(uint32));
}

static inline uint64
ckpt_read_one(BufFile *f, bool fmt64)
{
	uint64		v64 = 0;
	uint32		v32 = 0;

	if (fmt64)
	{
		BufFileReadExact(f, &v64, sizeof(v64));
		return v64;
	}
	BufFileReadExact(f, &v32, sizeof(v32));
	return v32;
}

/* The checkpoint of the posting at rank (a multiple of SIFT_POS_EVERY) in the term: the record bytes before it */
static pg_attribute_always_inline void
ckpt_put(SiftPostingWriter *w, uint64 rank, uint64 at, bool staged)
{
	check_blob_size(w, at);
	if (staged && w->sp)
		ckpt_write_one(w->sp->ckpt, at, w->fmt64);
	else
		w->ckpt[rank / SIFT_POS_EVERY] = at;
}

/* Appends the n postings' records (their lengths in poslen) to the term's */
static pg_attribute_always_inline void
pos_put(SiftPostingWriter *w, const uint8 *pos, const uint32 *poslen, int n, uint64 rank, bool staged)
{
	uint64		len = 0;

	for (int i = 0; i < n; len += poslen[i++])
		if ((rank + i) % SIFT_POS_EVERY == 0)
			ckpt_put(w, rank + i, (uint64) w->poslen + len, staged);
	check_blob_size(w, (uint64) w->poslen + len);
	if (staged && w->sp)
		BufFileWrite(w->sp->pos, pos, len);
	else
	{
		if (w->poslen + len > w->poscap)
		{
			const Size	cap = Max(w->poslen + len, Max(4096, w->poscap * 2));

			sift_regrow_safe(w->mcxt, w->pos, w->poscap, cap, 1);
		}
		memcpy(w->pos + w->poslen, pos, len);
	}
	w->poslen += len;
}

/* The writer keeps about 10 bytes of each posting (sift_seg_postings), 24 with the records and checkpoints of positions: staging begins sooner by as much */
#define POSTW_BYTES			10
#define POSTW_POS_BYTES		24

static inline uint32
spool_limit(const SiftPostingWriter *w, bool haspos)
{
	return haspos ? Max(w->grouped_min, (uint64) w->spool_min * POSTW_BYTES / POSTW_POS_BYTES) : w->spool_min;
}

static inline uint64
spool_pos_limit(const SiftPostingWriter *w)
{
	return Max((uint64) w->spool_min * POSTW_BYTES, (uint64) SIFT_INLINE_POS_MAX + 1);
}

/*
 * The postings of a term in memory (staged false), or a term that is staged in files or reaches the size from which it is
 * (staged true, out of line so that the common case keeps its own small frame: the address of a local in it, a stack
 * protector and a larger frame are some 30 instructions for each of the terms of a segment)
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
		if (w->fmt64)
			bmw_put(w, tf[i], edl, staged);
		if (staged && w->n + i > 0 && SIFT_GID(keys[i]) != SIFT_GID(i > 0 ? keys[i - 1] : w->keys[w->n - 1]))
			w->open_start = w->n + i;
	}
	memcpy(w->keys + w->n, keys, (Size) n * sizeof(SiftKey));
	memcpy(w->tf + w->n, tf, (Size) n);
	if (pos)
		pos_put(w, pos, poslen, n, staged && w->sp ? w->sp->nstaged + w->n : w->n, staged);
	w->n += n;
	if (!staged)
		return;
	if (w->sp == NULL)
		spool_begin(w);
	if (w->open_start > 0)
		spool_stage(w, w->open_start);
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
								   (pos != NULL && (uint64) w->poslen + addpos >= spool_pos_limit(w))))))
		postw_add_staged(w, keys, tf, dl, n, pos, poslen);
	else
		postw_add(w, keys, tf, dl, n, pos, poslen, false);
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

static uint8 *
out_buf(SiftPostingWriter *w, Size len)
{
	out_grow(w, len);
	memset(w->out, 0, len);
	return w->out;
}

/* The end of the group that starts at posting i, by bisection: the keys ascend, so do the group ids */
static uint32
group_end(const SiftPostingWriter *w, uint32 i, uint32 n)
{
	uint32		lo = i + 1,
				hi = n;

	SIFT_BISECT(uint32, mid, lo, hi, SIFT_GID(w->keys[mid]) == SIFT_GID(w->keys[i]));
	return lo;
}

/*
 * The score entry of the group of postings [i, j), nib and esc being the L1 members and the escape bytes before it (advanced),
 * and its block bound row when it has one (returns whether it does)
 */
static pg_attribute_always_inline bool
group_score(const SiftPostingWriter *w, uint32 i, uint32 n, uint32 *end, uint32 *nib, uint32 *esc, SiftGroupScore *gs,
			uint8 *row)
{
	uint8		blk[SIFT_BLKS_PER_SB] = {0};
	bool		tf1 = true;
	uint32		k;

	*gs = (SiftGroupScore) {.nib_base = *nib,.esc_base = *esc};
	for (k = i; k < n && SIFT_GID(w->keys[k]) == SIFT_GID(w->keys[i]); k++)
	{
		int			b = (SIFT_BLK(w->keys[k]) & (SIFT_SB_PAGES - 1)) >> SIFT_BLK_SHIFT;

		blk[b] = Max(blk[b], w->bound[k]);
		if (w->tf[k] > 1)
		{
			tf1 = false;
			(*nib)++;
			*esc += w->tf[k] >= 17;
		}
	}
	for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
		gs->bound = Max(gs->bound, blk[b]);
	gs->flags = tf1 ? SIFT_GS_ALL_TF1 : 0;
	*end = k;
	if (k - i < SIFT_BLKBOUND_MIN)
		return false;
	gs->flags |= SIFT_GS_BLKBOUND;
	memcpy(row, blk, SIFT_BLKS_PER_SB);
	return true;
}

/* Group scores and block bound rows of a GROUPED term, in codec group order */
static void
fill_groups(SiftPostingWriter *w, SiftGroupScore *gs, uint8 *rows)
{
	uint32		nib = 0,
				esc = 0;

	for (uint32 i = 0, j, g = 0; i < w->n; i = j, g++)
		rows += group_score(w, i, w->n, &j, &nib, &esc, &gs[g], rows) ? SIFT_BLKS_PER_SB : 0;
}

static Size
pos_blocks(SiftPostingWriter *w, Size base)
{
	const uint32 nck = ((uint64) w->n + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;
	Size		at = base;

	for (uint32 b = 0; b < nck; b++)
	{
		const Size	from = w->ckpt[b],
					to = b + 1 < nck ? w->ckpt[b + 1] : w->poslen;

		w->blk.len = 0;
		sift_posblk_put(w->pos + from, to - from, Min(SIFT_POS_EVERY, w->n - b * SIFT_POS_EVERY), &w->blk);
		check_blob_size(w, (uint64) at + w->blk.len);
		w->ckpt[b] = at - base;
		out_grow(w, at + w->blk.len);
		memcpy(w->out + at, w->blk.data, w->blk.len);
		at += w->blk.len;
	}
	return at;
}

/* Superblock groups of the term and those that carry a blk_bound row */
static void
count_groups(const SiftPostingWriter *w, uint32 n, uint32 *ng, uint32 *nrows)
{
	*ng = *nrows = 0;
	for (uint32 i = 0, j; i < n; i = j, ++*ng)
	{
		for (j = i; j < n && SIFT_GID(w->keys[j]) == SIFT_GID(w->keys[i]); j++)
			;
		*nrows += j - i >= SIFT_BLKBOUND_MIN;
	}
}

/*
 * Is GROUPED within 10% of LIST for the term, sidecar included (a small bias kept for its seek and bound speed on dense terms)?
 * A df below SIFT_GROUPED_MIN_DF only reaches here when a test build lowered grouped_min_df to force GROUPED.
 */
static bool
grouped_pays(const SiftPostingWriter *w, uint32 n, sift_enc_opts *opts, uint32 *ng, uint32 *nrows)
{
	sift_enc_opts lopts = {.kind = SIFT_LIST,.ctype = opts->ctype};
	size_t		gbytes,
				lbytes;

	count_groups(w, n, ng, nrows);
	if (n < SIFT_GROUPED_MIN_DF)
		return true;
	opts->kind = SIFT_GROUPED;
	gbytes = sift_encode(w->keys, NULL, NULL, n, opts, NULL) + (size_t) *ng * sizeof(SiftGroupScore) +
		(size_t) *nrows * SIFT_BLKS_PER_SB;
	lbytes = sift_encode(w->keys, NULL, NULL, n, &lopts, NULL);
	return gbytes * 10 <= lbytes * 11;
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
				nrows = 0;
	sift_enc_opts opts = {0};
	uint64		clen,
				side,
				total,
				posoff = 0,
				nck = 0;
	uint8	   *out;

	SIFT_INVARIANT(n != 0, "sift: term without postings");
	memset(info, 0, sizeof(SiftTermInfo));
	info->df = n;
	for (uint32 i = 0; i < n; i++)
	{
		info->max_bound = Max(info->max_bound, w->bound[i]);
		info->nnib += w->tf[i] > 1;
		nesc += w->tf[i] >= 17;
	}
	if (info->nnib == 0)
		info->flags |= SIFT_TERM_ALL_TF1;
	if (n <= SIFT_INLINE_MAX && (!w->haspos || w->poslen <= SIFT_INLINE_POS_MAX))
	{
		info->flags |= SIFT_TERM_INLINE;
		memcpy(info->inline_keys, w->keys, n * sizeof(SiftKey));
		memcpy(info->inline_tf, w->tf, n);
		if (w->haspos && w->poslen <= SIFT_INLINE_POS_MAX)
		{
			info->flags |= SIFT_TERM_POS;
			info->pos_len = w->poslen;
			info->inline_pos = w->pos;
		}
		return NULL;
	}
	opts.ctype = w->ctype;
	opts.poff64 = 0;
	/* STOR[STOR-BM25-01]: cost-based LIST vs GROUPED selection (avoids 24-40B/SB metadata on sparse df>=8192) */
	opts.kind = n >= w->grouped_min && grouped_pays(w, n, &opts, &ng, &nrows) ? SIFT_GROUPED : SIFT_LIST;
	if (opts.kind == SIFT_LIST)
		info->flags |= SIFT_TERM_SPARSE, ng = nrows = 0;
	clen = sift_encode(w->keys, NULL, NULL, n, &opts, NULL);
	if (opts.kind == SIFT_GROUPED && w->fmt64 && clen > PG_UINT32_MAX)
	{
		opts.poff64 = 1;
		clen = sift_encode(w->keys, NULL, NULL, n, &opts, NULL);
	}
	if (w->fmt64 && n >= SIFT_BMW128_SIZE)
		info->flags |= SIFT_TERM_BMW128;
	{
		uint64		nbmw = (info->flags & SIFT_TERM_BMW128) ? SIFT_BMW128_COUNT(n) : 0;
		uint64		ckpt_sz = w->fmt64 ? sizeof(uint64) : sizeof(uint32);

		side = (uint64) ng * sizeof(SiftGroupScore) + (uint64) nrows * SIFT_BLKS_PER_SB + nbmw * sizeof(SiftBmw128) +
			(info->nnib ? ((uint64) n + 7) / 8 + ((uint64) info->nnib + 1) / 2 + nesc : 0);
		total = side ? ALIGN4(clen) + side : clen;
		if (w->haspos)
			posoff = total, nck = ((uint64) n + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY * ckpt_sz, total += nck + (w->posblk ? 0 : w->poslen);
		check_blob_size(w, total);
		out = out_buf(w, total);
		SIFT_INVARIANT(sift_encode(w->keys, NULL, NULL, n, &opts, out) == clen, "sift: codec size mismatch");
		if (side)
		{
			uint8	   *p = out + ALIGN4(clen);

			if (ng)
				fill_groups(w, (SiftGroupScore *) p, p + ng * sizeof(SiftGroupScore)), p += ng * sizeof(SiftGroupScore) + nrows * SIFT_BLKS_PER_SB;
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

			info->flags |= SIFT_TERM_POS | (w->fmt64 ? SIFT_TERM_POS64 : 0);
			if (w->posblk)
				total = pos_blocks(w, total), out = w->out, info->flags |= SIFT_TERM_POS2;
			else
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

/* The containers of the GROUPED terms may be PACKED (segment format 3) */
void
sift_postw_pack(SiftPostingWriter *w)
{
	w->ctype = SIFT_CT_PACKED;
}

void
sift_postw_spool(SiftPostingWriter *w, uint64 min_postings)
{
	if (w->sw)
		w->spool_min = (uint32) Min(Max(min_postings, w->grouped_min), PG_INT32_MAX);
}

void
sift_postw_expect(SiftPostingWriter *w, uint64 df)
{
	w->expected = df;
}

/* A term being staged starts its files with the records and checkpoints already buffered. */
static void
spool_begin(SiftPostingWriter *w)
{
	TermSpool  *sp = MemoryContextAllocZero(w->mcxt, sizeof(TermSpool));

	sp->payload = BufFileCreateTemp(false);
	SIFT_BM25_SPOOL_GATE();
	w->sp = sp;
	for (w->open_start = w->n - 1; w->open_start > 0 && SIFT_GID(w->keys[w->open_start - 1]) == SIFT_GID(w->keys[w->n - 1]);)
		w->open_start--;
	if (w->fmt64)
	{
		sp->bmw = BufFileCreateTemp(false);
		if (w->nbmw > 0)
			BufFileWrite(sp->bmw, w->bmw, (Size) w->nbmw * sizeof(SiftBmw128)), sp->nbmw = w->nbmw, w->nbmw = 0;
	}
	if (w->haspos)
	{
		uint32		nc = (w->n + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;

		sp->ckpt = BufFileCreateTemp(false);
		sp->pos = BufFileCreateTemp(false);
		if (w->fmt64)
			BufFileWrite(sp->ckpt, w->ckpt, (Size) nc * sizeof(uint64));
		else
			for (uint32 i = 0; i < nc; i++)
				ckpt_write_one(sp->ckpt, w->ckpt[i], false);
		BufFileWrite(sp->pos, w->pos, w->poslen);
		pfree(w->pos), w->pos = NULL, w->poscap = 0;
	}
}

static bool
tf_above_one(const uint8 *tf, uint32 n)
{
	for (uint32 i = 0; i < n; i++)
		if (tf[i] > 1)
			return true;
	return false;
}

/* The files of the tf stream, once a tf above 1 is staged: what they hold of the postings before it is zero bits of the L1 part and nothing of the others (sift_kern_tf_encode) */
static void
tf_files_open(TermSpool *sp, uint64 staged)
{
	uint8		zero[TF_PIECE / 8] = {0};

	sp->l1 = BufFileCreateTemp(false);
	sp->nib = BufFileCreateTemp(false);
	sp->esc = BufFileCreateTemp(false);
	for (uint64 bytes = staged / 8; bytes > 0; bytes -= Min(bytes, sizeof(zero)))
		BufFileWrite(sp->l1, zero, Min(bytes, sizeof(zero)));
}

/* The tf of the next postings of the term to the three parts of its tf stream (sift_kern_tf_encode, a piece at a time), which a term whose tf are all 1 never has */
static void
spool_tf(TermSpool *sp, const uint8 *tf, uint32 n)
{
	uint8		l1[TF_PIECE / 8 + 1],
				nib[TF_PIECE / 2 + 1],
				esc[TF_PIECE];

	for (uint32 i = 0; i < n; i += TF_PIECE)
	{
		uint32		k = Min(n - i, TF_PIECE);
		SiftTfPos	at = {sp->nstaged % 8, sp->tfnib % 2, 0};

		if (sp->l1 == NULL)
		{
			if (!tf_above_one(tf + i, k))
				continue;
			tf_files_open(sp, sp->nstaged + i);
		}

		memset(l1, 0, sizeof(l1));
		memset(nib, 0, sizeof(nib));
		l1[0] = sp->pend_l1;
		nib[0] = sp->pend_nib;
		sift_kern_tf_encode(l1, nib, esc, &at, tf + i, k);
		BufFileWrite(sp->l1, l1, at.rank / 8);
		BufFileWrite(sp->nib, nib, at.nib / 2);
		BufFileWrite(sp->esc, esc, at.esc);
		sp->pend_l1 = l1[at.rank / 8];
		sp->pend_nib = nib[at.nib / 2];
		sp->tfnib += at.nib - sp->tfnib % 2;
	}
}

/* Stages the group of postings [i, j) of the writer: its container, its score and its entries of the index of the blob */
static void
spool_group(SiftPostingWriter *w, uint32 i, uint32 j)
{
	TermSpool  *sp = w->sp;
	sift_enc_opts opts = {.kind = SIFT_GROUPED,.ctype = w->ctype};
	size_t		size = sift_encode(w->keys + i, NULL, NULL, j - i, &opts, NULL);
	uint8	   *blob = out_buf(w, size);
	uint32		plen;

	/* the term of one group: 8 bytes, ng, key, poff[2], base[2], and then the container */
	SIFT_INVARIANT(sift_encode(w->keys + i, NULL, NULL, j - i, &opts, blob) == size, "sift: codec size mismatch");
	memcpy(&plen, blob + 20, sizeof(plen));
	if (sp->ng == sp->maxg)
	{
		const uint32 maxg = Max(64, sp->maxg * 2);

		sp->key = sift_regrow_to(w->mcxt, sp->key, (Size) maxg * sizeof(uint32));
		sp->poff = sift_regrow_to(w->mcxt, sp->poff, ((Size) maxg + 1) * sizeof(uint64));
		sp->base = sift_regrow_to(w->mcxt, sp->base, (Size) (maxg + 1) * sizeof(uint32));
		sp->gs = sift_regrow_to(w->mcxt, sp->gs, (Size) maxg * sizeof(SiftGroupScore));
		sp->rows = sift_regrow_to(w->mcxt, sp->rows, (Size) maxg * SIFT_BLKS_PER_SB);
		sp->maxg = maxg;
	}
	check_blob_size(w, (w->fmt64 ? SIFT_GROUPED64_TABLE_BYTES(sp->ng + 1) : SIFT_GROUPED_TABLE_BYTES(sp->ng + 1)) + sp->npayload + plen);
	memcpy(&sp->key[sp->ng], blob + 12, sizeof(uint32));
	sp->poff[sp->ng] = sp->npayload;
	sp->base[sp->ng] = sp->nstaged + i;
	BufFileWrite(sp->payload, blob + 32, plen);
	sp->npayload += plen;
	if (group_score(w, i, j, &j, &sp->nnib, &sp->nesc, &sp->gs[sp->ng], sp->rows + (Size) sp->nrows * SIFT_BLKS_PER_SB))
		sp->nrows++;
	sp->ng++;
}

/* Stages the first upto postings of the writer, whole groups, and keeps the rest */
static void
spool_stage(SiftPostingWriter *w, uint32 upto)
{
	TermSpool  *sp = w->sp;

	for (uint32 i = 0, j; i < upto; i = j)
		spool_group(w, i, j = group_end(w, i, upto));
	spool_tf(sp, w->tf, upto);
	for (uint32 i = 0; i < upto; i++)
		sp->max_bound = Max(sp->max_bound, w->bound[i]);
	sp->nstaged += upto;
	memmove(w->keys, w->keys + upto, (Size) (w->n - upto) * sizeof(SiftKey));
	memmove(w->tf, w->tf + upto, w->n - upto);
	memmove(w->bound, w->bound + upto, w->n - upto);
	w->n -= upto;
	w->open_start = 0;
}

/* The records of the spooled term as blocks: its files hold those, w->poslen their bytes; the checkpoints are read and written a block at a time, the records in one pass (checkpoint 0 is at 0, each block ends where the next begins) */
static void
spool_blocks(SiftPostingWriter *w)
{
	TermSpool  *sp = w->sp;
	uint32		nck = (sp->nstaged + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;
	uint64		from,
				next = 0;
	BufFile    *blocks = BufFileCreateTemp(false),
			   *ckpt = BufFileCreateTemp(false);
	uint8	   *raw = NULL;
	Size		rawcap = 0,
				rawlen = w->poslen;
	SiftPosBytes out = {.mcxt = w->mcxt};

	SIFT_INVARIANT(BufFileSeek(sp->ckpt, 0, 0, SEEK_SET) == 0, "sift: could not rewind the checkpoints of a spooled term");
	from = ckpt_read_one(sp->ckpt, w->fmt64);
	SIFT_INVARIANT(from == 0 && BufFileSeek(sp->pos, 0, 0, SEEK_SET) == 0, "sift: could not rewind the positions of a spooled term");
	w->poslen = 0;
	for (uint32 b = 0; b < nck; b++)
	{
		uint64		to;

		CHECK_FOR_INTERRUPTS();
		if (b + 1 < nck)
			next = ckpt_read_one(sp->ckpt, w->fmt64);
		to = b + 1 < nck ? next : rawlen;
		if (to - from > rawcap)
		{
			const Size	cap = to - from;

			sift_regrow_safe(w->mcxt, raw, rawcap, cap, 1);
		}
		BufFileReadExact(sp->pos, raw, to - from);
		out.len = 0;
		sift_posblk_put(raw, to - from, Min(SIFT_POS_EVERY, sp->nstaged - (uint64) b * SIFT_POS_EVERY), &out);
		check_blob_size(w, (uint64) w->poslen + out.len);
		ckpt_write_one(ckpt, w->poslen, w->fmt64);
		BufFileWrite(blocks, out.data, out.len);
		w->poslen += out.len;
		from = next;
	}
	BufFileClose(sp->pos);
	BufFileClose(sp->ckpt);
	sp->pos = blocks;
	sp->ckpt = ckpt;
	if (out.data)
		pfree(out.data);
	if (raw)
		pfree(raw);
}

/* A file of the staging that the term may not have needed */
static void
spool_close(BufFile *file)
{
	if (file)
		BufFileClose(file);
}

/* The last groups of the term, and its blob out of the pieces, byte for byte what postw_encode makes of the term in memory */
static pg_noinline void
spool_end(SiftPostingWriter *w, SiftTermInfo *info)
{
	TermSpool  *sp;
	uint64		n,
				clen,
				total,
				posoff,
				nck,
				nbmw = 0,
				ckpt_sz = w->fmt64 ? sizeof(uint64) : sizeof(uint32);
	bool		poff64;
	uint8		hdr[3 * sizeof(uint32)] = {0};

	spool_stage(w, w->n);
	sp = w->sp;
	poff64 = w->fmt64 && sp->npayload > PG_UINT32_MAX;
	hdr[0] = SIFT_GROUPED | (poff64 ? (SIFT_F_POFF64 << 4) : 0);
	n = sp->nstaged;
	nck = (n + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;
	if (w->haspos && w->posblk)
		spool_blocks(w);
	memset(info, 0, sizeof(SiftTermInfo));
	info->df = n;
	info->max_bound = sp->max_bound;
	info->nnib = sp->nnib;
	if (sp->nnib == 0)
		info->flags |= SIFT_TERM_ALL_TF1;
	if (w->fmt64 && n >= SIFT_BMW128_SIZE)
	{
		nbmw = SIFT_BMW128_COUNT(n);
		info->flags |= SIFT_TERM_BMW128;
		if (w->bmw_in > 0)
		{
			BufFileWrite(sp->bmw, &w->bmw_cur, sizeof(w->bmw_cur));
			sp->nbmw++;
			w->bmw_in = 0;
		}
		SIFT_INVARIANT(sp->nbmw == nbmw, "sift: spooled BMW128 count mismatch %u != %llu", sp->nbmw, (unsigned long long) nbmw);
	}
	clen = (poff64 ? SIFT_GROUPED64_TABLE_BYTES(sp->ng) : SIFT_GROUPED_TABLE_BYTES(sp->ng)) + sp->npayload;
	total = ALIGN4(clen) + (uint64) sp->ng * sizeof(SiftGroupScore) + (uint64) sp->nrows * SIFT_BLKS_PER_SB +
		nbmw * sizeof(SiftBmw128) +
		(sp->nnib ? (n + 7) / 8 + (sp->nnib + 1) / 2 + sp->nesc : 0);
	posoff = total;
	if (w->haspos)
	{
		total += nck * ckpt_sz + w->poslen;
		info->flags |= SIFT_TERM_POS | (w->posblk ? SIFT_TERM_POS2 : 0) | (w->fmt64 ? SIFT_TERM_POS64 : 0);
	}
	check_blob_size(w, total);
	info->pos_len = total - posoff;
	info->post_len = total;
	info->codec_len = clen;
	sift_sw_write(w->sw, "\0\0\0", ALIGN4(sift_sw_tell(w->sw)) - sift_sw_tell(w->sw));
	info->post_off = sift_sw_tell(w->sw);
	memcpy(hdr + 4, &(uint32) {n}, sizeof(uint32));
	memcpy(hdr + 8, &sp->ng, sizeof(uint32));
	sp->poff[sp->ng] = sp->npayload;
	sp->base[sp->ng] = n;
	sift_sw_write(w->sw, hdr, sizeof(hdr));
	sift_sw_write(w->sw, sp->key, (Size) sp->ng * sizeof(uint32));
	if (poff64)
	{
		sift_sw_write(w->sw, sp->base, (Size) (sp->ng + 1) * sizeof(uint32));
		sift_sw_write(w->sw, sp->poff, (Size) (sp->ng + 1) * sizeof(uint64));
	}
	else
	{
		uint32	   *poff32 = palloc((Size) (sp->ng + 1) * sizeof(uint32));

		for (uint32 i = 0; i <= sp->ng; i++)
			poff32[i] = (uint32) sp->poff[i];
		sift_sw_write(w->sw, poff32, (Size) (sp->ng + 1) * sizeof(uint32));
		pfree(poff32);
		sift_sw_write(w->sw, sp->base, (Size) (sp->ng + 1) * sizeof(uint32));
	}
	sift_sw_write_file(w->sw, sp->payload, sp->npayload);
	sift_sw_write(w->sw, "\0\0\0", ALIGN4(clen) - clen);
	sift_sw_write(w->sw, sp->gs, (Size) sp->ng * sizeof(SiftGroupScore));
	sift_sw_write(w->sw, sp->rows, (Size) sp->nrows * SIFT_BLKS_PER_SB);
	if (nbmw > 0)
		sift_sw_write_file(w->sw, sp->bmw, nbmw * sizeof(SiftBmw128));
	if (sp->nnib)
	{
		if (n % 8)
			BufFileWrite(sp->l1, &sp->pend_l1, 1);
		if (sp->nnib % 2)
			BufFileWrite(sp->nib, &sp->pend_nib, 1);
		sift_sw_write_file(w->sw, sp->l1, (n + 7) / 8);
		sift_sw_write_file(w->sw, sp->nib, (sp->nnib + 1) / 2);
		sift_sw_write_file(w->sw, sp->esc, sp->nesc);
	}
	if (w->haspos)
	{
		sift_sw_write_file(w->sw, sp->ckpt, nck * ckpt_sz);
		sift_sw_write_file(w->sw, sp->pos, w->poslen);
	}
	BufFileClose(sp->payload);
	spool_close(sp->l1), spool_close(sp->nib), spool_close(sp->esc);
	spool_close(sp->ckpt), spool_close(sp->pos), spool_close(sp->bmw);
	pfree(sp->key), pfree(sp->poff), pfree(sp->base), pfree(sp->gs), pfree(sp->rows), pfree(sp);
	w->sp = NULL;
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
	if (w->blk.cap > POSTW_KEEP * 4 && w->blk.data)
		pfree(w->blk.data), w->blk.data = NULL, w->blk.cap = 0;
	if (w->bmwcap > POSTW_KEEP / SIFT_BMW128_SIZE && w->bmw)
		pfree(w->bmw), w->bmw = NULL, w->bmwcap = 0;
	w->nbmw = w->bmw_in = 0;
	w->blk.len = w->n = w->poslen = w->expected = 0;
}

void
sift_postw_end_term(SiftPostingWriter *w, SiftTermInfo *info)
{
	if (w->sp)
		spool_end(w, info);
	else
	{
		const uint8 *out = postw_encode(w, info);

		if (out)
		{
			sift_sw_write(w->sw, "\0\0\0", ALIGN4(sift_sw_tell(w->sw)) - sift_sw_tell(w->sw));
			info->post_off = sift_sw_tell(w->sw);
			sift_sw_write(w->sw, out, info->post_len);
		}
	}
	term_done(w);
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
