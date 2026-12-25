#![forbid(unsafe_code)]

//! Column format minor constants (`3..=55`), column limits, and metapage flags
//! (`src/col/api/format.h`, `src/col/api/meta.h`).

/// Oldest column format minor readable by this build (`3.1`).
pub const SIFT_COL_FORMAT_MIN_READ: u8 = 3;
/// Default column format minor written when no higher feature is enabled.
pub const SIFT_COL_FORMAT_MINOR_DEFAULT: u8 = 15;

pub const SIFT_COL_FORMAT_TAGS: u8 = 4;
pub const SIFT_COL_FORMAT_VERS: u8 = 4;
pub const SIFT_COL_FORMAT_WIDE: u8 = 5;
pub const SIFT_COL_FORMAT_KINDS: u8 = 6;
pub const SIFT_COL_FORMAT_MINMAX: u8 = 7;
pub const SIFT_COL_FORMAT_CALENDAR: u8 = 8;
pub const SIFT_COL_FORMAT_ROWS: u8 = 9;
pub const SIFT_COL_FORMAT_SETS: u8 = 10;
pub const SIFT_COL_FORMAT_WIDE_ROWS: u8 = 11;
pub const SIFT_COL_FORMAT_SUPER: u8 = 12;
pub const SIFT_COL_FORMAT_RUNS: u8 = 13;
pub const SIFT_COL_FORMAT_DICTIDX: u8 = 14;
pub const SIFT_COL_FORMAT_PRESENCE: u8 = 15;
pub const SIFT_COL_FORMAT_POINTTID: u8 = 16;
pub const SIFT_COL_FORMAT_KEYED: u8 = 17;
pub const SIFT_COL_FORMAT_HEADS: u8 = 18;
pub const SIFT_COL_FORMAT_EXCEPT: u8 = 19;
pub const SIFT_COL_FORMAT_HLL: u8 = 20;
pub const SIFT_COL_FORMAT_GORDER: u8 = 21;
pub const SIFT_COL_FORMAT_KTAB: u8 = 22;
pub const SIFT_COL_FORMAT_RUNL: u8 = 23;
pub const SIFT_COL_FORMAT_COUNT: u8 = 24;
pub const SIFT_COL_FORMAT_HASH: u8 = 25;
pub const SIFT_COL_FORMAT_CONTAIN: u8 = 26;
pub const SIFT_COL_FORMAT_TSIG: u8 = 29;
pub const SIFT_COL_FORMAT_FINEORD: u8 = 30;
pub const SIFT_COL_FORMAT_GROUPORD: u8 = 31;
pub const SIFT_COL_FORMAT_TEXTORD: u8 = 32;
pub const SIFT_COL_FORMAT_EXACTSLOT: u8 = 33;
pub const SIFT_COL_FORMAT_TABFIRST: u8 = 34;
pub const SIFT_COL_FORMAT_PACKED: u8 = 35;
pub const SIFT_COL_FORMAT_MEASLEN: u8 = 36;
pub const SIFT_COL_FORMAT_ROOT: u8 = 37;
pub const SIFT_COL_FORMAT_ADDRPACK: u8 = 38;
pub const SIFT_COL_FORMAT_DICTPACK: u8 = 39;
pub const SIFT_COL_FORMAT_ENDORD: u8 = 40;
pub const SIFT_COL_FORMAT_ORDLAYOUT: u8 = 41;
pub const SIFT_COL_FORMAT_TEXTPERM: u8 = 42;
pub const SIFT_COL_FORMAT_ROWKEY: u8 = 43;
pub const SIFT_COL_FORMAT_V43: u8 = 44;
pub const SIFT_COL_FORMAT_KEYJOURNAL: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_CONN: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_REFBUF: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_SEEKORD: u8 = SIFT_COL_FORMAT_V43;
pub const SIFT_COL_FORMAT_SCOPE: u8 = 45;
pub const SIFT_COL_FORMAT_VSTORE: u8 = 46;
pub const SIFT_COL_FORMAT_TWOHOP: u8 = 49;
pub const SIFT_COL_FORMAT_SCOPEKEY: u8 = 50;
pub const SIFT_COL_FORMAT_KEYGROUPS: u8 = 51;
pub const SIFT_COL_FORMAT_M1: u8 = 52;
pub const SIFT_COL_FORMAT_TOMBDV: u8 = SIFT_COL_FORMAT_M1;
pub const SIFT_COL_FORMAT_WBUFKEY: u8 = 55;
/// Newest column format minor readable by this build.
pub const SIFT_COL_FORMAT_MAX_READ: u8 = SIFT_COL_FORMAT_WBUFKEY;

