use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use bzip2::read::BzDecoder;
use sha2::{Digest, Sha256};
use tar::Archive;

use crate::config::{CustomModelConfig, SpeechLanguage};

const STREAM_BUF_SIZE: usize = 64 * 1024;
const MANIFEST_FILENAME: &str = "manifest.sha256";

/// Functional category of a downloadable speech model artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
  Vad,
  StreamingAsr,
  OfflineAsr,
}

impl ModelKind {
  /// Returns `true` for streaming or offline ASR models (excluding VAD).
  pub fn is_asr(self) -> bool {
    matches!(self, Self::StreamingAsr | Self::OfflineAsr)
  }
}

/// Supported `sherpa-onnx` ASR model architectures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsrArchitecture {
  OnlineTransducer,
  OfflineTransducer,
  OfflineWhisper,
  OfflineMoonshine,
  TinyAsr,
}

impl AsrArchitecture {
  pub const ALL: [Self; 5] = [
    Self::OnlineTransducer,
    Self::OfflineTransducer,
    Self::OfflineWhisper,
    Self::OfflineMoonshine,
    Self::TinyAsr,
  ];

  /// Short human-readable label for Settings UI and CLI output.
  pub fn label(self) -> &'static str {
    match self {
      Self::OnlineTransducer => "Streaming Transducer",
      Self::OfflineTransducer => "Offline Transducer",
      Self::OfflineWhisper => "Offline Whisper",
      Self::OfflineMoonshine => "Offline Moonshine",
      Self::TinyAsr => "TinyASR (INT4)",
    }
  }

  /// Stable TOML/CLI identifier for this architecture.
  pub fn as_config_str(self) -> &'static str {
    match self {
      Self::OnlineTransducer => "online_transducer",
      Self::OfflineTransducer => "offline_transducer",
      Self::OfflineWhisper => "offline_whisper",
      Self::OfflineMoonshine => "offline_moonshine",
      Self::TinyAsr => "tinyasr",
    }
  }

  /// Parses a TOML/CLI architecture identifier.
  pub fn from_config_str(raw: &str) -> Option<Self> {
    match raw.trim().to_ascii_lowercase().as_str() {
      "online_transducer" | "online-transducer" | "streaming" => Some(Self::OnlineTransducer),
      "offline_transducer" | "offline-transducer" | "parakeet" => Some(Self::OfflineTransducer),
      "offline_whisper" | "offline-whisper" | "whisper" => Some(Self::OfflineWhisper),
      "offline_moonshine" | "offline-moonshine" | "moonshine" => Some(Self::OfflineMoonshine),
      "tinyasr" | "tiny-asr" => Some(Self::TinyAsr),
      _ => None,
    }
  }
}

/// Static registry metadata describing a downloadable VAD or ASR model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
  pub id: &'static str,
  pub display_name: &'static str,
  pub kind: ModelKind,
  pub architecture: Option<AsrArchitecture>,
  pub language: SpeechLanguage,
  pub url: &'static str,
  pub sha256: &'static str,
  pub approx_size_mb: u32,
  pub required_files: &'static [&'static str],
}

/// Architecture-specific local model file paths for an installed ASR model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsrModelFiles {
  OnlineTransducer {
    encoder_onnx: PathBuf,
    decoder_onnx: PathBuf,
    joiner_onnx: PathBuf,
    tokens_txt: PathBuf,
  },
  OfflineTransducer {
    encoder_onnx: PathBuf,
    decoder_onnx: PathBuf,
    joiner_onnx: PathBuf,
    tokens_txt: PathBuf,
  },
  OfflineWhisper {
    encoder_onnx: PathBuf,
    decoder_onnx: PathBuf,
    tokens_txt: PathBuf,
  },
  OfflineMoonshine {
    preprocessor_onnx: PathBuf,
    encoder_onnx: PathBuf,
    uncached_decoder_onnx: PathBuf,
    cached_decoder_onnx: PathBuf,
    tokens_txt: PathBuf,
  },
  TinyAsr {
    model_tzf: PathBuf,
  },
}

