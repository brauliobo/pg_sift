#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg.h"

typedef struct PAutoCandInfo
{
	AttrNumber hatt;
	bool	   is_time, is_fk, is_unique;
	char	   name[68];
} PAutoCandInfo;
extern void sift_f2s3_index_choices_rs(Relation rel, void *rsi, const char *qname, bool is_index);
extern Datum sift_f2s3_col_clustering_sql_rs(FunctionCallInfo fcinfo, Oid relid, double width);
Datum
sift_f2_col_clustering(PG_FUNCTION_ARGS)
{
	return sift_f2s3_col_clustering_sql_rs(fcinfo, PG_GETARG_OID(0), PG_GETARG_FLOAT8(1) / 100.0);
}

Datum
sift_f2_index_choices(PG_FUNCTION_ARGS)
{
	SiftApiRel r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(((ReturnSetInfo *) fcinfo->resultinfo)->setDesc,
						(const Oid[9]){ TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID, TEXTOID,
										TEXTOID, TEXTOID, TEXTOID },
						9, 9);
	sift_f2s3_index_choices_rs(r.rel, fcinfo->resultinfo,
							   quote_identifier(RelationGetRelationName(r.rel)),
							   r.am == SIFT_API_COL);
	sift_api_close(&r, AccessShareLock);
	PG_RETURN_NULL();
}

typedef struct SampleCopy
{
	SiftColSample	 *sample;
	SiftColSampleRow *rows;
	int				  range;
	Size			  bytes;
	Size			  limit;
} SampleCopy;
static bool
ord_copy_cb(TupleTableSlot *slot, int range, void *arg)
{
	SampleCopy *copy = arg;
	bool		free_tuple;
	HeapTuple	tuple = ExecFetchSlotHeapTuple(slot, false, &free_tuple);
	Size		bytes = HEAPTUPLESIZE + tuple->t_len;
	if (copy->range != range)
	{
		copy->range = range;
		copy->bytes = 0;
	}
	if (copy->bytes + bytes <= copy->limit)
	{
		copy->bytes += bytes;
		copy->rows[copy->sample->nrows++] = (SiftColSampleRow){ heap_copytuple(tuple), range };
	}
	if (free_tuple)
		heap_freetuple(tuple);
	return true;
}

typedef struct RootIndexSize
{
	int			ncols;
	BlockNumber blocks;
} RootIndexSize;

