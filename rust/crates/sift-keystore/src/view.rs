/// Cache identity of one immutable `SIFT_SEG_VALRUN` run (`RunKey`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct RunKey {
    pub epoch: u64,
    pub generation: u64,
    pub store_oid: u32,
    pub rel_file: u32,
}
