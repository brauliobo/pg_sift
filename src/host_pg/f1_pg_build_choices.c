/*
 * src/host_pg/f1_pg_build_choices.c - Thin PG catalog/SRF leaf primitives for choices/help
 * (derivation and formatting live in r3_f1_bm_ffi/build/choices_driver.rs) and PG parallel build workers.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include <math.h>
#include "access/parallel.h"
#include "agg/refuse.h"
#include "catalog/pg_constraint.h"
#include "col/f1/build.h"
#include "col/f1/build/choices_gen.h"
#include "col/f1/build/int.h"
#include "col/f1/colspool.h"
#include "common/percentrepl.h"
#include "core/build_progress.h"
#include "core/parbuild.h"
#include "core/test_phase.h"
#include "core/waits.h"
#include "datatype/timestamp.h"
#include "nodes/parsenodes.h"
#include "nodes/plannodes.h"
#include "optimizer/paths.h"
#include "pgstat.h"
#include "storage/condition_variable.h"
#include "tcop/pquery.h"
#include "utils/portal.h"
#include "utils/wait_event.h"
PG_FUNCTION_INFO_V1(sift_col_index_choices);
PG_FUNCTION_INFO_V1(sift_help);
const char *sift_col_final_name(Relation index) {
	Oid o = sift_col_ric_origin(index);
	return OidIsValid(o) ? sift_rel_name(o) : RelationGetRelationName(index);
}
const char *sift_col_index_ref(Relation index) {
	return quote_identifier(sift_col_final_name(index));
}
const char *sift_cpg_ch_leaf_name(void *idx, const SiftColDef *d) {
	return sift_col_leaf_name((Relation)idx, d);
}
uint64 sift_cpg_ch_chunks(void *idx, int c, uint32 f, bool any) {
	return sift_col_gorder_chunks((Relation)idx, c, f, any);
}
const char *sift_cpg_ch_grp_reason(void *h, void *idx, const char *col) {
	return sift_col_group_reason((Relation)h, (Relation)idx, col);
}
void sift_cpg_ch_help_row(void *rsi_p, const char *const *cells, int n) {
	ReturnSetInfo *rsi = rsi_p;
	Datum v[10];
	bool nulls[10];
	for (int c = 0; c < n; c++) {
		nulls[c] = cells[c][0] == '\0';
		v[c] = nulls[c] ? (Datum)0 : CStringGetTextDatum(cells[c]);
	}
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
}
static bool r3_same_opt(const char *a, const char *b) {
	return a == b || (a != NULL && b != NULL && strcmp(a, b) == 0);
}
static bool r3_rebuilding(Relation index) {
	if (ReindexIsProcessingIndex(RelationGetRelid(index)))
		return true;
	if (ActivePortal != NULL)
		foreach_node(PlannedStmt, s, ActivePortal->stmts)
			if (s->utilityStmt != NULL && IsA(s->utilityStmt, ReindexStmt))
				return true;
	return false;
}
static void r3_say_same_layout(Relation heap, Relation index) {
	const char *nm = sift_col_final_name(index);
	if (r3_rebuilding(index))
		return;
	foreach_oid(oid, RelationGetIndexList(heap)) {
		if (oid == RelationGetRelid(index))
			continue;
		Relation o = sift_col_peer_open(oid);
		char *cols = NULL;
		if (o->rd_rel->relam == index->rd_rel->relam && o->rd_index->indisvalid && strcmp(sift_col_final_name(o), nm) != 0 && equal(RelationGetIndexPredicate(o), RelationGetIndexPredicate(index)) && r3_same_opt(sift_col_options_key_order(o), sift_col_options_key_order(index)) && r3_same_opt(sift_col_options_key_cut(o), sift_col_options_key_cut(index)) && r3_same_opt(sift_col_options_rollup_columns(o), sift_col_options_rollup_columns(index)) && r3_same_opt(sift_col_options_order_array_columns(o), sift_col_options_order_array_columns(index)) && r3_same_opt(sift_col_options_order_array_group(o), sift_col_options_order_array_group(index)) && r3_same_opt(sift_col_options_order_layout(o), sift_col_options_order_layout(index))) {
			StringInfoData ns;
			initStringInfo(&ns);
			for (int i = 0; i < o->rd_index->indnatts; i++) {
				AttrNumber a = o->rd_index->indkey.values[i];
				bool ls = false;
				for (int j = 0; a > 0 && j < index->rd_index->indnatts; j++)
					ls |= index->rd_index->indkey.values[j] == a;
				if (ls)
					appendStringInfo(&ns, "%s%s", ns.len ? ", " : "", quote_identifier(get_attname(RelationGetRelid(heap), a, false)));
			}
			if (ns.len)
				cols = ns.data;
		}
		if (cols != NULL)
			ereport(NOTICE, (errmsg("sift_col index \"%s\" stores columns %s of index \"%s\", which has the same layout", nm, cols, RelationGetRelationName(o)), errhint("One index over the union of their columns is smaller at the same read cost: create it, drop both.")));
		sift_col_peer_close(o);
		if (cols != NULL)
			return;
	}
}
SiftStatus sift_cpg_ch_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 0: {
			const SiftColIndexMeta *defs = sift_col_index_defs(c->p[0]);
			c->p[1] = CurrentMemoryContext;
			c->p[2] = (void *)sift_msg_rows;
			c->i[0] = lengthof(sift_msg_rows);
			c->p[3] = (void *)defs->cols;
			c->i[1] = defs->ncols;
			break;
		}
		case 1: {
			Relation index = c->p[0];
#ifdef SIFT_TESTING
			sift_col_test_inval(index);
#endif
			c->p[1] = (void *)sift_col_leaf_stats(index, false);
			break;
		}
		case 2: {
			Relation idx = c->p[0];
			const char *s = c->i[0] == 0 ? sift_col_options_key_order(idx) : c->i[0] == 1 ? sift_col_options_key_columns(idx) : c->i[0] == 2 ? sift_col_options_preagg(idx) : sift_col_options_rollup_columns(idx);
			c->p[1] = (void *)s;
			break;
		}
		case 3:
			c->p[2] = (void *)sift_col_scope_key(c->p[0], c->p[1], false);
			break;
		case 4: {
			Relation idx = c->p[0];
			c->p[1] = NULL;
			if (sift_col_options(idx)->array_lengths == SIFT_COL_ARRLEN_ON) {
				StringInfoData nm;
				initStringInfo(&nm);
				for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(idx); i++) {
					Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), i);
					if (sift_col_is_array_type(a->atttypid))
						appendStringInfo(&nm, "%s%s", nm.len ? ", " : "", NameStr(a->attname));
				}
				if (nm.len > 0)
					c->p[1] = nm.data;
			}
			break;
		}
		case 5: {
			Relation idx = c->p[0];
			const char *raw = sift_col_options_paths_raw(idx);
			c->b[0] = sift_col_paths_auto(raw) && raw[4] == ':';
			if (c->b[0])
				c->p[1] = (void *)sift_col_options_paths(idx);
			break;
		}
		case 6: {
			Relation idx = c->p[0];
			const char *opt = sift_col_options_point_tid_columns(idx);
			bool al = false;
			c->p[1] = (void *)opt;
			c->p[2] = (void *)sift_cpagg_auto_list(opt, &al);
			c->p[3] = (void *)(sift_col_row_key_on(idx) ? sift_col_options_row_key(idx) : NULL);
			c->b[0] = al;
			c->b[1] = sift_col_options_key_cut(idx)[0] != '\0';
			break;
		}
		case 7: {
			Relation idx = c->p[0];
			const char *opt = sift_col_options_order_array_columns(idx);
			bool al = false, ga = false;
			(void)sift_cpagg_auto_list(opt, &al);
			c->p[1] = (void *)opt;
			c->p[2] = pstrdup(sift_cpagg_auto_list(sift_col_options_order_array_group(idx), &ga));
			c->b[0] = al;
			c->b[1] = ga;
			c->b[2] = sift_col_options_order_layout(idx)[0] != '\0';
			break;
		}
		case 8: {
			Relation heap = c->p[0], idx = c->p[1];
			const char *rk = pstrdup(sift_col_options_row_key(idx));
			AttrNumber pk;
			c->p[2] = (void *)rk;
			c->b[0] = sift_col_track_on(idx);
			c->b[1] = c->b[0] && sift_col_track_ctid(idx);
			c->b[2] = c->b[0] && sift_col_track_incomplete(idx);
			c->p[3] = !c->b[0] && heap != NULL && strcmp(rk, "auto") == 0 ? (void *)sift_col_row_key_why(heap, idx, &pk) : NULL;
			break;
		}
		case 9:
			c->p[1] = (void *)sift_col_key_cut_note(c->p[0]);
			break;
		case 10: {
			Relation heap = c->p[0], idx = c->p[1];
			Relation cr = table_open(ConstraintRelationId, AccessShareLock);
			ScanKeyData key;
			SysScanDesc scan;
			HeapTuple tup;
			StringInfoData nm;
			Bitmapset *fk = NULL;
			int an = -1;
			initStringInfo(&nm);
			ScanKeyInit(&key, Anum_pg_constraint_conrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(heap)));
			scan = systable_beginscan(cr, InvalidOid, false, NULL, 1, &key);
			while (HeapTupleIsValid(tup = systable_getnext(scan))) {
				Form_pg_constraint con = (Form_pg_constraint)GETSTRUCT(tup);
				bool isnull;
				Datum dt;
				if (con->contype != CONSTRAINT_FOREIGN)
					continue;
				dt = heap_getattr(tup, Anum_pg_constraint_conkey, RelationGetDescr(cr), &isnull);
				if (isnull)
					continue;
				ArrayType *arr = DatumGetArrayTypeP(dt);
				int16 *att = (int16 *)ARR_DATA_PTR(arr);
				for (int k = 0; k < ARR_DIMS(arr)[0]; k++)
					fk = bms_add_member(fk, att[k]);
			}
			systable_endscan(scan);
			table_close(cr, AccessShareLock);
			for (int i = 0; i < idx->rd_index->indnatts; i++)
				fk = bms_del_member(fk, idx->rd_index->indkey.values[i]);
			while ((an = bms_next_member(fk, an)) >= 0)
				appendStringInfo(&nm, "%s%s", nm.len ? ", " : "", quote_identifier(get_attname(RelationGetRelid(heap), an, false)));
			c->p[2] = nm.len > 0 ? nm.data : NULL;
			break;
		}
		case 11: {
			Relation heap = c->p[0], idx = c->p[1];
			int n = idx->rd_index->indnatts;
			const char **names = palloc(Max(n, 1) * sizeof(char *));
			for (int i = 0; i < n; i++) {
				AttrNumber a = idx->rd_index->indkey.values[i];
				names[i] = a > 0 ? get_attname(RelationGetRelid(heap), a, true) : NULL;
			}
			c->p[2] = names;
			c->i[0] = n;
			break;
		}
		case 12:
			sift_col_caps(c->p[0], (SiftChoiceFn)c->p[1], c->p[2]);
			break;
		case 13: {
			Relation idx = c->p[0];
			c->b[0] = sift_scope_specs(idx) != NULL;
			c->b[1] = c->b[0] && sift_scope_coded(idx);
			c->b[2] = c->b[0] && !c->b[1] && sift_scope_two_paths(idx);
			break;
		}
		case 14:
			r3_say_same_layout(c->p[0], c->p[1]);
			break;
		case 15: {
			Relation idx = c->p[0];
			c->p[1] = (void *)sift_col_final_name(idx);
			c->b[0] = sift_scope_specs(idx) != NULL;
			c->i[0] = sift_col_format_minor;
			break;
		}
		case 16: {
			Relation idx = c->p[0];
			const char *name = c->p[1], *head = c->p[2], *detail = c->p[3], *mc = c->p[4], *lib = c->p[5];
			int minor = (int)c->i[0];
			ereport(NOTICE, (errmsg("sift_col index \"%s\": %s", name, head), errdetail_internal("%s", detail), errhint("Reasons, costs and how to turn each off: SELECT * FROM sift.index_choices(%s);", quote_literal_cstr(sift_col_index_ref(idx)))));
			if (c->b[0])
				colb_scope_say_rollup(idx);
			if (minor >= (int)c->i[3] && c->b[1])
				ereport(NOTICE, (errmsg("sift_col index \"%s\" has a scope: column format minor %d, which a library before %s cannot read", name, minor, lib), errhint("The scope option needs this format: build the index without it for the older library.")));
			else if (minor > 0 && c->b[1])
				ereport(NOTICE, (errmsg("sift_col index \"%s\" is column format minor %d, which a library before %s cannot read", name, minor, lib), errdetail("The choice %s writes it; sift.col_format_minor (%d) numbers the formats of 3.x only, up to %d. sift.index_choices(%s) says how to turn each choice off.", mc, (int)c->i[1], (int)c->i[2], quote_literal_cstr(sift_col_index_ref(idx))), errhint("A superuser can SET sift.col_format_minor = 14 before the build to skip the choices that need it.")));
			break;
		}
		case 18: {
			FunctionCallInfo fcinfo = c->p[0];
			Relation idx = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
			Relation heap = table_open(idx->rd_index->indrelid, AccessShareLock);
			InitMaterializedSRF(fcinfo, 0);
			c->p[1] = idx;
			c->p[2] = heap;
			c->p[3] = (void *)quote_identifier(RelationGetRelationName(idx));
			break;
		}
		case 19: {
			FunctionCallInfo fcinfo = c->p[0];
			const SiftMsgRow *r = c->p[1];
			const char *val = c->p[2], *cost = c->p[3], *name = c->p[4];
			Datum v[9];
			bool nulls[9] = {false};
			v[0] = CStringGetTextDatum(r->choice);
			v[1] = CStringGetTextDatum(r->kind);
			v[2] = CStringGetTextDatum(val);
			v[3] = cost ? CStringGetTextDatum(cost) : (Datum)0;
			nulls[3] = cost == NULL;
			v[4] = r->typical[0] ? CStringGetTextDatum(r->typical) : (Datum)0;
			nulls[4] = r->typical[0] == '\0';
			v[5] = CStringGetTextDatum(r->why);
			v[6] = CStringGetTextDatum(replace_percent_placeholders(r->off, "off", "s", name));
			v[7] = CStringGetTextDatum(r->id);
			v[8] = CStringGetTextDatum(r->doc);
			tuplestore_putvalues(((ReturnSetInfo *)fcinfo->resultinfo)->setResult, ((ReturnSetInfo *)fcinfo->resultinfo)->setDesc, v, nulls);
			break;
		}
		case 20:
			table_close(c->p[0], AccessShareLock);
			index_close(c->p[1], AccessShareLock);
			break;
		case 21: {
			FunctionCallInfo fcinfo = c->p[0];
			bool all = PG_ARGISNULL(0);
			InitMaterializedSRF(fcinfo, 0);
			c->p[1] = fcinfo->resultinfo;
			c->p[2] = (void *)sift_msg_rows;
			c->i[0] = lengthof(sift_msg_rows);
			c->b[0] = all;
			c->p[3] = (void *)(all ? "" : text_to_cstring(PG_GETARG_TEXT_PP(0)));
			break;
		}
		default:
			break;
		}
	);
}
void sift_col_choices_say(Relation heap, Relation index, int kinds, bool build) {
	SIFT_RS_CALL(NULL, sift_rs_col_choices_say(heap, index, kinds, build, &_sift_eb));
}
Datum sift_col_index_choices(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_col_index_choices(fcinfo, &_sift_eb));
	PG_RETURN_NULL();
}
Datum sift_help(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_help(fcinfo, &_sift_eb));
	PG_RETURN_NULL();
}
#define MAX_WORKERS 15
#define PAR_BUILD_ROWS 150000
Size sift_colp_part_size(int segcap) {
	return MAXALIGN(offsetof(SiftColPart, segs) + segcap * sizeof(SiftSegEntry));
}
SiftColPart *sift_colp_part(char *parts, int segcap, int slot) {
	return (SiftColPart *)(parts + slot * sift_colp_part_size(segcap));
}
SiftSegEntry *sift_colp_collect(char *parts, int segcap, int nslots, int *nsegs) {
	SiftSegEntry *segs;
	*nsegs = 0;
	for (int slot = 0; slot < nslots; slot++)
		*nsegs += sift_colp_part(parts, segcap, slot)->nsegs;
	if (*nsegs > SIFT_DIR_WIDE_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift_col build needs more than %d segments", SIFT_DIR_WIDE_MAX), errhint("Raise maintenance_work_mem: each segment holds up to half of it.")));
	segs = palloc(*nsegs * sizeof(SiftSegEntry));
	*nsegs = 0;
	for (int slot = 0; slot < nslots; slot++) {
		SiftColPart *part = sift_colp_part(parts, segcap, slot);
		memcpy(segs + *nsegs, part->segs, part->nsegs * sizeof(SiftSegEntry));
		*nsegs += part->nsegs;
	}
	return segs;
}
void sift_colp_gate_init(SiftColParGate *g) {
	pg_atomic_init_u32(&g->ready, 0);
	ConditionVariableInit(&g->readycv);
	SpinLockInit(&g->mutex);
	g->reltuples = 0;
	g->indexed = 0;
}
void sift_colp_gate_open(SiftColParGate *g) {
	pg_atomic_write_membarrier_u32(&g->ready, 1);
	ConditionVariableBroadcast(&g->readycv);
}
void sift_colp_gate_await(SiftColParGate *g) {
	ConditionVariablePrepareToSleep(&g->readycv);
	while (pg_atomic_read_membarrier_u32(&g->ready) == 0)
		ConditionVariableSleep(&g->readycv, sift_wait_event(SIFT_WAIT_BUILD_GATE));
	ConditionVariableCancelSleep();
}
void sift_colp_finish_part(SiftColPart *part, ColBuild *b, SiftWriteTarget *wt, SiftColParGate *gate, double reltuples) {
	sift_wt_finish(wt);
	SpinLockAcquire(&gate->mutex);
	gate->reltuples += reltuples;
	gate->indexed += sift_colb_rows(b);
	SpinLockRelease(&gate->mutex);
	sift_colb_free(b);
	(void)part;
}
typedef struct ColShared {
	SiftParCommon common;
	BlockNumber nblocks, gap;
	uint32 nsbs, gapn;
	Size budget;
	int segcap, nslots, nlaunched;
	pg_atomic_uint32 next;
	ColScanAcc scan;
	SiftColParGate gate;
} ColShared;
typedef struct MergeShared {
	SiftParCommon common;
	int n, nslices, nparticipants, nmax;
	pg_atomic_uint32 next;
	SiftSegEntry in[FLEXIBLE_ARRAY_MEMBER];
} MergeShared;
static void participate(ColShared *sh, char *parts, int slot, Relation heap, Relation index, IndexInfo *info, Snapshot snapshot) {
	SiftColPart *part = sift_colp_part(parts, sh->segcap, slot);
	SiftWriteTarget *wt = sift_wt_begin(index, SIFT_WRITE_SHARED);
	ColBuild *b = sift_colb_begin(index, wt, sh->budget, part->segs, sh->segcap, true, sh->nlaunched + 1, !sh->common.isconcurrent);
	double reltuples = 0;
	PG_TRY();
	{
		sift_colb_scan_watch(&sh->scan);
		for (uint32 sb = slot; sb < sh->nsbs; sb = pg_atomic_fetch_add_u32(&sh->next, 1)) {
#ifdef SIFT_TESTING
			if (sift_test_col_fail_sb == sb + 1)
				elog(ERROR, "sift test: the participant of superblock %u fails", sb); /* check-errors: allow */
