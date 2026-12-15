use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use bzip2::read::BzDecoder;
use sha2::{Digest, Sha256};
use tar::Archive;

use crate::config::SpeechLanguage;

const STREAM_BUF_SIZE: usize = 64 * 1024;
const MANIFEST_FILENAME: &str = "manifest.sha256";

/// Functional category of a downloadable speech model artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
  Vad,
  StreamingAsr,
}

/// Static registry metadata describing a downloadable VAD or streaming ASR model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
  pub id: &'static str,
  pub display_name: &'static str,
  pub kind: ModelKind,
  pub language: SpeechLanguage,
  pub url: &'static str,
  pub sha256: &'static str,
  pub approx_size_mb: u32,
  pub required_files: &'static [&'static str],
}

/// Resolved local file paths required to initialize Silero VAD + streaming transducer ASR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledModelPaths {
  pub vad_onnx: PathBuf,
  pub encoder_onnx: PathBuf,
  pub decoder_onnx: PathBuf,
  pub joiner_onnx: PathBuf,
  pub tokens_txt: PathBuf,
}

/// Lifecycle stage reported while downloading and verifying a speech model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStage {
  Downloading,
  Verifying,
  Extracting,
  Completed,
}

/// Progress update emitted during model installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
  pub model_id: String,
  pub downloaded_bytes: u64,
  pub total_bytes: Option<u64>,
  pub stage: DownloadStage,
}

/// Errors produced while inspecting, downloading, verifying, or removing models.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
  #[error("unknown model id '{0}'")]
  UnknownModel(String),
  #[error("invalid model id '{0}'")]
  InvalidModelId(String),
  #[error("model '{0}' is not installed")]
  NotInstalled(String),
  #[error("model '{0}' is missing required file '{1}'")]
  MissingRequiredFile(String, String),
  #[error("SHA-256 checksum mismatch: expected {expected}, got {actual}")]
  ChecksumMismatch { expected: String, actual: String },
  #[error("unsafe archive entry rejected: {0}")]
  UnsafeArchiveEntry(String),
  #[error("HTTP download failed for '{url}': {source}")]
  Http {
    url: String,
    #[source]
    source: Box<ureq::Error>,
  },
  #[error("I/O error: {0}")]
  Io(#[from] io::Error),
}

static MODEL_REGISTRY: &[ModelSpec] = &[
  ModelSpec {
    id: "silero-vad",
    display_name: "Silero VAD (v4)",
    kind: ModelKind::Vad,
    language: SpeechLanguage::Multilingual,
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx",
    sha256: "",
    approx_size_mb: 2,
    required_files: &["silero_vad.onnx"],
  },
  ModelSpec {
    id: "zipformer-en-int8",
    display_name: "Streaming Zipformer English (INT8)",
    kind: ModelKind::StreamingAsr,
    language: SpeechLanguage::English,
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-zipformer-en-2023-06-26.tar.bz2",
    sha256: "",
    approx_size_mb: 70,
    required_files: &[
      "encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx",
      "decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx",
      "joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx",
      "tokens.txt",
    ],
  },
  ModelSpec {
    id: "zipformer-es-kroko",
    display_name: "Streaming Zipformer Spanish (Kroko)",
    kind: ModelKind::StreamingAsr,
    language: SpeechLanguage::Spanish,
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-zipformer-es-kroko-2025-08-06.tar.bz2",
    sha256: "",
    approx_size_mb: 65,
    required_files: &["encoder.onnx", "decoder.onnx", "joiner.onnx", "tokens.txt"],
  },
  ModelSpec {
    id: "zipformer-bilingual-zh-en-int8",
    display_name: "Streaming Zipformer Bilingual ZH/EN (INT8)",
    kind: ModelKind::StreamingAsr,
    language: SpeechLanguage::Multilingual,
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-streaming-zipformer-bilingual-zh-en-2023-02-20.tar.bz2",
    sha256: "",
    approx_size_mb: 85,
    required_files: &[
      "encoder-epoch-99-avg-1.int8.onnx",
      "decoder-epoch-99-avg-1.onnx",
      "joiner-epoch-99-avg-1.int8.onnx",
      "tokens.txt",
    ],
  },
];

