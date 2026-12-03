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
#include "col/f2/point_dir.h"
#include "col/f2/stats.h"
#include "col/granule/int.h"
#include "col/granule/part/int.h"
#include "col/skip/int.h"
#include "core/page_io.h"

static SiftDictsEntry
write_str_dict_entry(SiftPartBuf *sec, int c, const SiftDictEnc *d, const SiftCcPolicy *pol)
{
	SiftDictsEntry ent = {.col = c,.nchunks = SIFT_DICT_PACK_NC(SIFT_DICT_KIND_STR, (d->n + SIFT_DICTS_CHUNK - 1) / SIFT_DICTS_CHUNK),.n = d->n,.off = sec->len};

	for (uint32 from = 0; from < d->n; from += SIFT_DICTS_CHUNK)
	{
		uint32		cnt = Min(SIFT_DICTS_CHUNK, d->n - from);
		uint32	   *off = palloc((cnt + 1) * sizeof(uint32));
		StringInfoData bytes,
					blob;
		uint32		ch[2];

		initStringInfo(&bytes);
		off[0] = 0;
		for (uint32 i = 0; i < cnt; i++)
		{
			appendBinaryStringInfo(&bytes, d->p[from + i], d->len[from + i]);
			off[i + 1] = bytes.len;
		}
		initStringInfo(&blob);
		sift_cc_encode_strs(&blob, off, bytes.data, cnt, pol, NULL);
		ch[0] = blob.len;
		ch[1] = cnt;
		sift_part_buf_append(sec, ch, 8);
		sift_part_buf_append(sec, blob.data, blob.len);
		sift_part_buf_pad8(sec);
		pfree(off);
		pfree(bytes.data);
		pfree(blob.data);
	}
	ent.len = sec->len - ent.off;
	return ent;
}

SiftPartBuf
sift_hybrid_build_dicts_section(const SiftHybridCtx *hx)
{
	const SiftHybridDictPlan *dp = &hx->dp;
	SiftPartBuf sec = {0};
	int			nc = hx->spec->ncols;
	int			nd = 0;
	SiftDictsEntry *ent;
	uint32		hdr[2];
	SiftCcPolicy pol;
	int			k = 0;

	for (int c = 0; c < nc; c++)
		nd += dp->dicts[c] != NULL || dp->fsst_raw[c] != NULL;
	if (nd == 0)
		return sec;
	sift_cc_policy_tier(&pol, SIFT_TIER_COLD_L2, hx->spec->compress_alg);
	ent = palloc0(nd * sizeof(SiftDictsEntry));
	hdr[0] = (uint32) nd;
	hdr[1] = 0;
	sift_part_buf_append(&sec, hdr, 8);
	sift_part_buf_zero(&sec, (uint64) nd * sizeof(SiftDictsEntry));
	for (int c = 0; c < nc; c++)
	{
		if (dp->dicts[c] != NULL)
			ent[k++] = write_str_dict_entry(&sec, c, dp->dicts[c], &pol);
		else if (dp->fsst_raw[c] != NULL)
		{
			SiftDictKind kind = dp->is_zstd[c] ? SIFT_DICT_KIND_ZSTD : SIFT_DICT_KIND_FSST;
			uint32		nsym = kind == SIFT_DICT_KIND_ZSTD ? dp->fsst_rawlen[c] : (dp->codecs && dp->codecs->fsst[c] ? dp->codecs->fsst[c]->nsym : 0);

			ent[k++] = (SiftDictsEntry) {.col = c,.nchunks = SIFT_DICT_PACK_NC(kind, 0),.n = nsym,.off = sec.len,.len = dp->fsst_rawlen[c]};
			sift_part_buf_append(&sec, dp->fsst_raw[c], dp->fsst_rawlen[c]);
			sift_part_buf_pad8(&sec);
		}
	}
	memcpy(sec.data + 8, ent, (Size) nd * sizeof(SiftDictsEntry));
	pfree(ent);
	return sec;
}

