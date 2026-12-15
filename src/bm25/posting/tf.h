/*
 * bm25/posting/tf.h - shared partial/whole TF block decoder and Format 11 LIST restart/streaming helpers.
 * Included by bm25/posting/posting.c.
 */
#ifndef SIFT_POSTING_TF_H
#define SIFT_POSTING_TF_H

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

static inline uint32
nibble(const uint8 *nib, uint32 i)
{
	return (nib[i >> 1] >> ((i & 1) * 4)) & 15;
}

static bool
tf_ckpt_find_mem(const SiftTfCkpt *ckpts, uint32 nck, uint32 gidx, SiftTfCkpt *out)
{
	uint32		lo = 0,
				hi = nck;

	if (nck == 0)
		return false;
	if (gidx < nck && ckpts[gidx].group_idx == gidx)
	{
		*out = ckpts[gidx];
		return true;
	}
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (ckpts[mid].group_idx < gidx)
			lo = mid + 1;
		else
			hi = mid;
	}
	if (lo < nck && ckpts[lo].group_idx == gidx)
	{
		*out = ckpts[lo];
		return true;
	}
	return false;
}

static bool
tf_ckpt_find_stream(SiftPostingCursor *c, uint32 gidx, SiftTfCkpt *out)
{
	const SiftPostStream *s = c->stream;
	uint32		lo = 0,
				hi = s->ntf_ckpts;
	SiftTfCkpt	ck;

	if (hi == 0)
		return false;
	if (s->ntf_ckpts == c->ng && gidx < hi)
	{
		post_read(c->sr, s->tf_ckpts + (uint64) gidx * sizeof(SiftTfCkpt), sizeof(SiftTfCkpt), &ck);
		if (ck.group_idx == gidx)
		{
			*out = ck;
			return true;
		}
	}
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		post_read(c->sr, s->tf_ckpts + (uint64) mid * sizeof(SiftTfCkpt), sizeof(SiftTfCkpt), &ck);
		if (ck.group_idx < gidx)
			lo = mid + 1;
		else if (ck.group_idx > gidx)
			hi = mid;
		else
		{
			*out = ck;
			return true;
		}
	}
	return false;
}

static inline SiftListRestart
list_restart_at(const SiftPostingCursor *c, uint32 idx)
{
	SiftListRestart rec;

	memcpy(&rec, c->list_restarts + (Size) idx * sizeof(rec), sizeof(rec));
	return rec;
}

static void
list_restart_read(SiftPostingCursor *c, uint32 idx, SiftListRestart *out)
{
	metadata_read(c, c->stream->list_restarts + (uint64) idx * sizeof(SiftListRestart), sizeof(SiftListRestart), out);
}

/*
 * Stream position of rank r (LIST random access): uses Format 11 SiftListRestart when it jumps closer than
 * c->next, or counts on from c->next when at or before r.
 */
