/*
 * col/f2/scope/absorb.c - a refresh takes the settled deletes of the parts its summary names out of the cubes (col/f2/cube/absorbed.h).
 *
 * A delete is settled when its deleter committed before every snapshot that can read the summary began: no snapshot sees the row, so the
 * summary may stop counting it. The rows it took out stay recorded until a compaction drops them from the parts.
 */
/* check-memory: allow-allocs the arrays follow the absorbed rows of one summary, 2 bytes a deleted row of its parts, as its own section holds them */
#include "postgres.h"

#include "col/f2/cube/absorbed.h"
#include "col/f2/del/delvec.h"
#include "col/f2/part/format.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/scope.h"
#include "col/granule/granule.h"
#include "core/cmp.h"
#include "core/f2/manifest/manifest.h"
#include "core/horizon.h"
#include "core/page_io.h"
#include "core/xid_cache.h"
#include "core/bounds.h"

#ifdef SIFT_TESTING
bool		sift_test_absorb_live_row = false;
#endif

/* A summary of these leaves no deleted row out: its excluded rows have a cube of their own, or its members are coded per read */
bool
sift_f2s_absorbs(uint32 smeta_flags)
{
	return (smeta_flags & (SIFT_SMETA_DUAL_EXCL | SIFT_SMETA_CODED_MEM)) == 0;
}

/*
 * The deleted rows of a part the summary counts that no snapshot sees: a deletion vector whose deleters all committed before horizon. None
 * while the cluster writes no Format 2.4 extension a library that would subtract them again could not read.
 */
uint64
sift_f2s_absorbable_rows(const SiftPartDesc *d, const SiftScopeAbsorbed *a, FullTransactionId horizon)
{
	if (!sift_f24_ext_write_allowed() || d->dv_blk == InvalidBlockNumber || !(d->flags & SIFT_PART_FLAG_DV_SETTLED) || !FullTransactionIdPrecedes(d->dv_max_xid, horizon))
		return 0;
	return d->ndead - Min(d->ndead, sift_scope_absorbed_span_rows(a, d->part_gen, 0, UINT32_MAX));
}

static bool
kept_gen(void *arg, uint64 part_gen)
{
	const SiftF2PartDiff *diff = arg;
	const uint32 at = sift_u64_lower_bound(diff->retired, diff->nretired, part_gen);

	return at == diff->nretired || diff->retired[at] != part_gen;
}

static bool
settled(const SiftDvXmaxEntry *x, SiftXidHorizonCache *hc)
{
	return x == NULL || !TransactionIdIsValid(x->xmax) || sift_xid_horizon_status(hc, x->xmax) == SIFT_H_COMMITTED_OLD;
}

static void
add_hit(SiftScopeRowHits *hits, int64 member, uint32 granule)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, add_hit_visits, count));
	if (hits->n == hits->cap)
	{
		hits->cap = Max(hits->cap * 2, 16U);
		hits->v = hits->v == NULL ? palloc_array(SiftScopeRowHit, hits->cap) : repalloc_array(hits->v, SiftScopeRowHit, hits->cap);
	}
	hits->v[hits->n++] = (SiftScopeRowHit) {member, granule};
}

#ifdef SIFT_TESTING
/* sift.test_absorb_live_row: rows (ascending, n of them) also takes the first live row of the granule */
static uint32
with_live_row(const SiftDvGran *dg, uint16 *rows, uint32 n)
{
	uint16		live = 0;
	uint32		at = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, with_live_row_visits, count));
	for (int i = 0; i < dg->ndead && dg->rows[i] == live; i++)
		live++;
	while (at < n && rows[at] < live)
		at++;
	memmove(rows + at + 1, rows + at, (n - at) * sizeof(*rows));
	rows[at] = live;
	return n + 1;
}
#endif

/* The settled deletes of granule g of s the summary still counts, ascending */
static uint32
fresh_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftXidHorizonCache *hc, uint16 *out)
{
	const SiftDvGran *dg = sift_f2s_slot_dv(p, s, g);
	uint32		na,
				n = 0;
	const uint16 *a;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, fresh_rows_visits, count));
	if (dg == NULL)
		return 0;
	a = sift_scope_absorbed_rows(p->absorbed_old, s->part_gen, g, &na);
	for (int i = 0, j = 0; i < dg->ndead; i++)
	{
		while ((uint32) j < na && a[j] < dg->rows[i])
			j++;
		if (((uint32) j == na || a[j] != dg->rows[i]) && settled(dg->xmax != NULL ? &dg->xmax[i] : NULL, hc))
			out[n++] = dg->rows[i];
	}
#ifdef SIFT_TESTING
	if (n > 0 && sift_test_absorb_live_row)
		n = with_live_row(dg, out, n);
#endif
	return n;
}

/*
 * The rows the summary a refresh writes leaves out: those the old one leaves out of the parts diff keeps, and the settled deletes of the
 * loaded parts; hits gets the member and global granule of each row it adds, so the keys that own them repair those granules (ascending).
 * NULL when it leaves none out.
 */
