/*
 * col/f2/compact/hybrid_splice.c - metadata section splicing (SEC_DICTS, single-pass
 * SEC_TID_HASH, SEC_PREAGG, SEC_KEY_MARKS, SEC_COL_STATS, SEC_SKIP_INDEX) for hybrid compaction.
 * check-memory: allow-allocs bounded to tracked compaction memory context
 */
#include "core/host.h"

#include "col/fsst.h"
#include "col/f2/aux_budget.h"
#include "col/f2/compact/hybrid.h"
#include "col/f2/marks.h"
#include "col/f2/preagg/v2_soa.h"
#include "col/f2/stats.h"
#include "col/f2/mstats.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "col/skip/int.h"
#include "core/page_io.h"

SiftPartBuf
sift_dicts_section(const SiftDictEnc *const *dicts, int nc, int compress_alg, const SiftHybridDictPlan *codecs)
{
	SiftPartBuf sec = {0};
	int			nd = 0;
	SiftDictsEntry *ent;
	uint32		hdr[2];
	SiftCcPolicy pol;
	int			k = 0;

	for (int c = 0; c < nc; c++)
		nd += dicts[c] != NULL || (codecs != NULL && codecs->fsst_raw[c] != NULL);
	if (nd == 0)
		return sec;
	sift_cc_policy_tier(&pol, SIFT_TIER_COLD_L2, compress_alg);
	ent = palloc0(nd * sizeof(SiftDictsEntry));
	hdr[0] = (uint32) nd;
	hdr[1] = 0;
	sift_part_buf_append(&sec, hdr, 8);
	sift_part_buf_zero(&sec, (uint64) nd * sizeof(SiftDictsEntry));
	for (int c = 0; c < nc; c++)
	{
		if (dicts[c] != NULL)
			ent[k++] = sift_part_put_str_dict(&sec, c, dicts[c], &pol);
		else if ((codecs != NULL && codecs->fsst_raw[c] != NULL))
		{
			SiftDictKind kind = codecs->is_zstd[c] ? SIFT_DICT_KIND_ZSTD : SIFT_DICT_KIND_FSST;
			uint32		nsym = kind == SIFT_DICT_KIND_ZSTD ? codecs->fsst_rawlen[c] : (codecs->codecs && codecs->codecs->fsst[c] ? codecs->codecs->fsst[c]->nsym : 0);

			ent[k++] = (SiftDictsEntry) {.col = c,.nchunks = SIFT_DICT_PACK_NC(kind, 0),.n = nsym,.off = sec.len,.len = codecs->fsst_rawlen[c]};
			sift_part_buf_append(&sec, codecs->fsst_raw[c], codecs->fsst_rawlen[c]);
			sift_part_buf_pad8(&sec);
		}
	}
	memcpy(sec.data + 8, ent, (Size) nd * sizeof(SiftDictsEntry));
	pfree(ent);
	return sec;
}

SiftPartBuf
sift_hybrid_build_dicts_section(const SiftHybridCtx *hx)
{
	return sift_dicts_section((const SiftDictEnc *const *) hx->dp.dicts, hx->spec->ncols, hx->spec->compress_alg, &hx->dp);
}

char *
sift_hybrid_tid_hash_single_pass(const SiftHybridCtx *hx, const SiftHybridOutGran *grans,
								 const SiftGranuleDesc *dir, uint32 ng, uint64 nrows, uint64 *len)
{
	SiftTidHashBuild b;

	sift_tid_hash_build_begin(&b, nrows, ng, len);
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];
		uint64	   *tids = og->tids != NULL ? og->tids : sift_part_read_tids(hx->rel, hx->in[og->src_part].part, hx->in[og->src_part].dir, og->src_g);

		sift_tid_hash_build_add(&b, tids, dir[g].nrows);
		if (og->tids == NULL)
			pfree(tids);
	}
	return sift_tid_hash_build_end(&b, dir, ng);
}

static int
u32_cmp_asc(const void *a, const void *b)
{
	uint32		x = *(const uint32 *) a,
				y = *(const uint32 *) b;

	return (x > y) - (x < y);
}

static void
sort_u32_codes(uint32 *vals, uint32 cnt)
{
	if (cnt > 1)
		qsort(vals, cnt, sizeof(uint32), u32_cmp_asc);
}

