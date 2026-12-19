use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, bail, ensure};
use axum::Router;
use axum::body::Bytes;
use axum::http::{StatusCode, Uri, header};
use axum::response::IntoResponse;
use axum::routing::get;

/// A snapshot of the files produced by Vite, keyed by exact URL path.
pub struct Page(HashMap<String, (&'static str, Bytes)>);

impl Page {
  /// Loads the index and assets once, before the server accepts requests.
  ///
  /// # Errors
  ///
  /// Returns an error for a missing index, unsupported file or unreadable build.
  pub fn load(dir: &Path) -> anyhow::Result<Self> {
    let mut page = Self(HashMap::new());
    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
      let entry = entry?;
      if entry.file_name() == "assets" && entry.file_type()?.is_dir() {
        for asset in fs::read_dir(entry.path())? {
          let asset = asset?;
          page.insert(&asset, &format!("/assets/{}", asset.file_name().to_string_lossy()))?;
        }
      } else {
        ensure!(
          entry.file_name() == "index.html",
          "unexpected file {}",
          entry.path().display()
        );
        page.insert(&entry, "/")?;
      }
    }
    ensure!(page.0.contains_key("/"), "missing index.html in {}", dir.display());
    Ok(page)
  }

  fn insert(&mut self, entry: &fs::DirEntry, url: &str) -> anyhow::Result<()> {
    let path = entry.path();
    ensure!(entry.file_type()?.is_file(), "expected a file at {}", path.display());
    let mime = match path.extension().and_then(|ext| ext.to_str()) {
      Some("html") => "text/html",
      Some("js") => "text/javascript",
      Some("css") => "text/css",
      Some("svg") => "image/svg+xml",
      _ => bail!("unsupported file type at {}", path.display()),
    };
    let data = fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    self.0.insert(url.to_owned(), (mime, Bytes::from(data)));
    Ok(())
  }

  pub(super) fn router(self) -> Router {
    let files = Arc::new(self.0);
    Router::new().fallback(get(move |uri: Uri| {
      let file = files.get(uri.path()).cloned();
      async move {
        match file {
          Some((mime, bytes)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
          None => StatusCode::NOT_FOUND.into_response(),
        }
      }
    }))
  }
}

#[cfg(test)]
mod tests;
