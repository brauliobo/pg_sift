#ifndef SIFT_MAINT_OPTIONS_H
#define SIFT_MAINT_OPTIONS_H

#include "access/reloptions.h"
#include "utils/rel.h"
#include "core/sift.h"

#define SIFT_MAINT_RELOPTS \
	{"maintenance_enabled", RELOPT_TYPE_BOOL, offsetof(SiftMaintOptions, enabled)}, \
	{"maintenance_cost_delay", RELOPT_TYPE_INT, offsetof(SiftMaintOptions, delay)}, \
	{"maintenance_wal_rate", RELOPT_TYPE_INT, offsetof(SiftMaintOptions, wal_rate)}

static inline const SiftMaintOptions *
sift_maint_options(Relation rel)
{
	static const SiftMaintOptions defaults = {.enabled = true, .delay = -1, .wal_rate = -1};

	return rel->rd_rel->relkind == RELKIND_INDEX && rel->rd_options != NULL ?
		(const SiftMaintOptions *) rel->rd_options : &defaults;
}

extern void sift_maint_register_options(relopt_kind kind);
extern bool sift_maint_worker_options(Relation rel);
extern int sift_maintenance_work_mem;
extern int sift_maint_set_slice_kb(int kb);
extern int sift_derived_refresh_delay;
extern int sift_derived_refresh_threshold;
extern double sift_derived_refresh_scale_factor;

#endif
