/*
 * bm25/walk.c - segment inspection and verification: sift_seg_walk (sift.segments, sift.verify, tests).
 */
#include "core/host.h"

#include "bm25/analyze/analyze.h"
#include "bm25/kernels/kernels.h"
#include "core/f1/live/live.h"
#include "core/popcount.h"
#include "bm25/segment/segment.h"

#include "bm25/segment/int.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/varint.h"

const uint32 sift_df_class_lo[SIFT_DF_CLASSES] = {1, 2, 3, 16, 128, 1024, 8192, 65536, 524288};
const char *const sift_df_class_name[SIFT_DF_CLASSES] = {
	"1", "2", "3-15", "16-127", "128-1K", "1K-8K", "8K-64K", "64K-512K", "512K+"
};

typedef struct Walk
{
	SiftSegment *seg;
	SiftScoreRef ref;
	bool		verify;
	bool		stops;			/* the index's text search configuration drops stop words, which keep a position, or it has fields, whose boundary skips SIFT_FIELD_GAP: positions may pass dl */
	SiftSegStats *st;
	SiftWalkVisit visit;
	void	   *arg;
	uint64		ndocs;
	DocCache	dc;				/* the dl of the docs the postings of a term name: the SBs it touches, within the maintenance memory */
	/* current term */
	MemoryContext tcxt;
	sift_tid   *tids;			/* SIFT_GRP_MAXTIDS */
	uint8	   *gtf;
	uint16	   *gdl;
	char		prev[SIFT_MAX_TERM_BYTES];
	int			prevlen;
	uint32		nslots;			/* terms with a slot so far (format 2) */
} Walk;

/* Every doc of the segment; checks the docmap on the way */
static void
walk_docs(Walk *w)
{
	SiftSegment *seg = w->seg;
	DocMap	   *dm = docmap(seg);
	uint64		sum = 0;

	for (int64 i = 0; i < dm->nsb; i++)
	{
		load_sb(seg, dm, i);
		index_sb(seg, dm);
		w->st->parts.docmap_presence += dm->reclen;
		for (int p = 0; p < SIFT_SB_PAGES; p++)
		{
			const uint64 *om = dm->om + dm->ix->maskidx[p] * SIFT_OFFMASK_WORDS;
			BlockNumber blk = dm->current.sb * SIFT_SB_PAGES + p;
			const uint16 *row = dm->ix->rows[p] ? dl_row(dm, p) : NULL;

			if (row)
			{
				w->st->parts.docmap_dl += SIFT_DL_ROW_BYTES(dm->dlcode, dm->ix->rowlen[p]);
				w->st->parts.docmap_presence -= SIFT_DL_ROW_BYTES(dm->dlcode, dm->ix->rowlen[p]);
			}
			for (int o = 0; row && o < dm->ix->rowlen[p]; o++)
			{
				uint16		v = row[o];

				if (!((om[o / 64] >> (o % 64)) & 1))
				{
					if (w->verify && v != 0)
						corrupt(seg, "Absent slot (%u,%d) has dl %u.", blk, o + 1, v);
					continue;
				}
				w->ndocs++;
				sum += v;
			}
		}
		CHECK_FOR_INTERRUPTS();
	}
	if (w->ndocs != seg->hdr->ndocs || sum != seg->hdr->sum_dl)
		corrupt(seg, "DOCMAP holds %llu docs and %llu tokens, the header %llu and %llu.",
				ULL(w->ndocs), ULL(sum), ULL(seg->hdr->ndocs), ULL(seg->hdr->sum_dl));
}

