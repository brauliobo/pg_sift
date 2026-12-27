#include "postgres.h"
#include "postgres/pg_storage.h"
#include "utils/typcache.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_statistic.h"
#include "commands/defrem.h"
#include "nodes/makefuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "utils/datum.h"
#include "utils/formatting.h"
#include "utils/syscache.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "agg/engine.h"
#include "col/ffi.h"
#include "col/col.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/part/ffi.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "postgres/ffi.h"
#include "postgres/pg_plan.h"

static inline const char * sift_calendar_unit_name(int64 stride) {
	switch (stride) {
		case SIFT_DATEBIN_DAY:		return "day";
		case SIFT_DATEBIN_WEEK:		return "week";
		case SIFT_DATEBIN_QUARTER:	return "quarter";
		case SIFT_DATEBIN_YEAR:		return "year";
		default:					return "month";
	}
}

extern int sift_agg_shift_ts_safe(int64 ts, Interval iv, int64 *out);

SiftStatus sift_pg_f2agg_agg_qual_private_strategy(uint32 *w_0, uint32 w_1, uint32 w_2, int32 *s_0, bool b_0, bool b_1, bool b_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;
		Oid o1 = (Oid) w_2;
		{
			Oid			fam = (b_0) ? get_opclass_family(GetDefaultOpClass(o0, BTREE_AM_OID)) : o0;
			int			st = 0;

			st = (!b_2 && OidIsValid(fam)) ? get_op_opfamily_strategy(o1, fam) : 0, (*s_0) = (st == 0 && b_1 && OidIsValid(fam)) ? sift_agg_qual_private_strategy(o1, fam) : st, (*w_0) = fam;
		}
	); }
SiftStatus sift_pg_f2agg_agg_qual_private_strategy_30_11(uint32 *w_0, uint32 *w_1, uint32 w_2, int32 *s_0, bool *b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			o0 = (Oid) (*w_1);
		Oid o1 = (Oid) w_2;
		{
			Oid			fam = get_opclass_family(GetDefaultOpClass(o0, BTREE_AM_OID));
			int			st = 0;
			Oid			lt = o0, rt = o0;
			(*b_0) = op_in_opfamily(o1, fam) ? (get_op_opfamily_properties(o1, fam, false, &st, &lt, &rt), true) : b_1 ? ((st = sift_agg_qual_private_strategy(o1, fam)) != 0) : false, (*s_0) = st, (*w_0) = lt, (*w_1) = rt;
		}
	); }
SiftStatus sift_pg_f2agg_op_strategies(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*p_0) = sift_op_strategies(o0);
	); }
SiftStatus sift_pg_f2agg_oid_is_valid_30_13(void *p_0, void *p_1, uint32 *w_0, uint32 w_1, int32 s_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		((*w_0) = p_1 ? ((const SiftF2Store *) p_1)->opfamily[s_0] : ((Relation) p_0)->rd_opfamily[s_0 - 1], (void) ((*s_1) = OidIsValid((Oid) (*w_0)) ? get_op_opfamily_strategy(o0, (Oid) (*w_0)) : 0));
	); }
SiftStatus sift_pg_f2agg_get_opcode_30_14(void *p_0, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*w_0) = ((Relation) p_0)->rd_opcintype[0],
				  (void) ((*w_1) = get_opcode(get_opfamily_member(((Relation) p_0)->rd_opfamily[0], (Oid) (*w_0),
																  (Oid) (*w_0), BTEqualStrategyNumber))));
}
SiftStatus sift_pg_f2agg_get_opcode_30_15(uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			o0 = (Oid) w_1;

		(*w_0) = get_opcode(o0);
	); }
SiftStatus sift_pg_f2agg_datum_get_size(uint64 *u_0, uint64 *u_1, int32 s_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_1) = b_0 ? 0 : (uint64) datumGetSize((Datum) (*u_0), false, (int16) s_0) + MAXIMUM_ALIGNOF,
				  (void) ((*u_0) = (uint64) datumCopy((Datum) (*u_0), b_0, (int16) s_0)));
}
SiftStatus sift_pg_f2agg_datum_image_eq(uint64 u_0, uint64 u_1, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = datum_image_eq((Datum) u_0, (Datum) u_1, (*b_0), (int16) s_0))); }
SiftStatus sift_pg_f2agg_cstring_to_text(void *p_0, uint64 *u_0, int32 s_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*u_0) = (uint64) PointerGetDatum(b_0 ? cstring_to_text((const char *) p_0)
													  : cstring_to_text_with_len((const char *) p_0, s_0))));
}
SiftStatus sift_pg_f2agg_pg_detoast_datum_packed(void **p_0, uint64 *u_0, uint32 *w_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) (*u_0)));

				  ({
					  void *result_p0 = VARDATA_ANY(t);
					  uint32 result_w0 = (uint32) VARSIZE_ANY_EXHDR(t);
					  (*p_0) = result_p0;
					  (*u_0) = 0;
					  (*w_0) = result_w0;
					  (void) 0;
				  });
	); }
