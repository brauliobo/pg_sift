#![forbid(unsafe_code)]

//! Format-neutral parent-child connection & journal protocol (`src/col/api/journal.h`).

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

/// One parsed `connect` declaration (`fk -> [schema.]parent(key)`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnSpec {
    pub fk: String,
    pub parent_schema: Option<String>,
    pub parent_table: String,
    pub parent_key: String,
}

impl ConnSpec {}

/// All connections declared on one child index (`SiftConnSpecs`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConnSpecs {
    pub automatic: bool,
    pub specs: Vec<ConnSpec>,
}
