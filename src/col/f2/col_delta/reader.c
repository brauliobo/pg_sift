#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/col_delta/idx.h"
#include "table/f2/col_delta/col_delta.h"

static void
delta_open(SiftDeltaReader *r, const void *baseline)
{
	sift_phase_visit(sift_resource_id(col_preagg_overlay, patch_open_visits, count));
	const SiftDeltaPart *p = baseline;

	Assert(r->snapshot == p->xc->snap);
	r->position = 0;
	r->source = sift_cdi_part_map(p->rel, p->entry, p->tail, p->version, p->part, p->xc, p->observer);
}

static const void *
delta_next(SiftDeltaReader *r)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, patch_next_visits, count));
	const SiftColDeltaPartMap *map = r->source;

	return map && r->position < map->ndirty_granules ? &map->grans[r->position++] : NULL;
}

static const void *
delta_changes(const void *source, uint32 unit)
{
	sift_phase_visit(sift_resource_id(col_preagg_overlay, patch_changes_visits, count));
	return sift_col_delta_gran_map(source, unit);
}

static void
delta_close(SiftDeltaReader *r)
{
	sift_phase_visit(sift_resource_id(col_preagg_overlay, patch_close_visits, count));
	sift_col_delta_part_map_free(r->source);
}

const SiftDeltaOps sift_f2_delta_ops = {
	.open = delta_open,
	.next = delta_next,
	.changes = delta_changes,
	.close = delta_close,
	.writer = &sift_delta_writer
};
