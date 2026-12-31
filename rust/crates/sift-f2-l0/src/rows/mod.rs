//! Rows on their way from the heap to a part: typed columns, their order, and the slab
//! batches which carry them.

pub mod arena;
pub mod batch;
pub mod cell;
pub mod cluster;
pub mod column;
pub mod layout;
pub mod order;
pub mod table;

pub use batch::GranuleReader;
pub use cell::{Cell, CellRow, ColumnSource, RowSource, Value};
pub use cluster::{ClusterGate, ClusterHost, ClusterPolicy, Clustered};
pub use column::{Column, Values};
pub use layout::{Group, Kind, Layout, RowKey, SortKey, pack_key};
pub use table::{Limits, RowHead, Rows};
