#![forbid(unsafe_code)]

//! Format-neutral parent-child connection & journal protocol (`src/col/api/journal.h`).

use sift_host::SiftError;

use crate::format::SIFT_CONN_MAX_CONNECTIONS;
use crate::ident::ident_take;
use crate::schema::ConnStamp;

/// Why a parent journal cannot vouch for a derived stamp (`SiftConnWhy`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ConnWhy {
    #[default]
    Ok = 0,
    NoJournal = 1,
    NotComplete = 2,
    Lineage = 3,
    Trimmed = 4,
    Snapshot = 5,
    Older = 6,
    Aged = 7,
    Overflow = 8,
}

impl ConnWhy {
    /// Short diagnostic name matching `sift_conn_why_name`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NoJournal => "no_journal",
            Self::NotComplete => "not_complete",
            Self::Lineage => "lineage",
            Self::Trimmed => "trimmed",
            Self::Snapshot => "snapshot",
            Self::Older => "older",
            Self::Aged => "aged",
            Self::Overflow => "overflow",
        }
    }

    #[inline]
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Changed key set `changed(S, X)` returned by a journal (`SiftConnKeys`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnKeys {
    /// Sorted unique key values.
    pub keys: Vec<i64>,
    /// `kept[i]`: every record for `keys[i]` was a same-key update.
    pub kept: Vec<bool>,
    /// `added[i]`: latest record for `keys[i]` was a `KEYADD`.
    pub added: Vec<bool>,
    /// Count of same-key update records omitted by `moved()`.
    pub nkept: u64,
}

impl ConnKeys {
    /// Sorts and deduplicates `keys` in place (`sift_conn_keys_sort_unique`).
    pub fn sort_unique(keys: &mut Vec<i64>) -> usize {
        keys.sort_unstable();
        keys.dedup();
        keys.len()
    }

    /// Binary-searches `key` in the sorted `keys` vector (`sift_conn_has`).
    #[inline]
    pub fn has(&self, key: i64) -> bool {
        self.keys.binary_search(&key).is_ok()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// One parsed `connect` declaration (`fk -> [schema.]parent(key)`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnSpec {
    pub fk: String,
    pub parent_schema: Option<String>,
    pub parent_table: String,
    pub parent_key: String,
}

impl ConnSpec {
    /// Canonical option text (`sift_conn_text`).
    pub fn to_option_text(&self) -> String {
        match &self.parent_schema {
            Some(sc) => format!(
                "{} -> {sc}.{}({})",
                self.fk, self.parent_table, self.parent_key
            ),
            None => format!("{} -> {}({})", self.fk, self.parent_table, self.parent_key),
        }
    }
}

/// All connections declared on one child index (`SiftConnSpecs`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnSpecs {
    pub automatic: bool,
    pub specs: Vec<ConnSpec>,
}

/// Parses `WITH (connect = 'fk -> [schema.]parent(key); ...')` (`sift_conn_parse`).
pub fn parse_connect_option(text: &str) -> Result<ConnSpecs, SiftError> {
    let trimmed = text.trim();
    let (automatic, body) = if let Some(after) = trimmed.strip_prefix("auto:") {
        (true, after.trim())
    } else if trimmed.eq_ignore_ascii_case("auto") {
        return Ok(ConnSpecs {
            automatic: true,
            specs: Vec::new(),
        });
    } else {
        (false, trimmed)
    };
    let limit_msg = format!("at most {SIFT_CONN_MAX_CONNECTIONS} connections are allowed");
    let specs = crate::ident::parse_semicolon_list(
        body,
        Some((SIFT_CONN_MAX_CONNECTIONS, &limit_msg)),
        |entry| {
            let (fk, parent_schema, parent_table, after_tbl) =
                crate::ident::parse_fk_target(entry, || {
                    format!("invalid connect entry \"{entry}\": expected '->'")
                })?;
            let after_open = after_tbl.trim_start().strip_prefix('(').ok_or_else(|| {
                SiftError::InvalidParam {
                    msg: format!("invalid connect entry \"{entry}\": missing '(parent_key)'"),
                }
            })?;
            let (parent_key, after_key) = ident_take(after_open, ")")?;
            let trailing = after_key
                .trim_start()
                .strip_prefix(')')
                .ok_or_else(|| SiftError::InvalidParam {
                    msg: format!("invalid connect entry \"{entry}\": missing ')'"),
                })?
                .trim();
            if !trailing.is_empty()
                || fk.is_empty()
                || parent_table.is_empty()
                || parent_key.is_empty()
            {
                return Err(SiftError::InvalidParam {
                    msg: format!("malformed connect entry \"{entry}\""),
                });
            }
            Ok(ConnSpec {
                fk,
                parent_schema,
                parent_table,
                parent_key,
            })
        },
    )?;
    Ok(ConnSpecs { automatic, specs })
}

/// Comparable journal generation word (`SiftConnGen`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnGen {
    pub lineage: u64,
    pub records: u64,
    pub trim: u32,
}

