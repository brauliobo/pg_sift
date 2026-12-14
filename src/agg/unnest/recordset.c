/*
 * agg/unnest/recordset.c - decode the expanded JSONB rows that the index cannot serve.
 */
/* check-memory: allow-allocs the vectors cover one chunk of a row's elements */
#include "postgres.h"

#include "access/htup_details.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "nodes/miscnodes.h"
#include <math.h>
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/tuplestore.h"

#include "agg/engine.h"
#include "agg/gather.h"
#include "agg/unnest/jsonb.h"
#include "agg/vexpr/str.h"
#include "col/api/rel.h"
#include "core/compat.h"
#include "core/float4.h"


static Oid
jsonb_cast_fn(Oid type)
{
	return type == INT2OID ? F_INT2_JSONB : type == INT4OID ? F_INT4_JSONB : type == INT8OID ? F_INT8_JSONB : F_FLOAT8_JSONB;
}

/* the cast of jsonb_each's jsonb that a member the leaf cannot hold is read with */
static Oid
value_cast_fn(SiftAggValueRead read, Oid type)
{
	return read == SAGG_V_NUMERIC ? F_NUMERIC_JSONB : read == SAGG_V_INT2 ? F_INT2_JSONB : read == SAGG_V_INT4 ? F_INT4_JSONB : read == SAGG_V_INT8 ? F_INT8_JSONB : jsonb_cast_fn(type);
}

/* the columns of the members of jsonb_each and jsonb_each_text: the key and the value, as the function gives them */
static void
each_columns(TupleDesc desc, const SiftAggXElem *e)
{
	TupleDescInitEntry(desc, 1, "key", TEXTOID, -1, 0);
	TupleDescInitEntry(desc, 2, "value", e->fn == SAGG_E_EACH ? JSONBOID : TEXTOID, -1, 0);
}

SiftAggRecFn *
sift_agg_recfn_new(MemoryContext cx, const SiftAggXElem *e, const List *names)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftAggRecFn *f = palloc0(sizeof(SiftAggRecFn));
	int			c = 0;
	Oid			typinput;

	f->ncols = e->ncols;
	f->ord_slot = sift_agg_elem_ord_slot(e);
	f->kind_slot = -1;
	if (e->fn >= SAGG_E_EACH)
		for (int i = 2; i < e->ncols; i++)
			if (e->col_kind[i])
				f->kind_slot = i;
	f->fn = e->fn;
	f->vread = e->vread;
	f->desc = CreateTemplateTupleDesc(f->fn == SAGG_E_MEMBERS ? 1 : f->fn >= SAGG_E_EACH ? 2 : f->ncols - (f->ord_slot >= 0 ? 1 : 0));
	if (e->fn >= SAGG_E_EACH)
		each_columns(f->desc, e);
	if (e->fn == SAGG_E_MEMBERS)
		TupleDescInitEntry(f->desc, 1, "value", JSONBOID, -1, 0);
	int			dc = 0;

	foreach_node(String, n, names)
	{
		if (c == f->ord_slot)
		{
			c++;
			continue;
		}
		if (f->fn == SAGG_E_MEMBERS)
		{
			f->member[c] = cstring_to_text(strVal(n));
			f->mkey[c] = VARDATA_ANY(f->member[c]);
			f->mkeylen[c] = VARSIZE_ANY_EXHDR(f->member[c]);
		}
		else
		{
			TupleDescInitEntry(f->desc, dc + 1, strVal(n), e->col_kind[c] ? JSONBOID : e->col_type[c], -1, 0);
			TupleDescInitEntryCollation(f->desc, dc + 1, sift_agg_class(e->col_type[c]) == SAGG_C_TEXT ? DEFAULT_COLLATION_OID : InvalidOid);
			dc++;
		}
		c++;
	}
	for (c = 0; c < f->ncols; c++)
	{
		f->type[c] = e->col_type[c];
		if (OidIsValid(f->type[c]))
			get_typlenbyval(f->type[c], &f->typlen[c], &f->typbyval[c]);
		f->present[c] = e->col_kind[c];
		if (f->fn == SAGG_E_MEMBERS && c != f->ord_slot && f->type[c] != TEXTOID)
			f->has_late = true;
		if (!sift_agg_elem_late(e, c))
			continue;
		getTypeInputInfo(f->type[c], &typinput, &f->vio[c]);
		fmgr_info(typinput, &f->vin[c]);
	}
	sift_tupdesc_finalize(f->desc);
	BlessTupleDesc(f->desc);
	if (f->fn >= SAGG_E_EACH)
	{
		fmgr_info(f->vread >= SAGG_V_CAST ? value_cast_fn(f->vread, f->type[1]) : F_JSONB_EXTRACT_PATH_TEXT, &f->vfn);
		f->vtype = get_func_rettype(f->vfn.fn_oid);
		if (f->fn == SAGG_E_EACH && f->vread == SAGG_V_TEXT)
			f->empty_path = PointerGetDatum(construct_empty_array(TEXTOID));
	}
	fmgr_info(f->fn == SAGG_E_MEMBERS ? F_JSONB_ARRAY_ELEMENTS : sift_agg_elem_fn_oid(f->fn), &f->flinfo);
	f->econtext = CreateStandaloneExprContext();
	f->slot = MakeSingleTupleTableSlot(f->desc, &TTSOpsMinimalTuple);
	f->rsinfo = (ReturnSetInfo) {.type = T_ReturnSetInfo,.econtext = f->econtext,.expectedDesc = f->desc,.allowedModes = (int) SFRM_Materialize,.returnMode = SFRM_ValuePerCall};
	MemoryContextSwitchTo(old);
	return f;
}

