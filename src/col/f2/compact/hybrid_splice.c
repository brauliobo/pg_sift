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
		ref = (SiftPreaggDistRef *) ((char *) grp + size - cd->ndistinct * sizeof(SiftPreaggDistRef));
		for (int d = 0; d < cd->ndistinct; d++)
		{
			uint32		off = ref[d].off;
			int			lc = cd->dist_leaf[d];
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
					SiftPreaggDistRef *ref;

					sift_part_buf_append(&cells[k], sec + cd[k].cells_off + (uint64) i * csize, csize);
					ref = (SiftPreaggDistRef *) (cells[k].data + cells[k].len - cd[k].ndistinct * sizeof(SiftPreaggDistRef));
					for (int d = 0; d < cd[k].ndistinct; d++)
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
		if (grans[g].is_pass && !hx->in[grans[g].src_part].km.exact)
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
	uint64		cap,
				at,
				meta;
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
	cap = Min(sift_aux_skip_budget(aux), (uint64) sift_limit(skip_off_max, SIFT_SKIP_MAX_OFF));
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
		bool		fit = true;

		if (at + body.len + meta > cap)
			break;
		limit = cap - (at + body.len + meta);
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
		if (!fit || at + body.len + meta + data.len > cap)
		{
			sift_part_buf_free(&data);
			continue;
		}
		odesc[kept++] = (SiftSkipColDesc) {.col = dd[k].col,.kind = dd[k].kind,.param = dd[k].param,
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