/// Computes the lowercase hexadecimal SHA-256 digest of an in-memory byte slice.
pub fn sha256_hex(bytes: &[u8]) -> String {
  let mut hasher = Sha256::new();
  hasher.update(bytes);
  encode_hex(&hasher.finalize())
}

fn encode_hex(bytes: &[u8]) -> String {
  let mut out = String::with_capacity(bytes.len() * 2);
  for b in bytes {
    use std::fmt::Write as _;
    let _ = write!(out, "{b:02x}");
  }
  out
}

fn sha256_file_hex(path: &Path) -> io::Result<String> {
  let mut reader = BufReader::new(File::open(path)?);
  let mut hasher = Sha256::new();
  let mut buf = [0_u8; STREAM_BUF_SIZE];
  loop {
    let n = reader.read(&mut buf)?;
    if n == 0 {
      break;
    }
    hasher.update(&buf[..n]);
  }
  Ok(encode_hex(&hasher.finalize()))
}

/// Manages local speech models under `~/.local/share/kprompter/models`.
#[derive(Debug, Clone)]
pub struct ModelManager {
  root_dir: PathBuf,
}

impl ModelManager {
  /// Creates a model manager rooted at `root_dir`.
  pub fn new(root_dir: PathBuf) -> Self {
    Self { root_dir }
  }

  /// Returns the root cache directory where models are stored.
  pub fn root_dir(&self) -> &Path {
    &self.root_dir
  }

