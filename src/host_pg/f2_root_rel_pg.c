#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg.h"

typedef struct PColDefInfo
{
	int16		id, parent;
	uint8		kind, store;
	uint16		flags;
	int16		attno;
	uint8		col_type, scale, lanes, lane;
	bool		has_kinds, is_present;
	const char *name, *path;
	Oid			typid;
} PColDefInfo;
typedef struct PRelBuildCtx
{
	SiftF2Rel			 *cached;
	MemoryContext		  indexcxt;
	int					  ncols, schema_ncols, nscope, scope_time_leaf;
	bool				  preagg;
	const SiftPreaggDecl *preagg_decl;
	void				 *kll_ptr;
	int					  ko_n;
	uint8				  ko_flags[SIFT_KEY_ORDER_MAX];
	const char			 *ko_names[SIFT_KEY_ORDER_MAX];
	const char			 *rel_name, *skip_opt;
	int					  epoch_kind;
	uint32				  epoch_mult;
} PRelBuildCtx;

extern void sift_f2s3_relops_xact_cb_rs(int event);
extern void sift_f2s3_relops_subxact_cb_rs(int event, SubTransactionId my_subid,
										   SubTransactionId parent_subid);
static void
relops_xact_cb(XactEvent e, void *a pg_attribute_unused())
{
	sift_f2s3_relops_xact_cb_rs((int) e);
}

static void
relops_subxact_cb(SubXactEvent e, SubTransactionId my, SubTransactionId par,
				  void *a pg_attribute_unused())
{
	sift_f2s3_relops_subxact_cb_rs((int) e, my, par);
}

static void
fill_def_info(Relation rel, const SiftColDef *d, PColDefInfo *o)
{
	*o = (PColDefInfo){ d->id,
						d->parent,
						d->kind,
						d->store,
						d->flags,
						d->attno,
						d->type,
						d->scale,
						d->lanes,
						d->lane,
						d->path && sift_col_def_has_kinds(d),
						d->path && sift_col_def_is_present(d),
						d->name,
						d->path,
						(rel && d->attno > 0)
							? TupleDescAttr(RelationGetDescr(rel), d->attno - 1)->atttypid
							: InvalidOid };
}

int
f2r_max_leaves(void)
{
	return sift_limit(f2_leaves, SIFT_F2_MAX_COLS);
}

