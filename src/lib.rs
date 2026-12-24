//! Inspect PDFs, apply declarative image and text overlays from a JSON manifest, render pages
//! with Poppler, and verify the output.
//!
//! ```no_run
//! use std::path::Path;
//!
//! let manifest = document_packet::load_manifest(Path::new("document-packet.json"))?;
//! let predicted = document_packet::check_manifest(&manifest)?;
//! let applied = document_packet::apply_manifest(&manifest)?;
//! assert_eq!(predicted.output_sha256, applied.output_sha256);
//! # Ok::<(), document_packet::Error>(())
//! ```

#![forbid(unsafe_code)]

#[cfg(not(unix))]
compile_error!("document-packet supports only Unix targets (Linux and macOS)");

mod content;
mod error;
mod font;
mod geometry;
mod manifest;
mod packet;
mod pdf;
mod picture;
mod render;
mod sha256;

pub use error::{Error, Result};
pub use manifest::{
    CoordinateSpace, MANIFEST_JSON_SCHEMA, Manifest, Operation, ValidatedManifest, load_manifest,
};
pub use packet::{PacketReport, apply_manifest, check_manifest, verify_manifest};
pub use pdf::{PageGeometry, PageInspection, PdfInspection, inspect_pdf};
pub use render::{Dpi, FilePrefix, RenderOptions, RenderReport, RenderedPage, render_pdf};
pub use sha256::Sha256Hex;
