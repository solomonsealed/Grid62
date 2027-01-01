//! Grid62 reads and updates metric raster windows in an Icechunk repository.
//!
//! Start with [`World::create`] on an empty repository, create a layer, and
//! address cells with [`Window::around`] or explicit row and column indexes.
//! Use [`World::update`] for atomic edits and [`World::read_at`] for repeatable reads.
//!
//! The documentation on docs.rs includes the optional `geotiff` feature.
//! Enable it to read a raster in memory with `GeoTiff` or stream tiles and
//! strips into a layer with `GeoTiffReader` and `World::write_geotiff`.
//!
//! The default `icechunk-2-6` feature keeps Icechunk at 2.6. Turn it off to use
//! another 2.x release, from 2.5 on, that your application depends on.
//!
//! # Example
//!
//! ```
#![doc = include_str!("../examples/seattle.rs")]
//! ```

// The opt-in workload lives in the unit test binary. Production builds
// expand each counter to an empty statement.
macro_rules! count {
    ($field:ident) => {
        #[cfg(test)]
        crate::measure::record(|counts| counts.$field += 1);
    };
}

#[cfg(test)]
mod measure;

mod mosaic;

mod chunks;
mod commit;
mod data_type;
mod diff;
mod grid;
mod index;
mod lines;
mod metadata;
mod overview;
mod pyramid;
mod task;
mod view;
mod world;
mod write_from;
mod xyz;

pub use data_type::DataType;
pub use diff::CellChange;
pub use grid::{ChunkPart, GridError, Level, Projector, Window, Zone};
pub use icechunk::{self, format::SnapshotId};
pub use metadata::LayerInfo;
pub use mosaic::{Centres, MosaicGrid, MosaicPlan};
pub use overview::Reduction;
pub use pyramid::{Overview, OverviewStatus};
pub use view::View;
pub use world::{Patch, World};
pub use write_from::Import;
pub use xyz::XyzTile;

#[cfg(feature = "geotiff")]
mod geotiff;
#[cfg(feature = "geotiff")]
pub use geotiff::{GeoTiff, GeoTiffError, GeoTiffInfo, GeoTiffReader, NoDataPolicy};

use thiserror::Error;

/// Errors returned by Grid62 storage operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// A GeoTIFF source could not be sampled.
    #[cfg(feature = "geotiff")]
    #[error(transparent)]
    GeoTiff(#[from] GeoTiffError),
    /// The current branch already contains data.
    #[error("Grid62 requires an empty branch for initialization")]
    NotEmpty,
    /// A Zarr document or decoded chunk does not match the expected layout.
    #[error("incompatible Grid62 data at {0}")]
    Incompatible(String),
    /// A layer name would be ambiguous or unsafe as a Zarr path component.
    #[error("invalid layer name {0:?}")]
    InvalidName(String),
    /// The requested layer already exists.
    #[error("layer {0:?} already exists")]
    AlreadyExists(String),
    /// The layer has not been created at this snapshot.
    #[error("unknown layer {0:?}")]
    NoLayer(String),
    /// A window's cell size differs from the layer's native resolution.
    #[error("layer {0:?} has no level {1}")]
    NoLevel(String, Level),
    /// A [`MosaicPlan`] was built for another cell size than the requested overview.
    #[error("the plan is for {plan} cells, not {level}")]
    PlanLevel {
        /// Cell size of the plan.
        plan: Level,
        /// Requested cell size.
        level: Level,
    },
    /// An XYZ tile lies outside the zoom range or beyond the Mercator latitude limit.
    #[error(
        "expected XYZ zoom 0..={} and row 0..2^zoom, got zoom {zoom}, row {row}",
        XyzTile::MAX_ZOOM
    )]
    InvalidTile {
        /// Requested zoom.
        zoom: u8,
        /// Requested row, counting south from the northern edge.
        row: i64,
    },
    /// An integer layer cannot represent this value or reserves its code for fill.
    #[error("{value} is outside the valid whole numbers for {data_type:?}")]
    InvalidValue {
        /// Storage type of the layer.
        data_type: DataType,
        /// First invalid value in the patch.
        value: f32,
    },
    /// The supplied slice does not cover exactly the requested cells.
    #[error("expected {expected} cells, got {actual}")]
    Shape {
        /// Number of cells in the window.
        expected: usize,
        /// Number of values in the slice.
        actual: usize,
    },
    /// The window exceeds the size limit for a single operation.
    #[error("window too large, split it into smaller windows")]
    TooLarge,
    /// There is no coarser level on the grid.
    #[error("{0} is the coarsest level")]
    NoOverview(Level),
    /// A reduction would require values outside the supplied window.
    #[error("the window edges must align to {0} cells")]
    Unaligned(Level),
    /// Icechunk could not open a session or resolve a snapshot.
    #[error(transparent)]
    Repository(#[from] icechunk::repository::RepositoryError),
    /// Icechunk could not finish a transaction.
    #[error(transparent)]
    Session(#[from] icechunk::session::SessionError),
    /// Icechunk could not access a Zarr key.
    #[error(transparent)]
    Store(#[from] icechunk::store::StoreError),
    /// A Zarr metadata document could not be decoded.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// A chunk could not be encoded or decoded.
    #[error("chunk codec error: {0}")]
    Codec(#[from] std::io::Error),
    /// The folder of a local repository could not be locked for a save.
    #[error("cannot lock grid62.lock in the repository: {0}")]
    Lock(std::io::Error),
    /// The grid address is invalid.
    #[error(transparent)]
    Grid(#[from] GridError),
}

impl Error {
    /// Whether another program saved a change that this one cannot be combined with.
    ///
    /// Nothing was saved. Read the current values and repeat the edit.
    ///
    /// Methods such as [`World::update`] already repeat their edit, so this
    /// concerns imports and [`World::commit`].
    pub fn is_conflict(&self) -> bool {
        use icechunk::session::SessionErrorKind::{Conflict, RebaseFailed};
        matches!(self, Self::Session(e) if matches!(e.kind, Conflict { .. } | RebaseFailed { .. }))
    }
}

type Result<T> = std::result::Result<T, Error>;

// Compile the programs in the README with the documentation tests.
#[cfg(all(doctest, feature = "geotiff"))]
#[doc = include_str!("../README.md")]
struct Readme;