SiftStatus sift_pg_f2agg_agg_json_text_unambiguous(void **p_0, uint64 *u_0, uint32 *w_0, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(struct varlena *t = (struct varlena *) DatumGetTextPP((Datum) (*u_0));
				  char *cs = ((*b_0)) ? text_to_cstring((text *) t) : NULL;

				  ({
					  void *result_p0 = cs ? (void *) cs : (void *) VARDATA_ANY(t);
					  uint32 result_w0 = (uint32) VARSIZE_ANY_EXHDR(t);
					  bool result_b0 = (*b_0);
					  bool result_b1 = cs && sift_agg_json_text_unambiguous(cs);
					  (*b_0) = result_b0;
					  (*b_1) = result_b1;
					  (*p_0) = result_p0;
					  (*u_0) = 0;
					  (*w_0) = result_w0;
					  (void) 0;
				  });
	); }
SiftStatus sift_pg_f2agg_datum_get_interval_p(int64 *i_0, uint64 *u_0, int32 *s_0, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	const Interval *iv = DatumGetIntervalP((Datum) (*u_0));

	({
		int64 result_i0 = iv->time;
		int32 result_s0 = iv->month;
		int32 result_s1 = iv->day;
		bool result_b0 = !INTERVAL_NOT_FINITE(iv);
		(*b_0) = result_b0;
		(*i_0) = result_i0;
		(*s_0) = result_s0;
		(*s_1) = result_s1;
		(*u_0) = 0;
		(void) 0;
	});
	return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_vardata_any(void **p_0, uint32 *w_0, SiftErrBuf *err) {
	(void) (({
		void *result_p0 = (void *) VARDATA_ANY((const char *) (*p_0));
		uint32 result_w0 = (uint32) VARSIZE_ANY_EXHDR((const char *) (*p_0));
		(*p_0) = result_p0;
		(*w_0) = result_w0;
		(void) 0;
	}));
	return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_datum_get_jsonb_p(void **p_0, uint64 *u_0, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY(Jsonb *jb = DatumGetJsonbP((Datum) (*u_0)); ({
					  void *result_p0 = jb;
					  uint32 result_w0 = (uint32) VARSIZE(jb);
					  (*p_0) = result_p0;
					  (*u_0) = 0;
					  (*w_0) = result_w0;
					  (void) 0;
				  });
	); }
SiftStatus sift_pg_f2agg_vardata_any_31_8(void **p_0, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) VARDATA_ANY((const char *) (*p_0));
		uint32 result_w0 = (uint32) VARSIZE_ANY_EXHDR((const char *) (*p_0));
		(*p_0) = result_p0;
		(*w_0) = result_w0;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2agg_datum_get_array_type_p(void **p_0, void **p_1, uint64 u_0, uint32 *w_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ArrayType  *ar = DatumGetArrayTypeP((Datum) u_0);
		Oid			et = ARR_ELEMTYPE(ar);
		int16		tl;
		bool		bv;
		char		al;
		get_typlenbyvalalign(et, &tl, &bv, &al);
		(deconstruct_array(ar, et, tl, bv, al, (Datum **) p_0, (bool **) p_1, s_0), (void) ((*w_0) = et));
	); }
SiftStatus sift_pg_f2agg_store_deconstruct_array(void **p_0, void **p_1, uint64 u_0, uint32 w_1, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_store_deconstruct_array(DatumGetArrayTypeP((Datum) u_0), (Oid) w_1, (Datum **) p_0,
											   (bool **) p_1, s_0));
}
SiftStatus sift_pg_f2agg_get_typlenbyvalalign_32_2(void *p_0, uint64 *u_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			et = (Oid) w_1;
		int16		tl;
		bool		bv;
		char		al;
		get_typlenbyvalalign(et, &tl, &bv, &al);
		(void) ((*u_0) = (uint64) PointerGetDatum(construct_array((Datum *) p_0, s_0, et, tl, bv, al)));
	); }
SiftStatus sift_pg_f2agg_array_get_nitems(uint64 u_0, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*s_0) = ArrayGetNItems(ARR_NDIM(DatumGetArrayTypeP((Datum) u_0)),
										  ARR_DIMS(DatumGetArrayTypeP((Datum) u_0))),
				  (void) ((*b_0) = array_contains_nulls(DatumGetArrayTypeP((Datum) u_0))));
}
SiftStatus sift_pg_f2agg_array_create_iterator(void **p_0, uint64 u_0, uint32 w_1, int32 s_0, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ArrayMetaState m = {.element_type = (Oid) w_1, .typlen = (int16) s_0, .typbyval = b_0, .typalign = (char) s_1};

		(void) ((*p_0) = array_create_iterator(DatumGetArrayTypeP((Datum) u_0), 0, &m));
	); }
SiftStatus sift_pg_f2agg_array_iterate(void *p_0, uint64 *u_0, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum		d = 0;
		((*b_0) = array_iterate((ArrayIterator) p_0, &d, b_1), (void) ((*u_0) = (uint64) d));
	); }