#endif
			reltuples += sift_colb_scan_sb(b, heap, info, snapshot, sb, sh->nblocks);
		}
		part->nsegs = sift_colb_end(b);
	}
	PG_FINALLY();
	{
		sift_colb_scan_watch(NULL);
	}
	PG_END_TRY();
	sift_colp_finish_part(part, b, wt, &sh->gate, reltuples);
}
static void merge_slices(MergeShared *sh, SiftSegEntry *out, Relation index) {
	uint32 i;
	while ((i = pg_atomic_fetch_add_u32(&sh->next, 1)) < sh->nslices)
		sift_col_merge_slice(index, sh->in, sh->n, i, sh->nslices, sh->nparticipants, sh->nmax, &out[(Size)i * sh->nmax]);
}
bool sift_colp_merge(Relation index, const SiftSegEntry *in, int n, int nworkers, int nslices, TimestampTz start, bool partitions) {
	SiftParLeader *ldr = sift_par_enter(false);
	MergeShared *sh;
	SiftSegEntry *out, *made;
	int nout = 0;
	int nmax = sift_rs_col_merge_slice_room(in, n, (uint64)sift_col_merge_writer_budget(nworkers + 1), nslices, (uint64)SIFT_DIR_WIDE_MAX);
	if (!sift_par_setup(ldr, "sift_col_merge_worker", nworkers, offsetof(MergeShared, in) + n * sizeof(SiftSegEntry), (Size)nslices * nmax * sizeof(SiftSegEntry), NULL))
		return false;
	sh = ldr->shared;
	out = ldr->parts;
	*sh = (MergeShared){.common = {InvalidOid, RelationGetRelid(index), false}, .n = n, .nslices = nslices, .nparticipants = nworkers + 1, .nmax = nmax};
	pg_atomic_init_u32(&sh->next, 0);
	memcpy(sh->in, in, n * sizeof(SiftSegEntry));
	memset(out, 0, (Size)nslices * nmax * sizeof(SiftSegEntry));
	if (!sift_par_launch(ldr, "sift_col", index, nworkers, NULL))
		return false;
	merge_slices(sh, out, index);
	sift_par_wait(ldr);
	made = palloc((Size)nslices * nmax * sizeof(SiftSegEntry));
	for (int i = 0; i < nslices * nmax; i++)
		if (out[i].ndocs > 0)
			made[nout++] = out[i];
	sift_par_end(ldr);
	sift_col_merge_switch(index, in, n, made, nout, start, 0, partitions ? nout : 0, NULL, NULL);
	return true;
}
PGDLLEXPORT void sift_col_merge_worker(dsm_segment *seg, shm_toc *toc);
void sift_col_merge_worker(dsm_segment *seg, shm_toc *toc) {
	SiftParWorker w;
	(void)seg;
	sift_par_worker_begin(&w, toc);
	merge_slices(w.shared, w.parts, w.index);
	sift_par_worker_end(&w);
}
IndexBuildResult *sift_colp_build(Relation heap, Relation index, IndexInfo *info) {
	const int max_w = (int)sift_limit(par_build_workers, MAX_WORKERS);
	int nworkers = Min(info->ii_ParallelWorkers, max_w);
	if (sift_col_key_cut(sift_col_rel(index))
#ifdef SIFT_TESTING
		&& !sift_test_col_parallel_always
#endif
	)
		return NULL;
	if (RelationGetParallelWorkers(heap, -1) < 0) {
		int limit = sift_limit(par_build_rows, PAR_BUILD_ROWS);
		BlockNumber pages;
		double tuples, allvisfrac;
		table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvisfrac);
		if (limit != PAR_BUILD_ROWS || min_parallel_table_scan_size < 1024)
			nworkers = Min(nworkers, (int)Min(tuples / (limit * Min(1.0, min_parallel_table_scan_size / 1024.0)), max_w) - 1);
		else
			nworkers = sift_rs_col_par_participants(tuples, index->rd_index->indnatts, *sift_col_options_point_tid_columns(index) != '\0', Min(nworkers, max_w) + 1) - 1;
	}
	if (nworkers < 1)
		return NULL;
	SiftParLeader *ldr = sift_par_enter(info->ii_Concurrent);
	BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
	uint32 nsbs = ((uint64)nblocks + SIFT_SB_PAGES - 1) >> SIFT_SB_SHIFT;
	if (!sift_par_setup(ldr, "sift_col_build_worker", nworkers, sizeof(ColShared), mul_size(sift_colp_part_size(sift_colb_segs_bound(index, nsbs)), nworkers + 1), info->ii_Concurrent ? ldr->snapshot : NULL))
		return NULL;
	ColShared *sh = ldr->shared;
	*sh = (ColShared){.common = {index->rd_index->indrelid, RelationGetRelid(index), info->ii_Concurrent}, .nblocks = nblocks, .nsbs = nsbs, .nslots = nworkers + 1, .budget = sift_colb_budget(nworkers + 1), .segcap = sift_colb_segs_bound(index, nsbs)};
	sift_colp_gate_init(&sh->gate);
	pg_atomic_init_u32(&sh->next, 0);
	SpinLockInit(&sh->scan.mutex);
	if (!sift_par_launch(ldr, "sift_col", index, nworkers, NULL))
		return NULL;
	sift_colb_init_meta(index);
	sh->gapn = ldr->pcxt->nworkers_launched > 0 ? sift_col_build_gap(heap, index) : 0;