void
sift_hybrid_splice_cells(const SiftHybridCtx *hx, const SiftHybridCellSource *src, const SiftPreaggCubeDesc *cubes, int k,
						 SiftPartBuf *cells, SiftPartBuf *dist)
{
	const SiftPreaggCubeDesc *cd = &cubes[k];
	const uint64 gen = src->part >= 0 ? hx->in[src->part].d.part_gen : 0;
	const char *sec = src->sec;
	uint64		slen = src->len;
	const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
	const SiftPreaggWireLayout layout = sift_preagg_wire_layout_buf(sec, slen);
	const uint32 size = sift_pag_cell_size(cd);
	const SiftHybridDictPlan *dp = &hx->dp;
	const uint64 cbase = cells->len;
	int			nc = hx->spec->ncols;
	uint32		ncells = 0;

	if (layout == SIFT_PAG_WIRE_INVALID || !sift_preagg_sec_gran_cells(sec, slen, layout, cubes, k, src->granule, cells, &ncells))
		SIFT_SEG_CORRUPT(hx->rel, gen, "the cells of a granule");
	for (uint32 ci = 0; ci < ncells; ci++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (cells->data + cbase + (uint64) ci * size);
		SiftPreaggDistRef *ref;
		if (!sift_preagg_copy_sketches(cd, grp, sec, slen, dist))
			SIFT_SEG_CORRUPT(hx->rel, gen, "a sketch of a preagg cell");
		for (int d = 0; d < cd->ndims; d++)
			if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && !(grp->dim_null_mask & (1U << d)))
			{
				int			lc = cd->dim_leaf[d];
				const uint32 *map = src->part >= 0 && lc < nc ? dp->code_map[src->part * nc + lc] : NULL;

				if (lc >= SIFT_DERIVED_LEAF_BASE)
				{
					int			i = lc - SIFT_DERIVED_LEAF_BASE;

					if ((uint64) grp->keys[d] >= src->derived_count[i])
						SIFT_SEG_CORRUPT(hx->rel, gen, "A derived list cell names a missing dictionary entry.");
					grp->keys[d] = src->derived_codes[i][grp->keys[d]];
				}
				else if (map != NULL && !dp->map_identity[src->part * nc + lc])
					grp->keys[d] = sift_hybrid_union_code(hx, src->part, lc, (uint64) grp->keys[d]);
			}
		{
			uint32		nd = sift_pag_cell_ndist(cd);

			ref = (SiftPreaggDistRef *) ((char *) grp + size - nd * sizeof(SiftPreaggDistRef));
			for (uint32 d = 0; d < nd; d++)
			{
				uint32		off = ref[d].off;
				int			di = cd->bin_meas != 0 ? (int) (d / (SIFT_PAG_NBINS + 1)) : (int) d;
				int			lc = cd->dist_leaf[di];
				const uint32 *map = src->part >= 0 && lc < nc ? dp->code_map[src->part * nc + lc] : NULL;
				bool		remap = map != NULL && !dp->map_identity[src->part * nc + lc];

				if (ref[d].mode == SIFT_PDIST_INLINE_U32)
				{
					if (remap)
						ref[d].off = sift_hybrid_union_code(hx, src->part, lc, ref[d].off);
					continue;
				}
				if (ref[d].len == 0)
					continue;
				if (hdr->dist_off == 0 || hdr->dist_off > slen || !sift_range_within(off, ref[d].len, slen - hdr->dist_off) ||
					((ref[d].mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_U32_LIST && ref[d].len % sizeof(uint32) != 0))
					SIFT_SEG_CORRUPT(hx->rel, gen, "a set of distinct values");
				if (!remap || (ref[d].mode != SIFT_PDIST_U32_LIST && ref[d].mode != SIFT_PDIST_DICT_BM))
				{
					ref[d].off = (uint32) dist->len;
					sift_part_buf_append(dist, sec + hdr->dist_off + off, ref[d].len);
				}
				else if (ref[d].mode == SIFT_PDIST_U32_LIST)
				{
					uint32		cnt = ref[d].len / sizeof(uint32);
					uint32	   *vals = palloc(Max(cnt, 1) * sizeof(uint32));

					memcpy(vals, sec + hdr->dist_off + off, ref[d].len);
					for (uint32 v = 0; v < cnt; v++)
						vals[v] = sift_hybrid_union_code(hx, src->part, lc, vals[v]);
					sort_u32_codes(vals, cnt);
					ref[d].off = (uint32) dist->len;
					sift_part_buf_append(dist, vals, ref[d].len);
					pfree(vals);
				}
				else
				{
					const uint8 *bm = (const uint8 *) (sec + hdr->dist_off + off);
					uint32		max_code = 0,
								cnt = 0;
					uint32	   *codes = palloc((Size) ref[d].len * 8 * sizeof(uint32));

					for (uint32 b = 0; b < ref[d].len; b++)
						for (uint32 bits = bm[b]; bits != 0; bits &= bits - 1)
						{
							uint32		nc_val = sift_hybrid_union_code(hx, src->part, lc, b * 8 + __builtin_ctz(bits));

							codes[cnt++] = nc_val;
							max_code = Max(max_code, nc_val);
						}
					if (cnt <= SIFT_PAG_DIST_LIST_MAX)
					{
						sort_u32_codes(codes, cnt);
						ref[d].mode = SIFT_PDIST_U32_LIST;
						ref[d].len = (uint16) (cnt * sizeof(uint32));
						ref[d].off = (uint32) dist->len;
						sift_part_buf_append(dist, codes, ref[d].len);
					}
					else if (max_code < SIFT_PAG_DIST_BM_BITS)
					{
						uint16		nbytes = (uint16) (max_code / 8 + 1);
						uint8	   *nbm = palloc0(nbytes);

						for (uint32 v = 0; v < cnt; v++)
							nbm[codes[v] >> 3] |= 1U << (codes[v] & 7);
						ref[d].mode = SIFT_PDIST_DICT_BM;
						ref[d].len = nbytes;
						ref[d].off = (uint32) dist->len;
						sift_part_buf_append(dist, nbm, nbytes);
						pfree(nbm);
					}
					else
					{
						ref[d].mode = SIFT_PDIST_OVERFLOW;
						ref[d].len = 0;
						ref[d].off = 0;
						grp->flags |= SIFT_PGRP_DIST_OVERFLOW;
					}
					pfree(codes);
				}
			}
		}
	}
}

