#include "postgres.h"
#include "utils/builtins.h"
#include "utils/numeric.h"
#include "core/cpu.h"
#include "agg/gen/gen.h"
#include "catalog/pg_aggregate.h"
#include "agg/distinct/ffi.h"
#include "core/test_phase.h"
#include "core/ffi.h"

extern void *sift_du_counters(void);

void *
sift_du_counters(void)
{
#ifdef SIFT_TESTING
	return &sift_du_stats;
#else
	return NULL;
#endif
}

extern int sift_active_simd(void);

int
sift_active_simd(void)
{
	return sift_cpu.active;
}

extern uint32 sift_distinct_varlena(Datum d, bool trim, void **data, void **copy);

uint32
sift_distinct_varlena(Datum d, bool trim, void **data, void **copy)
{
	struct varlena *v = PG_DETOAST_DATUM_PACKED(d);
	int			len = VARSIZE_ANY_EXHDR(v);

	*data = VARDATA_ANY(v);
	*copy = (Pointer) v != DatumGetPointer(d) ? v : NULL;
	return trim ? bpchartruelen(*data, len) : len;
}

extern void *sift_distinct_wire(Datum d, void **data, uint32 *len);

void *
sift_distinct_wire(Datum d, void **data, uint32 *len)
{
	bytea	   *wire = DatumGetByteaP(DirectFunctionCall1(numeric_send, d));

	memset(VARDATA(wire) + 6, 0, sizeof(uint16));
	*data = VARDATA(wire);
	*len = VARSIZE(wire) - VARHDRSZ;
	return wire;
}

extern int sift_distinct_decimal(Datum d, char **text);

int
sift_distinct_decimal(Datum d, char **text)
{
	Numeric		num = DatumGetNumeric(d);

	if (numeric_is_nan(num))
		return 1;
	if (numeric_is_inf(num))
		return DatumGetBool(DirectFunctionCall2(numeric_lt, d, NumericGetDatum(int64_to_numeric(0)))) ? 3 : 2;
	*text = DatumGetCString(DirectFunctionCall1(numeric_out, d));
	return 0;
}

extern void sift_tourn_note_frontier(void);

void
sift_tourn_note_frontier(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_frontier, tourn_page_frontier_visits, count));
}

extern void sift_tourn_note_push(void);

void
sift_tourn_note_push(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_execute, tourn_push_visits, count));
}

extern void sift_tourn_note_tokens(uint64 count);

void
sift_tourn_note_tokens(uint64 count)
{
	sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), count);
}

extern void sift_tourn_note_add(void);

void
sift_tourn_note_add(void)
{
	sift_phase_visit(sift_resource_id(agg_topn_winners, win_add_visits, count));
}

extern void sift_tourn_note_winners(uint64 count);

void
sift_tourn_note_winners(uint64 count)
{
	sift_progress_value(sift_resource_id(agg_topn_f2_expand, winners_rows, rows), count);
}

extern void sift_tourn_note_finish(uint64 tokens, uint64 winners);

void
sift_tourn_note_finish(uint64 tokens, uint64 winners)
{
	sift_tourn_note_tokens(tokens);
	sift_tourn_note_winners(winners);
	sift_progress_pass(SIFT_PHASE_agg_topn_f2_expand);
}

extern bool sift_ordered_eligible(const Aggref *ar);

bool
sift_ordered_eligible(const Aggref *ar)
{
	if (ar->aggkind == AGGKIND_HYPOTHETICAL)
	{
		if (list_length(ar->aggorder) != list_length(ar->args))
			return false;
	}
	else if (ar->aggkind != AGGKIND_ORDERED_SET || list_length(ar->aggorder) != 1 || list_length(ar->args) != 1)
		return false;
	foreach_node(SortGroupClause, sc, ar->aggorder)
		if (!OidIsValid(sc->sortop))
			return false;
	return true;
}

extern bool sift_ordered_hypothetical(const AggGenAgg *agg);

bool
sift_ordered_hypothetical(const AggGenAgg *agg)
{
	return agg->hyp;
}
