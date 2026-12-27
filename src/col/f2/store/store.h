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
#include "col/f2/kll/kll.h"
#include "col/scope/ffi.h"

/* A varlena value longer than this is kept outside the granules by a host that has such a store (a table); its cell is a null cell with the tag below and the raw value as its payload */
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

	/* The logical leaves [0, store->ncols) mapped to the chunks of an opened part; NULL on sift_col */
	struct SiftF2ColMap *(*build_col_map) (const struct SiftF2Store *store, Relation rel, const SiftPart *part, MemoryContext cx);

	/* The wide-value extents of the rows a compaction drops, appended to release; NULL on sift_col */
	void		(*reclaim_dead_blobs) (Relation rel, const struct SiftF2Store *store, const SiftGranuleView *v, const uint64 *dropped_mask, struct SiftExtVec *release);

	/* The extents of the wide value one cell refers to (its payload under SIFT_COLTAG_WIDE_BLOB), appended to release; NULL on sift_col */
	void		(*release_wide_ref) (Relation rel, const char *ref_bytes, uint32 ref_len, struct SiftExtVec *release);

	/* The settled dead addresses, before compaction drops their rows, so that the secondary indexes lose them first; NULL on sift_col */
	void		(*on_vacuum_dead_tids) (void *vac_ctx, const uint64 *tids, uint32 ntids);

	/* The heap visibility map check of a granule; NULL on sift_table, whose MVCC is native and complete */
	uint16		(*filter_granule_vis) (void *vis_ctx, const SiftTidIndexEntry *tidx, const uint64 *tids, uint16 nrows, uint64 *sel_mask);

	/* Whether a scan must test its rows against the heap again; NULL on sift_table */
	bool		(*needs_heap_vet) (const struct SiftF2Store *store, const SiftColMetaPageData *meta);

	/* A wide value read back from its extents; NULL on sift_col */
	Datum		(*read_wide_blob) (Relation rel, const char *ref_bytes, uint32 ref_len, Oid typid, int16 typlen, MemoryContext dst_cx);

	/* The wide values of the rows of a stage written to their own extents, just before the rows are encoded as a part or a slab batch (col/f2/l0/stage.c); NULL on sift_col */
	void		(*spill_wide_blobs) (Relation rel, SiftRowBuf *rb);

	/* Releases wide blob extents already spilled from a stage whose subsequent slab/part write aborted before commit; NULL on sift_col */

	/* The staged rows of the relation were written out (col/f2/l0/stage_flush.c); NULL on sift_col */
	void		(*on_stage_written) (Relation rel);

	/* The options of the relation: reloptions for an index, sift.table_option_values for a table */
	void		(*load_options) (Relation rel, struct SiftF2Store *store, MemoryContext cx);

	/* The columns of a part written under another tuple descriptor than the relation has now, for a compaction that rewrites its rows; NULL (the pointer or the result): its columns are those of the store */
	const struct SiftColRemap *(*build_col_remap) (const struct SiftF2Store *store, Relation rel, const SiftPart *part, MemoryContext cx);

	/* Resets per-row key tracking on the host's JSONB shredder after flushing a stage; NULL when none */
	void		(*reset_shred_keys) (Relation rel, const struct SiftF2Store *store);

	/* The leaf holding top-level key of attribute attno, -1 when none */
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

/* Every backend drops what it caches of the relation (its store, by a RELOID syscache callback) when the transaction commits (the one that asks, at its next command): what
 * it is built from has changed in a catalog that no invalidation of PostgreSQL's covers */
extern void sift_f2_rel_invalidate(Oid relid);

/* A leaf of a declared path of a jsonb column of a table, which a part written before the declaration does not have */
extern bool sift_f2_leaf_is_path(const SiftF2Store *s, int leaf);
/* [ncols], in the current context: the leaves of a table that are a top-level key of a declared path, as SiftF2Rel.key_leaf says them of an index */
extern bool *sift_f2_path_key_leaves(const SiftF2Store *s);

/* The cells of the leaves of the declared paths of a table, and of the elements of its lists, from the values of the row's columns (elem: as for sift_f2_store_pack_row, zeroed) */

/* The kind of cell the leaf of a table attribute is: floats are SIFT_CELL_F8, other by-value types SIFT_CELL_INT, the rest a string image */
extern SiftCellKind sift_f2_kind_of_attribute(Form_pg_attribute att);

