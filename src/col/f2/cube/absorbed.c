/*
 * col/f2/cube/absorbed.c - the deleted rows and column deltas a summary already counts (SEC_SCOPE_ABSORBED).
 */
/* check-memory: allow-allocs the arrays follow the absorbed rows of one summary, 2 bytes a deleted row of its parts, as its own section holds them */
#include "postgres.h"

#include "col/f2/cube/absorbed.h"
#include "core/granule_rows.h"
#include "core/bounds.h"
#include "core/f2/col_delta/col_delta.h"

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

static int
cell_cmp(const SiftScopeAbsorbedCell *a, const SiftScopeAbsorbedCell *b)
{
	if (a->granule != b->granule)
		return a->granule < b->granule ? -1 : 1;
	if (a->attnum != b->attnum)
		return a->attnum < b->attnum ? -1 : 1;
	return a->row < b->row ? -1 : a->row > b->row;
}

uint64
sift_scope_absorbed_cell_digest(const SiftScopeAbsorbedCell *c)
{
	return sift_col_delta_cell_digest(c->granule, c->row, c->attnum, c->flags, c->val);
}

/* The cells of a part, in order, sum to its digest */
static void
check_part(const SiftScopeAbsorbed *a, uint32 i)
{
	const SiftScopeAbsorbedDelta *d = &a->deltas[i];
	uint64		digest = 0;

	sift_phase_visit(sift_resource_id(scope_read_overlay, check_part_visits, count));
	if (d->n == 0 || d->off != (i > 0 ? a->deltas[i - 1].off + a->deltas[i - 1].n : 0) || d->off + d->n > a->ncells ||
		(i > 0 && d->part_gen <= a->deltas[i - 1].part_gen))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed column deltas of part %u are out of order", i));
	for (uint64 k = d->off; k < d->off + d->n; k++)
	{
		if (k > d->off && cell_cmp(&a->cells[k - 1], &a->cells[k]) >= 0)
			SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed cells of part %u are out of order", i));
		digest += sift_scope_absorbed_cell_digest(&a->cells[k]);
	}
	if (digest != d->digest)
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed cells of part %u do not sum to its digest", i));
}

static void
read_deltas(const SiftScopeSection *sec, uint64 at, SiftScopeAbsorbed *out)
{
	SiftScopeAbsorbedDeltasHdr h = {0};
	uint64		parts_at = at + sizeof(h);

	sift_phase_visit(sift_resource_id(scope_read_overlay, read_deltas_visits, count));
	if (sec->len >= at + sizeof(h))
		sift_scope_bytes_read(sec, at, sizeof(h), &h);
	if (h.magic != SIFT_SCOPE_ABSORBED_DELTAS_MAGIC || !FullTransactionIdIsValid(h.seen) || h.ncells > sec->len ||
		sec->len != parts_at + (uint64) h.nparts * sizeof(SiftScopeAbsorbedDelta) + h.ncells * sizeof(SiftScopeAbsorbedCell))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed column deltas of %llu bytes", (unsigned long long) (sec->len - at)));
	out->seen = h.seen;
	out->ndeltas = h.nparts;
	out->ncells = h.ncells;
	out->deltas = palloc_array(SiftScopeAbsorbedDelta, Max(h.nparts, 1));
	out->cells = palloc_array(SiftScopeAbsorbedCell, Max(h.ncells, 1));
	sift_scope_bytes_read(sec, parts_at, (uint64) h.nparts * sizeof(*out->deltas), out->deltas);
	sift_scope_bytes_read(sec, parts_at + (uint64) h.nparts * sizeof(*out->deltas), h.ncells * sizeof(*out->cells), out->cells);
	for (uint32 i = 0; i < h.nparts; i++)
		check_part(out, i);
	if (h.nparts > 0 && out->deltas[h.nparts - 1].off + out->deltas[h.nparts - 1].n != h.ncells)
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed cells of %llu belong to no part", (unsigned long long) h.ncells));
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
	if (sec->len < sizeof(h) || h.magic != SIFT_SCOPE_ABSORBED_MAGIC || h.nrows < h.nentries ||
		h.nrows > (uint64) h.nentries * SIFT_GRANULE_ROWS || sec->len < body || (h.nentries == 0 && sec->len < TYPEALIGN(8, body) + sizeof(SiftScopeAbsorbedDeltasHdr)))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: absorbed rows section of %llu bytes", (unsigned long long) sec->len));
	if (sec->len >= TYPEALIGN(8, body) + 8)
		read_deltas(sec, TYPEALIGN(8, body), out);
	out->nentries = h.nentries;
	out->nrows = h.nrows;
	out->ent = palloc_array(SiftScopeAbsorbedEnt, Max(h.nentries, 1));
	out->rows = palloc_array(uint16, Max(h.nrows, 1));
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
	if (!FullTransactionIdIsValid(a->seen))
		return;
	sift_scope_write(out, &(SiftScopeAbsorbedDeltasHdr) {SIFT_SCOPE_ABSORBED_DELTAS_MAGIC, a->ndeltas, a->seen, a->ncells}, sizeof(SiftScopeAbsorbedDeltasHdr));
	sift_scope_write(out, a->deltas, (uint64) a->ndeltas * sizeof(*a->deltas));
	sift_scope_write(out, a->cells, a->ncells * sizeof(*a->cells));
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
	w = 0;
	rw = 0;
	for (uint32 i = 0; i < a->ndeltas; i++)
	{
		SiftScopeAbsorbedDelta d = a->deltas[i];

		if (!keep(arg, d.part_gen))
			continue;
		memmove(a->cells + rw, a->cells + d.off, d.n * sizeof(*a->cells));
		d.off = rw;
		rw += d.n;
		a->deltas[w++] = d;
	}
	a->ndeltas = w;
	a->ncells = rw;
}

