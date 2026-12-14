/* check-memory: allow-allocs both bitmaps hold one unit, bounded by SIFT_COL_UNIT_MAX_ROWS */
#include "postgres.h"
#include "core/bounds.h"
#include "col/f1/store_src.h"

#include "col/f1/pagg.h"
#include "col/f1/scan/int.h"

int
sift_col_unit_net_rows(const SiftColUnit *unit)
{
	ColUnit    *cu = unit->priv;

	if (cu->lane || unit_clean(cu) || !unit_pages_allvisible(cu))
		return -1;
	if (cu->live == NULL)
	{
		uint32		ndead;

		cu->live = MemoryContextAllocZero(cu->src->arena, SIFT_COL_NWORDS(unit->nrows) * sizeof(uint64));
		ndead = sift_cseg_live_dead(cu->seg, cu->u, cu->live);
		if (sift_cseg_net_has(cu->seg, cu->u, ndead))
			cu->net_dead = ndead;
	}
	return cu->net_dead ? (int) (unit->nrows - cu->net_dead) : -1;
}

uint32
sift_col_unit_net_dead(const SiftColUnit *unit)
{
	return ((ColUnit *) unit->priv)->net_dead;
}

static void
delta_open(SiftDeltaReader *r, const void *baseline)
{
	sift_phase_visit(sift_resource_id(col_delta_snapshot, reader_open_visits, count));
	SiftF1Src  *s = r->source;

	s->src = sift_f1_open_reader(s, baseline);
}

static const void *
delta_next(SiftDeltaReader *r)
{
	sift_phase_visit(sift_resource_id(col_delta_snapshot, reader_next_visits, count));
	SiftF1Src  *s = r->source;

	return s->rd->next(s->src, &s->unit) ? &s->unit : NULL;
}

static const void *
delta_changes(const void *source, uint32 unit)
{
	sift_phase_visit(sift_resource_id(col_delta_snapshot, reader_changes_visits, count));
	const SiftF1Src *s = source;
	uint64	   *bits = MemoryContextAllocZero(s->unit_cx, SIFT_COL_NWORDS(s->unit.nrow) * sizeof(uint64));

	Assert(unit == s->unit.sb);
	s->rd->live(s->src, &s->unit, bits);
	return bits;
}

static void
delta_close(SiftDeltaReader *r)
{
	SiftF1Src  *s = r->source;

	s->rd->close(s->src);
}

const SiftDeltaOps sift_f1_delta_ops = {
	.open = delta_open,
	.next = delta_next,
	.changes = delta_changes,
	.close = delta_close
};
