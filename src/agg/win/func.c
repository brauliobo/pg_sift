/*
 * agg/win/func.c - the window functions of pg_catalog the engine runs (agg/window.h), and the spec of each one of a Sift Window plan: its kind, the column of its argument, its result type.
 */
#include "postgres.h"

#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"

#include "agg/win/func.h"
#include "core/limits.h"
#include "core/float4.h"

static bool
is_value_kind(SiftWinFuncKind k)
{
	return k == SWIN_FIRST_VALUE || k == SWIN_LAST_VALUE || k == SWIN_NTH_VALUE ||
		k == SWIN_LAG || k == SWIN_LEAD || k == SWIN_COUNT;
}

static bool
is_arg_type(SiftWinFuncKind kind, const SiftAggInCol *c)
{
	if (c->type == SVEC_I32 || c->type == SVEC_I64 || c->type == SVEC_F64)
		return true;
	return is_value_kind(kind) &&
		(c->type == SVEC_BOOL || c->type == SVEC_STRVIEW || c->type == SVEC_DATUM ||
		 c->type == SVEC_NUM64 || c->type == SVEC_NUM128);
}

static int
add_arg_col(SiftAggInput *in, const Var *v, SiftWinFuncKind kind)
{
	if (is_value_kind(kind))
	{
		int			slot = sift_agg_input_add_text(in, v);

		return slot >= 0 ? slot : sift_agg_input_add_value(in, v);
	}
	return sift_agg_input_add_var(in, v);
}

static bool
lag_value(const Node *n, Oid typid, SiftVecType arg_type, SiftWinFuncSpec *fs)
{
	const Const *c = (const Const *) n;

	if (!IsA(n, Const) || c->consttype != typid)
		return false;
	if (c->constisnull)
		return true;
	if (arg_type == SVEC_NUM64 || arg_type == SVEC_NUM128)
		return false;
	fs->has_default = true;
	if (typid == FLOAT8OID)
		fs->default_val.f = DatumGetFloat8(c->constvalue);
	else if (typid == FLOAT4OID)
		fs->default_val.f = sift_f4_datum_wide(c->constvalue);
	else if (typid == BOOLOID)
		fs->default_val.i = DatumGetBool(c->constvalue) ? 1 : 0;
	else if (arg_type == SVEC_STRVIEW || arg_type == SVEC_DATUM)
	{
		int16		len;
		bool		byval;

		get_typlenbyval(typid, &len, &byval);
		fs->default_val.i = (int64) datumCopy(c->constvalue, byval, len);
	}
	else if (typid == INT2OID)
		fs->default_val.i = DatumGetInt16(c->constvalue);
	else if (typid == INT4OID || typid == DATEOID)
		fs->default_val.i = DatumGetInt32(c->constvalue);
	else
		fs->default_val.i = DatumGetInt64(c->constvalue);
	return true;
}

/* the name of a window function of pg_catalog and the kind of the engine that runs it */
static bool
kind_of(const WindowFunc *wf, SiftWinFuncKind *kind)
{
	static const struct
	{
		const char *name;
		SiftWinFuncKind kind;
	}			kinds[] = {
		{"row_number", SWIN_ROW_NUMBER}, {"rank", SWIN_RANK}, {"dense_rank", SWIN_DENSE_RANK},
		{"lag", SWIN_LAG}, {"lead", SWIN_LEAD}, {"first_value", SWIN_FIRST_VALUE},
		{"last_value", SWIN_LAST_VALUE}, {"nth_value", SWIN_NTH_VALUE},
		{"ntile", SWIN_NTILE}, {"percent_rank", SWIN_PERCENT_RANK}, {"cume_dist", SWIN_CUME_DIST},
		{"count", SWIN_COUNT}, {"sum", SWIN_SUM}, {"avg", SWIN_AVG}, {"min", SWIN_MIN}, {"max", SWIN_MAX}
	};
	const char *name;

	if (get_func_namespace(wf->winfnoid) != PG_CATALOG_NAMESPACE || (name = get_func_name(wf->winfnoid)) == NULL)
		return false;
	for (int i = 0; i < lengthof(kinds); i++)
		if (strcmp(name, kinds[i].name) == 0)
			return (*kind = kinds[i].kind, true);
	return false;
}

