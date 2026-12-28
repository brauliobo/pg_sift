#ifndef SIFT_HOST_PG_REQUESTS_EXPR_H
#define SIFT_HOST_PG_REQUESTS_EXPR_H

/* === f2_expr_requests.h === */

typedef struct F2AsTupleDesc
{
	void * descriptor;
	int32 columns;
} F2AsTupleDesc;
typedef struct F2AsTupleEntry
{
	void * descriptor;
	int32 attribute;
	void * name;
	uint32 type_id;
	int32 typmod;
	int32 dimensions;
} F2AsTupleEntry;
typedef struct F2AsTupleFinalize
{
	void * descriptor;
} F2AsTupleFinalize;
typedef struct F2AsSlotCreate
{
	void * slot;
	void * descriptor;
	bool minimal;
} F2AsSlotCreate;
typedef struct F2AsSlotDrop
{
	void * slot;
} F2AsSlotDrop;
typedef struct F2AsSlotAction
{
	int32 action;
	void * slot;
	void * source;
} F2AsSlotAction;
typedef struct F2AsSlotCopy
{
	void * tuple;
	void * slot;
} F2AsSlotCopy;
typedef struct F2AsSlotAttr
{
	uint64 datum;
	void * slot;
	int32 attribute;
	bool is_null;
} F2AsSlotAttr;
typedef struct F2AsTupleForm
{
	void * tuple;
	bool is_index;
	void * descriptor;
	void * values;
	void * nulls;
} F2AsTupleForm;
typedef struct F2AsTupleFree
{
	void * tuple;
} F2AsTupleFree;
typedef struct F2AsSlotInfo
{
	void * slot;
	void * descriptor;
	void * values;
	void * nulls;
	int32 columns;
} F2AsSlotInfo;
typedef struct F2AsAttrInfo
{
	void * descriptor;
	int32 index;
	uint32 type_id;
	int32 typmod;
	int32 dimensions;
	int32 length;
	bool by_value;
	bool dropped;
	void * name;
	void * attribute;
	int32 columns;
} F2AsAttrInfo;
typedef struct F2AsSortBegin
{
	void * sort;
	void * descriptor;
	int32 keys;
	void * attributes;
	void * operators;
	void * collations;
	void * nulls_first;
	int32 work_mem;
} F2AsSortBegin;
typedef struct F2AsSortPut
{
	void * sort;
	void * slot;
} F2AsSortPut;
typedef struct F2AsSortGet
{
	bool found;
	void * sort;
	bool forward;
	void * slot;
} F2AsSortGet;
typedef struct F2AsSortAction
{
	int32 action;
	void * sort;
} F2AsSortAction;
typedef struct F2AsIndexScan
{
	void * index;
	int32 keys;
	int32 order_by;
	void * scan;
} F2AsIndexScan;
typedef struct F2AsIossTake
{
	bool taken;
	void * scan;
	bool visible;
	bool covered;
	void * data;
} F2AsIossTake;
typedef struct F2AsSnapshot
{
	void * snapshot;
	bool mvcc;
	uint32 snapshot_cid;
	uint32 current_cid;
	bool serializable;
	bool has_active;
	void * active;
	bool conflict;
	void * relation;
} F2AsSnapshot;
typedef struct F2AsVisibility
{
	uint32 status;
	void * relation;
	uint32 block;
	void * buffer;
} F2AsVisibility;
typedef struct F2AsStatAdd
{
	int32 statistic;
	int64 amount;
} F2AsStatAdd;
typedef struct F2AsScanStat
{
	int32 statistic;
	uint64 amount;
} F2AsScanStat;
typedef struct F2AsCosts
{
	double sequential_page;
	double random_page;
	double cpu_tuple;
	double cpu_operator;
	uint64 work_mem;
	uint64 budget;
	int32 max_scale;
	int32 max_keys;
	void * next_part;
	void * rest_sink;
	void * pick_projection;
	void * projection_source;
	void * path_methods;
} F2AsCosts;
typedef struct F2AsIndexCost
{
	double cpu_index_tuple;
} F2AsIndexCost;
typedef struct F2AsScanCount
{
	void * scan;
} F2AsScanCount;
typedef struct F2AsScanCollect
{
	void * scan;
	void * batch;
} F2AsScanCollect;
typedef struct F2AsEmitTid
{
	void * scan;
	void * batch;
	uint64 tid;
} F2AsEmitTid;
typedef struct F2AsScanAppend
{
	int32 result;
	void * scan;
	int32 count;
} F2AsScanAppend;
typedef struct F2AsScanPlan
{
	void * plan;
	void * scan;
	void * key;
} F2AsScanPlan;
typedef struct F2AsScanBound
{
	int32 index;
	bool first;
	void * scan;
	void * bound;
	int32 count;
} F2AsScanBound;
typedef struct F2AsSelectEntry
{
	bool selected;
	void * entry;
	void * view;
	void * keys;
	void * time;
	void * window;
} F2AsSelectEntry;
typedef struct F2AsEntryTime
{
	bool matches;
	void * entry;
	void * window;
} F2AsEntryTime;
typedef struct F2AsPartTime
{
	bool matches;
	void * part;
	void * window;
} F2AsPartTime;
typedef struct F2AsPartOverlap
{
	bool overlaps;
	void * part;
	void * keys;
} F2AsPartOverlap;
typedef struct F2AsPartWanted
{
	bool wanted;
	void * part;
	void * keys;
	void * window;
} F2AsPartWanted;
typedef struct F2AsSlabWanted
{
	bool wanted;
	void * slab;
	void * keys;
	void * window;
	void * spec;
} F2AsSlabWanted;
typedef struct F2AsBoundsWanted
{
	bool wanted;
	void * bounds;
	void * keys;
	void * window;
	void * spec;
} F2AsBoundsWanted;
typedef struct F2AsKeySet
{
	bool valid;
	void * relation;
	void * spec;
	void * predicates;
	int32 count;
	void * keys;
} F2AsKeySet;
typedef struct F2AsKeyUnion
{
	void * dest;
	void * left;
	void * right;
	void * spec;
} F2AsKeyUnion;
typedef struct F2AsTimeWindow
{
	bool valid;
	void * spec;
	void * predicates;
	int32 count;
	void * window;
} F2AsTimeWindow;
typedef struct F2AsKeyPlan
{
	void * relation;
	void * spec;
	void * predicates;
	int32 count;
	void * keys;
	void * plan;
} F2AsKeyPlan;
typedef struct F2AsRelKeySpec
{
	bool valid;
	void * relation;
	void * spec;
} F2AsRelKeySpec;
typedef struct F2AsRowBound
{
	void * plan;
	void * key;
	uint32 operator;
	void * value;
	int32 count;
} F2AsRowBound;
typedef struct F2AsBuildKeys
{
	void * plan;
	void * predicates;
	int32 count;
	void * keys;
} F2AsBuildKeys;
typedef struct F2AsOrderMatches
{
	bool matches;
	void * scan;
} F2AsOrderMatches;
typedef struct F2AsDrain
{
	void * scan;
	void * emit;
} F2AsDrain;
typedef struct F2AsCompilePreds
{
	void * scan;
	void * predicates;
} F2AsCompilePreds;
typedef struct F2AsScanSlab
{
	void * relation;
	void * scan;
	void * store;
	void * schema;
	void * entry;
	uint32 head;
	void * pending;
	void * snapshot;
} F2AsScanSlab;
typedef struct F2AsScanSpan
{
	void * relation;
	void * scan;
	void * schema;
	void * pin;
	void * predicates;
	uint32 start;
	uint32 end;
	void * pending;
	void * snapshot;
} F2AsScanSpan;
typedef struct F2AsOpenSlot
{
	bool opened;
	void * relation;
	void * scan;
	void * slot;
	void * schema;
	void * entry;
	void * tail;
	uint64 manifest_version;
	void * pin;
	void * snapshot;
	void * context;
} F2AsOpenSlot;
typedef struct F2AsNoteParts
{
	void * relation;
	void * parts;
	int32 count;
	bool force;
} F2AsNoteParts;
typedef struct F2AsInvalidate
{
	void * relation;
} F2AsInvalidate;
typedef struct F2AsScanPreds
{
	bool matched;
	void * scan;
	void * batch;
	void * predicates;
} F2AsScanPreds;
typedef struct F2AsValuesDatum
{
	uint64 datum;
	void * values;
	uint32 type_id;
	int32 length;
	bool by_value;
	void * context;
	void * nulls;
} F2AsValuesDatum;
typedef struct F2AsNumericException
{
	uint64 datum;
	void * view;
	int32 row;
} F2AsNumericException;
typedef struct F2AsKeyNumeric
{
	uint64 datum;
	int32 scale;
	int64 key;
} F2AsKeyNumeric;
typedef struct F2AsNumericLeaf
{
	bool fits;
	int32 scale;
	uint64 datum;
	int64 key;
} F2AsNumericLeaf;
typedef struct F2AsNumericBounds
{
	bool fits;
	int32 scale;
	uint64 datum;
	int64 lower;
	int64 upper;
} F2AsNumericBounds;
typedef struct F2AsBareDatum
{
	uint64 datum;
	uint32 type_id;
	void * view;
	uint32 row;
	void * context;
} F2AsBareDatum;
typedef struct F2AsJsonbDatum
{
	bool is_string;
	void * view;
	int32 row;
	uint64 datum;
} F2AsJsonbDatum;
typedef struct F2AsTextDatum
{
	uint64 datum;
	void * data;
	int32 length;
} F2AsTextDatum;
typedef struct F2AsDetoast
{
	uint64 datum;
	void * bytes;
	uint32 length;
	uint32 size;
} F2AsDetoast;
typedef struct F2AsCopyDatum
{
	uint64 copy;
	uint64 datum;
	bool by_value;
	int32 length;
} F2AsCopyDatum;
typedef struct F2AsFetchAttr
{
	uint64 datum;
	void * tuple;
	int32 attribute;
} F2AsFetchAttr;
typedef struct F2AsScalarDatum
{
	uint64 datum;
	void * values;
	void * nulls;
	int32 index;
	void * descriptor;
	void * context;
} F2AsScalarDatum;
typedef struct F2AsArrayInfo
{
	uint64 datum;
	uint32 element_type;
	int32 count;
	bool deconstruct;
	uint32 type_id;
	void * values;
	void * nulls;
	int32 elements;
} F2AsArrayInfo;
typedef struct F2AsArrayMake
{
	void * array;
	void * values;
	int32 count;
	uint32 element_type;
	int32 length;
	bool by_value;
	int32 alignment;
} F2AsArrayMake;
typedef struct F2AsKeyValue
{
	uint32 type_id;
	uint64 datum;
	void * key;
} F2AsKeyValue;
typedef struct F2AsNumericDatum
{
	uint64 datum;
} F2AsNumericDatum;
typedef struct F2AsTypeOid
{
	uint32 result;
	int32 kind;
	uint32 oid;
	void * node;
} F2AsTypeOid;
typedef struct F2AsStrategy
{
	int32 strategy;
	uint32 operator;
	uint32 family;
} F2AsStrategy;
typedef struct F2AsOpProperties
{
	uint32 operator;
	uint32 family;
	int32 strategy;
	uint32 left_type;
	uint32 right_type;
} F2AsOpProperties;
typedef struct F2AsFamilyMember
{
	uint32 operator;
	uint32 family;
	uint32 left_type;
	uint32 right_type;
	int32 strategy;
} F2AsFamilyMember;
typedef struct F2AsTypeCache
{
	uint32 type_id;
	uint32 family;
	uint32 input_type;
	uint32 equality;
} F2AsTypeCache;
typedef struct F2AsTypeLayout
{
	uint32 type_id;
	bool by_value;
	int32 length;
	int32 alignment;
} F2AsTypeLayout;
typedef struct F2AsPrivateStrategy
{
	int32 strategy;
	uint32 operator;
	uint32 type_id;
} F2AsPrivateStrategy;
typedef struct F2AsComparable
{
	bool valid;
	bool text;
	uint32 left;
	uint32 right;
} F2AsComparable;
typedef struct F2AsAttrType
{
	uint32 relation;
	int32 number;
	uint32 type_id;
	int32 typmod;
	uint32 collation;
} F2AsAttrType;
typedef struct F2AsAttrNumber
{
	int32 number;
	uint32 relation;
	void * name;
} F2AsAttrNumber;
typedef struct F2AsCatalogName
{
	void * result;
	int32 kind;
	uint32 oid;
	int32 number;
	void * input;
} F2AsCatalogName;
typedef struct F2AsColType
{
	uint32 column_type;
	uint32 type_id;
} F2AsColType;


