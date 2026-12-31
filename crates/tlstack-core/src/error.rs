use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TlError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Unsupported or unreadable image '{path}': {message}")]
    ImageDecode { path: PathBuf, message: String },

    #[error("Image encode failed for '{path}': {message}")]
    ImageEncode { path: PathBuf, message: String },

    #[error("Dimension mismatch: expected {expected_w}x{expected_h}, got {got_w}x{got_h}")]
    DimensionMismatch {
        expected_w: u32,
        expected_h: u32,
        got_w: u32,
        got_h: u32,
    },

    #[error("Invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("No sky found in the picture: {0}")]
    NoSky(&'static str),

    #[error("Alignment failed: {0}")]
    Alignment(String),

    #[error(
        "Not enough memory: stacking {frames} frames needs about {required_mb} MB, \
         {available_mb} MB is free. Include fewer frames."
    )]
    NotEnoughMemory {
        frames: usize,
        required_mb: u64,
        available_mb: u64,
    },

    #[error(
        "Not enough disk space: processing in parts needs about {required_mb} MB in the output \
         folder, {available_mb} MB is free."
    )]
    NotEnoughDisk { required_mb: u64, available_mb: u64 },

    #[error("Temporary file: {0}. Check the free space of the output drive.")]
    TempFile(#[source] std::io::Error),

    #[error("Processing cancelled by user")]
    Cancelled,

    #[error("FFmpeg error: {0}")]
    Ffmpeg(String),

    #[error("FFmpeg was not found, and the video needs it")]
    FfmpegMissing,

    #[error("RC Astro: {0}")]
    RcAstro(String),

    #[error("This would write over a source photo: {path}. Choose another output folder or file prefix.")]
    WouldReplaceSource { path: PathBuf },
}

pub type Result<T> = std::result::Result<T, TlError>;
