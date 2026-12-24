//! brenTV: live channels, movies and series from IPTV providers.

pub mod address;
pub mod alike;
pub mod app;
pub mod catalog;
#[cfg(target_os = "ios")]
mod convert;
#[cfg(not(target_os = "ios"))]
mod curl;
pub mod guide;
pub mod gzip;
mod hls;
#[cfg(target_os = "ios")]
mod ios;
pub mod jobs;
pub mod kind;
pub mod media;
pub mod mpv;
pub mod net;
mod old;
pub mod refresh;
#[cfg(any(target_os = "ios", test))]
pub mod relay;
mod save;
mod sqlite;
pub mod state;
pub mod store;
pub mod sync;
pub mod ui;
pub mod util;