static void
put_cell(MemoryContext cx, SiftVec *v, Oid type, uint32 k, Datum d, bool isnull)
{
	if (isnull)
		return;
	v->valid[k >> 6] |= UINT64CONST(1) << (k & 63);
	switch (type)
	{
		case TEXTOID:
		case VARCHAROID:
			{
				struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
				const uint32 len = (uint32) VARSIZE_ANY_EXHDR(t);
				char	   *copy = MemoryContextAlloc(cx, Max(len, 1));

				memcpy(copy, VARDATA_ANY(t), len);
				((SiftStrView *) v->data)[k] = sift_vstr_make(copy, len);
				break;
			}
		case NUMERICOID:
			((Datum *) v->data)[k] = d;
			break;
		case FLOAT8OID:
			((double *) v->data)[k] = DatumGetFloat8(d);
			break;
		case FLOAT4OID:
			((double *) v->data)[k] = sift_f4_datum_wide(d);
			break;
		case BOOLOID:
			((int64 *) v->data)[k] = DatumGetBool(d);
			break;
		case INT2OID:
			((int64 *) v->data)[k] = DatumGetInt16(d);
			break;
		case INT4OID:
			((int64 *) v->data)[k] = DatumGetInt32(d);
			break;
		default:
			((int64 *) v->data)[k] = DatumGetInt64(d);
	}
}

static void
recfn_invoke(SiftAggRecFn *f, Datum doc, MemoryContext cx)
{
	LOCAL_FCINFO(fcinfo, 1);
	MemoryContext old = MemoryContextSwitchTo(cx);
	Datum		d;

	f->rsinfo.setResult = NULL;
	f->rsinfo.returnMode = SFRM_ValuePerCall;
	f->rsinfo.isDone = ExprSingleResult;
	f->econtext->ecxt_per_query_memory = cx;
	f->flinfo.fn_mcxt = cx;
	f->flinfo.fn_extra = NULL;
	InitFunctionCallInfoData(*fcinfo, &f->flinfo, 1, InvalidOid, NULL, (Node *) &f->rsinfo);
	fcinfo->args[0].value = doc;
	fcinfo->args[0].isnull = false;
	d = FunctionCallInvoke(fcinfo);
	if (f->rsinfo.setResult == NULL && f->rsinfo.isDone == ExprMultipleResult)
	{
		Tuplestorestate *ts = tuplestore_begin_heap(false, false, work_mem);

		while (f->rsinfo.isDone == ExprMultipleResult)
		{
			ExecClearTuple(f->slot);
			f->slot->tts_values[0] = d;
			f->slot->tts_isnull[0] = fcinfo->isnull;
			ExecStoreVirtualTuple(f->slot);
			tuplestore_puttupleslot(ts, f->slot);
			InitFunctionCallInfoData(*fcinfo, &f->flinfo, 1, InvalidOid, NULL, (Node *) &f->rsinfo);
			fcinfo->args[0].value = doc;
			fcinfo->args[0].isnull = false;
			d = FunctionCallInvoke(fcinfo);
		}
		f->rsinfo.setResult = ts;
		f->flinfo.fn_extra = NULL;
	}
	MemoryContextSwitchTo(old);
}