SiftStatus
f2r_parse_options(Relation rel, SiftColRel *r, char **names, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const char	  *pa = sift_col_options_preagg(rel);
		const char	  *bad;
		SiftPreaggDecl decl;
		bool		   off;
		sift_col_parse_compression(rel, names, r->schema->ncols, NULL);
		bad = sift_preagg_decl_parse(pa, r->schema, true, &decl, &off);
		if (bad)
			sift_col_option_error("preagg", pa, bad);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootHookRelops
{
	Oid				 relid;
	SubTransactionId subid;
} RootHookRelops;

SiftStatus
f2r_hook_relops(Relation rel, RootHookRelops *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		static bool hooked = false;
		if (!hooked)
		{
			sift_xact_callback(relops_xact_cb, NULL);
			sift_subxact_callback(relops_subxact_cb, NULL);
			hooked = true;
		}
		sift_xact_touch();
		out->relid = RelationGetRelid(rel);
		out->subid = GetCurrentSubTransactionId();
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootRelIds
{
	Oid				 relid;
	SubTransactionId subid;
} RootRelIds;

void
f2r_rel_ids(Relation rel, RootRelIds *out)
{
	out->relid = RelationGetRelid(rel);
	out->subid = GetCurrentSubTransactionId();
}

typedef struct RootPhysicalIndex
{
	bool physical;
	Oid	 oid;
} RootPhysicalIndex;

SiftStatus
f2r_physical_index(Relation rel, RootPhysicalIndex *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (rel->rd_rel->relkind != RELKIND_PARTITIONED_INDEX && RelationGetNumberOfBlocks(rel))
		{
			out->physical = true;
			out->oid = RelationGetRelid(rel);
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootRenameHash
{
	uint32 renamed;
	uint32 original;
} RootRenameHash;

SiftStatus
f2r_rename_hash(const SiftColSchema *sc, AttrNumber attno, const char *source, const char *target,
				RootRenameHash *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		SiftColDef *defs = memcpy(palloc(sc->ncols * sizeof(SiftColDef)), sc->cols,
								  sc->ncols * sizeof(SiftColDef));
		size_t		tolen = strlen(target);
		for (int i = 0; i < sc->ncols; i++)
			if (defs[i].attno == (int) attno && strncmp(defs[i].path, target, tolen) == 0)
				defs[i].path = psprintf("%s%s", (const char *) source, defs[i].path + tolen);
		out->renamed = sift_cschema_create(CurrentMemoryContext, defs, sc->ncols)->hash;
		out->original = sc->hash;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootSchemaHash
{
	bool   holds_rows;
	uint32 hash;
} RootSchemaHash;

SiftStatus
f2r_schema_hash(Relation rel, RootSchemaHash *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->holds_rows = sift_f2_holds_rows(rel);
		if (!out->holds_rows)
			out->hash = sift_col_rel(rel)->schema->hash;
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_invalidate(Relation rel, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		CacheInvalidateRelcache(rel);
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_reconcile(Relation rel, Datum before, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_col_warn_f2_deprecated_relopts(rel, before);
		sift_list_lookup_journal_alter(rel, before);
		sift_list_lookup_reset(rel, before);
		sift_col_alter_reconcile(rel);
	}
	SIFT_HOST_CATCH();

	return status;
}

void
f2r_def_info(const SiftColDef *def, PColDefInfo *info)
{
	fill_def_info(NULL, def, info);
}

void
f2r_schema_def_info(const SiftColSchema *schema, int col, PColDefInfo *info)
{
	fill_def_info(NULL, &schema->cols[col], info);
}

static bool
scope_key_supported(Relation rel, const SiftColDef *def)
{
	Oid type;
	if (def->path[0] || def->lanes > 1 || def->kind != SIFT_COLK_SCALAR)
		return false;
	if (def->store == SIFT_COLS_INT)
		return true;
	if (def->store != SIFT_COLS_STR || def->lane || def->parent >= 0 ||
		(def->flags & (SIFT_COLD_ASTEXT | SIFT_COLD_DERIVED | SIFT_COLD_LOSSY)))
		return false;
	type = TupleDescAttr(RelationGetDescr(rel), def->attno - 1)->atttypid;
	return type == TEXTOID || type == VARCHAROID || type == UUIDOID;
}
SiftStatus
f2r_scope_order(Relation rel, const SiftColRel *r, const char **out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (r->nscope > 0)
		{
			const SiftColDef *defs = r->schema->cols;
			int				  att = defs[r->scope_leaf[0]].attno;
			if (rel->rd_index->indkey.values[att - 1] > 0 && r->nleaves[att] > 0 &&
				scope_key_supported(rel, &defs[r->first[att]]))
			{
				const SiftColDef *key = &defs[r->first[att]];
				int				  tm = sift_scope_time_leaf(defs, r->scope_first);
				const char		 *name = quote_identifier(key->name);
				if (tm >= 0 && tm != key->id && !defs[tm].path[0])
					*out = psprintf("%s, %s", name, quote_identifier(defs[tm].name));
				else
					*out = name;
			}
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootBuildRel
{
	PColDefInfo *defs;
	bool		*is_json;
} RootBuildRel;

SiftStatus
f2r_build_rel(Relation rel, PRelBuildCtx *ctx, RootBuildRel *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		/* check-memory: allow no lock or catalog read before last use */
		SiftColRel *r = sift_col_rel(rel);
		ctx->cached = r->f2;
		if (!ctx->cached)
		{
			MemoryContext	old = MemoryContextSwitchTo(rel->rd_indexcxt);
			SiftPreaggDecl *decl = palloc0(sizeof(*decl));
			bool			off;
			const char	   *pa = sift_col_options_preagg(rel),
					   *bad = sift_preagg_decl_parse(pa, r->schema, false, decl, &off), *ts,
					   *terr;
			SiftF2KllCols		  kll;
			const SiftColOptions *o;

			if (bad)
				sift_col_option_error("preagg", pa, bad);
			bad =
				sift_preagg_buckets_parse(sift_col_options_buckets(rel), r->schema, false, decl);
			if (bad)
				sift_col_option_error("buckets", sift_col_options_buckets(rel), bad);
			ctx->preagg = !off && (sift_preagg_decl_any(decl) || sift_list_lookup_option(rel));
			ctx->preagg_decl = sift_preagg_decl_any(decl) ? decl : NULL;
			sift_f2_kll_columns(rel, r, sift_col_options_sketches(rel), &kll);
			ctx->kll_ptr = kll.n > 0 ? memcpy(palloc(sizeof(kll)), &kll, sizeof(kll)) : NULL;
#ifdef SIFT_TESTING
			sift_col_test_inval(rel);
#endif
			r = sift_col_rel(rel);
			o = sift_col_options(rel);
			ctx->indexcxt = rel->rd_indexcxt;
			ctx->ncols = r->nscope > 0 ? r->scope_first : r->schema->ncols;
			ctx->schema_ncols = r->schema->ncols;
			ctx->nscope = r->nscope;
			ctx->scope_time_leaf =
				r->nscope > 0 ? sift_scope_time_leaf(r->schema->cols, ctx->ncols) : -1;
			ctx->ko_n = o->ko_n;
			memcpy(ctx->ko_flags, o->ko_flags, sizeof(ctx->ko_flags));
			ctx->rel_name = RelationGetRelationName(rel);
			ctx->skip_opt = sift_col_options_skip_index(rel);
			for (int k = 0; k < o->ko_n; k++)
				ctx->ko_names[k] = (const char *) o + o->ko_name[k];

			ts = sift_col_options_time_slice(rel);
			terr = sift_epoch_parse(ts, (SiftEpochKind *) &ctx->epoch_kind, &ctx->epoch_mult);
			if (terr)
				sift_col_option_error("time_slice", ts, terr);
			if (r->shred)
				sift_col_shred_keep_payloads(r->shred);
			MemoryContextSwitchTo(old);
			out->defs = palloc_array(PColDefInfo, Max(r->schema->ncols, 1));
			out->is_json = palloc_array(bool, Max(r->schema->ncols, 1));
			for (int i = 0; i < r->schema->ncols; i++)
			{
				fill_def_info(rel, &r->schema->cols[i], &out->defs[i]);
				out->is_json[i] = r->json[r->schema->cols[i].attno];
			}
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

SiftStatus
f2r_publish_rel(Relation rel, SiftF2Rel *f, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_part_spec_stamp(&f->spec);
		sift_col_rel(rel)->f2 = f;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootRelSizes
{
	Size preagg;
	Size kll;
	Size identity;
} RootRelSizes;

void
f2r_rel_sizes(RootRelSizes *out)
{
	out->preagg = sizeof(SiftPreaggDecl);
	out->kll = sizeof(SiftF2KllCols);
	out->identity = sizeof(SiftPartColIdentity);
}

SiftStatus
f2r_key_values(const SiftColRel *r, const SiftF2Rel *f, SiftColValue *vals, ItemPointer tid,
			   const Datum *values, const bool *isnull, uint64 *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		for (int k = 0; k < f->nkey; k++)
		{
			const SiftColDef *d = &r->schema->cols[f->key_cols[k]];
			vals[k] = (SiftColValue){ .isnull = isnull[d->attno - 1] };
			if (!vals[k].isnull)
				sift_col_datum_values(d, values[d->attno - 1], r->name[d->attno], &vals[k]);
		}
		*out = sift_f2_tid(tid);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootJsonKey
{
	Jsonb *doc;
	bool   found;
} RootJsonKey;

SiftStatus
f2r_root_key(MemoryContext cx, const Datum *values, int att, Jsonb *cached, char *key, uint32 len,
			 RootJsonKey *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		Jsonb		 *doc = cached ? cached : DatumGetJsonbP(values[att]);
		JsonbValue	  jk = { .type = jbvString, .val.string = { .len = len, .val = key } };
		out->doc = doc;
		out->found = !JB_ROOT_IS_OBJECT(doc) &&
					 findJsonbValueFromContainer(&doc->root, JB_FOBJECT | JB_FARRAY, &jk) != NULL;
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootMakeRow
{
	Datum				*detoasted;
	const SiftColSchema *schema;
	SiftColValue		*vals;
	SiftColValue	   **elems;
	uint64				 tid;
	uint64				 det;
	bool				 no_roots;
} RootMakeRow;

SiftStatus
f2r_make_row(Relation rel, const SiftF2Rel *f, MemoryContext rowcxt, ItemPointer tid,
			 const Datum *values, const bool *isnull, bool writing, RootMakeRow *out,
			 SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		MemoryContext old = MemoryContextSwitchTo(rowcxt);
		/* check-memory: allow no lock or catalog read before last use */
		SiftColRel *r = sift_col_rel(rel);
		Datum	   *detoasted = palloc(Max(r->natts, 1) * sizeof(Datum));
		SiftColRow	row;
		uint64		det = 0;
#ifdef SIFT_TESTING
		bool key_att[INDEX_MAX_KEYS] = { false };
		for (int k = 0; writing && k < f->nkey; k++)
			key_att[r->schema->cols[f->key_cols[k]].attno - 1] = true;
#endif
		for (int a = 0; a < r->natts; a++)
		{
			detoasted[a] = values[a];
			if (!isnull[a] && r->attlen[a + 1] == -1 &&
				(VARATT_IS_EXTERNAL(DatumGetPointer(values[a])) ||
				 VARATT_IS_COMPRESSED(DatumGetPointer(values[a]))))
			{
#ifdef SIFT_TESTING
				det += writing && !key_att[a];
#endif
				detoasted[a] = PointerGetDatum(PG_DETOAST_DATUM(values[a]));
			}
		}
		MemoryContextSwitchTo(old);
		r = sift_col_rel(rel);
		sift_col_make_row(r, tid, detoasted, isnull, &row, rowcxt);
		for (int a = 1; a <= r->natts; a++)
			if (!r->json[a] && !isnull[a - 1] && row.val[r->first[a]].overflow &&
				r->attlen[a] == -1)
			{
				SiftColValue *v = &row.val[r->first[a]];
				v->xp = DatumGetPointer(detoasted[a - 1]);
				v->xplen = VARSIZE_ANY(v->xp);
			}
		out->tid = sift_f2_tid(tid);
		out->det = det;
		out->no_roots = sift_test_no_roots;
		out->detoasted = detoasted;
		out->schema = r->schema;
		out->vals = row.val;
		out->elems = row.elem;
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootBoundsSpec
{
	const SiftF2Rel *f;
	int				 nsort;
	int				 first_time;
	int				 second_time;
	uint32			 key_sig;
} RootBoundsSpec;

SiftStatus
f2r_bounds_spec(Relation rel, RootBoundsSpec *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const SiftF2Rel *f = sift_f2_rel(rel);
		out->f = f;
		out->nsort = f->spec.nsort;
		out->first_time = f->spec.time_cols[0];
		out->second_time = f->spec.time_cols[1];
		if (f->spec.nsort > 0)
			out->key_sig = sift_f2_spec_key_sig(&f->spec);
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootTimeValue
{
	bool found;
	bool expression;
} RootTimeValue;

SiftStatus
f2r_time_value(Relation rel, Relation heap, HeapTuple tup, const Datum *values,
			   const bool *isnull, SiftColValue *val, int col, bool from_tuple,
			   RootTimeValue *out, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		/* check-memory: allow no lock or catalog read before last use */
		const SiftColRel *r = sift_col_rel(rel);
		const SiftColDef *d = col < r->schema->ncols ? &r->schema->cols[col] : NULL;
		if (d && d->attno > 0 && !r->json[d->attno])
		{
			Datum dv = 0;
			bool  dn = false;
			if (from_tuple)
			{
				AttrNumber ha = rel->rd_index->indkey.values[d->attno - 1];
				out->expression = ha == InvalidAttrNumber;
				if (!out->expression)
					dv = heap_getattr(tup, ha, RelationGetDescr(heap), &dn);
			}
			else
			{
				dn = isnull[d->attno - 1];
				dv = values[d->attno - 1];
			}
			if (!out->expression)
			{
				*val = (SiftColValue){ .isnull = dn };
				if (!dn)
					sift_col_datum_values(d, dv, r->name[d->attno], val);
				out->found = true;
			}
		}
	}
	SIFT_HOST_CATCH();

	return status;
}

typedef struct RootStageRow
{
	SiftColRel	 *r;
	MemoryContext rowcxt;
	SiftTxnStage *stage;
	int			  source;
	uint64		  tid;
} RootStageRow;

SiftStatus
f2r_stage_row(Relation rel, const SiftF2Rel *f, ItemPointer tid, RootStageRow *out,
			  SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		out->r = sift_col_rel(rel);
		out->rowcxt = sift_col_rel_rowcxt(out->r);
		out->stage = sift_stage_get(rel, &f->spec);
		out->source = out->stage->row_source;
		out->tid = sift_f2_tid(tid);
	}
	SIFT_HOST_CATCH();

	return status;
}
