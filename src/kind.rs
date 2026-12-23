//! What a source can hold.
pub const LIVE: u8 = 0;
pub const MOVIE: u8 = 1;
pub const SERIES: u8 = 2;

/// As they are called in addresses of streams.
pub const PATHS: [&str; 3] = ["live", "movie", "series"];
pub const NAMES: [&str; 3] = ["Live channels", "Movies", "Series"];