/* === bm25_pg_a.h === */
typedef struct
{
	bool tracked;
	void *parent;
	void *name;
	void *context;
} Bm25PgCreateContext;
extern SiftStatus bm25_pg_create_context(Bm25PgCreateContext *a, SiftErrBuf *err);
typedef struct
{
	int64 code;
	void *message;
	void *detail;
	void *hint;
} Bm25PgReportError;
extern SiftStatus bm25_pg_report_error(Bm25PgReportError *a, SiftErrBuf *err);
typedef struct
{
	int64 kind;
	uint64 value;
} Bm25PgLimit;
extern SiftStatus bm25_pg_limit(Bm25PgLimit *a, SiftErrBuf *err);
typedef struct
{
	int64 setting;
} Bm25PgTestSetting;
extern SiftStatus bm25_pg_test_setting(Bm25PgTestSetting *a, SiftErrBuf *err);
typedef struct
{
	int64 resource;
} Bm25PgResourceId;
extern SiftStatus bm25_pg_resource_id(Bm25PgResourceId *a, SiftErrBuf *err);
typedef struct
{
	int64 phase;
} Bm25PgVisitPhase;
extern SiftStatus bm25_pg_visit_phase(Bm25PgVisitPhase *a, SiftErrBuf *err);
typedef struct
{
	void *relation;
	void *name;
} Bm25PgRelationName;
extern SiftStatus bm25_pg_relation_name(Bm25PgRelationName *a, SiftErrBuf *err);
typedef struct
{
	void *relation;
	void *info;
} Bm25PgIndexInfo;
extern SiftStatus bm25_pg_index_info(Bm25PgIndexInfo *a, SiftErrBuf *err);
typedef struct
{
	int64 length;
	void *text;
	void *data;
} Bm25PgTextData;
extern SiftStatus bm25_pg_text_data(Bm25PgTextData *a, SiftErrBuf *err);
typedef struct
{
	void *text;
	uint64 datum;
} Bm25PgTextDatum;
extern SiftStatus bm25_pg_text_datum(Bm25PgTextDatum *a, SiftErrBuf *err);
typedef struct
{
	int64 length;
	void *data;
	void *text;
} Bm25PgMakeText;
extern SiftStatus bm25_pg_make_text(Bm25PgMakeText *a, SiftErrBuf *err);
typedef struct
{
	int64 keys, order_bys;
	void *index;
	void *opaque;
	void *scan;
} Bm25PgBeginScan;
extern SiftStatus bm25_pg_begin_scan(Bm25PgBeginScan *a, SiftErrBuf *err);
typedef struct
{
	void *scan;
	void *opaque;
} Bm25PgScanOpaque;
extern SiftStatus bm25_pg_scan_opaque(Bm25PgScanOpaque *a, SiftErrBuf *err);
typedef struct
{
	void *scan;
	void *keys;
} Bm25PgCopyKeys;
extern SiftStatus bm25_pg_copy_keys(Bm25PgCopyKeys *a, SiftErrBuf *err);
typedef struct
{
	int64 count;
	void *scan;
	void *index;
	void *heap;
	void *keys;
} Bm25PgScanInfo;
extern SiftStatus bm25_pg_scan_info(Bm25PgScanInfo *a, SiftErrBuf *err);
typedef struct
{
	int64 position;
	void *keys;
	void *key;
} Bm25PgScanKey;
extern SiftStatus bm25_pg_scan_key(Bm25PgScanKey *a, SiftErrBuf *err);
typedef struct
{
	void *scan;
	uint64 block, offset;
} Bm25PgSetTid;
extern SiftStatus bm25_pg_set_tid(Bm25PgSetTid *a, SiftErrBuf *err);
typedef struct
{
	bool recheck;
	int64 count;
	void *bitmap;
	void *offsets;
	uint64 block;
} Bm25PgAddTuples;
extern SiftStatus bm25_pg_add_tuples(Bm25PgAddTuples *a, SiftErrBuf *err);
typedef struct
{
	void *scan;
	void *index;
} Bm25PgCountScan;
extern SiftStatus bm25_pg_count_scan(Bm25PgCountScan *a, SiftErrBuf *err);
typedef struct
{
	void *state;
	uint64 flags, relid;
} Bm25PgIndexFlags;
extern SiftStatus bm25_pg_index_flags(Bm25PgIndexFlags *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	void *name;
	uint64 oid;
} Bm25PgRegConfig;
extern SiftStatus bm25_pg_reg_config(Bm25PgRegConfig *a, SiftErrBuf *err);
typedef struct
{
	int64 token, count;
	uint64 config;
	bool lookup_token;
} Bm25PgConfigMap;
extern SiftStatus bm25_pg_config_map(Bm25PgConfigMap *a, SiftErrBuf *err);
typedef struct
{
	int64 token, dictionary, length, count;
	void *word;
	void *lexemes;
	void *result;
	uint64 config;
} Bm25PgLexize;
extern SiftStatus bm25_pg_lexize(Bm25PgLexize *a, SiftErrBuf *err);
typedef struct
{
	bool success;
	int64 action, kind, count;
	void *context;
	void *name;
	void *callback;
	void *release;
	void *reset;
	uint64 value;
} Bm25PgCacheAction;
extern SiftStatus bm25_pg_cache_action(Bm25PgCacheAction *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	void *index;
	void *keys;
	void *analyzer;
} Bm25PgInitKeys;
extern SiftStatus bm25_pg_init_keys(Bm25PgInitKeys *a, SiftErrBuf *err);
typedef struct
{
	void *keys;
	void *index;
} Bm25PgKeyIndex;
extern SiftStatus bm25_pg_key_index(Bm25PgKeyIndex *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	int64 column;
	void *keys;
	void *output;
} Bm25PgKeyOutput;
extern SiftStatus bm25_pg_key_output(Bm25PgKeyOutput *a, SiftErrBuf *err);
typedef struct
{
	void *slot;
	void *info;
	void *heap;
	void *estate;
	void *values;
	void *nulls;
} Bm25PgFormKeys;
extern SiftStatus bm25_pg_form_keys(Bm25PgFormKeys *a, SiftErrBuf *err);
typedef struct
{
	int64 column;
	void *keys;
	uint64 value, hash, seed;
} Bm25PgHashKey;
extern SiftStatus bm25_pg_hash_key(Bm25PgHashKey *a, SiftErrBuf *err);
typedef struct
{
	void *array;
	uint64 datum, element;
} Bm25PgArrayInfo;
extern SiftStatus bm25_pg_array_info(Bm25PgArrayInfo *a, SiftErrBuf *err);
typedef struct
{
	int64 keys, count;
	void *index;
	void *types;
	void *attributes;
} Bm25PgIncludedColumns;
extern SiftStatus bm25_pg_included_columns(Bm25PgIncludedColumns *a, SiftErrBuf *err);
typedef struct
{
	bool standard;
	int64 keys, count;
	void *index;
	void *heap;
	void *attributes;
	void *types;
} Bm25PgHeapColumns;
extern SiftStatus bm25_pg_heap_columns(Bm25PgHeapColumns *a, SiftErrBuf *err);
typedef struct
{
	int64 rows, columns;
	void *heap;
	void *offsets;
	void *attributes;
	void *types;
	void *intlike;
	void *values;
	void *status;
	void *slot;
	uint64 block;
	bool use_table;
} Bm25PgReadAttributes;
extern SiftStatus bm25_pg_read_attributes(Bm25PgReadAttributes *a, SiftErrBuf *err);
typedef struct
{
	bool enabled;
	void *heap;
} Bm25PgStagesRows;
extern SiftStatus bm25_pg_stages_rows(Bm25PgStagesRows *a, SiftErrBuf *err);
typedef struct
{
	bool wait, conflict;
	uint64 relation;
} Bm25PgLockConflicts;
extern SiftStatus bm25_pg_lock_conflicts(Bm25PgLockConflicts *a, SiftErrBuf *err);
typedef struct
{
	bool snapshot, window;
	void *index;
	void *heap;
	void *analyzer;
	void *keys;
	void *state;
	void *context;
	void *slot;
	void *info;
} Bm25PgOpenText;
extern SiftStatus bm25_pg_open_text(Bm25PgOpenText *a, SiftErrBuf *err);
typedef struct
{
	bool snapshot;
	void *state;
	void *context;
	void *slot;
	void *estate;
	void *heap;
} Bm25PgCloseText;
extern SiftStatus bm25_pg_close_text(Bm25PgCloseText *a, SiftErrBuf *err);
typedef struct
{
	void *state;
	void *heap;
	void *context;
	void *keys;
	void *texts;
	void *unique_keys;
	void *has_keys;
	void *order;
	uint64 value;
} Bm25PgTextState;
extern SiftStatus bm25_pg_text_state(Bm25PgTextState *a, SiftErrBuf *err);
typedef struct
{
	void *state;
	void *info;
} Bm25PgSetTextState;
extern SiftStatus bm25_pg_set_text_state(Bm25PgSetTextState *a, SiftErrBuf *err);
typedef struct
{
	bool found;
	void *state;
	uint64 block, offset;
} Bm25PgFetchText;
extern SiftStatus bm25_pg_fetch_text(Bm25PgFetchText *a, SiftErrBuf *err);
typedef struct
{
	void *state;
	void *values;
	void *nulls;
	void *context;
	void *keys;
	void *analyzer;
} Bm25PgTextKeys;
extern SiftStatus bm25_pg_text_keys(Bm25PgTextKeys *a, SiftErrBuf *err);
typedef struct
{
	void *state;
	uint64 block, offset, order;
} Bm25PgFetchOrder;
extern SiftStatus bm25_pg_fetch_order(Bm25PgFetchOrder *a, SiftErrBuf *err);
#endif