static SiftTfPos
list_tf_seek(const SiftPostingCursor *c, uint32 r)
{
	SiftTfPos	pos = c->next.rank <= r ? c->next : (SiftTfPos) {0, 0, 0};

	if (c->nlist_restart > 0 && r >= SIFT_LIST_RESTART_STEP)
	{
		uint32		ri = Min(r / SIFT_LIST_RESTART_STEP - 1, c->nlist_restart - 1);
		uint32		rr = (ri + 1) * SIFT_LIST_RESTART_STEP;

		if (rr > pos.rank)
		{
			SiftListRestart rec = list_restart_at(c, ri);

			pos = (SiftTfPos) {rr, rec.nib_base, rec.esc_base};
		}
	}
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
 * their L1 bits count and the escape bytes of their escape nibbles inside the stream.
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

/*
 * Shared partial/whole TF decoder for streamed GROUPED and LIST cursors.
 * Decodes only [blk_rank, blk_rank + blk_cnt) of the current group, reading only the required L1/nib/esc slices
 * and using Format 11 dense TF checkpoints (GROUPED) or LIST restart records (LIST) when present.
 */
static void
post_stream_tf_range(SiftPostingCursor *c, uint32 blk_rank, uint32 blk_cnt, uint8 *tf, bool is_block)
{
	const SiftPostStream *s = c->stream;
	const sift_grp *g = &c->cur.g;
	uint32		n = g->n ? g->n : (uint32) sift_grp_count(g);
	uint32		base = g->base;
	uint32		start_r = 0,
				start_nib = 0,
				start_esc = 0,
				ne = c->info.nnib;
	uint64		ee = s->end - s->esc;
	bool		exact_group = !is_block && !s->is_list;
	uint32		l1_from,
				skip_r,
				l1_bits,
				skip_nib,
				blk_nn,
				skip_esc = 0,
				blk_ne = 0,
				nib_off;
	Size		lbytes,
				nbytes,
				ebytes;
	uint8	   *l1,
			   *nib,
			   *esc;
	SiftTfPos	pos;

	if (!s->is_list)
	{
		SiftPostWindow *w = post_window(c, c->cur.gr.i);
		uint32		i = c->cur.gr.i - w->first;
		const SiftGroupScore *gs = &w->score[i];

		start_nib = gs->nib_base;
		start_esc = gs->esc_base;
		ne = i + 1 < w->n ? w->score[i + 1].nib_base : w->next_nib;
		ee = i + 1 < w->n ? w->score[i + 1].esc_base : w->next_esc;
		if (c->cur.gr.i + 1 == c->ng)
		{
			ne = c->info.nnib;
			ee = s->end - s->esc;
		}
		if (start_nib > ne || ne > c->info.nnib || ne - start_nib > n ||
			start_esc > ee || ee > s->end - s->esc || ee - start_esc > n)
			corrupt_blob(&c->info);
		if (blk_rank > 0 && (gs->flags & SIFT_GS_TF_CKPT) && s->ntf_ckpts > 0)
		{
			SiftTfCkpt	ck;

			if (tf_ckpt_find_stream(c, c->cur.gr.i, &ck))
			{
				uint32		cr[3] = {n / 4, n / 2, (3 * n) / 4};

				for (int ci = 2; ci >= 0; ci--)
					if (blk_rank >= cr[ci])
					{
						start_r = cr[ci];
						start_nib = gs->nib_base + sift_get_u24(ck.nib_rel[ci]);
						start_esc = gs->esc_base + sift_get_u24(ck.esc_rel[ci]);
						if (start_nib > ne || start_esc > ee)
							corrupt_blob(&c->info);
						break;
					}
			}
		}
		l1_from = base + start_r;
		skip_r = blk_rank - start_r;
	}
	else
	{
		uint32		abs_r = base + blk_rank;

		l1_from = 0;
		if (s->nlist_restart > 0 && abs_r >= SIFT_LIST_RESTART_STEP)
		{
			uint32		ri = Min(abs_r / SIFT_LIST_RESTART_STEP - 1, s->nlist_restart - 1);
			SiftListRestart rec;

			list_restart_read(c, ri, &rec);
			l1_from = (ri + 1) * SIFT_LIST_RESTART_STEP;
			start_nib = rec.nib_base;
			start_esc = rec.esc_base;
			if (start_nib > ne || start_esc > ee)
				corrupt_blob(&c->info);
		}
		skip_r = abs_r - l1_from;
	}

	l1_bits = skip_r + blk_cnt;
	lbytes = ((uint64) (l1_from & 7) + l1_bits + 7) / 8;
	/* Read L1 slice first to determine exact nibble and escape ranges */
	l1 = stream_buffer(c, &c->stream->tf, &c->stream->tf_cap, lbytes + SIFT_KERN_PAD);
	memset(l1, 0, lbytes + SIFT_KERN_PAD);
	post_read(c->sr, s->l1 + l1_from / 8, lbytes, l1);
	skip_nib = skip_r ? l1_count(l1, l1_from & 7, skip_r) : 0;
	blk_nn = l1_count(l1, (l1_from & 7) + skip_r, blk_cnt);
	if (skip_nib > ne - start_nib || blk_nn > ne - start_nib - skip_nib)
		corrupt_blob(&c->info);
	if (exact_group && blk_nn != ne - start_nib)
		corrupt_blob(&c->info);

	if (skip_nib > 0 && start_esc < ee)
		nbytes = ((uint64) (start_nib + skip_nib + blk_nn) + 1) / 2 - start_nib / 2;
	else
		nbytes = blk_nn ? ((uint64) (start_nib + skip_nib + blk_nn) + 1) / 2 - (start_nib + skip_nib) / 2 : 0;
	ebytes = blk_nn;			/* upper bound before counting escapes */

	/* Ensure s->tf holds l1 + nib + esc with padding; preserve l1 bytes if reallocated */
	if (lbytes + nbytes + ebytes + 3 * SIFT_KERN_PAD > c->stream->tf_cap)
	{
		uint8	   *tmp = palloc(lbytes);

		memcpy(tmp, l1, lbytes);
		l1 = stream_buffer(c, &c->stream->tf, &c->stream->tf_cap, lbytes + nbytes + ebytes + 2 * SIFT_KERN_PAD);
		memcpy(l1, tmp, lbytes);
		pfree(tmp);
		memset(l1 + lbytes, 0, SIFT_KERN_PAD);
	}
	nib = l1 + lbytes + SIFT_KERN_PAD;
	esc = nib + nbytes + SIFT_KERN_PAD;
	memset(nib, 0, nbytes + SIFT_KERN_PAD);
	if (nbytes)
	{
		uint64		nib_read_off = (skip_nib > 0 && start_esc < ee) ? start_nib / 2 : (start_nib + skip_nib) / 2;

		post_read(c->sr, s->nib + nib_read_off, nbytes, nib);
	}
	if (skip_nib > 0 && start_esc < ee)
	{
		skip_esc = escapes_from(nib, start_nib & 1, skip_nib);
		blk_ne = escapes_from(nib, (start_nib & 1) + skip_nib, blk_nn);
		nib_off = (start_nib & 1) + skip_nib;
	}
	else
	{
		skip_esc = 0;
		blk_ne = (blk_nn && start_esc < ee) ? escapes_from(nib, (start_nib + skip_nib) & 1, blk_nn) : 0;
		nib_off = (start_nib + skip_nib) & 1;
	}
	if (skip_esc > ee - start_esc || blk_ne > ee - start_esc - skip_esc)
		corrupt_blob(&c->info);
	if (exact_group && blk_ne != ee - start_esc)
		corrupt_blob(&c->info);
	memset(esc, 0, blk_ne + SIFT_KERN_PAD);
	if (blk_ne)
		post_read(c->sr, s->esc + start_esc + skip_esc, blk_ne, esc);

	pos = (SiftTfPos) {(l1_from & 7) + skip_r, nib_off, 0};
	if (is_block)
		POST_STAT(block_tf, 1);
	else
		POST_STAT(group_tf, 1);
	POST_STAT(tf_decoded_postings, blk_cnt);
	sift_kern->tf_decode(tf, l1, nib, esc, &pos, blk_cnt);
}

static inline bool
post_tf_fast(SiftPostingCursor *c, const sift_grp *g, uint32 n, uint32 off, uint32 cnt, uint8 *tf, bool is_block)
{
	if (c->info.flags & SIFT_TERM_INLINE)
	{
		memcpy(tf, c->info.inline_tf + g->base + off, cnt);
		return true;
	}
	if (sift_post_group_all_tf1(c))
	{
		memset(tf, 1, cnt);
		return true;
	}
	if ((uint64) g->base + n > c->info.df)
		sift_codec_corrupt("tf stream: a group lies past the last posting");
	if (c->stream)
	{
		post_stream_tf_range(c, off, cnt, tf, is_block);
		return true;
	}
	return false;
}

void
sift_post_group_tf(SiftPostingCursor *c, uint8 *tf)
{
	const sift_grp *g = &c->cur.g;
	uint32		n = g->n ? g->n : (uint32) sift_grp_count(g);
	SiftTfPos	pos;

	if (post_tf_fast(c, g, n, 0, n, tf, false))
		return;
	if (c->gs)
		pos = (SiftTfPos) {g->base, c->gs[c->cur.gr.i].nib_base, c->gs[c->cur.gr.i].esc_base};
	else
		pos = list_tf_seek(c, g->base);
	tf_check(c, &pos, n);
	POST_STAT(group_tf, 1);
	POST_STAT(tf_decoded_postings, n);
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
	if (post_tf_fast(c, g, n, blk_rank, blk_cnt, tf, true))
		return;
	if (c->gs)
	{
		const SiftGroupScore *gs = &c->gs[c->cur.gr.i];
		uint32		start_r = 0;

		pos = (SiftTfPos) {g->base, gs->nib_base, gs->esc_base};
		if (blk_rank > 0 && (gs->flags & SIFT_GS_TF_CKPT) && c->ntf_ckpts > 0)
		{
			SiftTfCkpt	ck;

			if (tf_ckpt_find_mem(c->tf_ckpts, c->ntf_ckpts, c->cur.gr.i, &ck))
			{
				uint32		cr[3] = {n / 4, n / 2, (3 * n) / 4};

				for (int ci = 2; ci >= 0; ci--)
					if (blk_rank >= cr[ci])
					{
						start_r = cr[ci];
						pos.rank = g->base + start_r;
						pos.nib = gs->nib_base + sift_get_u24(ck.nib_rel[ci]);
						pos.esc = gs->esc_base + sift_get_u24(ck.esc_rel[ci]);
						break;
					}
			}
		}
		if (blk_rank > start_r)
		{
			uint32		skip = l1_count(c->l1, pos.rank, blk_rank - start_r);

			if (pos.nib > c->info.nnib || skip > c->info.nnib - pos.nib)
				sift_codec_corrupt("tf stream: the nibbles before a block are not inside the stream");
			pos.esc += escapes_from(c->nib, pos.nib, skip);
			pos.rank += blk_rank - start_r;
			pos.nib += skip;
		}
	}
	else
		pos = list_tf_seek(c, g->base + blk_rank);
	tf_check(c, &pos, blk_cnt);
	POST_STAT(block_tf, 1);
	POST_STAT(tf_decoded_postings, blk_cnt);
	sift_kern->tf_decode(tf, c->l1, c->nib, c->esc, &pos, blk_cnt);
	if (!c->gs)
		c->next = pos;
}

/* Resident LIST cursor wrapper: binary-searches Format 11 SiftListRestart before delegating to ls_seek */
static const sift_grp *
list_restart_seek(sift_cur *cur, uint32_t target)
{
	SiftPostingCursor *c = (SiftPostingCursor *) ((char *) cur - offsetof(SiftPostingCursor, cur));

	if (cur->state == 2)
		return NULL;
	if (cur->state == 1 && cur->g.gid >= target)
		return &cur->g;
	if (c->nlist_restart > 0)
	{
		uint64		tkey = (uint64) target << SIFT_GROUP_SHIFT << cur->ls.ob;
		uint32		lo = 0,
					hi = c->nlist_restart;

		while (lo < hi)
		{
			uint32		mid = lo + (hi - lo) / 2;

			if (list_restart_at(c, mid).prev_key < tkey)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo > 0)
		{
			uint32		r = lo - 1;
			uint32		rr = (r + 1) * SIFT_LIST_RESTART_STEP;

			if (rr > cur->ls.i)
			{
				SiftListRestart rec = list_restart_at(c, r);

				if (rec.codec_off > c->info.codec_len)
					corrupt_blob(&c->info);
				cur->ls.p = c->blob + rec.codec_off;
				cur->ls.prev = rec.prev_key;
				cur->ls.i = cur->ls.bi = cur->ls.cstart = rr;
				cur->ls.bn = cur->ls.ck = cur->ls.cb.cnt = 0;
			}
		}
	}
	return c->ls_seek(cur, target);
}

/* Load restart spans [sp_lo, sp_hi] (inclusive) of a streamed LIST cursor into s->payload */
static void
list_stream_load_spans(SiftPostingCursor *c, uint32 sp_lo, uint32 sp_hi)
{
	SiftPostStream *s = c->stream;
	uint64		off_lo = s->list_head_len,
				off_hi = c->info.codec_len,
				prev = 0;
	uint32		rank_lo = sp_lo * SIFT_LIST_RESTART_STEP,
				rank_hi = Min((uint64) (sp_hi + 1) * SIFT_LIST_RESTART_STEP, (uint64) c->info.df);
	uint8	   *dst;
	Size		len;

	if (sp_lo > 0)
	{
		SiftListRestart rec;

		list_restart_read(c, sp_lo - 1, &rec);
		off_lo = rec.codec_off;
		prev = rec.prev_key;
	}
	if (sp_hi < s->nlist_restart)
	{
		SiftListRestart rec;

		list_restart_read(c, sp_hi, &rec);
		off_hi = rec.codec_off;
	}
	if (off_lo > off_hi || off_hi > c->info.codec_len)
		corrupt_blob(&c->info);
	len = (Size) (off_hi - off_lo);
	dst = stream_buffer(c, &s->payload, &s->payload_cap, len);
	post_read(c->sr, c->info.post_off + off_lo, len, dst);
	memset(dst + len, 0, SIFT_KERN_PAD);
	POST_STAT(stream_groups, 1);

	s->list_span_idx = sp_hi + 1;
	s->list_span_lo = rank_lo;
	s->list_span_hi = rank_hi;
	s->list_span_prev = prev;

	c->cur.ls.p = dst;
	c->cur.ls.end = dst + len;
	c->cur.ls.prev = prev;
	c->cur.ls.n = rank_hi - rank_lo;
	c->cur.ls.i = c->cur.ls.bi = c->cur.ls.cstart = 0;
	c->cur.ls.bn = c->cur.ls.ck = c->cur.ls.cb.cnt = 0;
}

static const sift_grp *
list_stream_seek(sift_cur *cur, uint32_t target)
{
	SiftPostingCursor *c = (SiftPostingCursor *) ((char *) cur - offsetof(SiftPostingCursor, cur));
	SiftPostStream *s = c->stream;

	if (cur->state == 2)
		return NULL;
	if (cur->state == 1 && cur->g.gid >= target)
		return &cur->g;
	for (;;)
	{
		uint32		cur_sp = s->list_span_idx ? s->list_span_idx - 1 : 0;
		uint32		sp = cur_sp;

		if (s->nlist_restart > 0)
		{
			uint64		tkey = (uint64) target << SIFT_GROUP_SHIFT << s->list_ob;
			uint32		lo = s->list_span_idx ? cur_sp : 0,
						hi = s->nlist_restart;

			while (lo < hi)
			{
				uint32		mid = lo + (hi - lo) / 2;
				SiftListRestart rec;

				list_restart_read(c, mid, &rec);
				if (rec.prev_key < tkey)
					lo = mid + 1;
				else
					hi = mid;
			}
			if (lo > sp)
				sp = lo;
		}
		if (s->list_span_idx == 0 || sp > cur_sp)
		{
			list_stream_load_spans(c, sp, sp);
			cur->state = 0;
		}
		{
			const sift_grp *g = s->ls_seek(cur, target);

			if (g == NULL)
			{
				if (s->list_span_hi < c->info.df)
				{
					uint32		next_sp = s->list_span_idx;

					list_stream_load_spans(c, next_sp, next_sp);
					cur->state = 0;
					continue;
				}
				cur->state = 2;
				return NULL;
			}
			/* If the group reached the end of the loaded span, extend if the next span continues the same gid */
			if (cur->ls.i == cur->ls.n && s->list_span_hi < c->info.df)
			{
				uint32		sp_lo = s->list_span_lo / SIFT_LIST_RESTART_STEP;
				uint32		sp_hi = s->list_span_idx - 1;
				uint32		gid = g->gid;
				bool		extended = false;

				while (sp_hi < s->nlist_restart)
				{
					SiftListRestart rec;
					uint8		probe[16];
					uint64		d = 0;
					Size		plen;

					list_restart_read(c, sp_hi, &rec);
					plen = Min((Size) sizeof(probe), (Size) (c->info.codec_len - rec.codec_off));
					post_read(c->sr, c->info.post_off + rec.codec_off, plen, probe);
					if (!sift_get_varint64_n(probe, probe + plen, &d))
						corrupt_blob(&c->info);
					if (((rec.prev_key + d) >> s->list_ob >> SIFT_GROUP_SHIFT) != gid)
						break;
					sp_hi++;
					extended = true;
				}
				if (extended)
				{
					list_stream_load_spans(c, sp_lo, sp_hi);
					cur->state = 0;
					g = s->ls_seek(cur, gid);
					if (g == NULL)
						corrupt_blob(&c->info);
				}
			}
			cur->g.base += s->list_span_lo;
			return &cur->g;
		}
	}
}

void
sift_post_check(SiftPostingCursor *c)
{
	const SiftTermInfo *info = &c->info;
	const uint8 *end = c->blob + c->bloblen;
	const uint32 *base = c->gs ? (BLOB_KEYS(c->blob) + ((c->blob[0] >> 4 & SIFT_F_POFF64) ? c->ng : 2 * c->ng + 1)) : NULL;
	uint32		nib = 0,
				esc = 0,
				row_i = 0,
				ck_i = 0;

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
		uint32		gstart = r,
					gnib = nib;
		bool		tf1 = true;

		if (c->gs && (base[g] != r || hi > info->df || c->gs[g].nib_base != nib || c->gs[g].esc_base != esc))
			corrupt_blob(info);
		if (c->gs && (info->flags & SIFT_TERM_FMT11))
		{
			if (c->gs[g].blk_mask == 0)
				corrupt_blob(info);
			if (c->gs[g].flags & SIFT_GS_BLKBOUND)
			{
				const uint8 *brow = c->blkrows + (uint64) row_i * SIFT_BLKS_PER_SB;

				for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
					if ((brow[b] != 0) != ((c->gs[g].blk_mask & (1u << b)) != 0))
						corrupt_blob(info);
			}
		}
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
		if (c->gs && (c->gs[g].flags & SIFT_GS_TF_CKPT))
		{
			uint32		cnt = hi - gstart;
			uint32		cr[3] = {cnt / 4, cnt / 2, (3 * cnt) / 4};

			if (ck_i >= c->ntf_ckpts || c->tf_ckpts[ck_i].group_idx != g)
				corrupt_blob(info);
			for (int ci = 0; ci < 3; ci++)
			{
				uint32		cn = l1_count(c->l1, gstart, cr[ci]);
				uint32		ce = escapes_from(c->nib, gnib, cn);

				if (sift_get_u24(c->tf_ckpts[ck_i].nib_rel[ci]) != cn ||
					sift_get_u24(c->tf_ckpts[ck_i].esc_rel[ci]) != ce)
					corrupt_blob(info);
			}
			ck_i++;
		}
		if (c->gs && (c->gs[g].flags & SIFT_GS_BLKBOUND))
			row_i++;
	}
	if (c->gs && (info->flags & SIFT_TERM_FMT11))
	{
		uint32		rp = 0;

		if (ck_i != c->ntf_ckpts)
			corrupt_blob(info);
		for (uint32 w = 0; w < c->nwin; w++)
		{
			uint32		first = w * SIFT_POST_WINDOW,
						last = Min(first + SIFT_POST_WINDOW, c->ng);
			uint8		mb = 0;

			if (c->windir[w].row_prefix != rp || sift_get_u24(c->windir[w].last_gid) != (BLOB_KEYS(c->blob)[last - 1] >> 8))
				corrupt_blob(info);
			for (uint32 g = first; g < last; g++)
			{
				mb = Max(mb, c->gs[g].bound);
				rp += (c->gs[g].flags & SIFT_GS_BLKBOUND) != 0;
			}
			if (c->windir[w].max_bound != mb)
				corrupt_blob(info);
		}
	}
	if (!c->gs && c->nlist_restart > 0)
	{
		SiftListRestart prev = {0};

		for (uint32 ri = 0; ri < c->nlist_restart; ri++)
		{
			SiftListRestart rec = list_restart_at(c, ri);
			uint32		rr = (ri + 1) * SIFT_LIST_RESTART_STEP;
			uint32		cn = (info->flags & SIFT_TERM_ALL_TF1) ? 0 : l1_count(c->l1, 0, rr);
			uint32		ce = (info->flags & SIFT_TERM_ALL_TF1) ? 0 : escapes_from(c->nib, 0, cn);

			if (rec.codec_off >= info->codec_len ||
				(ri > 0 && rec.codec_off <= prev.codec_off) ||
				(ri > 0 && rec.prev_key <= prev.prev_key) ||
				rec.nib_base != cn || rec.esc_base != ce)
				corrupt_blob(info);
			prev = rec;
		}
	}
	if (!(info->flags & SIFT_TERM_ALL_TF1) &&
		(nib != info->nnib || c->esc + esc != end ||
		 (info->df % 8 && c->l1[info->df / 8] >> (info->df % 8)) ||
		 (info->nnib % 2 && nibble(c->nib, info->nnib) != 0)))
		corrupt_blob(info);
}

#endif							/* SIFT_POSTING_TF_H */