char *
sift_hybrid_tid_hash_single_pass(const SiftHybridCtx *hx, const SiftHybridOutGran *grans,
								 const SiftGranuleDesc *dir, uint32 ng, uint64 nrows, uint64 *len)
{
	SiftTidHashHdr *hdr = sift_tid_hash_alloc(nrows, ng, false, len);
	uint32		nb = UINT32_C(1) << hdr->log2_buckets;
	uint32		log2_buckets = hdr->log2_buckets;
	uint32	   *start = (uint32 *) (hdr + 1);
	const bool	v3 = hdr->version == SIFT_TID_HASH_VER_V3;
	/* check-memory: allow single-pass bucket/fp staging for one output part */
	uint32	   *row_bkts = MemoryContextAllocHuge(CurrentMemoryContext, Max(nrows, 1) * sizeof(uint32));
	/* check-memory: allow single-pass bucket/fp staging for one output part */
	uint16	   *row_fps = MemoryContextAllocHuge(CurrentMemoryContext, Max(nrows, 1) * sizeof(uint16));
	uint64		pos = 0;

	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];
		uint64	   *tids = og->tids != NULL ? og->tids : sift_part_read_tids(hx->rel, hx->in[og->src_part].part, hx->in[og->src_part].dir, og->src_g);
		uint32		gr_rows = dir[g].nrows;

		for (uint32 r = 0; r < gr_rows; r++)
		{
			uint32		bkt = sift_tid_hash_bucket(tids[r], log2_buckets);

			row_bkts[pos] = bkt;
			row_fps[pos] = sift_tid_hash_fp(tids[r]);
			start[bkt + 1]++;
			pos++;
		}
		if (og->tids == NULL)
			pfree(tids);
	}
	for (uint32 k = 0; k < nb; k++)
		start[k + 1] += start[k];
	if (v3)
	{
		SiftTidHashSlotV3 *slots3 = (SiftTidHashSlotV3 *) (start + nb + 1);

		for (uint32 g = 0; g < ng; g++)
		{
			uint64		base = dir[g].row_base;

			for (uint32 r = 0; r < dir[g].nrows; r++)
			{
				uint64		p = base + r;
				uint32		idx = start[row_bkts[p]]++;

				slots3[idx] = (SiftTidHashSlotV3) {(uint32) p, g, row_fps[p], 0};
			}
		}
	}
	else
	{
		SiftTidHashSlotV2 *slots2 = (SiftTidHashSlotV2 *) (start + nb + 1);

		for (uint32 g = 0; g < ng; g++)
		{
			uint64		base = dir[g].row_base;

			for (uint32 r = 0; r < dir[g].nrows; r++)
			{
				uint64		p = base + r;
				uint32		idx = start[row_bkts[p]]++;

				slots2[idx] = (SiftTidHashSlotV2) {(uint32) p, row_fps[p], (uint16) g};
			}
		}
	}
	pfree(row_bkts);
	pfree(row_fps);
	sift_tid_hash_restore_offsets(start, nb);
	return (char *) hdr;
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