  /// Returns the built-in registry of supported VAD and streaming ASR models.
  pub fn registry() -> &'static [ModelSpec] {
    MODEL_REGISTRY
  }

  /// Looks up a registry entry by identifier.
  pub fn find_spec(model_id: &str) -> Option<&'static ModelSpec> {
    MODEL_REGISTRY.iter().find(|spec| spec.id == model_id)
  }

  /// Returns the target directory path for `model_id` under `root_dir`.
  pub fn model_dir(&self, model_id: &str) -> PathBuf {
    self.root_dir.join(model_id)
  }

  /// Checks quickly on disk whether a registry model is installed with all required files.
  pub fn is_installed(&self, model_id: &str) -> bool {
    if validate_model_id(model_id).is_err() {
      return false;
    }
    let Some(spec) = Self::find_spec(model_id) else {
      return false;
    };
    let dir = self.model_dir(model_id);
    dir.is_dir()
      && spec
        .required_files
        .iter()
        .all(|req| required_file_exists(&dir, req))
  }

  /// Verifies all files listed in `manifest.sha256` for an installed model directory.
  pub fn verify_installed(&self, model_id: &str) -> Result<bool, ModelError> {
    validate_model_id(model_id)?;
    let spec = Self::find_spec(model_id);
    let dir = self.model_dir(model_id);
    if !dir.is_dir() {
      return match spec {
        Some(_) => Err(ModelError::NotInstalled(model_id.to_string())),
        None => Err(ModelError::UnknownModel(model_id.to_string())),
      };
    }

    let manifest_path = dir.join(MANIFEST_FILENAME);
    if !manifest_path.is_file() {
      return Ok(false);
    }

    let manifest_raw = fs::read_to_string(&manifest_path)?;
    let mut verified_files = HashSet::new();

    for line in manifest_raw.lines() {
      if line.trim().is_empty() {
        continue;
      }
      let Some((expected_hex, rel_path_str)) = line.split_once("  ") else {
        return Ok(false);
      };
      if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(false);
      }
      let Ok(rel_path) = sanitize_archive_rel_path(Path::new(rel_path_str)) else {
        return Ok(false);
      };
      if rel_path.as_os_str().is_empty() {
        return Ok(false);
      }

      let target = dir.join(&rel_path);
      if !target.is_file() {
        return Ok(false);
      }
      let actual_hex = sha256_file_hex(&target)?;
      if !actual_hex.eq_ignore_ascii_case(expected_hex) {
        return Ok(false);
      }
      verified_files.insert(rel_path_str.to_string());
    }

    if verified_files.is_empty() {
      return Ok(false);
    }

    if let Some(spec) = spec {
      for req in spec.required_files {
        if !required_file_verified(&dir, req, &verified_files) {
          return Ok(false);
        }
      }
      if !spec.sha256.is_empty() && spec.required_files.len() == 1 {
        let single_path = dir.join(spec.required_files[0]);
        let actual_hex = sha256_file_hex(&single_path)?;
        if !actual_hex.eq_ignore_ascii_case(spec.sha256.trim()) {
          return Ok(false);
        }
      }
    }

    Ok(true)
  }

  /// Resolves local Silero VAD and streaming Zipformer ASR paths for Voice Sync startup.
  pub fn resolve_voice_sync_paths(
    &self,
    asr_model_id: &str,
  ) -> Result<InstalledModelPaths, ModelError> {
    validate_model_id(asr_model_id)?;
    let spec = Self::find_spec(asr_model_id);
    if let Some(spec) = spec
      && spec.kind == ModelKind::Vad
    {
      return Err(ModelError::InvalidModelId(format!(
        "'{asr_model_id}' is a VAD model, expected a streaming ASR model"
      )));
    }

    let asr_dir = self.model_dir(asr_model_id);
    if !asr_dir.is_dir() {
      return Err(ModelError::NotInstalled(asr_model_id.to_string()));
    }

    let vad_onnx = self.model_dir("silero-vad").join("silero_vad.onnx");
    if !vad_onnx.is_file() {
      return Err(ModelError::NotInstalled("silero-vad".to_string()));
    }

    let mut encoder_onnx = None;
    let mut decoder_onnx = None;
    let mut joiner_onnx = None;
    let mut tokens_txt = None;

    // Prefer exact required filenames from the registry spec first to avoid ambiguity.
    if let Some(spec) = spec {
      for req in spec.required_files {
        if let Some(found) = find_required_file(&asr_dir, req) {
          let name = found
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
          if name.starts_with("encoder") && name.ends_with(".onnx") && encoder_onnx.is_none() {
            encoder_onnx = Some(found);
          } else if name.starts_with("decoder") && name.ends_with(".onnx") && decoder_onnx.is_none()
          {
            decoder_onnx = Some(found);
          } else if name.starts_with("joiner") && name.ends_with(".onnx") && joiner_onnx.is_none() {
            joiner_onnx = Some(found);
          } else if name == "tokens.txt" && tokens_txt.is_none() {
            tokens_txt = Some(found);
          }
        }
      }
    }

    // Fallback scan supporting `encoder*.int8.onnx` / `encoder*.onnx` conventions cleanly.
    let top_files = list_top_level_files(&asr_dir)?;
    if encoder_onnx.is_none() {
      encoder_onnx = resolve_role_onnx(&top_files, "encoder");
    }
    if decoder_onnx.is_none() {
      decoder_onnx = resolve_role_onnx(&top_files, "decoder");
    }
    if joiner_onnx.is_none() {
      joiner_onnx = resolve_role_onnx(&top_files, "joiner");
    }
    if tokens_txt.is_none() {
      tokens_txt = top_files
        .iter()
        .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("tokens.txt"))
        .cloned();
    }

    let encoder_onnx = encoder_onnx.ok_or_else(|| {
      ModelError::MissingRequiredFile(asr_model_id.to_string(), "encoder*.onnx".to_string())
    })?;
    let decoder_onnx = decoder_onnx.ok_or_else(|| {
      ModelError::MissingRequiredFile(asr_model_id.to_string(), "decoder*.onnx".to_string())
    })?;
    let joiner_onnx = joiner_onnx.ok_or_else(|| {
      ModelError::MissingRequiredFile(asr_model_id.to_string(), "joiner*.onnx".to_string())
    })?;
    let tokens_txt = tokens_txt.ok_or_else(|| {
      ModelError::MissingRequiredFile(asr_model_id.to_string(), "tokens.txt".to_string())
    })?;

    Ok(InstalledModelPaths {
      vad_onnx,
      encoder_onnx,
      decoder_onnx,
      joiner_onnx,
      tokens_txt,
    })
  }

  /// Streams a model download or archive from `reader` into a `.part` file, verifies SHA-256,
  /// extracts safely into a staging directory, writes `manifest.sha256`, and installs atomically.
  pub fn install_from_reader(
    &self,
    spec: &ModelSpec,
    mut reader: impl Read,
    total_bytes: Option<u64>,
    mut on_progress: impl FnMut(DownloadProgress),
  ) -> Result<PathBuf, ModelError> {
    validate_model_id(spec.id)?;
    fs::create_dir_all(&self.root_dir)?;

    let part_path = self.root_dir.join(format!("{}.part", spec.id));
    let staging_dir = self.root_dir.join(format!("{}.staging", spec.id));
    let final_dir = self.model_dir(spec.id);
    let backup_dir = self.root_dir.join(format!("{}.old", spec.id));

    let _ = fs::remove_file(&part_path);
    let _ = fs::remove_dir_all(&staging_dir);
    let mut guard = InstallTempGuard::new(part_path.clone(), staging_dir.clone());

    on_progress(DownloadProgress {
      model_id: spec.id.to_string(),
      downloaded_bytes: 0,
      total_bytes,
      stage: DownloadStage::Downloading,
    });

    let mut downloaded_bytes: u64 = 0;
    let mut hasher = Sha256::new();
    {
      let mut writer = BufWriter::new(File::create(&part_path)?);
      let mut buf = [0_u8; STREAM_BUF_SIZE];
      loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
          break;
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
        downloaded_bytes += n as u64;
        on_progress(DownloadProgress {
          model_id: spec.id.to_string(),
          downloaded_bytes,
          total_bytes,
          stage: DownloadStage::Downloading,
        });
      }
      writer.flush()?;
    }

    on_progress(DownloadProgress {
      model_id: spec.id.to_string(),
      downloaded_bytes,
      total_bytes: total_bytes.or(Some(downloaded_bytes)),
      stage: DownloadStage::Verifying,
    });

    let actual_sha = encode_hex(&hasher.finalize());
    if !spec.sha256.trim().is_empty() {
      let expected = spec.sha256.trim().to_ascii_lowercase();
      if actual_sha != expected {
        let _ = fs::remove_file(&part_path);
        return Err(ModelError::ChecksumMismatch {
          expected,
          actual: actual_sha,
        });
      }
    }

    on_progress(DownloadProgress {
      model_id: spec.id.to_string(),
      downloaded_bytes,
      total_bytes: total_bytes.or(Some(downloaded_bytes)),
      stage: DownloadStage::Extracting,
    });

    fs::create_dir_all(&staging_dir)?;
    if is_tar_bz2_url(spec.url) {
      extract_tar_bz2_safe(&part_path, &staging_dir)?;
      flatten_single_top_dir(&staging_dir)?;
      let _ = fs::remove_file(&part_path);
    } else {
      let target_name = single_file_target_name(spec)?;
      let dest = staging_dir.join(target_name);
      if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
      }
      move_file(&part_path, &dest)?;
    }

    for req in spec.required_files {
      if !required_file_exists(&staging_dir, req) {
        return Err(ModelError::MissingRequiredFile(
          spec.id.to_string(),
          (*req).to_string(),
        ));
      }
    }

    write_manifest(&staging_dir)?;

    let _ = fs::remove_dir_all(&backup_dir);
    let had_existing = final_dir.exists();
    if had_existing {
      fs::rename(&final_dir, &backup_dir)?;
    }

    if let Err(err) = fs::rename(&staging_dir, &final_dir) {
      if had_existing && backup_dir.exists() {
        let _ = fs::rename(&backup_dir, &final_dir);
      }
      return Err(err.into());
    }

    guard.disarm_staging();
    let _ = fs::remove_dir_all(&backup_dir);

    on_progress(DownloadProgress {
      model_id: spec.id.to_string(),
      downloaded_bytes,
      total_bytes: total_bytes.or(Some(downloaded_bytes)),
      stage: DownloadStage::Completed,
    });

    Ok(final_dir)
  }

  /// Downloads a registered model via HTTP(S) and installs it into `root_dir`.
  pub fn download_model(
    &self,
    model_id: &str,
    on_progress: impl FnMut(DownloadProgress),
  ) -> Result<PathBuf, ModelError> {
    validate_model_id(model_id)?;
    let spec =
      Self::find_spec(model_id).ok_or_else(|| ModelError::UnknownModel(model_id.to_string()))?;

    let config = ureq::Agent::config_builder()
      .timeout_connect(Some(Duration::from_secs(30)))
      .timeout_recv_response(Some(Duration::from_secs(30)))
      .timeout_per_read(Some(Duration::from_secs(60)))
      .build();
    let agent: ureq::Agent = config.into();

    let response = agent
      .get(spec.url)
      .header(
        "User-Agent",
        concat!("kprompter/", env!("CARGO_PKG_VERSION")),
      )
      .call()
      .map_err(|err| ModelError::Http {
        url: spec.url.to_string(),
        source: Box::new(err),
      })?;

    let total_bytes = response.body().content_length();
    let reader = response.into_body().into_reader();
    self.install_from_reader(spec, reader, total_bytes, on_progress)
  }

  /// Removes an installed model directory and any leftover temporary files.
  pub fn remove_model(&self, model_id: &str) -> Result<(), ModelError> {
    validate_model_id(model_id)?;
    let _ = fs::remove_file(self.root_dir.join(format!("{model_id}.part")));
    let _ = fs::remove_dir_all(self.root_dir.join(format!("{model_id}.staging")));
    let _ = fs::remove_dir_all(self.root_dir.join(format!("{model_id}.old")));

    let dir = self.model_dir(model_id);
    if dir.exists() {
      fs::remove_dir_all(&dir)?;
      return Ok(());
    }

    match Self::find_spec(model_id) {
      Some(_) => Err(ModelError::NotInstalled(model_id.to_string())),
      None => Err(ModelError::UnknownModel(model_id.to_string())),
    }
  }
}