SiftStatus sift_pg_f2agg_store_deconstruct_array_32_6(void **p_0, void **p_1, uint64 u_0, uint32 w_1, int32 *s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_store_deconstruct_array(DatumGetArrayTypeP((Datum) u_0), (Oid) w_1, (Datum **) p_0,
											   (bool **) p_1, s_0));
}
SiftStatus sift_pg_f2agg_datum_get_uint32(void *p_0, uint64 u_0, uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*w_0) = DatumGetUInt32(FunctionCall1Coll(
					(FmgrInfo *) p_0, OidIsValid((Oid) w_1) ? (Oid) w_1 : DEFAULT_COLLATION_OID, (Datum) u_0))));
}
SiftStatus sift_pg_f2agg_datum_get_bool(void *p_0, uint64 u_0, uint64 u_1, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = DatumGetBool(FunctionCall2Coll(
							  (FmgrInfo *) p_0, OidIsValid((Oid) w_1) ? (Oid) w_1 : DEFAULT_COLLATION_OID,
							  (Datum) u_0, (Datum) u_1))));
}
SiftStatus sift_pg_f2agg_datum_get_int32(void *p_0, uint64 u_0, uint64 u_1, uint32 w_1, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_0) = DatumGetInt32(FunctionCall2Coll(
							  (FmgrInfo *) p_0, OidIsValid((Oid) w_1) ? (Oid) w_1 : C_COLLATION_OID, (Datum) u_0,
							  (Datum) u_1))));
}
SiftStatus sift_pg_f2agg_cstring_to_text_with_len(void **p_0, uint64 *u_0, uint32 w_1, uint32 w_2, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		FmgrInfo	fl;
		text	   *arg_t = cstring_to_text_with_len((const char *) (*p_0), s_0);
		LOCAL_FCINFO(fcinfo, 1);
		Datum		res;
		fmgr_info_cxt((Oid) w_1, &fl, CurrentMemoryContext);
		InitFunctionCallInfoData(*fcinfo, &fl, 1, (Oid) w_2, NULL, NULL);
		fcinfo->args[0].value = PointerGetDatum(arg_t), fcinfo->args[0].isnull = false, res = FunctionCallInvoke(fcinfo), pfree(arg_t), (*b_0) = fcinfo->isnull;
		!fcinfo->isnull ? ((*p_0) = VARDATA_ANY(DatumGetTextPP(res)), (void) ((*u_0) = (uint64) VARSIZE_ANY_EXHDR(DatumGetTextPP(res)))) : (void) 0;
	); }
SiftStatus sift_pg_f2agg_direct_function_call1(uint64 *u_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall1(dtof, Float8GetDatum(f_0)))); }
SiftStatus sift_pg_f2agg_f4_datum(uint64 *u_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (sift_f4_datum(f_0))); }
SiftStatus sift_pg_f2agg_direct_function_call1_33_4(uint64 *u_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall1(float8_numeric, Float8GetDatum(f_0)))); }
SiftStatus sift_pg_f2agg_direct_function_call2(int64 i_1, uint64 *u_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall2(numeric_div,
														 DirectFunctionCall1(float8_numeric, Float8GetDatum(f_0)),
														 NumericGetDatum(int64_to_numeric(i_1)))));
}
SiftStatus sift_pg_f2agg_agg_scaled_numeric(int64 i_0, uint64 *u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (sift_agg_scaled_numeric((SiftI128) {.lo = (*u_0), .hi = i_0}, s_1))); }
SiftStatus sift_pg_f2agg_agg_scaled_numeric_33_4(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall2(
					  numeric_div, sift_agg_scaled_numeric((SiftI128){.lo = (*u_0), .hi = i_0}, s_1),
					  NumericGetDatum(int64_to_numeric(i_1)))));
}
SiftStatus sift_pg_f2agg_direct_function_call1_33_4_2(int64 i_0, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) i_0)))); }
SiftStatus sift_pg_f2agg_direct_function_call1_33_4_3(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall1(timestamptz_date, DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(i_0), IntervalPGetDatum(&iv))));
	); }
SiftStatus sift_pg_f2agg_direct_function_call1_33_4_4(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall1(timestamp_date, DirectFunctionCall2(date_pl_interval, DateADTGetDatum((DateADT) i_0), IntervalPGetDatum(&iv))));
	); }
SiftStatus sift_pg_f2agg_direct_function_call2_33_4(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall2(timestamptz_pl_interval, TimestampTzGetDatum(i_0), IntervalPGetDatum(&iv)));
	); }
SiftStatus sift_pg_f2agg_direct_function_call2_33_4_2(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall2(timestamptz_pl_interval, DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) i_0)), IntervalPGetDatum(&iv)));
	); }
SiftStatus sift_pg_f2agg_direct_function_call1_33_4_5(uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = (uint64) (DirectFunctionCall1(int4_numeric, Int32GetDatum(0)))); }
SiftStatus sift_pg_f2agg_direct_function_call2_33_4_3(int64 i_0, int64 i_1, uint64 *u_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Interval	iv = {.time = i_1, .day = s_2, .month = s_1};

		(*u_0) = (uint64) (DirectFunctionCall2(timestamp_pl_interval, TimestampGetDatum(i_0), IntervalPGetDatum(&iv)));
	); }
SiftStatus sift_pg_f2agg_date_to_tz(int64 *i_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = sift_date_to_tz((DateADT) (*i_0), &ovf), (*s_0) = ovf;
	); }
SiftStatus sift_pg_f2agg_date_to_ts(int64 *i_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = sift_date_to_ts((DateADT) (*i_0), &ovf), (*s_0) = ovf;
	); }
SiftStatus sift_pg_f2agg_ts_to_tz(int64 *i_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = sift_ts_to_tz((*i_0), &ovf), (*s_0) = ovf;
	); }
