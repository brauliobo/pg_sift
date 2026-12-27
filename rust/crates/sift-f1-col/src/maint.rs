/// One preserved unit run in the `dvfold` switch contract (`SiftDvMove` in `col/f1/wbuf.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DvMove {
    pub gen_old: u64,
    pub unit_old: u32,
    pub nunits: u32,
    pub gen_new: u64,
    pub unit_new: u32,
}
