use anyhow::{Context, Result};
use chrono::Local;
use std::{path::PathBuf, str::FromStr};
use tracing_subscriber::prelude::*;

pub fn init_logger() {
    let _ = tracing_log::LogTracer::init();

    let file_layer = get_and_create_log_path()
        .and_then(|path| {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            Ok(options.open(path)?)
        })
        .map(|file| {
            tracing_subscriber::fmt::layer()
                .with_writer(file)
                .with_ansi(false)
        })
        .map_err(|e| {
            eprintln!("Failed to initialize file logger: {:?}", e);
        })
        .ok();

    // Info by default (RUST_LOG overrides): debug/trace output of the HTTP
    // stack prints request URLs, which carry provider credentials.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let registry = tracing_subscriber::registry().with(filter).with(file_layer);

    #[cfg(target_os = "android")]
    {
        if let Ok(android_layer) = tracing_android::layer("brentv-core") {
            let subscriber = registry.with(android_layer);
            let _ = tracing::subscriber::set_global_default(subscriber);
        } else {
            let _ = tracing::subscriber::set_global_default(registry);
        }
    }

    #[cfg(target_os = "ios")]
    {
        let ios_layer = tracing_oslog::OsLogger::new("xyz.brendynmarroquin.brentv", "default");
        let subscriber = registry.with(ios_layer);
        let _ = tracing::subscriber::set_global_default(subscriber);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let stderr_layer = tracing_subscriber::fmt::layer();
        let subscriber = registry.with(stderr_layer);
        let _ = tracing::subscriber::set_global_default(subscriber);
    }
}

fn get_and_create_log_path() -> Result<String> {
    let mut path = PathBuf::from_str(
        crate::utils::TEMP_PATH
            .get()
            .context("temp path is not defined")?,
    )?;
    if !path.exists() {
        std::fs::create_dir_all(&path)?;
    }
    path.push(get_log_name());
    Ok(path.to_string_lossy().to_string())
}

fn get_log_name() -> String {
    let current_time = Local::now();
    let formatted_time = current_time.format("%Y-%m-%d-%H-%M-%S-%f").to_string();
    format!("{formatted_time}.log")
}
