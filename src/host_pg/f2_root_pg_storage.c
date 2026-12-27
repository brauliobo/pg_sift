#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg.h"

static inline void
sift_aux_skip_caps(uint64 budget, uint64 off_max, uint64 *auto_cap, uint64 *exp_cap)
{
	uint64		agg_cap = Min(off_max, SIFT_AUX_SKIP_AGG_CAP);

	*auto_cap = Min(budget, agg_cap);
	*exp_cap = Max(Min(Max(budget, SIFT_AUX_EXPLICIT_SKIP_CAP), agg_cap), *auto_cap);
}


typedef struct RsHandleWrap
{
	void *rs;
	MemoryContextCallback cb;
} RsHandleWrap;

_Thread_local SiftCfCcStats sift_cf_cc_stats;
void __attribute__((noreturn))
f2e_granule_raise(SiftStatus st, const SiftErrBuf *eb)
{
	if (sift_arena_scoped())
	{
		const char *hint = NULL;
		int code = SIFT_ERR_CORRUPT;
		if (st == SIFT_STATUS_ERR_UNSUPPORTED)
			code = SIFT_ERR_UNSUPPORTED;
		else if (st == SIFT_STATUS_ERR_LIMIT)
			code = SIFT_ERR_LIMIT;
		else if (st == SIFT_STATUS_ERR_INVALID_PARAM)
			code = SIFT_ERR_INVALID_PARAM;
		if (code == SIFT_ERR_UNSUPPORTED || code == SIFT_ERR_LIMIT)
			hint = eb && eb->hint[0] ? eb->hint : "REINDEX the index.";
		sift_throw(code, hint, "%s", eb && eb->msg[0] ? eb->msg : "granule codec error");
	}
	sift_pg_raise_status(NULL, st, eb);
	pg_unreachable();
}

void
f2e_filter_note(uint8 tag, bool handled)
{
	if (!handled)
		sift_cf_cc_stats.declined++;
	else if (tag < lengthof(sift_cf_cc_stats.node))
		sift_cf_cc_stats.node[tag]++;
}

SiftStatus
f2e_wrap(void *rs, MemoryContextCallbackFunction drop_cb, RsHandleWrap **handle, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		RsHandleWrap *wrap = palloc0(sizeof(*wrap));
		wrap->rs = rs;
		wrap->cb.func = drop_cb;
		wrap->cb.arg = wrap;
		MemoryContextRegisterResetCallback(CurrentMemoryContext, &wrap->cb);
		*handle = wrap;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_json_value(const JsonbValue *value, int *kind, int64 *integer, bool *boolean, const void **data,
			   uint32 *length, double *number, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		switch (value->type)
		{
			case jbvNull:
				*kind = 1;
				break;
			case jbvBool:
				*kind = 2;
				*boolean = value->val.boolean;
				break;
			case jbvString:
				*kind = 3;
				*data = value->val.string.val;
				*length = value->val.string.len;
				break;
			case jbvNumeric:
			{
				bool failed = false;
				Datum numeric = NumericGetDatum(value->val.numeric);
				*integer = sift_numeric_int8(value->val.numeric, &failed);
				if (!failed && !DatumGetInt32(DirectFunctionCall1(numeric_scale, numeric)))
					*kind = 4;
				else
				{
					*kind = 5;
					*number =
						DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, numeric));
				}
				break;
			}
			case jbvBinary:
				*kind = 6;
				*integer =
					JsonContainerIsArray(value->val.binary.data) ? SIFT_DYN_ARRAY : SIFT_DYN_OBJECT;
				*data = value->val.binary.data;
				*length = value->val.binary.len;
				break;
			default:
				*kind = 0;
				break;
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_json_bytes(const Jsonb *value, const void **data, Size *length)
{
	if (value)
	{
		*data = VARDATA_ANY(value);
		*length = VARSIZE_ANY_EXHDR(value);
	}
}

SiftStatus
f2e_append_chunk(StringInfo dst, const void *data, Size n, bool pad, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (n)
			sift_sb_append(dst, data, n);
		if (pad)
			sift_sb_pad8(dst);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_append_string(StringInfo dst, const void *data, Size n, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		appendBinaryStringInfo(dst, data, n);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_append_part(SiftPartBuf *dst, const void *data, Size n, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_part_buf_append(dst, data, n);
	}
	SIFT_HOST_CATCH();
	return status;
}

static void
scope_copy(const SiftScopeSection *section, void **data, uint64 *length)
{
	if (section && section->len)
	{
		*length = section->len;
		*data = palloc(*length);
		sift_scope_bytes_read(section, 0, *length, *data);
	}
}

SiftStatus
f2e_scope_copy(const SiftScopeSection *section, void **data, uint64 *length, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		scope_copy(section, data, length);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_scope_list(const SiftScopeMeta *meta, void **data, uint64 *length, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (meta)
			scope_copy(&meta->list_cube, data, length);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_skip_caps(const SiftAuxBudget *aux, uint64 *auto_cap, uint64 *explicit_cap, uint64 *off_max)
{
	*off_max = sift_limit(skip_off_max, SIFT_SKIP_MAX_OFF);
	sift_aux_skip_caps(aux ? sift_aux_skip_budget(aux) : PG_UINT32_MAX, *off_max, auto_cap,
					   explicit_cap);
}

void
f2e_scope_measures(SiftScopeMeta *meta, SiftScopeListMeasures **lists, SiftScopeMapMeasures **maps,
				   SiftScopeBaseBins **bins)
{
	*lists = &meta->list_meas;
	*maps = &meta->map_meas;
	*bins = &meta->base_bins;
}

SiftStatus
f2e_scope_read(const SiftScopeSection *section, void *data, uint64 offset, uint64 length,
			   uint64 *size, bool *valid, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*size = section ? section->len : 0;
		*valid = section && offset <= *size && length <= *size - offset;
		if (*valid)
			sift_scope_bytes_read(section, offset, length, data);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_scope_length(const SiftScopeSection *section, uint64 *length)
{
	*length = section ? section->len : 0;
}
