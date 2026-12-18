//! tabula-core: tabula's note model and sealed SQLite store, pure Rust with no UI dependency.

pub mod blocks;
pub mod export;
pub mod file_mode;
pub mod ipc;
pub mod note;
pub mod pdf;
mod seal;
pub mod store;

pub use blocks::{
    Block, Heading, ends_in_open_fence, fence_closer, fence_opener, heading, headings,
    merge_blocks, split_blocks,
};
pub use note::{derive_title, frontmatter_tags, relative_date, short_date, snippet, split_source};
pub use store::{
    ASSET_URI_PREFIX, Asset, Error as StoreError, ListedNote, NoteId, SearchHit, Store, asset_id,
};