static void
splice_pass_preagg_gran(const SiftHybridCtx *hx, const SiftHybridOutGran *og, int cube_idx, SiftPartBuf *cells, SiftPartBuf *dist)
{
	const SiftHybridIn *in = &hx->in[og->src_part];
	const char *sec = in->pa_blob;
	uint64		slen = in->pa_len;
	const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
	const SiftPreaggCubeDesc *cd = &in->pp->cube[cube_idx];
	const uint32 *pf = (const uint32 *) (sec + cd->gran_dir_off);
	const uint32 size = sift_pag_cell_size(cd);
	const SiftHybridDictPlan *dp = &hx->dp;
	int			nc = hx->spec->ncols;

	for (uint32 i = pf[og->src_g]; i < pf[og->src_g + 1]; i++)
	{
		SiftPreaggGroupHdr *grp;
		SiftPreaggDistRef *ref;

		sift_part_buf_append(cells, sec + cd->cells_off + (uint64) i * size, size);
		grp = (SiftPreaggGroupHdr *) (cells->data + cells->len - size);
		for (int d = 0; d < cd->ndims; d++)
			if (cd->dim_kind[d] == SIFT_PDIM_DICT32 && !(grp->dim_null_mask & (1U << d)))
			{
				int			lc = cd->dim_leaf[d];
				const uint32 *map = dp->code_map[og->src_part * nc + lc];

				if (map != NULL && !dp->map_identity[og->src_part * nc + lc])
					grp->keys[d] = map[(uint32) grp->keys[d]];
			}
		{
			uint32		nd = sift_pag_cell_ndist(cd);

			ref = (SiftPreaggDistRef *) ((char *) grp + size - nd * sizeof(SiftPreaggDistRef));
			for (uint32 d = 0; d < nd; d++)
			{
				uint32		off = ref[d].off;
				int			di = cd->bin_meas != 0 ? (int) (d / (SIFT_PAG_NBINS + 1)) : (int) d;
				int			lc = cd->dist_leaf[di];
				const uint32 *map = dp->code_map[og->src_part * nc + lc];
				bool		remap = map != NULL && !dp->map_identity[og->src_part * nc + lc];

				if (ref[d].len == 0)
					continue;
				if (hdr->dist_off == 0 || hdr->dist_off + off + ref[d].len > slen)
					SIFT_SEG_CORRUPT(hx->rel, in->part->hdr.part_gen, "a set of distinct values");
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
						vals[v] = map[vals[v]];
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
							uint32		nc_val = map[b * 8 + __builtin_ctz(bits)];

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

void *
sift_hybrid_splice_preagg(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len)
{
	int			ncubes = hx->pa_plan.ncubes;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}},
				dist = {0};
	uint32	   *first[SIFT_PREAGG_MAX_CUBES] = {0};
	uint32		flags = 0;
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

		if (og->is_pass)
		{
			const SiftPreaggPart *pp = hx->in[og->src_part].pp;

			flags |= pp->hdr.flags;
			for (int k = 0; k < ncubes; k++)
			{
				cube[k].flags |= pp->cube[k].flags;
				first[k][g] = (uint32) (cells[k].len / sift_pag_cell_size(&cube[k]));
				splice_pass_preagg_gran(hx, og, k, &cells[k], &dist);
			}
		}
		else if (og->rew_pa_sec == NULL)
		{
			for (int k = 0; k < ncubes; k++)
				first[k][g] = (uint32) (cells[k].len / sift_pag_cell_size(&cube[k]));
		}
		else
		{
			const char *sec = og->rew_pa_sec;
			const SiftPreaggSecHdr *hdr = (const SiftPreaggSecHdr *) sec;
			const SiftPreaggCubeDesc *cd = (const SiftPreaggCubeDesc *) (sec + hdr->cubes_off);

			flags |= hdr->flags;
			for (int k = 0; k < ncubes; k++)
			{
				const uint32 *pf = (const uint32 *) (sec + cd[k].gran_dir_off);
				const uint32 csize = sift_pag_cell_size(&cd[k]);

				cube[k].flags |= cd[k].flags;
				first[k][g] = (uint32) (cells[k].len / csize);
				for (uint32 i = pf[0]; i < pf[1]; i++)
				{
					uint32		nd = sift_pag_cell_ndist(&cd[k]);
					SiftPreaggDistRef *ref;

					sift_part_buf_append(&cells[k], sec + cd[k].cells_off + (uint64) i * csize, csize);
					ref = (SiftPreaggDistRef *) (cells[k].data + cells[k].len - nd * sizeof(SiftPreaggDistRef));
					for (uint32 d = 0; d < nd; d++)
					{
						uint32		off = ref[d].off;

						if (ref[d].len == 0)
							continue;
						ref[d].off = (uint32) dist.len;
						sift_part_buf_append(&dist, sec + hdr->dist_off + off, ref[d].len);
					}
				}
			}
		}
	}
	for (int k = 0; k < ncubes; k++)
		first[k][ng] = (uint32) (cells[k].len / sift_pag_cell_size(&cube[k]));
	out = sift_preagg_v2_assemble(ncubes, cube, ng, flags, first, cells, &dist, len);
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
	uint8	   *out = palloc(total);

	for (uint32 g = 0; g < ng; g++)
	{
		if (grans[g].is_pass ? !hx->in[grans[g].src_part].km.exact : grans[g].key_cut)
			h.flags &= ~SIFT_KEY_MARKS_EXACT;
		memcpy(out + sizeof(h) + (Size) g * kb * 2, grans[g].key_lo, kb);
		memcpy(out + sizeof(h) + (Size) g * kb * 2 + kb, grans[g].key_hi, kb);
	}
	memcpy(out, &h, sizeof(h));
	*len = total;
	return out;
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
	uint16	   *enc = palloc0(Max(nc, 1) * sizeof(uint16));
	bool	   *seen = palloc0((Size) hx->ngens);

	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];

		if (og->is_pass)
		{
			const SiftHybridIn *in = &hx->in[og->src_part];

			for (int c = 0; c < nc; c++)
				nulls[c] += in->zones[(Size) c * in->ngranules + og->src_g].nnull;
			if (!seen[og->src_part] && in->cs_blob != NULL)
			{
				SiftColStats cs;

				seen[og->src_part] = true;
				if (sift_col_stats_open(in->cs_blob, in->cs_len, nc, in->ngranules, &cs) == NULL)
					for (int c = 0; c < nc; c++)
					{
						SiftPartColStat st = sift_col_stats_get(&cs, c);

						bytes[c] += st.total_bytes;
						ndv[c] = Max(ndv[c], st.est_ndv);
						if (enc[c] == 0)
							enc[c] = st.dominant_enc;
					}
			}
		}
		else
		{
			for (int c = 0; c < nc; c++)
			{
				nulls[c] += og->zones[c].nnull;
				bytes[c] += ((const SiftGranuleHeader *) og->rec)->chunks[c + 1].len;
				if (enc[c] == 0)
					enc[c] = ((const SiftGranuleHeader *) og->rec)->chunks[c + 1].enc & SIFT_ENC_MASK;
			}
		}
	}
	memcpy(out, &hdr, sizeof(hdr));
	for (int c = 0; c < nc; c++)
	{
		SiftPartColStat st = {.total_bytes = bytes[c],.dominant_enc = enc[c]};
		bool		exact = hx->dp.dicts[c] != NULL;

		st.est_ndv = exact ? hx->dp.dicts[c]->n : Max(ndv[c], 1);
		st.flags = exact ? SIFT_COLSTAT_NDV_EXACT : 0;
		memcpy(out + sizeof(SiftColStatsHdr) + (Size) c * sizeof(st), &st, sizeof(st));
		memcpy(out + sizeof(SiftColStatsHdr) + (Size) nc * sizeof(st) + (Size) c * sizeof(uint64), &nulls[c], sizeof(uint64));
	}
	pfree(nulls);
	pfree(bytes);
	pfree(ndv);
	pfree(enc);
	pfree(seen);
	*len = size;
	return out;
}

