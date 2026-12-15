/* bm25/postw/spool.c - the staging of a large term in spools, written into the segment when it ends */
#include "bm25/postw/int.h"

/* A term being staged starts its files with the records and checkpoints already buffered. */
void
postw_spool_begin(SiftPostingWriter *w)
{
	MemoryContext old = MemoryContextSwitchTo(w->mcxt);
	TermSpool  *sp = palloc0(sizeof(TermSpool));

	sp->pool.budget = w->haspos ? w->pos_share / 2 : w->pos_share * 3 / 2;
	sp->keys = (SiftKeySpool) {.sp = sift_spool_budget(w->pos_share / 2),.maxoff = 1};
	sp->gs = sift_spool_pool(&sp->pool);
	sp->rows = sift_spool_pool(&sp->pool);
	if (w->fmt11)
	{
		sp->windir = sift_spool_pool(&sp->pool);
		sp->tf_ckpts = sift_spool_pool(&sp->pool);
		sp->list_tf_restarts = sift_spool_pool(&sp->pool);
	}
	w->sp = sp;
	for (w->open_start = w->n - 1; w->open_start > 0 && SIFT_GID(w->keys[w->open_start - 1]) == SIFT_GID(w->keys[w->n - 1]);)
		w->open_start--;
	if (w->fmt64)
	{
		sp->bmw = sift_spool_pool(&sp->pool);
		if (w->nbmw > 0)
			sift_spool_write(sp->bmw, w->bmw, (Size) w->nbmw * sizeof(SiftBmw128)), sp->nbmw = w->nbmw, w->nbmw = 0;
	}
	if (w->haspos)
	{
		sp->ckpt = sift_spool_pool(&sp->pool);
		sp->pos = sift_spool_budget(w->pos_share);
		if (w->fmt64)
			sift_spool_write(sp->ckpt, w->ckpt, (Size) w->nck * sizeof(uint64));
		else
			for (uint32 i = 0; i < w->nck; i++)
				ckpt_write_one(sp->ckpt, w->ckpt[i], false);
		if (w->pos)
		{
			sift_spool_write(sp->pos, w->pos, w->poslen);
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

	sp->l1 = sift_spool_pool(&sp->pool);
	sp->nib = sift_spool_pool(&sp->pool);
	sp->esc = sift_spool_pool(&sp->pool);
	for (uint64 bytes = staged / 8; bytes > 0; bytes -= Min(bytes, sizeof(zero)))
		sift_spool_write(sp->l1, zero, Min(bytes, sizeof(zero)));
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
		sift_spool_write(sp->l1, l1, at.rank / 8);
		sift_spool_write(sp->nib, nib, at.nib / 2);
		sift_spool_write(sp->esc, esc, at.esc);
		sp->pend_l1 = l1[at.rank / 8];
		sp->pend_nib = nib[at.nib / 2];
		sp->tfnib += at.nib - sp->tfnib % 2;
	}
}

/* Stages the first upto postings of the writer, whole groups (their keys and scores), and keeps the rest */
void
postw_spool_stage(SiftPostingWriter *w, uint32 upto)
{
	TermSpool  *sp = w->sp;
	bool		spilled = sift_spool_spilled(sp->keys.sp);

	for (uint32 i = 0, j; i < upto; i = j, sp->ng++)
	{
		SiftGroupScore gs;
		SiftTfCkpt	ckpt;
		bool		has_ckpt = false;
		uint8		row[SIFT_BLKS_PER_SB];

		if (w->fmt11 && sp->win_in == 0)
		{
			sp->win_row_prefix = sp->nrows;
			sp->win_max_bound = 0;
		}
		if (group_score(w, i, upto, &j, &sp->nnib, &sp->nesc, &gs, row, sp->ng, &ckpt, &has_ckpt))
			sift_spool_write(sp->rows, row, sizeof(row)), sp->nrows++;
		sift_spool_write(sp->gs, &gs, sizeof(gs));
		if (has_ckpt)
			sift_spool_write(sp->tf_ckpts, &ckpt, sizeof(ckpt)), sp->ntf_ckpts++;
		if (w->fmt11)
		{
			sp->win_last_gid = SIFT_GID(w->keys[i]);
			sp->win_max_bound = Max(sp->win_max_bound, gs.bound);
			if (++sp->win_in == SIFT_POST_WINDOW)
			{
				SiftWinDirEnt wd = {.max_bound = sp->win_max_bound,.row_prefix = sp->win_row_prefix};

				sift_put_u24(wd.last_gid, sp->win_last_gid);
				sift_spool_write(sp->windir, &wd, sizeof(wd));
				sp->win_in = 0;
			}
		}
	}
	if (w->fmt11)
	{
		for (uint32 i = 0; i < upto; i++)
		{
			uint64		rank = sp->nstaged + i;

			if (rank > 0 && rank % SIFT_LIST_RESTART_STEP == 0)
			{
				uint32		base[2] = {sp->list_tf_nib, sp->list_tf_esc};

				sift_spool_write(sp->list_tf_restarts, base, sizeof(base));
			}
			if (w->tf[i] > 1)
				sp->list_tf_nib++, sp->list_tf_esc += w->tf[i] >= 17;
		}
	}
	sift_keyspool_add(&sp->keys, w->keys, upto);
	if (!spilled && sift_spool_spilled(sp->keys.sp))
		SIFT_BM25_SPOOL_GATE();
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

/* The blob of a GROUPED term of the k keys in w->keys, one group: 8 bytes, ng, key, poff[2], base[2], and then the container */
static const uint8 *
group_blob(SiftPostingWriter *w, uint32 k)
{
	sift_enc_opts opts = {.kind = SIFT_GROUPED,.ctype = w->ctype};
	uint8	   *blob = postw_out_buf(w, sift_encode(w->keys, NULL, NULL, k, &opts, NULL));

	sift_encode(w->keys, NULL, NULL, k, &opts, blob);
	return blob;
}

/* The tables of the GROUPED codec of the staged keys (the key word, payload offset and first posting of each group); returns the payload bytes */
static uint64
spool_index(SiftPostingWriter *w, SiftSpool **tables)
{
	SiftKeyRead r;
	uint64		npayload = 0;
	uint32		first = 0;

	for (int t = 0; t < 3; t++)
		tables[t] = sift_spool_pool(&w->sp->pool);
	sift_keyspool_read(&w->sp->keys, &r);
	for (uint32 k; (k = sift_keyspool_group(&r, w->keys)) > 0; first += k)
	{
		const uint8 *blob = group_blob(w, k);

		sift_spool_write(tables[0], blob + 12, sizeof(uint32));
		sift_spool_write(tables[1], &npayload, sizeof(npayload));
		sift_spool_write(tables[2], &first, sizeof(first));
		npayload += ((const uint32 *) blob)[5];
	}
	sift_spool_write(tables[1], &npayload, sizeof(npayload));
	sift_spool_write(tables[2], &first, sizeof(first));
	return npayload;
}

/* The GROUPED codec of the staged keys: the header, the tables and the containers, a group at a time */
static void
spool_grouped(SiftPostingWriter *w, SiftSpool **tables, bool poff64)
{
	TermSpool  *sp = w->sp;
	uint8		hdr[3 * sizeof(uint32)] = {SIFT_GROUPED | (poff64 ? (SIFT_F_POFF64 << 4) : 0)};
	SiftKeyRead r;

	memcpy(hdr + 4, &(uint32) {sp->nstaged}, sizeof(uint32));
	memcpy(hdr + 8, &sp->ng, sizeof(uint32));
	sift_sw_write(w->sw, hdr, sizeof(hdr));
	sift_sw_write_spool(w->sw, tables[0]);
	if (poff64)
		sift_sw_write_spool(w->sw, tables[2]), sift_sw_write_spool(w->sw, tables[1]);
	else
		sift_sw_write_spool32(w->sw, tables[1]), sift_sw_write_spool(w->sw, tables[2]);
	sift_keyspool_read(&sp->keys, &r);
	for (uint32 k; (k = sift_keyspool_group(&r, w->keys)) > 0;)
	{
		const uint8 *blob = group_blob(w, k);

		sift_sw_write(w->sw, blob + 32, ((const uint32 *) blob)[5]);
	}
}

/* Aligns the blob of a term and sets where it starts, unless the caller writes a header before it */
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

/* The last groups of the term, and its blob out of the pieces, byte for byte what postw_encode makes of the term in memory */
void
postw_spool_end(SiftPostingWriter *w, SiftTermInfo *info, SiftPostingHeader header, void *arg)
{
	TermSpool  *sp;
	SiftSpool  *tables[3] = {0};
	uint64		n,
				npayload = 0,
				clen,
				side,
				total,
				posoff,
				nck,
				nbmw = 0,
				ckpt_sz = w->fmt64 ? sizeof(uint64) : sizeof(uint32),
				gbytes,
				lbytes = 0;
	bool		poff64,
				list = true;

	postw_spool_stage(w, w->n);
	sp = w->sp;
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
			sift_spool_write(sp->bmw, &w->bmw_cur, sizeof(w->bmw_cur));
			sp->nbmw++;
			w->bmw_in = 0;
		}
		SIFT_INVARIANT(sp->nbmw == nbmw, "sift: spooled BMW128 count mismatch %u != %llu", sp->nbmw, (unsigned long long) nbmw);
	}
	if (w->fmt11)
	{
		info->flags |= SIFT_TERM_FMT11;
		if (sp->win_in > 0)
		{
			SiftWinDirEnt wd = {.max_bound = sp->win_max_bound,.row_prefix = sp->win_row_prefix};

			sift_put_u24(wd.last_gid, sp->win_last_gid);
			sift_spool_write(sp->windir, &wd, sizeof(wd));
			sp->win_in = 0;
		}
	}
	side = nbmw * sizeof(SiftBmw128) + (sp->nnib ? (n + 7) / 8 + (sp->nnib + 1) / 2 + sp->nesc : 0);
	gbytes = (uint64) sp->ng * sizeof(SiftGroupScore) + (uint64) sp->nrows * SIFT_BLKS_PER_SB;
	if (w->fmt11 && sp->ng > 0)
	{
		uint64		nwin = ((uint64) sp->ng + SIFT_POST_WINDOW - 1) / SIFT_POST_WINDOW;

		gbytes += sizeof(SiftGroupedSideHdr) + nwin * sizeof(SiftWinDirEnt) + (uint64) sp->ntf_ckpts * sizeof(SiftTfCkpt);
	}
	if (n >= w->grouped_min)
	{
		uint64		lside = w->fmt11 ? SIFT_LIST_RESTART_COUNT(n) * sizeof(SiftListRestart) : 0;

		npayload = spool_index(w, tables);
		lbytes = n >= SIFT_GROUPED_MIN_DF ? sift_keyspool_list(&sp->keys, NULL) : 0;
		list = lbytes && !GROUPED_PAYS(SIFT_GROUPED_TABLE_BYTES(sp->ng) + npayload + gbytes, lbytes + lside);
	}
	poff64 = w->fmt64 && npayload > PG_UINT32_MAX;
	info->flags |= list ? SIFT_TERM_SPARSE : 0;
	{
		uint64		nlr = (list && w->fmt11) ? SIFT_LIST_RESTART_COUNT(n) : 0;
		SiftSpool  *out_restarts = NULL;

		clen = list ? (lbytes ? lbytes : sift_keyspool_list(&sp->keys, NULL))
			: (poff64 ? SIFT_GROUPED64_TABLE_BYTES(sp->ng) : SIFT_GROUPED_TABLE_BYTES(sp->ng)) + npayload;
		check_blob_size(w, clen);
		if (nlr > 0)
			side += nlr * sizeof(SiftListRestart);
		total = list ? (side ? ALIGN4(clen) + side : clen) : ALIGN4(clen) + gbytes + side;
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
		if (list)
		{
			if (nlr > 0)
			{
				out_restarts = sift_spool_pool(&sp->pool);
				SIFT_INVARIANT(sift_keyspool_list_restarts(&sp->keys, w->sw, sp->list_tf_restarts, out_restarts) == clen,
							   "sift: codec size mismatch");
			}
			else
				SIFT_INVARIANT(sift_keyspool_list(&sp->keys, w->sw) == clen, "sift: codec size mismatch");
			for (SiftSpool **u = (SiftSpool *[]) {sp->gs, sp->rows, tables[0], tables[1], tables[2], NULL}; *u; u++)
				sift_spool_close(*u);
			if (sp->windir)
				sift_spool_close(sp->windir);
			if (sp->tf_ckpts)
				sift_spool_close(sp->tf_ckpts);
			if (sp->list_tf_restarts)
				sift_spool_close(sp->list_tf_restarts);
		}
		else
		{
			spool_grouped(w, tables, poff64);
			if (sp->list_tf_restarts)
				sift_spool_close(sp->list_tf_restarts);
		}
		sift_spool_close(sp->keys.sp);
		sift_sw_write(w->sw, "\0\0\0", side || !list ? ALIGN4(clen) - clen : 0);
		if (!list)
		{
			if (w->fmt11)
			{
				SiftGroupedSideHdr hdr = {.total_rows = sp->nrows,.total_tf_ckpts = sp->ntf_ckpts};

				sift_sw_write(w->sw, &hdr, sizeof(hdr));
				sift_sw_write_spool(w->sw, sp->windir);
			}
			sift_sw_write_spool(w->sw, sp->gs);
			sift_sw_write_spool(w->sw, sp->rows);
			if (w->fmt11)
				sift_sw_write_spool(w->sw, sp->tf_ckpts);
		}
		else if (out_restarts)
			sift_sw_write_spool(w->sw, out_restarts);
	}
	if (nbmw > 0)
		sift_sw_write_spool(w->sw, sp->bmw);
	else if (sp->bmw)
		sift_spool_close(sp->bmw);
	if (sp->nnib)
	{
		if (n % 8)
			sift_spool_write(sp->l1, &sp->pend_l1, 1);
		if (sp->nnib % 2)
			sift_spool_write(sp->nib, &sp->pend_nib, 1);
		sift_sw_write_spool(w->sw, sp->l1);
		sift_sw_write_spool(w->sw, sp->nib);
		sift_sw_write_spool(w->sw, sp->esc);
	}
	if (w->haspos)
	{
		sift_sw_write_spool(w->sw, sp->ckpt);
		sift_sw_write_spool(w->sw, sp->pos);
	}
	pfree(sp);
	w->sp = NULL;
}