/* The cells of cube k of a re-encoded granule, from its one-granule section, appended with their sets */
static void
splice_rew_preagg_gran(const SiftHybridOutGran *og, int k, SiftPartBuf *cells, SiftPartBuf *dist)
{
	const char *sec = og->rew_pa_sec;
	const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
	const SiftPreaggCubeDesc *cubes = (const SiftPreaggCubeDesc *) (sec + hdr->cubes_off);
	const SiftPreaggCubeDesc *cd = &cubes[k];
	const uint32 csize = sift_pag_cell_size(cd);
	const uint32 nd = sift_pag_cell_ndist(cd);
	const uint64 cbase = cells->len;
	const SiftPreaggWireLayout layout = sift_preagg_wire_layout_buf(sec, og->rew_pa_len);
	uint32		ncells = 0;
	bool		ok = sift_preagg_sec_gran_cells(sec, og->rew_pa_len, layout, cubes, k, 0, cells, &ncells);

	SIFT_INVARIANT(ok, "the rebuilt preagg section holds valid compact cells");
	for (uint32 i = 0; i < ncells; i++)
	{
		SiftPreaggGroupHdr *grp = (SiftPreaggGroupHdr *) (cells->data + cbase + (uint64) i * csize);
		SiftPreaggDistRef *ref;
		bool		copied;

		copied = sift_preagg_copy_sketches(cd, grp, sec, og->rew_pa_len, dist);
		SIFT_INVARIANT(copied, "the rebuilt preagg section holds its sketches");
		ref = (SiftPreaggDistRef *) sift_pag_dist(cd, grp, 0);
		for (uint32 d = 0; d < nd; d++)
		{
			uint32		off = ref[d].off;

			if (ref[d].len == 0)
				continue;
			ref[d].off = (uint32) dist->len;
			sift_part_buf_append(dist, sec + hdr->dist_off + off, ref[d].len);
		}
	}
}

/*
 * The pre-aggregates of the output part: the cells of each granule passed through or re-encoded, under the budget and the offsets of sift_preagg_v2_join. A cube a granule does not
 * fit marks the granule SIFT_GDESC_PREAGG_SKIP. Budget cubes in plan order so optional cubes in earlier granules cannot displace a higher-priority cube in later granules.
 */
