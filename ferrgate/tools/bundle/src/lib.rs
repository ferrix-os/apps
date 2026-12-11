//! The host's bundle builder (`docs/ROUTING.md` §3.6, `docs/PHASES.md` §2.1
//! MVP.5): a site's directory into ferrgate's sealed bundle, and the SHA-256
//! the configuration names it by.
//!
//! Every regular file under the directory goes in, at its path with `/`
//! between segments, each segment held to the path rules as `fg-files` will
//! hold it. A symbolic link, a name that is not UTF-8 or that the rules
//! refuse, a special file, too many files or too many bytes is refused with
//! the path, never skipped in silence: what the bundle holds is exactly the
//! directory. Content types come from the extension ([`content_type`]);
//! zstd and brotli variants are the deployment's to precompress.

#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

use std::fs;
use std::path::Path;

use ferrgate_bundle::{MOST_ENTRIES, Source, build};
use ferrgate_pathrules::{Limits, check_segment};

/// The most bytes of content a bundle is built from: 1 GiB.
pub const MOST_BYTES: u64 = 1_073_741_824;

/// The content type of a file, by its extension; text types in UTF-8.
#[must_use]
pub fn content_type(path: &str) -> &'static str {
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/vnd.microsoft.icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "webmanifest" => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

/// Every file under `root`, as bundle sources, in path order.
///
/// # Errors
///
/// The first thing that cannot go in, with its path.
pub fn collect(root: &Path) -> Result<Vec<Source>, String> {
    let mut sources = Vec::new();
    let mut total: u64 = 0;
    walk(root, "", &mut sources, &mut total)?;
    sources.sort_by(|one, other| one.path.cmp(&other.path));
    Ok(sources)
}

/// One directory, at `prefix` in the bundle.
fn walk(
    dir: &Path,
    prefix: &str,
    sources: &mut Vec<Source>,
    total: &mut u64,
) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|error| format!("{}: {error}", dir.display()))?
        .collect::<Result<_, _>>()
        .map_err(|error| format!("{}: {error}", dir.display()))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let shown = entry.path().display().to_string();
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("{shown}: a name that is not UTF-8"))?;
        check_segment(&name, &Limits::DEFAULT).map_err(|refusal| format!("{shown}: {refusal}"))?;
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry
            .file_type()
            .map_err(|error| format!("{shown}: {error}"))?;
        if kind.is_symlink() {
            return Err(format!(
                "{shown}: a symbolic link: a bundle holds files only"
            ));
        }
        if kind.is_dir() {
            walk(&entry.path(), &path, sources, total)?;
            continue;
        }
        if !kind.is_file() {
            return Err(format!("{shown}: not a regular file"));
        }
        if sources.len() >= MOST_ENTRIES {
            return Err(format!("{shown}: more than {MOST_ENTRIES} files"));
        }
        let contents = fs::read(entry.path()).map_err(|error| format!("{shown}: {error}"))?;
        *total = total.saturating_add(u64::try_from(contents.len()).unwrap_or(u64::MAX));
        if *total > MOST_BYTES {
            return Err(format!("{shown}: past {MOST_BYTES} bytes in all"));
        }
        sources.push(Source {
            content_type: content_type(&path).to_owned(),
            path,
            contents,
        });
    }
    Ok(())
}

/// A bundle's digest: the SHA-256 of its bytes, which the configuration
/// names it by.
#[must_use]
pub fn digest(bytes: &[u8]) -> [u8; 32] {
    ferrix_sha256::digest(bytes)
}

/// A digest in lower-case hex.
#[must_use]
pub fn hex(digest: &[u8; 32]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(64);
    for byte in digest {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// What `ferrgate-bundle DIR OUT` does: build `dir`'s bundle into `out`, and
/// answer the line it prints.
///
/// # Errors
///
/// What went wrong, with its path.
pub fn run(dir: &Path, out: &Path) -> Result<String, String> {
    let sources = collect(dir)?;
    let bytes = build(&sources).map_err(|error| format!("{}: {error}", dir.display()))?;
    fs::write(out, &bytes).map_err(|error| format!("{}: {error}", out.display()))?;
    let digest = ferrix_sha256::digest(&bytes);
    Ok(format!(
        "digest = \"{}\"  # {} files, {} bytes, {}",
        hex(&digest),
        sources.len(),
        bytes.len(),
        out.display()
    ))
}

#[cfg(test)]
mod tests;
