//! Everything the SellerClaw desktop program does, without its window.
//!
//! The window (`src-tauri`) draws [`view::View`] and sends [`view::Action`]s; [`flow`] decides what
//! happens. The rest does it behind traits: [`engine`] gives a place where Linux containers run,
//! [`docker_api`] talks to it, [`agent`] is our container ([`container`]), [`cloud`] the owner's
//! account ([`cloud_http`]), [`system`] the computer ([`computer`]). [`real`] puts them together.

pub mod agent;
pub mod cloud;
pub mod cloud_http;
pub mod computer;
pub mod config;
pub mod container;
pub mod docker_api;
pub mod engine;
pub mod flow;
pub mod host;
pub mod real;
pub mod report;
pub mod saved;
pub mod system;
pub mod view;
