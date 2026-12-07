/*
 * col/f2/agg/two_scope/emit.c - fold accumulated two-level scope summary groups into SiftAggGroup.
 */
/* check-memory: allow-allocs bounded to outer group key vectors for one statement */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/acc.h"
#include "agg/datum.h"
#include "agg/fsum.h"
#include "agg/group/int.h"
#include "agg/star/run.h"
#include "agg/vexpr/str.h"
#include "col/f2/agg/two_scope/int.h"
#include "core/memtrack.h"

static SiftVecType
outer_vec_type(Oid typid)
{
	typid = getBaseType(typid);
	if (!sift_agg_type_native(typid))
		return SVEC_DATUM;
	switch (sift_agg_class(typid))
	{
		case SAGG_C_I32:	return SVEC_I32;
		case SAGG_C_F64:	return SVEC_F64;
		case SAGG_C_BOOL:	return SVEC_BOOL;
		case SAGG_C_TEXT:	return SVEC_STRVIEW;
		default:			return SVEC_I64;
	}
}

static void
put_datum_to_vec(SiftVec *v, uint32 n, Oid typid, Datum d)
{
	typid = getBaseType(typid);
	if (v->type == SVEC_STRVIEW)
		sift_agg_result_put(TEXTOID, v->data, n, datumCopy(d, false, -1));
	else if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = typid == INT2OID ? (int32) DatumGetInt16(d) : DatumGetInt32(d);
	else if (v->type == SVEC_F64)
		((double *) v->data)[n] = typid == FLOAT4OID ? (double) DatumGetFloat4(d) : DatumGetFloat8(d);
	else if (v->type == SVEC_BOOL)
		((uint8 *) v->data)[n] = DatumGetBool(d);
	else if (v->type == SVEC_DATUM)
		((Datum *) v->data)[n] = datumCopy(d, v->typbyval, v->typlen);
	else
		((int64 *) v->data)[n] = DatumGetInt64(d);
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

static void
put_dim_val_to_vec(const SiftF2Scope *sc, int dim, int64 gkey, SiftVec *v, uint32 n)
{
	const SiftScopeDimKind dk = (SiftScopeDimKind) sc->meta.dim_desc[dim].kind;

	if (dk == SIFT_SDIM_DICT)
	{
		char	   *owned = NULL;
		uint32		len = 0;
		const char *s;

		if (gkey == SIFT_SCOPE_DIM_DICT_NULL)
			return;
		s = sift_scope_dict_get(&sc->meta, (uint32) gkey, &len, &owned);
		if (s == NULL)
			return;
		sift_agg_result_put(TEXTOID, v->data, n, PointerGetDatum(cstring_to_text_with_len(s, (int) len)));
		if (owned != NULL)
			pfree(owned);
		v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
		return;
	}
	if (gkey == SIFT_SCOPE_DIM_NULL)
		return;
	if (v->type == SVEC_I32)
		((int32 *) v->data)[n] = (int32) gkey;
	else if (v->type == SVEC_BOOL)
		((uint8 *) v->data)[n] = gkey != 0;
	else
		((int64 *) v->data)[n] = gkey;
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

static void
put_rdim_val_to_vec(const SiftStarDim *rdim, uint32 row, int pay, SiftVec *v, uint32 n)
{
	const uint32 dr = row + 1;
	uint64		val = 0,
				nn[SIFT_VEC_WORDS];

	if (v->type == SVEC_STRVIEW)
	{
		SiftStrView sv = {0};

		sift_star_gather_str(rdim, pay, &dr, 1, &sv, nn);
		if (!(nn[0] & 1))
			return;
		((SiftStrView *) v->data)[n] = sv;
	}
	else
	{
		sift_star_gather_bits(rdim, pay, &dr, 1, &val, nn);
		if (!(nn[0] & 1))
			return;
		if (v->type == SVEC_I32)
			((int32 *) v->data)[n] = (int32) val;
		else if (v->type == SVEC_BOOL)
			((uint8 *) v->data)[n] = val != 0;
		else
			((int64 *) v->data)[n] = (int64) val;
	}
	v->valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

static void
build_probe_slot(const TwoScopePlan *tp, const SiftF2Scope *sc, const TwoEmitGroup *g,
				 TupleTableSlot *slot, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);

	ExecClearTuple(slot);
	memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
	memset(slot->tts_values, 0, slot->tts_tupleDescriptor->natts * sizeof(Datum));
	for (int s = 0; s < tp->ext->n_spine_keys; s++)
	{
		const SiftTwoKeyPlan *kp = &tp->ext->spine_keys[s];
		const int	att = kp->attno;
		Oid			typid;

		if (att < 1)
			continue;
		typid = TupleDescAttr(slot->tts_tupleDescriptor, att - 1)->atttypid;
		switch (kp->kind)
		{
			case STWO_KEY_CONST:
				slot->tts_isnull[att - 1] = tp->ext->consts[kp->idx]->constisnull;
				slot->tts_values[att - 1] = tp->ext->consts[kp->idx]->constisnull ? (Datum) 0 :
					datumCopy(tp->ext->consts[kp->idx]->constvalue,
							  tp->ext->consts[kp->idx]->constbyval, tp->ext->consts[kp->idx]->constlen);
				break;
			case STWO_KEY_RDIM_PAY:
				{
					const uint32 dr = g->period_row + 1;
					uint64		val = 0,
								nn[SIFT_VEC_WORDS];

					if (tp->rdim->shape.pcls[kp->idx] == SSC_STR)
					{
						SiftStrView sv = {0};

						sift_star_gather_str(tp->rdim, kp->idx, &dr, 1, &sv, nn);
						if (nn[0] & 1)
						{
							slot->tts_isnull[att - 1] = false;
							slot->tts_values[att - 1] = PointerGetDatum(cstring_to_text_with_len(sift_vstr_bytes(&sv), sv.len));
						}
					}
					else
					{
						sift_star_gather_bits(tp->rdim, kp->idx, &dr, 1, &val, nn);
						if (nn[0] & 1)
						{
							slot->tts_isnull[att - 1] = false;
							slot->tts_values[att - 1] = typid == INT2OID ? Int16GetDatum((int16) val) :
								typid == INT4OID ? Int32GetDatum((int32) val) :
								typid == DATEOID ? DateADTGetDatum((DateADT) val) :
								typid == BOOLOID ? BoolGetDatum(val != 0) : Int64GetDatum((int64) val);
						}
					}
				}
				break;
			case STWO_KEY_MONTH:
				slot->tts_isnull[att - 1] = false;
				slot->tts_values[att - 1] = DateADTGetDatum(sift_pag_month_first_day(g->month_bucket));
				break;
			case STWO_KEY_ATTR:
				{
					const int	d = tp->skbind[s].dim;
					const int64 gv = g->dim_keys[d];

					if (tp->skbind[s].is_str)
					{
						if (gv != SIFT_SCOPE_DIM_DICT_NULL)
						{
							char	   *owned = NULL;
							uint32		len = 0;
							const char *str = sift_scope_dict_get(&sc->meta, (uint32) gv, &len, &owned);

							if (str != NULL)
							{
								slot->tts_isnull[att - 1] = false;
								slot->tts_values[att - 1] = PointerGetDatum(cstring_to_text_with_len(str, (int) len));
								if (owned != NULL)
									pfree(owned);
							}
						}
					}
					else if (gv != SIFT_SCOPE_DIM_NULL)
					{
						slot->tts_isnull[att - 1] = false;
						slot->tts_values[att - 1] = typid == INT2OID ? Int16GetDatum((int16) gv) :
							typid == INT4OID ? Int32GetDatum((int32) gv) :
							typid == BOOLOID ? BoolGetDatum(gv != 0) : Int64GetDatum(gv);
					}
				}
				break;
			default:
				break;
		}
	}
	ExecStoreVirtualTuple(slot);
	MemoryContextSwitchTo(old);
}

static void
build_group_acc(const TwoScopePlan *tp, const TwoEmitGroup *g, AggAcc *acc)
{
	for (int j = 0; j < tp->outer_spec->naggs; j++)
	{
		const SiftTwoAggMap *am = &tp->ext->base.agg[j];
		const SiftAggCall *oa = &tp->outer_spec->agg[j];
		const AggSlotPlan *ap = &tp->aplan[j];

		acc[j] = (AggAcc) {0};
		switch (am->src)
		{
			case STWO_AGG_GROUPING:
				break;
			case STWO_AGG_FACT_COUNT:
			case STWO_AGG_FACT_NONNULL:
				acc[j].n = g->cnt;
				break;
			case STWO_AGG_FACT_AVG:
				if (oa->kind == SAGG_AVG || oa->kind == SAGG_SUM)
					acc[j] = fsum_of_double(g->avg_leaf.sum_f, (int64) g->cnt);
				else
				{
					acc[j].n = g->cnt;
					acc[j].v0 = (uint64) (oa->kind == SAGG_MIN ? g->min_bits : g->max_bits);
				}
				break;
			case STWO_AGG_ELEM_CNT_STAR:
				{
					const SiftCI128 s = ap->enum_idx >= 0 ? g->enum_leaf[ap->enum_idx].sum : g->cnt_leaf.sum;

					acc[j].n = g->cnt;
					acc_set_i128(&acc[j], (SiftI128) {.lo = (uint64) s,.hi = (int64) (s >> 64)});
				}
				break;
			case STWO_AGG_BIN_COUNT:
				{
					uint64		sum = 0;

					for (int b = 0; b < 5; b++)
						if ((ap->bin_mask >> b) & 1)
							sum += g->avg_bins.bin_n[b];
					acc[j].n = oa->kind == SAGG_SUM ? g->cnt : sum;
					acc[j].v0 = oa->kind == SAGG_SUM ? (uint64) sum : 0;
				}
				break;
			case STWO_AGG_DIST_ATTR:
			default:
				break;
		}
	}
}

static void
replicate_key_row0(SiftVec *v, uint32 n)
{
	if ((v->valid[0] & 1) == 0)
	{
		memset(v->valid, 0, ((n + 63) / 64) * sizeof(uint64));
		return;
	}
	for (uint32 w = 0; w < (n + 63) / 64; w++)
		v->valid[w] = w + 1 < (n + 63) / 64 || (n & 63) == 0 ? ~UINT64CONST(0) : (UINT64CONST(1) << (n & 63)) - 1;
	for (uint32 i = 1; i < n; i++)
	{
		switch (v->type)
		{
			case SVEC_I32:		((int32 *) v->data)[i] = ((int32 *) v->data)[0]; break;
			case SVEC_BOOL:		((uint8 *) v->data)[i] = ((uint8 *) v->data)[0]; break;
			case SVEC_F64:		((double *) v->data)[i] = ((double *) v->data)[0]; break;
			case SVEC_STRVIEW:	((SiftStrView *) v->data)[i] = ((SiftStrView *) v->data)[0]; break;
			case SVEC_DATUM:	((Datum *) v->data)[i] = ((Datum *) v->data)[0]; break;
			default:			((int64 *) v->data)[i] = ((int64 *) v->data)[0]; break;
		}
	}
}

static void
emit_one_target(const TwoScopePlan *tp, const SiftF2Scope *sc, SiftAggGroup *outer_group,
				const TwoEmitGroup *g, SiftVec *kv_buf, SiftVec **keyvec, ExprState *const *spine_expr,
				TupleTableSlot *sp, ExprContext *spine_cx, SiftVec *dv, SiftVec **argvec,
				const AggAcc *acc, MemoryContext batch_cx)
{
	const int	nkeys = tp->outer_spec->nkeys;
	MemoryContext old = MemoryContextSwitchTo(batch_cx);
	SiftBatchSel bs = {.n_raw = 1,.n_active = 1,.all_active = true,.mask = {1}};

	for (int i = 0; i < nkeys; i++)
	{
		const SiftTwoKeyPlan *kp = &tp->ext->keys[i];

		kv_buf[i].valid[0] = 0;
		kv_buf[i].len = 1;
		if (kp->kind == STWO_KEY_SPINE && sp != NULL)
		{
			bool		isnull = false;
			Datum		d;

			spine_cx->ecxt_outertuple = sp;
			d = ExecEvalExpr(spine_expr[i], spine_cx, &isnull);
			if (!isnull)
				put_datum_to_vec(&kv_buf[i], 0, tp->outer_spec->key[i].typid, d);
		}
		else if (kp->kind == STWO_KEY_CONST && !tp->ext->consts[kp->idx]->constisnull)
			put_datum_to_vec(&kv_buf[i], 0, tp->outer_spec->key[i].typid, tp->ext->consts[kp->idx]->constvalue);
		else if (kp->kind == STWO_KEY_RDIM_PAY)
			put_rdim_val_to_vec(tp->rdim, g->period_row, kp->idx, &kv_buf[i], 0);
		else if (kp->kind == STWO_KEY_MONTH)
		{
			((int32 *) kv_buf[i].data)[0] = sift_pag_month_first_day(g->month_bucket);
			kv_buf[i].valid[0] = 1;
		}
		else if (kp->kind == STWO_KEY_ATTR)
			put_dim_val_to_vec(sc, tp->kbind[i].dim, g->dim_keys[tp->kbind[i].dim], &kv_buf[i], 0);
	}
	MemoryContextSwitchTo(old);
	sift_agg_group_update_cells(outer_group, &bs, keyvec, NULL, acc);
	if (tp->need_dist_ent && g->neids > 0)
		for (int j = 0; j < tp->outer_spec->naggs; j++)
			if (tp->aplan[j].is_dist_ent)
			{
				const SiftAggClass cls = sift_agg_class(tp->outer_spec->agg[j].arg.typid);

				dv->type = cls == SAGG_C_I32 ? SVEC_I32 : SVEC_I64;
				argvec[j] = dv;
				for (uint32 off = 0; off < g->neids; off += SIFT_VEC_LEN)
				{
					const uint32 bn = Min(SIFT_VEC_LEN, g->neids - off);
					SiftBatchSel dbs = {.n_raw = (uint16) bn,.n_active = (uint16) bn,.all_active = true};

					for (uint32 w = 0; w < (bn + 63) / 64; w++)
						dbs.mask[w] = w + 1 < (bn + 63) / 64 || (bn & 63) == 0 ? ~UINT64CONST(0) : (UINT64CONST(1) << (bn & 63)) - 1;
					for (int i = 0; i < nkeys; i++)
					{
						kv_buf[i].len = (uint16) bn;
						replicate_key_row0(&kv_buf[i], bn);
					}
					dv->len = (uint16) bn;
					for (uint32 r = 0; r < bn; r++)
						if (dv->type == SVEC_I32)
							((int32 *) dv->data)[r] = (int32) g->eids[off + r];
						else
							((int64 *) dv->data)[r] = (int64) g->eids[off + r];
					sift_agg_group_update_dist_cells(outer_group, j, &dbs, keyvec, argvec, false);
				}
				argvec[j] = NULL;
			}
	MemoryContextReset(batch_cx);
	if (spine_cx != NULL)
		ResetExprContext(spine_cx);
}

void
two_scope_emit_groups(const TwoScopePlan *tp, const SiftF2Scope *sc, SiftAggGroup *outer_group,
					  struct TwoHash *spine_hash, TupleDesc arm_desc, const TwoEmitGroup *groups, uint32 ngroups)
{
	const int	nkeys = tp->outer_spec->nkeys;
	SiftVec		kv_buf[SIFT_AGG_MAX_KEYS] = {0};
	SiftVec	   *keyvec[SIFT_AGG_MAX_KEYS] = {0};
	ExprState  *spine_expr[SIFT_AGG_MAX_KEYS] = {0};
	SiftVec		dv = {0};
	SiftVec   **argvec = NULL;
	AggAcc	   *acc;
	TupleTableSlot *probe_slot = NULL;
	ExprContext *spine_cx = NULL;
	MemoryContext batch_cx;

	if (ngroups == 0)
		return;
	batch_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift two scope emit");
	for (int i = 0; i < nkeys; i++)
	{
		const Oid	typid = getBaseType(tp->outer_spec->key[i].typid);
		SiftVecType vt = tp->ext->keys[i].kind == STWO_KEY_MONTH ? SVEC_I32 :
			tp->ext->keys[i].kind == STWO_KEY_RDIM_PAY ?
			sift_agg_preagg_star_vec_type(tp->rdim, tp->ext->keys[i].idx) : outer_vec_type(typid);
		const bool	is_datum = vt == SVEC_DATUM;
		int16		typlen = 0;
		bool		typbyval = false;

		if (is_datum)
			get_typlenbyval(typid, &typlen, &typbyval);
		kv_buf[i] = (SiftVec) {
			.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
			.valid = palloc0((SIFT_VEC_WORDS + 1) * sizeof(uint64)),
			.dense = true,
			.type = vt,
			.typid = is_datum ? typid : InvalidOid,
			.typlen = is_datum ? typlen : 0,
			.typbyval = is_datum && typbyval
		};
		keyvec[i] = &kv_buf[i];
		if (tp->ext->keys[i].kind == STWO_KEY_SPINE && spine_hash != NULL)
			spine_expr[i] = ExecInitExpr((Expr *) list_nth((List *) tp->ext->outer_inputs, tp->ext->keys[i].idx), NULL);
	}
	if (spine_hash != NULL)
	{
		probe_slot = MakeSingleTupleTableSlot(arm_desc, &TTSOpsVirtual);
		spine_cx = CreateStandaloneExprContext();
	}
	acc = palloc(Max(tp->outer_spec->naggs, 1) * sizeof(AggAcc));
	if (tp->need_dist_ent)
	{
		dv = (SiftVec) {
			.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sizeof(int64) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
			.all_valid = true,
			.dense = true
		};
		argvec = palloc0(Max(sift_agg_spec_nvec(tp->outer_spec), 1) * sizeof(SiftVec *));
	}
	for (uint32 gi = 0; gi < ngroups; gi++)
	{
		const TwoEmitGroup *g = &groups[gi];

		build_group_acc(tp, g, acc);
		if (spine_hash != NULL)
		{
			TupleTableSlot *sp;

			build_probe_slot(tp, sc, g, probe_slot, batch_cx);
			sift_two_hash_probe(spine_hash, probe_slot);
			while ((sp = sift_two_hash_next(spine_hash)) != NULL)
				emit_one_target(tp, sc, outer_group, g, kv_buf, keyvec, spine_expr, sp, spine_cx, &dv, argvec, acc, batch_cx);
		}
		else
			emit_one_target(tp, sc, outer_group, g, kv_buf, keyvec, spine_expr, NULL, NULL, &dv, argvec, acc, batch_cx);
	}
	if (probe_slot != NULL)
		ExecDropSingleTupleTableSlot(probe_slot);
	if (spine_cx != NULL)
		FreeExprContext(spine_cx, true);
	MemoryContextDelete(batch_cx);
}
