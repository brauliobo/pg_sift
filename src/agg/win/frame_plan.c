#include "postgres.h"

#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/parsenodes.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"

#include "agg/win/func.h"
#include "core/limits.h"

static bool
frame_off_const(const Node *n, int64 *out)
{
	const Const *c = (const Const *) n;
	int64		v;

	if (!IsA(n, Const) || c->constisnull)
		return false;
	if (c->consttype == INT8OID)
		v = DatumGetInt64(c->constvalue);
	else if (c->consttype == INT4OID)
		v = DatumGetInt32(c->constvalue);
	else
		return false;
	if (v < 0)
		return false;
	*out = v;
	return true;
}

static bool
frame_bound(int o, int unb_p, int cur, int unb_f, int off_p, int off_f, const Node *off_n,
			SiftWinBoundKind *kind, int64 *off)
{
	if (o & unb_p)
		*kind = SWIN_BND_UNBOUNDED_PRECEDING;
	else if (o & cur)
		*kind = SWIN_BND_CURRENT_ROW;
	else if (o & unb_f)
		*kind = SWIN_BND_UNBOUNDED_FOLLOWING;
	else if (o & (off_p | off_f))
	{
		*kind = (o & off_p) ? SWIN_BND_OFFSET_PRECEDING : SWIN_BND_OFFSET_FOLLOWING;
		return frame_off_const(off_n, off);
	}
	else
		return false;
	return true;
}

bool
sift_agg_win_frame(const WindowClause *wc, int *range, bool *has_frame, SiftWinFrame *fr)
{
	const int	o = wc->frameOptions;
	const int	excl = FRAMEOPTION_EXCLUDE_CURRENT_ROW | FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES;
	const int	offs = FRAMEOPTION_START_OFFSET_PRECEDING | FRAMEOPTION_START_OFFSET_FOLLOWING |
					   FRAMEOPTION_END_OFFSET_PRECEDING | FRAMEOPTION_END_OFFSET_FOLLOWING;

	*fr = (SiftWinFrame) {0};
	*range = (o & FRAMEOPTION_RANGE) != 0;
	if ((o & (FRAMEOPTION_RANGE | FRAMEOPTION_ROWS)) != 0 && (o & FRAMEOPTION_START_UNBOUNDED_PRECEDING) &&
		(o & FRAMEOPTION_END_CURRENT_ROW) && !(o & excl) && wc->startOffset == NULL && wc->endOffset == NULL)
	{
		*has_frame = false;
		return true;
	}
	if (!(o & (FRAMEOPTION_RANGE | FRAMEOPTION_ROWS | FRAMEOPTION_GROUPS)) ||
		(*range && ((o & offs) || wc->startOffset != NULL || wc->endOffset != NULL)))
		return false;
	*has_frame = true;
	fr->mode = (o & FRAMEOPTION_ROWS) ? SWIN_FRAME_ROWS : (o & FRAMEOPTION_GROUPS) ? SWIN_FRAME_GROUPS : SWIN_FRAME_RANGE;
	fr->exclude = (o & FRAMEOPTION_EXCLUDE_CURRENT_ROW) ? SWIN_EXCL_CURRENT_ROW :
				  (o & FRAMEOPTION_EXCLUDE_GROUP) ? SWIN_EXCL_GROUP :
				  (o & FRAMEOPTION_EXCLUDE_TIES) ? SWIN_EXCL_TIES : SWIN_EXCL_NONE;
	return frame_bound(o, FRAMEOPTION_START_UNBOUNDED_PRECEDING, FRAMEOPTION_START_CURRENT_ROW, FRAMEOPTION_START_UNBOUNDED_FOLLOWING,
					   FRAMEOPTION_START_OFFSET_PRECEDING, FRAMEOPTION_START_OFFSET_FOLLOWING, wc->startOffset, &fr->start_kind, &fr->start_off) &&
		   frame_bound(o, FRAMEOPTION_END_UNBOUNDED_PRECEDING, FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_UNBOUNDED_FOLLOWING,
					   FRAMEOPTION_END_OFFSET_PRECEDING, FRAMEOPTION_END_OFFSET_FOLLOWING, wc->endOffset, &fr->end_kind, &fr->end_off);
}

/* A count in a run condition: an int4 or int8 constant, or an external parameter of those types (its value is that of the execution) */
static int32
signed_offset(SiftWinBoundKind kind, int64 offset)
{
	return kind == SWIN_BND_OFFSET_PRECEDING ? -(int32) offset : (int32) offset;
}

bool
sift_agg_win_rolling_frame(const WindowClause *wc, SiftWinFrameSpec *out)
{
	SiftWinFrame fr;
	bool custom;
	int range;
	const int32 limit = (int32) sift_limit(win_offset, SIFT_WIN_MAX_OFFSET);

	if (!sift_agg_win_frame(wc, &range, &custom, &fr))
		return false;
	*out = (SiftWinFrameSpec) {.range = range};
	if (!custom)
		return true;
	if (fr.mode != SWIN_FRAME_ROWS || fr.exclude != SWIN_EXCL_NONE ||
		fr.start_kind == SWIN_BND_UNBOUNDED_PRECEDING || fr.end_kind == SWIN_BND_UNBOUNDED_FOLLOWING ||
		fr.start_off > limit || fr.end_off > limit)
		return false;
	out->rows_frame = true;
	out->frame_start = signed_offset(fr.start_kind, fr.start_off);
	out->frame_end = signed_offset(fr.end_kind, fr.end_off);
	return true;
}

static bool
clause_prefix_of(const List *pref, const List *full)
{
	if (list_length(pref) > list_length(full))
		return false;
	for (int i = 0; i < list_length(pref); i++)
		if (!equal(list_nth(pref, i), list_nth(full, i)))
			return false;
	return true;
}

static bool
wc_prefix_funcs_ok(const WindowClause *wc, const List *target_exprs)
{
	const bool	rows_frame = (wc->frameOptions & FRAMEOPTION_ROWS) != 0;

	if (wc->orderClause == NIL)
		return false;
	foreach_ptr(Node, e, pull_var_clause((Node *) target_exprs, PVC_INCLUDE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))
	{
		const WindowFunc *wf;
		const char *name;

		if (!IsA(e, WindowFunc) || ((const WindowFunc *) e)->winref != wc->winref)
			continue;
		wf = (const WindowFunc *) e;
		name = get_func_namespace(wf->winfnoid) == PG_CATALOG_NAMESPACE ? get_func_name(wf->winfnoid) : NULL;
		if (name == NULL)
			return false;
		if (strcmp(name, "rank") == 0 || strcmp(name, "dense_rank") == 0 ||
			strcmp(name, "percent_rank") == 0 || strcmp(name, "cume_dist") == 0)
			return false;
		if (!rows_frame && strcmp(name, "row_number") != 0 && strcmp(name, "lag") != 0 && strcmp(name, "lead") != 0)
			return false;
	}
	return true;
}

bool
sift_agg_win_compatible_order(const List *wcs, const List *target_exprs, const WindowClause **best_out)
{
	const WindowClause *best = linitial(wcs);

	foreach_node(WindowClause, wc, (List *) wcs)
		if (list_length(wc->orderClause) > list_length(best->orderClause))
			best = wc;
	foreach_node(WindowClause, wc, (List *) wcs)
	{
		if (!equal(wc->partitionClause, best->partitionClause) || !clause_prefix_of(wc->orderClause, best->orderClause))
			return false;
		if (list_length(wc->orderClause) < list_length(best->orderClause) && !wc_prefix_funcs_ok(wc, target_exprs))
			return false;
	}
	*best_out = best;
	return true;
}