SiftStatus
f2r_index_size(Relation rel, bool is_index, RootIndexSize *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (is_index)
			out->ncols = sift_col_rel(rel)->schema->ncols;
		out->blocks = RelationGetNumberOfBlocks(rel);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_column_name(Relation rel, int col, char *buf, Size capacity, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const SiftColDef *d = &sift_col_rel(rel)->schema->cols[col];
		const char		 *name = sift_col_def_has_path(d)
									 ? d->path
									 : NameStr(TupleDescAttr(rel->rd_att, d->attno - 1)->attname);
		strlcpy(buf, name, capacity);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_emit_choice(ReturnSetInfo *rsi, const char *qname, const char *choice, const char *value,
				const char *cost, const char *why, const char *off, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Datum values[9] = { 0 };
		bool  nulls[9] = { false, false, false, !cost, true, false, !off, true, false };
		values[0] = CStringGetTextDatum(choice);
		values[1] = CStringGetTextDatum("auto");
		values[2] = CStringGetTextDatum(value);
		if (cost)
			values[3] = CStringGetTextDatum(cost);
		values[5] = CStringGetTextDatum(why);
		if (off)
			values[6] = CStringGetTextDatum(replace_percent_placeholders(off, "off", "s", qname));
		values[8] = CStringGetTextDatum("FORMAT.md");
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, values, nulls);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_scalar_int(Relation rel, int col, bool *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const SiftColDef *d = &sift_col_rel(rel)->schema->cols[col];
		*out = d->store == SIFT_COLS_INT && d->kind == SIFT_COLK_SCALAR && !d->lane;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_pin_part(Relation rel, const SiftPartDesc *desc, uint32 part_id, SiftF2PartPin **out,
			 SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out = sift_f2_pin_hold(sift_f2_scan_pin(rel, desc, part_id));
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_unhold(SiftF2PartPin *pin)
{
	sift_f2_pin_unhold(pin);
}

SiftStatus
f2r_emit_cluster(ReturnSetInfo *rsi, Relation idx, int col, int64 units, SiftClusterZone *zones,
				 int64 n, int64 nbad, double width, bool scored, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		SiftLeafClust lc = { 0 };
		if (scored)
			sift_col_leaf_clustering(zones, n, nbad, width, &lc);
		sift_col_emit_clustering_row(rsi, idx, col, &sift_col_rel(idx)->schema->cols[col], units,
									 &lc, scored);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_parents(Relation rel, Relation idx, Oid *tables, Oid *indexes, AttrNumber *atts, int *out,
			SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		SiftConnSpecs *sp = sift_conn_specs(idx);
		SiftConnParent rf[SIFT_CONN_MAX_CONNECTIONS];
		int			   n = sift_conn_parents(rel, idx, sp, rf);
		for (int i = 0; i < n; i++)
		{
			tables[i] = rf[i].table;
			indexes[i] = rf[i].index;
			atts[i] = get_attnum(rf[i].table, rf[i].spec->parent_key);
		}
		if (sp)
			sift_conn_specs_free(sp);
		*out = n;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootOpenParent
{
	Relation parent;
	Relation idx;
	bool	 tracking;
} RootOpenParent;

SiftStatus
f2r_open_parent(Oid table_oid, Oid index_oid, RootOpenParent *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->parent = table_open(table_oid, NoLock);
		out->idx = index_open(index_oid, AccessShareLock);
		out->tracking = sift_col_track_on(out->idx);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_lock_parent(Relation rel, bool brief, bool *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (brief)
			*out = CheckRelationLockedByMe(rel, ShareRowExclusiveLock, true) ||
				   sift_col_hear_lock_briefly(RelationGetRelid(rel), ShareRowExclusiveLock);
		else
			*out = CheckRelationLockedByMe(rel, ShareLock, true) ||
				   ConditionalLockRelationOid(RelationGetRelid(rel), ShareUpdateExclusiveLock);
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_close_parent(Relation rel, Relation idx, bool unlock)
{
	if (idx)
		index_close(idx, unlock ? AccessShareLock : NoLock);
	if (rel)
		table_close(rel, NoLock);
}

SiftStatus
f2r_parent_index(Relation rel, Oid oid, AttrNumber att, bool enable_tracking, Relation *out,
				 SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation pi = index_open(oid, ShareUpdateExclusiveLock);
		if (enable_tracking)
		{
			if (!sift_col_track_on(pi))
				sift_col_set_option(pi, "track_changes",
									get_attname(RelationGetRelid(rel), att, false));
			index_close(pi, NoLock);
		}
		else
			*out = pi;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_route_parents(Relation rel, Relation idx, bool *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (strcmp(sift_col_options_connect(idx), "auto") == 0)
			sift_conn_auto(rel, idx);
		sift_conn_route_check_parents(rel, idx, SIFT_FORMAT2_MAJOR);
		*out = OidIsValid(sift_col_ric_origin(idx));
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_resolve(Relation rel, Relation idx, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_conn_resolve(rel, idx);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootJournalInfo
{
	Oid	 index_oid;
	Oid	 heap_oid;
	bool tracking;
	bool has_origin;
} RootJournalInfo;

SiftStatus
f2r_journal_info(Relation rel, Relation idx, RootJournalInfo *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_phase_visit(sift_resource_id(col_journal_connect, needs_journal_visits, count));
		out->index_oid = RelationGetRelid(idx);
		out->heap_oid = RelationGetRelid(rel);
		out->tracking = sift_col_track_on(idx);
		out->has_origin = OidIsValid(sift_col_ric_origin(idx));
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_swap_origin(Relation rel, Relation idx, Oid *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_phase_visit(sift_resource_id(col_journal_connect, needs_journal_visits, count));
		*out = sift_col_swap_origin(rel, idx, false);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootNativeOrder
{
	int	 nkeys;
	bool eligible;
} RootNativeOrder;

SiftStatus
f2r_native_order(Relation rel, F2RsNativeOrderColC *cols, RootNativeOrder *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		int				  nk = IndexRelationGetNumberOfKeyAttributes(rel);
		const SiftF2Rel	 *f;
		const SiftColRel *r;
		if (!sift_col_is_scope_journal(rel) && sift_col_ops(rel)->major == SIFT_FORMAT2_MAJOR &&
			nk <= SIFT_BOUND_COMPS && !(r = sift_col_rel(rel))->stale && !r->nscope &&
			(f = sift_f2_rel(rel))->nkey == nk)
		{
			for (int k = 0; k < nk; k++)
			{
				const SiftColDef *d = &r->schema->cols[f->key_cols[k]];
				cols[k] = (F2RsNativeOrderColC){ d->attno,
												 rel->rd_index->indkey.values[k],
												 rel->rd_indoption[k],
												 d->flags,
												 (int32) f->kinds[f->key_cols[k]],
												 d->type,
												 d->lane,
												 d->kind,
												 f->spec.sort_flags[k],
												 d->path[0] == '\0' };
			}
			out->eligible = true;
			out->nkeys = nk;
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootDefFields
{
	uint8  col_type;
	uint8  lane;
	uint8  kind;
	uint16 flags;
	bool   path_empty;
} RootDefFields;

void
f2r_def_fields(const SiftColDef *d, RootDefFields *out)
{
	out->col_type = d->type;
	out->lane = d->lane;
	out->kind = d->kind;
	out->flags = d->flags;
	out->path_empty = !d->path[0];
}

SiftStatus
f2r_visit_stored(Relation rel, const SiftColSample *s, SiftColSampleVisit visit, void *arg,
				 SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TupleTableSlot *slot = MakeSingleTupleTableSlot(RelationGetDescr(rel), &TTSOpsHeapTuple);
		for (int i = 0; i < s->nrows; i++)
		{
			ExecStoreHeapTuple(s->rows[i].tuple, slot, false);
			visit(slot, s->rows[i].range, arg);
		}
		ExecDropSingleTupleTableSlot(slot);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_scan_range(Relation rel, Snapshot snap, TupleTableSlot *slot, BlockNumber start,
			   BlockNumber len, int range, int limit, int seen, SiftColSampleVisit visit,
			   void *arg, int *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ItemPointerData lo, hi;
		TableScanDesc	scan;
		ItemPointerSet(&lo, start, FirstOffsetNumber);
		ItemPointerSet(&hi, start + len - 1, MaxOffsetNumber);
		scan = sift_table_beginscan_tidrange(rel, snap, &lo, &hi);
		*out = seen;
		while (*out < limit && table_scan_getnextslot_tidrange(scan, ForwardScanDirection, slot))
			*out += visit(slot, range, arg);
		table_endscan(scan);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootScanOpen
{
	Snapshot		snap;
	TupleTableSlot *slot;
} RootScanOpen;

SiftStatus
f2r_scan_open(Relation rel, RootScanOpen *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->snap = RegisterSnapshot(GetTransactionSnapshot());
		out->slot = table_slot_create(rel, NULL);
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_scan_close(Snapshot snap, TupleTableSlot *slot)
{
	if (slot)
		ExecDropSingleTupleTableSlot(slot);
	if (snap)
		UnregisterSnapshot(snap);
}

SiftStatus
f2r_copy_sample(Relation rel, SiftColSample *s, Size budget, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		SampleCopy copy = { .sample = s };
		copy.rows = palloc_array(SiftColSampleRow, s->capacity);
		if (s->nranges > 0)
		{
			copy.limit = Max((Size) BLCKSZ, budget / s->nranges);
			sift_col_sample_visit(rel, s, ord_copy_cb, &copy);
		}
		s->rows = copy.rows;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootAutoPaths
{
	bool pending;
	bool paths_pending;
} RootAutoPaths;

SiftStatus
f2r_auto_paths(Relation rel, Relation idx, const SiftColSample *sample, RootAutoPaths *out,
			   SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const char *order;
		if (!IsBinaryUpgrade && strcmp(sift_col_options_row_key(idx), "auto") == 0 &&
			sift_col_track_deaf(rel))
			sift_col_set_option(idx, "track_changes", "off");
		if (sift_col_paths_redecide(idx))
			sift_col_auto_paths(rel, idx, sample);
		order = sift_col_options_key_order(idx);
		if (*order)
			out->pending = sift_col_key_order_auto_pending(idx);
		if (!*order || out->pending)
		{
			const char *scope = sift_f2_scope_key_order(idx, sift_col_rel(idx));
			if (scope)
			{
				sift_col_set_option(idx, "key_order", psprintf("auto: %s", scope));
				out->pending = false;
			}
		}
		out->paths_pending = sift_col_rel(idx)->paths_pending;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_candidates(Relation rel, Relation idx, PAutoCandInfo *candidates, int capacity, int *out,
			   SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		int n = 0;
		for (int i = 0, natts = IndexRelationGetNumberOfKeyAttributes(idx);
			 i < natts && n < capacity; i++)
		{
			Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), i);
			AttrNumber		  h = idx->rd_index->indkey.values[i];
			if (h && ord_key_type(a->atttypid) && !strchr(NameStr(a->attname), ','))
			{
				PAutoCandInfo *cand = &candidates[n++];
				cand->hatt = h;
				cand->is_time = ord_is_time(a->atttypid);
				cand->is_fk = sift_attr_is_fk(rel, h);
				cand->is_unique = sift_attr_is_unique(rel, h);
				strlcpy(cand->name, NameStr(a->attname), sizeof(cand->name));
			}
		}
		*out = n;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_sample_values(Relation rel, const SiftColSample *s, const AttrNumber *hatts, int nc,
				  uint32 rows, int64 *vals, bool *nulls, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TupleDesc desc = RelationGetDescr(rel);
		for (uint32 r = 0; r < rows; r++)
			for (int i = 0; i < nc; i++)
			{
				bool  isnull;
				Datum d = heap_getattr(s->rows[(uint64) r * s->nrows / rows].tuple, hatts[i],
									   desc, &isnull);
				Oid	  t = TupleDescAttr(desc, hatts[i] - 1)->atttypid;
				nulls[r * nc + i] = isnull;
				if (!isnull)
					vals[r * nc + i] = ord_value(t, d);
			}
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_set_key_order(Relation rel, Relation idx, AttrNumber entity, AttrNumber time_att,
				  SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const char *first = entity > 0 ? get_attname(RelationGetRelid(rel), entity, false) : NULL;
		const char *second =
			time_att > 0 ? get_attname(RelationGetRelid(rel), time_att, false) : NULL;
		if (first && second)
			sift_col_set_option(idx, "key_order", psprintf("auto: %s, %s", first, second));
		else
		{
			const char *name = first ? first : second;
			sift_col_set_option(idx, "key_order", psprintf("auto: %s", name ? name : ""));
		}
	}
	SIFT_HOST_CATCH();

	return status;
}