#ifdef SIFT_TESTING
	if (sift_test_col_gap_blocks >= 0)
		sh->gapn = sift_test_col_gap_blocks;
#endif
	if (sh->gapn > 0)
		sh->gap = sift_alloc_extent(index, sh->gapn, SIFT_PT_FREE, 0, NULL);
	sh->nlaunched = ldr->pcxt->nworkers_launched;
	sh->budget = sift_colb_budget(sh->nlaunched + 1);
	pg_atomic_write_u32(&sh->next, sh->nlaunched + 1);
	sift_colp_gate_open(&sh->gate);
	IndexBuildResult *res = palloc0(sizeof(IndexBuildResult));
	sift_build_heap_total(heap);
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, sh->nblocks);
	pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, SIFT_COL_PHASE_SCAN);
	participate(sh, ldr->parts, sh->nlaunched, heap, index, info, ldr->snapshot);
	sift_par_wait(ldr);
	sift_colb_scan_report(index, &sh->scan);
	pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, SIFT_COL_PHASE_WRITE);
#ifdef SIFT_TESTING
	sift_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_WRITE);
#endif
	res->heap_tuples = sh->gate.reltuples;
	res->index_tuples = sh->gate.indexed;
#ifdef SIFT_TESTING
	sift_test_col_workers = sh->nlaunched;