/// Resolved local file paths required to initialize Silero VAD + an ASR backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledModelPaths {
  pub vad_onnx: PathBuf,
  pub asr: AsrModelFiles,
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
  #[error("invalid download URL '{0}': {1}")]
  InvalidUrl(String, String),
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
    display_name: "Silero VAD (v5/v6)",
    kind: ModelKind::Vad,
    architecture: None,
    language: SpeechLanguage::Multilingual,
    url: "https://raw.githubusercontent.com/snakers4/silero-vad/master/src/silero_vad/data/silero_vad.onnx",
    sha256: "",
    approx_size_mb: 2,
    required_files: &["silero_vad.onnx"],
  },
  ModelSpec {
    id: "zipformer-en-int8",
    display_name: "Streaming Zipformer English (INT8)",
    kind: ModelKind::StreamingAsr,
    architecture: Some(AsrArchitecture::OnlineTransducer),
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
    architecture: Some(AsrArchitecture::OnlineTransducer),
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
    architecture: Some(AsrArchitecture::OnlineTransducer),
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
  ModelSpec {
    id: "parakeet-tdt-0.6b-v3-int8",
    display_name: "Parakeet TDT 0.6B v3 (INT8, Offline)",
    kind: ModelKind::OfflineAsr,
    architecture: Some(AsrArchitecture::OfflineTransducer),
    language: SpeechLanguage::Multilingual,
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2",
    sha256: "",
    approx_size_mb: 466,
    required_files: &[
      "encoder.int8.onnx",
      "decoder.int8.onnx",
      "joiner.int8.onnx",
      "tokens.txt",
    ],
  },
  ModelSpec {
    id: "whisper-tiny-en",
    display_name: "Whisper Tiny English (Offline)",
    kind: ModelKind::OfflineAsr,
    architecture: Some(AsrArchitecture::OfflineWhisper),
    language: SpeechLanguage::English,
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-whisper-tiny.en.tar.bz2",
    sha256: "",
    approx_size_mb: 113,
    required_files: &[
      "tiny.en-encoder*.onnx",
      "tiny.en-decoder*.onnx",
      "tiny.en-tokens.txt",
    ],
  },
  ModelSpec {
    id: "moonshine-tiny-en-int8",
    display_name: "Moonshine Tiny English (INT8, Offline)",
    kind: ModelKind::OfflineAsr,
    architecture: Some(AsrArchitecture::OfflineMoonshine),
    language: SpeechLanguage::English,
    url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-moonshine-tiny-en-int8.tar.bz2",
    sha256: "",
    approx_size_mb: 103,
    required_files: &[
      "preprocess.onnx",
      "encode.int8.onnx",
      "uncached_decode.int8.onnx",
      "cached_decode.int8.onnx",
      "tokens.txt",
    ],
  },
  ModelSpec {
    id: "tinyasr-en-es-it-pt",
    display_name: "TinyASR EN/ES/IT/PT (INT4, Streaming)",
    kind: ModelKind::StreamingAsr,
    architecture: Some(AsrArchitecture::TinyAsr),
    language: SpeechLanguage::Multilingual,
    url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-es-it-pt.tzf.gz",
    sha256: "",
    approx_size_mb: 31,
    required_files: &["*.tzf"],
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

  /// Resolves local Silero VAD and architecture-specific ASR paths for Voice Sync startup.
  pub fn resolve_voice_sync_paths(
    &self,
    asr_model_id: &str,
  ) -> Result<InstalledModelPaths, ModelError> {
    self.resolve_voice_sync_paths_with_custom(asr_model_id, &[])
  }

  /// Resolves Voice Sync paths using built-in registry metadata or `custom_models` entries.
  pub fn resolve_voice_sync_paths_with_custom(
    &self,
    asr_model_id: &str,
    custom_models: &[CustomModelConfig],
  ) -> Result<InstalledModelPaths, ModelError> {
    validate_model_id(asr_model_id)?;
    let spec = Self::find_spec(asr_model_id);
    if let Some(spec) = spec
      && spec.kind == ModelKind::Vad
    {
      return Err(ModelError::InvalidModelId(format!(
        "'{asr_model_id}' is a VAD model, expected an ASR model"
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

    let custom_arch = custom_models
      .iter()
      .find(|c| c.id == asr_model_id)
      .and_then(|c| AsrArchitecture::from_config_str(&c.architecture));
    let arch = custom_arch
      .or_else(|| spec.and_then(|s| s.architecture))
      .unwrap_or(AsrArchitecture::OnlineTransducer);
    let top_files = list_top_level_files(&asr_dir)?;
    let asr = resolve_asr_files(asr_model_id, arch, spec, &asr_dir, &top_files)?;

    Ok(InstalledModelPaths { vad_onnx, asr })
  }

  /// Streams a model download or archive from `reader` into a `.part` file, verifies SHA-256,
  /// extracts safely into a staging directory, writes `manifest.sha256`, and installs atomically.
  pub fn install_from_reader(
    &self,
    spec: &ModelSpec,
    reader: impl Read,
    total_bytes: Option<u64>,
    on_progress: impl FnMut(DownloadProgress),
  ) -> Result<PathBuf, ModelError> {
    self.install_from_reader_with_meta(
      spec.id,
      spec.url,
      spec.sha256,
      spec.required_files,
      reader,
      total_bytes,
      on_progress,
    )
  }

  #[allow(clippy::too_many_arguments)]
  fn install_from_reader_with_meta(
    &self,
    model_id: &str,
    url: &str,
    expected_sha256: &str,
    required_files: &[&str],
    mut reader: impl Read,
    total_bytes: Option<u64>,
    mut on_progress: impl FnMut(DownloadProgress),
  ) -> Result<PathBuf, ModelError> {
    validate_model_id(model_id)?;
    fs::create_dir_all(&self.root_dir)?;

    let part_path = self.root_dir.join(format!("{model_id}.part"));
    let staging_dir = self.root_dir.join(format!("{model_id}.staging"));
    let final_dir = self.model_dir(model_id);
    let backup_dir = self.root_dir.join(format!("{model_id}.old"));

    let _ = fs::remove_file(&part_path);
    let _ = fs::remove_dir_all(&staging_dir);
    let mut guard = InstallTempGuard::new(part_path.clone(), staging_dir.clone());

    on_progress(DownloadProgress {
      model_id: model_id.to_string(),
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
          model_id: model_id.to_string(),
          downloaded_bytes,
          total_bytes,
          stage: DownloadStage::Downloading,
        });
      }
      writer.flush()?;
    }

    on_progress(DownloadProgress {
      model_id: model_id.to_string(),
      downloaded_bytes,
      total_bytes: total_bytes.or(Some(downloaded_bytes)),
      stage: DownloadStage::Verifying,
    });

    let actual_sha = encode_hex(&hasher.finalize());
    if !expected_sha256.trim().is_empty() {
      let expected = expected_sha256.trim().to_ascii_lowercase();
      if actual_sha != expected {
        let _ = fs::remove_file(&part_path);
        return Err(ModelError::ChecksumMismatch {
          expected,
          actual: actual_sha,
        });
      }
    }

    on_progress(DownloadProgress {
      model_id: model_id.to_string(),
      downloaded_bytes,
      total_bytes: total_bytes.or(Some(downloaded_bytes)),
      stage: DownloadStage::Extracting,
    });

    fs::create_dir_all(&staging_dir)?;
    if is_tar_bz2_url(url) {
      extract_tar_bz2_safe(&part_path, &staging_dir)?;
      flatten_single_top_dir(&staging_dir)?;
      let _ = fs::remove_file(&part_path);
    } else if is_gz_url(url) {
      let target_name = gzip_target_name(model_id, url)?;
      let dest = staging_dir.join(target_name);
      decompress_gzip_file(&part_path, &dest)?;
      let _ = fs::remove_file(&part_path);
    } else {
      let target_name = single_file_target_name_from_meta(model_id, url, required_files)?;
      let dest = staging_dir.join(target_name);
      if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
      }
      move_file(&part_path, &dest)?;
    }

    for req in required_files {
      if !required_file_exists(&staging_dir, req) {
        return Err(ModelError::MissingRequiredFile(
          model_id.to_string(),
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
      model_id: model_id.to_string(),
      downloaded_bytes,
      total_bytes: total_bytes.or(Some(downloaded_bytes)),
      stage: DownloadStage::Completed,
    });

    Ok(final_dir)
  }

  /// Downloads a registered model via HTTPS and installs it into `root_dir`.
  pub fn download_model(
    &self,
    model_id: &str,
    on_progress: impl FnMut(DownloadProgress),
  ) -> Result<PathBuf, ModelError> {
    self.download_model_with_override(model_id, &[], None, None, None, on_progress)
  }

  /// Downloads a built-in, configured custom, or overridden model URL after HTTPS and HEAD validation.
  pub fn download_model_with_override(
    &self,
    model_id: &str,
    custom_models: &[CustomModelConfig],
    url_override: Option<&str>,
    _arch_override: Option<AsrArchitecture>,
    sha256_override: Option<&str>,
    on_progress: impl FnMut(DownloadProgress),
  ) -> Result<PathBuf, ModelError> {
    validate_model_id(model_id)?;
    let builtin = Self::find_spec(model_id);
    let custom = custom_models.iter().find(|c| c.id == model_id);

    let url = url_override
      .filter(|u| !u.trim().is_empty())
      .or_else(|| {
        custom
          .map(|c| c.url.as_str())
          .filter(|u| !u.trim().is_empty())
      })
      .or_else(|| builtin.map(|s| s.url))
      .ok_or_else(|| ModelError::UnknownModel(model_id.to_string()))?
      .trim();
    validate_download_url(url)?;

    let sha256 = sha256_override
      .filter(|s| !s.trim().is_empty())
      .or_else(|| {
        custom
          .map(|c| c.sha256.as_str())
          .filter(|s| !s.trim().is_empty())
      })
      .or_else(|| builtin.map(|s| s.sha256))
      .unwrap_or("");
    let required_files: &[&str] = builtin.map(|s| s.required_files).unwrap_or(&[]);

    let config = ureq::Agent::config_builder()
      .timeout_connect(Some(Duration::from_secs(30)))
      .timeout_recv_response(Some(Duration::from_secs(30)))
      .timeout_per_read(Some(Duration::from_secs(60)))
      .build();
    let agent: ureq::Agent = config.into();

    preflight_download_url(&agent, url)?;

    let response = agent
      .get(url)
      .header(
        "User-Agent",
        concat!("kprompter/", env!("CARGO_PKG_VERSION")),
      )
      .call()
      .map_err(|err| ModelError::Http {
        url: url.to_string(),
        source: Box::new(err),
      })?;

    let total_bytes = response.body().content_length();
    let reader = response.into_body().into_reader();
    self.install_from_reader_with_meta(
      model_id,
      url,
      sha256,
      required_files,
      reader,
      total_bytes,
      on_progress,
    )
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

/// Validates that a model download URL uses HTTPS with a non-empty host and no whitespace/control chars.
pub fn validate_download_url(url: &str) -> Result<(), ModelError> {
  let trimmed = url.trim();
  let Some(rest) = trimmed.strip_prefix("https://") else {
    return Err(ModelError::InvalidUrl(
      trimmed.to_string(),
      "URL must start with https://".to_string(),
    ));
  };
  let host = rest.split(['/', '?', '#']).next().unwrap_or("");
  if host.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
    return Err(ModelError::InvalidUrl(
      trimmed.to_string(),
      "URL must contain a valid host without whitespace or control characters".to_string(),
    ));
  }
  Ok(())
}

fn preflight_download_url(agent: &ureq::Agent, url: &str) -> Result<(), ModelError> {
  let resp = match agent
    .head(url)
    .header(
      "User-Agent",
      concat!("kprompter/", env!("CARGO_PKG_VERSION")),
    )
    .call()
  {
    Ok(r) => r,
    Err(ureq::Error::StatusCode(405)) => return Ok(()),
    Err(err) => {
      return Err(ModelError::Http {
        url: url.to_string(),
        source: Box::new(err),
      });
    }
  };
  if let Some(ct) = resp
    .headers()
    .get("content-type")
    .and_then(|v| v.to_str().ok())
    && ct.to_ascii_lowercase().starts_with("text/html")
  {
    return Err(ModelError::InvalidUrl(
      url.to_string(),
      format!("server returned '{ct}' instead of a model archive"),
    ));
  }
  Ok(())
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

fn is_gz_url(url: &str) -> bool {
  let clean = url.split(['?', '#']).next().unwrap_or(url);
  clean.ends_with(".gz") && !is_tar_bz2_url(clean)
}

fn gzip_target_name(model_id: &str, url: &str) -> Result<PathBuf, ModelError> {
  let clean = url.split(['?', '#']).next().unwrap_or(url);
  let raw_name = clean
    .rsplit('/')
    .next()
    .filter(|s| !s.is_empty())
    .unwrap_or("model.tzf.gz");
  let stripped = raw_name.strip_suffix(".gz").unwrap_or(raw_name);
  let rel = sanitize_archive_rel_path(Path::new(stripped))?;
  if rel.as_os_str().is_empty() {
    return Err(ModelError::InvalidModelId(model_id.to_string()));
  }
  Ok(rel)
}

fn decompress_gzip_file(src: &Path, dst: &Path) -> io::Result<()> {
  let file = fs::File::open(src)?;
  let mut decoder = flate2::read::GzDecoder::new(file);
  let mut out = fs::File::create(dst)?;
  io::copy(&mut decoder, &mut out)?;
  out.flush()
}

fn single_file_target_name_from_meta(
  model_id: &str,
  url: &str,
  required_files: &[&str],
) -> Result<PathBuf, ModelError> {
  if required_files.len() == 1 && !required_files[0].contains('*') {
    let rel = sanitize_archive_rel_path(Path::new(required_files[0]))?;
    if !rel.as_os_str().is_empty() {
      return Ok(rel);
    }
  }
  let clean = url.split(['?', '#']).next().unwrap_or(url);
  let name = clean
    .rsplit('/')
    .next()
    .filter(|s| !s.is_empty())
    .unwrap_or("model.onnx");
  let rel = sanitize_archive_rel_path(Path::new(name))?;
  if rel.as_os_str().is_empty() {
    return Err(ModelError::InvalidModelId(model_id.to_string()));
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

fn matches_role_name(name: &str, role_prefix: &str) -> bool {
  name.starts_with(role_prefix) || name.contains(&format!("-{role_prefix}"))
}

fn is_tokens_filename(name: &str) -> bool {
  name == "tokens.txt" || name.ends_with("-tokens.txt")
}

fn resolve_role_onnx(files: &[PathBuf], role_prefix: &str) -> Option<PathBuf> {
  let find_with_suffix = |suffix: &str| {
    files
      .iter()
      .find(|p| {
        p.file_name()
          .and_then(|n| n.to_str())
          .is_some_and(|name| matches_role_name(name, role_prefix) && name.ends_with(suffix))
      })
      .cloned()
  };
  find_with_suffix(".int8.onnx").or_else(|| find_with_suffix(".onnx"))
}

fn find_spec_or_role_onnx(
  spec: Option<&ModelSpec>,
  asr_dir: &Path,
  top_files: &[PathBuf],
  role_prefix: &str,
) -> Option<PathBuf> {
  if let Some(spec) = spec {
    for req in spec.required_files {
      if let Some(found) = find_required_file(asr_dir, req) {
        let name = found
          .file_name()
          .and_then(|n| n.to_str())
          .unwrap_or_default();
        if matches_role_name(name, role_prefix) && name.ends_with(".onnx") {
          return Some(found);
        }
      }
    }
  }
  resolve_role_onnx(top_files, role_prefix)
}

fn find_tokens_file(
  spec: Option<&ModelSpec>,
  asr_dir: &Path,
  top_files: &[PathBuf],
) -> Option<PathBuf> {
  if let Some(spec) = spec {
    for req in spec.required_files {
      if let Some(found) = find_required_file(asr_dir, req)
        && found
          .file_name()
          .and_then(|n| n.to_str())
          .is_some_and(is_tokens_filename)
      {
        return Some(found);
      }
    }
  }
  top_files
    .iter()
    .find(|p| {
      p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_tokens_filename)
    })
    .cloned()
}

fn resolve_asr_files(
  asr_model_id: &str,
  arch: AsrArchitecture,
  spec: Option<&ModelSpec>,
  asr_dir: &Path,
  top_files: &[PathBuf],
) -> Result<AsrModelFiles, ModelError> {
  if arch == AsrArchitecture::TinyAsr {
    let from_spec = spec.and_then(|s| {
      s.required_files
        .iter()
        .find_map(|req| find_required_file(asr_dir, req))
    });
    let model_tzf = from_spec
      .or_else(|| {
        top_files
          .iter()
          .find(|p| p.extension().and_then(|e| e.to_str()) == Some("tzf"))
          .cloned()
      })
      .ok_or_else(|| {
        ModelError::MissingRequiredFile(asr_model_id.to_string(), "*.tzf".to_string())
      })?;
    return Ok(AsrModelFiles::TinyAsr { model_tzf });
  }

  let req_onnx = |role: &str| {
    find_spec_or_role_onnx(spec, asr_dir, top_files, role).ok_or_else(|| {
      ModelError::MissingRequiredFile(asr_model_id.to_string(), format!("{role}*.onnx"))
    })
  };
  let tokens_txt = find_tokens_file(spec, asr_dir, top_files).ok_or_else(|| {
    ModelError::MissingRequiredFile(asr_model_id.to_string(), "tokens.txt".to_string())
  })?;

  match arch {
    AsrArchitecture::OnlineTransducer => Ok(AsrModelFiles::OnlineTransducer {
      encoder_onnx: req_onnx("encoder")?,
      decoder_onnx: req_onnx("decoder")?,
      joiner_onnx: req_onnx("joiner")?,
      tokens_txt,
    }),
    AsrArchitecture::OfflineTransducer => Ok(AsrModelFiles::OfflineTransducer {
      encoder_onnx: req_onnx("encoder")?,
      decoder_onnx: req_onnx("decoder")?,
      joiner_onnx: req_onnx("joiner")?,
      tokens_txt,
    }),
    AsrArchitecture::OfflineWhisper => Ok(AsrModelFiles::OfflineWhisper {
      encoder_onnx: req_onnx("encoder")?,
      decoder_onnx: req_onnx("decoder")?,
      tokens_txt,
    }),
    AsrArchitecture::OfflineMoonshine => Ok(AsrModelFiles::OfflineMoonshine {
      preprocessor_onnx: req_onnx("preprocess")?,
      encoder_onnx: req_onnx("encode")?,
      uncached_decoder_onnx: req_onnx("uncached_decode")?,
      cached_decoder_onnx: req_onnx("cached_decode")?,
      tokens_txt,
    }),
    AsrArchitecture::TinyAsr => unreachable!("handled above"),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "kprompter_models_test_{name}_{}",
      std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
  }

  fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"stub").unwrap();
  }

  #[test]
  fn resolve_asr_files_handles_transducer_whisper_moonshine_and_missing() {
    let dir = temp_dir("arch_resolve");
    for f in [
      "encoder.int8.onnx",
      "decoder.int8.onnx",
      "joiner.int8.onnx",
      "tokens.txt",
    ] {
      touch(&dir.join(f));
    }
    let files = list_top_level_files(&dir).unwrap();
    assert!(matches!(
      resolve_asr_files("t", AsrArchitecture::OnlineTransducer, None, &dir, &files).unwrap(),
      AsrModelFiles::OnlineTransducer { .. }
    ));

    // Whisper succeeds without joiner, including sherpa-onnx `tiny.en-*` filenames.
    let wdir = temp_dir("arch_whisper");
    for f in [
      "tiny.en-encoder.int8.onnx",
      "tiny.en-decoder.int8.onnx",
      "tiny.en-tokens.txt",
    ] {
      touch(&wdir.join(f));
    }
    let wfiles = list_top_level_files(&wdir).unwrap();
    let wspec = ModelManager::find_spec("whisper-tiny-en").expect("whisper-tiny-en in registry");
    assert!(matches!(
      resolve_asr_files(
        "whisper-tiny-en",
        AsrArchitecture::OfflineWhisper,
        Some(wspec),
        &wdir,
        &wfiles,
      )
      .unwrap(),
      AsrModelFiles::OfflineWhisper { .. }
    ));
    assert!(ModelManager::find_spec("parakeet-tdt-0.6b-v3-int8").is_some());
    assert!(ModelManager::find_spec("moonshine-tiny-en-int8").is_some());

    // Transducer without joiner reports joiner*.onnx missing.
    let err =
      resolve_asr_files("w", AsrArchitecture::OnlineTransducer, None, &wdir, &wfiles).unwrap_err();
    assert!(err.to_string().contains("joiner*.onnx"), "{err}");

    // Moonshine resolves its 4 ONNX files + tokens.txt.
    let mdir = temp_dir("arch_moonshine");
    for f in [
      "preprocess.onnx",
      "encode.int8.onnx",
      "uncached_decode.int8.onnx",
      "cached_decode.int8.onnx",
      "tokens.txt",
    ] {
      touch(&mdir.join(f));
    }
    let mfiles = list_top_level_files(&mdir).unwrap();
    assert!(matches!(
      resolve_asr_files("m", AsrArchitecture::OfflineMoonshine, None, &mdir, &mfiles).unwrap(),
      AsrModelFiles::OfflineMoonshine { .. }
    ));

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&wdir);
    let _ = fs::remove_dir_all(&mdir);
  }

  #[test]
  fn validate_download_url_enforces_https_and_host() {
    assert!(validate_download_url("https://example.com/model.tar.bz2").is_ok());
    assert!(validate_download_url("http://example.com/model.tar.bz2").is_err());
    assert!(validate_download_url("https:///no-host").is_err());
    assert!(validate_download_url("https://example.com/a b").is_err());
    assert_eq!(
      AsrArchitecture::from_config_str("offline_whisper"),
      Some(AsrArchitecture::OfflineWhisper)
    );
  }

  #[test]
  fn resolve_voice_sync_paths_honors_custom_model_architecture() {
    let dir = temp_dir("custom_arch");
    let mgr = ModelManager::new(dir.clone());
    touch(&dir.join("silero-vad/silero_vad.onnx"));
    let custom_dir = dir.join("my-whisper");
    for f in [
      "tiny.en-encoder.int8.onnx",
      "tiny.en-decoder.int8.onnx",
      "tiny.en-tokens.txt",
    ] {
      touch(&custom_dir.join(f));
    }
    let custom = [CustomModelConfig {
      id: "my-whisper".to_string(),
      display_name: "My Whisper".to_string(),
      url: "https://example.com/my-whisper.tar.bz2".to_string(),
      architecture: "offline_whisper".to_string(),
      language: SpeechLanguage::English,
      sha256: String::new(),
    }];
    let paths = mgr
      .resolve_voice_sync_paths_with_custom("my-whisper", &custom)
      .unwrap();
    assert!(matches!(paths.asr, AsrModelFiles::OfflineWhisper { .. }));
    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn tinyasr_resolves_tzf_and_installs_gzip_model() {
    use std::io::Write as _;
    let dir = temp_dir("tinyasr_gz");
    let mgr = ModelManager::new(dir.clone());
    let spec = ModelManager::find_spec("tinyasr-en-es-it-pt").expect("tinyasr in registry");
    assert_eq!(
      AsrArchitecture::from_config_str("tinyasr"),
      Some(AsrArchitecture::TinyAsr)
    );

    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(b"stub-tzf-bytes").unwrap();
    let gz = enc.finish().unwrap();

    mgr
      .install_from_reader(spec, &gz[..], Some(gz.len() as u64), |_| {})
      .unwrap();
    assert!(dir.join("tinyasr-en-es-it-pt/en-es-it-pt.tzf").is_file());

    touch(&dir.join("silero-vad/silero_vad.onnx"));
    let paths = mgr.resolve_voice_sync_paths("tinyasr-en-es-it-pt").unwrap();
    assert!(matches!(paths.asr, AsrModelFiles::TinyAsr { .. }));
    let _ = fs::remove_dir_all(&dir);
  }
}