/* A virtual generated column (PostgreSQL 18) is computed where it is read: a row never stores a value for it, and the slot of a scan has it null */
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

/* The attributes of a table that have a leaf: not a dropped column, not a virtual one. att_first[a] of the others is -1 and no cell, chunk or key is made for them */
static inline bool
sift_f2_attr_has_leaf(Form_pg_attribute att)
{
	return !att->attisdropped && !sift_f2_attr_is_virtual(att);
}

/*
 * The cell of the value of an attribute of a table store; with spill, a varlena over SIFT_F2_WIDE_THRESHOLD becomes a null cell tagged SIFT_F2_TAG_WIDE_RAW that keeps the raw value (the varlena
 * with its header) as its payload. A headerless store keeps the bytes of a text, varchar, char(n) or bytea without their header and a name without its padding; any other string is the datum image.
 */
extern void sift_f2_cell_of_datum(const SiftF2Store *store, Form_pg_attribute att, Datum d, MemoryContext row_cx, bool spill, SiftCell *c);

/* The datum of a string cell of a headerless store: the varlena (a short header up to 126 bytes) or the zero padded name, in cx */
extern Datum sift_f2_bare_datum(Form_pg_attribute att, const char *bytes, uint32 len, MemoryContext cx);
extern Datum sift_f2_bare_datum_of(Oid typid, const char *bytes, uint32 len, MemoryContext cx);

/*
 * The relation invalidations of the Format 2.0 caches (the stores, the part pins, the address indexes, the granules): the backend takes one syscache callback on RELOID, whose
 * slots are its own (relcache callback slots are shared with every library, and running out is a FATAL), and it runs the invalidators registered here. An invalidator gets the
 * hash value of the relation that changed or was dropped, 0 for all of them, and asks sift_f2_inval_hits whether a relation of its cache is meant. The RELOID hash value of a
 * relation is taken when its cache entry is made (sift_f2_rel_hash) and kept: a syscache callback runs outside a transaction and must not look anything up.
 */
typedef void (*SiftF2Invalidator) (uint32 hashvalue);

extern void sift_f2_invalidator_register(SiftF2Invalidator fn);
extern uint32 sift_f2_rel_hash(Relation rel);

/* The invalidators of every backend run when it next takes a lock of any relation, not when this transaction ends: for a change of what the caches hold that a statement of another backend may start on before the commit, a part that moved and kept its generation */
extern void sift_f2_invalidate_now(Relation rel);
extern bool sift_f2_inval_hits(uint32 relhash, uint32 hashvalue);

/* The column of a part that holds each leaf of the store as it is (-1: the part has none), from the map of the part (host->build_col_map); NULL when the part has the columns of the store */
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

/* The core of the table: the parts of a relation are written sorted by the columns of its key_order, the leaf of an attribute that a scan decodes as it is stored */
extern bool sift_f2_ops_sorted_by(Oid relid, bool is_table, const int *atts, int n);
extern bool sift_f2_ops_leaf_holds(Oid relid, bool is_table, int att, int cls);
/* jsonb_member.c: SiftJsonbOps.member_leaf and path_declared, and the scalar leaf the paths option declares at a path (-1: none) */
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

/* The scale s of a numeric(p <= 18, s) attribute (a column of a table keeps it as a scaled integer); false for every other attribute, and for a numeric of no precision */
extern bool sift_f2_attr_num64(Form_pg_attribute att, uint8 *scale);

/* The cell of a numeric datum of an attribute that is NUM64: the scaled integer, or the null cell of a NaN that keeps the datum as its payload */
extern void sift_f2_num64_cell(Datum d, uint8 scale, MemoryContext row_cx, SiftCell *c);

/* The numeric of a scaled integer, and the one of an exception payload (a copy in cx, aligned) */
extern Datum sift_f2_num64_datum(int64 key, uint8 scale);
extern Datum sift_f2_num64_exception_datum(const char *payload, uint32 len, MemoryContext cx);

/* An attribute whose cell, in a headerless store, is the bare bytes of its value: text, varchar, char(n), bytea and name */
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

/* The leaves of attribute att of a table store: 0 for a dropped column, 1 for a scalar, more for a column the store shreds */
extern int	sift_f2_store_attr_leaves(const SiftF2Store *store, int att);

#endif	/* SIFT_F2_STORE_H */
