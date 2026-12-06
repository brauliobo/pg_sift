/*
 * col/granule/codes.c - the codes of a dictionary coded string column of a granule, for a consumer that groups by them and needs a string once for each distinct value.
 */
#include "core/host.h"

#include "col/granule/int.h"
#include "core/damage.h"

static const SiftPartDict *
sift_part_dict_find(const SiftPartDicts *ds, int col, SiftDictKind kind)
{
	for (int i = 0; ds != NULL && i < ds->n; i++)
		if (ds->d[i].col == col && ds->d[i].kind == kind && ds->d[i].n != 0)
			return &ds->d[i];
	return NULL;
}

const SiftPartDict *
sift_granule_part_dict(const SiftGranuleView *v, int col, SiftDictKind kind)
{
	if (v->load_dict != NULL)
		return v->load_dict(v->dict_rel, v->dict_part, col, kind);
	return sift_part_dict_find(v->dicts, col, kind);
}

bool
sift_chunk_open_dict_codes(const SiftGranuleView *v, int col, SiftChunk *c, SiftGranuleDict *d, const char **codes, uint32 *codes_len)
{
	sift_chunk_open_col(v, col, c);
	if (c->enc != SIFT_CENC_DICT_CODE)
	{
		sift_chunk_close(c);
		return false;
	}
	sift_chunk_dict(c, d, codes, codes_len);
	return true;
}

uint32
sift_granule_dict_code(int64 v, const SiftGranuleDict *d)
{
	if (v < 0 || v >= d->n)
		SIFT_FAIL_CORRUPT("sift: a dictionary code is past its dictionary");
	return (uint32) v;
}

bool
sift_granule_str_codes(const SiftGranuleView *v, int col, uint32 *codes, bool *isnull, SiftGranuleDict *dict)
{
	SiftChunk	c;
	const char *blob;
	uint32		blob_len;
	int64	   *vals;
	int			k = 0;

	if (!sift_chunk_open_dict_codes(v, col, &c, dict, &blob, &blob_len))
		return false;
	vals = sift_alloc(Max(c.nnonnull, 1) * sizeof(int64));
	sift_cc_blob_ints(blob, blob_len, c.nnonnull, 0, c.nnonnull, vals);
	for (int r = 0; r < c.nrows; r++)
	{
		isnull[r] = !sift_chunk_row_valid(&c, r);
		codes[r] = isnull[r] ? 0 : sift_granule_dict_code(vals[k++], dict);
	}
	sift_free(vals);
	sift_chunk_close(&c);
	return true;
}