static void
verify_live(Walk *w)
{
	SiftSegment *seg = w->seg;
	SiftLive	l = seg_live(seg);
	uint32		nsb = l.nsb;
	uint64		start = SIFT_LIVE_START(nsb),
				live = 0;
	Buffer		buf = InvalidBuffer;
	SiftLiveHeaderData lh;
	bool		dirty = false;

	for (int i = 0; i < (int) sizeof(lh); i++)
		((uint8 *) &lh)[i] = sift_live_byte(&l, i, &buf);
	if (lh.nsb != nsb || SIFT_PAYLOAD_PAGES(start + (seg->hdr->ndocs + 7) / 8) != seg->hdr->live_npages)
		corrupt(seg, "Liveness header lists %u SBs in %u pages, expected %u.", lh.nsb, seg->hdr->live_npages, nsb);
	for (uint32 i = 0; i < (nsb + 7) / 8; i++)
		dirty |= sift_live_byte(&l, sizeof(lh) + i, &buf) != 0;
	for (uint64 r = 0; r < seg->hdr->ndocs; r += 8)
	{
		uint8		v = sift_live_byte(&l, start + r / 8, &buf);

		if (seg->hdr->ndocs - r < 8 && (v >> (seg->hdr->ndocs - r)) != 0)
			corrupt(seg, "Liveness bits are set past the last doc.");
		live += sift_pc64(v);
	}
	UnlockReleaseBuffer(buf);
	if (live + lh.ndead != seg->hdr->ndocs || ((seg->entry.flags & SIFT_SEG_DIRTY) == 0 && (dirty || lh.ndead)))
		corrupt(seg, "%llu live and %u dead of %llu docs (dirty flag %d).",
				ULL(live), lh.ndead, ULL(seg->hdr->ndocs), (seg->entry.flags & SIFT_SEG_DIRTY) != 0);
}

/* Format 2: the live rows are the docmap's offsets less the vacuumed docs, the header counts them, and the table counts their postings */
static void
verify_live2(Walk *w)
{
	SiftSegment *seg = w->seg;
	SiftLive	l = seg_live(seg);
	SiftLive2HeaderData h;
	DocMap	   *dm = docmap(seg);
	uint8	   *dirty;
	uint64		dead = 0,
				dead_dl = 0,
				rowbytes = 0;
	bool		anydirty = false;

	sift_live2_header(&l, &h);
	dirty = palloc((h.nsb + 7) / 8);
	sift_live2_dirty(&l, &h, dirty);
	for (uint32 i = 0; i < (h.nsb + 7) / 8; i++)
		anydirty |= dirty[i] != 0;
	live2(seg)->rok = false;
	for (int64 i = 0; i < dm->nsb; i++)
	{
		uint32		sb = docref(seg, dm, i).sb,
					idx = sb - seg->hdr->sb_lo;
		const sift_grp *rows;
		uint64		sbdead = 0;
		int			k = 0;

		load_sb(seg, dm, i);
		index_sb(seg, dm);
		live2(seg)->rok = false;
		rows = live2_rows(seg, sb);
		if (rows == NULL || memcmp(rows->pages, dm->pagemask, sizeof(dm->pagemask)) != 0)
			corrupt(seg, "The live rows of SB %u are not those of its pages.", sb);
		rowbytes += sizeof(SiftLive2RegionData) + (uint64) dm->np * rows->w;
		for (int p = 0; p < SIFT_SB_PAGES; p++)
		{
			const uint64 *om = dm->om + dm->ix->maskidx[p] * SIFT_OFFMASK_WORDS,
					   *live = (const uint64 *) (rows->off + (Size) k * rows->w);
			const uint16 *dl;

			if (!dm->ix->rows[p])
				continue;
			dl = dl_row(dm, p);
			for (int wd = 0; wd < SIFT_OFFMASK_WORDS; wd++)
			{
				uint64		lv = wd < (int) (rows->w / 8) ? live[wd] : 0;

				if ((lv & ~om[wd]) || (wd >= (int) (rows->w / 8) && om[wd]))
					corrupt(seg, "The live row of page %d of SB %u holds offsets the docmap does not (word %d).", p, sb, wd);
				for (uint64 m = om[wd] & ~lv; m; m &= m - 1, sbdead++)
					dead_dl += dl[wd * 64 + __builtin_ctzll(m)];
			}
			k++;
		}
		if (sbdead > 0 && !(dirty[idx / 8] >> (idx % 8) & 1))
			corrupt(seg, "SB %u has %llu dead docs and no dirty bit.", sb, ULL(sbdead));
		dead += sbdead;
	}
	if (dead != h.ndead || dead_dl != h.dead_dl || rowbytes != h.tbl_off - h.rows_off ||
		((seg->entry.flags & SIFT_SEG_DIRTY) == 0 && (anydirty || h.ndead)))
		corrupt(seg, "%llu dead docs (%llu tokens) in %llu bytes of rows; the header %u (%llu), %llu bytes (dirty flag %d).",
				ULL(dead), ULL(dead_dl), ULL(rowbytes), h.ndead, ULL(h.dead_dl), ULL(h.tbl_off - h.rows_off),
				(seg->entry.flags & SIFT_SEG_DIRTY) != 0);
	pfree(dirty);
	{
		SiftLive2BoundsHdr bh;

		if (sift_live2_bounds_header(&l, &h, &bh) && bh.nentries > 0)
		{
			uint64		off = TYPEALIGN(8, (uint64) h.tbl_off + (uint64) h.nslots * sizeof(uint32)) + sizeof(bh);
			const uint32 n = Min(bh.nentries, (uint32) SIFT_LIVE2_BOUNDS_MAX);
			SiftLive2BoundEntry *entries = palloc((Size) n * sizeof(SiftLive2BoundEntry));

			sift_live_copy(&l, off, (uint64) n * sizeof(SiftLive2BoundEntry), (uint8 *) entries);
			if (sift_live2_bounds_checksum(entries, bh.nentries) != bh.checksum)
				corrupt(seg, "Bound override checksum mismatch (%u entries).", bh.nentries);
			for (uint32 i = 0; i < bh.nentries; i++)
			{
				if (entries[i].sb < seg->hdr->sb_lo || entries[i].sb > seg->hdr->sb_hi)
					corrupt(seg, "Bound override SB %u outside segment range %u-%u.",
							entries[i].sb, seg->hdr->sb_lo, seg->hdr->sb_hi);
				if (i > 0 && (entries[i].post_off < entries[i - 1].post_off ||
							  (entries[i].post_off == entries[i - 1].post_off && entries[i].sb <= entries[i - 1].sb)))
					corrupt(seg, "Bound override entries out of order at %u.", i);
			}
			pfree(entries);
		}
	}
}

