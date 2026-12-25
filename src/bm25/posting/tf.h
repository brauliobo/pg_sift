/*
 * bm25/posting/tf.h - Thin C entrypoints for TF decoding, LIST restart seeking,
 * and `sift_post_check`, delegating all logic to `#![forbid(unsafe_code)]` Rust
 * (`sift_bm25::posting::{tf_ops,stream_driver}`). Included by bm25/bridge/posting.c.
 */
#ifndef SIFT_POSTING_TF_H
#define SIFT_POSTING_TF_H

extern bool sift_rs_tf_list_seek(SiftTfPos *pos_io, uint32 r, const uint8 *list_restarts,
								 uint32 nlist_restart, const uint8 *l1, const uint8 *nib, uint32 nnib);
extern int  sift_rs_tf_check_bounds(const uint8 *l1, const uint8 *nib, uint32 nnib, uint64 elen,
									SiftTfPos pos, uint32 n);
extern bool sift_rs_tf_grouped_block_seek(uint32 base, uint32 n, uint32 blk_rank,
										  const SiftGroupScore *gs, uint32 gidx,
										  const SiftTfCkpt *tf_ckpts, uint32 ntf_ckpts,
										  const uint8 *l1, const uint8 *nib, uint32 nnib,
										  SiftTfPos *pos_out);
extern int  sift_rs_list_restart_seek(const uint8 *list_restarts, uint32 nlist_restart, uint64 tkey,
									  uint32 cur_i, uint64 codec_len, uint64 *codec_off_out,
									  uint64 *prev_key_out, uint32 *rr_out);
extern bool sift_rs_post_check_mem(const SiftTermInfo *info, const uint8 *blob, Size bloblen,
								   uint32 ng, const SiftGroupScore *gs, const uint8 *blkrows,
								   const SiftTfCkpt *tf_ckpts, uint32 ntf_ckpts,
								   const SiftWinDirEnt *windir, uint32 nwin,
								   const uint8 *list_restarts, uint32 nlist_restart,
								   const uint8 *l1, const uint8 *nib, const uint8 *esc);

static SiftTfPos
list_tf_seek(const SiftPostingCursor *c, uint32 r)
{
	SiftTfPos pos = c->next;

	if (!sift_rs_tf_list_seek(&pos, r, c->list_restarts, c->nlist_restart, c->l1, c->nib, c->info.nnib))
		sift_codec_corrupt("tf stream: the L1 bits count more nibbles than the stream holds");
	return pos;
}

static void
tf_check(const SiftPostingCursor *c, const SiftTfPos *pos, uint32 n)
{
	int rc = sift_rs_tf_check_bounds(c->l1, c->nib, c->info.nnib, (uint64) (c->blob + c->bloblen - c->esc), *pos, n);

	if (rc == 1)
		sift_codec_corrupt("tf stream: a group starts past the nibbles");
	if (rc == 2)
		sift_codec_corrupt("tf stream: the nibbles of a group are not inside the stream");
	if (rc == 3)
		sift_codec_corrupt("tf stream: the escape bytes of a group are not inside the stream");
}

static bool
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
		SiftErrBuf eb = {0};
		SiftStatus st = sift_rs_ps_tf_range(c->stream, c, &ps_ops, c->cur.gr.i, g->base, n, off, cnt, tf, is_block, &eb);

		if (st != SIFT_STATUS_OK)
			r3_raise_err(st, &eb);
		return true;
	}
	return false;
}

void
sift_post_group_tf(SiftPostingCursor *c, uint8 *tf)
{
	const sift_grp *g = &c->cur.g;
	uint32 n = g->n ? g->n : (uint32) sift_grp_count(g);
	SiftTfPos pos;

	if (post_tf_fast(c, g, n, 0, n, tf, false))
		return;
	pos = c->gs ? (SiftTfPos) {g->base, c->gs[c->cur.gr.i].nib_base, c->gs[c->cur.gr.i].esc_base} : list_tf_seek(c, g->base);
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
	uint32 n = g->n ? g->n : (uint32) sift_grp_count(g);
	SiftTfPos pos;

	if (blk_cnt == 0)
		return;
	if ((uint64) blk_rank + blk_cnt > n)
		sift_codec_corrupt("tf stream: a block lies past its group");
	if (post_tf_fast(c, g, n, blk_rank, blk_cnt, tf, true))
		return;
	if (c->gs)
	{
		if (!sift_rs_tf_grouped_block_seek(g->base, n, blk_rank, &c->gs[c->cur.gr.i], c->cur.gr.i,
										   c->tf_ckpts, c->ntf_ckpts, c->l1, c->nib, c->info.nnib, &pos))
			sift_codec_corrupt("tf stream: the nibbles before a block are not inside the stream");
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
		uint64 off = 0, prev = 0;
		uint32 rr = 0;
		int rc = sift_rs_list_restart_seek(c->list_restarts, c->nlist_restart,
										   (uint64) target << SIFT_GROUP_SHIFT << cur->ls.ob,
										   cur->ls.i, c->info.codec_len, &off, &prev, &rr);

		if (rc < 0)
			corrupt_blob(&c->info);
		if (rc > 0)
		{
			cur->ls.p = c->blob + off;
			cur->ls.prev = prev;
			cur->ls.i = cur->ls.bi = cur->ls.cstart = rr;
			cur->ls.bn = cur->ls.ck = cur->ls.cb.cnt = 0;
		}
	}
	return c->ls_seek(cur, target);
}

static SiftStatus
c_ls_seek_try(sift_cur *cur, uint32_t target, const sift_grp **out, SiftErrBuf *err)
{
	SiftPostingCursor *c = (SiftPostingCursor *) ((char *) cur - offsetof(SiftPostingCursor, cur));
	SiftStatus st = SIFT_STATUS_OK;

	R3_TRY_BEGIN();
	*out = c->ls_seek(cur, target);
	R3_TRY_END(err, st);
	return st;
}

static const sift_grp *
list_stream_seek(sift_cur *cur, uint32_t target)
{
	SiftPostingCursor *c = (SiftPostingCursor *) ((char *) cur - offsetof(SiftPostingCursor, cur));
	const sift_grp *g = NULL;
	SiftErrBuf eb = {0};
	SiftStatus st = sift_rs_ps_list_seek(c->stream, cur, c, &ps_ops, target, c_ls_seek_try, &g, &eb);

	if (st != SIFT_STATUS_OK)
		r3_raise_err(st, &eb);
	return g;
}

void
sift_post_check(SiftPostingCursor *c)
{
	if (!sift_rs_post_check_mem(&c->info, c->blob, c->bloblen, c->ng, c->gs, c->blkrows,
								c->tf_ckpts, c->ntf_ckpts, c->windir, c->nwin,
								c->list_restarts, c->nlist_restart, c->l1, c->nib, c->esc))
		corrupt_blob(&c->info);
}

#endif
