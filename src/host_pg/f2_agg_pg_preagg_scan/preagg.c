#include "host_pg/f2_root_pg.h"
#include "core/sift_rs_ffi.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "agg/cost/ffi.h"
#include "agg/gen/gen.h"
#include "agg/par/ffi.h"
#include "agg/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/unnest/ffi.h"
#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/preagg/storage.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/derived/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/scan/int.h"
#include "col/granule/filter.h"
#include "col/pg.h"
#include "core/ffi.h"
#include "core/shm/ffi.h"
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/ffi_pg.h"

static inline int
sift_f2_offer_leaf(const SiftF2GranOffer *o, int leaf)
{
	return o->phys == NULL ? leaf : o->phys[leaf];
}

extern SiftStatus sift_rs_map_preagg_try_granule(SiftAggMapPreagg *m, const SiftF2GranOffer *o, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *vars, uint8 *src_kind,
												 int *pay, int *nin_out, bool *uses_elem0,
												 SiftAggPgExpr ***cache_slot, int ncache, int idx, bool *owned_out,
												 SiftAggPgExpr **out, SiftErrBuf *err);
extern SiftStatus sift_rs_map_month_day_pair(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation base, const SiftAggSpec *spec, List *indexes, double rows, List **veto_io, double *cover_share_out, Oid *out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_scan_run_ext(const SiftAggSpec *, SiftAggGroup *, Relation, Relation, ScanKey, int,
										   Snapshot, const uint64 *, int, const SiftScopeRouter *,
										   SiftAggScanStats *, SiftAggStarRun *, SiftAggChunkFn, void *,
										   SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_begin(const SiftAggSpec *, Relation, Relation, ScanKey, int, const SiftStoreQuals *, Snapshot, SiftAggScanStats *, SiftAggStarRun *, SiftAggRows *, SiftAggBatchFn, void *, SiftAggScan **, SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_morsel(SiftAggScan *, SiftAggGroup *, const SiftParPartHdr *, uint32, uint32, SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_end(SiftAggScan *, SiftErrBuf *);
extern SiftStatus sift_rs_agg_source_par_plan(EState *, const SiftAggInput *, SiftParPlan *, SiftErrBuf *);
extern void sift_pg_pp_note_stat_impl(int which);
extern bool sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull);
extern uint64 sift_rs_f2_gf_load_cols(void *ctx, uint32 g, const int *cols, int ncols);
extern bool sift_rs_f2_gf_load_whole(void *ctx, uint32 g, bool dense, uint64 *bytes);
extern bool sift_rs_f2_gf_eval(void *ctx, uint32 g, int slot, uint32 nrows, uint64 *active, uint32 *nactive);
extern uint32 sift_rs_f2_gf_chunk_len(void *ctx, uint32 g, int col);
extern bool sift_rs_f2_gf_runnable(void *ctx, uint32 g, int slot);

SiftStatus sift_pg_f2store_sift_preagg_cube_desc(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((bool (*) (const SiftPreaggCubeDesc *, void *)) p_0)((const SiftPreaggCubeDesc *) p_1, p_2))); }
SiftStatus sift_pg_f2store_spec(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
	PartBind *pb = (PartBind *) (*p_1);
	(void) (({
					  void *result_p0 = (void *) pa->spec;
					  void *result_p1 = pa->group;
					  void *result_p2 = pa->fc;
					  void *result_p3 = (void *) pa->star;
					  void *result_p4 = pb && pb->pp ? (void *) &pb->pp->cube[pb->cube] : NULL;
					  void *result_p5 = pa->kb;
					  void *result_p6 = &pa->dvec;
					  void *result_p7 = pa->ddata;
					  void *result_p8 = pa->scratch;
					  void *result_p9 = (void *) pa->key_type;
					  int32 result_s0 = pa->spec->naggs;
					  int32 result_s1 = pa->spec->nkeys;
					  int32 result_s2 = pa->spec->ext ? pa->spec->ext->ndims : 0;
					  int32 result_s3 = (int32) pa->fold_cap;
					  bool result_b0 = pa->spec->ext != NULL;
					  bool result_b1 = pb && pb->has_dist;
					  (*b_0) = result_b0;
					  (*b_1) = result_b1;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = result_p2;
					  (*p_3) = result_p3;
					  (*p_4) = result_p4;
					  (*p_5) = result_p5;
					  (*p_6) = result_p6;
					  (*p_7) = result_p7;
					  (*p_8) = result_p8;
					  (*p_9) = result_p9;
					  (*s_0) = result_s0;
					  (*s_1) = result_s1;
					  (*s_2) = result_s2;
					  (*s_3) = result_s3;
					  (void) 0;
				  }));
				  );
}
SiftStatus
sift_pg_f2store_key_dim(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6,
						void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint32 *w_0,
						uint32 *w_1, uint32 *w_2, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0,
						bool *b_1, bool *b_2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(PartBind *pb = (PartBind *) (*p_1); (void) (({
					  void *result_p0 = pb->key_dim;
					  void *result_p1 = pb->key_scale;
					  void *result_p2 = pb->dict;
					  void *result_p3 = pb->dist_dict;
					  void *result_p4 = pb->pred_dim;
					  void *result_p5 = pb->qual_dim;
					  void *result_p6 = (void *) pb->quals;
					  void *result_p7 = pb->fcol_dim;
					  void *result_p8 = pb->agg_cell_mode;
					  void *result_p9 = (void *) pb->exc;
					  uint64 result_u0 = pb->eval_fclause_mask;
					  uint64 result_u1 = pb->residual_fclause_mask;
					  uint64 result_u2 = (uint64) (uintptr_t) (pb->pp ? &pb->pp->cube[pb->cube] : NULL);
					  uint32 result_w0 = (uint32) pb->scope.mode;
					  uint32 result_w1 = (uint32) pb->reads.minmax;
					  uint32 result_w2 = (uint32) pb->scope.scope_dim;
					  int32 result_s0 = pb->nquals;
					  int32 result_s1 = pb->nexc;
					  int32 result_s2 = pb->nqual_leaves;
					  int32 result_s3 = pb->map_dim;
					  bool result_b0 = pb->cond_streams && pb->ncond_streams > 0;
					  bool result_b1 = pb->pp && pb->pp->wire_layout == SIFT_PAG_WIRE_SOA;
					  bool result_b2 = pb->has_cond_stream;
					  (*b_0) = result_b0;
					  (*b_1) = result_b1;
					  (*b_2) = result_b2;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = result_p2;
					  (*p_3) = result_p3;
					  (*p_4) = result_p4;
					  (*p_5) = result_p5;
					  (*p_6) = result_p6;
					  (*p_7) = result_p7;
					  (*p_8) = result_p8;
					  (*p_9) = result_p9;
					  (*s_0) = result_s0;
					  (*s_1) = result_s1;
					  (*s_2) = result_s2;
					  (*s_3) = result_s3;
					  (*u_0) = result_u0;
					  (*u_1) = result_u1;
					  (*u_2) = result_u2;
					  (*w_0) = result_w0;
					  (*w_1) = result_w1;
					  (*w_2) = result_w2;
					  (void) 0;
				  }));
				  );
}
SiftStatus sift_pg_f2store_vec(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);

				  (void) (({
					  void *result_p0 = &pa->kb->n;
					  void *result_p1 = pa->kb->vec;
					  void *result_p2 = pa->kb->vp;
					  void *result_p3 = pa->kb->data;
					  void *result_p4 = pa->kb->valid;
					  void *result_p5 = pa->kb->any_null;
					  void *result_p6 = pa->fold_cells;
					  void *result_p7 = pa->fold_acc;
					  void *result_p8 = pa->bin_out;
					  void *result_p9 = (void *) pa->first;
					  uint64 result_u0 = (uint64) (uintptr_t) pa->key_leaf;
					  uint64 result_u1 = (uint64) (uintptr_t) pa->agg_leaf;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = result_p2;
					  (*p_3) = result_p3;
					  (*p_4) = result_p4;
					  (*p_5) = result_p5;
					  (*p_6) = result_p6;
					  (*p_7) = result_p7;
					  (*p_8) = result_p8;
					  (*p_9) = result_p9;
					  (*u_0) = result_u0;
					  (*u_1) = result_u1;
					  (void) 0;
				  }));
				  );
}
SiftStatus
sift_pg_f2store_agg_class(void **p_0, void **p_1, void **p_2, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint32 *w_0,
						  uint32 *w_1, uint32 *w_2, uint32 *w_3, uint32 *w_4, int32 *s_0, int32 *s_1, int32 *s_2,
						  int32 *s_3, bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
		PartBind   *pb = (PartBind *) (*p_1);
		{
			const int	j = (*s_1);
			const SiftAggSpec *sp = pa ? pa->spec : (const SiftAggSpec *) (*p_2);
			const SiftAggCall *ac = (sp && j >= 0 && j < sp->naggs) ? &sp->agg[j] : NULL;
			const AggBind *ab = (pb && pb->agg && j >= 0) ? &pb->agg[j] : NULL;
			({
				void *result_p0 = (void *) ac;
				void *result_p1 = ab ? (void *) ab->member : NULL;
				uint32 result_w0 = ac ? (uint32) ac->kind : 0;
				uint32 result_w1 = ab ? (uint32) ab->src : 0;
				uint32 result_w2 = ac ? ac->arg.typid : 0;
				uint32 result_w3 = ac ? (uint32) sift_agg_class(ac->arg.typid) : 0;
				uint32 result_w4 = ab ? (uint32) ab->dist_kind : 0;
				int32 result_s0 = ac ? ac->fclause : 0;
				int32 result_s1 = ac ? ac->arg.jleaf : 0;
				int32 result_s2 = ac ? ac->arg.derive : 0;
				int32 result_s3 = ab ? ab->idx : 0;
				uint64 result_u0 = (pa && ac) ? (uint64) pa->agg_leaf[j] : 0;
				uint64 result_u1 = ac ? (uint64) ac->arg.scale : 0;
				uint64 result_u2 = ac ? (uint64) ac->arg.jmember : 0;
				bool result_b0 = ab && ab->linear;
				(*b_0) = result_b0;
				(*p_0) = result_p0;
				(*p_1) = result_p1;
				(*p_2) = 0;
				(*s_0) = result_s0;
				(*s_1) = result_s1;
				(*s_2) = result_s2;
				(*s_3) = result_s3;
				(*u_0) = result_u0;
				(*u_1) = result_u1;
				(*u_2) = result_u2;
				(*w_0) = result_w0;
				(*w_1) = result_w1;
				(*w_2) = result_w2;
				(*w_3) = result_w3;
				(*w_4) = result_w4;
				(void) 0;
			});
		}
	);
}
SiftStatus sift_pg_f2store_fold_cells(void *p_0, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) p_0;

		(pa->fold_cells = (int *) p_2, pa->fold_acc = (AggAcc *) p_3, (void) (pa->fold_cap = w_1));
	);
}
SiftStatus sift_pg_f2store_builtin_ctzll(void *p_1, uint64 u_0, uint32 w_1, int32 s_1, bool b_0, bool b_1, bool b_2, bool b_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(PartBind *pb = (PartBind *) p_1;
				  pb->has_cond_stream |= b_0,
				  b_1 ? (pb->agg[s_1] = (AggBind){.src = ASRC_RESIDUAL, .idx = __builtin_ctzll(u_0), .leaf = -1}, 0)
					  : 0,
				  b_2 ? (pb->eval_fclause_mask |= u_0) : 0, b_3 ? (pb->residual_fclause_mask |= u_0) : 0,
				  pb->agg_cell_mode[s_1] = (uint8) w_1;
				  );
}
SiftStatus sift_pg_f2store_map_dim(void *p_1, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		PartBind   *pb = (PartBind *) p_1;
		(void) (pb->map_dim = s_1);
	);
}
SiftStatus sift_pg_f2store_agg(void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		PartBind   *pb = (PartBind *) p_1;
		(void) (pb->agg[s_1].member = (const char *) p_2);
	);
}
SiftStatus sift_pg_f2store_star_key_dim(void **p_0, void **p_1, uint32 *w_0, int32 *s_0, int32 *s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
	PartBind *pb = (PartBind *) (*p_1);
	(void) (({
					  void *result_p0 = pb->star_key_dim[(*s_1)];
					  void *result_p1 = (void *) &pa->spec->ext->dim[(*s_1)];
					  uint32 result_w0 = (uint32) pa->spec->ext->dim[(*s_1)].mode;
					  int32 result_s0 = pa->spec->ext->dim[(*s_1)].nkeys;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*s_0) = result_s0;
					  (*s_1) = 0;
					  (*w_0) = result_w0;
					  (void) 0;
				  }));
				  );
}
SiftStatus sift_pg_f2store_agg_spec_nvec(void **p_0, void **p_1, void **p_2, uint64 *u_0, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);

				  (void) (({
					  void *result_p0 = (void *) (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->fcol;
					  void *result_p1 = (void *) (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->filter;
					  uint64 result_u0 = sizeof(SiftClause);
					  int32 result_s0 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->nfcols;
					  int32 result_s1 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->nfilters;
					  int32 result_s2 = sift_agg_spec_nvec(pa ? pa->spec : (const SiftAggSpec *) (*p_2));
					  int32 result_s3 = sift_agg_spec_fvec(pa ? pa->spec : (const SiftAggSpec *) (*p_2));
					  bool result_b0 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->scope_weights != NULL;
					  (*b_0) = result_b0;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = 0;
					  (*s_0) = result_s0;
					  (*s_1) = result_s1;
					  (*s_2) = result_s2;
					  (*s_3) = result_s3;
					  (*u_0) = result_u0;
					  (void) 0;
				  }));
				  );
}
SiftStatus
sift_pg_f2store_kind(void **p_0, void **p_1, int64 *i_0, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3,
					 int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, bool *b_1, bool *b_2, double *f_0,
					 SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*b_0)		? ({
		void *result_p0 = (*p_0);
		void *result_p1 = (void *) ((const SiftPred *) (*p_0))->s.bytes;
		int64 result_i0 = ((const SiftPred *) (*p_0))->i;
		uint32 result_w0 = (uint32) ((const SiftPred *) (*p_0))->op;
		uint32 result_w1 = (uint32) ((const SiftPred *) (*p_0))->kind;
		uint32 result_w2 = ((const SiftPred *) (*p_0))->set.n;
		uint32 result_w3 = ((const SiftPred *) (*p_0))->s.len;
		int32 result_s0 = 0;
		int32 result_s1 = ((const SiftPred *) (*p_0))->group;
		int32 result_s2 = ((const SiftPred *) (*p_0))->vec;
		double result_f0 = ((const SiftPred *) (*p_0))->f;
		bool result_b0 = ((const SiftPred *) (*p_0))->empty_array;
		bool result_b1 = ((const SiftPred *) (*p_0))->set.empty;
		bool result_b2 = ((const SiftPred *) (*p_0))->set.has_nan;
		(*b_0) = result_b0;
		(*b_1) = result_b1;
		(*b_2) = result_b2;
		(*f_0) = result_f0;
		(*i_0) = result_i0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*s_0) = result_s0;
		(*s_1) = result_s1;
		(*s_2) = result_s2;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(*w_2) = result_w2;
		(*w_3) = result_w3;
		(void) 0;
	})
						  : (*s_2) >= 0 ? ({
								void *result_p0 = (void *) &((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)];
								void *result_p1 =
									(void *) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].s.bytes;
								int64 result_i0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].i;
								uint32 result_w0 = (uint32) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].op;
								uint32 result_w1 = (uint32) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].kind;
								uint32 result_w2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.n;
								uint32 result_w3 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].s.len;
								int32 result_s0 = ((const SiftClause *) (*p_0))[(*s_1)].npred;
								int32 result_s1 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].group;
								int32 result_s2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].vec;
								double result_f0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].f;
								bool result_b0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].empty_array;
								bool result_b1 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.empty;
								bool result_b2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.has_nan;
								(*b_0) = result_b0;
								(*b_1) = result_b1;
								(*b_2) = result_b2;
								(*f_0) = result_f0;
								(*i_0) = result_i0;
								(*p_0) = result_p0;
								(*p_1) = result_p1;
								(*s_0) = result_s0;
								(*s_1) = result_s1;
								(*s_2) = result_s2;
								(*w_0) = result_w0;
								(*w_1) = result_w1;
								(*w_2) = result_w2;
								(*w_3) = result_w3;
								(void) 0;
							})
										: ({
											  int32 result_s0 = ((const SiftClause *) (*p_0))[(*s_1)].npred;
											  (*b_0) = 0;
											  (*b_1) = 0;
											  (*b_2) = 0;
											  (*f_0) = 0;
											  (*i_0) = 0;
											  (*p_0) = 0;
											  (*p_1) = 0;
											  (*s_0) = result_s0;
											  (*s_1) = 0;
											  (*s_2) = 0;
											  (*w_0) = 0;
											  (*w_1) = 0;
											  (*w_2) = 0;
											  (*w_3) = 0;
											  (void) 0;
										  })));
}
SiftStatus
sift_pg_f2store_set(void *p_0, void *p_1, uint32 w_1, bool b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(memset(p_1, 0, sizeof(SiftColValue)),
				  b_0 ? (void) (((SiftColValue *) p_1)->v.i = ((const SiftPred *) p_0)->set.values[w_1].i)
					  : (void) (((SiftColValue *) p_1)->v.f = ((const SiftPred *) p_0)->set.values[w_1].f));
}
SiftStatus
sift_pg_f2store_col_def_is_wide(void **p_0, bool *b_0, bool *b_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) (({
		bool result_b0 = sift_col_def_is_wide((const SiftColDef *) (*p_0));
		bool result_b1 = sift_col_def_has_path((const SiftColDef *) (*p_0));
		(*b_0) = result_b0;
		(*b_1) = result_b1;
		(*p_0) = 0;
		(void) 0;
	})));
}
SiftStatus
sift_pg_f2store_cols(void **p_0, int32 *s_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((const SiftColSchema *) (*p_0))->cols;
		int32 result_s0 = ((const SiftColSchema *) (*p_0))->ncols;
		(*p_0) = result_p0;
		(*s_0) = result_s0;
		(void) 0;
	})));
}
SiftStatus
sift_pg_f2store_poison(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, int32 *s_0, int32 *s_1,
					   SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftF2Pull *pull = *p_0;
		*p_0 = pull->poison;
		*p_1 = &pull->gv;
		*p_2 = (void *) pull->gm;
		*w_0 = pull->n;
		*w_1 = (uint32) pull->spec.group[(*s_1)].image;
		*s_0 = pull->spec.group[(*s_1)].leaf;
		*s_1 = 0;
	);
}
SiftStatus
sift_pg_f2store_grp(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, uint32 w_1,
					uint32 w_2, uint32 w_3, int32 s_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) (((SiftF2Pull *) p_0)->grp[s_1] = (PullGroup){.doc_valid = (uint64 *) p_1,
																	   .lay = {.n_parents = w_1,
																			   .n_elems = w_2,
																			   .block_elem_off = (uint32 *) p_2,
																			   .lengths = (uint32 *) p_3,
																			   .offsets = (uint32 *) p_4},
																	   .has_layout = true,
																	   .every_elem = true,
																	   .n_elems = w_2,
																	   .child_data = {p_5},
																	   .child_valid = {(uint64 *) p_6},
																	   .child_type = {(SiftVecType) w_3}}));
}
SiftStatus
sift_pg_f2store_star_in(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, int32 *s_0,
						SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((TwoPreaggCtx *) (*p_0))->u->ps.pred;
		void *result_p1 = ((TwoPreaggCtx *) (*p_0))->pb.eb.pred_dim;
		void *result_p2 = ((TwoPreaggCtx *) (*p_0))->pb.dict;
		void *result_p3 = ((TwoPreaggCtx *) (*p_0))->star_in;
		void *result_p4 = ((TwoPreaggCtx *) (*p_0))->gcx;
		void *result_p5 = &((TwoPreaggCtx *) (*p_0))->validation_mem;
		int32 result_s0 = ((TwoPreaggCtx *) (*p_0))->u->ps.npred;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*p_5) = result_p5;
		(*s_0) = result_s0;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_star_in_106_3(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((TwoPreaggCtx *) p_0)->star_in = (TwoStarIn *) p_1)); }