bool
sift_hybrid_splice_skip_index(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, const SiftAuxBudget *aux, SiftPartBuf *out)
{
	int			dom = hx->dp.dominant;
	const char *dsec = hx->in[dom].skip_blob;
	uint64		dlen = hx->in[dom].skip_len;
	const SiftSkipIndexHeader *dh;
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

	if (dsec == NULL || dlen < sizeof(*dh))
		return false;
	dh = (const SiftSkipIndexHeader *) dsec;
	if (dh->magic != SIFT_SKIP_MAGIC || dh->version != SIFT_SKIP_VERSION || dh->ngranules != hx->in[dom].ngranules || dh->nentries == 0)
		return false;
	dd = (const SiftSkipColDesc *) (dsec + sizeof(*dh));
	nkeys = dh->nentries;
	off_max = (uint64) sift_limit(skip_off_max, SIFT_SKIP_MAX_OFF);
	budget = aux != NULL ? sift_aux_skip_budget(aux) : PG_UINT32_MAX;
	auto_cap = Min(budget, off_max);
	exp_cap = Min(Max(budget, SIFT_AUX_EXPLICIT_SKIP_CAP), off_max);
	at = sizeof(oh) + (uint64) nkeys * sizeof(SiftSkipColDesc);
	meta = MAXALIGN((ng + 1) * 4 + ng);
	odesc = palloc0(nkeys * sizeof(SiftSkipColDesc));
	off = palloc((ng + 1) * sizeof(uint32));
	flags = palloc(Max(ng, 1));
	for (uint32 k = 0; k < nkeys; k++)
	{
		SiftPartBuf data = {0};
		uint64		total = 0,
					limit;
		uint8		dflags = dd[k].flags;
		bool		is_exp;
		bool		fit = true;

		if (hx->spec != NULL && hx->spec->skip_decl != NULL && dd[k].col < hx->spec->ncols)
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
			if (at + auto_used + meta > auto_cap || at + body.len + meta > off_max)
				continue;
			limit = Min(auto_cap - (at + auto_used + meta), off_max - (at + body.len + meta));
		}
		off[0] = 0;
		for (uint32 g = 0; g < ng && fit; g++)
		{
			const SiftHybridOutGran *og = &grans[g];

			if (!og->is_pass)
			{
				flags[g] = SIFT_SKIP_GRAN_NONE;
				off[g + 1] = (uint32) total;
				continue;
			}
			{
				const char *psec = hx->in[og->src_part].skip_blob;
				uint64		plen = hx->in[og->src_part].skip_len;
				const SiftSkipColDesc *pd = NULL;

				if (psec != NULL && plen >= sizeof(SiftSkipIndexHeader))
				{
					const SiftSkipIndexHeader *ph = (const SiftSkipIndexHeader *) psec;
					const SiftSkipColDesc *pds = (const SiftSkipColDesc *) (psec + sizeof(*ph));

					for (uint32 e = 0; e < ph->nentries; e++)
						if (pds[e].col == dd[k].col && pds[e].kind == dd[k].kind && pds[e].param == dd[k].param)
						{
							pd = &pds[e];
							dflags |= pd->flags;
							break;
						}
				}
				if (pd == NULL)
					flags[g] = SIFT_SKIP_GRAN_NONE;
				else
				{
					uint32		png = hx->in[og->src_part].ngranules;
					const uint32 *goff = (const uint32 *) (psec + pd->meta_off);
					const uint8 *gflags = (const uint8 *) (goff + png + 1);

					flags[g] = gflags[og->src_g];
					if (flags[g] == SIFT_SKIP_GRAN_PRESENT)
					{
						uint32		glen = goff[og->src_g + 1] - goff[og->src_g];

						if (total + glen > limit)
							fit = false;
						else
						{
							sift_part_buf_append(&data, psec + pd->data_off + goff[og->src_g], glen);
							total += glen;
						}
					}
				}
				off[g + 1] = (uint32) total;
			}
		}
		if (!fit || (is_exp ? at + body.len + meta + data.len > exp_cap :
					 (at + auto_used + meta + data.len > auto_cap || at + body.len + meta + data.len > off_max)))
		{
			sift_part_buf_free(&data);
			continue;
		}
		if (!is_exp)
			auto_used += meta + data.len;
		odesc[kept++] = (SiftSkipColDesc) {.col = dd[k].col,.kind = dd[k].kind,.flags = dflags,.param = dd[k].param,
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
	if ((uint32) kept < nkeys)
	{
		uint32		shift = (nkeys - kept) * sizeof(SiftSkipColDesc);

		for (int i = 0; i < kept; i++)
		{
			odesc[i].meta_off -= shift;
			odesc[i].data_off -= shift;
		}
	}
	oh = (SiftSkipIndexHeader) {.magic = SIFT_SKIP_MAGIC,.version = SIFT_SKIP_VERSION,.nentries = (uint32) kept,.ngranules = ng};
	sift_part_buf_append(out, &oh, sizeof(oh));
	sift_part_buf_append(out, odesc, (uint64) kept * sizeof(SiftSkipColDesc));
	sift_part_buf_append(out, body.data, body.len);
	sift_part_buf_free(&body);
	pfree(odesc);
	return true;
}

static bool
point_leaf_has_exc(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, int leaf)
{
	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];

		if (og->is_pass)
		{
			const SiftHybridIn *hin = &hx->in[og->src_part];

			for (int e = 0; e < hin->nexcs; e++)
				if (hin->excs[e].granule == og->src_g && hin->excs[e].col == leaf)
					return true;
		}
		else
		{
			for (int e = 0; e < og->nexcs; e++)
				if (og->excs[e].col == leaf)
					return true;
		}
	}
	return false;
}

