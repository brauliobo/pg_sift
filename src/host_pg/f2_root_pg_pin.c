#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg_storage.h"

typedef struct SiftPinPart
{
	SiftF2PartPin *pin;
	SiftF2PinSlot *pin_slot;
	PartPreds pp;
	const SiftColPred *preds;
	int npreds;
	const SiftColSchema *schema;
	bool tids_unneeded;
	const void *host;
} SiftPinPart;

static void
pin_replay_one(Relation rel, Snapshot snap, F2Scan *s, SiftPinReplay replay, void *rarg,
			   const SiftPinPart *pt, uint32 g, const SiftPinReplayGranule *preloaded)
{
	const SiftPartDesc *part;
	bool tu;
	struct SiftPinWin *taken;
	if (pt->host)
		return replay(rarg, pt->host, pt->pin, g);
	part = s->part;
	tu = s->tids_unneeded;
	taken = s->pinwin;
	s->pinwin = NULL;
	s->preloaded = preloaded;
	s->part = &pt->pin->desc;
	s->tids_unneeded = pt->tids_unneeded;
	PG_TRY();
	{
		if (s->part_sink)
			sift_f2_call_part_sink(s, s->part, false, &s->tids_unneeded);
		scan_span(rel, s, pt->schema, pt->pin, &pt->pp, g, g + 1, NULL, snap);
	}
	PG_FINALLY();
	{
		s->pinwin = taken;
		s->preloaded = NULL;
		s->part = part;
		s->tids_unneeded = tu;
	}
	PG_END_TRY();
}

SiftStatus
sift_f2s3_pin_win_init_cx_try(void *w_ptr, MemoryContextCallbackFunction drop_cb,
							  MemoryContext *cx_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift pin window");
		MemoryContextCallback *cb = MemoryContextAllocZero(cx, sizeof(*cb));
#ifdef SIFT_TESTING
		sift_cfilt_shm_ensure();
#endif
		cb->func = drop_cb;
		cb->arg = w_ptr;
		MemoryContextRegisterResetCallback(cx, cb);
		*cx_out = cx;
	}
	SIFT_HOST_CATCH();
	return status;
}

void
sift_f2s3_pin_win_release_part(SiftPinPart *c_part)
{
	SiftF2PartPin *pin = c_part->pin_slot->pin;
	if (pin)
	{
		sift_f2_pin_slot_detach(c_part->pin_slot);
		pin->ext_holds--;
		sift_f2_pin_release(pin);
	}
}