void *
sift_hybrid_splice_preagg(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, SiftGranuleDesc *dir, uint64 *len)
{
	int			ncubes = hx->pa_plan.ncubes;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}},
				dist = {0};
	uint32	   *first[SIFT_PREAGG_MAX_CUBES] = {0};
	uint32		flags = 0;
	SiftPreaggBudget budget = {.slack = hx->slack};
	void	   *out;

	for (int k = 0; k < ncubes; k++)
	{
		cube[k] = hx->pa_plan.cube[k];
		first[k] = palloc0(((Size) ng + 1) * sizeof(uint32));
		flags |= (cube[k].ndims > 1 ? SIFT_PAG_HAS_MULTIKEY : 0) | (cube[k].ndistinct > 0 ? SIFT_PAG_HAS_DISTINCT : 0);
		for (int m = 0; m < cube[k].nmeasures; m++)
			flags |= cube[k].meas_kind[m] >= SIFT_PMEAS_F4 ? SIFT_PAG_HAS_FLOAT : 0;
	}
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];
		const SiftPreaggSecHdr *rh = (const SiftPreaggSecHdr *) og->rew_pa_sec;

		sift_preagg_budget_add_granule(&budget, dir[g].data_len, dir[g].nrows, hx->pa_plan.ncols);
		flags |= og->is_pass ? hx->in[og->src_part].pp->hdr.flags : rh != NULL ? rh->flags : 0;
	}
	for (int k = 0; k < ncubes; k++)
	{
		const uint32 csize = sift_pag_cell_size(&cube[k]);
		const bool	elements = (cube[k].flags & SIFT_PCUBE_ELEMENTS) != 0;
		const bool	explicit_cube = (hx->pa_plan.exempt >> k) & 1;

		for (uint32 g = 0; g < ng; g++)
		{
			const SiftHybridOutGran *og = &grans[g];
			const SiftPreaggSecHdr *rh = (const SiftPreaggSecHdr *) og->rew_pa_sec;
			const SiftPreaggCubeDesc *rcd = rh != NULL ? (const SiftPreaggCubeDesc *) ((const char *) rh + rh->cubes_off) : NULL;
			const bool	budgeted = !(og->is_pass && og->src_part == hx->dp.dominant);
			const uint64 at = cells[k].len,
						dat = dist.len;
			uint64		bytes;

			first[k][g] = (uint32) (at / csize);
			if (og->is_pass)
			{
				const SiftHybridIn *in = &hx->in[og->src_part];
				const SiftHybridCellSource src = {.sec = in->pa_blob,.len = in->pa_len,.part = og->src_part,.granule = og->src_g};

				cube[k].flags |= in->pp->cube[k].flags;
				sift_hybrid_splice_cells(hx, &src, in->pp->cube, k, &cells[k], &dist);
			}
			else if (rcd != NULL)
			{
				cube[k].flags |= rcd[k].flags;
				splice_rew_preagg_gran(og, k, &cells[k], &dist);
			}
			bytes = cells[k].len - at + dist.len - dat;
			if (bytes == 0)
				continue;
			if (!sift_preagg_v2_cells_fit(ncubes, cube, ng, cells, &dist, cells[k].len / csize) ||
				(budgeted && !(explicit_cube
							   ? sift_preagg_v2_exempt_fits(&budget, bytes)
							   : sift_preagg_v2_fits(&budget, elements, bytes))))
			{
				cells[k].len = at;
				dist.len = dat;
				dir[g].flags |= SIFT_GDESC_PREAGG_SKIP;
			}
			else
				sift_preagg_budget_use(&budget, explicit_cube, elements, bytes);
		}
		first[k][ng] = (uint32) (cells[k].len / csize);
	}
	out = sift_preagg_v2_assemble(ncubes, cube, hx->pa_plan.sketches, ng, flags, first, cells, &dist, len);
	for (int k = 0; k < ncubes; k++)
	{
		sift_part_buf_free(&cells[k]);
		pfree(first[k]);
	}
	sift_part_buf_free(&dist);
	return out;
}

void *
sift_hybrid_splice_marks(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len)
{
	uint8		kb = hx->km_spec.key_bytes;
	SiftKeyMarksHdr h = {.magic = SIFT_KEY_MARKS_MAGIC,.version = SIFT_KEY_MARKS_VERSION,.nkey_cols = hx->km_spec.ncols,
		.key_bytes = kb,.ngranules = ng,.flags = SIFT_KEY_MARKS_HAS_HI | SIFT_KEY_MARKS_EXACT};
	uint64		total = sizeof(h) + (uint64) ng * kb * 2;
	uint8	   *out;

	if (ng < 2)
		return NULL;
	for (uint32 g = 0; g < ng; g++)
		if (grans[g].km_broken)
			return NULL;
	out = palloc(total);
	for (uint32 g = 0; g < ng; g++)
	{
		if (grans[g].is_pass ? !hx->in[grans[g].src_part].km.exact : grans[g].key_cut)
			h.flags &= ~SIFT_KEY_MARKS_EXACT;
		memcpy(out + sizeof(h) + (Size) g * kb * 2, grans[g].key_lo, kb);
		memcpy(out + sizeof(h) + (Size) g * kb * 2 + kb, grans[g].key_hi, kb);
	}
	memcpy(out, &h, sizeof(h));
	*len = total;
	return sift_key_marks_sound(out, total, &hx->km_spec, ng);
}

typedef struct HybEncBytes
{
	uint16		enc;
	uint64		bytes;
} HybEncBytes;

static uint8
hyb_codec_class(uint16 enc)
{
	switch (enc & SIFT_ENC_MASK)
	{
		case SIFT_CENC_INT_CONST:
		case SIFT_CENC_ALL_NULL:
			return 0;
		case SIFT_CENC_INT_FOR:
		case SIFT_CENC_INT_DELTA:
			return 1;
		case SIFT_CENC_BOOL_BITS:
		case SIFT_CENC_RLE:
			return 2;
		case SIFT_CENC_STR_INLINE:
		case SIFT_CENC_STR_VIEW:
			return 3;
		default:
			return 4;
	}
}

static void
hyb_enc_add(HybEncBytes *tab, int *nenc, uint16 enc, uint64 bytes)
{
	int			lightest = 0;

	if (bytes == 0)
		return;
	for (int i = 0; i < *nenc; i++)
	{
		if (tab[i].enc == enc)
		{
			tab[i].bytes += bytes;
			return;
		}
		if (tab[i].bytes < tab[lightest].bytes)
			lightest = i;
	}
	if (*nenc < 16)
		tab[(*nenc)++] = (HybEncBytes) {enc, bytes};
	else
		tab[lightest] = (HybEncBytes) {enc, tab[lightest].bytes + bytes};
}