static SiftPartDicts *
build_point_rew_dicts(const SiftHybridCtx *hx, const SiftPointDir *pd, MemoryContext cx)
{
	const SiftHybridDictPlan *dp = &hx->dp;
	int			dom = dp->dominant;
	bool		seen[128] = {false};
	bool	   *seenp = hx->spec->ncols <= lengthof(seen) ? seen : palloc0(hx->spec->ncols);
	int			n = 0;
	SiftPartDicts *ds;
	MemoryContext old = MemoryContextSwitchTo(cx);

	for (int k = 0; k < pd->hdr.ncols; k++)
		for (int i = 0; i < pd->cols[k].nleaves; i++)
		{
			int			c = pd->cols[k].leaves[i];

			if (c < hx->spec->ncols && !seenp[c] && hx->spec->kinds[c] == SIFT_CELL_STR &&
				(dp->dicts[c] != NULL || dp->fsst_raw[c] != NULL))
			{
				seenp[c] = true;
				n++;
			}
		}
	if (n == 0)
	{
		MemoryContextSwitchTo(old);
		if (seenp != seen)
			pfree(seenp);
		return NULL;
	}
	ds = palloc0(sizeof(SiftPartDicts));
	ds->d = palloc0(n * sizeof(SiftPartDict));
	for (int c = 0; c < hx->spec->ncols; c++)
	{
		if (!seenp[c])
			continue;
		if (dp->dicts[c] != NULL)
		{
			const SiftDictEnc *enc = dp->dicts[c];
			SiftPartDict *d = &ds->d[ds->n++];
			uint64		total = 0;

			d->col = (uint16) c;
			d->kind = SIFT_DICT_KIND_STR;
			d->n = enc->n;
			d->off = palloc(((Size) enc->n + 1) * sizeof(uint32));
			for (uint32 i = 0; i < enc->n; i++)
				total += enc->len[i];
			d->bytes = palloc(Max(total, 1));
			total = 0;
			for (uint32 i = 0; i < enc->n; i++)
			{
				d->off[i] = (uint32) total;
				if (enc->len[i] > 0)
					memcpy(d->bytes + total, enc->p[i], enc->len[i]);
				total += enc->len[i];
			}
			d->off[enc->n] = (uint32) total;
		}
		else if (dp->fsst_raw[c] != NULL)
		{
			SiftDictKind kind = dp->is_zstd[c] ? SIFT_DICT_KIND_ZSTD : SIFT_DICT_KIND_FSST;
			const SiftPartDict *src = sift_part_dict_load(hx->rel, hx->in[dom].part, c, kind);

			if (src != NULL)
				ds->d[ds->n++] = *src;
		}
	}
	MemoryContextSwitchTo(old);
	if (seenp != seen)
		pfree(seenp);
	return ds->n > 0 ? ds : NULL;
}