/* The table of dead postings against the postings themselves; after the walk of the terms has checked them */
static void
verify_dead2(Walk *w)
{
	SiftSegment *seg = w->seg;
	SiftLive	l = seg_live(seg);
	SiftLive2HeaderData h;

	sift_live2_header(&l, &h);
	if (h.tbl_ndead == h.ndead)
	{
		/* check-memory: allow the slots of one segment liveness header */
		uint32	   *have = palloc(Max(h.nslots, 1) * sizeof(uint32)),
				   *want = palloc(Max(h.nslots, 1) * sizeof(uint32));

		if (w->nslots != h.nslots)
			corrupt(seg, "The dictionary has %u terms with a slot, the table %u.", w->nslots, h.nslots);
		sift_live2_dead_all(&l, &h, have);
		count_dead(seg, &h, want);
		for (uint32 i = 0; i < h.nslots; i++)
			if (have[i] != want[i])
				corrupt(seg, "The table counts %u dead postings for slot %u, the postings %u.", have[i], i, want[i]);
		pfree(have);
		pfree(want);
	}
}

static int
df_class(uint32 df)
{
	int			c = SIFT_DF_CLASSES - 1;

	while (df < sift_df_class_lo[c])
		c--;
	return c;
}

/*
 * The position record of posting number rank of the term: the count of occurrences against tf, the last one against dl, and the
 * checkpoint of its block
 */
static void
check_record(Walk *w, SiftPosReader *pr, const char *term, int len, uint32 rank, SiftKey key, uint8 tf, uint16 dl)
{
	uint32		reclen,
				cnt,
				last;
	bool		ckpt = sift_post_pos_ckpt_ok(pr, rank);
	const uint8 *rec = sift_post_pos_next(pr, &reclen);

	if (sift_pos_skip(rec, rec + reclen, &cnt, &last) != rec + reclen)
		corrupt(w->seg, "Posting (%u,%u) of \"%.*s\" has a position record of %u bytes holding another number.",
				sift_key_block(key), (uint32) (key & 0xFFFF), len, term, reclen);
	if (!ckpt || (tf < SIFT_MAX_TF ? cnt != tf : cnt < SIFT_MAX_TF) || (dl < SIFT_MAX_DL && last >= dl && !w->stops))
		corrupt(w->seg, "Posting (%u,%u) of \"%.*s\" has %u positions ending at %u for tf %u, dl %u.",
				sift_key_block(key), (uint32) (key & 0xFFFF), len, term, cnt, last, tf, dl);
}