static void
put_jbv_text(SiftVec *v, uint32 k, const JsonbValue *fv)
{
	v->valid[k >> 6] |= UINT64CONST(1) << (k & 63);
	switch (fv->type)
	{
		case jbvString:
			((SiftStrView *) v->data)[k] = sift_vstr_make(fv->val.string.val, (uint32) fv->val.string.len);
			break;
		case jbvBool:
			((SiftStrView *) v->data)[k] = sift_vstr_make(fv->val.boolean ? "true" : "false", fv->val.boolean ? 4 : 5);
			break;
		case jbvNumeric:
		case jbvBinary:
			{
				char	   *s = fv->type == jbvNumeric ?
					DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(fv->val.numeric))) :
					JsonbToCString(NULL, fv->val.binary.data, fv->val.binary.len);
				const uint32 len = (uint32) strlen(s);

				((SiftStrView *) v->data)[k] = sift_vstr_make(s, len);
				if (len <= 12)
					pfree(s);
				break;
			}
		default:
			v->valid[k >> 6] &= ~(UINT64CONST(1) << (k & 63));
			break;
	}
}

static const char *
jbv_cstr(const JsonbValue *fv, char *stack, Size stack_sz, bool *need_free)
{
	*need_free = false;
	switch (fv->type)
	{
		case jbvString:
			if ((Size) fv->val.string.len < stack_sz)
			{
				if (fv->val.string.len > 0)
					memcpy(stack, fv->val.string.val, fv->val.string.len);
				stack[fv->val.string.len] = '\0';
				return stack;
			}
			*need_free = true;
			return pnstrdup(fv->val.string.val, fv->val.string.len);
		case jbvNumeric:
			*need_free = true;
			return DatumGetCString(DirectFunctionCall1(numeric_out, NumericGetDatum(fv->val.numeric)));
		case jbvBool:
			return fv->val.boolean ? "true" : "false";
		case jbvBinary:
			*need_free = true;
			return JsonbToCString(NULL, fv->val.binary.data, fv->val.binary.len);
		default:
			return NULL;
	}
}

static void
members_open(SiftAggRecFn *f, Datum doc, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	Jsonb	   *jb = DatumGetJsonbP(doc);
	JsonbValue	v;

	if (!JB_ROOT_IS_ARRAY(jb) || JB_ROOT_IS_SCALAR(jb))
	{
		MemoryContextSwitchTo(old);
		recfn_invoke(f, doc, cx);
		return;
	}
	f->jb = jb;
	f->jrem = JB_ROOT_COUNT(jb);
	if (f->jrem > 0)
	{
		f->jit = JsonbIteratorInit(&jb->root);
		(void) JsonbIteratorNext(&f->jit, &v, true);
	}
	MemoryContextSwitchTo(old);
}

void
sift_agg_recfn_open(SiftAggRecFn *f, Datum doc, MemoryContext cx, ErrorData **err)
{
	f->ord = 0;
	f->jb = NULL;
	f->jit = NULL;
	f->jrem = 0;
	if (err == NULL)
	{
		if (f->fn == SAGG_E_MEMBERS)
			members_open(f, doc, cx);
		else
			recfn_invoke(f, doc, cx);
		return;
	}
	SIFT_PG_TRY_QUIET();
	{
		if (f->fn == SAGG_E_MEMBERS)
			members_open(f, doc, cx);
		else
			recfn_invoke(f, doc, cx);
	}
	SIFT_PG_CATCH_QUIET();
	{
		if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
			PG_RE_THROW();
		MemoryContext old = MemoryContextSwitchTo(cx);

		*err = CopyErrorData();
		MemoryContextSwitchTo(old);
		FlushErrorState();
		f->rsinfo.setResult = NULL;
		f->flinfo.fn_extra = NULL;
		f->jb = NULL;
		f->jit = NULL;
		f->jrem = 0;
	}
	SIFT_PG_END_TRY_QUIET();
}

