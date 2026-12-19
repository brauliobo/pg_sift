/*
 * col/f2/cube/absorbed.c - the deleted rows a summary no longer counts (SEC_SCOPE_ABSORBED).
 */
/* check-memory: allow-allocs the arrays follow the absorbed rows of one summary, 2 bytes a deleted row of its parts, as its own section holds them */
#include "postgres.h"

#include "col/f2/cube/absorbed.h"
#include "core/granule_rows.h"
#include "core/bounds.h"

static int
ent_cmp(uint64 gen, uint32 g, const SiftScopeAbsorbedEnt *e)
{
	if (gen != e->part_gen)
		return gen < e->part_gen ? -1 : 1;
	return g < e->granule ? -1 : g > e->granule;
}

static uint32
ent_lower(const SiftScopeAbsorbed *a, uint64 gen, uint32 g)
{
	uint32		lo = 0,
				hi = a->nentries;

	sift_phase_visit(sift_resource_id(scope_read_overlay, ent_lower_visits, count));
	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (ent_cmp(gen, g, &a->ent[mid]) > 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

void
sift_scope_absorbed_read(const SiftScopeSection *sec, SiftScopeAbsorbed *out)
{
	SiftScopeAbsorbedHdr h;
	uint64		prev_end = 0,
				body;

	sift_phase_visit(sift_resource_id(scope_read_overlay, scope_absorbed_read_visits, count));
	*out = (SiftScopeAbsorbed) {0};
	if (sec->len == 0)
		return;
	sift_scope_bytes_read(sec, 0, Min(sec->len, sizeof(h)), &h);
	body = sizeof(h) + (uint64) h.nentries * sizeof(SiftScopeAbsorbedEnt) + h.nrows * sizeof(uint16);
	if (sec->len < sizeof(h) || h.magic != SIFT_SCOPE_ABSORBED_MAGIC || h.nentries == 0 || h.nrows < h.nentries ||
		h.nrows > (uint64) h.nentries * SIFT_GRANULE_ROWS || sec->len < body || sec->len >= body + 8)
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed rows section of %llu bytes", (unsigned long long) sec->len));
	out->nentries = h.nentries;
	out->nrows = h.nrows;
	out->ent = palloc_array(SiftScopeAbsorbedEnt, h.nentries);
	out->rows = palloc_array(uint16, h.nrows);
	sift_scope_bytes_read(sec, sizeof(h), (uint64) h.nentries * sizeof(*out->ent), out->ent);
	sift_scope_bytes_read(sec, sizeof(h) + (uint64) h.nentries * sizeof(*out->ent), h.nrows * sizeof(uint16), out->rows);
	for (uint32 i = 0; i < h.nentries; i++)
	{
		const SiftScopeAbsorbedEnt *e = &out->ent[i];

		if (e->n == 0 || e->off != prev_end || e->off + e->n > h.nrows || (i > 0 && ent_cmp(e->part_gen, e->granule, &out->ent[i - 1]) <= 0))
			SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed rows entry %u is out of order", i));
		for (uint32 r = 1; r < e->n; r++)
			if (out->rows[e->off + r] <= out->rows[e->off + r - 1])
				SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed rows of entry %u are not ascending", i));
		prev_end = e->off + e->n;
	}
}

void
sift_scope_absorbed_write(SiftScopeWrite *out, const SiftScopeAbsorbed *a)
{
	const SiftScopeAbsorbedHdr h = {SIFT_SCOPE_ABSORBED_MAGIC, a->nentries, a->nrows};

	sift_scope_write(out, &h, sizeof(h));
	sift_scope_write(out, a->ent, (uint64) a->nentries * sizeof(*a->ent));
	sift_scope_write(out, a->rows, a->nrows * sizeof(uint16));
	sift_scope_write_pad(out);
}

const uint16 *
sift_scope_absorbed_rows(const SiftScopeAbsorbed *a, uint64 part_gen, uint32 granule, uint32 *n)
{
	const uint32 i = a != NULL ? ent_lower(a, part_gen, granule) : 0;

	*n = 0;
	if (a == NULL || i >= a->nentries || ent_cmp(part_gen, granule, &a->ent[i]) != 0)
		return NULL;
	*n = a->ent[i].n;
	return a->rows + a->ent[i].off;
}

/* The rows held for granules [first, first + count) of a part */
uint64
sift_scope_absorbed_span_rows(const SiftScopeAbsorbed *a, uint64 part_gen, uint32 first, uint32 count)
{
	const uint64 end = (uint64) first + count;
	uint64		total = 0;

	sift_phase_visit(sift_resource_id(scope_read_overlay, scope_absorbed_span_rows_visits, count));
	for (uint32 i = a != NULL ? ent_lower(a, part_gen, first) : 0;
		 a != NULL && i < a->nentries && a->ent[i].part_gen == part_gen && a->ent[i].granule < end; i++)
		total += a->ent[i].n;
	return total;
}

/* Adds rows (ascending, none held yet) to the rows held for granule; entries stay in order, the rows of the others move */
void
sift_scope_absorbed_add(SiftScopeAbsorbed *a, uint64 part_gen, uint32 granule, const uint16 *rows, uint32 n)
{
	const uint32 i = ent_lower(a, part_gen, granule);
	const bool	have = i < a->nentries && ent_cmp(part_gen, granule, &a->ent[i]) == 0;
	const uint32 had = have ? a->ent[i].n : 0;
	const uint64 at = have ? a->ent[i].off : (i < a->nentries ? a->ent[i].off : a->nrows);
	uint16	   *merged;
	uint32		m = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_absorbed_add_visits, count));
	if (n == 0)
		return;
	merged = palloc_array(uint16, had + n);
	for (uint32 x = 0, y = 0; x < had || y < n;)
	{
		const uint16 *old = a->rows + at;

		if (y == n || (x < had && old[x] < rows[y]))
			merged[m++] = old[x++];
		else
		{
			Assert(x == had || old[x] != rows[y]);
			merged[m++] = rows[y++];
		}
	}
	a->rows = a->rows == NULL ? palloc_array(uint16, a->nrows + n) : repalloc_array(a->rows, uint16, a->nrows + n);
	memmove(a->rows + at + had + n, a->rows + at + had, (a->nrows - at - had) * sizeof(uint16));
	memcpy(a->rows + at, merged, m * sizeof(uint16));
	pfree(merged);
	a->nrows += n;
	if (!have)
	{
		a->ent = a->ent == NULL ? palloc_array(SiftScopeAbsorbedEnt, 1) : repalloc_array(a->ent, SiftScopeAbsorbedEnt, a->nentries + 1);
		memmove(a->ent + i + 1, a->ent + i, (a->nentries - i) * sizeof(*a->ent));
		a->ent[i] = (SiftScopeAbsorbedEnt) {part_gen, granule, 0, at};
		a->nentries++;
	}
	a->ent[i].n += n;
	for (uint32 k = i + 1; k < a->nentries; k++)
		a->ent[k].off += n;
}

/* Keeps the entries of the parts keep accepts */
void
sift_scope_absorbed_keep(SiftScopeAbsorbed *a, bool (*keep) (void *arg, uint64 part_gen), void *arg)
{
	uint32		w = 0;
	uint64		rw = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, scope_absorbed_keep_visits, count));
	for (uint32 i = 0; i < a->nentries; i++)
	{
		SiftScopeAbsorbedEnt e = a->ent[i];

		if (!keep(arg, e.part_gen))
			continue;
		memmove(a->rows + rw, a->rows + e.off, e.n * sizeof(uint16));
		e.off = rw;
		rw += e.n;
		a->ent[w++] = e;
	}
	a->nentries = w;
	a->nrows = rw;
}
