#include "postgres.h"
#include "host_pg/agg_exec_pg_group.h"

extern SiftStatus sift_ile_jsonpath(uint64 arg0, uint64 arg1, JsonPathItem *arg2, JsonPathItem *arg3,
									uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_jsonpath(uint64 arg0, uint64 arg1, JsonPathItem *arg2, JsonPathItem *arg3, uint64 *out,
				  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			int32 len = 0;
			const char *sp = NULL;
			if (arg0 == 0)
			{
				JsonPath *jp = DatumGetJsonPathP(P(const Const, arg1)->constvalue);
				{
					out[0] = ((jp->header & JSONPATH_LAX) ? (jspInit(arg2, jp), 1) : 0);
					goto done;
				}
			}
			{
				out[0] = (arg0 == 1	  ? jspGetNext(P(JsonPathItem, arg1), arg2)
						  : arg0 == 2 ? (jspGetArg(P(JsonPathItem, arg1), arg2), 0)
						  : arg0 == 3 ? (jspGetLeftArg(P(JsonPathItem, arg1), arg2),
										 jspGetRightArg(P(JsonPathItem, arg1), arg3), 0)
									  : ((sp = (P(JsonPathItem, arg1)->type == jpiKey ||
												P(JsonPathItem, arg1)->type == jpiString)
												   ? jspGetString(P(JsonPathItem, arg1), &len)
												   : NULL),
										 p4(out, P(JsonPathItem, arg1)->type,
											jspHasNext(P(JsonPathItem, arg1)), U(sp), (uint64)len)));
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}
static uint64
json_literal(const JsonbValue *jbv, Lit *literal)
{
	return (jbv->type != jbvString && jbv->type != jbvNumeric && jbv->type != jbvBool && jbv->type != jbvNull)
			   ? 0
			   : ((*literal = jbv->type == jbvString
								  ? (Lit){'s', jbv->val.string.val, jbv->val.string.len, NULL, false}
							  : jbv->type == jbvNumeric ? (Lit){'n', NULL, 0, jbv->val.numeric, false}
							  : jbv->type == jbvBool	? (Lit){'b', NULL, 0, NULL, jbv->val.boolean}
														: (Lit){'z', NULL, 0, NULL, false}),
				  1);
}

extern SiftStatus sift_ile_json_literal(const JsonbValue *arg0, Lit *arg1, uint64 *out);
SiftStatus
sift_ile_json_literal(const JsonbValue *arg0, Lit *arg1, uint64 *out)
{
	out[0] = (json_literal(arg0, arg1));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_json_value(JsonPathItem *arg0, uint64 arg1, Lit *arg2, uint64 *out,
									  SiftErrBuf *err);
SiftStatus
sift_ile_json_value(JsonPathItem *arg0, uint64 arg1, Lit *arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			JsonPathItem *v = arg0;
			JsonbValue jv;
			int32 len = 0;
			const char *sp = NULL;
			if (jspHasNext(v))
			{
				out[0] = (0);
				goto done;
			}
			if (v->type == jpiVariable)
			{
				out[0] = (arg1 != 0 &&
						  ((sp = jspGetString(v, &len)),
						   getKeyJsonValueFromContainer((JsonbContainer *)&P(const Jsonb, arg1)->root, sp,
														len, &jv) != NULL) &&
						  json_literal(&jv, arg2));
				goto done;
			}
			{
				out[0] =
					((v->type != jpiString && v->type != jpiNumeric && v->type != jpiBool &&
					  v->type != jpiNull)
						 ? 0
						 : ((sp = v->type == jpiString ? jspGetString(v, &len) : NULL),
							(*arg2 = v->type == jpiString	 ? (Lit){'s', sp, len, NULL, false}
									 : v->type == jpiNumeric ? (Lit){'n', NULL, 0, jspGetNumeric(v), false}
									 : v->type == jpiBool	 ? (Lit){'b', NULL, 0, NULL, jspGetBool(v)}
															 : (Lit){'z', NULL, 0, NULL, false}),
							1));
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_json_key(JsonPathItem *arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_json_key(JsonPathItem *arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		JsonPathItem k, *v = arg0;
		int32 len = 0;
		const char *sp = NULL;
		out[0] = ((v->type == jpiCurrent && jspGetNext(v, &k) && k.type == jpiKey && !jspHasNext(&k))
					  ? ((sp = jspGetString(&k, &len)), U(pnstrdup(sp, len)))
					  : 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_json_vars(Node *arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_json_vars(Node *arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Node *vars = sift_strip_relabel(arg0);
		Jsonb *jb = (IsA(vars, Const) && !((Const *)vars)->constisnull)
						? DatumGetJsonbP(((Const *)vars)->constvalue)
						: NULL;
		out[0] =
			(jb ? p2(out, JB_ROOT_IS_OBJECT(jb), JB_ROOT_IS_OBJECT(jb) && JB_ROOT_COUNT(jb) > 0 ? U(jb) : 0)
				: p2(out, 0, 0));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_array_items(ArrayType *arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_array_items(ArrayType *arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		ArrayType *a = arg0;
		int16 len;
		bool bv, *nl = NULL;
		char al;
		Datum *el = NULL;
		int cnt = 0;
		out[0] = (get_typlenbyvalalign(ARR_ELEMTYPE(a), &len, &bv, &al),
				  deconstruct_array(a, ARR_ELEMTYPE(a), len, bv, al, &el, &nl, &cnt),
				  p3(out, U(el), U(nl), (uint64)cnt));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_array(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_array(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		ArrayType *a = DatumGetArrayTypeP((Datum)arg0);
		out[0] = (p2(out, U(a), (Pointer)a != DatumGetPointer((Datum)arg0)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_param(const Param *arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_param(const Param *arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			const Param *p = arg0;
			Datum val = 0;
			bool nl = false;
			if (p->paramkind == PARAM_EXTERN)
			{
				out[0] = (arg1 == 0 ? 1
						  : !sift_agg_param_value(P(ParamListInfoData, arg1), p, &val, &nl)
							  ? 0
							  : ((out[1] = (uint64)val), nl ? 2 : 3));
				goto done;
			}
			if (p->paramkind != PARAM_EXEC || arg2 == 0 || !P(EState, arg2)->es_param_exec_vals)
			{
				out[0] = (p->paramkind == PARAM_EXEC && arg2 == 0);
				goto done;
			}
			if (P(EState, arg2)->es_param_exec_vals[p->paramid].execPlan)
				ExecSetParamPlan(P(EState, arg2)->es_param_exec_vals[p->paramid].execPlan,
								 GetPerTupleExprContext(P(EState, arg2)));
			{
				out[0] = ((out[1] = (uint64)P(EState, arg2)->es_param_exec_vals[p->paramid].value),
						  P(EState, arg2)->es_param_exec_vals[p->paramid].isnull ? 2 : 3);
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_map(const void *arg0, uint64 arg1, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_map(const void *arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		bytea *map = palloc(VARHDRSZ + (Size)arg1);
		SET_VARSIZE(map, VARHDRSZ + (Size)arg1);
		out[0] = (memcpy(VARDATA(map), arg0, (Size)arg1),
				  U(makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(map), false, false)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_compare(const FuncExpr *arg0, uint64 arg1, uint64 arg2, uint64 *out,
								   SiftErrBuf *err);
SiftStatus
sift_ile_compare(const FuncExpr *arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const FuncExpr *f = arg0;
		Datum r = f->funcresulttype == TEXTOID
					  ? OidFunctionCall2(f->funcid, TimestampGetDatum((int64)arg2),
										 ((Const *)lsecond(f->args))->constvalue)
					  : OidFunctionCall2(f->funcid, ((Const *)linitial(f->args))->constvalue,
										 TimestampGetDatum((int64)arg2));
		int c = f->funcresulttype == TEXTOID
					? strcmp(TextDatumGetCString(r), TextDatumGetCString((Datum)arg1))
				: f->funcresulttype == NUMERICOID
					? DatumGetInt32(DirectFunctionCall2(numeric_cmp, r, (Datum)arg1))
					: (DatumGetFloat8(r) > DatumGetFloat8((Datum)arg1)) -
						  (DatumGetFloat8(r) < DatumGetFloat8((Datum)arg1));
		out[0] = ((uint64)(int64)((c > 0) - (c < 0)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_step(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out,
								SiftErrBuf *err);
SiftStatus
sift_ile_step(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			static const char *const unit[] = {NULL, "year", "month", "day", "hour", "minute"};
			int w = (int)arg1;
			Timestamp x = (Timestamp)arg2;
			if (arg3 == 0)
			{
				out[0] = ((uint64)DatumGetTimestamp(
					DirectFunctionCall2((Oid)arg0 == TIMESTAMPOID ? timestamp_trunc : timestamptz_trunc,
										CStringGetTextDatum(unit[w]), TimestampGetDatum(x))));
				goto done;
			}
			Interval iv = {.time = w == 4	? USECS_PER_HOUR
								   : w == 5 ? USECS_PER_MINUTE
											: 0,
						   .day = w == 3,
						   .month = w == 1 ? 12 : w == 2};
			Timestamp step = DatumGetTimestamp(DirectFunctionCall2(
				(Oid)arg0 == TIMESTAMPOID ? timestamp_pl_interval : timestamptz_pl_interval,
				TimestampGetDatum(x), PointerGetDatum(&iv)));
			Timestamp next = DatumGetTimestamp(
				DirectFunctionCall2((Oid)arg0 == TIMESTAMPOID ? timestamp_trunc : timestamptz_trunc,
									CStringGetTextDatum(unit[w]), TimestampGetDatum(step)));
			{
				out[0] = ((uint64)(next > x ? next : step));
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_timestamp(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_timestamp(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		struct pg_tm tm = {0};
		fsec_t fsec = 0;
		bool ok = timestamp2tm((int64)arg0, NULL, &tm, &fsec, NULL, NULL) == 0;
		p2(out, ok, (uint64)(int64)tm.tm_year);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_transitions(uint64 arg0, uint64 arg1, Timestamp *arg2, uint64 arg3, uint64 *out,
									   SiftErrBuf *err);
SiftStatus
sift_ile_transitions(uint64 arg0, uint64 arg1, Timestamp *arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			pg_time_t pt = timestamptz_to_time_t((int64)arg0), end = timestamptz_to_time_t((int64)arg1),
					  bnd = 0;
			long int bef = 0, aft = 0;
			int bdst = 0, adst = 0, n = 0;
			while (pt <= end &&
				   pg_next_dst_boundary(&pt, &bef, &bdst, &bnd, &aft, &adst, session_timezone) == 1 &&
				   bnd <= end)
			{
				if (aft < bef && n >= (int)arg3)
				{
					out[0] = ((uint64)(int64)-1);
					goto done;
				}
				pt = bnd, (aft < bef ? (void)(arg2[n++] = time_t_to_timestamptz(bnd)) : (void)0);
			}
			{
				out[0] = ((uint64)n);
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_literal(const Const *arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_literal(const Const *arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		{
			if (arg1 == 4)
			{
				Jsonb *j = DatumGetJsonbP(arg0->constvalue);
				uint64 fl = (uint64)JB_ROOT_IS_OBJECT(j) | ((uint64)JB_ROOT_IS_SCALAR(j) << 1);
				{
					out[0] = (((Pointer)j != DatumGetPointer(arg0->constvalue) ? (pfree(j), fl) : fl));
					goto done;
				}
			}
			if (arg1 == 6)
			{
				RangeType *r = DatumGetRangeTypeP(arg0->constvalue);
				TypeCacheEntry *tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO);
				RangeBound lo, hi;
				bool em = false;
				if (!tc || !tc->rngelemtype || tc->rngelemtype->type_id != (Oid)arg2)
				{
					out[0] = (0);
					goto done;
				}
				{
					out[0] = (range_deserialize(tc, r, &lo, &hi, &em),
							  p4(out, 1,
								 (uint64)em | ((uint64)lo.infinite << 1) | ((uint64)lo.inclusive << 2) |
									 ((uint64)hi.infinite << 3) | ((uint64)hi.inclusive << 4) |
									 ((uint64)(!em && !lo.infinite && (Oid)arg2 == DATEOID &&
											   DATE_NOT_FINITE(DatumGetDateADT(lo.val)))
									  << 5) |
									 ((uint64)(!em && !hi.infinite && (Oid)arg2 == DATEOID &&
											   DATE_NOT_FINITE(DatumGetDateADT(hi.val)))
									  << 6),
								 (uint64)lo.val, (uint64)hi.val));
					goto done;
				}
			}
			{
				out[0] = (arg1 == 0	  ? p3(out, (uint64)(int64)DatumGetDateADT(arg0->constvalue),
										   DATE_IS_NOBEGIN(DatumGetDateADT(arg0->constvalue)),
										   DATE_IS_NOEND(DatumGetDateADT(arg0->constvalue)))
						  : arg1 == 1 ? p2(out, (uint64)DatumGetTimestamp(arg0->constvalue),
										   TIMESTAMP_NOT_FINITE(DatumGetTimestamp(arg0->constvalue)))
						  : arg1 == 2 ? p4(out, INTERVAL_NOT_FINITE(DatumGetIntervalP(arg0->constvalue)),
										   (uint64)(int64)DatumGetIntervalP(arg0->constvalue)->month,
										   (uint64)(int64)DatumGetIntervalP(arg0->constvalue)->day,
										   (uint64)DatumGetIntervalP(arg0->constvalue)->time)
						  : arg1 == 3 ? p2(out, !DATE_NOT_FINITE(GetSQLCurrentDate()),
										   (uint64)(int64)GetSQLCurrentDate())
									  : p2(out, U(VARDATA_ANY(DatumGetTextPP(arg0->constvalue))),
										   (uint64)VARSIZE_ANY_EXHDR(DatumGetTextPP(arg0->constvalue))));
				goto done;
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_bytes(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_bytes(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const struct varlena *v = (const struct varlena *)DatumGetByteaPP(P(const Const, arg0)->constvalue);
		out[0] = (p2(out, U(VARDATA_ANY(v)), (uint64)VARSIZE_ANY_EXHDR(v)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_packed(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_packed(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		const struct varlena *v = pg_detoast_datum_packed((struct varlena *)DatumGetPointer((Datum)arg0));
		out[0] = (p2(out, U(VARDATA_ANY(v)), (uint64)VARSIZE_ANY_EXHDR(v)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_const_info(const Const *arg0, uint64 *out);
SiftStatus
sift_ile_const_info(const Const *arg0, uint64 *out)
{
	out[0] =
		(p3(out, arg0->consttype, arg0->constisnull,
			arg0->constisnull ? 0
			: arg0->constbyval
				? (uint64)arg0->constvalue
				: (uint64)DatumGetUInt32(hash_bytes((const unsigned char *)DatumGetPointer(arg0->constvalue),
													datumGetSize(arg0->constvalue, false, arg0->constlen)))));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_hash(const String *arg0, uint64 *out);
SiftStatus
sift_ile_hash(const String *arg0, uint64 *out)
{
	out[0] = ((uint64)DatumGetUInt32(hash_bytes((const unsigned char *)arg0->sval, strlen(arg0->sval))));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_int_key(uint64 arg0, uint64 arg1, uint64 *out);
SiftStatus
sift_ile_int_key(uint64 arg0, uint64 arg1, uint64 *out)
{
	out[0] = ((uint64)sift_int_key((Oid)arg0, (Datum)arg1));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_const_string(const Const *arg0, uint64 *out);
SiftStatus
sift_ile_const_string(const Const *arg0, uint64 *out)
{
	out[0] = (U(arg0->constisnull ? NULL : DatumGetTextPP(arg0->constvalue)));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_text(const Const *arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_text(const Const *arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(TextDatumGetCString(arg0->constvalue)));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_uuid(uint64 arg0, uint64 *out, SiftErrBuf *err);
SiftStatus
sift_ile_uuid(uint64 arg0, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		out[0] = (U(DatumGetUUIDP((Datum)arg0)->data));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_ile_const_value(const Const *arg0, uint64 *out);
SiftStatus
sift_ile_const_value(const Const *arg0, uint64 *out)
{
	out[0] = ((uint64)arg0->constvalue);
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_time_limits(uint64 *out);
SiftStatus
sift_ile_time_limits(uint64 *out)
{
	out[0] = (p6(out, (uint64)(int64)(DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE),
				 (uint64)(int64)(DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1),
				 (uint64)(int64)(TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1), (uint64)USECS_PER_DAY,
				 (uint64)MIN_TIMESTAMP, (uint64)END_TIMESTAMP));
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_ile_commute(uint64 arg0, uint64 *out);
SiftStatus
sift_ile_commute(uint64 arg0, uint64 *out)
{
	out[0] = ((uint64)BTCommuteStrategyNumber((StrategyNumber)arg0));
	return SIFT_STATUS_OK;
}