/// 14-bit scope tag filter (`SiftConnTags`, `SIFT_TOMB_TAG_MAX = 0x3FFF`).
pub const CONN_TAG_MAX: u16 = 0x3FFF;
pub const CONN_PAGE_TAG_WORDS: usize = 4;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnTags {
    pub attno: i16,
    pub all: bool,
    pub saw_untagged: bool,
    pub nkeys: u32,
    pub page_tags: [u64; CONN_PAGE_TAG_WORDS],
    pub tag_bits: Vec<u8>,
}

impl ConnTags {
    pub fn new(attno: i16) -> Self {
        Self {
            attno,
            all: false,
            saw_untagged: false,
            nkeys: 0,
            page_tags: [0u64; CONN_PAGE_TAG_WORDS],
            tag_bits: vec![0u8; (CONN_TAG_MAX as usize + 8) / 8],
        }
    }

    /// Maps a 64-bit scope key to a 14-bit tag in `1..=CONN_TAG_MAX`.
    #[inline]
    pub const fn tag_of(key: i64) -> u16 {
        let mut h = (key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 30;
        let t = (h as u16) & CONN_TAG_MAX;
        if t == 0 { 1 } else { t }
    }

    pub fn add_key(&mut self, key: i64) {
        let tag = Self::tag_of(key);
        let b = (tag & 255) as usize;
        self.page_tags[b >> 6] |= 1u64 << (b & 63);
        self.tag_bits[(tag / 8) as usize] |= 1u8 << (tag % 8);
        self.nkeys += 1;
    }

    #[inline]
    pub fn matches_tag(&self, tag: u16) -> bool {
        if self.all || tag == 0 {
            return true;
        }
        let idx = (tag / 8) as usize;
        idx < self.tag_bits.len() && ((self.tag_bits[idx] >> (tag % 8)) & 1) != 0
    }
}

/// Snapshot view passed to neutral journal operations.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct JournalSnapshot {
    pub xmin: u32,
    pub xmax: u32,
    pub cur_xid: Option<u32>,
    pub cur_cid: u32,
    pub mvcc: bool,
    pub serializable: bool,
}

/// Format-neutral parent-child journal operations (`ColJournalOps`).
pub trait ColJournalOps {
    fn current_gen(&self) -> Option<ConnGen>;
    fn insert_horizon(&self) -> u32;
    fn vouches(&self, stamp: ConnStamp, snap: JournalSnapshot) -> ConnWhy;
    fn take_stamp(&self, snap: JournalSnapshot) -> Result<(ConnStamp, ConnGen), ConnWhy>;
    fn changed(
        &self,
        stamp: ConnStamp,
        snap: JournalSnapshot,
        cap: usize,
        include_adds: bool,
        tags: Option<&mut ConnTags>,
    ) -> Result<ConnKeys, ConnWhy>;
    fn moved(
        &self,
        stamp: ConnStamp,
        snap: JournalSnapshot,
        cap: usize,
    ) -> Result<ConnKeys, ConnWhy>;
}
