/*
 * col/f2/compact/hybrid_dict.c - dictionary inheritance, sorted union, and dict-code-only
 * granule chunk remap for hybrid zero-decode compaction.
 * check-memory: allow-allocs bounded to tracked compaction memory context
 */
#include "core/host.h"

#include "lib/stringinfo.h"

#include "col/compress.h"
#include "col/fsst.h"
#include "col/f2/compact/hybrid.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "core/page_io.h"

typedef struct HybCdictCb
{
	MemoryContextCallback cb;
	void	   *cdict;
} HybCdictCb;

static void
hyb_cdict_free(void *arg)
{
	HybCdictCb *h = arg;

	if (h->cdict != NULL)
		sift_colz_zstd_free_cdict(h->cdict);
}

typedef struct HybStrRef
{
	const char *p;
	uint32		len;
} HybStrRef;

static int
str_ref_cmp(const void *a, const void *b)
{
	const HybStrRef *x = a,
			   *y = b;
	int			c = Min(x->len, y->len) > 0 ? memcmp(x->p, y->p, Min(x->len, y->len)) : 0;

	return c != 0 ? c : (x->len > y->len) - (x->len < y->len);
}

uint32
sift_hybrid_dict_find(const SiftDictEnc *d, const char *s, uint32 len)
{
	uint32		lo = 0,
				hi = d->n;

	while (lo < hi)
	{
		uint32		mid = (lo + hi) / 2;
		int			c = memcmp(d->p[mid], s, Min(d->len[mid], len));

		if (c == 0)
			c = (d->len[mid] > len) - (d->len[mid] < len);
		if (c == 0)
			return mid;
		if (c < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return PG_UINT32_MAX;
}

uint32 *
sift_hybrid_encode_col_dcodes(const SiftDictEnc *d, const SiftColIn *sl, int nv)
{
	uint32	   *dc = palloc(Max(nv, 1) * sizeof(uint32));

	for (int r = 0; r < nv; r++)
	{
		if (sl->isnull != NULL && sl->isnull[r])
			dc[r] = 0;
		else
		{
			uint32		code = sift_hybrid_dict_find(d, sl->s[r], sl->slen[r]);

			if (code == PG_UINT32_MAX)
			{
				pfree(dc);
				return NULL;
			}
			dc[r] = code;
		}
	}
	return dc;
}

/*
 * The union dictionary of string column c. need_pass_dict: pass-through granules keep codes of it, so a rewritten string may stay out (its granule encodes
 * without codes); need_codes: a cube of the pre-aggregates reads the codes of every row, so each rewritten string must be in it, or the plan gives up.
 */
static bool
build_dict_for_col(SiftHybridCtx *hx, int c, const SiftHybEpochs *he, uint64 est_nn,
				   bool need_pass_dict, bool need_codes, const bool *part_has_pass)
{
	SiftHybridDictPlan *dp = &hx->dp;
	const SiftPartDict **in_dicts = palloc0(hx->ngens * sizeof(SiftPartDict *));
	uint64		total_cand = 0;
	HybStrRef  *all;
	uint32		nall = 0,
				nd = 0;
	SiftDictEnc *enc;
	bool		any_in = false;
	uint32		dmax = sift_part_dict_max(Max(est_nn, 1));

	for (int p = 0; p < hx->ngens; p++)
	{
		in_dicts[p] = sift_part_dict_load(hx->rel, hx->in[p].part, c, SIFT_DICT_KIND_STR);
		if (in_dicts[p] != NULL)
		{
			total_cand += in_dicts[p]->n;
			any_in = true;
		}
	}
	if (!any_in && !need_pass_dict)
	{
		pfree(in_dicts);
		return true;
	}
	for (int e = 0; e < he->nbuckets; e++)
		if (he->items[e].rb != NULL)
			total_cand += sift_rowbuf_values(he->items[e].rb, c);
	if (total_cand == 0)
	{
		pfree(in_dicts);
		return true;
	}
	/* check-memory: allow string pointers bounded by tracked compaction context */
	all = MemoryContextAllocHuge(CurrentMemoryContext, Max(total_cand, 1) * sizeof(HybStrRef));
	for (int p = 0; p < hx->ngens; p++)
		if (in_dicts[p] != NULL)
			for (uint32 i = 0; i < in_dicts[p]->n; i++)
				all[nall++] = (HybStrRef) {in_dicts[p]->bytes + in_dicts[p]->off[i], in_dicts[p]->off[i + 1] - in_dicts[p]->off[i]};
	for (int e = 0; e < he->nbuckets; e++)
	{
		const SiftRowBuf *rb = he->items[e].rb;
		uint32		nv;

		if (rb == NULL)
			continue;
		nv = sift_rowbuf_values(rb, c);
		for (uint32 i = 0; i < nv; i++)
			if (!rb->isnull[c][i] && rb->slen[c][i] <= 1024)
				all[nall++] = (HybStrRef) {rb->s[c][i], rb->slen[c][i]};
			else if (!rb->isnull[c][i] && need_codes)
			{
				pfree(all);
				pfree(in_dicts);
				return false;
			}
	}
	if (nall == 0)
	{
		pfree(all);
		pfree(in_dicts);
		return true;
	}
	qsort(all, nall, sizeof(HybStrRef), str_ref_cmp);
	for (uint32 i = 0; i < nall; i++)
		if (i == 0 || str_ref_cmp(&all[nd - 1], &all[i]) != 0)
			all[nd++] = all[i];
	/*
	 * If rewritten strings pushed union cardinality over the part-dict cap while pass-through
	 * granules need a STR dict, fall back to the union of pass-through parts' dicts only;
	 * rewritten granules with unseen strings will encode without part-dict instead of aborting hybrid.
	 */
	if (nd > dmax && need_pass_dict && !need_codes)
	{
		nall = 0;
		nd = 0;
		for (int p = 0; p < hx->ngens; p++)
			if (part_has_pass[p] && in_dicts[p] != NULL)
				for (uint32 i = 0; i < in_dicts[p]->n; i++)
					all[nall++] = (HybStrRef) {in_dicts[p]->bytes + in_dicts[p]->off[i], in_dicts[p]->off[i + 1] - in_dicts[p]->off[i]};
		if (nall > 0)
		{
			qsort(all, nall, sizeof(HybStrRef), str_ref_cmp);
			for (uint32 i = 0; i < nall; i++)
				if (i == 0 || str_ref_cmp(&all[nd - 1], &all[i]) != 0)
					all[nd++] = all[i];
		}
	}
	if (nd > dmax)
	{
		pfree(all);
		pfree(in_dicts);
		return !need_pass_dict;
	}
	{
		uint64		total_bytes = 0,
					off = 0;
		char	   *arena;

		for (uint32 i = 0; i < nd; i++)
			total_bytes += all[i].len;
		/* check-memory: allow distinct dictionary strings bounded by tracked compaction context */
		arena = MemoryContextAllocHuge(CurrentMemoryContext, Max(total_bytes, 1));
		enc = palloc0(sizeof(SiftDictEnc));
		enc->n = nd;
		enc->p = palloc(nd * sizeof(char *));
		enc->len = palloc(nd * sizeof(uint32));
		for (uint32 i = 0; i < nd; i++)
		{
			if (all[i].len > 0)
				memcpy(arena + off, all[i].p, all[i].len);
			enc->p[i] = arena + off;
			enc->len[i] = all[i].len;
			off += all[i].len;
		}
	}
	dp->dicts[c] = enc;
	for (int p = 0; p < hx->ngens; p++)
	{
		const SiftPartDict *d = in_dicts[p];
		uint32	   *map;
		bool		ident = true;
		uint32		j = 0;

		if (d == NULL || !part_has_pass[p])
			continue;
		map = palloc(Max(d->n, 1) * sizeof(uint32));
		for (uint32 i = 0; i < d->n; i++)
		{
			HybStrRef	key = {d->bytes + d->off[i], d->off[i + 1] - d->off[i]};

			while (j < nd && str_ref_cmp(&all[j], &key) < 0)
				j++;
			if (j == nd || str_ref_cmp(&all[j], &key) != 0)
				SIFT_SEG_CORRUPT(hx->rel, hx->in[p].part->hdr.part_gen, "The strings of a dictionary are not in ascending order.");
			map[i] = j;
			if (j++ != i)
				ident = false;
		}
		dp->code_map[p * dp->ncols + c] = map;
		dp->map_n[p * dp->ncols + c] = d->n;
		dp->map_identity[p * dp->ncols + c] = ident;
		if (!ident)
			dp->col_remap_needed[c] = true;
	}
	pfree(all);
	pfree(in_dicts);
	return true;
}

/* The code of the union dictionary of code of part p's dictionary of column c */
uint32
sift_hybrid_union_code(const SiftHybridCtx *hx, int p, int c, uint64 code)
{
	const SiftHybridDictPlan *dp = &hx->dp;
	int			k = p * hx->spec->ncols + c;

	SIFT_INVARIANT(c >= 0 && c < hx->spec->ncols, "column %d of a hybrid compaction is past its %d columns", c, hx->spec->ncols);
	if (code >= dp->map_n[k])
		SIFT_SEG_CORRUPT(hx->rel, hx->in[p].part->hdr.part_gen, "A dictionary code %llu is past the %u strings of its dictionary.", (unsigned long long) code, dp->map_n[k]);
	return dp->code_map[k][code];
}

bool
sift_hybrid_granule_codec_bad(Relation rel, const SiftPart *part, const SiftGranuleDesc *gd, const uint8 *codec_diff, int ncols)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	uint32		nchunks = (uint32) ncols + 1,
				hdrlen = offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef);
	SiftGranuleHeader *h;
	bool		bad = false;

	if (gs == NULL || hdrlen > gd->data_len)
		return true;
	h = palloc(hdrlen);
	sift_part_read_bytes(rel, part, gs->off + gd->data_off, hdrlen, h);
	for (int c = 0; c < ncols && !bad; c++)
	{
		uint16		enc = h->chunks[c + 1].enc,
					base = enc & SIFT_ENC_MASK;
		uint8		diff = codec_diff[c];

		if ((diff & 1) && (enc & SIFT_ENC_PART_DICT) && (base == SIFT_CENC_STR_BLOCK || base == SIFT_CENC_STR_FSST))
			bad = true;
		else if ((diff & 2) && (enc & SIFT_ENC_PART_DICT) && base == SIFT_CENC_DICT_CODE)
			bad = true;
		else if ((diff & 4) && h->chunks[c + 1].nnonnull > 0)
			bad = true;
	}
	pfree(h);
	return bad;
}