struct InstallTempGuard {
  part_path: PathBuf,
  staging_dir: PathBuf,
  keep_staging: bool,
}

impl InstallTempGuard {
  fn new(part_path: PathBuf, staging_dir: PathBuf) -> Self {
    Self {
      part_path,
      staging_dir,
      keep_staging: false,
    }
  }

  fn disarm_staging(&mut self) {
    self.keep_staging = true;
  }
}

impl Drop for InstallTempGuard {
  fn drop(&mut self) {
    let _ = fs::remove_file(&self.part_path);
    if !self.keep_staging {
      let _ = fs::remove_dir_all(&self.staging_dir);
    }
  }
}

fn validate_model_id(model_id: &str) -> Result<(), ModelError> {
  let valid = !model_id.is_empty()
    && model_id.len() <= 128
    && model_id != "."
    && model_id != ".."
    && !model_id.starts_with('.')
    && model_id
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
  if valid {
    Ok(())
  } else {
    Err(ModelError::InvalidModelId(model_id.to_string()))
  }
}

fn is_tar_bz2_url(url: &str) -> bool {
  let clean = url.split(['?', '#']).next().unwrap_or(url);
  clean.ends_with(".tar.bz2") || clean.ends_with(".tbz2")
}

fn single_file_target_name(spec: &ModelSpec) -> Result<PathBuf, ModelError> {
  if spec.required_files.len() == 1 && !spec.required_files[0].contains('*') {
    let rel = sanitize_archive_rel_path(Path::new(spec.required_files[0]))?;
    if !rel.as_os_str().is_empty() {
      return Ok(rel);
    }
  }
  let clean = spec.url.split(['?', '#']).next().unwrap_or(spec.url);
  let name = clean
    .rsplit('/')
    .next()
    .filter(|s| !s.is_empty())
    .unwrap_or("model.onnx");
  let rel = sanitize_archive_rel_path(Path::new(name))?;
  if rel.as_os_str().is_empty() {
    return Err(ModelError::InvalidModelId(spec.id.to_string()));
  }
  Ok(rel)
}

