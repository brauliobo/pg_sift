/// Writers' view deletion state of a row (`SiftTblDelState`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DelState {
    None,
    Self_,
    InProgress,
    Deleted,
    Updated,
}

/// Summary of row insertion versions in one unit (`SiftColVerSum`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VerSum {
    pub any: bool,
    pub frozen_rows: bool,
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

/// What a snapshot makes of a unit's insertions (`SiftTblVerState`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VerState {
    All,
    None,
    Rows,
}