SiftStatus
sift_f2s3_pin_win_memo_new_try(SiftArena *arena, SiftStrMemo **out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*out = sift_arena_alloc0(arena, sizeof(SiftStrMemo), SIFT_ARENA_ALIGN);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_pin_win_attach_part_try(MemoryContext cx, const SiftColSchema *schema, SiftF2PartPin *pin,
								  const PartPreds *pp, const SiftColPred *preds, int npreds,
								  bool tids_unneeded, const void *host, SiftPinPart **c_part_out,
								  uint64 *part_gen_out, const SiftCfiltPred **pp_cf_out,
								  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftPinPart *p = MemoryContextAllocZero(cx, sizeof(*p));
		p->pin = pin;
		p->pin_slot = MemoryContextAlloc(cx, sizeof(SiftF2PinSlot));
		sift_f2_pin_slot_attach(pin, p->pin_slot, NULL);
		pin->refcnt++;
		pin->ext_holds++;
		p->pp = *pp;
		p->pp.cd_map = NULL;
		p->preds = preds;
		p->npreds = npreds;
		p->schema = schema;
		p->tids_unneeded = tids_unneeded;
		p->host = host;
		*c_part_out = p;
		*part_gen_out = pin->part_gen;
		*pp_cf_out = pp->cf;
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_pin_eligible(const SiftColSchema *schema, const PartPreds *pp, uint32 granule, const bool *want,
				 int ncols, bool *eligible)
{
	*eligible = true;
	for (int k = 0; k < ncols; k++)
	{
		const SiftColDef *col = &schema->cols[k];
		if (want[k] &&
			(sift_f2_exc_has(pp->exc, pp->nexc, granule, k) ||
			 (col->path[0] && (!sift_col_def_has_kinds(col) || sift_col_def_is_wide(col)))))
		{
			*eligible = false;
			break;
		}
	}
}

SiftStatus
sift_f2s3_pin_win_take_check_try(F2Scan *s, SiftF2PartPin *pin, const PartPreds *pp, uint32 g,
								 const bool *decided, const SiftPendDelIndex *px,
								 SiftPinPartOk part_ok, void *part_arg, bool *ok_out,
								 const SiftColPred **preds_out, int *npreds_out,
								 bool *tids_unneeded_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		bool ok = !px && !s->cands && !s->bridge && s->sink && !s->sink_maybe && !s->heap_decide &&
				  !s->survey && !sift_cdi_map_granule(pp->cd_map, g) &&
				  !(pp->sub_km && pp->sub_km->has_sub && (pp->sub_plan || pp->sub_time_use)) &&
				  part_ok(part_arg, &pin->desc);
		for (int k = 0; ok && k < s->npreds; k++)
			if (!decided[k] &&
				(!s->cf_ok[k] || (s->preds[k].op != SIFT_COLOP_KEY_EXISTS &&
								  sift_f2_exc_has(pp->exc, pp->nexc, g, s->preds[k].col))))
				ok = false;
		*ok_out = ok;
		*preds_out = s->preds;
		*npreds_out = s->npreds;
		*tids_unneeded_out = s->tids_unneeded;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_pin_win_table_preds_try(MemoryContext cx, const SiftColSchema *schema,
								  const SiftColPred *preds, int npreds, SiftCfiltPred **tcf_out,
								  bool **tcf_ok_out, bool *ok_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftCfiltPred *compiled = MemoryContextAlloc(cx, Max(npreds, 1) * sizeof(*compiled));
		bool *valid = MemoryContextAllocZero(cx, Max(npreds, 1) * sizeof(bool));
		bool ok = true;
		for (int k = 0; ok && k < npreds; k++)
		{
			valid[k] = sift_cfilt_compile(&compiled[k], &schema->cols[preds[k].col], &preds[k]);
			ok = valid[k];
		}
		*tcf_out = compiled;
		*tcf_ok_out = valid;
		*ok_out = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_pin_predicates(MemoryContext cx, Relation rel, const SiftColSchema *schema,
				   const SiftF2PartPin *pin, const SiftColPred *preds, SiftCfiltPred *filters,
				   const bool *valid, PartPreds *pp, const SiftVariantExcSummary *exceptions,
				   int count, int nexc, bool reuse, bool *ready, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		memset(pp, 0, sizeof(*pp));
		*ready = !pin->col_map;
		if (*ready)
		{
			pp->exc = exceptions;
			pp->nexc = nexc;
			if (reuse)
				pp->cf = filters;
			else if (count > 0)
			{
				MemoryContext old = MemoryContextSwitchTo(cx);
				pp->cf =
					memcpy(palloc(count * sizeof(*filters)), filters, count * sizeof(*filters));
				sift_f2_part_cfilt(rel, pin->part, schema, pp->exc, nexc, preds, count, valid,
								   pp->cf);
				MemoryContextSwitchTo(old);
			}
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_pin_reserve(MemoryContext cx, const SiftPinPart *part, const bool *decided, bool *want,
				SiftPinSlot *slot, Size capacity, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		for (int k = 0; k < part->npreds; k++)
			if (!decided || !decided[k])
				want[part->preds[k].col] = true;
		if (capacity > slot->slab_cap)
		{
			void *slab = MemoryContextAllocAligned(cx, capacity, SIFT_ARENA_ALIGN, MCXT_ALLOC_HUGE);
			if (slot->slab)
				pfree(slot->slab);
			slot->slab = slab;
			slot->slab_cap = capacity;
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_pin_dicts(SiftGranuleView *view, const bool *want, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_granule_prepare_dicts(view, want);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_pin_win_replay_try(Relation rel, Snapshot snap, F2Scan *scan, SiftPinReplay replay,
							 void *replay_arg, const SiftPinPart *c_part, uint32 g,
							 const SiftPinReplayGranule *preloaded, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		pin_replay_one(rel, snap, scan, replay, replay_arg, c_part, g, preloaded);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_pin_win_drain_batch_try(Relation rel, Snapshot snap, F2Scan *scan, SiftPinReplay replay,
								  void *replay_arg, const SiftPinPart *c_part, const uint32 *gids,
								  const bool *const *decideds, int n, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftLazyGranule batch[SIFT_GRANULE_READ_BATCH];
		CHECK_FOR_INTERRUPTS();
		sift_lazy_granule_open_batch(rel, c_part->pin->part, c_part->pin->gdir, gids, n, batch);
		for (int j = 0; j < n; j++)
		{
			SiftPinReplayGranule pr = {&batch[j], decideds[j]};
			load_rest(rel, scan, c_part->schema, &batch[j], pr.decided, !c_part->tids_unneeded);
			pin_replay_one(rel, snap, scan, replay, replay_arg, c_part, gids[j], &pr);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

bool
sift_f2s3_pin_win_json_has_kinds(const SiftColDef *defs, const int *leaves, int nleaves)
{
	for (int i = 0; i < nleaves; i++)
		if (sift_col_def_has_kinds(&defs[leaves[i]]))
			return true;
	return false;
}

MemoryContext
sift_f2s3_pin_win_scan_cx_swap(F2Scan *scan, MemoryContext new_cx)
{
	MemoryContext old = scan->caller_cx;
	scan->caller_cx = new_cx;
	return old;
}

void
sift_f2s3_pin_slot_part_preds(const SiftPinPart *c_part, int *npreds_out,
							  const SiftCfiltPred **cf_out, Size *cf_stride_out)
{
	*npreds_out = c_part->npreds;
	*cf_out = c_part->pp.cf;
	*cf_stride_out = sizeof(SiftCfiltPred);
}

void
sift_f2s3_pin_slot_err_serial(SiftErr *err, int k)
{
	sift_err_fill(err, SIFT_ERR_SERIAL, k, 0, "a predicate the stored chunk cannot test");
}

bool
sift_f2s3_pin_slot_decode_view_a(const SiftPinPart *c_part, const SiftGranuleView *view,
								 uint32 nrows_gran, SiftArena *arena, SiftErr *err,
								 const SiftStrMemo *memo, int leaf, bool codes, const uint16 *rows,
								 int nrows, ColView *out)
{
	return sift_f2_decode_view_a(arena, err, memo, &c_part->schema->cols[leaf], view, leaf,
								 (uint16) nrows_gran, codes, rows, nrows, out);
}