SiftScopeAbsorbed *
sift_f2s_absorb(SiftF2ScopeParts *p, Relation rel, const SiftF2PartDiff *diff, SiftScopeRowHits *hits)
{
	SiftScopeAbsorbed *a = palloc0(sizeof(*a));
	const FullTransactionId horizon = sift_horizon(rel);
	SiftXidHorizonCache hc;
	uint16	   *rows = palloc_array(uint16, SIFT_GRANULE_ROWS);

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, f2s_absorb_visits, count));
	if (p->absorbed_old != NULL)
	{
		a->nentries = p->absorbed_old->nentries;
		a->nrows = p->absorbed_old->nrows;
		a->ent = palloc_array(SiftScopeAbsorbedEnt, a->nentries);
		a->rows = palloc_array(uint16, a->nrows);
		memcpy(a->ent, p->absorbed_old->ent, a->nentries * sizeof(*a->ent));
		memcpy(a->rows, p->absorbed_old->rows, a->nrows * sizeof(*a->rows));
		sift_scope_absorbed_keep(a, kept_gen, (void *) diff);
	}
	sift_xid_horizon_init(&hc, horizon);
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];

		if (s->part_gen == 0 || s->pruned || sift_f2s_absorbable_rows(&s->d, p->absorbed_old, horizon) == 0)
			continue;
		for (uint32 g = s->phys_first; g < s->phys_first + s->ng; g++)
		{
			const uint32 n = fresh_rows(p, s, g, &hc, rows);
			SiftScopeRows r = {0};

			if (n == 0)
				continue;
			sift_f2s_decode_rows(p, s, g, rows, n, true, &r);
			for (uint32 k = 0; k < r.n; k++)
				if (r.member_null == NULL || !r.member_null[k])
					add_hit(hits, r.member[k], s->base + (g - s->phys_first));
			sift_scope_absorbed_add(a, s->part_gen, g, rows, n);
		}
	}
	pfree(rows);
	if (hits->n > 1)
		qsort(hits->v, hits->n, sizeof(*hits->v), sift_scope_row_hit_cmp);
	if (a->nentries > 0)
		return a;
	pfree(a);
	return NULL;
}

typedef struct AbsorbedPart
{
	uint64		gen;
	bool		found;
	SiftPartDesc desc;
	uint32		part_id;
} AbsorbedPart;

typedef struct AbsorbedParts
{
	AbsorbedPart *v;
	uint32		n;
} AbsorbedParts;

static bool
find_absorbed_parts(Relation base, const SiftPartitionEntry *entry, void *arg)
{
	AbsorbedParts *ps = arg;
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(base, entry, &np);

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, find_absorbed_parts_visits, count));
	for (int j = 0; j < np; j++)
		for (uint32 i = 0; i < ps->n; i++)
			if (ps->v[i].gen == parts[j].part_gen)
				ps->v[i] = (AbsorbedPart) {parts[j].part_gen, true, parts[j], (uint32) entry->part_id};
	pfree(parts);
	return false;
}

static void
verify_part_rows(Relation index, Relation base, const SiftScopeAbsorbed *a, const AbsorbedPart *bp)
{
	SiftPart   *part = sift_part_open_desc(base, &bp->desc, bp->part_id);
	const SiftGranuleDesc *dir = sift_part_granule_dir(base, part);
	uint16	   *grows = palloc_array(uint16, Max(part->hdr.ngranules, 1));
	SiftDv	   *dv;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, verify_part_rows_visits, count));
	for (uint32 g = 0; g < part->hdr.ngranules; g++)
		grows[g] = dir[g].nrows;
	dv = bp->desc.dv_blk != InvalidBlockNumber ? sift_dv_read(base, &bp->desc, bp->part_id, grows) : NULL;
	for (uint32 g = 0; g < part->hdr.ngranules; g++)
	{
		uint32		n;
		const uint16 *rows = sift_scope_absorbed_rows(a, bp->gen, g, &n);
		const SiftDvGran *dg = n > 0 && dv != NULL ? sift_dv_granule(dv, g) : NULL;

		for (uint32 r = 0, d = 0; r < n; r++)
		{
			while (dg != NULL && d < (uint32) dg->ndead && dg->rows[d] < rows[r])
				d++;
			if (dg == NULL || d == (uint32) dg->ndead || dg->rows[d] != rows[r])
				SIFT_SEG_CORRUPT(index, bp->gen, "The scope summary leaves out row %u of granule %u, which is not deleted.", rows[r], g);
		}
	}
	if (sift_scope_absorbed_span_rows(a, bp->gen, part->hdr.ngranules, UINT32_MAX) > 0)
		SIFT_SEG_CORRUPT(index, bp->gen, "The scope summary leaves out rows past the last granule of a part.");
	pfree(grows);
}

/* sift.check: every row the summary leaves out is a deleted row of its part; a part the base no longer has is one the next refresh drops */
void
sift_f2s_absorbed_verify(Relation index, Relation base, const SiftScopeMeta *m)
{
	SiftScopeAbsorbed a;
	AbsorbedParts ps = {0};

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, f2s_absorbed_verify_visits, count));
	sift_scope_absorbed_read(&m->absorbed, &a);
	if (a.nentries == 0)
		return;
	ps.v = palloc_array(AbsorbedPart, a.nentries);
	for (uint32 i = 0; i < a.nentries; i++)
		if (ps.n == 0 || ps.v[ps.n - 1].gen != a.ent[i].part_gen)
			ps.v[ps.n++] = (AbsorbedPart) {.gen = a.ent[i].part_gen};
	(void) sift_manifest_any_partition(base, find_absorbed_parts, &ps);
	for (uint32 i = 0; i < ps.n; i++)
		if (ps.v[i].found)
			verify_part_rows(index, base, &a, &ps.v[i]);
	pfree(ps.v);
}