fn move_file(src: &Path, dst: &Path) -> io::Result<()> {
  match fs::rename(src, dst) {
    Ok(()) => Ok(()),
    Err(_) => {
      fs::copy(src, dst)?;
      fs::remove_file(src)?;
      Ok(())
    }
  }
}

fn sanitize_archive_rel_path(raw: &Path) -> Result<PathBuf, ModelError> {
  if raw.is_absolute() {
    return Err(ModelError::UnsafeArchiveEntry(raw.display().to_string()));
  }
  let mut clean = PathBuf::new();
  for component in raw.components() {
    match component {
      Component::CurDir => {}
      Component::Normal(seg) => {
        let Some(text) = seg.to_str() else {
          return Err(ModelError::UnsafeArchiveEntry(raw.display().to_string()));
        };
        if text.contains('\\') || text.contains('\0') {
          return Err(ModelError::UnsafeArchiveEntry(raw.display().to_string()));
        }
        clean.push(seg);
      }
      Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
        return Err(ModelError::UnsafeArchiveEntry(raw.display().to_string()));
      }
    }
  }
  Ok(clean)
}

fn extract_tar_bz2_safe(archive_path: &Path, staging_dir: &Path) -> Result<(), ModelError> {
  let file = BufReader::new(File::open(archive_path)?);
  let decoder = BzDecoder::new(file);
  let mut archive = Archive::new(decoder);

  for entry_res in archive.entries()? {
    let mut entry = entry_res?;
    let entry_type = entry.header().entry_type();
    if entry_type.is_symlink() || entry_type.is_hard_link() {
      let path = entry.path()?.display().to_string();
      return Err(ModelError::UnsafeArchiveEntry(format!(
        "link entry '{path}' is not permitted"
      )));
    }
    if !entry_type.is_file() && !entry_type.is_dir() {
      let path = entry.path()?.display().to_string();
      return Err(ModelError::UnsafeArchiveEntry(format!(
        "unsupported entry type for '{path}'"
      )));
    }

    let raw_path = entry.path()?.into_owned();
    let rel_path = sanitize_archive_rel_path(&raw_path)?;
    if rel_path.as_os_str().is_empty() {
      continue;
    }

    let out_path = staging_dir.join(&rel_path);
    if !out_path.starts_with(staging_dir) {
      return Err(ModelError::UnsafeArchiveEntry(
        raw_path.display().to_string(),
      ));
    }

    if entry_type.is_dir() {
      fs::create_dir_all(&out_path)?;
    } else {
      if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
      }
      let mut out_file = BufWriter::new(File::create(&out_path)?);
      io::copy(&mut entry, &mut out_file)?;
      out_file.flush()?;
    }
  }

  Ok(())
}