/* the type PostgreSQL gives the result of the function over an argument of type arg */
static Oid
result_type(SiftWinFuncKind kind, Oid arg)
{
	switch (kind)
	{
		case SWIN_ROW_NUMBER:
		case SWIN_RANK:
		case SWIN_DENSE_RANK:
		case SWIN_COUNT_STAR:
		case SWIN_COUNT:
			return INT8OID;
		case SWIN_NTILE:
			return INT4OID;
		case SWIN_PERCENT_RANK:
		case SWIN_CUME_DIST:
			return FLOAT8OID;
		case SWIN_SUM:
			return arg == INT2OID || arg == INT4OID ? INT8OID : arg == INT8OID ? NUMERICOID : FLOAT8OID;
		case SWIN_AVG:
			return arg == FLOAT8OID ? FLOAT8OID : NUMERICOID;
		default:
			return arg;
	}
}

/* the argument types of a function */
static bool
arg_type_ok(SiftWinFuncKind kind, Oid typid)
{
	if (kind == SWIN_NTILE)
		return typid == INT4OID;
	switch (typid)
	{
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case FLOAT8OID:
			return true;
		case FLOAT4OID:
			return kind != SWIN_SUM && kind != SWIN_AVG;
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			return kind != SWIN_SUM && kind != SWIN_AVG;
		default:
			return is_value_kind(kind) && (typid == BOOLOID || typid == TEXTOID || typid == VARCHAROID || typid == NUMERICOID || typid == UUIDOID);
	}
}

static bool
frame_order_free(const SiftWindowSpec *w)
{
	if (!w->has_frame)
		return true;
	return w->frame.mode != SWIN_FRAME_ROWS && w->frame.exclude == SWIN_EXCL_NONE &&
		(w->frame.start_kind == SWIN_BND_UNBOUNDED_PRECEDING || w->frame.start_kind == SWIN_BND_CURRENT_ROW) &&
		(w->frame.end_kind == SWIN_BND_CURRENT_ROW || w->frame.end_kind == SWIN_BND_UNBOUNDED_FOLLOWING);
}

bool
sift_agg_win_order_free(const SiftWindowSpec *w)
{
	const bool	f_free = frame_order_free(w);

	for (int f = 0; f < w->n_funcs; f++)
	{
		const SiftWinFuncKind k = w->funcs[f].kind;

		if (k == SWIN_RANK || k == SWIN_DENSE_RANK || k == SWIN_PERCENT_RANK || k == SWIN_CUME_DIST)
			continue;
		if (k >= SWIN_COUNT_STAR && (w->has_frame ? f_free : w->funcs[f].range_frame))
			continue;
		return false;
	}
	return true;
}

static bool
int4_arg(SiftAggInput *in, const Node *n, SiftWinFuncSpec *fs, int *slot_out)
{
	if (IsA(n, Const))
	{
		const Const *c = (const Const *) n;

		if (c->consttype != INT4OID)
			return false;
		fs->nth_const = true;
		fs->nth_null = c->constisnull;
		fs->nth_val = c->constisnull ? 0 : DatumGetInt32(c->constvalue);
		return true;
	}
	if (IsA(n, Var))
	{
		const int	slot = sift_agg_input_add_var(in, (const Var *) n);

		if (slot < 0 || in->col[slot].typid != INT4OID)
			return false;
		*slot_out = slot;
		return true;
	}
	return false;
}

