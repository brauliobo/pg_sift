//! `sift_col` reloption descriptor table (`Sync`-safe `&'static CStr` entries).

use core::ffi::{CStr, c_char, c_int};
use core::ptr;

use sift_col_am::options::{
    SIFT_COL_DEAD_AUTO, SIFT_DEFAULT_WRITE_BUFFER_LIMIT, SIFT_SUPER_DEFAULT_FAN, SIFT_SUPER_MAX_FAN,
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CReloptDesc {
    pub kind: c_int,
    pub name: *const c_char,
    pub desc: *const c_char,
    pub default_int: c_int,
    pub min_int: c_int,
    pub max_int: c_int,
    pub default_real: f64,
    pub min_real: f64,
    pub max_real: f64,
    pub default_bool: bool,
    pub default_str: *const c_char,
    pub validator_id: c_int,
    pub lockmode: c_int,
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct ReloptSpec {
    pub kind: c_int,
    pub name: &'static CStr,
    pub desc: &'static CStr,
    pub default_int: c_int,
    pub min_int: c_int,
    pub max_int: c_int,
    pub default_real: f64,
    pub min_real: f64,
    pub max_real: f64,
    pub default_bool: bool,
    pub default_str: Option<&'static CStr>,
    pub validator_id: c_int,
    pub lockmode: c_int,
}

impl ReloptSpec {
    pub(crate) fn to_c(self) -> CReloptDesc {
        CReloptDesc {
            kind: self.kind,
            name: self.name.as_ptr(),
            desc: self.desc.as_ptr(),
            default_int: self.default_int,
            min_int: self.min_int,
            max_int: self.max_int,
            default_real: self.default_real,
            min_real: self.min_real,
            max_real: self.max_real,
            default_bool: self.default_bool,
            default_str: self.default_str.map_or(ptr::null(), CStr::as_ptr),
            validator_id: self.validator_id,
            lockmode: self.lockmode,
        }
    }
}

const fn r_int(
    name: &'static CStr,
    desc: &'static CStr,
    d: c_int,
    lo: c_int,
    hi: c_int,
) -> ReloptSpec {
    ReloptSpec {
        kind: 0,
        name,
        desc,
        default_int: d,
        min_int: lo,
        max_int: hi,
        default_real: 0.0,
        min_real: 0.0,
        max_real: 0.0,
        default_bool: false,
        default_str: None,
        validator_id: 0,
        lockmode: 0,
    }
}

const fn r_real(name: &'static CStr, desc: &'static CStr, d: f64, lo: f64, hi: f64) -> ReloptSpec {
    ReloptSpec {
        kind: 1,
        name,
        desc,
        default_int: 0,
        min_int: 0,
        max_int: 0,
        default_real: d,
        min_real: lo,
        max_real: hi,
        default_bool: false,
        default_str: None,
        validator_id: 0,
        lockmode: 0,
    }
}

const fn r_bool(name: &'static CStr, desc: &'static CStr, d: bool) -> ReloptSpec {
    ReloptSpec {
        kind: 2,
        name,
        desc,
        default_int: 0,
        min_int: 0,
        max_int: 0,
        default_real: 0.0,
        min_real: 0.0,
        max_real: 0.0,
        default_bool: d,
        default_str: None,
        validator_id: 0,
        lockmode: 0,
    }
}

const fn r_str(
    name: &'static CStr,
    desc: &'static CStr,
    def: Option<&'static CStr>,
    val_id: c_int,
    lockmode: c_int,
) -> ReloptSpec {
    ReloptSpec {
        kind: 3,
        name,
        desc,
        default_int: 0,
        min_int: 0,
        max_int: 0,
        default_real: 0.0,
        min_real: 0.0,
        max_real: 0.0,
        default_bool: false,
        default_str: def,
        validator_id: val_id,
        lockmode,
    }
}

const fn r_enum(kind: c_int, name: &'static CStr, desc: &'static CStr) -> ReloptSpec {
    ReloptSpec {
        kind,
        name,
        desc,
        default_int: 0,
        min_int: 0,
        max_int: 0,
        default_real: 0.0,
        min_real: 0.0,
        max_real: 0.0,
        default_bool: false,
        default_str: None,
        validator_id: 0,
        lockmode: 0,
    }
}

pub(crate) static COL_RELOPTS: &[ReloptSpec] = &[
    r_int(c"compact_l0_threshold", c"L0 parts before compaction", -1, -1, i32::MAX),
    r_real(c"dead_scale_factor", c"Dead row fraction for rewrite", -1.0, -1.0, 1.0),
    r_int(c"write_buffer_limit", c"Format 1 only (deprecated in 6.0; automatic in Format 2.0): Write buffer size in kB before it is sealed for promotion", SIFT_DEFAULT_WRITE_BUFFER_LIMIT, 64, 1_048_576),
    r_int(c"dead_rewrite_pct", c"Percent of dead rows above which maintenance rewrites a lone segment to drop them (0 when the scans of its dirty units cost more than the rewrite, 100 never)", SIFT_COL_DEAD_AUTO, 0, 100),
    r_bool(c"vacuum_truncate", c"VACUUM gives the free blocks at the end of the index file back to the operating system", true),
    r_str(c"paths", c"jsonb paths shredded into columns, by index attribute name", Some(c""), 15, 1),
    r_str(c"compression", c"chunk compression: auto, none, lz4, zstd, encodings; per column: 'auto; col=zstd:9'", Some(c""), 1, 0),
    r_str(c"preagg", c"pre-aggregates of every unit: basic (Format 2 default), off, or cube(dim: measure, ...; dim2: ...)", Some(c""), 3, 0),
    r_str(c"buckets", c"Format 2.0: the numeric leaves of map values and list elements whose values every element cube counts in five bins around two cuts, so that count(*) FILTER (WHERE value >= c1) and the like read the cubes: 'metrics.*: [6.0, 8.0]; items[].weight: [1, 5]' (default none)", Some(c""), 17, 0),
    r_bool(c"rollup_on_demand", c"Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): A scan that reads units for lack of their rollups asks the background worker to rebuild them (default on)", true),
    r_bool(c"cluster_advice", c"Format 1 only (deprecated in 6.0; automatic in Format 2.0): sift.cluster_advice() may recommend a physical order or a key_cut for the table of this index, and CREATE INDEX may suggest key_cut (default on; maintenance only, not part of the format)", true),
    r_enum(4, c"array_lengths", c"Format 1 only (deprecated in 6.0; automatic in Format 2.0): The array columns of the index keep their cardinality and array_length(x, 1) as two integer columns of their own, so that cardinality(x), array_length(x, 1) and x IS [NOT] NULL are read without the arrays (about 1 byte a row for each array column): on for every array column, off for none, auto (default) is on for the index that CREATE INDEX or REINDEX builds and off for an index built before the option; a change is refused while the index holds segments"),
    r_enum(5, c"dict_lookup", c"Format 1 only (deprecated in 6.0; automatic in Format 2.0): A dictionary of 1,024 strings or more of the segments written from now on is stored in blocks that are read in place, without loading it whole, where that adds at most 3% to the segment (ids, hashes, uuids and long strings; short strings that repeat words stay in the compact form); the option adds the order of the strings, so that an equality, an IN list or a prefix test reads it in place too: auto (default) for the columns of point_tid_columns, key_columns and return_columns, on for every column, off for none (the segments are column format minor 14; the order is 4 bytes a string)"),
    r_bool(c"cube_minmax", c"Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): The cube of every unit written from now on also holds the minimum and maximum of each integer measure per group; the segments are column format minor 7 (default on)", true),
    r_bool(c"key_table", c"Format 1 only (deprecated in 6.0; automatic in Format 2.0): The segments written from now on keep, for each key_columns leaf, a table of its distinct keys with the rows, sums, minima and maxima of each, where that adds at most 3% to the segment, so that count, sum, min and max WHERE key = x read one record of a segment, not its units; the segments are column format minor 22, which 3.4 and older libraries cannot read (default on)", true),
    r_str(c"rollup_dims", c"Deprecated alias of rollup_columns, which wins when both are set", Some(c""), 5, 0),
    r_str(c"rollup_columns", c"Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): the scalar columns that the rollup of the rows of every unit written from now on groups by: 'col, col' or 'col, col: measure, ...', 'auto' (default) or 'off'; the segments are column format minor 8", Some(c""), 7, 0),
    r_str(c"calendar_columns", c"Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): the date, timestamp and timestamptz columns whose calendar cells (days, else months, else years) every unit written from now on keeps, so that a GROUP BY of date_trunc, extract or a cast of them, and a range, are answered from the cells; 'col, col', 'all' or 'off' (default all, unless the index has JSON paths; the cube holds at most 16 dimensions with the default dims, a list that does not fit is refused and 'all' keeps the columns that fit; the segments are column format minor 8)", Some(c""), 8, 0),
    r_str(c"key_columns", c"Format 1 only (deprecated in 6.0; replaced by skip_index in Format 2.0): the columns whose keys every unit written from now on keeps, as a key list or a bitmap where that takes a few percent of the unit (a count(DISTINCT column) over whole units reads no row, an equality or IN test skips the units that lack the key) and, for a column named here, as a bloom filter where it does not; 'col, col', 'off' or 'auto' (the int2, int4, int8 and date foreign key columns and the columns named *_id that are not unique, or unique when the index is key cut or the heap is not in their order, and that the cube does not hold; chosen by CREATE INDEX and REINDEX when the option is not set); the segments are column format minor 10, 15 for a key list or bitmap, 23 for a list of runs (default auto)", None, 2, 0),
    r_str(c"key_cut", c"Format 1 only (deprecated in 6.0; replaced by key_order in Format 2.0): the integer, date, timestamp, numeric and float columns, most significant first, whose range cuts the units that promotion, merge and REINDEX write (a key-cut unit lists its TIDs; the segments are column format minor 17); 'col, col', 'off' or 'auto' (CREATE INDEX and REINDEX sample the heap and cut by the first key-shaped column whose equality reads many units and that no ordered leaf competes with; a unit is a superblock otherwise; default auto)", None, 0, 0),
    r_int(c"key_cut_rows", c"Deprecated and ignored; accepted so that an index that stores it, a dump and ALTER INDEX .. RESET keep working", 0, 0, i32::MAX),
    r_str(c"order_columns", c"Deprecated and ignored; accepted so that an index that stores it, a dump and ALTER INDEX .. RESET keep working (the order arrays of order_array_columns answer what its sorted runs did)", Some(c""), 0, 0),
    r_str(c"order_array_columns", c"Format 1 only (deprecated in 6.0; replaced by key_order in Format 2.0): the integer, date and timestamp columns whose segments written from now on also keep every row's key and heap address sorted, so that a range of the column of up to 16,384 rows and ORDER BY column LIMIT n above 32 read the entries between the bounds, whatever the number of units; 4 to 7 bytes a row for each column; the segments are column format minor 21; 'col, col', 'off' or 'auto' (CREATE INDEX and REINDEX choose up to two columns of 100,000 rows or more whose values are scattered over the heap, that is the default)", None, 12, 0),
    r_str(c"key_order", c"the integer, date, timestamp, numeric and float column, or 'group, key', whose order the rows are kept in: for one column it stands for key_cut and order_array_columns on it, for 'group, key' for order_array_columns on the key and order_array_group on the group (key_cut is left to the build), each while the option itself is not set; for a table that is stored in the order of the key (default none)", Some(c""), 25, 0),
    r_str(c"order_layout", c"Format 1 only (deprecated in 6.0; replaced by key_order in Format 2.0): how the order arrays of order_array_columns are laid out: 'whole' keeps the key of every row, 'compact' keeps the heap address of every row and its key rounded to a bucket (the exact key is read from the table row where a scan needs it); 'auto' (default) keeps each chunk of 512 entries compact where that is at least a fifth smaller and whole elsewhere; a list gives a layout to columns: 'compact: ts, created; whole: id'. It never adds an array: order_array_columns says which columns have one", Some(c""), 11, 0),
    r_str(c"order_array_group", c"Format 1 only (deprecated in 6.0; replaced by key_order in Format 2.0): a column (integer, date or timestamp) that the arrays of order_array_columns are grouped by: they keep the rows sorted by this column and then the key, so that WHERE group = x ORDER BY column LIMIT n reads n entries of the group x whatever the number of units; a row with no value of it is not in them, and ORDER BY column LIMIT n without the condition reads the units; 3 to 7 bytes a row for each column (default none)", Some(c""), 10, 0),
    r_str(c"hll_columns", c"Format 1 only (deprecated in 6.0; replaced by sketches in Format 2.0): the int2, int4, int8, date, timestamp, timestamptz, text, varchar and uuid columns whose distinct values every unit written from now on keeps as a HyperLogLog sketch (sift.approx_count_distinct reads one sketch a unit, not the rows; count(DISTINCT) stays exact); the segments are column format minor 18 (default none)", Some(c""), 13, 0),
    r_str(c"sketches", c"the sketches every part of a format major 2 index written from now on keeps of its columns: 'kll(latency, size(k=400)); hll(user_id)' (default none). kll keeps a quantile sketch of an int2, int4, int8, float4, float8, numeric, date, timestamp or timestamptz column (k from 64 to 1024, default 200; sift.approx_percentile and sift.approx_quantiles read one sketch a part, not the rows, when 1% or less of the rows are dead, pending or in no sketch); hll is the list of hll_columns", Some(c""), 14, 0),
    r_str(c"skip_index", c"the columns of a format major 2 index that get a skipping index for high cardinality, written with every part from now on: 'column: bloom' (a Bloom filter of the values of each granule, for equality and IN) or 'column: trigram' (a filter of the three byte windows of a string, for LIKE and ILIKE), separated by commas (default none). The exact summaries of the columns with few distinct values are always written", Some(c""), 21, 0),
    r_str(c"time_slice", c"time interval for N-epoch partitioning of Format Major 2 parts ('off', or '[N] day|week|month|quarter|year'; default none)", Some(c""), 16, 0),
    r_str(c"point_columns", c"Deprecated and ignored; accepted so that an index that stores it, a dump and ALTER INDEX .. RESET keep working (point_tid_columns lists the heap addresses of the rows of a column)", Some(c""), 0, 0),
    r_str(c"count_columns", c"Format 1 only (deprecated in 6.0; automatic in Format 2.0): the text columns whose dictionary of 1,024 strings or more every segment written from now on stores with the rows of each string in byte order (the columns whose dictionary is read in place do so unless this is off, the ones named here also get that order), so that count(*) of a prefix (LIKE 'abc%'), a range or an equality of the column over segments with no dead row reads two positions of the dictionary and no row; 0.1 to 1 byte for each distinct string, the segments are column format minor 24, which only 3.5 and later read (default empty: automatic; off: none)", Some(c""), 18, 0),
    r_str(c"point_tid_columns", c"Format 1 only (deprecated in 6.0; automatic in Format 2.0): the plain integer, text and uuid columns whose point directory lists the heap addresses of the rows, not their numbers in the segment (an equality or a short IN list of the access method then returns the rows' addresses from the directory without reading a unit, and the heap checks them; a unit with a dead row is read instead); the segments are column format minor 33 or more (37 from 3.7), which only 3.7 and later read, and the lists take 1 to 5 bytes per row (default none)", Some(c""), 19, 0),
    r_str(c"track_changes", c"the column that identifies a row (off, auto = the primary key when the index holds it, else off with a NOTICE, or a column with a unique index of its own, NOT NULL): the index records the entries of the row versions that stopped being live (an UPDATE, a key change, a DELETE) in a tombstone log, so that a read of rows changed and not yet vacuumed can leave the heap out. It installs two internal statement triggers on the table (AFTER UPDATE and AFTER DELETE), dropped with the index, and writes a baseline of the dead versions in a pass over the heap (column format minor 43, which only 4.0 and later read); it adds the column to point_tid_columns", Some(c"auto"), 20, 0),
    r_str(c"connect", c"connects this index to the sift_col index of the table it joins: 'fk -> [schema.]parent(key)' names the column of this index that holds the parent key, the parent table (in the schema of this index's table when not qualified) and its key column; the parent columns that queries read come from the parent's own index. The parent index (the one that tracks the key) keeps a journal of the keys its updates and deletes end, and this index depends on it, so DROP INDEX of the parent index needs CASCADE (column format minor 44, which only 4.3 and later read); the key is an int2, int4 or int8 column (default none)", Some(c""), 22, 0),
    r_str(c"list_lookup", c"Format 2.0: derive list keys through journaled relations", None, 26, 1),
    r_str(c"scope", c"Declares that the rows of this index are also cut by a key they reach through a table of (member, scope) pairs: 'key_name: fk -> [schema.]relation(member, scope_key) [cols(..)] [max_multiplicity(n)]' names the derived key, the column of this index that holds the member key, the relation (in the schema of this index's table when not qualified) and its two integer columns, which a btree covers (unique, or not: a pair may then be several rows); several scopes are separated by ';' (4 at most). The index depends on that btree, so DROP INDEX of it needs CASCADE; 'off' or RESET removes the declaration (column format minor 45, which only 5.0 and later read; default none)", Some(c""), 23, 0),
    r_str(c"projection", c"Comma-separated recipe names written by sift.projection_index as registry metadata. sift.projection_status checks coverage against the current definitions (default none)", Some(c""), 24, 0),
    r_str(c"return_columns", c"Format 1 only (deprecated in 6.0; automatic in Format 2.0): the text, varchar and uuid columns an index-only scan returns from the index (their strings are read from the dictionary of the segment; default none: a query that needs one reads the heap)", Some(c""), 9, 0),
    r_int(c"superunit", c"Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): Units per superunit summary: the sums and the cube of every group of this many consecutive units of a segment are stored once more, merged, and answer a query that no predicate cuts through from one read; the segments written from now on are column format minor 12 (0: none, else 2 to 256; default 16)", SIFT_SUPER_DEFAULT_FAN, 0, SIFT_SUPER_MAX_FAN),
    r_str(c"rollup", c"Deprecated alias of rollup_leaves, which wins when both are set", Some(c""), 4, 0),
    r_str(c"rollup_leaves", c"Format 1 only (deprecated in 6.0; replaced by preagg in Format 2.0): the leaves of array elements and map values that the rollup of every unit groups by: 'leaf, leaf, ...', 'auto' (default) or off", Some(c""), 6, 0),
];