/* The bytes of one term in the parts of SiftPartStats, as the writers lay them out (bm25/dict/dict.h, bm25/posting/posting.h) */
static void
account_term(SiftPartStats *ps, bool packed, bool fmt64, int shared, int len, const SiftTermInfo *info, const SiftPostingCursor *c)
{
	uint64		df = info->df;
	bool		pos = (info->flags & SIFT_TERM_POS) != 0;
	bool		tf1 = (info->flags & SIFT_TERM_ALL_TF1) != 0;

	if (packed)
	{
		ps->dict_terms += 1 + (shared >= 15) + (len - shared - 1 >= 15) + len - shared;
		ps->dict_entries += 2 + (df >= 15 ? sift_varint_len(df - 15) : 0);
	}
	else
	{
		ps->dict_terms += 2 + len - shared;
		ps->dict_entries += sift_varint_len(df) + 2;
	}
	if (info->flags & SIFT_TERM_INLINE)
	{
		ps->inline_terms++;
		ps->dict_inline_keys += (packed ? sift_varint_len(sift_dict_pack_key(info->inline_keys[0])) : sift_varint_len(info->inline_keys[0])) +
			(df > 1 ? (packed ? sift_varint_len(sift_dict_pack_key(info->inline_keys[1]) - sift_dict_pack_key(info->inline_keys[0])) :
					   sift_varint_len(info->inline_keys[1] - info->inline_keys[0])) : 0) + (tf1 ? 0 : df);
		if (pos)
			ps->dict_inline_pos += sift_varint_len(info->pos_len) + info->pos_len;
	}
	else
	{
		uint64		side = info->post_len - info->codec_len - (pos ? info->pos_len : 0);
		uint32		ng,
					nrows;

		ps->blob_terms++;
		ps->dict_entries += sift_varint_len(info->post_len) + sift_varint_len(info->post_len - info->codec_len) +
			(tf1 ? 0 : sift_varint_len(info->nnib)) + (pos ? sift_varint_len(info->pos_len) : 0);
		sift_post_group_stats(c, &ng, &nrows);
		if (info->flags & SIFT_TERM_SPARSE)
			ps->list_codec += info->codec_len;
		else
		{
			uint64		gdir = fmt64 ? SIFT_GROUPED64_TABLE_BYTES(ng) : SIFT_GROUPED_TABLE_BYTES(ng);

			ps->grouped_dir += gdir;
			ps->grouped_payload += info->codec_len - gdir;
		}
		if (side > 0)
		{
			uint64		bmw_bytes = (info->flags & SIFT_TERM_BMW128) ? SIFT_BMW128_COUNT(df) * sizeof(SiftBmw128) : 0;
			uint64		fmt11_bytes = sift_post_fmt11_bytes(c);

			ps->align_pad += ALIGN4(info->codec_len) - info->codec_len;
			side -= ALIGN4(info->codec_len) - info->codec_len;
			ps->gscore += (uint64) ng * sizeof(SiftGroupScore);
			ps->blkbound += (uint64) nrows * SIFT_BLKS_PER_SB + bmw_bytes + fmt11_bytes;
			side -= (uint64) ng * sizeof(SiftGroupScore) + (uint64) nrows * SIFT_BLKS_PER_SB + bmw_bytes + fmt11_bytes;
			if (!tf1)
			{
				ps->tf_l1 += (df + 7) / 8;
				ps->tf_nib += ((uint64) info->nnib + 1) / 2;
				ps->tf_esc += side - (df + 7) / 8 - ((uint64) info->nnib + 1) / 2;
			}
		}
		if (pos)
		{
			uint64		ckpt_sz = (info->flags & SIFT_TERM_POS64) ? sizeof(uint64) : sizeof(uint32);

			ps->pos_ckpt += (df + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY * ckpt_sz;
			ps->pos_records += info->pos_len - (df + SIFT_POS_EVERY - 1) / SIFT_POS_EVERY * ckpt_sz;
		}
	}
}

static bool
walk_term(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	Walk	   *w = arg;
	SiftSegment *seg = w->seg;
	MemoryContext old = MemoryContextSwitchTo(w->tcxt);
	SiftPostingCursor *c;
	SiftPosReader *pr = NULL;
	const SiftGroupBounds *b;
	int			nb,
				bi = 0,
				shared = 0;
	uint32		n = 0;
	SiftKey		prev = 0;
	SiftDfClassStats *cls = &w->st->cls[df_class(Max(info->df, 1))];

	if (w->verify && w->prevlen >= 0 && sift_term_cmp(w->prev, w->prevlen, term, len) >= 0)
		corrupt(seg, "Dictionary term \"%.*s\" follows \"%.*s\".", len, term, w->prevlen, w->prev);
	/* a block's first term is not front coded */
	if (w->st->nterms % SIFT_DICT_BLOCK != 0)
		while (shared < Min(len, w->prevlen) && term[shared] == w->prev[shared])
			shared++;
	memcpy(w->prev, term, len);
	w->prevlen = len;
	if (info->df > w->ndocs)
		corrupt(seg, "Term \"%.*s\" has df %u in a segment of %llu docs.", len, term, info->df, ULL(w->ndocs));
	if (w->verify && seg->fmt >= SIFT_SEGFMT_LIVEROWS &&
		info->slot != ((info->flags & SIFT_TERM_INLINE) ? -1 : (int32) w->nslots++))
		corrupt(seg, "Term \"%.*s\" has slot %d, expected %d.", len, term, info->slot,
				(info->flags & SIFT_TERM_INLINE) ? -1 : (int) w->nslots - 1);
	c = w->verify ? sift_post_open_verified(&seg->sr, info, w->tcxt) : sift_post_open(&seg->sr, info, w->tcxt);
	if (w->verify)
		sift_post_check(c);
	if (w->verify && (info->flags & SIFT_TERM_POS))
		pr = sift_post_pos_reader(c, w->tcxt);
	b = sift_post_bounds(c, &nb);
	account_term(&w->st->parts, seg->fmt >= SIFT_SEGFMT_PACKED, seg->fmt >= SIFT_SEGFMT_F21, shared, len, info, c);
	for (const sift_grp *g = sift_next(sift_post_cursor(c)); g; g = sift_next(sift_post_cursor(c)))
	{
		uint32		k = sift_grp_tids(g, NULL, w->tids);
		SBDocs	   *docs;

		if (k == 0 || n + k > info->df || (g->n && g->n != k) || g->base != n)
			corrupt(seg, "Term \"%.*s\" decodes past its df %u.", len, term, info->df);
		sift_post_group_tf(c, w->gtf);
		const SiftGroupBounds *bound;

		if (b)
			while (bi < nb && b[bi].gid < g->gid)
				bi++;
		else
			bi = sift_post_window_seek(c, bi, g->gid);
		bound = bi == nb ? NULL : b ? &b[bi] : sift_post_window_bound(c, bi);
		if (!bound || bound->gid != g->gid)
			corrupt(seg, "Term \"%.*s\" has no bound for SB %u.", len, term, g->gid);
		docs = sbdocs_get(&w->dc, g->gid);
		for (uint32 j = 0; j < k; j++)
		{
			uint32		slot;
			uint16		dl;
			uint8		ub;

			if (sift_block_sb(sift_key_block(w->tids[j])) != g->gid)
				corrupt(seg, "Posting (%u,%u) of \"%.*s\" lies in a group of SB %u.", sift_key_block(w->tids[j]),
						(uint32) (w->tids[j] & 0xFFFF), len, term, g->gid);
			dl = w->gdl[j] = sbdocs_raw(&w->dc, docs, w->tids[j], &slot);
			if (n + j > 0 && w->tids[j] <= (j ? w->tids[j - 1] : prev))
				corrupt(seg, "Postings of \"%.*s\" are out of order.", len, term);
			ub = sift_bound_u8(&w->ref, w->gtf[j], dl);
			if (w->verify && SIFT_FIELD_TERM(term[0], sift_seg_nfields(seg)))
			{
				SiftDocChunk dc;
				SiftScoreRef ref = w->ref;
				int			f = (unsigned char) term[0] - SIFT_FIELD_BASE;
				int			page = sift_key_block(w->tids[j]) & (SIFT_SB_PAGES - 1);

				sift_seg_docs(seg, g->gid, &dc);
				ref.avgdl = sift_seg_field_avgdl_ref(seg, f);
				ub = sift_bound_u8(&ref, w->gtf[j], sift_seg_doc_field_dl(seg, &dc, page, (w->tids[j] & 0xFFFF) - 1, NULL, 0, f));
			}
			if (w->verify && (w->gtf[j] == 0 || ub > info->max_bound || ub > bound->bound ||
				ub > bound->blk_bound[(SIFT_BLK(w->tids[j]) & (SIFT_SB_PAGES - 1)) >> SIFT_BLK_SHIFT]))
				corrupt(seg, "Posting (%u,%u) of \"%.*s\" (tf %u, dl %u, bound %u) exceeds its bounds %u/%u/%u.",
						SIFT_BLK(w->tids[j]), SIFT_OFF(w->tids[j]), len, term, w->gtf[j], dl, ub,
						info->max_bound, bound->bound,
						bound->blk_bound[(SIFT_BLK(w->tids[j]) & (SIFT_SB_PAGES - 1)) >> SIFT_BLK_SHIFT]);
			if (pr)
				check_record(w, pr, term, len, n + j, w->tids[j], w->gtf[j], dl);
		}
		prev = w->tids[k - 1];
		if (w->visit)
			w->visit(w->arg, term, len, info, w->tids, w->gtf, w->gdl, k);
		n += k;
	}
	if (n != info->df)
		corrupt(seg, "Term \"%.*s\" has %u postings, df %u.", len, term, n, info->df);
	if (pr && sift_post_pos_rest(pr) != 0)
		corrupt(seg, "Term \"%.*s\" has %llu bytes of positions after its %u postings.", len, term, ULL(sift_post_pos_rest(pr)), info->df);
	cls->terms++;
	cls->postings += n;
	if (info->flags & SIFT_TERM_INLINE)
		cls->inline_terms++;
	else
	{
		cls->list_terms += (info->flags & SIFT_TERM_SPARSE) != 0;
		cls->grouped_terms += (info->flags & SIFT_TERM_SPARSE) == 0;
		cls->codec_bytes += info->codec_len;
		cls->sidecar_bytes += info->post_len - info->codec_len - ((info->flags & SIFT_TERM_POS) ? info->pos_len : 0);
	}
	w->st->nterms++;
	w->st->postings += n;
	MemoryContextSwitchTo(old);
	MemoryContextReset(w->tcxt);
	return true;
}

void
sift_seg_walk(SiftSegment *seg, const SiftScoreRef *ref, bool verify, SiftSegStats *st,
			  SiftWalkVisit visit, void *arg)
{
	Walk		w = {0};
	const SiftSectionRef *s = seg->hdr->sections;

	memset(st, 0, sizeof(SiftSegStats));
	w.seg = seg;
	w.ref = *ref;
	w.ref.avgdl = seg->hdr->avgdl_ref;
	w.verify = verify;
	if (seg->index)
	{
		SiftAnalyzerConfig cfg;

		sift_analyzer_config_from_index(seg->index, &cfg);
		w.stops = cfg.stemmer == SIFT_STEM_TS || cfg.nfields > 0;
	}
	w.st = st;
	w.visit = visit;
	w.arg = arg;
	w.prevlen = -1;
	w.tcxt = sift_mem_allocset_create(CurrentMemoryContext, "sift walk term");
	w.tids = palloc(SIFT_GRP_MAXTIDS * sizeof(sift_tid));
	w.gtf = palloc(SIFT_GRP_MAXTIDS + SIFT_KERN_PAD);
	w.gdl = palloc(SIFT_GRP_MAXTIDS * sizeof(uint16));
	doccache_init(&w.dc, seg, CurrentMemoryContext, sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2, NULL);
	st->dict_bytes = s[SIFT_SEC_DICT].len + s[SIFT_SEC_DICTIDX].len + seg->hdr->dictroot_n * sizeof(uint64) +
		sift_dict_fst_bytes(seg->dict);
	walk_docs(&w);
	if (verify && seg->fmt >= SIFT_SEGFMT_LIVEROWS)
		verify_live2(&w);
	else if (verify)
		verify_live(&w);
	sift_dict_scan(seg->dict, NULL, 0, NULL, 0, walk_term, &w);
	if (verify && sift_seg_nfields(seg) > 0)
		sift_seg_verify_fields(seg);
	if (st->nterms != seg->hdr->nterms)
		corrupt(seg, "Dictionary holds %llu terms, the header %llu.", ULL(st->nterms), ULL(seg->hdr->nterms));
	{
		DocMap	   *dm = docmap(seg);

		st->parts.docmap_attr = dm->dir_off - dm->recs_end;
		st->parts.docmap_dir = s[SIFT_SEC_DOCMAP].off + s[SIFT_SEC_DOCMAP].len - dm->dir_off;
	}
	st->parts.dictidx = s[SIFT_SEC_DICTIDX].len + seg->hdr->dictroot_n * sizeof(uint64) +
		sift_dict_fst_bytes(seg->dict);
	st->parts.dict_blocks = s[SIFT_SEC_DICT].len - st->parts.dict_terms - st->parts.dict_entries - st->parts.dict_inline_keys -
		st->parts.dict_inline_pos;
	if (verify && seg->fmt >= SIFT_SEGFMT_LIVEROWS)
		verify_dead2(&w);
	MemoryContextDelete(w.tcxt);
}
