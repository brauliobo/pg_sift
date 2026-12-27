use core::ffi::CStr;

pub const SIFT_TBL_WBUF_MIN_KB: i32 = 2048;

/// All 17 per-table Format 1 options (`SiftTblOptId` in `src/table/f1/ffi.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum F1OptId {
    WriteBufferLimit = 0,
    WideRows = 1,
    InlinePromote = 2,
    AsyncPromote = 3,
    Backpressure = 4,
    HotUpdate = 5,
    BulkGroups = 6,
    DictLookup = 7,
    KeyTable = 8,
    Compression = 9,
    DeadRewritePct = 10,
    AutoDefrag = 11,
    AutoDefragFreePct = 12,
    AutoDefragBudget = 13,
    AutoDefragCoalesce = 14,
    AutoDefragIndexes = 15,
    KeyOrder = 16,
}

pub const OPTION_NAMES: [&CStr; 17] = [
    c"write_buffer_limit",
    c"wide_rows",
    c"inline_promote",
    c"async_promote",
    c"backpressure",
    c"hot_update",
    c"bulk_groups",
    c"dict_lookup",
    c"key_table",
    c"compression",
    c"dead_rewrite_pct",
    c"auto_defrag",
    c"auto_defrag_free_pct",
    c"auto_defrag_budget",
    c"auto_defrag_coalesce",
    c"auto_defrag_indexes",
    c"key_order",
];

pub fn format_int_text(v: i32, unit_kind: i32) -> String {
    match unit_kind {
        1 if v != 0 && v % (1024 * 1024) == 0 => format!("{}GB", v / (1024 * 1024)),
        1 if v != 0 && v % 1024 == 0 => format!("{}MB", v / 1024),
        1 if v != 0 => format!("{v}kB"),
        2 if v != 0 && v % 1024 == 0 => format!("{}GB", v / 1024),
        2 if v != 0 => format!("{v}MB"),
        _ => v.to_string(),
    }
}

pub fn check_int(id: i32, value: i32, min: i32, max: i32) -> Result<(), String> {
    if !(min..=max).contains(&value) {
        return Err(format!("Valid values are between {min} and {max}."));
    }
    if id == F1OptId::Backpressure as i32 && (1..=50).contains(&value) {
        return Err(
            "The value is 0 (off) or a percent above 50, where the directory is already filling."
                .into(),
        );
    }
    Ok(())
}