static uint16
hyb_enc_best(const HybEncBytes *tab, int nenc)
{
	int			best = 0;

	for (int i = 1; i < nenc; i++)
		if (tab[i].bytes > tab[best].bytes)
			best = i;
	return nenc > 0 ? tab[best].enc : 0;
}

void *
sift_hybrid_splice_col_stats(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len)
{
	uint16		nc = (uint16) hx->spec->ncols;
	uint64		size = sift_col_stats_size(nc, true);
	uint8	   *out = palloc0(size);
	SiftColStatsHdr hdr = {.magic = SIFT_COL_STATS_MAGIC,.version = SIFT_COL_STATS_VERSION,.ncols = nc,.ngranules = ng,.flags = SIFT_COLSTATS_HAS_NULLS};
	uint64	   *nulls = palloc0(Max(nc, 1) * sizeof(uint64));
	uint64	   *bytes = palloc0(Max(nc, 1) * sizeof(uint64));
	uint32	   *ndv = palloc0(Max(nc, 1) * sizeof(uint32));
	SiftMStatsNdv *mndv = palloc0(Max(nc, 1) * sizeof(SiftMStatsNdv));
	bool	   *has_mndv = palloc0(Max(nc, 1) * sizeof(bool));
	uint32	   *chunks = palloc0((Size) Max(nc, 1) * 5 * sizeof(uint32));
	HybEncBytes *enc = palloc0((Size) Max(nc, 1) * 16 * sizeof(HybEncBytes));
	int		   *nenc = palloc0(Max(nc, 1) * sizeof(int));
	uint32	   *pass_g = palloc0((Size) Max(hx->ngens, 1) * sizeof(uint32));
	uint64		total_rows = 0;

	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];

		total_rows += og->gd.nrows;
		if (og->is_pass)
		{
			const SiftHybridIn *in = &hx->in[og->src_part];

			pass_g[og->src_part]++;
			for (int c = 0; c < nc; c++)
				nulls[c] += in->zones[(Size) c * in->ngranules + og->src_g].nnull;
		}
		else
		{
			const SiftGranuleHeader *gh = (const SiftGranuleHeader *) og->rec;

			for (int c = 0; c < nc; c++)
			{
				const SiftChunkRef *ref = &gh->chunks[c + 1];

				nulls[c] += og->zones[c].nnull;
				bytes[c] += ref->len;
				chunks[(Size) c * 5 + hyb_codec_class(ref->enc)]++;
				hyb_enc_add(&enc[(Size) c * 16], &nenc[c], ref->enc & SIFT_ENC_MASK, ref->len);
			}
		}
	}
	for (int p = 0; p < hx->ngens; p++)
	{
		const SiftHybridIn *in = &hx->in[p];
		SiftColStats cs;

		if (pass_g[p] == 0 || in->cs_blob == NULL || in->ngranules == 0 ||
			sift_col_stats_open(in->cs_blob, in->cs_len, nc, in->ngranules, &cs) != NULL)
			continue;
		for (int c = 0; c < nc; c++)
		{
			SiftPartColStat st = sift_col_stats_get(&cs, c);

			if (st.total_bytes > 0)
			{
				uint64		q = st.total_bytes / in->ngranules,
							r = st.total_bytes % in->ngranules;
				uint64		sb = Max(q * pass_g[p] + (r * pass_g[p]) / in->ngranules, UINT64CONST(1));

				bytes[c] += sb;
				hyb_enc_add(&enc[(Size) c * 16], &nenc[c], st.dominant_enc, sb);
			}
			uint64 total = 0, carry = 0;

			for (int k = 0; k < 5; k++)
				total += st.chunks[k];
			for (int k = 0; k < 5 && total > 0; k++)
			{
				uint64 scaled = (uint64) st.chunks[k] * pass_g[p];

				carry += scaled % total;
				chunks[(Size) c * 5 + k] += scaled / total + carry / total;
				carry %= total;
			}
			ndv[c] = Max(ndv[c], st.est_ndv);
		}
		if (in->ms_blob != NULL)
		{
			SiftMStats	ms;

			if (sift_mstats_open(in->ms_blob, in->ms_len, nc, in->ngranules, &ms) == NULL)
			{
				for (int c = 0; c < nc; c++)
				{
					SiftMStatsNdv s;

					if (sift_mstats_col_ndv(&ms, c, &s))
					{
						sift_mstats_ndv_merge(&mndv[c], &s);
						has_mndv[c] = true;
					}
				}
			}
		}
	}
	for (int c = 0; c < nc; c++)
		if (has_mndv[c])
		{
			uint64		est = sift_mstats_ndv_estimate(&mndv[c]);

			if (est > ndv[c])
				ndv[c] = (uint32) Min(est, PG_UINT32_MAX);
		}
	pfree(mndv);
	pfree(has_mndv);
	memcpy(out, &hdr, sizeof(hdr));
	for (int c = 0; c < nc; c++)
	{
		uint64		nonnull = total_rows > nulls[c] ? total_rows - nulls[c] : 0;
		uint32		raw_ndv = hx->dp.dicts[c] != NULL ? hx->dp.dicts[c]->n : Max(ndv[c], 1);
		SiftPartColStat st = {
			.total_bytes = bytes[c],
			.est_ndv = (uint32) Min((uint64) raw_ndv, Min(nonnull, PG_UINT32_MAX)),
			.dominant_enc = hyb_enc_best(&enc[(Size) c * 16], nenc[c]),
			.flags = (total_rows > 0 && nulls[c] == total_rows ? SIFT_COLSTAT_ALL_NULL : 0) |
			(hx->dp.dicts[c] != NULL ? SIFT_COLSTAT_NDV_EXACT : 0)
		};

		memcpy(st.chunks, &chunks[(Size) c * 5], sizeof(st.chunks));
		memcpy(out + sizeof(SiftColStatsHdr) + (Size) c * sizeof(st), &st, sizeof(st));
		memcpy(out + sizeof(SiftColStatsHdr) + (Size) nc * sizeof(st) + (Size) c * sizeof(uint64), &nulls[c], sizeof(uint64));
	}
	pfree(nulls);
	pfree(bytes);
	pfree(ndv);
	pfree(chunks);
	pfree(enc);
	pfree(nenc);
	pfree(pass_g);
	*len = size;
	return out;
}