static bool
cubes_read_codes(const SiftPreaggCubeDesc *cubes, const SiftPreaggSketchSpec sketches[][SIFT_PREAGG_MAX_SKETCHES], int ncubes, int c)
{
	for (int k = 0; k < ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &cubes[k];

		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) && cd->enum_leaf == c)
			return true;
		for (int d = 0; d < cd->ndims; d++)
			if (cd->dim_leaf[d] == c && cd->dim_kind[d] != SIFT_PDIM_NULLFLAG)
				return true;
		for (int d = 0; d < cd->ndistinct; d++)
			if (cd->dist_leaf[d] == c)
				return true;
		for (int s = 0; s < cd->nsketches; s++)
			if (sketches[k][s].kind == SIFT_PSK_HLL_BYTES && sketches[k][s].leaf == c)
				return true;
	}
	return false;
}

static bool
preagg_reads_codes(const SiftHybridCtx *hx, int c)
{
	const SiftPreaggPart *derived = hx->derived_cubes;

	return (hx->has_preagg && cubes_read_codes(hx->pa_plan.cube, hx->pa_plan.sketches, hx->pa_plan.ncubes, c)) ||
		(derived != NULL && cubes_read_codes(derived->cube, derived->sketches, derived->hdr.ncubes, c));
}

bool
sift_hybrid_build_dict_plan(SiftHybridCtx *hx, const SiftHybEpochs *he, bool dom_has_pass, const bool *part_has_pass)
{
	SiftHybridDictPlan *dp = &hx->dp;
	int			nc = hx->spec->ncols;
	int			dom = dp->dominant;
	uint64		total_rows = 0;

	bool		any_part_has_pass = dom_has_pass;

	dp->dicts = palloc0(Max(nc, 1) * sizeof(SiftDictEnc *));
	dp->code_map = palloc0(Max(hx->ngens * nc, 1) * sizeof(uint32 *));
	dp->map_n = palloc0(Max(hx->ngens * nc, 1) * sizeof(uint32));
	dp->map_identity = palloc0(Max(hx->ngens * nc, 1) * sizeof(bool));
	dp->col_remap_needed = palloc0(Max(nc, 1) * sizeof(bool));
	dp->fsst_raw = palloc0(Max(nc, 1) * sizeof(void *));
	dp->fsst_rawlen = palloc0(Max(nc, 1) * sizeof(uint32));
	dp->is_zstd = palloc0(Max(nc, 1) * sizeof(bool));
	for (int p = 0; p < hx->ngens; p++)
	{
		total_rows += hx->in[p].d.nrows;
		any_part_has_pass |= part_has_pass[p];
	}
	for (int c = 0; c < nc; c++)
	{
		bool		need_codes,
					need_pass_dict;
		bool		dom_has_str;

		if (hx->spec->kinds[c] != SIFT_CELL_STR)
			continue;
		need_pass_dict = need_codes = preagg_reads_codes(hx, c);
		dom_has_str = sift_part_dict_load(hx->rel, hx->in[dom].part, c, SIFT_DICT_KIND_STR) != NULL;
		/* Never emit a STR dict when dominant uses FSST/ZSTD/raw with pass-through granules */
		if (!dom_has_str && any_part_has_pass)
		{
			if (need_pass_dict)
				return false;
			continue;
		}
		for (int p = 0; p < hx->ngens && !need_pass_dict; p++)
			if (part_has_pass[p] && sift_part_dict_load(hx->rel, hx->in[p].part, c, SIFT_DICT_KIND_STR) != NULL)
				need_pass_dict = true;
		if (!build_dict_for_col(hx, c, he, total_rows, need_pass_dict, need_codes, part_has_pass))
			return false;
	}
	for (int k = 0; hx->has_preagg && k < hx->pa_plan.ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &hx->pa_plan.cube[k];

		if ((cd->flags & SIFT_PCUBE_ELEM_ENUM) &&
			(dp->dicts[cd->enum_leaf] == NULL || dp->dicts[cd->enum_leaf]->n > SIFT_PAG_ENUM_SLOTS))
			return false;
	}
	if (hx->in[dom].d.nrows * 4 >= total_rows || hx->in[dom].d.nrows >= 500000 || any_part_has_pass)
	{
		const SiftPartDicts *ds = sift_part_codec_dicts(hx->rel, hx->in[dom].part);

		if (ds != NULL)
		{
			SiftPartCodecs *pc = palloc0(sizeof(SiftPartCodecs));

			pc->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid codecs");
			pc->ncols = nc;
			pc->fsst = palloc0(Max(nc, 1) * sizeof(SiftFsst *));
			pc->cdict = palloc0(Max(nc, 1) * sizeof(void *));
			pc->raw = palloc0(Max(nc, 1) * sizeof(uint8 *));
			pc->rawlen = palloc0(Max(nc, 1) * sizeof(uint32));
			for (int i = 0; i < ds->n; i++)
			{
				const SiftDictsEntry *e = &ds->dir[i];
				int			col = e->col;

				if (col < 0 || col >= nc)
					SIFT_SEG_CORRUPT(hx->rel, hx->in[dom].part->hdr.part_gen, "A dictionary names column %d of %d.", col, nc);
				if (dp->dicts[col] != NULL || (ds->d[i].kind != SIFT_DICT_KIND_FSST && ds->d[i].kind != SIFT_DICT_KIND_ZSTD))
					continue;
				dp->fsst_raw[col] = palloc(Max(e->len, 1));
				sift_part_read_section_bytes(hx->rel, hx->in[dom].part, sift_part_section(hx->in[dom].part, SEC_DICTS),
											 e->off, e->len, (void *) dp->fsst_raw[col]);
				dp->fsst_rawlen[col] = (uint32) e->len;
				dp->is_zstd[col] = ds->d[i].kind == SIFT_DICT_KIND_ZSTD;
				if (ds->d[i].kind == SIFT_DICT_KIND_FSST && ds->d[i].fsst != NULL)
				{
					pc->fsst[col] = memcpy(palloc(sizeof(SiftFsst)), ds->d[i].fsst, sizeof(SiftFsst));
					pc->raw[col] = (uint8 *) dp->fsst_raw[col];
					pc->rawlen[col] = (uint32) e->len;
					pc->nentries++;
				}
				else if (ds->d[i].kind == SIFT_DICT_KIND_ZSTD && ds->d[i].bytes != NULL)
				{
					pc->cdict[col] = sift_colz_zstd_create_cdict(ds->d[i].bytes, (Size) e->len);
					if (pc->cdict[col] != NULL)
					{
						HybCdictCb *cb = MemoryContextAlloc(pc->cx, sizeof(HybCdictCb));

						cb->cb = (MemoryContextCallback) {.func = hyb_cdict_free,.arg = cb};
						cb->cdict = pc->cdict[col];
						MemoryContextRegisterResetCallback(pc->cx, &cb->cb);
						pc->raw[col] = (uint8 *) dp->fsst_raw[col];
						pc->rawlen[col] = (uint32) e->len;
						pc->nentries++;
					}
				}
			}
			dp->codecs = pc;
		}
	}
	return true;
}