/// Metapage flags identifying relation flavors (`SiftMetaPageData.flags`).
pub const SIFT_COL_META_FLAG: u32 = 0x0001_0000;
pub const SIFT_TBL_META_FLAG: u32 = 0x0002_0000;
pub const SIFT_KEYSTORE_META_FLAG: u32 = 0x0004_0000;

/// Maximum leaves in a Format 1 `sift_col` index.
pub const SIFT_COL_MAX_COLS: usize = 128;
/// Maximum leaves in a Format 2 `sift_col` index (10-bit column IDs in granules).
pub const SIFT_F2_MAX_COLS: usize = 1024;
/// Maximum columns in a Format 2 `sift_table` (`MaxHeapAttributeNumber`).
pub const SIFT_TBL_F2_MAX_COLS: usize = 1600;

/// Maximum string value bytes (PostgreSQL 1 GiB varlena ceiling).
pub const SIFT_COL_MAX_VALUE: usize = 0x3FFF_FFFF;
/// Maximum bytes of strings of one leaf in one unit before overflow.
pub const SIFT_COL_UNIT_MAX_BYTES: usize = SIFT_COL_MAX_VALUE;
/// Maximum byte length of a segment dictionary entry.
pub const SIFT_COL_DICT_MAX_ENTRY: usize = 255;
/// Maximum byte size of a single segment dictionary (64 MiB).
pub const SIFT_COL_DICT_MAX_BYTES: usize = 64 << 20;
/// Superblock page count (`1 << 8`).
pub const SIFT_SB_PAGES: usize = 256;
/// `MaxHeapTuplesPerPage` for 8 KiB blocks.
pub const SIFT_MAX_HEAP_TUPLES_PER_PAGE: usize = 291;
/// Maximum rows in a single Format 1 column unit (`256 * 291`).
pub const SIFT_COL_UNIT_MAX_ROWS: usize = SIFT_SB_PAGES * SIFT_MAX_HEAP_TUPLES_PER_PAGE;

/// Numeric precision/scale held in a single `INT` leaf (`<= 18`).
pub const SIFT_COL_MAX_SCALE: u8 = 18;
/// Maximum consecutive lanes of a wide leaf (`interval` / `arrlen` / `shape`).
pub const SIFT_COL_MAX_LANES: u8 = 3;
/// Maximum connections per index (`SIFT_CONN_MAX_CONNECTIONS`).
pub const SIFT_CONN_MAX_CONNECTIONS: usize = 8;
/// Maximum scopes per index (`SIFT_SCOPE_MAX`).
pub const SIFT_SCOPE_MAX: usize = 4;
/// Maximum journals a scope depends on (`SIFT_SCOPE_JOURNALS`).
pub const SIFT_SCOPE_JOURNALS: usize = 3;
/// Number of sampled units for planner zone estimation (`SIFT_COL_ZONE_SAMPLE`).
pub const SIFT_COL_ZONE_SAMPLE: usize = 2048;
/// Maximum keys in a write-buffer or point-directory `IN` lookup (`SIFT_CWBUF_LOOKUP_MAX`).
pub const SIFT_CWBUF_LOOKUP_MAX: usize = 65_536;

/// Bit `leaf` (or bit 31 for `leaf >= 31`) in `wbuf_ovf` / `wbuf_jnull` masks.
#[inline]
pub const fn col_ovf_bit(leaf: usize) -> u32 {
    let shift = if leaf < 31 { leaf } else { 31 };
    1u32 << shift
}

/// Returns true iff `minor` is within the supported Format 1 read window `3..=55`.
#[inline]
pub const fn col_format_supported(minor: u8) -> bool {
    minor >= SIFT_COL_FORMAT_MIN_READ && minor <= SIFT_COL_FORMAT_MAX_READ
}

/// Returns the minimum required Format 1 column minor given active feature flags.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FormatFeatureFlags {
    pub has_tags_or_vers: bool,
    pub has_wide: bool,
    pub has_complete_kinds: bool,
    pub has_minmax: bool,
    pub has_calendar: bool,
    pub has_row_rollup: bool,
    pub has_sets: bool,
    pub has_superunit: bool,
    pub has_runs: bool,
    pub has_dict_blocks: bool,
    pub has_presence: bool,
    pub has_point_tid: bool,
    pub has_key_cut: bool,
    pub has_heads: bool,
    pub has_except: bool,
    pub has_hll: bool,
    pub has_gorder: bool,
    pub has_ktab: bool,
    pub has_runlist: bool,
    pub has_dict_count: bool,
    pub has_dict_hash: bool,
    pub has_contain: bool,
    pub has_tsig: bool,
    pub has_fine_gorder: bool,
    pub has_group_gorder: bool,
    pub has_text_gorder: bool,
    pub has_exact_slot: bool,
    pub has_tabfirst: bool,
    pub has_packed_point: bool,
    pub has_measlen: bool,
    pub has_point_root: bool,
    pub has_addrpack: bool,
    pub has_dictpack: bool,
    pub has_endord: bool,
    pub has_compact_gorder: bool,
    pub has_textperm: bool,
    pub has_rowkey: bool,
    pub has_v43: bool,
    pub has_scope: bool,
    pub has_vstore: bool,
    pub has_twohop: bool,
    pub has_scopekey: bool,
    pub has_keygroups: bool,
    pub has_tombdv: bool,
    pub has_wbufkey: bool,
}

