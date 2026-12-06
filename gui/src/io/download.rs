//! Platform download plumbing behind [`super::FileDownload`]: the web
//! builds a blob URL and lets the browser download it; natively the
//! content is written straight into the user's Downloads directory,
//! deduplicating name clashes with a `_N` suffix.

use std::path::PathBuf;

/// Download the given content under `file_name`. Returns `Some(path)`
/// when the file was written locally, `None` when the browser's download
/// UI owns the destination (web).
pub(super) async fn download_file(file_name: &str, content: &str) -> Result<Option<PathBuf>, String> {
  #[cfg(not(target_arch = "wasm32"))]
  return native::download_file(file_name, content).await;

  #[cfg(target_arch = "wasm32")]
  return web::download_file(file_name, content).await;
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
  use std::path::{Path, PathBuf};

  /// Write the content into the user's Downloads directory (the home
  /// directory as a fallback), `_N`-suffixed when the name is taken.
  pub(super) async fn download_file(file_name: &str, content: &str) -> Result<Option<PathBuf>, String> {
    let dir = dirs::download_dir()
      .or_else(dirs::home_dir)
      .ok_or_else(|| "could not resolve the Downloads directory".to_string())?;
    let path = unique_path(&dir, file_name).await?;
    tokio::fs::write(&path, content)
      .await
      .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
    Ok(Some(path))
  }

  /// The first unused path in `dir` for `file_name` — the name itself
  /// when free, else `stem_N.ext`, counting up from 1.
  async fn unique_path(dir: &Path, file_name: &str) -> Result<PathBuf, String> {
    let first = dir.join(file_name);
    if !exists(&first).await? {
      return Ok(first);
    }
    let path = Path::new(file_name);
    let stem = path
      .file_stem()
      .map(|stem| stem.to_string_lossy().into_owned())
      .unwrap_or_else(|| file_name.to_string());
    let ext = path
      .extension()
      .and_then(|ext| ext.to_str())
      .map(str::to_string);
    let mut n = 1u64;
    loop {
      let candidate = dir.join(suffixed(&stem, ext.as_deref(), n));
      if !exists(&candidate).await? {
        return Ok(candidate);
      }
      n += 1;
    }
  }

  async fn exists(path: &Path) -> Result<bool, String> {
    tokio::fs::try_exists(path)
      .await
      .map_err(|err| format!("failed to inspect {}: {err}", path.display()))
  }

  /// `stem_N.ext` (or `stem_N` without an extension).
  fn suffixed(stem: &str, ext: Option<&str>, n: u64) -> String {
    match ext {
      Some(ext) => format!("{stem}_{n}.{ext}"),
      None => format!("{stem}_{n}"),
    }
  }

  #[cfg(test)]
  mod tests {
    use super::suffixed;

    #[test]
    fn suffixed_names_keep_the_extension() {
      assert_eq!(suffixed("Story", Some("json"), 1), "Story_1.json");
      assert_eq!(suffixed("Story", None, 3), "Story_3");
    }
  }
}

#[cfg(target_arch = "wasm32")]
mod web {
  use std::path::PathBuf;

  use wasm_bindgen::JsCast;

  /// Build a blob URL for the content and click a download anchor — the
  /// browser's download UI takes over. The URL is revoked immediately
  /// after the click; the download itself is already under way.
  pub(super) async fn download_file(file_name: &str, content: &str) -> Result<Option<PathBuf>, String> {
    let document = web_sys::window()
      .and_then(|window| window.document())
      .ok_or_else(|| "no document to download into".to_string())?;

    let blob = web_sys::Blob::new_with_str_sequence(&js_sys::Array::of1(&content.into()).into())
      .map_err(|err| format!("failed to create the download blob: {err:?}"))?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)
      .map_err(|err| format!("failed to create the download URL: {err:?}"))?;

    let anchor = document
      .create_element("a")
      .ok()
      .and_then(|element| element.dyn_into::<web_sys::HtmlAnchorElement>().ok())
      .ok_or_else(|| "failed to create the download link".to_string())?;
    anchor.set_href(&url);
    anchor.set_download(file_name);
    anchor.click();
    let _ = web_sys::Url::revoke_object_url(&url);
    Ok(None)
  }
}
