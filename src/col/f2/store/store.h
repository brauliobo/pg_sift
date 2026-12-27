#ifndef SIFT_F2_STORE_H
#define SIFT_F2_STORE_H
#include "postgres.h"
#include "access/transam.h"
#include "access/tupdesc.h"
#include "storage/relfilelocator.h"
#include "utils/relcache.h"
#include "utils/snapshot.h"
#include "col/f2/compact/compact.h"
#include "col/f2/meta.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/meta.h"
#include "agg/gpu/scan.h"
#include "core/store/ops.h"
#include "catalog/pg_type.h"
#include "col/codec/codec.h"
#include "col/f2/f2.h"
#include "col/scope/ffi.h"
#define SIFT_F2_WIDE_THRESHOLD		4096
#define SIFT_F2_TAG_WIDE_RAW		0xFD
typedef enum SiftF2HostKind
{
	SIFT_F2_HOST_INDEX = 0,
	SIFT_F2_HOST_TABLE = 1
} SiftF2HostKind;
struct SiftF2Store;
struct SiftF2ColMap;
struct SiftExtVec;
struct SiftColSchema;
struct SiftColShred;
struct SiftScopeDecl;
struct SiftConnDecl;
struct SiftCompressPolicy;
struct SiftSkipPolicy;
struct SiftSketchPolicy;
typedef struct SiftF2HostOps
{
	SiftF2HostKind host_kind;
	SiftAmKind	am_kind;
	uint64		base_compat_flags;
	bool		hot_tier;		/* partitions rows into hot/cold tiers along time_unit[0] */
	struct SiftF2ColMap *(*build_col_map) (const struct SiftF2Store *store, Relation rel, const SiftPart *part, MemoryContext cx);
	void		(*reclaim_dead_blobs) (Relation rel, const struct SiftF2Store *store, const SiftGranuleView *v, const uint64 *dropped_mask, struct SiftExtVec *release);
	void		(*release_wide_ref) (Relation rel, const char *ref_bytes, uint32 ref_len, struct SiftExtVec *release);
	void		(*on_vacuum_dead_tids) (void *vac_ctx, const uint64 *tids, uint32 ntids);
	uint16		(*filter_granule_vis) (void *vis_ctx, const SiftTidIndexEntry *tidx, const uint64 *tids, uint16 nrows, uint64 *sel_mask);
	bool		(*needs_heap_vet) (const struct SiftF2Store *store, const SiftColMetaPageData *meta);
	Datum		(*read_wide_blob) (Relation rel, const char *ref_bytes, uint32 ref_len, Oid typid, int16 typlen, MemoryContext dst_cx);
	void		(*spill_wide_blobs) (Relation rel, SiftRowBuf *rb);
	void		(*on_stage_written) (Relation rel);
	void		(*load_options) (Relation rel, struct SiftF2Store *store, MemoryContext cx);
	const struct SiftColRemap *(*build_col_remap) (const struct SiftF2Store *store, Relation rel, const SiftPart *part, MemoryContext cx);
	void		(*reset_shred_keys) (Relation rel, const struct SiftF2Store *store);
	int			(*key_leaf) (const struct SiftF2Store *store, int attno, const char *key, int len);
} SiftF2HostOps;
typedef struct SiftF2StoreOpts
{
	char	   *key_order;		/* "" or "auto", "off", or "c1, c2 DESC, ..." */
	char	   *paths;
	char	   *compression;
	char	   *scope;
	char	   *connect;
	char	   *preagg;
	char	   *sketches;
	char	   *skip_index;
	char	   *time_slice;
	int			compact_l0_threshold;
	double		dead_scale_factor;
	int			dead_rewrite_pct;	/* 0: sift.dead_rewrite_pct */
	bool		auto_maint;
	bool		vacuum_truncate;
	bool		track_changes;
} SiftF2StoreOpts;
typedef struct SiftF2Store
{
	Oid			relid;
	RelFileLocator locator;
	const SiftF2HostOps *host;
	MemoryContext cx;
	MemoryContext row_cx;
	SiftF2StoreOpts opts;
	struct SiftColSchema *schema;
	struct SiftColShred *shred;
	struct SiftColShredAdapter *paths;	/* a table: the shredder of the declared paths of its jsonb columns, whose leaves follow the leaf of their column; NULL: none declared */
	int		   *path_first;		/* [natts + 1] the first leaf the shredder fills for attribute a, -1: none */
	struct SiftColDef *path_def;	/* [ncols] the definition of a leaf of a declared path, zeroed for the others; NULL: none declared */
	uint32		schema_hash;
	int			ncols;
	int			natts;
	int		   *att_first;		/* [natts + 1]: first leaf of attribute a (1-based), -1 when dropped */
	int16	   *leaf_attno;		/* [ncols] */
	SiftCellKind *kinds;
	uint8	   *hints;
	uint8	   *scales;
	int16	   *parent;
	bool	   *key_leaf;
	const char **key_name;
	uint16	   *key_len;
	int16	   *key_attno;
	bool		has_keys;
	bool		has_groups;
	bool		has_jsonb;
	bool		headerless;		/* sift_table (SIFT_COMPAT_NATIVE_STRINGS): text, varchar, char(n), bytea and name keep their bytes bare and a uuid its 16 bytes, as a sift_col index does */
	uint16		key_cols[SIFT_KEY_ORDER_MAX];
	int			nkey;
	int64		time_unit[SIFT_MANIFEST_TIME_COLS];
	SiftEpochKind epoch_kind;
	uint32		epoch_mult;
	int			nscopes;
	struct SiftScopeDecl *scopes;
	int			nconns;
	struct SiftConnDecl *conns;
	struct SiftF2Packer *packers;	/* a table: how each attribute with a leaf becomes a cell, made with the first row packed (f2_store.c); NULL before */
	int			npackers;
	struct SiftCompressPolicy *comp_policy;
	struct SiftSkipPolicy *skip_policy;
	struct SiftSketchPolicy *sketch_policy;
	Oid		   *opfamily;		/* [natts + 1]: the default btree operator family of each attribute and its equality operator, InvalidOid for an attribute without a leaf or an order; NULL on an index store */
	Oid		   *eq_opno;
	SiftPartSpec spec;
	void	   *host_data;		/* sift_col: SiftColRel; sift_table: SiftTblF2Extra */
} SiftF2Store;
extern SiftF2Store *sift_f2_store_open(Relation rel);
extern SiftF2Store *sift_f2_store_from_oid(Oid relid);
extern SiftCompactCut sift_f2_store_cut(const SiftF2Store *s);
extern void sift_f2_rel_invalidate(Oid relid);
extern bool sift_f2_leaf_is_path(const SiftF2Store *s, int leaf);
extern bool *sift_f2_path_key_leaves(const SiftF2Store *s);
extern SiftCellKind sift_f2_kind_of_attribute(Form_pg_attribute att);
static inline bool
sift_f2_attr_is_virtual(Form_pg_attribute att)
{
#ifdef ATTRIBUTE_GENERATED_VIRTUAL
	return att->attgenerated == ATTRIBUTE_GENERATED_VIRTUAL;
#else
	(void) att;
	return false;
#endif
}
static inline int16
sift_f2_delta_attnum(const SiftF2Store *store, int leaf)
{
	return store->host->host_kind == SIFT_F2_HOST_TABLE ? store->leaf_attno[leaf] : (int16) (leaf + 1);
}
static inline bool
sift_f2_attr_has_leaf(Form_pg_attribute att)
{
	return !att->attisdropped && !sift_f2_attr_is_virtual(att);
}
extern void sift_f2_cell_of_datum(const SiftF2Store *store, Form_pg_attribute att, Datum d, MemoryContext row_cx, bool spill, SiftCell *c);
extern Datum sift_f2_bare_datum(Form_pg_attribute att, const char *bytes, uint32 len, MemoryContext cx);
extern Datum sift_f2_bare_datum_of(Oid typid, const char *bytes, uint32 len, MemoryContext cx);
typedef void (*SiftF2Invalidator) (uint32 hashvalue);
extern void sift_f2_invalidator_register(SiftF2Invalidator fn);
extern uint32 sift_f2_rel_hash(Relation rel);
/* The invalidators of every backend run when it next takes a lock of any relation, not when this transaction ends: for a change of what the caches hold that a statement of another backend may start on before the commit, a part that moved and kept its generation */
extern void sift_f2_invalidate_now(Relation rel);
extern bool sift_f2_inval_hits(uint32 relhash, uint32 hashvalue);
extern const int16 *sift_f2_store_part_phys(const SiftF2Store *store, const struct SiftF2ColMap *map, MemoryContext cx);
extern PGDLLIMPORT const SiftF2HostOps sift_col_host_ops;
extern PGDLLIMPORT const SiftF2HostOps sift_tbl_host_ops;
extern const SiftStoreOps sift_f2_store_ops;
extern const SiftOrderOps sift_f2_order_ops;
extern const SiftPreaggOps sift_f2_preagg_ops;
extern const SiftScopeOps sift_f2_scope_ops;
extern const SiftHybridOps sift_f2_hybrid_ops;
extern const SiftGpuOps sift_f2_gpu_ops;
extern const SiftZoneOps sift_f2_zone_ops;
extern const SiftDictOps sift_f2_dict_ops;
extern const SiftStoreParOps sift_f2_par_ops;
extern const SiftJsonbOps sift_f2_jsonb_ops;
extern bool sift_f2_ops_sorted_by(Oid relid, bool is_table, const int *atts, int n);
extern bool sift_f2_ops_leaf_holds(Oid relid, bool is_table, int att, int cls);
extern bool sift_f2_jsonb_paths_plan_cheap(Relation rel, bool is_table);
extern bool sift_f2_jsonb_paths_exact(Relation rel, bool is_table, const Bitmapset *paths);
extern bool sift_f2_jsonb_recordset_exact(Relation rel, bool is_table, int group_leaf, const Bitmapset *paths);
extern bool sift_f2_jsonb_float8_paths_bounded(Relation rel, bool is_table, const Bitmapset *paths, double limit);
extern int	sift_f2_jsonb_member_leaf(Oid relid, int att, const List *path);
extern bool sift_f2_jsonb_path_declared(Oid relid, bool is_table, int att, const List *path);
struct SiftCompressPolicy
{
	SiftCcPolicy *pol;			/* [ncols], the compression of each leaf */
};
struct SiftScopeDecl
{
	const SiftScopeSpec *spec;
	int			member_leaf;	/* the leaf of the column that holds the member key */
	int			time_leaf;		/* the leaf the units are cut by: the first date or timestamp column, -1: none */
};
struct SiftSketchPolicy
{
	SiftF2KllCols kll;			/* the leaves of the kll groups, ascending */
};
struct SiftSkipPolicy
{
	const char *spec;			/* the option as written: the columns a granule keeps a bloom filter or a trigram set of */
	uint8	   *decl;			/* [ncols] SIFT_SKIP_DECL_* bitmask resolved against store leaves */
};
struct SiftColShred
{
	const char *spec;			/* the option paths as written */
	bool		automatic;
};
extern bool sift_f2_attr_num64(Form_pg_attribute att, uint8 *scale);
extern void sift_f2_num64_cell(Datum d, uint8 scale, MemoryContext row_cx, SiftCell *c);
extern Datum sift_f2_num64_datum(int64 key, uint8 scale);
extern Datum sift_f2_num64_exception_datum(const char *payload, uint32 len, MemoryContext cx);
static inline bool
sift_f2_type_bare_bytes(Oid typid)
{
	return typid == TEXTOID || typid == VARCHAROID || typid == BPCHAROID || typid == BYTEAOID || typid == NAMEOID;
}
static inline bool
sift_f2_attr_bare_bytes(Form_pg_attribute att)
{
	return sift_f2_type_bare_bytes(att->atttypid);
}
extern int	sift_f2_store_attr_leaves(const SiftF2Store *store, int att);
#endif	/* SIFT_F2_STORE_H */