/* A chunk of a remapped granule: the bytes it keeps (the whole chunk, or the exceptions before its codes), then its codes encoded anew (codes.data NULL: none) */
typedef struct RemapBody
{
	const char *head;
	uint64		head_len;
	StringInfoData codes;
} RemapBody;

/* The directory entry of the granule laid from the chunks, and its record into *rec_out when that is not NULL */
static SiftGranuleDesc
remap_layout(const SiftGranuleDesc *gd, uint32 nrows, RemapBody *bodies, SiftChunkRef *refs, int nchunks, uint32 *tid_end_out, char **rec_out)
{
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef);
	SiftGranuleHeader *h = palloc0(hdrlen);
	SiftGranuleDesc new_gd = *gd;
	uint64		pos = hdrlen;

	for (int k = 0; k < nchunks; k++)
	{
		uint64		len = bodies[k].head_len + (bodies[k].codes.data != NULL ? bodies[k].codes.len : 0);

		refs[k].off = sift_granule_chunk_off(pos, len);
		refs[k].len = (uint32) len;
		pos = TYPEALIGN(8, pos + len);
		h->chunks[k] = refs[k];
	}
	h->magic = SIFT_GRANULE_MAGIC;
	h->nrows = nrows;
	h->nchunks = nchunks;
	new_gd.data_len = sift_granule_chunk_off(pos, 0);
	new_gd.crc32c = sift_crc32c(h, hdrlen);
	if (tid_end_out != NULL)
		*tid_end_out = sift_granule_tid_end((const char *) h);
	if (rec_out != NULL)
	{
		SiftPartBuf rec = {0};

		sift_part_buf_reserve(&rec, pos);
		sift_part_buf_append(&rec, h, hdrlen);
		for (int k = 0; k < nchunks; k++)
		{
			sift_part_buf_append(&rec, bodies[k].head, bodies[k].head_len);
			if (bodies[k].codes.data != NULL)
				sift_part_buf_append(&rec, bodies[k].codes.data, bodies[k].codes.len);
			sift_part_buf_pad8(&rec);
		}
		Assert(rec.len == pos);
		*rec_out = rec.data;
	}
	pfree(h);
	return new_gd;
}

