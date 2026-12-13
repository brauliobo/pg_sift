#ifndef SIFT_FSM_SORT_H
#define SIFT_FSM_SORT_H

#include "catalog/pg_operator_d.h"
#include "core/bounds.h"
#include "core/extent.h"
#include "catalog/pg_type_d.h"
#include "utils/tuplesort.h"
#include "core/memtrack.h"

static inline Tuplesortstate *
fsm_sort_begin(bool rescan)
{
	sift_phase_visit(sift_resource_id(core_fsm_reclaim, fsm_sort_begin_visits, count));
	return tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false,
								 Max(64, sift_mem_maint_kb() / 4), NULL, rescan ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
}

static inline void
fsm_sort_put(Tuplesortstate *sort, BlockNumber start, uint32 length)
{
	uint64		key = ((uint64) start << 32) | length;

	tuplesort_putdatum(sort, Int64GetDatum((int64) (key ^ (UINT64CONST(1) << 63))), false);
}

static inline bool
fsm_sort_next(Tuplesortstate *sort, SiftExtent *extent)
{
	Datum		d;
	bool		isnull;
	uint64		key;

	if (!tuplesort_getdatum(sort, true, false, &d, &isnull, NULL))
		return false;
	key = (uint64) DatumGetInt64(d) ^ (UINT64CONST(1) << 63);
	extent->start = key >> 32;
	extent->nblocks = (uint32) key;
	return true;
}

#endif
