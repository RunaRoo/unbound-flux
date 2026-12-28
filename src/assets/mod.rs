//! Rust-owned Starbound asset system.
//!
//! W1 implements directory and `SBAsset6` packed sources, Vanilla-compatible
//! source ordering, JSON patching, lookup, scanning, digesting, and immutable
//! JSON caching. The server now includes a narrow Vanilla-compatible PNG / frame metadata decoder for Object and Plant occupancy scans; general rendering/audio decoding remains client-side.

pub mod database;
pub mod datastream;
pub mod json;
pub mod image_metadata;
pub mod path;
pub mod source;
pub mod star_json;
pub(crate) mod vanilla_map;

#[allow(unused_imports)]
pub use path::AssetReference;
#[allow(unused_imports)]
pub use database::{AssetDatabase, AssetDatabaseOptions, AssetSourceSummary};
#[allow(unused_imports)]
pub use source::{
    pack_directory, unpack_file, AssetPackerConfig, AssetSource, AssetSourceRef,
    DirectoryAssetSource, PackedAssetSource, PackedAssetSummary,
};