#endif
	int nsegs;
	SiftSegEntry *segs = sift_colp_collect(ldr->parts, sh->segcap, sh->nlaunched + 1, &nsegs);
	BlockNumber gap = sh->gap;
	uint32 gapn = sh->gapn;
	int nmerge = info->ii_Concurrent ? 0 : sh->nlaunched;
	sift_par_end(ldr);
	sift_colb_publish(index, segs, nsegs, !info->ii_Concurrent && sift_col_track_on(index));
	sift_col_build_merge(index, gap, gapn, nmerge);
	return res;
}
PGDLLEXPORT void sift_col_build_worker(dsm_segment *seg, shm_toc *toc);
void sift_col_build_worker(dsm_segment *seg, shm_toc *toc) {
	SiftParWorker w;
	(void)seg;
	sift_par_worker_begin(&w, toc);
	sift_colp_gate_await(&((ColShared *)w.shared)->gate);
#ifdef SIFT_TESTING
	sift_test_phase_wait(SIFT_TEST_PHASE_COL_BUILD_SCAN);
#endif
	participate(w.shared, w.parts, ParallelWorkerNumber, w.heap, w.index, w.info, w.snapshot);
	sift_par_worker_end(&w);
}
#ifdef SIFT_TESTING
static Size r3_peak_base, r3_peak_max, r3_peak_logged;
typedef struct PeakTop {
	const char *name;
	Size self;
} PeakTop;
static void r3_peak_walk(MemoryContext c, PeakTop *top) {
	Size self = MemoryContextMemAllocated(c, false);
	for (int i = 0; i < 8; i++)
		if (self > top[i].self) {
			memmove(top + i + 1, top + i, (7 - i) * sizeof(PeakTop));
			top[i] = (PeakTop){c->name, self};
			break;
		}
	for (MemoryContext k = c->firstchild; k != NULL; k = k->nextchild)
		r3_peak_walk(k, top);
}
void r3_peak_begin(void) {
	static TimestampTz stmt;
	if (stmt == GetCurrentStatementStartTimestamp())
		return;
	stmt = GetCurrentStatementStartTimestamp();
	r3_peak_base = r3_peak_max = r3_peak_logged = MemoryContextMemAllocated(TopMemoryContext, true);
	sift_test_col_build_peak_kb = 0;
	sift_test_col_spill_bytes = sift_test_col_spill_rows = 0;
	sift_test_col_open_stats[0] = 0;
	sift_test_col_spool_used_rows = sift_test_col_spool_est_bytes = sift_test_col_spool_ranges = 0;
}
void sift_colb_peak_note(void) {
	Size now = MemoryContextMemAllocated(TopMemoryContext, true);
	if (now <= r3_peak_max)
		return;
	r3_peak_max = now;
	sift_test_col_build_peak_kb = (int)((r3_peak_max - r3_peak_base) / 1024);
	if (sift_test_col_build_peak_log && now > r3_peak_logged + 1024 * 1024) {
		PeakTop top[8] = {{0}};
		StringInfoData buf;
		r3_peak_logged = now;
		r3_peak_walk(TopMemoryContext, top);
		initStringInfo(&buf);
		for (int i = 0; i < 8 && top[i].name != NULL; i++)
			appendStringInfo(&buf, "%s%s=%zu", i ? ", " : "", top[i].name, top[i].self / 1024);
		elog(LOG, "sift_col build peak %zu kB: %s", (now - r3_peak_base) / 1024, buf.data);
		pfree(buf.data);
	}
}
PG_FUNCTION_INFO_V1(sift_test_par_participants);
Datum sift_test_par_participants(PG_FUNCTION_ARGS) {
	PG_RETURN_INT32(sift_rs_col_par_participants((double)PG_GETARG_INT64(0), PG_GETARG_INT32(1), PG_GETARG_BOOL(2), PG_GETARG_INT32(3)));
}
#endif
