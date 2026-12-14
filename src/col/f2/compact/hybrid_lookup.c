#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/lookup/cache.h"
#include "col/granule/part/int.h"

typedef struct DerivedSource
{
	SiftHybridCellSource cells;
	const SiftPreaggCubeDesc *cube;
	SiftPartDict dict[2];
	uint32	   *map[2];
} DerivedSource;

typedef struct DerivedRef
{
	const char *data;
	uint32		len;
	uint32	   *code;
} DerivedRef;

void
sift_hybrid_lookup_open(SiftHybridCtx *hx, SiftHybridIn *in)
{
	uint64		len;
	SiftDerivedListPart *part;

	if (hx->derived == NULL)
		return;
	part = sift_derived_list_open(hx->rel, in->part);
	if (part == NULL)
		return;
	if (!sift_derived_list_matches_view(part, hx->derived) || !sift_derived_list_mvcc_ok(part, hx->derived->snapshot))
	{
		sift_derived_list_close(part);
		return;
	}
	sift_derived_list_unlock(part);
	in->derived = part;
	in->derived_pa = (const char *) sift_part_read_section(hx->rel, in->part, SEC_DERIVED_LIST, &len) + part->hdr.preagg_off;
}

void
sift_hybrid_lookup_encode(const SiftHybridCtx *hx, const SiftColIn *cols, SiftHybridOutGran *og)
{
	SiftRows	rows = {.ncols = hx->spec->ncols,.nrows = og->gd.nrows,.cols = cols,.preagg_decl = hx->spec->preagg_decl};
	SiftDerivedListBuild *build = sift_derived_list_begin(hx->rel, rows.ncols, rows.preagg_decl, hx->derived, NULL, &rows);

	sift_derived_list_use_cubes(build, hx->derived_cubes);
	sift_derived_list_add(build, 0, cols, rows.nrows, (const SiftDictEnc *const *) hx->dp.dicts, og->gd.data_len, NULL);
	og->derived_sec = sift_derived_list_finish(build, 1, NULL, &og->derived_len);
}

static int
ref_cmp(const void *a, const void *b)
{
	const DerivedRef *x = a, *y = b;
	int			cmp = memcmp(x->data, y->data, Min(x->len, y->len));

	return cmp != 0 ? cmp : (x->len > y->len) - (x->len < y->len);
}

static bool
merge_dict(DerivedSource *sources, int n, int leaf, SiftPartBuf *out, uint64 budget)
{
	uint64		total = 0;
	uint32		count = 0, off = 0;
	DerivedRef *refs;
	uint64		len_at = out->len;

	for (int p = 0; p < n; p++)
		total += sources[p].dict[leaf].n;
	if (total > budget / sizeof(*refs))
		return false;
	/* check-memory: allow references bounded by the compaction memory budget above */
	refs = palloc_array(DerivedRef, Max(total, 1));
	for (int p = 0, j = 0; p < n; p++)
	{
		const SiftPartDict *d = &sources[p].dict[leaf];

		if (d->n == 0)
			continue;
		sources[p].map[leaf] = palloc_array(uint32, d->n);
		sources[p].cells.derived_codes[leaf] = sources[p].map[leaf];
		sources[p].cells.derived_count[leaf] = d->n;
		for (uint32 i = 0; i < d->n; i++)
			refs[j++] = (DerivedRef) {d->bytes + d->off[i], d->off[i + 1] - d->off[i], &sources[p].map[leaf][i]};
	}
	qsort(refs, total, sizeof(*refs), ref_cmp);
	sift_part_buf_append(out, &count, sizeof(count));
	sift_part_buf_append(out, &off, sizeof(off));
	for (uint64 i = 0; i < total; i++)
	{
		if (i == 0 || ref_cmp(&refs[i], &refs[i - 1]) != 0)
		{
			if ((uint64) off + refs[i].len + (uint64) (count + 1) * sizeof(off) > DERIVED_DICT_BYTES)
				return false;
			off += refs[i].len;
			sift_part_buf_append(out, &off, sizeof(off));
			count++;
		}
		*refs[i].code = count - 1;
	}
	memcpy(out->data + len_at, &count, sizeof(count));
	for (uint64 i = 0; i < total; i++)
		if (i == 0 || ref_cmp(&refs[i], &refs[i - 1]) != 0)
			sift_part_buf_append(out, refs[i].data, refs[i].len);
	pfree(refs);
	return true;
}

static DerivedSource *
sources_for(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng)
{
	DerivedSource *sources = palloc0_array(DerivedSource, hx->ngens + ng);

	for (uint32 g = 0; g < ng; g++)
	{
		const SiftHybridOutGran *og = &grans[g];
		DerivedSource *src = &sources[og->is_pass ? og->src_part : hx->ngens + g];

		if (og->is_pass && src->cube == NULL)
		{
			const SiftHybridIn *in = &hx->in[og->src_part];

			src->cells = (SiftHybridCellSource) {.sec = in->derived_pa,.len = in->derived->hdr.preagg_len,.part = og->src_part};
			src->cube = in->derived->preagg->cube;
			memcpy(src->dict, in->derived->dict, sizeof(src->dict));
		}
		else if (!og->is_pass && og->derived_sec)
		{
			SiftDerivedListHdr hdr;
			const char *why = sift_derived_list_decode(og->derived_sec, og->derived_len, hx->spec->ncols, &hdr, src->dict);
			const char *pa;

			SIFT_INVARIANT(why == NULL, "the rewritten derived list section is valid");
			pa = (const char *) og->derived_sec + hdr.preagg_off;
			src->cells = (SiftHybridCellSource) {.sec = pa,.len = hdr.preagg_len,.part = -1};
			src->cube = (const SiftPreaggCubeDesc *) (pa + ((const SiftPreaggSecHdr *) pa)->cubes_off);
		}
	}
	return sources;
}