fn flatten_single_top_dir(staging_dir: &Path) -> io::Result<()> {
  let entries: Vec<PathBuf> = fs::read_dir(staging_dir)?
    .collect::<Result<Vec<_>, _>>()?
    .into_iter()
    .map(|e| e.path())
    .collect();

  if entries.len() != 1 || !entries[0].is_dir() {
    return Ok(());
  }

  let tmp_holder = staging_dir.join(".kprompter_flatten_tmp");
  if tmp_holder.exists() {
    fs::remove_dir_all(&tmp_holder)?;
  }
  fs::rename(&entries[0], &tmp_holder)?;

  for child in fs::read_dir(&tmp_holder)? {
    let child = child?;
    let dest = staging_dir.join(child.file_name());
    fs::rename(child.path(), dest)?;
  }
  fs::remove_dir(&tmp_holder)?;
  Ok(())
}

fn write_manifest(dir: &Path) -> io::Result<()> {
  let mut hashes = BTreeMap::new();
  collect_file_hashes(dir, dir, &mut hashes)?;

  let manifest_path = dir.join(MANIFEST_FILENAME);
  let mut writer = BufWriter::new(File::create(manifest_path)?);
  for (rel, digest) in hashes {
    writeln!(writer, "{digest}  {rel}")?;
  }
  writer.flush()?;
  Ok(())
}