bool
sift_hybrid_remap_pass_granule(const SiftHybridCtx *hx, int p, uint32 g, SiftGranuleDesc *gd_out,
							   uint32 *tid_end_out, char **rec_out, SiftCompactResult *res)
{
	const SiftHybridIn *in = &hx->in[p];
	const SiftGranuleDesc *gd = &in->dir[g];
	const SiftHybridDictPlan *dp = &hx->dp;
	int			nc = hx->spec->ncols;
	int			nchunks = nc + 1;
	bool		any_col_remap = false;
	bool	   *want = NULL;
	char	   *raw_rec;
	SiftGranuleView v;
	bool		need_chunk_remap = false;
	RemapBody  *bodies;
	SiftChunkRef *refs;
	SiftChunk  *opened;
	SiftGranuleDesc new_gd;

	for (int c = 0; c < nc; c++)
		if (dp->code_map[p * nc + c] != NULL && !dp->map_identity[p * nc + c])
			any_col_remap = true;
	if (!any_col_remap)
		return false;
	if (rec_out == NULL)
	{
		want = palloc0(Max(nc, 1) * sizeof(bool));
		for (int c = 0; c < nc; c++)
			if (dp->code_map[p * nc + c] != NULL && !dp->map_identity[p * nc + c])
				want[c] = true;
	}
	/* check-memory: allow one granule of an input part being remapped */
	raw_rec = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
	sift_part_read_granule_into(hx->rel, in->part, g, want, gd, raw_rec);
	if (want != NULL)
		pfree(want);
	v = sift_granule_open_part(hx->rel, in->part, raw_rec, gd->data_len, gd);
	for (int c = 0; c < nc; c++)
	{
		const SiftChunkRef *cr = &v.hdr->chunks[c + 1];

		if (dp->code_map[p * nc + c] != NULL && !dp->map_identity[p * nc + c] &&
			(cr->enc & SIFT_ENC_MASK) == SIFT_CENC_DICT_CODE && (cr->enc & SIFT_ENC_PART_DICT) && cr->nnonnull > 0)
		{
			need_chunk_remap = true;
			break;
		}
	}
	if (!need_chunk_remap)
	{
		pfree(raw_rec);
		return false;
	}
	bodies = palloc0(nchunks * sizeof(RemapBody));
	refs = palloc(nchunks * sizeof(SiftChunkRef));
	opened = palloc0(nchunks * sizeof(SiftChunk));
	for (int k = 0; k < nchunks; k++)
	{
		int			col = k - 1;
		const SiftChunkRef *cr = &v.hdr->chunks[k];

		refs[k] = *cr;
		if (col >= 0 && dp->code_map[p * nc + col] != NULL && !dp->map_identity[p * nc + col] &&
			(cr->enc & SIFT_ENC_MASK) == SIFT_CENC_DICT_CODE && (cr->enc & SIFT_ENC_PART_DICT) && cr->nnonnull > 0)
		{
			SiftChunk  *ch = &opened[k];
			int64	   *codes;
			SiftChunkOpts opt = {.tier = SIFT_TIER_COLD_L2,.alg = hx->spec->compress_alg};

			sift_chunk_open(&v, k, ch);
			codes = palloc(ch->nnonnull * sizeof(int64));
			sift_cc_blob_ints(ch->body, ch->body_len, ch->nnonnull, 0, ch->nnonnull, codes);
			for (int r = 0; r < ch->nnonnull; r++)
				codes[r] = sift_hybrid_union_code(hx, p, col, (uint64) codes[r]);
			bodies[k].head = ch->raw;
			bodies[k].head_len = (uint64) (ch->body - ch->raw);
			initStringInfo(&bodies[k].codes);
			sift_put_cc_ints(&bodies[k].codes, codes, ch->nnonnull, &opt);
			pfree(codes);
			refs[k].flags &= ~SIFT_CHUNK_COMPRESSED;
			if (res != NULL)
			{
				res->dict_cols_remapped++;
				res->dict_codes_remapped += ch->nnonnull;
			}
		}
		else
		{
			bodies[k].head = raw_rec + cr->off;
			bodies[k].head_len = cr->len;
		}
	}
	new_gd = remap_layout(gd, v.hdr->nrows, bodies, refs, nchunks, tid_end_out, rec_out);
	for (int k = 0; k < nchunks; k++)
	{
		if (opened[k].idx != 0 || opened[k].owned != 0)
			sift_chunk_close(&opened[k]);
		if (bodies[k].codes.data != NULL)
			pfree(bodies[k].codes.data);
	}
	pfree(bodies);
	pfree(refs);
	pfree(opened);
	pfree(raw_rec);
	if (gd_out != NULL)
		*gd_out = new_gd;
	return true;
}
