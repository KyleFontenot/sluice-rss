//! # Discover
//!
//! A daily "newspaper" of posts from sources the user does **not** follow,
//! which tests what they find interesting, learns it, and recommends
//! channels to follow. This crate is the pure part (no I/O, no clock):
//!
//! - [`catalog`]: the curated sources the candidate pool starts from.
//! - [`features`]: what a post is about (interests, keywords, source, type).
//! - [`model`]: signals (reactions) to a decaying, explainable profile.
//! - [`edition`]: picking an edition, explore/exploit with Thompson
//!   sampling over interests, with diversity limits and reasons.
//! - [`recommend`]: follow prompts and suggested channels.
//! - [`adaptive`]: the opt-in nudge of a Feed's channel weights.
//!
//! Storage lives in `sluice-store` (`discover_*` tables), fetching the
//! pool in `sluice-sources`, and the HTTP API in `sluice-api`.

pub mod adaptive;
pub mod catalog;
pub mod edition;
pub mod features;
pub mod model;
pub mod recommend;
pub mod rng;

pub use edition::{Candidate, Mode, Options, Pick, Reason, compose, explore_share};
pub use features::{Features, Idf};
pub use model::{EditAction, Profile, Signal, SignalKind, signal_value};