/* The entry of a part that stands for entry dd of the dominant part: a dictionary bitset is remapped to the union dictionary, a filter tells its blocks by its bytes */
static const SiftSkipColDesc *
pass_skip_desc(const SiftHybridIn *in, const SiftSkipColDesc *dd)
{
	const SiftSkipIndexHeader *ph = (const SiftSkipIndexHeader *) in->skip_blob;
	const SiftSkipColDesc *pds;

	if (ph == NULL || in->skip_len < sizeof(*ph) || ph->magic != SIFT_SKIP_MAGIC || ph->version != SIFT_SKIP_VERSION ||
		ph->ngranules != in->ngranules || !sift_range_within(sizeof(*ph), (uint64) ph->nentries * sizeof(SiftSkipColDesc), in->skip_len))
		return NULL;
	pds = (const SiftSkipColDesc *) ((const char *) in->skip_blob + sizeof(*ph));
	for (uint32 e = 0; e < ph->nentries; e++)
		if (pds[e].col == dd->col && pds[e].kind == dd->kind &&
			(dd->kind == SIFT_SKIP_DICT_BITSET || sift_skip_param_joins(dd->kind, pds[e].param, dd->param)))
			return &pds[e];
	return NULL;
}

/* A bitset of the codes of part p's dictionary of col as nwords words of the codes of the union dictionary */
static void
remap_dict_bits(const SiftHybridCtx *hx, int p, int col, const uint8 *pay, uint32 len, uint16 nwords, SiftPartBuf *data)
{
	const SiftHybridDictPlan *dp = &hx->dp;
	const uint32 *map = dp->code_map[p * dp->ncols + col];
	const uint32 map_n = dp->map_n[p * dp->ncols + col];
	uint64		words[SIFT_SKIP_DICT_MAX / 64] = {0};

	for (uint32 w = 0; w < len / 8; w++)
	{
		uint64		bits;

		memcpy(&bits, pay + (uint64) w * 8, 8);
		for (; bits != 0; bits &= bits - 1)
		{
			uint32		code = w * 64 + (uint32) __builtin_ctzll(bits);
			uint32		to;

			if (map == NULL || code >= map_n)
				SIFT_SEG_CORRUPT(hx->rel, hx->in[p].part->hdr.part_gen, "A dictionary bitset of the skipping indexes holds a code the dictionary of the part does not.");
			to = map[code];
			words[to >> 6] |= UINT64CONST(1) << (to & 63);
		}
	}
	sift_part_buf_append(data, words, (uint64) nwords * 8);
}

