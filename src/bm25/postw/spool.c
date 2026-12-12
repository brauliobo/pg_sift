/* bm25/postw/spool.c - the staging of a large term in spools, written into the segment when it ends */
#include "bm25/postw/int.h"

/* A term being staged starts its files with the records and checkpoints already buffered. */
void
postw_spool_begin(SiftPostingWriter *w)
{
	MemoryContext old = MemoryContextSwitchTo(w->mcxt);
	TermSpool  *sp = palloc0(sizeof(TermSpool));

	sp->pool.budget = w->pos_share / 2;
	sp->payload = BufFileCreateTemp(false);
	sp->key = sift_spool_pool(&sp->pool);
	sp->poff = sift_spool_pool(&sp->pool);
	sp->base = sift_spool_pool(&sp->pool);
	sp->gs = sift_spool_pool(&sp->pool);
	sp->rows = sift_spool_pool(&sp->pool);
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
		sp->ckpt = BufFileCreateTemp(false);
		sp->pos = BufFileCreateTemp(false);
		if (w->fmt64)
			BufFileWrite(sp->ckpt, w->ckpt, (Size) w->nck * sizeof(uint64));
		else
			for (uint32 i = 0; i < w->nck; i++)
				ckpt_write_one(sp->ckpt, w->ckpt[i], false);
		if (w->pos)
		{
			BufFileWrite(sp->pos, w->pos, w->poslen);
			pfree(w->pos), w->pos = NULL, w->poscap = 0;
		}
	}
	MemoryContextSwitchTo(old);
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
	uint8	   *blob = postw_out_buf(w, size);
	uint32		plen,
				base = sp->nstaged + i;
	SiftGroupScore gs;
	uint8		row[SIFT_BLKS_PER_SB];

	/* the term of one group: 8 bytes, ng, key, poff[2], base[2], and then the container */
	SIFT_INVARIANT(sift_encode(w->keys + i, NULL, NULL, j - i, &opts, blob) == size, "sift: codec size mismatch");
	memcpy(&plen, blob + 20, sizeof(plen));
	check_blob_size(w, (w->fmt64 ? SIFT_GROUPED64_TABLE_BYTES(sp->ng + 1) : SIFT_GROUPED_TABLE_BYTES(sp->ng + 1)) + sp->npayload + plen);
	sift_spool_write(sp->key, blob + 12, sizeof(uint32));
	sift_spool_write(sp->poff, &sp->npayload, sizeof(uint64));
	sift_spool_write(sp->base, &base, sizeof(base));
	BufFileWrite(sp->payload, blob + 32, plen);
	sp->npayload += plen;
	if (group_score(w, i, j, &j, &sp->nnib, &sp->nesc, &gs, row))
	{
		sift_spool_write(sp->rows, row, sizeof(row));
		sp->nrows++;
	}
	sift_spool_write(sp->gs, &gs, sizeof(gs));
	sp->ng++;
}

/* Stages the first upto postings of the writer, whole groups, and keeps the rest */
void
postw_spool_stage(SiftPostingWriter *w, uint32 upto)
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

/* A file of the staging that the term may not have needed */
static void
spool_close(BufFile *file)
{
	if (file)
		BufFileClose(file);
}

/* The payload offsets of the groups as the 32-bit table of a blob below 4 GB */
static void
spool_offsets32(SiftStreamWriter *sw, SiftSpool *offsets, uint32 n)
{
	uint64		wide[256];
	uint32		narrow[lengthof(wide)];

	sift_spool_rewind(offsets);
	for (uint32 done = 0; done < n;)
	{
		uint32		k = Min(n - done, lengthof(wide));

		sift_spool_read(offsets, wide, (Size) k * sizeof(uint64));
		for (uint32 i = 0; i < k; i++)
			narrow[i] = (uint32) wide[i];
		sift_sw_write(sw, narrow, (Size) k * sizeof(uint32));
		done += k;
	}
	sift_spool_close(offsets);
}

/* The last groups of the term, and its blob out of the pieces, byte for byte what postw_encode makes of the term in memory */
void
postw_blob_begin(SiftPostingWriter *w, SiftTermInfo *info, SiftPostingHeader header, void *arg)
{
	if (header)
		header(arg, info);
	else
	{
		sift_sw_write(w->sw, "\0\0\0", ALIGN4(sift_sw_tell(w->sw)) - sift_sw_tell(w->sw));
		info->post_off = sift_sw_tell(w->sw);
	}
}

void
postw_spool_end(SiftPostingWriter *w, SiftTermInfo *info, SiftPostingHeader header, void *arg)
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

	postw_spool_stage(w, w->n);
	sp = w->sp;
	poff64 = w->fmt64 && sp->npayload > PG_UINT32_MAX;
	hdr[0] = SIFT_GROUPED | (poff64 ? (SIFT_F_POFF64 << 4) : 0);
	n = sp->nstaged;
	nck = (n + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY;
	if (w->raw.len || w->rawstream)
		postw_pos_block_end(w, n - n % SIFT_POS_EVERY, n % SIFT_POS_EVERY);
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
	postw_blob_begin(w, info, header, arg);
	memcpy(hdr + 4, &(uint32) {n}, sizeof(uint32));
	memcpy(hdr + 8, &sp->ng, sizeof(uint32));
	sift_spool_write(sp->poff, &sp->npayload, sizeof(uint64));
	sift_spool_write(sp->base, &(uint32) {n}, sizeof(uint32));
	sift_sw_write(w->sw, hdr, sizeof(hdr));
	sift_sw_write_spool(w->sw, sp->key);
	if (poff64)
	{
		sift_sw_write_spool(w->sw, sp->base);
		sift_sw_write_spool(w->sw, sp->poff);
	}
	else
	{
		spool_offsets32(w->sw, sp->poff, sp->ng + 1);
		sift_sw_write_spool(w->sw, sp->base);
	}
	sift_sw_write_file(w->sw, sp->payload, sp->npayload);
	BufFileClose(sp->payload);
	sift_sw_write(w->sw, "\0\0\0", ALIGN4(clen) - clen);
	sift_sw_write_spool(w->sw, sp->gs);
	sift_sw_write_spool(w->sw, sp->rows);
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
	spool_close(sp->l1), spool_close(sp->nib), spool_close(sp->esc);
	spool_close(sp->ckpt), spool_close(sp->pos), spool_close(sp->bmw);
	pfree(sp);
	w->sp = NULL;
}