impl FormatFeatureFlags {
    /// Computes the exact minimum Format 1 column minor needed to persist these features.
    pub const fn required_minor(&self) -> u8 {
        let mut m = SIFT_COL_FORMAT_MIN_READ;
        macro_rules! bump {
            ($cond:expr, $ver:expr) => {
                if $cond && m < $ver {
                    m = $ver;
                }
            };
        }
        bump!(self.has_tags_or_vers, SIFT_COL_FORMAT_TAGS);
        bump!(self.has_wide, SIFT_COL_FORMAT_WIDE);
        bump!(self.has_complete_kinds, SIFT_COL_FORMAT_KINDS);
        bump!(self.has_minmax, SIFT_COL_FORMAT_MINMAX);
        bump!(self.has_calendar, SIFT_COL_FORMAT_CALENDAR);
        bump!(self.has_row_rollup, SIFT_COL_FORMAT_ROWS);
        bump!(self.has_sets, SIFT_COL_FORMAT_SETS);
        bump!(self.has_superunit, SIFT_COL_FORMAT_SUPER);
        bump!(self.has_runs, SIFT_COL_FORMAT_RUNS);
        bump!(self.has_dict_blocks, SIFT_COL_FORMAT_DICTIDX);
        bump!(self.has_presence, SIFT_COL_FORMAT_PRESENCE);
        bump!(self.has_point_tid, SIFT_COL_FORMAT_POINTTID);
        bump!(self.has_key_cut, SIFT_COL_FORMAT_KEYED);
        bump!(self.has_heads, SIFT_COL_FORMAT_HEADS);
        bump!(self.has_except, SIFT_COL_FORMAT_EXCEPT);
        bump!(self.has_hll, SIFT_COL_FORMAT_HLL);
        bump!(self.has_gorder, SIFT_COL_FORMAT_GORDER);
        bump!(self.has_ktab, SIFT_COL_FORMAT_KTAB);
        bump!(self.has_runlist, SIFT_COL_FORMAT_RUNL);
        bump!(self.has_dict_count, SIFT_COL_FORMAT_COUNT);
        bump!(self.has_dict_hash, SIFT_COL_FORMAT_HASH);
        bump!(self.has_contain, SIFT_COL_FORMAT_CONTAIN);
        bump!(self.has_tsig, SIFT_COL_FORMAT_TSIG);
        bump!(self.has_fine_gorder, SIFT_COL_FORMAT_FINEORD);
        bump!(self.has_group_gorder, SIFT_COL_FORMAT_GROUPORD);
        bump!(self.has_text_gorder, SIFT_COL_FORMAT_TEXTORD);
        bump!(self.has_exact_slot, SIFT_COL_FORMAT_EXACTSLOT);
        bump!(self.has_tabfirst, SIFT_COL_FORMAT_TABFIRST);
        bump!(self.has_packed_point, SIFT_COL_FORMAT_PACKED);
        bump!(self.has_measlen, SIFT_COL_FORMAT_MEASLEN);
        bump!(self.has_point_root, SIFT_COL_FORMAT_ROOT);
        bump!(self.has_addrpack, SIFT_COL_FORMAT_ADDRPACK);
        bump!(self.has_dictpack, SIFT_COL_FORMAT_DICTPACK);
        bump!(self.has_endord, SIFT_COL_FORMAT_ENDORD);
        bump!(self.has_compact_gorder, SIFT_COL_FORMAT_ORDLAYOUT);
        bump!(self.has_textperm, SIFT_COL_FORMAT_TEXTPERM);
        bump!(self.has_rowkey, SIFT_COL_FORMAT_ROWKEY);
        bump!(self.has_v43, SIFT_COL_FORMAT_V43);
        bump!(self.has_scope, SIFT_COL_FORMAT_SCOPE);
        bump!(self.has_vstore, SIFT_COL_FORMAT_VSTORE);
        bump!(self.has_twohop, SIFT_COL_FORMAT_TWOHOP);
        bump!(self.has_scopekey, SIFT_COL_FORMAT_SCOPEKEY);
        bump!(self.has_keygroups, SIFT_COL_FORMAT_KEYGROUPS);
        bump!(self.has_tombdv, SIFT_COL_FORMAT_TOMBDV);
        bump!(self.has_wbufkey, SIFT_COL_FORMAT_WBUFKEY);
        m
    }
}