/* The payload of a granule passed through in entry pd of its part, appended to data as the output part reads it; its flag */
static uint8
pass_skip_payload(const SiftHybridCtx *hx, const SiftHybridOutGran *og, const SiftSkipColDesc *pd, uint16 param, SiftPartBuf *data)
{
	const SiftHybridIn *in = &hx->in[og->src_part];
	const char *psec = in->skip_blob;
	const uint32 png = in->ngranules;
	const uint32 *goff;
	uint8		flag;
	uint32		glen;

	if (!sift_range_within(pd->meta_off, ((uint64) png + 1) * sizeof(uint32) + png, in->skip_len))
		SIFT_SEG_CORRUPT(hx->rel, in->part->hdr.part_gen, "An entry of the skipping indexes lies outside its section.");
	goff = (const uint32 *) (psec + pd->meta_off);
	flag = ((const uint8 *) (goff + png + 1))[og->src_g];
	if (flag != SIFT_SKIP_GRAN_PRESENT)
		return flag;
	if (goff[og->src_g + 1] < goff[og->src_g] ||
		!sift_range_within((uint64) pd->data_off + goff[og->src_g], goff[og->src_g + 1] - goff[og->src_g], in->skip_len))
		SIFT_SEG_CORRUPT(hx->rel, in->part->hdr.part_gen, "A payload of the skipping indexes lies outside its section.");
	glen = goff[og->src_g + 1] - goff[og->src_g];
	if (pd->kind == SIFT_SKIP_DICT_BITSET)
		remap_dict_bits(hx, og->src_part, pd->col, (const uint8 *) psec + pd->data_off + goff[og->src_g], glen, param, data);
	else
		sift_part_buf_append(data, psec + pd->data_off + goff[og->src_g], glen);
	return SIFT_SKIP_GRAN_PRESENT;
}

static uint8
rew_skip_payload(const SiftHybridOutGran *og, const SiftSkipColDesc *dd, uint16 param, uint8 *dflags, SiftPartBuf *data)
{
	const SiftSkipIndexHeader *rh = (const SiftSkipIndexHeader *) og->rew_skip_sec;
	const char *rsec = (const char *) og->rew_skip_sec;
	const SiftSkipColDesc *rdesc;
	const uint32 *roff;
	const uint8 *rflags;
	uint32		glen;

	if (rh == NULL || og->rew_skip_len < sizeof(*rh) || rh->magic != SIFT_SKIP_MAGIC ||
		rh->version != SIFT_SKIP_VERSION || rh->ngranules != 1 ||
		!sift_range_within(sizeof(*rh), (uint64) rh->nentries * sizeof(SiftSkipColDesc), og->rew_skip_len))
		return SIFT_SKIP_GRAN_NONE;
	rdesc = (const SiftSkipColDesc *) (rsec + sizeof(*rh));
	for (uint32 e = 0; e < rh->nentries; e++)
	{
		if (rdesc[e].col != dd->col || rdesc[e].kind != dd->kind)
			continue;
		if (dd->kind != SIFT_SKIP_DICT_BITSET && !sift_skip_param_joins(dd->kind, rdesc[e].param, dd->param))
			continue;
		if (!sift_range_within(rdesc[e].meta_off, 2 * sizeof(uint32) + 1, og->rew_skip_len))
			return SIFT_SKIP_GRAN_NONE;
		roff = (const uint32 *) (rsec + rdesc[e].meta_off);
		rflags = (const uint8 *) (roff + 2);
		if (rflags[0] != SIFT_SKIP_GRAN_PRESENT || roff[1] < roff[0])
			return SIFT_SKIP_GRAN_NONE;
		glen = roff[1] - roff[0];
		if (dd->kind == SIFT_SKIP_DICT_BITSET && glen != (uint32) param * 8)
			return SIFT_SKIP_GRAN_NONE;
		if (!sift_range_within((uint64) rdesc[e].data_off + roff[0], glen, og->rew_skip_len))
			return SIFT_SKIP_GRAN_NONE;
		*dflags |= rdesc[e].flags;
		sift_part_buf_append(data, rsec + rdesc[e].data_off + roff[0], glen);
		return SIFT_SKIP_GRAN_PRESENT;
	}
	return SIFT_SKIP_GRAN_NONE;
}

/* The param of entry dd in the output part: a dictionary bitset has a word for every 64 codes of the union dictionary; false when the output keeps no such entry */
static bool
out_skip_param(const SiftHybridCtx *hx, const SiftSkipColDesc *dd, uint16 *param)
{
	const SiftDictEnc *d;

	*param = dd->param;
	if (dd->kind != SIFT_SKIP_DICT_BITSET)
		return true;
	d = dd->col < hx->spec->ncols ? hx->dp.dicts[dd->col] : NULL;
	if (d == NULL || d->n > SIFT_SKIP_DICT_MAX)
		return false;
	*param = (uint16) ((d->n + 63) / 64);
	return true;
}