SiftStatus sift_pg_f2agg_datum_get_date_adt(int64 *i_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = (int64) DatumGetDateADT(DirectFunctionCall1(timestamptz_date, TimestampTzGetDatum((*i_0)))), (*s_0) = ovf;
	); }
SiftStatus sift_pg_f2agg_zone_open(int64 *i_0, int64 *i_1, int64 *i_2, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			ZoneOff    *z = zone_open(CurrentMemoryContext, session_timezone);
			zone_cover(z, (*i_0) - 2 * USECS_PER_DAY, (*i_0) + 2 * USECS_PER_DAY);
			({
				int64 result_i0 = z->n > 1 ? z->from[1] : 0;
				int64 result_i1 = z->off[0];
				int64 result_i2 = z->n > 1 ? z->off[1] : z->off[0];
				int32 result_s0 = ((*i_0) >= z->reach || z->n > 2) ? -1 : z->n;
				(*i_0) = result_i0;
				(*i_1) = result_i1;
				(*i_2) = result_i2;
				(*s_0) = result_s0;
				(void) 0;
			});
		}
	); }
SiftStatus sift_pg_f2agg_agg_shift_ts_safe(int64 *i_0, int64 i_1, int64 *i_2, int32 *s_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		int			ovf = 0;
		(*i_0) = (ovf = sift_agg_shift_ts_safe(i_1, (Interval) {.time = (*i_0), .day = s_1, .month = s_2}, i_2) ? 1 : 0, (*i_0)), (*s_0) = ovf;
	); }
SiftStatus sift_pg_f2agg_calendar_unit_name(int64 i_0, int32 s_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(if (!zone_is_utc(session_timezone)) {
		const Datum unit = CStringGetTextDatum(sift_calendar_unit_name(i_0));
		(*b_0) =
			(DatumGetDateADT(DirectFunctionCall1(
				 timestamptz_date,
				 DirectFunctionCall2(timestamptz_trunc, unit,
									 DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) s_0))))) ==
				 (DateADT) s_0 &&
			 DatumGetDateADT(DirectFunctionCall1(
				 timestamptz_date,
				 DirectFunctionCall2(timestamptz_trunc, unit,
									 DirectFunctionCall1(date_timestamptz, DateADTGetDatum((DateADT) s_1))))) ==
				 (DateADT) s_0),
		pfree(DatumGetPointer(unit));
	} else(void)((*b_0) = true);
	); }
SiftStatus sift_pg_f2agg_datum_get_jsonb_p_33_7(void **p_0, uint32 *w_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = DatumGetJsonbP(DirectFunctionCall1(jsonb_in, CStringGetDatum(b_0 ? "{}" : "null"))),
				  (void) ((*w_0) = (uint32) VARSIZE((Jsonb *) (*p_0))));
}
SiftStatus sift_pg_f2agg_numeric_int8(void *p_0, void *p_1, int64 *i_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(JsonbValue val;
	bool nerr = false;
				  (*b_0) =
					  JB_ROOT_IS_OBJECT((Jsonb *) p_0) &&
					  getKeyJsonValueFromContainer(&((Jsonb *) p_0)->root, (const char *) p_1, w_1, &val) != NULL &&
					  val.type == jbvNumeric &&
					  DatumGetInt32(DirectFunctionCall1(numeric_scale, NumericGetDatum(val.val.numeric))) == 0 &&
					  ((*i_0) = sift_numeric_int8(val.val.numeric, &nerr), !nerr);
	); }
SiftStatus sift_pg_f2agg_datum_get_bool_33_7(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = DatumGetBool(DirectFunctionCall2(jsonb_exists, JsonbPGetDatum((Jsonb *) p_0), PointerGetDatum(p_1))))); }
SiftStatus sift_pg_f2agg_datum_get_bool_33_8(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = DatumGetBool(DirectFunctionCall2(jsonb_exists, JsonbPGetDatum((Jsonb *) p_0), PointerGetDatum(p_1))))); }
SiftStatus sift_pg_f2agg_collation_deterministic(uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = (cid == C_COLLATION_OID || sift_collation_deterministic(cid));
	); }
SiftStatus sift_pg_f2agg_collate_is_c(uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = (cid == C_COLLATION_OID || sift_collate_is_c(cid));
	); }
SiftStatus sift_pg_f2agg_ctype_is_c(uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = (cid == C_COLLATION_OID || sift_ctype_is_c(cid));
	); }
SiftStatus sift_pg_f2agg_collation_ascii_lower(uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = sift_collation_ascii_lower(cid);
	); }
SiftStatus sift_pg_f2agg_str_tolower(void *p_0, void *p_1, uint32 w_1, uint32 w_2, uint32 w_3, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		{
			char	   *low = str_tolower((const char *) p_1, w_3, cid);
			(*b_0) = strlen(low) >= w_2 && memmem(low, strlen(low), p_0, w_2) != NULL, pfree(low);
		}
	); }
SiftStatus sift_pg_f2agg_text_bytes_equal(uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid			cid = (Oid) w_1;
		(*b_0) = sift_text_bytes_equal(cid);
	); }