fn collect_file_hashes(
  root: &Path,
  current: &Path,
  out: &mut BTreeMap<String, String>,
) -> io::Result<()> {
  for entry in fs::read_dir(current)? {
    let entry = entry?;
    let path = entry.path();
    let file_type = entry.file_type()?;
    if file_type.is_dir() {
      collect_file_hashes(root, &path, out)?;
    } else if file_type.is_file() {
      let rel = path.strip_prefix(root).map_err(io::Error::other)?;
      if rel == Path::new(MANIFEST_FILENAME) {
        continue;
      }
      let rel_str = rel
        .components()
        .filter_map(|c| match c {
          Component::Normal(s) => s.to_str(),
          _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
      if !rel_str.is_empty() {
        out.insert(rel_str, sha256_file_hex(&path)?);
      }
    }
  }
  Ok(())
}

fn glob_match(pattern: &str, candidate: &str) -> bool {
  if !pattern.contains('*') {
    return pattern == candidate;
  }
  let parts: Vec<&str> = pattern.split('*').collect();
  if parts.len() == 2 {
    return candidate.starts_with(parts[0])
      && candidate.ends_with(parts[1])
      && candidate.len() >= parts[0].len() + parts[1].len();
  }
  let mut rest = candidate;
  for (idx, part) in parts.iter().enumerate() {
    if part.is_empty() {
      continue;
    }
    if idx == 0 {
      let Some(stripped) = rest.strip_prefix(part) else {
        return false;
      };
      rest = stripped;
    } else if idx + 1 == parts.len() {
      return rest.ends_with(part);
    } else if let Some(pos) = rest.find(part) {
      rest = &rest[pos + part.len()..];
    } else {
      return false;
    }
  }
  true
}

fn find_required_file(dir: &Path, req: &str) -> Option<PathBuf> {
  if !req.contains('*') {
    let candidate = dir.join(req);
    return candidate.is_file().then_some(candidate);
  }
  let mut matches = list_top_level_files(dir)
    .ok()?
    .into_iter()
    .filter(|p| {
      p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| glob_match(req, name))
    })
    .collect::<Vec<_>>();
  matches.sort();
  matches.into_iter().next()
}

fn required_file_exists(dir: &Path, req: &str) -> bool {
  find_required_file(dir, req).is_some()
}

fn required_file_verified(dir: &Path, req: &str, verified: &HashSet<String>) -> bool {
  let Some(found) = find_required_file(dir, req) else {
    return false;
  };
  let Ok(rel) = found.strip_prefix(dir) else {
    return false;
  };
  rel
    .to_str()
    .is_some_and(|rel_str| verified.contains(rel_str))
}

fn list_top_level_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
  let mut files = Vec::new();
  for entry in fs::read_dir(dir)? {
    let entry = entry?;
    let path = entry.path();
    if entry.file_type()?.is_file() {
      files.push(path);
    }
  }
  files.sort();
  Ok(files)
}

fn resolve_role_onnx(files: &[PathBuf], role_prefix: &str) -> Option<PathBuf> {
  let find_with_suffix = |suffix: &str| {
    files
      .iter()
      .find(|p| {
        p.file_name()
          .and_then(|n| n.to_str())
          .is_some_and(|name| name.starts_with(role_prefix) && name.ends_with(suffix))
      })
      .cloned()
  };
  find_with_suffix(".int8.onnx").or_else(|| find_with_suffix(".onnx"))
}