static uint32
delta_lower(const SiftScopeAbsorbed *a, uint64 part_gen)
{
	uint32		lo = 0,
				hi = a->ndeltas;

	sift_phase_visit(sift_resource_id(scope_read_overlay, delta_lower_visits, count));
	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (a->deltas[mid].part_gen < part_gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

const SiftScopeAbsorbedDelta *
sift_scope_absorbed_delta(const SiftScopeAbsorbed *a, uint64 part_gen)
{
	const uint32 i = a != NULL ? delta_lower(a, part_gen) : 0;

	return a != NULL && i < a->ndeltas && a->deltas[i].part_gen == part_gen ? &a->deltas[i] : NULL;
}

/* The cubes count cells (n of them, in order) of the part: none when n is 0 */
void
sift_scope_absorbed_set_cells(SiftScopeAbsorbed *a, uint64 part_gen, const SiftScopeAbsorbedCell *cells, uint64 n)
{
	const uint32 i = delta_lower(a, part_gen);
	const bool	have = i < a->ndeltas && a->deltas[i].part_gen == part_gen;
	const uint64 at = have ? a->deltas[i].off : i < a->ndeltas ? a->deltas[i].off : a->ncells;
	const uint64 had = have ? a->deltas[i].n : 0;
	uint64		digest = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, set_cells_visits, count));
	for (uint64 k = 0; k < n; k++)
		digest += sift_scope_absorbed_cell_digest(&cells[k]);
	if (n > had)
		a->cells = a->cells == NULL ? palloc_array(SiftScopeAbsorbedCell, n) : repalloc_array(a->cells, SiftScopeAbsorbedCell, a->ncells + n - had);
	memmove(a->cells + at + n, a->cells + at + had, (a->ncells - at - had) * sizeof(*a->cells));
	memcpy(a->cells + at, cells, n * sizeof(*cells));
	a->ncells = a->ncells - had + n;
	if (have && n == 0)
		memmove(a->deltas + i, a->deltas + i + 1, (--a->ndeltas - i) * sizeof(*a->deltas));
	else if (!have && n > 0)
	{
		a->deltas = a->deltas == NULL ? palloc_array(SiftScopeAbsorbedDelta, 1) : repalloc_array(a->deltas, SiftScopeAbsorbedDelta, a->ndeltas + 1);
		memmove(a->deltas + i + 1, a->deltas + i, (a->ndeltas - i) * sizeof(*a->deltas));
		a->ndeltas++;
	}
	if (n > 0)
		a->deltas[i] = (SiftScopeAbsorbedDelta) {part_gen, digest, at, n};
	for (uint32 k = i + (n > 0); k < a->ndeltas; k++)
		a->deltas[k].off = a->deltas[k].off - had + n;
}

/* The cells the cubes count of a granule of the part, by (attnum, row) */
const SiftScopeAbsorbedCell *
sift_scope_absorbed_cells(const SiftScopeAbsorbed *a, uint64 part_gen, uint32 granule, uint32 *n)
{
	const SiftScopeAbsorbedDelta *d = sift_scope_absorbed_delta(a, part_gen);
	uint64		lo,
				hi,
				end;

	sift_phase_visit(sift_resource_id(scope_read_overlay, scope_absorbed_cells_visits, count));
	*n = 0;
	if (d == NULL)
		return NULL;
	lo = d->off;
	hi = d->off + d->n;
	while (lo < hi)
	{
		const uint64 mid = lo + (hi - lo) / 2;

		if (a->cells[mid].granule < granule)
			lo = mid + 1;
		else
			hi = mid;
	}
	end = lo;
	while (end < d->off + d->n && a->cells[end].granule == granule)
		end++;
	*n = (uint32) (end - lo);
	return a->cells + lo;
}