bool
sift_hybrid_splice_skip_index(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, const SiftAuxBudget *aux, SiftPartBuf *out)
{
	const SiftHybridIn *din = &hx->in[hx->dp.dominant];
	const SiftSkipIndexHeader *dh = (const SiftSkipIndexHeader *) din->skip_blob;
	const SiftSkipColDesc *dd;
	uint32		nkeys;
	uint64		off_max,
				budget,
				auto_cap,
				exp_cap,
				at,
				meta,
				auto_used = 0;
	SiftSkipIndexHeader oh;
	SiftSkipColDesc *odesc;
	SiftPartBuf body = {0};
	uint32	   *off;
	uint8	   *flags;
	int			kept = 0;

	if (dh == NULL || din->skip_len < sizeof(*dh) || dh->magic != SIFT_SKIP_MAGIC || dh->version != SIFT_SKIP_VERSION ||
		dh->ngranules != din->ngranules || dh->nentries == 0 || !sift_range_within(sizeof(*dh), (uint64) dh->nentries * sizeof(SiftSkipColDesc), din->skip_len))
		return false;
	dd = (const SiftSkipColDesc *) ((const char *) din->skip_blob + sizeof(*dh));
	nkeys = dh->nentries;
	off_max = (uint64) sift_limit(skip_off_max, SIFT_SKIP_MAX_OFF);
	budget = aux != NULL ? sift_aux_skip_budget(aux) : PG_UINT32_MAX;
	sift_aux_skip_caps(budget, off_max, &auto_cap, &exp_cap);
	at = sizeof(oh) + (uint64) nkeys * sizeof(SiftSkipColDesc);
	meta = MAXALIGN((ng + 1) * 4 + ng);
	odesc = palloc0(nkeys * sizeof(SiftSkipColDesc));
	off = palloc((ng + 1) * sizeof(uint32));
	flags = palloc(Max(ng, 1));
	for (uint32 k = 0; k < nkeys; k++)
	{
		SiftPartBuf data = {0};
		uint64		limit;
		uint8		dflags = dd[k].flags;
		uint16		param;
		bool		is_exp;
		bool		fit = true;

		if (!out_skip_param(hx, &dd[k], &param))
			continue;
		if (hx->spec->skip_decl != NULL && dd[k].col < hx->spec->ncols)
		{
			uint8		decl = hx->spec->skip_decl[dd[k].col];

			if ((dd[k].kind == SIFT_SKIP_BLOOM_SB && (decl & SIFT_SKIP_DECL_BLOOM)) ||
				(dd[k].kind == SIFT_SKIP_TRIGRAM_SB && (decl & SIFT_SKIP_DECL_TRIGRAM)))
				dflags |= SIFT_SKIP_DESC_EXPLICIT;
		}
		is_exp = (dflags & SIFT_SKIP_DESC_EXPLICIT) != 0;
		if (is_exp)
		{
			if (at + body.len + meta > exp_cap)
				continue;
			limit = exp_cap - (at + body.len + meta);
		}
		else
		{
			if (at + auto_used + meta > auto_cap || at + body.len + meta > off_max || at + body.len + meta > exp_cap)
				continue;
			limit = Min(auto_cap - (at + auto_used + meta), Min(off_max, exp_cap) - (at + body.len + meta));
		}
		off[0] = 0;
		for (uint32 g = 0; g < ng && fit; g++)
		{
			const SiftHybridOutGran *og = &grans[g];

			flags[g] = SIFT_SKIP_GRAN_NONE;
			if (og->is_pass)
			{
				const SiftSkipColDesc *pd = pass_skip_desc(&hx->in[og->src_part], &dd[k]);

				if (pd != NULL)
				{
					dflags |= pd->flags;
					flags[g] = pass_skip_payload(hx, og, pd, param, &data);
					fit = data.len <= limit;
				}
			}
			else if (og->rew_skip_sec != NULL)
			{
				uint8		rf = rew_skip_payload(og, &dd[k], param, &dflags, &data);

				if (rf == SIFT_SKIP_GRAN_PRESENT)
				{
					flags[g] = rf;
					fit = data.len <= limit;
				}
			}
			off[g + 1] = (uint32) data.len;
		}
		if (!fit || (is_exp ? at + body.len + meta + data.len > exp_cap :
					 (at + auto_used + meta + data.len > auto_cap || at + body.len + meta + data.len > off_max ||
					  at + body.len + meta + data.len > exp_cap)))
		{
			sift_part_buf_free(&data);
			continue;
		}
		if (!is_exp)
			auto_used += meta + data.len;
		odesc[kept++] = (SiftSkipColDesc) {.col = dd[k].col,.kind = dd[k].kind,.flags = dflags,.param = param,
			.meta_off = (uint32) (at + body.len),.data_off = (uint32) (at + body.len + meta)};
		sift_part_buf_append(&body, off, (ng + 1) * 4);
		sift_part_buf_append(&body, flags, ng);
		sift_part_buf_pad8(&body);
		sift_part_buf_append(&body, data.data, data.len);
		sift_part_buf_free(&data);
	}
	pfree(off);
	pfree(flags);
	if (kept == 0)
	{
		sift_part_buf_free(&body);
		pfree(odesc);
		return false;
	}
	oh = (SiftSkipIndexHeader) {.magic = SIFT_SKIP_MAGIC,.version = SIFT_SKIP_VERSION,.ngranules = ng};
	sift_skip_write_section(out, &oh, odesc, (int) nkeys, kept, &body);
	pfree(odesc);
	return true;
}
