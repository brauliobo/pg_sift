#pragma once

typedef struct BsTupleCtx {
	MemoryContext cmp_cx;
	TupleDesc	desc;
	int			nkeys;
	AttrNumber *attnos;
	SortSupportData *ssup;
	bool		k0_byval, k0_abbrev, k0_fast_nothrow, all_byval_rest;
	TupleTableSlot *deform;
	int			first, maxatt;
	bool	   *byval;
	uint32		cmp_ops;
} BsTupleCtx;

static inline MinimalTuple
bsort_copy_row(BsTupleCtx *tc, TupleTableSlot *slot, uint32 *len_out)
{
	MinimalTuple mt = ExecCopySlotMinimalTuple(slot);
	*len_out = mt->t_len;
	if (tc->maxatt) {
		int			n = tc->nkeys - tc->first;
		Size		off = MAXALIGN(mt->t_len);
		Datum	   *keys;
		bool	   *nulls;
		*len_out = off + n * (sizeof(Datum) + sizeof(bool));
		mt = repalloc(mt, *len_out);
		memset((uint8 *) mt + mt->t_len, 0, off - mt->t_len);
		keys = (Datum *) ((uint8 *) mt + off);
		nulls = (bool *) (keys + n);
		ExecStoreMinimalTuple(mt, tc->deform, false);
		slot_getsomeattrs(tc->deform, tc->maxatt);
		for (int i = 0; i < n; i++) {
			int			k = tc->first + i, att = tc->attnos[k] - 1;
			nulls[i] = tc->deform->tts_isnull[att];
			keys[i] = nulls[i] ? 0 : tc->deform->tts_values[att];
			if (!nulls[i] && !tc->byval[k])
				keys[i] -= PointerGetDatum(mt);
		}
		ExecClearTuple(tc->deform);
	}
	return mt;
}

static inline bool bsort_fast_t(Oid t) { return t == BOOLOID || t == INT2OID || t == INT4OID || t == INT8OID || t == OIDOID || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID || t == FLOAT4OID || t == FLOAT8OID; }