SiftStatus sift_pg_f2agg_is_orclause(void **p_0, bool *b_0, SiftErrBuf *err) {
	const Node *n = (const Node *) (*p_0);
	(void) ((void) ((*b_0) = is_orclause(n), (*p_0) = (*b_0) ? ((const BoolExpr *) n)->args : NULL));
	return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_is_orclause_40_1(void **p_0, bool *b_0, SiftErrBuf *err) {
	const Node *n = (const Node *) (*p_0);
	(void) ((void) ((*b_0) = is_orclause(n), (*p_0) = (*b_0) ? ((const BoolExpr *) n)->args : NULL));
	return SIFT_STATUS_OK;
}
SiftStatus sift_pg_f2agg_expr_type(void *p_0, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Node *n = (const Node *) p_0;
		(void) ((void) ((*w_0) = exprType(n)));
	); }
SiftStatus sift_pg_f2agg_is_orclause_40_4(void **p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Node *n = (const Node *) (*p_0);
		(void) ((void) ((*b_0) = is_orclause(n), (*p_0) = (*b_0) ? ((const BoolExpr *) n)->args : NULL));
	); }
SiftStatus sift_pg_f2agg_predicate_implied_by(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = predicate_implied_by((*b_0) ? list_make1(p_0) : (List *) p_0, (List *) p_1, false))); }
SiftStatus sift_pg_f2agg_eval_const_expressions(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) =
					b_0 ? eval_const_expressions(NULL, (Node *) make_ands_explicit((List *) (*p_0)))
						: (Node *) make_ands_implicit(canonicalize_qual(
							  (Expr *) eval_const_expressions(NULL, (Node *) make_ands_explicit((List *) (*p_0))),
							  true))));
}
SiftStatus sift_pg_f2agg_fix_opfuncids(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(fix_opfuncids((Node *) p_0)); }
SiftStatus sift_pg_f2agg_equal_41_3(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = equal(p_0, p_1))); }
SiftStatus sift_pg_f2agg_agg_node_quiet(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_node_quiet((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_node_may_raise(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_node_may_raise((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_node_has_exec_param(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_node_has_exec_param((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_node_alone(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_node_alone((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_cells_pgexpr_ok(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_cells_pgexpr_ok((const Node *) p_0))); }
SiftStatus sift_pg_f2agg_contain_subplans(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = contain_subplans((Node *) p_0))); }
SiftStatus sift_pg_f2agg_contain_volatile_functions(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = contain_volatile_functions((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_coll_det(uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_coll_det((Oid) w_1))); }
SiftStatus sift_pg_f2agg_contain_var_clause(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = contain_var_clause((Node *) p_0))); }
SiftStatus sift_pg_f2agg_agg_date_in_range(void *p_0, int64 i_0, int64 i_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = agg_date_in_range((Node *) p_0, i_0, i_1, false, NULL, NIL))); }
SiftStatus sift_pg_f2agg_make_ands_implicit(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = make_ands_implicit(canonicalize_qual((Expr *) (*p_0), true)))); }
SiftStatus sift_pg_f2agg_search_sys_cache3(uint32 w_1, int32 s_0, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AttStatsSlot slot;
		double		days = 0.0;
		HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum((Oid) w_1), Int16GetDatum(s_0), BoolGetDatum(false));
		if (HeapTupleIsValid(tp)) {
			if (get_attstatsslot(&slot, tp, STATISTIC_KIND_HISTOGRAM, InvalidOid, ATTSTATSSLOT_VALUES))
				days = (slot.nvalues >= 2 && slot.valuetype == DATEOID)
						   ? (double) DatumGetDateADT(slot.values[slot.nvalues - 1]) -
								 (double) DatumGetDateADT(slot.values[0]) + 1.0
					   : (slot.nvalues >= 2 && (slot.valuetype == TIMESTAMPOID || slot.valuetype == TIMESTAMPTZOID))
						   ? floor((double) DatumGetTimestamp(slot.values[slot.nvalues - 1]) /
								   (double) USECS_PER_DAY) -
								 floor((double) DatumGetTimestamp(slot.values[0]) / (double) USECS_PER_DAY) + 1.0
						   : 0.0,
				free_attstatsslot(&slot);
			ReleaseSysCache(tp);
		}
		(*f_0) = days;
	); }
SiftStatus sift_pg_f2agg_tuple_desc_attr_42_1(void *p_0, void *p_1, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (TupleDescAttr(RelationGetDescr((Relation) p_0), s_0 - 1)->attnotnull) {
					Oid			hoid = RelationGetRelid((Relation) p_0);
					HeapTuple	tup;
#if PG_VERSION_NUM >= 180000
					tup = findNotNullConstraintAttnum(hoid, (AttrNumber) s_0);
					HeapTupleIsValid(tup) ? ((*b_0) = ((Form_pg_constraint) GETSTRUCT(tup))->convalidated && TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), ((Snapshot) p_1)->xmin), heap_freetuple(tup)) : (void) 0;
#else
					tup = SearchSysCache2(ATTNUM, ObjectIdGetDatum(hoid), Int16GetDatum(s_0));
					(*b_0) = TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), ((Snapshot) p_1)->xmin), ReleaseSysCache(tup);
#endif
				}
	); }

static inline uint64 ap_cut_u64(SiftCut c) { return (uint64) (uint32) c.kind | ((uint64) (uint32) c.n << 32); }

