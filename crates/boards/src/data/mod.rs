//! Data from outside the device: firmware archives, board data, keys and
//! loaders.
pub mod apfs;
pub mod archive;
pub mod board_data;
pub mod disk_image;
pub mod encrypted_image;
pub mod firmware;
pub(crate) mod firmware_keys;
pub mod hfs;
pub mod loaders;
pub mod newest;
pub mod samsung;
pub mod samsung_member;
pub mod stored_deflate;