uint32
sift_agg_recfn_next(SiftAggRecFn *f, MemoryContext cx, SiftVec *ev, uint32 max)
{
	Tuplestorestate *ts = f->rsinfo.setResult;
	const uint32 room = f->fn == SAGG_E_MEMBERS ? Min(f->jrem, max) :
		ts == NULL ? 0 : Min((uint64) tuplestore_tuple_count(ts), max);
	MemoryContext old = MemoryContextSwitchTo(cx);
	uint32		k = 0;

	CHECK_FOR_INTERRUPTS();
	for (int c = 0; c < f->ncols; c++)
	{
		ev[c].type = f->type[c] == NUMERICOID ? SVEC_DATUM : sift_agg_class(f->type[c]) == SAGG_C_F64 ? SVEC_F64 : sift_agg_class(f->type[c]) == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
		ev[c].typid = ev[c].type == SVEC_DATUM ? f->type[c] : InvalidOid;
		ev[c].typlen = ev[c].type == SVEC_DATUM ? f->typlen[c] : 0;
		ev[c].typbyval = ev[c].type == SVEC_DATUM && f->typbyval[c];
		ev[c].data = MemoryContextAllocAligned(cx, (Size) Max(room, 1) * sift_gather_width(ev[c].type) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
		ev[c].valid = MemoryContextAllocZero(cx, ((room + 63) / 64 + 1) * sizeof(uint64));
		ev[c].all_valid = false;
	}
	if (f->fn >= SAGG_E_MEMBERS)
	{
		f->val = f->fn == SAGG_E_MEMBERS && !f->has_late && !f->need_val ? NULL : MemoryContextAllocZero(cx, Max(room, 1) * sizeof(Datum));
		f->val_null = f->fn == SAGG_E_MEMBERS && !f->has_late && !f->need_val ? NULL : MemoryContextAllocZero(cx, Max(room, 1) * sizeof(bool));
		f->key = f->fn >= SAGG_E_EACH ? MemoryContextAlloc(cx, Max(room, 1) * sizeof(Datum)) : NULL;
		f->elem_jbv = f->fn == SAGG_E_MEMBERS && (f->has_late || f->need_val) ? MemoryContextAlloc(cx, Max(room, 1) * sizeof(JsonbValue)) : NULL;
	}
	if (f->fn == SAGG_E_MEMBERS)
	{
		for (; k < room; k++)
		{
			JsonbValue	v;
			JsonbIteratorToken tok = JsonbIteratorNext(&f->jit, &v, true);

			SIFT_INVARIANT(tok == WJB_ELEM, "direct jsonb_array_elements iterator yields an element");
			f->ord++;
			if (f->ord_slot >= 0)
				put_cell(cx, &ev[f->ord_slot], INT8OID, k, Int64GetDatum((int64) f->ord), false);
			if (f->elem_jbv != NULL)
				f->elem_jbv[k] = v;
			if (v.type == jbvBinary && JsonContainerIsObject(v.val.binary.data))
				for (int c = 0; c < f->ncols; c++)
					if (c != f->ord_slot && f->type[c] == TEXTOID)
					{
						JsonbValue	fv;

						if (getKeyJsonValueFromContainer(v.val.binary.data, f->mkey[c], f->mkeylen[c], &fv) != NULL && fv.type != jbvNull)
							put_jbv_text(&ev[c], k, &fv);
					}
		}
		f->jrem -= k;
		if (f->jrem == 0)
		{
			f->jit = NULL;
			f->jb = NULL;
		}
	}
	else
		for (; k < max && ts != NULL && tuplestore_gettupleslot(ts, true, false, f->slot); k++)
		{
			slot_getallattrs(f->slot);
			f->ord++;
			if (f->ord_slot >= 0)
				put_cell(cx, &ev[f->ord_slot], INT8OID, k, Int64GetDatum((int64) f->ord), false);
			if (f->fn >= SAGG_E_EACH)
			{
				put_cell(cx, &ev[0], TEXTOID, k, f->slot->tts_values[0], f->slot->tts_isnull[0]);
				f->key[k] = datumCopy(f->slot->tts_values[0], false, -1);
				f->val_null[k] = f->slot->tts_isnull[1];
				f->val[k] = f->val_null[k] ? (Datum) 0 : datumCopy(f->slot->tts_values[1], false, -1);
				if (f->kind_slot >= 0)
					put_cell(cx, &ev[f->kind_slot], INT8OID, k, Int64GetDatum(sift_agg_json_type(f->val[k]) == jbvNull ? SIFT_ELEM_KIND_JNULL : SIFT_ELEM_KIND_VALUE), false);
				continue;
			}
			for (int c = 0, dc = 0; c < f->ncols; c++)
			{
				if (c == f->ord_slot)
					continue;
				put_cell(cx, &ev[c], f->type[c], k, f->present[c] ? Int64GetDatum(1) : f->slot->tts_values[dc], f->present[c] ? false : f->slot->tts_isnull[dc]);
				dc++;
			}
		}
	for (int c = 0; c < f->ncols; c++)
		ev[c].len = (uint16) Min(k, UINT16_MAX);
	if (k < max)
	{
		if (ts != NULL)
			tuplestore_end(ts);
		f->rsinfo.setResult = NULL;
		ResetExprContext(f->econtext);
	}
	MemoryContextSwitchTo(old);
	return k;
}

uint32
sift_agg_recfn_call(SiftAggRecFn *f, Datum doc, MemoryContext cx, SiftVec *ev, ErrorData **err)
{
	uint32		max;

	sift_agg_recfn_open(f, doc, cx, err);
	max = f->fn == SAGG_E_MEMBERS ? f->jrem :
		f->rsinfo.setResult == NULL ? 0 : (uint32) tuplestore_tuple_count(f->rsinfo.setResult) + 1;
	return sift_agg_recfn_next(f, cx, ev, max);
}

void
sift_agg_recfn_free(SiftAggRecFn *f)
{
	f->jb = NULL;
	f->jit = NULL;
	f->jrem = 0;
	FreeExprContext(f->econtext, true);
	ExecDropSingleTupleTableSlot(f->slot);
}

static ErrorData *
json_cast_error(SiftAggRecFn *f, Datum value, MemoryContext cx)
{
	ErrorData  *volatile error = NULL;
	LOCAL_FCINFO(fcinfo, 1);

	InitFunctionCallInfoData(*fcinfo, &f->vfn, 1, InvalidOid, NULL, NULL);
	fcinfo->args[0] = (NullableDatum) {value, false};
	SIFT_PG_TRY_QUIET();
	{
		(void) FunctionCallInvoke(fcinfo);
	}
	SIFT_PG_CATCH_QUIET();
	{
		if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
			PG_RE_THROW();
		MemoryContext old = MemoryContextSwitchTo(cx);

		error = CopyErrorData();
		MemoryContextSwitchTo(old);
		FlushErrorState();
	}
	SIFT_PG_END_TRY_QUIET();
	Assert(error != NULL);
	return error;
}

static void
put_cstr_cast(SiftAggRecFn *f, int c, uint32 k, MemoryContext cx, SiftVec *ev, const char *cstr, ErrorData **error)
{
	ErrorSaveContext es = {.type = T_ErrorSaveContext,.details_wanted = true};
	Datum		out;

	if (InputFunctionCallSafe(&f->vin[c], unconstify(char *, cstr), f->vio[c], -1, (Node *) &es, &out))
		put_cell(cx, &ev[c], f->type[c], k, out, false);
	else if (*error == NULL)
		*error = es.error_data;
}

static void
put_text_cast(SiftAggRecFn *f, int c, uint32 k, MemoryContext cx, SiftVec *ev, Datum value, ErrorData **error)
{
	put_cstr_cast(f, c, k, cx, ev, TextDatumGetCString(value), error);
}

/* every cast column of member k: one that raises leaves its own cell NULL and the others theirs, its error the member's when it is the first */
static void
member_casts(SiftAggRecFn *f, uint32 k, MemoryContext cx, SiftVec *ev, ErrorData **error)
{
	const JsonbValue *ev_jbv = f->elem_jbv != NULL ? &f->elem_jbv[k] : NULL;

	if (ev_jbv != NULL && ev_jbv->type == jbvBinary && JsonContainerIsObject(ev_jbv->val.binary.data))
		for (int c = 0; c < f->ncols; c++)
			if (c != f->ord_slot && f->type[c] != TEXTOID)
			{
				JsonbValue	fv;

				if (getKeyJsonValueFromContainer(ev_jbv->val.binary.data, f->mkey[c], f->mkeylen[c], &fv) != NULL && fv.type != jbvNull)
				{
					char		stack[256];
					bool		need_free;
					const char *cstr = jbv_cstr(&fv, stack, sizeof(stack), &need_free);

					if (cstr != NULL)
					{
						put_cstr_cast(f, c, k, cx, ev, cstr, error);
						if (need_free)
							pfree(unconstify(char *, cstr));
					}
				}
			}
	if ((f->need_val || *error != NULL) && ev_jbv != NULL && f->val != NULL)
	{
		f->val[k] = JsonbPGetDatum(JsonbValueToJsonb(unconstify(JsonbValue *, ev_jbv)));
		f->val_null[k] = false;
	}
}

enum jbvType
sift_agg_json_type(Datum d)
{
	Jsonb	   *j = DatumGetJsonbP(d);
	JsonbValue	v;

	if (JsonbExtractScalar(&j->root, &v))
		return v.type;
	return JB_ROOT_IS_ARRAY(j) ? jbvArray : jbvObject;
}

static void
each_value(SiftAggRecFn *f, uint32 k, MemoryContext cx, SiftVec *ev, ErrorData **error)
{
	Datum		d = f->val[k];

	if (f->val_null[k] || (f->vread == SAGG_V_NUMBER && sift_agg_json_type(d) != jbvNumeric))
		return;
	if (f->vread == SAGG_V_RAW)
		put_cell(cx, &ev[1], f->type[1], k, d, false);
	else if (f->vread == SAGG_V_NUMERIC)
	{
		Jsonb	   *doc = DatumGetJsonbP(d);
		JsonbValue	jv;

		if (!JsonbExtractScalar(&doc->root, &jv) || (jv.type != jbvNumeric && jv.type != jbvNull))
			*error = json_cast_error(f, d, cx);
		else if (jv.type == jbvNull)
		{
			if (SIFT_JSON_NULL_CAST_RAISES)
				*error = json_cast_error(f, d, cx);
		}
		else
		{
			Datum		num = NumericGetDatum(jv.val.numeric);
			double		fv = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, num));
			int64		iv;

			/* Preserve exact ordering against any integer constant |k| < 2^52. */
			if (isfinite(fv) && fabs(fv) < (double) (INT64CONST(1) << 52) && floor(fv) == fv &&
				!sift_col_numeric_key_exact(0, num, &iv))
			{
				Datum		in = DirectFunctionCall1(int8_numeric, Int64GetDatum((int64) fv));
				int32		cmp = DatumGetInt32(DirectFunctionCall2(numeric_cmp, num, in));

				fv = cmp > 0 ? nextafter(fv, INFINITY) : nextafter(fv, -INFINITY);
			}
			put_cell(cx, &ev[1], f->type[1], k, Float8GetDatum(fv), false);
		}
	}
	else if (f->vread >= SAGG_V_CAST)
	{
		Jsonb	   *doc = DatumGetJsonbP(d);
		SiftAggJsonValue val;
		const Oid	type = f->vtype;
		const SiftAggJsonExc res = sift_agg_json_exception_read(type, true, (const char *) doc, VARSIZE(doc), cx, &val);

		if (res == SAGG_JX_VALUE)
			put_cell(cx, &ev[1], f->type[1], k, val.value, false);
		else if (res == SAGG_JX_RAISES || SIFT_JSON_NULL_CAST_RAISES)
			*error = json_cast_error(f, d, cx);
	}
	else
	{
		if (f->fn == SAGG_E_EACH)
		{
			LOCAL_FCINFO(fcinfo, 2);

			InitFunctionCallInfoData(*fcinfo, &f->vfn, 2, InvalidOid, NULL, NULL);
			fcinfo->args[0] = (NullableDatum) {d, false};
			fcinfo->args[1] = (NullableDatum) {f->empty_path, false};
			d = FunctionCallInvoke(fcinfo);
			if (fcinfo->isnull)
				return;
		}
		put_text_cast(f, 1, k, cx, ev, d, error);
	}
}

void
sift_agg_recfn_values(SiftAggRecFn *f, const uint64 *keep, MemoryContext cx, SiftVec *ev, uint32 n, ErrorData **late)
{
	MemoryContext old;

	if (f->fn < SAGG_E_MEMBERS || (f->fn >= SAGG_E_EACH && f->vread == SAGG_V_NONE))
		return;
	old = MemoryContextSwitchTo(cx);
	for (uint32 k = 0; k < n; k++)
		if (keep == NULL || ((keep[k >> 6] >> (k & 63)) & 1))
		{
			if (f->fn == SAGG_E_MEMBERS)
				member_casts(f, k, cx, ev, &late[k]);
			else
				each_value(f, k, cx, ev, &late[k]);
		}
	MemoryContextSwitchTo(old);
}
