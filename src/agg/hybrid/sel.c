/*
 * agg/hybrid/sel.c - per-granule snapshot-qualified selection composition (agg/hybrid/sel.h).
 */
#include "core/host.h"

#include "agg/hybrid/sel.h"

static uint64
tail_mask(uint32 nrows, uint32 word)
{
	const uint32 rem = nrows - word * 64;

	return rem >= 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << rem) - 1;
}

static uint32
collect_offsets(uint16 *dst, uint32 cap, uint32 word_idx, uint64 bits)
{
	uint32		n = 0;

	while (bits != 0 && n < cap)
	{
		dst[n++] = (uint16) (word_idx * 64 + (uint32) __builtin_ctzll(bits));
		bits &= bits - 1;
	}
	return n;
}

void
sift_granule_sel_compose(SiftGranuleSel *out, uint32 nrows,
						 const uint64 *live, const uint64 *maybe,
						 const uint64 *scope_mask, const uint64 *text_mask,
						 bool snapshot_exact, bool derived_ok,
						 uint64 *out_live)
{
	const uint32 words = (nrows + 63) / 64;
	const uint32 sparse_cap = Min((uint32) SIFT_GSEL_SPARSE_MAX, Max(nrows / 8, (uint32) 1));
	uint32		nselected = 0;
	uint32		nscope = 0;
	uint32		ntext = 0;
	bool		has_maybe = false;

	memset(out, 0, sizeof(*out));
	out->nrows = nrows;
	out->snapshot_exact = snapshot_exact;
	if (nrows == 0)
	{
		out->kind = SIFT_GSEL_EMPTY;
		out->scope_covered = true;
		out->pred_covered = true;
		out->text_covered = true;
		return;
	}

	for (uint32 w = 0; w < words; w++)
	{
		const uint64 valid = tail_mask(nrows, w);
		const uint64 lv = (live != NULL ? live[w] : valid) & valid;
		const uint64 sc = (scope_mask != NULL ? scope_mask[w] : valid) & valid;
		const uint64 tx = (text_mask != NULL ? text_mask[w] : valid) & valid;
		const uint64 eff = lv & sc & tx;

		if (out_live != NULL)
			out_live[w] = eff;
		nselected += (uint32) pg_popcount64(eff);
		nscope += (uint32) pg_popcount64(sc);
		ntext += (uint32) pg_popcount64(tx);
		if (maybe != NULL && ((maybe[w] & eff) != 0))
			has_maybe = true;
	}

	out->nselected = nselected;
	out->nexcluded = nrows - nselected;
	out->scope_covered = (scope_mask == NULL || nscope == nrows);
	out->pred_covered = !has_maybe;
	out->text_covered = (text_mask == NULL || ntext == nrows);

	if (nselected == 0)
	{
		out->kind = SIFT_GSEL_EMPTY;
		return;
	}
	if (nselected == nrows && snapshot_exact && out->pred_covered &&
		out->scope_covered && out->text_covered)
	{
		out->kind = SIFT_GSEL_ALL;
		out->derived_covered = derived_ok;
		return;
	}
	if (nselected <= sparse_cap)
	{
		uint32		pos = 0;

		out->kind = SIFT_GSEL_SPARSE_SELECTED;
		for (uint32 w = 0; w < words && pos < nselected; w++)
		{
			const uint64 valid = tail_mask(nrows, w);
			const uint64 eff = out_live != NULL ? out_live[w] :
				((live != NULL ? live[w] : valid) &
				 (scope_mask != NULL ? scope_mask[w] : valid) &
				 (text_mask != NULL ? text_mask[w] : valid) & valid);

			pos += collect_offsets(out->offsets + pos, nselected - pos, w, eff);
		}
		return;
	}
	if (out->nexcluded > 0 && out->nexcluded <= sparse_cap)
	{
		uint32		pos = 0;

		out->kind = SIFT_GSEL_SPARSE_EXCLUDED;
		for (uint32 w = 0; w < words && pos < out->nexcluded; w++)
		{
			const uint64 valid = tail_mask(nrows, w);
			const uint64 eff = out_live != NULL ? out_live[w] :
				((live != NULL ? live[w] : valid) &
				 (scope_mask != NULL ? scope_mask[w] : valid) &
				 (text_mask != NULL ? text_mask[w] : valid) & valid);
			const uint64 excl = (~eff) & valid;

			pos += collect_offsets(out->offsets + pos, out->nexcluded - pos, w, excl);
		}
		return;
	}
	out->kind = SIFT_GSEL_DENSE_MIXED;
}

const char *
sift_granule_sel_kind_name(SiftGranuleSelKind kind)
{
	switch (kind)
	{
		case SIFT_GSEL_EMPTY:
			return "Empty";
		case SIFT_GSEL_ALL:
			return "All";
		case SIFT_GSEL_SPARSE_SELECTED:
			return "Sparse selected";
		case SIFT_GSEL_SPARSE_EXCLUDED:
			return "Sparse excluded";
		case SIFT_GSEL_DENSE_MIXED:
			return "Dense mixed";
	}
	return "Unknown";
}