bool
sift_agg_win_func_spec(SiftAggInput *in, const WindowFunc *wf, const SiftWinFrameSpec *fr, SiftAggWindowSpec *s, int f)
{
	SiftWinFuncSpec *fs = &s->win.funcs[f];
	const int	nargs = list_length(wf->args);
	SiftWinFuncKind kind;
	const bool	no_arg_kind = (nargs == 0 || wf->winstar);

	*fs = (SiftWinFuncSpec) {0};
	s->arg_slot[f] = -1;
	s->arg2_slot[f] = -1;
	if (wf->aggfilter != NULL || !kind_of(wf, &kind))
		return false;
	if (kind == SWIN_COUNT && wf->winstar)
		kind = SWIN_COUNT_STAR;
	fs->kind = kind;
	if (kind >= SWIN_COUNT_STAR || kind == SWIN_FIRST_VALUE || kind == SWIN_LAST_VALUE || kind == SWIN_NTH_VALUE)
	{
		fs->range_frame = fr->range;
		fs->rows_frame = fr->rows_frame;
		fs->frame_start = fr->frame_start;
		fs->frame_end = fr->frame_end;
	}

	if (kind == SWIN_NTILE)
	{
		if (nargs != 1 || !int4_arg(in, linitial(wf->args), fs, &s->arg_slot[f]))
			return false;
		if (!fs->nth_const)
		{
			s->arg_typid[f] = INT4OID;
			fs->arg_type = SVEC_I32;
			fs->arg_typid = INT4OID;
		}
		s->res_typid[f] = INT4OID;
		return wf->wintype == INT4OID;
	}

	if (kind == SWIN_ROW_NUMBER || kind == SWIN_RANK || kind == SWIN_DENSE_RANK ||
		kind == SWIN_PERCENT_RANK || kind == SWIN_CUME_DIST || kind == SWIN_COUNT_STAR)
	{
		if (!no_arg_kind || nargs > 0)
			return false;
		s->res_typid[f] = result_type(kind, InvalidOid);
		return wf->wintype == s->res_typid[f];
	}

	if (no_arg_kind || (kind == SWIN_NTH_VALUE ? nargs != 2 : (kind != SWIN_LAG && kind != SWIN_LEAD && nargs != 1)) || nargs > 3)
		return false;

	{
		const Node *a = linitial(wf->args);
		int			slot;

		if (!IsA(a, Var) || (slot = add_arg_col(in, (const Var *) a, kind)) < 0 || !is_arg_type(kind, &in->col[slot]))
			return false;
		s->arg_slot[f] = slot;
		s->arg_typid[f] = in->col[slot].typid;
		s->arg_scale[f] = in->col[slot].scale;
		fs->arg_type = in->col[slot].type;
		fs->arg_typid = in->col[slot].typid;
		fs->arg_scale = in->col[slot].scale;
		if (!arg_type_ok(kind, in->col[slot].typid))
			return false;
	}
	if (kind == SWIN_NTH_VALUE && !int4_arg(in, lsecond(wf->args), fs, &s->arg2_slot[f]))
		return false;
	if (kind == SWIN_LAG || kind == SWIN_LEAD)
	{
		const Const *off = nargs > 1 ? lsecond(wf->args) : NULL;

		fs->offset = 1;
		if (nargs > 1 && (!IsA(off, Const) || off->constisnull || off->consttype != INT4OID || DatumGetInt32(off->constvalue) < 0 ||
						  DatumGetInt32(off->constvalue) > sift_limit(win_offset, SIFT_WIN_MAX_OFFSET)))
			return false;
		if (nargs > 1)
			fs->offset = (uint32) DatumGetInt32(off->constvalue);
		if (nargs > 2 && !lag_value(lthird(wf->args), s->arg_typid[f], fs->arg_type, fs))
			return false;
	}
	s->res_typid[f] = result_type(kind, s->arg_typid[f]);
	return wf->wintype == s->res_typid[f];
}

SiftVecType
sift_win_result_type(const SiftWinFuncSpec *f)
{
	switch (f->kind)
	{
		case SWIN_ROW_NUMBER:
		case SWIN_RANK:
		case SWIN_DENSE_RANK:
		case SWIN_NTILE:
		case SWIN_COUNT_STAR:
		case SWIN_COUNT:
			return SVEC_I64;
		case SWIN_PERCENT_RANK:
		case SWIN_CUME_DIST:
			return SVEC_F64;
		case SWIN_SUM:
			return f->arg_type == SVEC_F64 ? SVEC_F64 : SVEC_NUM128;
		case SWIN_AVG:
			return f->arg_type == SVEC_F64 ? SVEC_F64 : SVEC_NUM128;
		default:
			return f->arg_type;
	}
}

uint32
sift_win_tail_tie_first(const SiftWinZone *zones, uint32 n)
{
	uint32		lo = 0,
				hi = n - 1;

	Assert(n >= 1);
	if (zones[n - 1].has_null)
	{
		while (lo < hi)
		{
			const uint32 mid = lo + (hi - lo) / 2;

			if (zones[mid].has_null)
				hi = mid;
			else
				lo = mid + 1;
		}
		return lo;
	}
	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (zones[mid].max >= zones[n - 1].max)
			hi = mid;
		else
			lo = mid + 1;
	}
	return lo;
}