#define AP_V0(expr) ((expr), (uint64) 0)

AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, int, void *) ) fn_ptr)(x0, x1, x2, x3,
																								  x4, x5)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32_int_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, uint32, int, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u32_int_ptr,
		   (void * fn_ptr, void * x0, uint32 x1, int x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint32, int, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_ptr_bool_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, bool x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, void *, bool, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5,
																							x6))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_ptr_u32_i32_int,
		   (void *fn_ptr, void *x0, int16 x1, void *x2, uint32 x3, int32 x4, int x5, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int16, void *, uint32, int32, int)) fn_ptr)(x0, x1, x2, x3, x4, x5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_u32,
		   (void * fn_ptr, void * x0, int16 x1, uint32 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int16, uint32)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool_bool_ptr,
		   (void * fn_ptr, void * x0, bool x1, bool x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, bool, bool, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int,
		   (void * fn_ptr, void * x0, void * x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_int,
		   (void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (int)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_ptr_bool_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, bool x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int, void *, bool, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_u16_u32_u64,
		   (void *fn_ptr, void *x0, int16 x1, uint16 x2, uint32 x3, uint64 x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int16, uint16, uint32, uint64)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_ptr_int,
		   (void * fn_ptr, void * x0, void * x1, int x2, void * x3, int x4, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int, void *, int)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, int x6, void *x7, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, void *, void *, int,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_int_ptr_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void *, int, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int x4, void *x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, int, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, int x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, int, void *, void *, int,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_ptr_int_ptr,
		   (void *fn_ptr, uint32 x0, uint32 x1, int x2, void *x3, int x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(uint32, uint32, int, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_bool_u32_int_ptr_int_ptr,
		   (void * fn_ptr, uint32 x0, int x1, void * x2, int x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (uint32, int, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, int16 x4, int16 x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, void *, void *, int16, int16, void *, void *,
							 void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_i64_ptr_int,
		   (void *fn_ptr, uint32 x0, uint32 x1, int x2, int64 x3, void *x4, int x5, uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(uint32, uint32, int, int64, void *, int)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_ptr_int_i64_int,
		   (void *fn_ptr, uint32 x0, uint32 x1, int x2, void *x3, int x4, int64 x5, int x6, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(uint32, uint32, int, void *, int, int64, int)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6))
AP_PG_CALL(sift_ap_invoke_bool_u32_u32_int_ptr_int_ptr_ptr_ptr,
		   (void *fn_ptr, uint32 x0, uint32 x1, int x2, void *x3, int x4, void *x5, void *x6, void *x7, uint64 *out,
			SiftErrBuf *err),
		   *out = ((bool (*)(uint32, uint32, int, void *, int, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																								x5, x6, x7))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, int x6, void *x7, void *x8,
			void *x9, void *x10, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, void *, int, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9, x10)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, int x5, void *x6, void *x7, void *x8,
			void *x9, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, int, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_ptr_u32_ptr_int_u32_ptr_int_ptr_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, uint32 x4, void *x5, int x6, uint32 x7, void *x8,
			int x9, void *x10, bool x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, int, void *, uint32, void *, int, uint32, void *, int, void *,
								   bool, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9, x10, x11,
																  x12, x13)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_int_ptr_ptr_ptr_ptr_int_ptr_int,
		   (void *fn_ptr, void *x0, int x1, void *x2, void *x3, void *x4, void *x5, int x6, void *x7, int x8,
			uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, int, void *, void *, void *, void *, int, void *,
										   int) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_bool_bool_ptr_ptr,
		   (void * fn_ptr, void * x0, bool x1, bool x2, void * x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, bool, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_i64_ptr,
		   (void * fn_ptr, void * x0, void * x1, int64 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int64, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u64_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, uint64, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_i16_u32_i16_ptr,
		   (void *fn_ptr, void *x0, void *x1, int16 x2, uint32 x3, int16 x4, void *x5, uint64 *out,
			SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(void *, void *, int16, uint32, int16, void *)) fn_ptr)(x0, x1, x2, x3,
																									x4, x5))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, int x5, void *x6, void *x7, int x8,
			void *x9, void *x10, void *x11, void *x12, void *x13, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, int, void *, void *, int, void *, void *,
								   void *, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9, x10,
																	x11, x12, x13)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_u64,
		   (void * fn_ptr, void * x0, int x1, uint64 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int, uint64)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_bool,
		   (void * fn_ptr, bool x0, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (bool)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_int_ptr_int_offset_int,
		   (void * fn_ptr, void * x0, int x1, off_t x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, int, off_t, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_size,
		   (void * fn_ptr, void * x0, void * x1, size_t x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, size_t)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_u32_ptr_ptr,
		   (void * fn_ptr, uint32 x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, void *, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr_u64_i64_bool,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, void *x5, void *x6, uint64 x7, int64 x8,
			bool x9, uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, int, void *, void *, void *, void *, uint64, int64,
										   bool) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u64_i64_bool_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, uint64 x1, int64 x2, bool x3, bool x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, uint64, int64, bool, bool, void *,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u32_u64_i64,
		   (void * fn_ptr, void * x0, uint32 x1, uint64 x2, int64 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint32, uint64, int64)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_int_ptr_ptr_int_ptr_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, int x5, void *x6, int x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = ((bool (*)(void *, void *, int, void *, void *, int, void *, int,
							 void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8))
AP_PG_CALL(sift_ap_invoke_int_u32_u64_ptr_int_ptr,
		   (void *fn_ptr, uint32 x0, uint64 x1, void *x2, int x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(uint32, uint64, void *, int, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_bool_ptr_ptr_int_i64_ptr,
		   (void * fn_ptr, void * x0, void * x1, int x2, int64 x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, void *, int, int64, void *)) fn_ptr)(x0, x1, x2, x3, x4))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_u32,
		   (void * fn_ptr, void * x0, void * x1, int x2, uint32 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, int, uint32)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_u32,
		   (void * fn_ptr, void * x0, int x1, uint32 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int, uint32)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_size,
		   (void * fn_ptr, void * x0, void * x1, void * x2, size_t x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, void *, void *, size_t)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_i64_ptr_ptr,
		   (void * fn_ptr, void * x0, int64 x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, int64, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_u32_ptr_size_ptr_ptr,
		   (void *fn_ptr, void *x0, uint32 x1, void *x2, size_t x3, void *x4, void *x5, uint64 *out,
			SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, uint32, void *, size_t, void *, void *) ) fn_ptr)(x0, x1, x2, x3,
																									 x4, x5)))
AP_PG_CALL(sift_ap_invoke_void_ptr_u64_u64_i64,
		   (void * fn_ptr, void * x0, uint64 x1, uint64 x2, int64 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, uint64, uint64, int64)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_ptr_ptr_bool_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, bool x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = ((uint64 (*)(void *, void *, void *, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, void *x6, void *x7,
			uint64 *out, SiftErrBuf *err),
		   *out = SIFT_U64_PTR(((void *(*)(void *, void *, void *, void *, void *, void *, void *,
										   void *) ) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, int x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, void *, int, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_u32_int_int_size_int_int_f64_u64,
		   (void *fn_ptr, void *x0, void *x1, uint32 x2, int x3, int x4, size_t x5, int x6, int x7, double x8,
			uint64 x9, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, uint32, int, int, size_t, int, int, double,
								   uint64)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_ptr_bool_bool_int,
		   (void * fn_ptr, bool x0, bool x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (bool, bool, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_ptr_i16,
		   (void * fn_ptr, void * x0, int16 x1, void * x2, int16 x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int16, void *, int16)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_u32_u32_int,
		   (void * fn_ptr, uint32 x0, int x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (uint32, int)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_i16_u16_u32_u32_u32_u64,
		   (void *fn_ptr, void *x0, int x1, int16 x2, uint16 x3, uint32 x4, uint32 x5, uint32 x6, uint64 x7,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int, int16, uint16, uint32, uint32, uint32,
								   uint64)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7)))
AP_PG_CALL(sift_ap_invoke_f64_f64_f64_ptr,
		   (void * fn_ptr, double x0, double x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (double, double, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_ptr_size_size_int,
		   (void * fn_ptr, size_t x0, size_t x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (size_t, size_t, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u32_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void *, void *, void *)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_f64_u32_ptr,
		   (void * fn_ptr, uint32 x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (uint32, void *)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_f64_u32_bool_ptr_ptr,
		   (void * fn_ptr, uint32 x0, bool x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=ap_f64_u64(((double (*) (uint32, bool, void *, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_void_ptr_i64_i64,
		   (void * fn_ptr, void * x0, int64 x1, int64 x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int64, int64)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_i64_ptr_i64,
		   (void * fn_ptr, void * x0, int64 x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) ((int64 (*) (void *, int64)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, uint64 *out, SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(void *, void *, void *, void *, void *, void *)) fn_ptr)(x0, x1, x2,
																									  x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_void_ptr_i16_ptr,
		   (void * fn_ptr, void * x0, int16 x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, int16, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_ptr_i16_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, int16 x3, void *x4, void *x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = (uint64) (int64) ((int (*)(void *, void *, void *, int16, void *, void *,
											 void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6))
AP_PG_CALL(sift_ap_invoke_void_int,
		   (void * fn_ptr, int x0, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (int)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_size_int,
		   (void * fn_ptr, void * x0, size_t x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, size_t, int)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_int_u32_u32_u32_u32,
		   (void * fn_ptr, uint32 x0, uint32 x1, uint32 x2, uint32 x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, uint32, uint32, uint32)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_int_int_ptr,
		   (void * fn_ptr, int x0, int x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (int, int, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u32_u32_u32_ptr_int,
		   (void * fn_ptr, uint32 x0, uint32 x1, void * x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (uint32, uint32, void *, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_int_bool_u32_u32_u32_u32_ptr_ptr,
		   (void *fn_ptr, void *x0, int x1, int x2, bool x3, uint32 x4, uint32 x5, uint32 x6, uint32 x7, void *x8,
			void *x9, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int, int, bool, uint32, uint32, uint32, uint32, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8, x9)))
AP_PG_CALL(sift_ap_invoke_void_ptr_int_u32_u32_u32_u32_ptr,
		   (void *fn_ptr, void *x0, int x1, uint32 x2, uint32 x3, uint32 x4, uint32 x5, void *x6, uint64 *out,
			SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, int, uint32, uint32, uint32, uint32, void *)) fn_ptr)(x0, x1, x2, x3, x4,
																								 x5, x6)))
AP_PG_CALL(sift_ap_invoke_void_u32_ptr,
		   (void * fn_ptr, uint32 x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, void *)) fn_ptr)(x0, x1)))
AP_PG_CALL(sift_ap_invoke_u64_u32_ptr_u32_i32,
		   (void * fn_ptr, uint32 x0, void * x1, uint32 x2, int32 x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (uint32, void *, uint32, int32)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_size_u64_bool_bool_int,
		   (void * fn_ptr, uint64 x0, bool x1, bool x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((size_t (*) (uint64, bool, bool, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_u64_bool_bool_int_ptr,
		   (void * fn_ptr, uint64 x0, bool x1, bool x2, int x3, void * x4, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint64, bool, bool, int, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, void *)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_u32_u32_bool_ptr_u32_ptr_ptr,
		   (void *fn_ptr, uint32 x0, bool x1, void *x2, uint32 x3, void *x4, void *x5, uint64 *out,
			SiftErrBuf *err),
		   *out = ((uint32 (*)(uint32, bool, void *, uint32, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4, x5))
AP_PG_CALL(sift_ap_invoke_u64_wide_int,
		   (void * fn_ptr, uint64 x0, int64 x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (SiftI128, int)) fn_ptr)((SiftI128){.lo=x0,.hi=x1},x2))
AP_PG_CALL(sift_ap_invoke_u64_ptr_u16,
		   (void * fn_ptr, void * x0, uint16 x1, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, uint16)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_u32_i32_u64_ptr,
		   (void * fn_ptr, uint32 x0, int32 x1, uint64 x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (uint32, int32, uint64, void *)) fn_ptr)(x0, x1, x2, x3)))
AP_PG_CALL(sift_ap_invoke_u64_ptr_int_bool_int,
		   (void * fn_ptr, void * x0, int x1, bool x2, int x3, uint64 *out, SiftErrBuf *err),
		   *out=((uint64 (*) (void *, int, bool, int)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_u64_bool_bool_bool_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, uint64 x1, bool x2, bool x3, bool x4, void *x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, uint64, bool, bool, bool, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_int_u32_u32_bool,
		   (void * fn_ptr, uint32 x0, uint32 x1, bool x2, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (uint32, uint32, bool)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_bool_int_u64,
		   (void * fn_ptr, int x0, uint64 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (int, uint64)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, void *x2, void *x3, void *x4, void *x5, void *x6, void *x7, void *x8,
			uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, void *, void *, void *, void *, void *, void *,
								   void *)) fn_ptr)(x0, x1, x2, x3, x4, x5, x6, x7, x8)))
AP_PG_CALL(sift_ap_invoke_ptr_ptr_int_ptr,
		   (void * fn_ptr, void * x0, int x1, void * x2, uint64 *out, SiftErrBuf *err),
		   *out=SIFT_U64_PTR(((void *(*) (void *, int, void *)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_f64_ptr_ptr_int_int_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, int x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = ap_f64_u64(((double (*)(void *, void *, int, int, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_cut_ptr,
		   (void * fn_ptr, void * x0, uint64 *out, SiftErrBuf *err),
		   *out=ap_cut_u64(((SiftCut (*) (void *)) fn_ptr)(x0)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_u8,
		   (void * fn_ptr, void * x0, uint8 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, uint8)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_bool_ptr_int_int,
		   (void * fn_ptr, void * x0, int x1, int x2, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, int, int)) fn_ptr)(x0, x1, x2))
AP_PG_CALL(sift_ap_invoke_i16_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int16 (*) (void *, void *)) fn_ptr)(x0, x1))
AP_PG_CALL(sift_ap_invoke_void_ptr_f64_f64,
		   (void * fn_ptr, void * x0, double x1, double x2, uint64 *out, SiftErrBuf *err),
		   *out=AP_V0(((void (*) (void *, double, double)) fn_ptr)(x0, x1, x2)))
AP_PG_CALL(sift_ap_invoke_u32,
		   (void * fn_ptr, uint64 *out, SiftErrBuf *err),
		   *out=((uint32 (*) (void)) fn_ptr)())
AP_PG_CALL(sift_ap_invoke_int_ptr_ptr_ptr_ptr,
		   (void * fn_ptr, void * x0, void * x1, void * x2, void * x3, uint64 *out, SiftErrBuf *err),
		   *out=(uint64) (int64) ((int (*) (void *, void *, void *, void *)) fn_ptr)(x0, x1, x2, x3))
AP_PG_CALL(sift_ap_invoke_void_ptr_ptr_int_ptr_ptr,
		   (void *fn_ptr, void *x0, void *x1, int x2, void *x3, void *x4, uint64 *out, SiftErrBuf *err),
		   *out = AP_V0(((void (*)(void *, void *, int, void *, void *)) fn_ptr)(x0, x1, x2, x3, x4)))
AP_PG_CALL(sift_ap_invoke_bool_ptr_i16,
		   (void * fn_ptr, void * x0, int16 x1, uint64 *out, SiftErrBuf *err),
		   *out=((bool (*) (void *, int16)) fn_ptr)(x0, x1))
