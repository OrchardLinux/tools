//! Instruction patches for decoded iBoot images: the ARM64 [`anchor`]
//! patches, the A11's [`reset_check`] and the A7's [`manifest_lock`].
pub mod anchor;
pub mod manifest_lock;
pub mod reset_check;