bool
sift_hybrid_rebuild_point_dir(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng,
							  uint64 nrows, uint64 part_bytes, SiftPartBuf *out)
{
	int			dom = hx->dp.dominant;
	int			nc = hx->spec->ncols;
	SiftPointDir *pd = sift_point_dir_open(hx->rel, hx->in[dom].part, CurrentMemoryContext);
	SiftPointCol kept[SIFT_POINT_MAX_COLS];
	int			nkeep = 0;
	uint64		spent = sizeof(SiftPointHdr);
	StringInfoData body;
	MemoryContext pcx,
				dcx;
	SiftPartDicts *rew_dicts;
	bool	   *want;

	if (pd == NULL || nrows < SIFT_POINT_MIN_ROWS || nrows > PG_UINT32_MAX || ng == 0 ||
		(uint64) ng > (UINT64CONST(1) << (32 - SIFT_POINT_ROW_BITS)))
	{
		if (pd != NULL)
			pfree(pd);
		return false;
	}
	dcx = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid point dicts");
	pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid point gran");
	rew_dicts = build_point_rew_dicts(hx, pd, dcx);
	want = palloc0(Max(nc, 1));
	initStringInfo(&body);
	for (int k = 0; k < pd->hdr.ncols && nkeep < SIFT_POINT_MAX_COLS; k++)
	{
		const SiftPointCol *src = &pd->cols[k];
		bool		valid = src->nleaves > 0 && src->nleaves <= SIFT_POINT_MAX_COMP;
		uint64	   *raw_h;
		uint32	   *raw_r;
		uint32		nseen = 0;

		for (int i = 0; i < src->nleaves && valid; i++)
		{
			int			leaf = src->leaves[i];

			if (leaf >= nc || (hx->spec->kinds[leaf] != SIFT_CELL_INT && hx->spec->kinds[leaf] != SIFT_CELL_STR) ||
				point_leaf_has_exc(hx, grans, ng, leaf))
				valid = false;
		}
		if (!valid)
			continue;
		memset(want, 0, Max(nc, 1));
		for (int i = 0; i < src->nleaves; i++)
			want[src->leaves[i]] = true;
		/* check-memory: allow precomputed hashes of one key of the point directory, bounded by the part */
		raw_h = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nrows * sizeof(uint64));
		/* check-memory: allow row refs of one key of the point directory, bounded by the part */
		raw_r = MemoryContextAllocHuge(CurrentMemoryContext, (Size) nrows * sizeof(uint32));
		for (uint32 g = 0; g < ng; g++)
		{
			const SiftHybridOutGran *og = &grans[g];
			uint32		gr_rows = og->gd.nrows;
			MemoryContext old = MemoryContextSwitchTo(pcx);
			char	   *rec;
			SiftGranuleView v;
			int64	   *ints[SIFT_POINT_MAX_COMP] = {0};
			const char **sp[SIFT_POINT_MAX_COMP] = {0};
			uint32	   *slen[SIFT_POINT_MAX_COMP] = {0};
			bool	   *nulls[SIFT_POINT_MAX_COMP] = {0};
			SiftChunk	chs[SIFT_POINT_MAX_COMP] = {{0}};
			SiftStrOwn	own[SIFT_POINT_MAX_COMP] = {{{0}}};
			bool		ch_open[SIFT_POINT_MAX_COMP] = {false};
			int			nn_pos[SIFT_POINT_MAX_COMP] = {0};

			if (og->rec != NULL)
			{
				v = sift_granule_open(hx->rel, og->rec, og->gd.data_len, &og->gd);
				v.dicts = rew_dicts;
			}
			else
			{
				SiftGranuleDesc gd;
				const SiftPart *part = hx->in[og->src_part].part;

				rec = sift_part_read_granule_cols(hx->rel, part, og->src_g, want, &gd);
				v = sift_granule_open_part(hx->rel, part, rec, gd.data_len, &gd);
			}
			for (int i = 0; i < src->nleaves; i++)
			{
				int			leaf = src->leaves[i];

				nulls[i] = palloc0(Max(gr_rows, 1));
				if (hx->spec->kinds[leaf] == SIFT_CELL_INT)
				{
					ints[i] = palloc(Max(gr_rows, 1) * sizeof(int64));
					sift_granule_ints(&v, leaf, ints[i], nulls[i]);
				}
				else
				{
					sift_chunk_open(&v, leaf + 1, &chs[i]);
					ch_open[i] = true;
					if (chs[i].ref->flags & SIFT_CHUNK_ALL_NULL)
						memset(nulls[i], 1, gr_rows);
					else
					{
						if (!(chs[i].ref->flags & SIFT_CHUNK_ALL_VALID) && chs[i].validity != NULL)
							for (uint32 r = 0; r < gr_rows; r++)
								nulls[i][r] = (chs[i].validity[r >> 3] & (1U << (r & 7))) == 0;
						if (chs[i].nnonnull > 0)
						{
							sp[i] = palloc((Size) chs[i].nnonnull * sizeof(char *));
							slen[i] = palloc((Size) chs[i].nnonnull * sizeof(uint32));
							sift_chunk_strs_own(&chs[i], 0, chs[i].nnonnull, sp[i], slen[i], &own[i]);
						}
					}
				}
			}
			for (uint32 r = 0; r < gr_rows; r++)
			{
				uint64		h = 0;
				bool		ok = true;

				for (int i = 0; i < src->nleaves; i++)
				{
					int			leaf = src->leaves[i];
					uint64		x = 0;

					if (nulls[i][r])
					{
						ok = false;
						continue;
					}
					if (hx->spec->kinds[leaf] == SIFT_CELL_INT)
						x = sift_point_hash_i64(ints[i][r]);
					else
					{
						int			idx = nn_pos[i]++;

						x = sift_point_hash_bytes(sp[i][idx], slen[i][idx]);
					}
					if (ok)
						h = i == 0 ? x : sift_point_hash_combine(h, x);
				}
				if (ok)
				{
					raw_h[nseen] = h;
					raw_r[nseen++] = (g << SIFT_POINT_ROW_BITS) | r;
				}
			}
			for (int i = 0; i < src->nleaves; i++)
			{
				sift_str_own_free(&own[i]);
				if (ch_open[i])
					sift_chunk_close(&chs[i]);
			}
			MemoryContextSwitchTo(old);
			MemoryContextReset(pcx);
		}
		if (nseen > 0 && nkeep < SIFT_POINT_MAX_COLS)
		{
			uint64		cost = sift_point_col_bytes(nseen);

			if (sift_point_dir_fits(spent, cost, part_bytes, 0))
			{
				SiftPointCol col = *src;

				sift_point_col_put(raw_h, raw_r, nseen, &body, &col);
				kept[nkeep++] = col;
				spent += cost;
			}
		}
		pfree(raw_r);
		pfree(raw_h);
	}
	pfree(want);
	MemoryContextDelete(pcx);
	MemoryContextDelete(dcx);
	pfree(pd);
	if (nkeep == 0)
	{
		pfree(body.data);
		return false;
	}
	{
		SiftPointHdr hdr = {.magic = SIFT_POINT_MAGIC,.version = SIFT_POINT_VERSION,.ncols = (uint16) nkeep};
		uint32		hdr_bytes = (uint32) (sizeof(hdr) + (Size) nkeep * sizeof(SiftPointCol));

		for (int i = 0; i < nkeep; i++)
		{
			kept[i].off_buckets += hdr_bytes;
			kept[i].off_entries += hdr_bytes;
		}
		sift_part_buf_append(out, &hdr, sizeof(hdr));
		sift_part_buf_append(out, kept, (uint64) nkeep * sizeof(SiftPointCol));
		sift_part_buf_append(out, body.data, (uint64) body.len);
		pfree(body.data);
	}
	return true;
}