SiftStatus
sift_pg_f2store_star_in_106_3_2(void **p_0, void **p_1, uint32 *w_0, int32 *s_0, int32 *s_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].src;
		void *result_p1 = (void *) ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].vals;
		uint32 result_w0 = ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].n;
		int32 result_s0 = ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].nsrc;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*s_0) = result_s0;
		(*s_1) = 0;
		(*w_0) = result_w0;
		(void) 0;
	})));
}
SiftStatus
sift_pg_f2store_star_in_106_3_3(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		(void) (((TwoPreaggCtx *) p_0)->star_in[s_1] = (TwoStarIn){
					.src = (const SiftColValue *) p_1, .nsrc = s_2, .vals = (int64 *) p_2, .n = (uint16) w_1}));
}
SiftStatus
sift_pg_f2store_cells(void **p_0, void **p_1, uint32 *w_0, uint32 *w_1, bool *b_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const SiftPreaggGran *gran = *p_0;
		*p_0 = gran->cells;
		*p_1 = (void *) gran->soa;
		*w_0 = gran->ncells;
		*w_1 = gran->granule;
		*b_0 = gran->pruned_all;
	);
}
SiftStatus
sift_pg_f2store_rel_106_4(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, uint64 *u_0,
						  uint32 *w_0, uint32 *w_1, uint32 *w_2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((const SiftF2GranOffer *) (*p_0))->rel;
		void *result_p1 = (void *) ((const SiftF2GranOffer *) (*p_0))->part;
		void *result_p2 = (void *) ((const SiftF2GranOffer *) (*p_0))->gd;
		void *result_p3 = (void *) ((const SiftF2GranOffer *) (*p_0))->patch;
		void *result_p4 = (void *) ((const SiftF2GranOffer *) (*p_0))->patch_attno;
		void *result_p5 = (void *) ((const SiftF2GranOffer *) (*p_0))->schema;
		uint64 result_u0 =
			((const SiftF2GranOffer *) (*p_0))->patch ? ((const SiftF2GranOffer *) (*p_0))->patch->attnum_bloom : 0;
		uint32 result_w0 = ((const SiftF2GranOffer *) (*p_0))->g;
		uint32 result_w1 =
			((const SiftF2GranOffer *) (*p_0))->gd ? ((const SiftF2GranOffer *) (*p_0))->gd->nrows : 0;
		uint32 result_w2 =
			((const SiftF2GranOffer *) (*p_0))->part ? ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols : 0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*p_5) = result_p5;
		(*u_0) = result_u0;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(*w_2) = result_w2;
		(void) 0;
	})));
}
SiftStatus
sift_pg_f2store_unconstify(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, int32 *s_1, bool *b_0,
						   bool *b_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		(*b_0) ? (void) (unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part)->zone_cache =
							 (void **) (*p_1))
		: (*b_1)
			? (void) (unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part)->zone_cache[(*s_1)] = (*p_1))
			: (void) (({
				  void *result_p0 = unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part);
				  void *result_p1 = ((const SiftF2GranOffer *) (*p_0))->part->zone_cache;
				  void *result_p2 = (((const SiftF2GranOffer *) (*p_0))->part->zone_cache && (*s_1) >= 0 &&
									 (uint32) (*s_1) < ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols)
										? ((const SiftF2GranOffer *) (*p_0))->part->zone_cache[(*s_1)]
										: NULL;
				  uint32 result_w0 = ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols;
				  uint32 result_w1 = ((const SiftF2GranOffer *) (*p_0))->part->hdr.ngranules;
				  (*b_0) = 0;
				  (*b_1) = 0;
				  (*p_0) = result_p0;
				  (*p_1) = result_p1;
				  (*p_2) = result_p2;
				  (*s_1) = 0;
				  (*w_0) = result_w0;
				  (*w_1) = result_w1;
				  (void) 0;
			  })));
}
SiftStatus sift_pg_f2store_f2_offer_leaf(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_f2_offer_leaf((const SiftF2GranOffer *) p_0, (*s_1)))); }
SiftStatus
sift_pg_f2store_scan(void **p_0, void **p_1, void **p_2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((const AggScan *) (*p_0))->scan;
		void *result_p1 = ((const AggScan *) (*p_0))->host;
		void *result_p2 = ((const AggScan *) (*p_0))->scan ? ((const AggScan *) (*p_0))->scan->xs_snapshot : NULL;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_check_for_serializable_conflict_out_needed(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = CheckForSerializableConflictOutNeeded((Relation) p_0, (Snapshot) p_1))); }
