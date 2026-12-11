/* col/f2/scope/over_dv_delta.c - the decoded, snapshot-visible deletion overlay of a scope part. */
/* check-memory: allow-allocs bounded to one dirty part (SIFT_DV_PART_CACHE_MAX_ROWS). */
#include "postgres.h"

#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/int.h"

SiftScopeRows
sift_f2s_dv_entry_rows(const SiftDvDeltaEntry *e)
{
	SiftScopeRows rows = {.n = e->nrows,.member = e->member,.time = e->time,.time_null = e->time_null};

	for (uint16 d = 0; d < e->ndims; d++)
		rows.dim[d] = e->dim[d];
	for (uint16 m = 0; m < e->nmeas; m++)
	{
		rows.meas[m] = e->meas[m];
		rows.meas_null[m] = e->meas_null[m];
	}
	return rows;
}

static void
copy_dv_row(SiftDvDeltaEntry *out, const SiftScopeRows *rows, uint32 i)
{
	const uint32 n = out->nrows++;

	out->member[n] = rows->member[i];
	if (out->has_time)
	{
		out->time[n] = rows->time[i];
		out->time_null[n] = rows->time_null[i];
	}
	for (uint16 d = 0; d < out->ndims; d++)
		if (out->dim[d] != NULL && rows->dim[d] != NULL)
			out->dim[d][n] = rows->dim[d][i];
	for (uint16 m = 0; m < out->nmeas; m++)
		if (out->meas[m] != NULL && rows->meas[m] != NULL)
		{
			out->meas[m][n] = rows->meas[m][i];
			out->meas_null[m][n] = rows->meas_null[m][i];
		}
}

/* The low bit says whether the selected ordinal contributes a decoded row after the scope filters. */
static uint64
row_key(uint32 granule, uint16 row)
{
	return (((uint64) granule << 16) | row) << 1;
}

typedef struct DvPrefix
{
	const SiftDvDeltaEntry *entry;
	uint32		selected;
	uint32		decoded;
} DvPrefix;

enum
{
	DV_ROW_OMITTED = -2,
	DV_ROW_MISSING = -1
};

static int
prefix_row(DvPrefix *p, uint64 key)
{
	const SiftDvDeltaEntry *e = p->entry;

	while (e != NULL && p->selected < e->nselected)
	{
		const uint64 old = e->selected[p->selected];

		if ((old & ~UINT64CONST(1)) > key)
			break;
		p->selected++;
		if ((old & ~UINT64CONST(1)) == key)
			return (old & 1) != 0 ? (int) p->decoded++ : DV_ROW_OMITTED;
		p->decoded += old & 1;
	}
	return DV_ROW_MISSING;
}

void
sift_f2s_decode_dv_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftDv *dv, SiftScopeNeedMask need,
				   const SiftDvDeltaEntry *prefix, uint32 total, SiftDvDeltaEntry *out)
{
	DvPrefix cursor = {.entry = prefix};
	const SiftScopeRows prior = prefix != NULL ? sift_f2s_dv_entry_rows(prefix) : (SiftScopeRows) {0};
	const uint32 cap = Min(total, SIFT_GRANULE_ROWS);
	uint16	   *missing = palloc_array(uint16, cap);
	int		   *matches = palloc_array(int, cap);

	for (int d = 0; d < dv->ndirty; d++)
	{
		const uint32 g = dv->gran[d].granule_id;
		const uint16 *rows;
		const uint32 ng = sift_f2s_granule_gone(p, s, g, &rows);
		SiftScopeRows r = {.want_filter = p->meta_excl_covered,.has_need = true,.need = need};
		uint32		nmissing = 0;

		for (uint32 i = 0; i < ng; i++)
		{
			matches[i] = prefix_row(&cursor, row_key(g, rows[i]));
			if (matches[i] == DV_ROW_MISSING)
				missing[nmissing++] = rows[i];
		}
		if (nmissing > 0)
		{
			MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));

			SIFT_XS_ADD(dv_rows_decoded, nmissing);
			sift_f2s_decode_rows(p, s, g, missing, nmissing, false, &r);
			MemoryContextSwitchTo(old);
		}
		for (uint32 i = 0, j = 0; i < ng; i++)
		{
			const int match = matches[i];
			bool		include = match >= 0;

			if (match >= 0)
				copy_dv_row(out, &prior, match);
			else if (match == DV_ROW_MISSING)
			{
				include = !r.member_null[j] && (r.excluded == NULL || !r.excluded[j]);
				if (include)
					copy_dv_row(out, &r, j);
				j++;
			}
			if (out->selected != NULL)
				out->selected[out->nselected++] = row_key(g, rows[i]) | include;
		}
	}
}
