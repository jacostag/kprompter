use std::io::Write as _;
use std::path::PathBuf;

use bzip2::Compression;
use bzip2::write::BzEncoder;
use kprompter::config::SpeechLanguage;
use kprompter::speech::{
  AsrModelFiles, DownloadProgress, DownloadStage, ModelError, ModelKind, ModelManager, ModelSpec,
  sha256_hex,
};

fn test_dir(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!(
    "kprompter_model_test_{name}_{}",
    std::process::id()
  ));
  let _ = std::fs::remove_dir_all(&dir);
  dir
}

fn build_tar_bz2(entries: &[(&str, &[u8])]) -> Vec<u8> {
  let mut encoder = BzEncoder::new(Vec::new(), Compression::fast());
  {
    let mut builder = tar::Builder::new(&mut encoder);
    for (path, data) in entries {
      let mut header = tar::Header::new_gnu();
      header.set_size(data.len() as u64);
      header.set_mode(0o644);
      header.set_cksum();
      builder.append_data(&mut header, path, *data).unwrap();
    }
    builder.finish().unwrap();
  }
  encoder.finish().unwrap()
}

fn build_tar_bz2_with_raw_path(raw_path: &str, data: &[u8]) -> Vec<u8> {
  let mut encoder = BzEncoder::new(Vec::new(), Compression::fast());
  {
    let mut builder = tar::Builder::new(&mut encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    // Write path bytes directly into the header name field so tar::Builder doesn't reject `..` or `/`.
    let bytes = raw_path.as_bytes();
    let name_field = header.as_old_mut();
    let copy_len = bytes.len().min(name_field.name.len());
    name_field.name[..copy_len].copy_from_slice(&bytes[..copy_len]);
    header.set_cksum();
    builder.append(&header, data).unwrap();
    builder.finish().unwrap();
  }
  encoder.finish().unwrap()
}

fn build_tar_bz2_with_symlink(link_path: &str, target: &str) -> Vec<u8> {
  let mut encoder = BzEncoder::new(Vec::new(), Compression::fast());
  {
    let mut builder = tar::Builder::new(&mut encoder);
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    builder.append_link(&mut header, link_path, target).unwrap();
    builder.finish().unwrap();
  }
  encoder.finish().unwrap()
}

#[test]
fn registry_contains_silero_vad_and_english_default_plus_additional_language() {
  let reg = ModelManager::registry();
  let vad = reg
    .iter()
    .find(|m| m.id == "silero-vad" && m.kind == ModelKind::Vad)
    .expect("registry must contain silero-vad");
  assert!(
    vad
      .url
      .starts_with("https://raw.githubusercontent.com/snakers4/silero-vad/")
  );
  assert_eq!(vad.required_files, &["silero_vad.onnx"]);

  let en = reg
    .iter()
    .find(|m| m.id == "zipformer-en-int8" && m.language == SpeechLanguage::English)
    .expect("registry must contain default zipformer-en-int8");
  assert_eq!(en.kind, ModelKind::StreamingAsr);
  assert!(en.url.ends_with(".tar.bz2"));

  assert!(
    reg
      .iter()
      .any(|m| m.kind == ModelKind::StreamingAsr && m.language == SpeechLanguage::Spanish)
  );
  assert!(
    reg
      .iter()
      .any(|m| m.kind == ModelKind::StreamingAsr && m.language != SpeechLanguage::English)
  );
}

#[test]
fn install_from_reader_verifies_sha256_and_cleans_part_on_mismatch() {
  let dir = test_dir("sha");
  let mgr = ModelManager::new(dir.clone());
  let payload = b"fake-onnx-model-bytes";
  let good_sha = sha256_hex(payload);

  let bad_spec = ModelSpec {
    id: "test-vad",
    display_name: "Test VAD",
    kind: ModelKind::Vad,
    architecture: None,
    language: SpeechLanguage::Multilingual,
    url: "https://example.invalid/silero_vad.onnx",
    sha256: "0000000000000000000000000000000000000000000000000000000000000000",
    approx_size_mb: 1,
    required_files: &["silero_vad.onnx"],
  };
  let err = mgr.install_from_reader(&bad_spec, &payload[..], Some(payload.len() as u64), |_| {});
  assert!(matches!(err, Err(ModelError::ChecksumMismatch { .. })));
  assert!(
    !dir.join("test-vad.part").exists(),
    "corrupt .part must be deleted"
  );

  let good_spec = ModelSpec {
    sha256: Box::leak(good_sha.into_boxed_str()),
    ..bad_spec
  };
  let installed = mgr
    .install_from_reader(&good_spec, &payload[..], Some(payload.len() as u64), |_| {})
    .unwrap();
  assert!(installed.join("silero_vad.onnx").exists());
  assert!(installed.join("manifest.sha256").exists());

  // Review Focus #4: a subsequent failed install must NOT overwrite the existing valid model.
  let corrupt_payload = b"corrupted-override-attempt";
  let err2 = mgr.install_from_reader(
    &good_spec,
    &corrupt_payload[..],
    Some(corrupt_payload.len() as u64),
    |_| {},
  );
  assert!(matches!(err2, Err(ModelError::ChecksumMismatch { .. })));
  assert!(!dir.join("test-vad.part").exists());
  assert_eq!(
    std::fs::read(installed.join("silero_vad.onnx")).unwrap(),
    payload
  );
  assert!(mgr.verify_installed("test-vad").unwrap());

  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_from_reader_extracts_tar_bz2_flattens_top_dir_and_verifies_manifest() {
  let dir = test_dir("tar_extract");
  let mgr = ModelManager::new(dir.clone());
  let en_spec = ModelManager::find_spec("zipformer-en-int8").unwrap();
  let top = "sherpa-onnx-streaming-zipformer-en-2023-06-26";
  let archive = build_tar_bz2(&[
    (
      &format!("{top}/encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx"),
      b"encoder-bytes",
    ),
    (
      &format!("{top}/decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx"),
      b"decoder-bytes",
    ),
    (
      &format!("{top}/joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx"),
      b"joiner-bytes",
    ),
    (&format!("{top}/tokens.txt"), b"<blk> 0\na 1\n"),
    (&format!("{top}/test_wavs/0.wav"), b"RIFF"),
  ]);
  let archive_sha = sha256_hex(&archive);
  let pinned_spec = ModelSpec {
    sha256: Box::leak(archive_sha.into_boxed_str()),
    ..*en_spec
  };

  let mut events: Vec<DownloadProgress> = Vec::new();
  let installed = mgr
    .install_from_reader(
      &pinned_spec,
      &archive[..],
      Some(archive.len() as u64),
      |p| events.push(p),
    )
    .unwrap();

  assert_eq!(installed, dir.join("zipformer-en-int8"));
  assert!(
    installed
      .join("encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx")
      .is_file()
  );
  assert!(installed.join("tokens.txt").is_file());
  assert!(installed.join("test_wavs/0.wav").is_file());
  assert!(!installed.join(top).exists(), "top dir must be flattened");
  assert!(!dir.join("zipformer-en-int8.part").exists());
  assert!(!dir.join("zipformer-en-int8.staging").exists());
  assert!(mgr.is_installed("zipformer-en-int8"));
  assert!(mgr.verify_installed("zipformer-en-int8").unwrap());

  assert!(events.iter().any(|e| e.stage == DownloadStage::Downloading));
  assert!(events.iter().any(|e| e.stage == DownloadStage::Verifying));
  assert!(events.iter().any(|e| e.stage == DownloadStage::Extracting));
  assert_eq!(
    events.last().map(|e| e.stage),
    Some(DownloadStage::Completed)
  );

  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_from_reader_rejects_traversal_and_symlink_entries_and_missing_required_files() {
  let dir = test_dir("tar_security");
  let mgr = ModelManager::new(dir.clone());
  let en_spec = ModelManager::find_spec("zipformer-en-int8").unwrap();
  let unpinned = ModelSpec {
    sha256: "",
    ..*en_spec
  };

  let traversal = build_tar_bz2_with_raw_path("../outside.txt", b"pwned");
  let err = mgr.install_from_reader(&unpinned, &traversal[..], None, |_| {});
  assert!(matches!(err, Err(ModelError::UnsafeArchiveEntry(_))));
  assert!(!dir.join("outside.txt").exists());
  assert!(!dir.join("zipformer-en-int8.staging").exists());

  let abs_path = build_tar_bz2_with_raw_path("/tmp/kprompter_abs_escape.txt", b"pwned");
  let err = mgr.install_from_reader(&unpinned, &abs_path[..], None, |_| {});
  assert!(matches!(err, Err(ModelError::UnsafeArchiveEntry(_))));
  assert!(!std::path::Path::new("/tmp/kprompter_abs_escape.txt").exists());

  let symlink = build_tar_bz2_with_symlink("tokens.txt", "/etc/passwd");
  let err = mgr.install_from_reader(&unpinned, &symlink[..], None, |_| {});
  assert!(matches!(err, Err(ModelError::UnsafeArchiveEntry(_))));

  let incomplete = build_tar_bz2(&[("encoder.onnx", b"only-encoder")]);
  let err = mgr.install_from_reader(&unpinned, &incomplete[..], None, |_| {});
  assert!(matches!(err, Err(ModelError::MissingRequiredFile(_, _))));
  assert!(!dir.join("zipformer-en-int8").exists());

  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn verify_installed_detects_disk_corruption_and_missing_manifest() {
  let dir = test_dir("verify_corrupt");
  let mgr = ModelManager::new(dir.clone());
  let vad_spec = ModelManager::find_spec("silero-vad").unwrap();
  let payload = b"valid-silero-vad-weights";
  let installed = mgr
    .install_from_reader(vad_spec, &payload[..], Some(payload.len() as u64), |_| {})
    .unwrap();
  assert!(mgr.verify_installed("silero-vad").unwrap());

  // Corrupt weights on disk
  let mut file = std::fs::OpenOptions::new()
    .write(true)
    .open(installed.join("silero_vad.onnx"))
    .unwrap();
  file.write_all(b"X").unwrap();
  drop(file);
  assert!(!mgr.verify_installed("silero-vad").unwrap());

  // Missing manifest also fails verification cleanly
  std::fs::remove_file(installed.join("manifest.sha256")).unwrap();
  assert!(!mgr.verify_installed("silero-vad").unwrap());

  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_model_returns_clear_not_installed_error() {
  let dir = test_dir("missing");
  let mgr = ModelManager::new(dir.clone());
  assert!(matches!(
    mgr.resolve_voice_sync_paths("zipformer-en-int8"),
    Err(ModelError::NotInstalled(_))
  ));
  assert!(matches!(
    mgr.verify_installed("zipformer-en-int8"),
    Err(ModelError::NotInstalled(_))
  ));
  assert!(matches!(
    mgr.verify_installed("nonexistent-model"),
    Err(ModelError::UnknownModel(_))
  ));
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolve_voice_sync_paths_resolves_vad_and_asr_models_and_remove_cleans_up() {
  let dir = test_dir("resolve_and_remove");
  let mgr = ModelManager::new(dir.clone());

  // Install ASR first without VAD -> clear NotInstalled("silero-vad")
  let en_spec = ModelManager::find_spec("zipformer-en-int8").unwrap();
  let en_archive = build_tar_bz2(&[
    ("encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx", b"enc"),
    ("decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx", b"dec"),
    ("joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx", b"joi"),
    ("tokens.txt", b"<blk> 0\n"),
  ]);
  mgr
    .install_from_reader(en_spec, &en_archive[..], None, |_| {})
    .unwrap();
  assert!(matches!(
    mgr.resolve_voice_sync_paths("zipformer-en-int8"),
    Err(ModelError::NotInstalled(ref id)) if id == "silero-vad"
  ));

  // Now install Silero VAD
  let vad_spec = ModelManager::find_spec("silero-vad").unwrap();
  mgr
    .install_from_reader(vad_spec, &b"vad"[..], None, |_| {})
    .unwrap();

  let paths = mgr.resolve_voice_sync_paths("zipformer-en-int8").unwrap();
  assert_eq!(paths.vad_onnx, dir.join("silero-vad/silero_vad.onnx"));
  let AsrModelFiles::OnlineTransducer {
    encoder_onnx,
    decoder_onnx,
    joiner_onnx,
    tokens_txt,
  } = paths.asr
  else {
    panic!("expected OnlineTransducer");
  };
  assert_eq!(
    encoder_onnx,
    dir.join("zipformer-en-int8/encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx")
  );
  assert_eq!(
    decoder_onnx,
    dir.join("zipformer-en-int8/decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx")
  );
  assert_eq!(
    joiner_onnx,
    dir.join("zipformer-en-int8/joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx")
  );
  assert_eq!(tokens_txt, dir.join("zipformer-en-int8/tokens.txt"));

  // Also test Spanish non-int8 archive resolution
  let es_spec = ModelManager::find_spec("zipformer-es-kroko").unwrap();
  let es_archive = build_tar_bz2(&[
    ("sherpa-es/encoder.onnx", b"es-enc"),
    ("sherpa-es/decoder.onnx", b"es-dec"),
    ("sherpa-es/joiner.onnx", b"es-joi"),
    ("sherpa-es/tokens.txt", b"<blk> 0\n"),
  ]);
  mgr
    .install_from_reader(es_spec, &es_archive[..], None, |_| {})
    .unwrap();
  let es_paths = mgr.resolve_voice_sync_paths("zipformer-es-kroko").unwrap();
  let AsrModelFiles::OnlineTransducer { encoder_onnx, .. } = es_paths.asr else {
    panic!("expected OnlineTransducer");
  };
  assert_eq!(encoder_onnx, dir.join("zipformer-es-kroko/encoder.onnx"));

  // Remove model cleanly and validate bad ids
  mgr.remove_model("zipformer-en-int8").unwrap();
  assert!(!mgr.is_installed("zipformer-en-int8"));
  assert!(matches!(
    mgr.remove_model("zipformer-en-int8"),
    Err(ModelError::NotInstalled(_))
  ));
  assert!(matches!(
    mgr.remove_model("../escape"),
    Err(ModelError::InvalidModelId(_))
  ));

  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolve_voice_sync_paths_prefers_int8_and_handles_glob_filenames() {
  let dir = test_dir("glob_resolve");
  let mgr = ModelManager::new(dir.clone());

  let vad_spec = ModelManager::find_spec("silero-vad").unwrap();
  mgr
    .install_from_reader(vad_spec, &b"vad"[..], None, |_| {})
    .unwrap();

  let custom_dir = dir.join("custom-zipformer");
  std::fs::create_dir_all(&custom_dir).unwrap();
  std::fs::write(custom_dir.join("encoder-v2.onnx"), b"fp32").unwrap();
  std::fs::write(custom_dir.join("encoder-v2.int8.onnx"), b"int8").unwrap();
  std::fs::write(custom_dir.join("decoder-v2.onnx"), b"dec").unwrap();
  std::fs::write(custom_dir.join("joiner-v2.int8.onnx"), b"joi").unwrap();
  std::fs::write(custom_dir.join("tokens.txt"), b"<blk> 0\n").unwrap();

  let paths = mgr.resolve_voice_sync_paths("custom-zipformer").unwrap();
  let AsrModelFiles::OnlineTransducer {
    encoder_onnx,
    decoder_onnx,
    joiner_onnx,
    tokens_txt,
  } = paths.asr
  else {
    panic!("expected OnlineTransducer");
  };
  assert_eq!(encoder_onnx, custom_dir.join("encoder-v2.int8.onnx"));
  assert_eq!(decoder_onnx, custom_dir.join("decoder-v2.onnx"));
  assert_eq!(joiner_onnx, custom_dir.join("joiner-v2.int8.onnx"));
  assert_eq!(tokens_txt, custom_dir.join("tokens.txt"));

  // VAD model id cannot be passed as an ASR model id
  assert!(matches!(
    mgr.resolve_voice_sync_paths("silero-vad"),
    Err(ModelError::InvalidModelId(_))
  ));

  let _ = std::fs::remove_dir_all(&dir);
}