SiftStatus sift_pg_f2store_agg_key_bin_107_0(void **p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_key_bin((const SiftAggSpec *) (*p_0), (int) u_0))); }
SiftStatus sift_pg_f2store_agg_correction_view_107_0(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftGranuleView *) (*p_2) = sift_agg_correction_view((const SiftF2GranOffer *) p_0, (const bool *) p_1))); }
SiftStatus sift_pg_f2store_preagg_part_open_section(void **p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_part_open_section((Relation) (*p_0), (const SiftPart *) p_1, (uint16) u_0))); }
SiftStatus sift_pg_f2store_preagg_cond_open(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_cond_open((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_preagg_cd_read(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_cd_read((Relation) (*p_0), (const SiftDerivedRecord *) p_1, (const SiftPart *) p_2))); }
SiftStatus
sift_pg_f2store_preagg_cd_granule_digest(void *p_0, void *p_1, void *p_2, void **p_3, uint64 u_0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) (*(SiftPreaggCdDigest *) (*p_3) = sift_preagg_cd_granule_digest(
							  p_0, u_0, (const Bitmapset *) p_1, (const SiftF2Store *) p_2)));
}
SiftStatus
sift_pg_f2store_preagg_packed_dv(void **p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1,
								 SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_packed_dv((*p_0), p_1, p_2, (uint32) u_0, u_1,
																  (const SiftGranuleDesc *) p_3)));
}
SiftStatus sift_pg_f2store_f2_deletes_heard(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_deletes_heard((Relation) p_0, (Relation) p_1, (Snapshot) p_2))); }
SiftStatus sift_pg_f2store_stage_flush(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_stage_flush((Relation) p_0)); }
SiftStatus sift_pg_f2store_agg_note_preagg_used(uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_note_preagg_used((Oid) u_0)); }
SiftStatus
sift_pg_f2store_derived_cursor_open(void **p_0, void *p_1, void *p_2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*p_0) = sift_derived_cursor_open((Relation) (*p_0), (const SiftColMetaPageData *) p_1,
															(SiftDerivedLedger *) p_2)));
}
SiftStatus
sift_pg_f2store_agg_qual_plan_optional(void *p_0, void *p_1, void *p_2, void *p_3, int32 *s_1, bool *b_0,
									   SiftErrBuf *err)
{
	SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_qual_plan_optional((const SiftAggSpec *) p_0, (Relation) p_1,
															   (List **) p_2, (List **) p_3, s_1)));
}
SiftStatus
sift_pg_f2store_f2_pin_dv_granule(void *p_0, void *p_1, void *p_2, void **p_4, uint64 u_0, uint64 u_1, bool *b_0,
								  SiftErrBuf *err)
{
	SIFT_LEAF_TRY((*p_4) = (void *) sift_f2_pin_dv_granule((Relation) p_0, (SiftF2PartPin *) p_1, (uint32) u_0),
				  (void) ((*b_0) = p_2 && (u_1 || sift_pdel_idx_may_hit_granule(
													  (const SiftPendDelIndex *) p_2,
													  &sift_f2_pin_tidx((Relation) p_0,
																		(SiftF2PartPin *) p_1)[(uint32) u_0]))));
}
SiftStatus
sift_pg_f2store_open(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, uint64 u_0, uint64 u_1,
					 SiftErrBuf *err)
{
	SIFT_LEAF_TRY((*p_4) = ((SiftDeltaReader *) p_0)->source, ((SiftDeltaReader *) p_0)->source = NULL,
				  sift_f2_delta_ops.open((SiftDeltaReader *) p_0,
										 &(SiftDeltaPart){(Relation) p_1, (const SiftPartitionEntry *) p_2,
														  (const SiftPartTailView *) p_3, u_0,
														  (const SiftPart *) (uintptr_t) u_1, (*p_4), NULL}));
}