static void *
splice_cubes(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, DerivedSource *sources, uint64 *len)
{
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES] = {{0}}, dist = {0};
	uint32	   *first[SIFT_PREAGG_MAX_CUBES] = {0};
	uint32		flags = 0;
	int			ncubes = hx->derived_cubes->hdr.ncubes;

	for (int k = 0; k < ncubes; k++)
	{
		uint32		size;

		cube[k] = hx->derived_cubes->cube[k];
		size = sift_pag_cell_size(&cube[k]);
		first[k] = palloc_array(uint32, (Size) ng + 1);
		for (uint32 g = 0; g < ng; g++)
		{
			const SiftHybridOutGran *og = &grans[g];
			DerivedSource *src = &sources[og->is_pass ? og->src_part : hx->ngens + g];

			first[k][g] = cells[k].len / size;
			if (src->cube == NULL)
				continue;
			src->cells.granule = og->is_pass ? og->src_g : 0;
			cube[k].flags |= src->cube[k].flags;
			flags |= ((const SiftPreaggSecHdr *) src->cells.sec)->flags;
			sift_hybrid_splice_cells(hx, &src->cells, &src->cube[k], &cells[k], &dist);
			if (!sift_preagg_v2_cells_fit(ncubes, cube, ng, cells, &dist, cells[k].len / size))
				return NULL;
		}
		first[k][ng] = cells[k].len / size;
	}
	return sift_preagg_v2_assemble(ncubes, cube, hx->derived_cubes->sketches, ng, flags, first, cells, &dist, len);
}

void *
sift_hybrid_lookup_splice(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift hybrid derived splice");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftDerivedListHdr hdr = hx->derived->header;
	DerivedSource *sources = sources_for(hx, grans, ng);
	SiftPartBuf out = {0};
	void	   *pa, *result = NULL;
	uint64		pa_len;

	sift_part_buf_append(&out, &hdr, sizeof(hdr));
	if (hx->derived->where)
	{
		hdr.where_str_off = out.len;
		hdr.where_str_len = strlen(hx->derived->where);
		sift_part_buf_append(&out, hx->derived->where, hdr.where_str_len);
	}
	for (int i = 0; i < hdr.n_out; i++)
	{
		sift_part_buf_pad8(&out);
		hdr.dict_off[i] = out.len;
		if (!merge_dict(sources, hx->ngens + ng, i, &out, hx->mem->budget / 4))
			goto done;
		hdr.dict_len[i] = out.len - hdr.dict_off[i];
	}
	pa = splice_cubes(hx, grans, ng, sources, &pa_len);
	if (pa && pa_len < PG_UINT32_MAX - out.len - MAXIMUM_ALIGNOF)
	{
		sift_part_buf_pad8(&out);
		hdr.preagg_off = out.len;
		hdr.preagg_len = pa_len;
		sift_part_buf_append(&out, pa, pa_len);
		memcpy(out.data, &hdr, sizeof(hdr));
		result = memcpy(MemoryContextAlloc(old, out.len), out.data, out.len);
		*len = out.len;
	}
done:
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return result;
}

static bool
serialize_dict_enc(SiftPartBuf *out, const SiftDictEnc *d)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, serialize_dict_enc_visits, count));
	const uint32 count = d != NULL ? d->n : 0;
	uint32		off = 0;

	sift_part_buf_append(out, &count, sizeof(count));
	sift_part_buf_append(out, &off, sizeof(off));
	for (uint32 i = 0; i < count; i++)
	{
		if ((uint64) off + d->len[i] + (uint64) (count + 1) * sizeof(off) > DERIVED_DICT_BYTES)
			return false;
		off += d->len[i];
		sift_part_buf_append(out, &off, sizeof(off));
	}
	for (uint32 i = 0; i < count; i++)
		if (d->len[i] > 0)
			sift_part_buf_append(out, d->p[i], d->len[i]);
	return true;
}

bool
sift_derived_list_assemble(SiftDerivedListHdr hdr, const char *where, SiftDictEnc *const *derived_dicts,
						   const void *pa, uint64 pa_len, SiftSecInput *sec_out)
{
	sift_phase_visit(sift_resource_id(col_preagg_compact_merge, derived_list_assemble_visits, count));
	SiftPartBuf buf = {0};

	hdr.where_str_off = hdr.where_str_len = 0;
	hdr.dict_off[0] = hdr.dict_off[1] = hdr.dict_len[0] = hdr.dict_len[1] = 0;
	sift_part_buf_append(&buf, &hdr, sizeof(hdr));
	if (where != NULL)
	{
		hdr.where_str_off = (uint32) buf.len;
		hdr.where_str_len = (uint32) strlen(where);
		sift_part_buf_append(&buf, where, hdr.where_str_len);
	}
	for (int d = 0; d < hdr.n_out; d++)
	{
		sift_part_buf_pad8(&buf);
		hdr.dict_off[d] = (uint32) buf.len;
		if (!serialize_dict_enc(&buf, derived_dicts[d]))
			return false;
		hdr.dict_len[d] = (uint32) (buf.len - hdr.dict_off[d]);
	}
	if (pa_len >= PG_UINT32_MAX - buf.len - MAXIMUM_ALIGNOF)
		return false;
	sift_part_buf_pad8(&buf);
	hdr.preagg_off = (uint32) buf.len;
	hdr.preagg_len = (uint32) pa_len;
	sift_part_buf_append(&buf, pa, pa_len);
	memcpy(buf.data, &hdr, sizeof(hdr));
	sec_out->data = buf.data;
	sec_out->len = buf.len;
	return true;
}
