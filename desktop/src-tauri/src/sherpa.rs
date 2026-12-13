//! Native offline `sherpa-onnx` C-API engine for Vibe.
//!
//! Enables Vibe to run modern ONNX Chinese/dialect and multilingual ASR models
//! (such as Xiaohongshu's `FireRedASR2-AED` + CT-Transformer punctuation and
//! Alibaba's `SenseVoiceSmall`) directly from `.sherpa` JSON manifests inside
//! the models folder, with zero Python dependency and full coexistence alongside
//! Vibe's existing `vibe-server` (Whisper/GGUF) sidecar.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_float, c_void};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use eyre::{bail, eyre, Context, Result};
use serde::{Deserialize, Serialize};
use tauri::Emitter;

use crate::cmd::{transcribe::FfmpegOptions, ui::set_progress_bar, TranscribeOptions};
use crate::error::LogError;
use crate::server::{ModelCapabilities, ModelMetadata};
use crate::transcript::{Segment, Transcript};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

const SAMPLE_RATE: i32 = 16000;
const VAD_WINDOW_SIZE: i32 = 512;

/// Returns `true` when `path` points to a `.sherpa` JSON model manifest.
pub fn is_sherpa_model_path<P: AsRef<Path>>(path: P) -> bool {
    path.as_ref()
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sherpa"))
}

/// JSON descriptor placed directly in `models/` (e.g. `firered-asr2-aed-zh.sherpa`).
///
/// Relative paths inside the manifest resolve against the manifest's parent directory
/// (`models/`), so portable bundles keep working even when moved to any folder.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SherpaModelManifest {
    #[serde(default = "default_version")]
    pub version: u32,
    pub id: String,
    pub name: String,
    /// Supported engines: `"fire_red_asr"`, `"fire_red_asr_ctc"`, `"sense_voice"`, `"paraformer"`, `"transducer"`.
    pub engine: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub encoder: Option<String>,
    #[serde(default)]
    pub decoder: Option<String>,
    #[serde(default)]
    pub joiner: Option<String>,
    pub tokens: String,
    #[serde(default)]
    pub vad: Option<String>,
    #[serde(default)]
    pub punctuation: Option<String>,
    #[serde(default)]
    pub diarize_segmentation: Option<String>,
    #[serde(default)]
    pub diarize_embedding: Option<String>,
    #[serde(default = "default_true")]
    pub use_itn: bool,
    #[serde(default)]
    pub default_language: Option<String>,
    #[serde(default)]
    pub languages: Option<Vec<String>>,
    #[serde(default)]
    pub num_threads: Option<i32>,
}

fn default_version() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

impl SherpaModelManifest {
    pub fn load(manifest_path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(manifest_path)
            .with_context(|| format!("Failed to read sherpa model manifest {}", manifest_path.display()))?;
        let manifest: Self = serde_json::from_str(&content)
            .with_context(|| format!("Failed to parse sherpa model manifest {}", manifest_path.display()))?;
        if manifest.version != 1 {
            bail!(
                "Unsupported sherpa model manifest version {} in {}",
                manifest.version,
                manifest_path.display()
            );
        }
        Ok(manifest)
    }

    pub fn resolve_rel(&self, manifest_path: &Path, rel: &str) -> PathBuf {
        let p = PathBuf::from(rel);
        if p.is_absolute() {
            p
        } else {
            manifest_path.parent().unwrap_or_else(|| Path::new(".")).join(p)
        }
    }

    /// Return all files that must exist and be non-empty for this manifest to be valid.
    pub fn required_files(&self, manifest_path: &Path) -> Result<Vec<(&'static str, PathBuf)>> {
        let mut files = Vec::new();
        files.push(("tokens", self.resolve_rel(manifest_path, &self.tokens)));
        match self.engine.as_str() {
            "fire_red_asr" => {
                let enc = self
                    .encoder
                    .as_deref()
                    .ok_or_else(|| eyre!("fire_red_asr manifest missing `encoder`"))?;
                let dec = self
                    .decoder
                    .as_deref()
                    .ok_or_else(|| eyre!("fire_red_asr manifest missing `decoder`"))?;
                files.push(("encoder", self.resolve_rel(manifest_path, enc)));
                files.push(("decoder", self.resolve_rel(manifest_path, dec)));
            }
            "sense_voice" | "fire_red_asr_ctc" | "paraformer" => {
                let model = self
                    .model
                    .as_deref()
                    .ok_or_else(|| eyre!("{} manifest missing `model`", self.engine))?;
                files.push(("model", self.resolve_rel(manifest_path, model)));
            }
            "transducer" => {
                let enc = self
                    .encoder
                    .as_deref()
                    .ok_or_else(|| eyre!("transducer manifest missing `encoder`"))?;
                let dec = self
                    .decoder
                    .as_deref()
                    .ok_or_else(|| eyre!("transducer manifest missing `decoder`"))?;
                let joiner = self
                    .joiner
                    .as_deref()
                    .ok_or_else(|| eyre!("transducer manifest missing `joiner`"))?;
                files.push(("encoder", self.resolve_rel(manifest_path, enc)));
                files.push(("decoder", self.resolve_rel(manifest_path, dec)));
                files.push(("joiner", self.resolve_rel(manifest_path, joiner)));
            }
            other => bail!("Unsupported sherpa engine `{other}`"),
        }
        if let Some(vad) = self.vad.as_deref().filter(|s| !s.trim().is_empty()) {
            files.push(("vad", self.resolve_rel(manifest_path, vad)));
        }
        if let Some(punct) = self.punctuation.as_deref().filter(|s| !s.trim().is_empty()) {
            files.push(("punctuation", self.resolve_rel(manifest_path, punct)));
        }
        Ok(files)
    }

    pub fn capabilities(&self) -> ModelCapabilities {
        let languages = self.languages.clone().unwrap_or_else(|| match self.engine.as_str() {
            "sense_voice" => vec![
                "zh".to_string(),
                "yue".to_string(),
                "en".to_string(),
                "ja".to_string(),
                "ko".to_string(),
            ],
            _ => vec!["zh".to_string(), "en".to_string()],
        });
        ModelCapabilities {
            engine: format!("sherpa-{}", self.engine),
            // Sherpa handles its own Silero VAD internally; do not ask the frontend to download ggml-silero.
            requires_vad: false,
            languages,
            language_detection: true,
            streaming: false,
            translation: false,
            timestamps: true,
            text_prompts: false,
        }
    }
}

/// Validate a `.sherpa` manifest and verify that every referenced model asset exists and is non-empty.
pub fn validate_manifest_file(path: &Path) -> Result<()> {
    let manifest = SherpaModelManifest::load(path)?;
    for (label, asset) in manifest.required_files(path)? {
        let meta = std::fs::metadata(&asset)
            .with_context(|| format!("Sherpa model asset `{label}` is missing: {}", asset.display()))?;
        if !meta.is_file() || meta.len() == 0 {
            bail!("Sherpa model asset `{label}` is empty or invalid: {}", asset.display());
        }
    }
    Ok(())
}

/// Build `ModelMetadata` directly from a `.sherpa` manifest without spawning `vibe-server`.
pub fn model_metadata(model_path: &str) -> Result<ModelMetadata> {
    let manifest = SherpaModelManifest::load(Path::new(model_path))?;
    Ok(ModelMetadata {
        format: "sherpa-onnx".to_string(),
        capabilities: manifest.capabilities(),
    })
}

/// Map Vibe language option into a SenseVoice language code (`auto`, `zh`, `yue`, `en`, `ja`, `ko`).
pub fn normalize_sense_voice_lang(lang: Option<&str>, default_lang: Option<&str>) -> String {
    let raw = lang
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| default_lang.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("auto");
    let lower = raw.to_ascii_lowercase();
    if lower == "auto" {
        "auto".to_string()
    } else if lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_") || lower == "chinese" {
        "zh".to_string()
    } else if lower == "yue" || lower == "cantonese" {
        "yue".to_string()
    } else if lower == "en" || lower.starts_with("en-") || lower == "english" {
        "en".to_string()
    } else if lower == "ja" || lower.starts_with("ja-") || lower == "japanese" {
        "ja".to_string()
    } else if lower == "ko" || lower.starts_with("ko-") || lower == "korean" {
        "ko".to_string()
    } else {
        "auto".to_string()
    }
}

fn default_num_threads(manifest_threads: Option<i32>, option_threads: Option<i32>) -> i32 {
    if let Some(t) = option_threads.filter(|&t| t > 0) {
        return t.min(16);
    }
    if let Some(t) = manifest_threads.filter(|&t| t > 0) {
        return t.min(16);
    }
    std::thread::available_parallelism()
        .map(|n| (n.get() as i32).clamp(2, 8))
        .unwrap_or(4)
}

// ============================================================================
// Exact C ABI structs matching `sherpa-onnx` v2.0.3 `c-api.h` (x86_64 MSVC)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxFeatureConfig {
    sample_rate: i32,
    feature_dim: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineTransducerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineParaformerModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineNemoEncDecCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineWhisperModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    task: *const c_char,
    tail_paddings: i32,
    enable_token_timestamps: i32,
    enable_segment_timestamps: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineCanaryModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    src_lang: *const c_char,
    tgt_lang: *const c_char,
    use_pnc: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineCohereTranscribeModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    use_punct: i32,
    use_itn: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineFireRedAsrModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineFireRedAsrCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineMoonshineModelConfig {
    preprocessor: *const c_char,
    encoder: *const c_char,
    uncached_decoder: *const c_char,
    cached_decoder: *const c_char,
    merged_decoder: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineTdnnModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineLMConfig {
    model: *const c_char,
    scale: c_float,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineSenseVoiceModelConfig {
    model: *const c_char,
    language: *const c_char,
    use_itn: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineDolphinModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineZipformerCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineWenetCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineOmnilingualAsrCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineMedAsrCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineFunASRNanoModelConfig {
    encoder_adaptor: *const c_char,
    llm: *const c_char,
    embedding: *const c_char,
    tokenizer: *const c_char,
    system_prompt: *const c_char,
    user_prompt: *const c_char,
    max_new_tokens: i32,
    temperature: c_float,
    top_p: c_float,
    seed: i32,
    language: *const c_char,
    itn: i32,
    hotwords: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineQwen3ASRModelConfig {
    conv_frontend: *const c_char,
    encoder: *const c_char,
    decoder: *const c_char,
    tokenizer: *const c_char,
    max_total_len: i32,
    max_new_tokens: i32,
    temperature: c_float,
    top_p: c_float,
    seed: i32,
    hotwords: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineModelConfig {
    transducer: SherpaOnnxOfflineTransducerModelConfig,
    paraformer: SherpaOnnxOfflineParaformerModelConfig,
    nemo_ctc: SherpaOnnxOfflineNemoEncDecCtcModelConfig,
    whisper: SherpaOnnxOfflineWhisperModelConfig,
    tdnn: SherpaOnnxOfflineTdnnModelConfig,
    tokens: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    telespeech_ctc: *const c_char,
    sense_voice: SherpaOnnxOfflineSenseVoiceModelConfig,
    moonshine: SherpaOnnxOfflineMoonshineModelConfig,
    fire_red_asr: SherpaOnnxOfflineFireRedAsrModelConfig,
    dolphin: SherpaOnnxOfflineDolphinModelConfig,
    zipformer_ctc: SherpaOnnxOfflineZipformerCtcModelConfig,
    canary: SherpaOnnxOfflineCanaryModelConfig,
    wenet_ctc: SherpaOnnxOfflineWenetCtcModelConfig,
    omnilingual: SherpaOnnxOfflineOmnilingualAsrCtcModelConfig,
    medasr: SherpaOnnxOfflineMedAsrCtcModelConfig,
    funasr_nano: SherpaOnnxOfflineFunASRNanoModelConfig,
    fire_red_asr_ctc: SherpaOnnxOfflineFireRedAsrCtcModelConfig,
    qwen3_asr: SherpaOnnxOfflineQwen3ASRModelConfig,
    cohere_transcribe: SherpaOnnxOfflineCohereTranscribeModelConfig,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxHomophoneReplacerConfig {
    dict_dir: *const c_char,
    lexicon: *const c_char,
    rule_fsts: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineCtcFstDecoderConfig {
    graph: *const c_char,
    max_active: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineRecognizerConfig {
    feat_config: SherpaOnnxFeatureConfig,
    model_config: SherpaOnnxOfflineModelConfig,
    lm_config: SherpaOnnxOfflineLMConfig,
    decoding_method: *const c_char,
    max_active_paths: i32,
    hotwords_file: *const c_char,
    hotwords_score: c_float,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: c_float,
    hr: SherpaOnnxHomophoneReplacerConfig,
    ctc_fst_decoder_config: SherpaOnnxOfflineCtcFstDecoderConfig,
}

#[repr(C)]
struct SherpaOnnxOfflineRecognizerResult {
    text: *const c_char,
    timestamps: *mut c_float,
    count: i32,
    tokens: *const c_char,
    tokens_arr: *const *const c_char,
    json: *const c_char,
    lang: *const c_char,
    emotion: *const c_char,
    event: *const c_char,
    durations: *mut c_float,
    ys_log_probs: *mut c_float,
    segment_timestamps: *const c_float,
    segment_durations: *const c_float,
    segment_texts: *const c_char,
    segment_texts_arr: *const *const c_char,
    segment_count: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxSileroVadModelConfig {
    model: *const c_char,
    threshold: c_float,
    min_silence_duration: c_float,
    min_speech_duration: c_float,
    window_size: i32,
    max_speech_duration: c_float,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxTenVadModelConfig {
    model: *const c_char,
    threshold: c_float,
    min_silence_duration: c_float,
    min_speech_duration: c_float,
    window_size: i32,
    max_speech_duration: c_float,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxVadModelConfig {
    silero_vad: SherpaOnnxSileroVadModelConfig,
    sample_rate: i32,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    ten_vad: SherpaOnnxTenVadModelConfig,
}

#[repr(C)]
struct SherpaOnnxSpeechSegment {
    start: i64,
    samples: *mut c_float,
    n: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflinePunctuationModelConfig {
    ct_transformer: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflinePunctuationConfig {
    model: SherpaOnnxOfflinePunctuationModelConfig,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineSpeakerSegmentationPyannoteModelConfig {
    model: *const c_char,
    window_shift_ratio: c_float,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineSpeakerSegmentationModelConfig {
    pyannote: SherpaOnnxOfflineSpeakerSegmentationPyannoteModelConfig,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxSpeakerEmbeddingExtractorConfig {
    model: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxFastClusteringConfig {
    num_clusters: i32,
    threshold: c_float,
    compute_confidence: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineSpeakerDiarizationConfig {
    segmentation: SherpaOnnxOfflineSpeakerSegmentationModelConfig,
    embedding: SherpaOnnxSpeakerEmbeddingExtractorConfig,
    clustering: SherpaOnnxFastClusteringConfig,
    min_duration_on: c_float,
    min_duration_off: c_float,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SherpaOnnxOfflineSpeakerDiarizationSegment {
    start: c_float,
    end: c_float,
    speaker: i32,
    confidence: c_float,
}

// ============================================================================
// Dynamic library binding (`sherpa-onnx-c-api.dll` / `.dylib` / `.so`)
// ============================================================================

type CreateOfflineRecognizerFn = unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizerConfig) -> *const c_void;
type DestroyOfflineRecognizerFn = unsafe extern "C" fn(*const c_void);
type CreateOfflineStreamFn = unsafe extern "C" fn(*const c_void) -> *const c_void;
type DestroyOfflineStreamFn = unsafe extern "C" fn(*const c_void);
type AcceptWaveformOfflineFn = unsafe extern "C" fn(*const c_void, i32, *const c_float, i32);
type DecodeOfflineStreamFn = unsafe extern "C" fn(*const c_void, *const c_void);
type GetOfflineStreamResultFn = unsafe extern "C" fn(*const c_void) -> *const SherpaOnnxOfflineRecognizerResult;
type DestroyOfflineRecognizerResultFn = unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizerResult);

type CreateVadFn = unsafe extern "C" fn(*const SherpaOnnxVadModelConfig, c_float) -> *const c_void;
type DestroyVadFn = unsafe extern "C" fn(*const c_void);
type VadAcceptWaveformFn = unsafe extern "C" fn(*const c_void, *const c_float, i32);
type VadEmptyFn = unsafe extern "C" fn(*const c_void) -> i32;
type VadFrontFn = unsafe extern "C" fn(*const c_void) -> *const SherpaOnnxSpeechSegment;
type VadPopFn = unsafe extern "C" fn(*const c_void);
type VadFlushFn = unsafe extern "C" fn(*const c_void);
type DestroySpeechSegmentFn = unsafe extern "C" fn(*const SherpaOnnxSpeechSegment);

type CreateOfflinePunctFn = unsafe extern "C" fn(*const SherpaOnnxOfflinePunctuationConfig) -> *const c_void;
type DestroyOfflinePunctFn = unsafe extern "C" fn(*const c_void);
type OfflinePunctAddFn = unsafe extern "C" fn(*const c_void, *const c_char) -> *const c_char;
type OfflinePunctFreeTextFn = unsafe extern "C" fn(*const c_char);

type CreateDiarizerFn = unsafe extern "C" fn(*const SherpaOnnxOfflineSpeakerDiarizationConfig) -> *const c_void;
type DestroyDiarizerFn = unsafe extern "C" fn(*const c_void);
type DiarizerProcessFn = unsafe extern "C" fn(*const c_void, *const c_float, i32) -> *const c_void;
type DiarizerNumSegmentsFn = unsafe extern "C" fn(*const c_void) -> i32;
type DiarizerSortByStartTimeFn =
    unsafe extern "C" fn(*const c_void) -> *const SherpaOnnxOfflineSpeakerDiarizationSegment;
type DiarizerDestroySegmentFn = unsafe extern "C" fn(*const SherpaOnnxOfflineSpeakerDiarizationSegment);
type DiarizerDestroyResultFn = unsafe extern "C" fn(*const c_void);

#[allow(dead_code)]
struct SherpaApi {
    create_offline_recognizer: CreateOfflineRecognizerFn,
    destroy_offline_recognizer: DestroyOfflineRecognizerFn,
    create_offline_stream: CreateOfflineStreamFn,
    destroy_offline_stream: DestroyOfflineStreamFn,
    accept_waveform_offline: AcceptWaveformOfflineFn,
    decode_offline_stream: DecodeOfflineStreamFn,
    get_offline_stream_result: GetOfflineStreamResultFn,
    destroy_offline_recognizer_result: DestroyOfflineRecognizerResultFn,
    create_vad: CreateVadFn,
    destroy_vad: DestroyVadFn,
    vad_accept_waveform: VadAcceptWaveformFn,
    vad_empty: VadEmptyFn,
    vad_front: VadFrontFn,
    vad_pop: VadPopFn,
    vad_flush: VadFlushFn,
    destroy_speech_segment: DestroySpeechSegmentFn,
    create_offline_punct: CreateOfflinePunctFn,
    destroy_offline_punct: DestroyOfflinePunctFn,
    offline_punct_add: OfflinePunctAddFn,
    offline_punct_free_text: OfflinePunctFreeTextFn,
    create_diarizer: CreateDiarizerFn,
    destroy_diarizer: DestroyDiarizerFn,
    diarizer_process: DiarizerProcessFn,
    diarizer_num_segments: DiarizerNumSegmentsFn,
    diarizer_sort_by_start_time: DiarizerSortByStartTimeFn,
    diarizer_destroy_segment: DiarizerDestroySegmentFn,
    diarizer_destroy_result: DiarizerDestroyResultFn,
}

unsafe impl Send for SherpaApi {}
unsafe impl Sync for SherpaApi {}

static SHERPA_API: OnceLock<std::result::Result<SherpaApi, String>> = OnceLock::new();

#[cfg(windows)]
fn candidate_dll_paths(resource_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(env_dir) = std::env::var("VIBE_SHERPA_DLL_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed).join("sherpa-onnx-c-api.dll"));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("sherpa").join("sherpa-onnx-c-api.dll"));
            candidates.push(dir.join("sherpa-onnx-c-api.dll"));
        }
    }
    if let Some(res) = resource_dir {
        candidates.push(res.join("sherpa").join("sherpa-onnx-c-api.dll"));
        candidates.push(res.join("sherpa-onnx-c-api.dll"));
    }
    candidates
}

#[cfg(windows)]
fn load_api_inner(resource_dir: Option<&Path>) -> std::result::Result<SherpaApi, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    };

    let candidates = candidate_dll_paths(resource_dir);
    let dll_path = candidates.iter().find(|p| p.is_file()).cloned().ok_or_else(|| {
        let searched = candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!("未找到 sherpa-onnx 运行库 (sherpa-onnx-c-api.dll)。已查找路径: {searched}")
    })?;

    let wide: Vec<u16> = dll_path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let module = unsafe {
        LoadLibraryExW(
            PCWSTR(wide.as_ptr()),
            None,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    }
    .map_err(|e| format!("无法加载 {}: {e}", dll_path.display()))?;

    unsafe fn sym<T: Copy>(module: windows::Win32::Foundation::HMODULE, name: &'static [u8]) -> std::result::Result<T, String> {
        let proc = GetProcAddress(module, PCSTR(name.as_ptr()))
            .ok_or_else(|| format!("sherpa-onnx-c-api.dll 缺少导出函数 {:?}", std::str::from_utf8(name)))?;
        Ok(std::mem::transmute_copy(&proc))
    }

    unsafe {
        Ok(SherpaApi {
            create_offline_recognizer: sym(module, b"SherpaOnnxCreateOfflineRecognizer\0")?,
            destroy_offline_recognizer: sym(module, b"SherpaOnnxDestroyOfflineRecognizer\0")?,
            create_offline_stream: sym(module, b"SherpaOnnxCreateOfflineStream\0")?,
            destroy_offline_stream: sym(module, b"SherpaOnnxDestroyOfflineStream\0")?,
            accept_waveform_offline: sym(module, b"SherpaOnnxAcceptWaveformOffline\0")?,
            decode_offline_stream: sym(module, b"SherpaOnnxDecodeOfflineStream\0")?,
            get_offline_stream_result: sym(module, b"SherpaOnnxGetOfflineStreamResult\0")?,
            destroy_offline_recognizer_result: sym(module, b"SherpaOnnxDestroyOfflineRecognizerResult\0")?,
            create_vad: sym(module, b"SherpaOnnxCreateVoiceActivityDetector\0")?,
            destroy_vad: sym(module, b"SherpaOnnxDestroyVoiceActivityDetector\0")?,
            vad_accept_waveform: sym(module, b"SherpaOnnxVoiceActivityDetectorAcceptWaveform\0")?,
            vad_empty: sym(module, b"SherpaOnnxVoiceActivityDetectorEmpty\0")?,
            vad_front: sym(module, b"SherpaOnnxVoiceActivityDetectorFront\0")?,
            vad_pop: sym(module, b"SherpaOnnxVoiceActivityDetectorPop\0")?,
            vad_flush: sym(module, b"SherpaOnnxVoiceActivityDetectorFlush\0")?,
            destroy_speech_segment: sym(module, b"SherpaOnnxDestroySpeechSegment\0")?,
            create_offline_punct: sym(module, b"SherpaOnnxCreateOfflinePunctuation\0")?,
            destroy_offline_punct: sym(module, b"SherpaOnnxDestroyOfflinePunctuation\0")?,
            offline_punct_add: sym(module, b"SherpaOfflinePunctuationAddPunct\0")?,
            offline_punct_free_text: sym(module, b"SherpaOfflinePunctuationFreeText\0")?,
            create_diarizer: sym(module, b"SherpaOnnxCreateOfflineSpeakerDiarization\0")?,
            destroy_diarizer: sym(module, b"SherpaOnnxDestroyOfflineSpeakerDiarization\0")?,
            diarizer_process: sym(module, b"SherpaOnnxOfflineSpeakerDiarizationProcess\0")?,
            diarizer_num_segments: sym(module, b"SherpaOnnxOfflineSpeakerDiarizationResultGetNumSegments\0")?,
            diarizer_sort_by_start_time: sym(module, b"SherpaOnnxOfflineSpeakerDiarizationResultSortByStartTime\0")?,
            diarizer_destroy_segment: sym(module, b"SherpaOnnxOfflineSpeakerDiarizationDestroySegment\0")?,
            diarizer_destroy_result: sym(module, b"SherpaOnnxOfflineSpeakerDiarizationDestroyResult\0")?,
        })
    }
}

#[cfg(unix)]
fn candidate_lib_paths(resource_dir: Option<&Path>) -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    const LIB_NAME: &str = "libsherpa-onnx-c-api.dylib";
    #[cfg(not(target_os = "macos"))]
    const LIB_NAME: &str = "libsherpa-onnx-c-api.so";

    let mut candidates = Vec::new();
    if let Ok(env_dir) = std::env::var("VIBE_SHERPA_DLL_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed).join(LIB_NAME));
        }
    }
    if let Some(res) = resource_dir {
        candidates.push(res.join("sherpa").join(LIB_NAME));
        candidates.push(res.join(LIB_NAME));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            #[cfg(target_os = "macos")]
            {
                candidates.push(dir.join("../Resources/sherpa").join(LIB_NAME));
                candidates.push(dir.join("../Resources").join(LIB_NAME));
                candidates.push(dir.join("../Frameworks/sherpa").join(LIB_NAME));
                candidates.push(dir.join("../Frameworks").join(LIB_NAME));
            }
            candidates.push(dir.join("sherpa").join(LIB_NAME));
            candidates.push(dir.join(LIB_NAME));
        }
    }
    candidates
}

#[cfg(unix)]
fn load_api_inner(resource_dir: Option<&Path>) -> std::result::Result<SherpaApi, String> {
    let candidates = candidate_lib_paths(resource_dir);
    let lib_path = candidates.iter().find(|p| p.is_file()).cloned().ok_or_else(|| {
        let searched = candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!("未找到 sherpa-onnx 运行库。已查找路径: {searched}")
    })?;

    let lib = unsafe { libloading::Library::new(&lib_path) }
        .map_err(|e| format!("无法加载 {}: {e}", lib_path.display()))?;

    unsafe fn sym<T: Copy>(lib: &libloading::Library, name: &'static [u8]) -> std::result::Result<T, String> {
        let symbol: libloading::Symbol<'_, T> = lib.get(name).map_err(|e| {
            format!(
                "sherpa-onnx 运行库缺少导出函数 {:?}: {e}",
                std::str::from_utf8(name)
            )
        })?;
        Ok(*symbol)
    }

    let api = unsafe {
        SherpaApi {
            create_offline_recognizer: sym(&lib, b"SherpaOnnxCreateOfflineRecognizer\0")?,
            destroy_offline_recognizer: sym(&lib, b"SherpaOnnxDestroyOfflineRecognizer\0")?,
            create_offline_stream: sym(&lib, b"SherpaOnnxCreateOfflineStream\0")?,
            destroy_offline_stream: sym(&lib, b"SherpaOnnxDestroyOfflineStream\0")?,
            accept_waveform_offline: sym(&lib, b"SherpaOnnxAcceptWaveformOffline\0")?,
            decode_offline_stream: sym(&lib, b"SherpaOnnxDecodeOfflineStream\0")?,
            get_offline_stream_result: sym(&lib, b"SherpaOnnxGetOfflineStreamResult\0")?,
            destroy_offline_recognizer_result: sym(&lib, b"SherpaOnnxDestroyOfflineRecognizerResult\0")?,
            create_vad: sym(&lib, b"SherpaOnnxCreateVoiceActivityDetector\0")?,
            destroy_vad: sym(&lib, b"SherpaOnnxDestroyVoiceActivityDetector\0")?,
            vad_accept_waveform: sym(&lib, b"SherpaOnnxVoiceActivityDetectorAcceptWaveform\0")?,
            vad_empty: sym(&lib, b"SherpaOnnxVoiceActivityDetectorEmpty\0")?,
            vad_front: sym(&lib, b"SherpaOnnxVoiceActivityDetectorFront\0")?,
            vad_pop: sym(&lib, b"SherpaOnnxVoiceActivityDetectorPop\0")?,
            vad_flush: sym(&lib, b"SherpaOnnxVoiceActivityDetectorFlush\0")?,
            destroy_speech_segment: sym(&lib, b"SherpaOnnxDestroySpeechSegment\0")?,
            create_offline_punct: sym(&lib, b"SherpaOnnxCreateOfflinePunctuation\0")?,
            destroy_offline_punct: sym(&lib, b"SherpaOnnxDestroyOfflinePunctuation\0")?,
            offline_punct_add: sym(&lib, b"SherpaOfflinePunctuationAddPunct\0")?,
            offline_punct_free_text: sym(&lib, b"SherpaOfflinePunctuationFreeText\0")?,
            create_diarizer: sym(&lib, b"SherpaOnnxCreateOfflineSpeakerDiarization\0")?,
            destroy_diarizer: sym(&lib, b"SherpaOnnxDestroyOfflineSpeakerDiarization\0")?,
            diarizer_process: sym(&lib, b"SherpaOnnxOfflineSpeakerDiarizationProcess\0")?,
            diarizer_num_segments: sym(&lib, b"SherpaOnnxOfflineSpeakerDiarizationResultGetNumSegments\0")?,
            diarizer_sort_by_start_time: sym(&lib, b"SherpaOnnxOfflineSpeakerDiarizationResultSortByStartTime\0")?,
            diarizer_destroy_segment: sym(&lib, b"SherpaOnnxOfflineSpeakerDiarizationDestroySegment\0")?,
            diarizer_destroy_result: sym(&lib, b"SherpaOnnxOfflineSpeakerDiarizationDestroyResult\0")?,
        }
    };
    // Keep the loaded shared library resident for the lifetime of the process so function pointers stay valid.
    std::mem::forget(lib);
    Ok(api)
}

#[cfg(not(any(windows, unix)))]
fn load_api_inner(_resource_dir: Option<&Path>) -> std::result::Result<SherpaApi, String> {
    Err("sherpa-onnx native runtime is unsupported on this platform".to_string())
}

fn get_api(resource_dir: Option<&Path>) -> Result<&'static SherpaApi> {
    let res = SHERPA_API.get_or_init(|| load_api_inner(resource_dir));
    match res {
        Ok(api) => Ok(api),
        Err(msg) => bail!("{msg}"),
    }
}

fn path_to_cstring(path: &Path) -> Result<CString> {
    let s = path
        .to_str()
        .ok_or_else(|| eyre!("Path contains invalid UTF-8: {}", path.display()))?;
    CString::new(s).with_context(|| format!("Path contains interior NUL byte: {s}"))
}

// ============================================================================
// Loaded Sherpa Session (cached in `ServerState`)
// ============================================================================

pub struct SherpaSession {
    api: &'static SherpaApi,
    pub model_path: String,
    pub manifest: SherpaModelManifest,
    pub manifest_path: PathBuf,
    recognizer: *const c_void,
    punctuation: Option<*const c_void>,
    diarizer: Option<*const c_void>,
    vad_path: Option<PathBuf>,
    diarize_models: Option<(PathBuf, PathBuf)>,
    active_threads: i32,
    active_sense_voice_lang: Option<String>,
}

// SAFETY: Access to `SherpaSession` is strictly serialized through a `Mutex`.
unsafe impl Send for SherpaSession {}

impl Drop for SherpaSession {
    fn drop(&mut self) {
        if !self.recognizer.is_null() {
            unsafe { (self.api.destroy_offline_recognizer)(self.recognizer) };
            self.recognizer = std::ptr::null();
        }
        if let Some(punct) = self.punctuation.take() {
            if !punct.is_null() {
                unsafe { (self.api.destroy_offline_punct)(punct) };
            }
        }
        if let Some(diar) = self.diarizer.take() {
            if !diar.is_null() {
                unsafe { (self.api.destroy_diarizer)(diar) };
            }
        }
    }
}

impl SherpaSession {
    pub fn load(model_path: &str, resource_dir: Option<&Path>, threads_override: Option<i32>) -> Result<Self> {
        let manifest_path = PathBuf::from(model_path);
        validate_manifest_file(&manifest_path)?;
        let manifest = SherpaModelManifest::load(&manifest_path)?;
        let api = get_api(resource_dir)?;
        let num_threads = default_num_threads(manifest.num_threads, threads_override);

        let sense_voice_lang = if manifest.engine == "sense_voice" {
            Some(normalize_sense_voice_lang(None, manifest.default_language.as_deref()))
        } else {
            None
        };

        let recognizer = create_recognizer(api, &manifest, &manifest_path, num_threads, sense_voice_lang.as_deref())?;

        let punctuation = if let Some(punct_rel) = manifest.punctuation.as_deref().filter(|s| !s.trim().is_empty()) {
            let punct_path = manifest.resolve_rel(&manifest_path, punct_rel);
            let handle = create_punctuation(api, &punct_path, num_threads.min(2))?;
            Some(handle)
        } else {
            None
        };

        let vad_path = manifest
            .vad
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|rel| manifest.resolve_rel(&manifest_path, rel));

        let diarize_models = resolve_diarize_models(&manifest, &manifest_path);

        Ok(Self {
            api,
            model_path: model_path.to_string(),
            manifest,
            manifest_path,
            recognizer,
            punctuation,
            diarizer: None,
            vad_path,
            diarize_models,
            active_threads: num_threads,
            active_sense_voice_lang: sense_voice_lang,
        })
    }

    fn ensure_runtime_options(&mut self, requested_lang: Option<&str>, requested_threads: Option<i32>) -> Result<()> {
        let target_threads = default_num_threads(self.manifest.num_threads, requested_threads);
        let target_sv_lang = if self.manifest.engine == "sense_voice" {
            Some(normalize_sense_voice_lang(
                requested_lang,
                self.manifest.default_language.as_deref(),
            ))
        } else {
            None
        };

        if target_threads == self.active_threads && target_sv_lang == self.active_sense_voice_lang {
            return Ok(());
        }

        tracing::info!(
            model = %self.manifest.id,
            threads = target_threads,
            lang = ?target_sv_lang,
            "recreating sherpa recognizer for updated runtime options"
        );
        let new_recognizer = create_recognizer(
            self.api,
            &self.manifest,
            &self.manifest_path,
            target_threads,
            target_sv_lang.as_deref(),
        )?;
        let old = std::mem::replace(&mut self.recognizer, new_recognizer);
        if !old.is_null() {
            unsafe { (self.api.destroy_offline_recognizer)(old) };
        }
        self.active_threads = target_threads;
        self.active_sense_voice_lang = target_sv_lang;
        Ok(())
    }

    fn decode_segment(&self, samples: &[f32]) -> Result<String> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        let stream = unsafe { (self.api.create_offline_stream)(self.recognizer) };
        if stream.is_null() {
            bail!("SherpaOnnxCreateOfflineStream returned NULL");
        }
        let result_text = (|| -> Result<String> {
            unsafe {
                (self.api.accept_waveform_offline)(stream, SAMPLE_RATE, samples.as_ptr(), samples.len() as i32);
                (self.api.decode_offline_stream)(self.recognizer, stream);
                let result_ptr = (self.api.get_offline_stream_result)(stream);
                if result_ptr.is_null() {
                    return Ok(String::new());
                }
                let text = if (*result_ptr).text.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr((*result_ptr).text).to_string_lossy().trim().to_string()
                };
                (self.api.destroy_offline_recognizer_result)(result_ptr);
                Ok(text)
            }
        })();
        unsafe { (self.api.destroy_offline_stream)(stream) };
        result_text
    }

    fn punctuate(&self, text: &str) -> String {
        let Some(punct) = self.punctuation else {
            return text.to_string();
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let Ok(c_text) = CString::new(trimmed) else {
            return trimmed.to_string();
        };
        unsafe {
            let out_ptr = (self.api.offline_punct_add)(punct, c_text.as_ptr());
            if out_ptr.is_null() {
                return trimmed.to_string();
            }
            let out = CStr::from_ptr(out_ptr).to_string_lossy().trim().to_string();
            (self.api.offline_punct_free_text)(out_ptr);
            if out.is_empty() {
                trimmed.to_string()
            } else {
                out
            }
        }
    }

    fn segment_with_vad(&self, samples: &[f32], abort: &AtomicBool) -> Result<Vec<(usize, Vec<f32>)>> {
        let Some(vad_path) = &self.vad_path else {
            return Ok(chunk_fixed(samples, (SAMPLE_RATE as usize) * 20));
        };

        let c_vad_model = path_to_cstring(vad_path)?;
        let c_provider = CString::new("cpu")?;
        let mut vad_cfg: SherpaOnnxVadModelConfig = unsafe { std::mem::zeroed() };
        vad_cfg.silero_vad.model = c_vad_model.as_ptr();
        vad_cfg.silero_vad.threshold = 0.5;
        vad_cfg.silero_vad.min_silence_duration = 0.5;
        vad_cfg.silero_vad.min_speech_duration = 0.25;
        vad_cfg.silero_vad.window_size = VAD_WINDOW_SIZE;
        vad_cfg.silero_vad.max_speech_duration = 20.0;
        vad_cfg.sample_rate = SAMPLE_RATE;
        vad_cfg.num_threads = 1;
        vad_cfg.provider = c_provider.as_ptr();
        vad_cfg.debug = 0;

        let vad = unsafe { (self.api.create_vad)(&vad_cfg, 60.0) };
        if vad.is_null() {
            bail!("Failed to initialize Silero VAD from {}", vad_path.display());
        }

        let mut segments: Vec<(usize, Vec<f32>)> = Vec::new();
        let window = VAD_WINDOW_SIZE as usize;
        let mut offset = 0usize;
        while offset < samples.len() {
            if abort.load(Ordering::Relaxed) {
                unsafe { (self.api.destroy_vad)(vad) };
                return Ok(Vec::new());
            }
            let end = (offset + window).min(samples.len());
            if end - offset == window {
                unsafe { (self.api.vad_accept_waveform)(vad, samples[offset..end].as_ptr(), window as i32) };
            } else {
                let mut padded = vec![0.0f32; window];
                padded[..end - offset].copy_from_slice(&samples[offset..end]);
                unsafe { (self.api.vad_accept_waveform)(vad, padded.as_ptr(), window as i32) };
            }
            offset = end;
            drain_vad_segments(self.api, vad, &mut segments);
        }
        unsafe {
            (self.api.vad_flush)(vad);
            drain_vad_segments(self.api, vad, &mut segments);
            (self.api.destroy_vad)(vad);
        }

        if segments.is_empty() && !samples.is_empty() {
            // Very short or quiet audio may fall below Silero VAD threshold; fallback cleanly.
            return Ok(chunk_fixed(samples, (SAMPLE_RATE as usize) * 20));
        }
        Ok(segments)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct DiarizedTurn {
    start_sec: f64,
    end_sec: f64,
    speaker: i32,
}

struct AudioChunk {
    start_sec: f64,
    end_sec: f64,
    samples: Vec<f32>,
    speaker: Option<i32>,
}

/// Filter micro-blips, drop short backchannel turns heavily subsumed by another speaker's
/// overlapping mono-channel turn (prevents duplicate transcription of the dominant speaker),
/// renumber speakers in chronological order of first appearance (0, 1, 2, ...),
/// and merge adjacent same-speaker turns separated by a brief pause so ASR + punctuation get full context.
fn normalize_diarized_turns(raw: &[DiarizedTurn]) -> Vec<DiarizedTurn> {
    if raw.is_empty() {
        return Vec::new();
    }
    let filtered: Vec<DiarizedTurn> = raw
        .iter()
        .filter(|t| t.end_sec > t.start_sec && (t.end_sec - t.start_sec) >= 0.25)
        .cloned()
        .collect();
    let source = if filtered.is_empty() { raw } else { &filtered[..] };

    // Remove short turns that are mostly overlapped by an earlier, longer turn of another speaker.
    let mut non_subsumed: Vec<DiarizedTurn> = Vec::with_capacity(source.len());
    for turn in source {
        let dur = (turn.end_sec - turn.start_sec).max(1e-6);
        let subsumed = non_subsumed.iter().any(|prev| {
            if prev.speaker == turn.speaker {
                return false;
            }
            let prev_dur = prev.end_sec - prev.start_sec;
            let overlap = (turn.end_sec.min(prev.end_sec) - turn.start_sec.max(prev.start_sec)).max(0.0);
            dur < 2.5 && prev_dur > dur && (overlap / dur) >= 0.65
        });
        if !subsumed {
            non_subsumed.push(turn.clone());
        }
    }

    let mut speaker_map: std::collections::HashMap<i32, i32> = std::collections::HashMap::new();
    let mut next_id = 0i32;
    let mut merged: Vec<DiarizedTurn> = Vec::with_capacity(non_subsumed.len());

    for mut turn in non_subsumed {
        let mapped = *speaker_map.entry(turn.speaker).or_insert_with(|| {
            let id = next_id;
            next_id += 1;
            id
        });
        turn.speaker = mapped;
        if let Some(last) = merged.last_mut() {
            let gap = turn.start_sec - last.end_sec;
            let combined_dur = turn.end_sec.max(last.end_sec) - last.start_sec;
            if last.speaker == mapped && gap <= 0.65 && combined_dur <= 22.0 {
                last.end_sec = last.end_sec.max(turn.end_sec);
                continue;
            }
            // Trim minor handoff overlap between consecutive different speakers so boundary words aren't duplicated.
            if last.speaker != mapped && turn.start_sec < last.end_sec {
                let mid = ((last.end_sec + turn.start_sec) * 0.5).clamp(last.start_sec, turn.end_sec);
                if mid - last.start_sec >= 0.20 && turn.end_sec - mid >= 0.20 {
                    last.end_sec = mid;
                    turn.start_sec = mid;
                }
            }
        }
        merged.push(turn);
    }
    merged
}

impl SherpaSession {
    fn ensure_diarizer(&mut self) -> Result<Option<*const c_void>> {
        if let Some(handle) = self.diarizer {
            return Ok(Some(handle));
        }
        let Some((seg_path, emb_path)) = &self.diarize_models else {
            return Ok(None);
        };
        if !seg_path.is_file() || !emb_path.is_file() {
            tracing::warn!(
                seg = %seg_path.display(),
                emb = %emb_path.display(),
                "sherpa diarization models missing; continuing without speaker labels"
            );
            return Ok(None);
        }
        let handle = create_diarizer(self.api, seg_path, emb_path, self.active_threads.clamp(1, 4))?;
        self.diarizer = Some(handle);
        Ok(Some(handle))
    }

    fn segment_with_diarizer(&mut self, samples: &[f32], abort: &AtomicBool) -> Result<Option<Vec<AudioChunk>>> {
        let Some(diarizer) = self.ensure_diarizer()? else {
            return Ok(None);
        };
        if samples.is_empty() || abort.load(Ordering::Relaxed) {
            return Ok(Some(Vec::new()));
        }

        let res_ptr = unsafe { (self.api.diarizer_process)(diarizer, samples.as_ptr(), samples.len() as i32) };
        if res_ptr.is_null() {
            tracing::warn!("SherpaOnnxOfflineSpeakerDiarizationProcess returned NULL; falling back to VAD");
            return Ok(None);
        }

        let raw_turns: Vec<DiarizedTurn> = unsafe {
            let num_segments = (self.api.diarizer_num_segments)(res_ptr).max(0) as usize;
            let mut turns = Vec::with_capacity(num_segments);
            if num_segments > 0 {
                let segs_ptr = (self.api.diarizer_sort_by_start_time)(res_ptr);
                if !segs_ptr.is_null() {
                    let segs = std::slice::from_raw_parts(segs_ptr, num_segments);
                    for s in segs {
                        turns.push(DiarizedTurn {
                            start_sec: (s.start as f64).max(0.0),
                            end_sec: (s.end as f64).max(0.0),
                            speaker: s.speaker,
                        });
                    }
                    (self.api.diarizer_destroy_segment)(segs_ptr);
                }
            }
            (self.api.diarizer_destroy_result)(res_ptr);
            turns
        };

        if abort.load(Ordering::Relaxed) {
            return Ok(Some(Vec::new()));
        }

        let turns = normalize_diarized_turns(&raw_turns);
        if turns.is_empty() {
            return Ok(None);
        }

        let pad_samples = (SAMPLE_RATE as f64 * 0.08).round() as usize;
        let mut chunks: Vec<AudioChunk> = Vec::with_capacity(turns.len());
        for turn in turns {
            let raw_start = ((turn.start_sec * SAMPLE_RATE as f64).round() as usize).min(samples.len());
            let raw_end = ((turn.end_sec * SAMPLE_RATE as f64).round() as usize).min(samples.len());
            if raw_end <= raw_start {
                continue;
            }
            let dur_sec = (raw_end - raw_start) as f64 / SAMPLE_RATE as f64;
            if dur_sec > 24.0 {
                // Keep ASR chunks within FireRedASR2 / SenseVoice's optimal window while preserving speaker ID.
                let sub_vad = self.segment_with_vad(&samples[raw_start..raw_end], abort)?;
                for (rel_start, sub_samples) in sub_vad {
                    let abs_start = raw_start + rel_start;
                    let abs_end = (abs_start + sub_samples.len()).min(samples.len());
                    chunks.push(AudioChunk {
                        start_sec: abs_start as f64 / SAMPLE_RATE as f64,
                        end_sec: abs_end as f64 / SAMPLE_RATE as f64,
                        samples: sub_samples,
                        speaker: Some(turn.speaker),
                    });
                }
            } else {
                let pad_start = raw_start.saturating_sub(pad_samples);
                let pad_end = (raw_end + pad_samples).min(samples.len());
                chunks.push(AudioChunk {
                    start_sec: turn.start_sec,
                    end_sec: turn.end_sec,
                    samples: samples[pad_start..pad_end].to_vec(),
                    speaker: Some(turn.speaker),
                });
            }
        }

        if chunks.is_empty() {
            Ok(None)
        } else {
            Ok(Some(chunks))
        }
    }

    /// Transcribe a 16 kHz mono f32 PCM slice, calling `on_segment` for each completed segment.
    #[allow(clippy::too_many_arguments)]
    pub fn transcribe_samples<S, F>(
        &mut self,
        samples: &[f32],
        lang: Option<&str>,
        n_threads: Option<i32>,
        force_simplified: bool,
        diarize: bool,
        abort: &AtomicBool,
        mut on_stage: S,
        mut on_segment: F,
    ) -> Result<Transcript>
    where
        S: FnMut(&str),
        F: FnMut(&Segment, f64),
    {
        let started = Instant::now();
        self.ensure_runtime_options(lang, n_threads)?;

        let mut used_diarizer = false;
        let chunks: Vec<AudioChunk> = if diarize && self.diarize_models.is_some() {
            on_stage("speakers");
            if let Some(diar_chunks) = self.segment_with_diarizer(samples, abort)? {
                used_diarizer = true;
                diar_chunks
            } else {
                self.segment_with_vad(samples, abort)?
                    .into_iter()
                    .map(|(start_sample, chunk_samples)| {
                        let end_sample = start_sample + chunk_samples.len();
                        AudioChunk {
                            start_sec: start_sample as f64 / SAMPLE_RATE as f64,
                            end_sec: end_sample as f64 / SAMPLE_RATE as f64,
                            samples: chunk_samples,
                            speaker: None,
                        }
                    })
                    .collect()
            }
        } else {
            self.segment_with_vad(samples, abort)?
                .into_iter()
                .map(|(start_sample, chunk_samples)| {
                    let end_sample = start_sample + chunk_samples.len();
                    AudioChunk {
                        start_sec: start_sample as f64 / SAMPLE_RATE as f64,
                        end_sec: end_sample as f64 / SAMPLE_RATE as f64,
                        samples: chunk_samples,
                        speaker: None,
                    }
                })
                .collect()
        };

        if abort.load(Ordering::Relaxed) {
            return Ok(Transcript {
                processing_time_sec: started.elapsed().as_secs(),
                segments: Vec::new(),
            });
        }

        on_stage("transcribing");
        let total_sec = (samples.len().max(1) as f64) / SAMPLE_RATE as f64;
        let mut segments = Vec::with_capacity(chunks.len());

        for chunk in chunks {
            if abort.load(Ordering::Relaxed) {
                break;
            }
            let raw_text = self.decode_segment(&chunk.samples)?;
            let trimmed = raw_text.trim();
            let ratio = (chunk.end_sec / total_sec).clamp(0.0, 1.0);
            let progress = if used_diarizer {
                (20.0 + ratio * 79.0).clamp(20.0, 99.0)
            } else {
                (ratio * 99.0).clamp(0.0, 99.0)
            };
            if trimmed.is_empty() {
                continue;
            }

            let mut text = self.punctuate(trimmed);
            let convert_lang = match lang {
                Some(l) if l.eq_ignore_ascii_case("yue") => Some("zh"),
                other => other,
            };
            if force_simplified && crate::zh_convert::should_convert_segment(convert_lang, &text) {
                text = crate::zh_convert::to_simplified(&text);
            }
            let segment = Segment::from_server(chunk.start_sec, chunk.end_sec, text, chunk.speaker, None);
            on_segment(&segment, progress);
            segments.push(segment);
        }

        Ok(Transcript {
            processing_time_sec: started.elapsed().as_secs(),
            segments,
        })
    }
}

fn drain_vad_segments(api: &SherpaApi, vad: *const c_void, out: &mut Vec<(usize, Vec<f32>)>) {
    unsafe {
        while (api.vad_empty)(vad) == 0 {
            let seg_ptr = (api.vad_front)(vad);
            if !seg_ptr.is_null() {
                let seg = &*seg_ptr;
                if seg.start >= 0 && seg.n > 0 && !seg.samples.is_null() {
                    let slice = std::slice::from_raw_parts(seg.samples, seg.n as usize);
                    out.push((seg.start as usize, slice.to_vec()));
                }
                (api.destroy_speech_segment)(seg_ptr);
            }
            (api.vad_pop)(vad);
        }
    }
}

fn chunk_fixed(samples: &[f32], chunk_len: usize) -> Vec<(usize, Vec<f32>)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < samples.len() {
        let end = (start + chunk_len).min(samples.len());
        out.push((start, samples[start..end].to_vec()));
        start = end;
    }
    out
}

fn create_recognizer(
    api: &SherpaApi,
    manifest: &SherpaModelManifest,
    manifest_path: &Path,
    num_threads: i32,
    sense_voice_lang: Option<&str>,
) -> Result<*const c_void> {
    // Keep all CStrings alive until `create_offline_recognizer` returns!
    let c_tokens = path_to_cstring(&manifest.resolve_rel(manifest_path, &manifest.tokens))?;
    let c_provider = CString::new("cpu")?;
    let c_decoding = CString::new("greedy_search")?;

    let mut cfg: SherpaOnnxOfflineRecognizerConfig = unsafe { std::mem::zeroed() };
    cfg.feat_config.sample_rate = SAMPLE_RATE;
    cfg.feat_config.feature_dim = 80;
    cfg.model_config.tokens = c_tokens.as_ptr();
    cfg.model_config.num_threads = num_threads;
    cfg.model_config.debug = 0;
    cfg.model_config.provider = c_provider.as_ptr();
    cfg.decoding_method = c_decoding.as_ptr();

    let mut owned_strings: Vec<CString> = Vec::new();
    let mut hold = |cs: CString| -> *const c_char {
        let ptr = cs.as_ptr();
        owned_strings.push(cs);
        ptr
    };

    match manifest.engine.as_str() {
        "fire_red_asr" => {
            let enc_path = manifest.resolve_rel(
                manifest_path,
                manifest
                    .encoder
                    .as_deref()
                    .ok_or_else(|| eyre!("fire_red_asr missing encoder"))?,
            );
            let dec_path = manifest.resolve_rel(
                manifest_path,
                manifest
                    .decoder
                    .as_deref()
                    .ok_or_else(|| eyre!("fire_red_asr missing decoder"))?,
            );
            cfg.model_config.fire_red_asr.encoder = hold(path_to_cstring(&enc_path)?);
            cfg.model_config.fire_red_asr.decoder = hold(path_to_cstring(&dec_path)?);
        }
        "fire_red_asr_ctc" => {
            let model_path = manifest.resolve_rel(
                manifest_path,
                manifest
                    .model
                    .as_deref()
                    .ok_or_else(|| eyre!("fire_red_asr_ctc missing model"))?,
            );
            cfg.model_config.fire_red_asr_ctc.model = hold(path_to_cstring(&model_path)?);
        }
        "sense_voice" => {
            let model_path = manifest.resolve_rel(
                manifest_path,
                manifest
                    .model
                    .as_deref()
                    .ok_or_else(|| eyre!("sense_voice missing model"))?,
            );
            let lang = sense_voice_lang.unwrap_or("auto");
            cfg.model_config.sense_voice.model = hold(path_to_cstring(&model_path)?);
            cfg.model_config.sense_voice.language = hold(CString::new(lang)?);
            cfg.model_config.sense_voice.use_itn = if manifest.use_itn { 1 } else { 0 };
        }
        "paraformer" => {
            let model_path = manifest.resolve_rel(
                manifest_path,
                manifest
                    .model
                    .as_deref()
                    .ok_or_else(|| eyre!("paraformer missing model"))?,
            );
            cfg.model_config.paraformer.model = hold(path_to_cstring(&model_path)?);
        }
        "transducer" => {
            let enc_path = manifest.resolve_rel(
                manifest_path,
                manifest
                    .encoder
                    .as_deref()
                    .ok_or_else(|| eyre!("transducer missing encoder"))?,
            );
            let dec_path = manifest.resolve_rel(
                manifest_path,
                manifest
                    .decoder
                    .as_deref()
                    .ok_or_else(|| eyre!("transducer missing decoder"))?,
            );
            let joiner_path = manifest.resolve_rel(
                manifest_path,
                manifest
                    .joiner
                    .as_deref()
                    .ok_or_else(|| eyre!("transducer missing joiner"))?,
            );
            cfg.model_config.transducer.encoder = hold(path_to_cstring(&enc_path)?);
            cfg.model_config.transducer.decoder = hold(path_to_cstring(&dec_path)?);
            cfg.model_config.transducer.joiner = hold(path_to_cstring(&joiner_path)?);
        }
        other => bail!("Unsupported sherpa engine `{other}`"),
    }

    let handle = unsafe { (api.create_offline_recognizer)(&cfg) };
    drop(owned_strings);
    if handle.is_null() {
        bail!(
            "Failed to initialize sherpa-onnx recognizer for `{}` ({})",
            manifest.id,
            manifest_path.display()
        );
    }
    Ok(handle)
}

fn create_punctuation(api: &SherpaApi, model_path: &Path, num_threads: i32) -> Result<*const c_void> {
    let c_model = path_to_cstring(model_path)?;
    let c_provider = CString::new("cpu")?;
    let cfg = SherpaOnnxOfflinePunctuationConfig {
        model: SherpaOnnxOfflinePunctuationModelConfig {
            ct_transformer: c_model.as_ptr(),
            num_threads: num_threads.max(1),
            debug: 0,
            provider: c_provider.as_ptr(),
        },
    };
    let handle = unsafe { (api.create_offline_punct)(&cfg) };
    if handle.is_null() {
        bail!("Failed to initialize CT-Transformer punctuation from {}", model_path.display());
    }
    Ok(handle)
}

fn resolve_diarize_models(manifest: &SherpaModelManifest, manifest_path: &Path) -> Option<(PathBuf, PathBuf)> {
    if let (Some(seg_rel), Some(emb_rel)) = (
        manifest.diarize_segmentation.as_deref().filter(|s| !s.trim().is_empty()),
        manifest.diarize_embedding.as_deref().filter(|s| !s.trim().is_empty()),
    ) {
        let seg = manifest.resolve_rel(manifest_path, seg_rel);
        let emb = manifest.resolve_rel(manifest_path, emb_rel);
        if seg.is_file() && emb.is_file() {
            return Some((seg, emb));
        }
    }
    // Auto-discover bundled diarization models inside `<models_dir>/sherpa/diarize/`
    let models_dir = manifest_path.parent()?;
    let diarize_dir = models_dir.join("sherpa").join("diarize");
    let seg_candidates = [
        diarize_dir.join("pyannote-segmentation-3-0.onnx"),
        diarize_dir.join("model.onnx"),
    ];
    let emb_candidates = [
        diarize_dir.join("3dspeaker_campplus_zh.onnx"),
        diarize_dir.join("3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx"),
    ];
    let seg = seg_candidates.into_iter().find(|p| p.is_file())?;
    let emb = emb_candidates.into_iter().find(|p| p.is_file())?;
    Some((seg, emb))
}

fn create_diarizer(api: &SherpaApi, seg_model: &Path, emb_model: &Path, num_threads: i32) -> Result<*const c_void> {
    let c_seg = path_to_cstring(seg_model)?;
    let c_emb = path_to_cstring(emb_model)?;
    let c_provider = CString::new("cpu")?;

    let cfg = SherpaOnnxOfflineSpeakerDiarizationConfig {
        segmentation: SherpaOnnxOfflineSpeakerSegmentationModelConfig {
            pyannote: SherpaOnnxOfflineSpeakerSegmentationPyannoteModelConfig {
                model: c_seg.as_ptr(),
                window_shift_ratio: 0.2,
            },
            num_threads: num_threads.max(1),
            debug: 0,
            provider: c_provider.as_ptr(),
        },
        embedding: SherpaOnnxSpeakerEmbeddingExtractorConfig {
            model: c_emb.as_ptr(),
            num_threads: num_threads.max(1),
            debug: 0,
            provider: c_provider.as_ptr(),
        },
        clustering: SherpaOnnxFastClusteringConfig {
            num_clusters: -1,
            threshold: 0.80,
            compute_confidence: 0,
        },
        min_duration_on: 0.25,
        min_duration_off: 0.4,
    };

    let handle = unsafe { (api.create_diarizer)(&cfg) };
    if handle.is_null() {
        bail!(
            "Failed to initialize sherpa speaker diarizer ({} + {})",
            seg_model.display(),
            emb_model.display()
        );
    }
    Ok(handle)
}

// ============================================================================
// Audio conversion via bundled ffmpeg + WAV PCM16 loader
// ============================================================================

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn read_ffmpeg_options_from_store(app_handle: &tauri::AppHandle) -> FfmpegOptions {
    let Ok(store) = crate::cmd::config::open_store(app_handle) else {
        return FfmpegOptions {
            normalize_loudness: false,
            custom_command: None,
        };
    };
    store
        .get("transcription.ffmpegOptions")
        .and_then(|value| serde_json::from_value::<FfmpegOptions>(value).ok())
        .unwrap_or(FfmpegOptions {
            normalize_loudness: false,
            custom_command: None,
        })
}

/// Convert any media file supported by ffmpeg into 16 kHz mono 16-bit PCM samples in `[-1.0, 1.0]`.
pub fn convert_audio_to_pcm16k(ffmpeg_path: &Path, audio_path: &Path, normalize_loudness: bool) -> Result<Vec<f32>> {
    let temp_wav = crate::ffmpeg::get_vibe_temp_folder()
        .join(format!("sherpa-{}.wav", crate::ffmpeg::random_string(12)));
    let _guard = TempFileGuard(temp_wav.clone());

    let mut args = vec![
        "-hide_banner".to_string(),
        "-nostdin".to_string(),
        "-y".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-i".to_string(),
        audio_path
            .to_str()
            .ok_or_else(|| eyre!("Audio path is not valid UTF-8"))?
            .to_string(),
    ];
    if normalize_loudness {
        args.push("-af".to_string());
        args.push("loudnorm=I=-16:TP=-1.5:LRA=11".to_string());
    }
    args.extend(
        [
            "-vn",
            "-ar",
            "16000",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            "-f",
            "wav",
        ]
        .map(String::from),
    );
    args.push(
        temp_wav
            .to_str()
            .ok_or_else(|| eyre!("Temp WAV path is not valid UTF-8"))?
            .to_string(),
    );

    let mut cmd = Command::new(ffmpeg_path);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd
        .output()
        .with_context(|| format!("Failed to launch ffmpeg at {}", ffmpeg_path.display()))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("音频解码失败 ({}): {}", output.status, err);
    }

    let wav_bytes = std::fs::read(&temp_wav).context("Failed to read converted 16 kHz WAV")?;
    decode_wav_pcm16_mono(&wav_bytes)
}

/// Decode a 16-bit PCM WAV byte slice into mono `f32` samples in `[-1.0, 1.0]`.
pub fn decode_wav_pcm16_mono(bytes: &[u8]) -> Result<Vec<f32>> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        bail!("Invalid WAV header");
    }
    let mut pos = 12usize;
    let mut data_slice: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        let end = (pos + chunk_size).min(bytes.len());
        if chunk_id == b"data" {
            data_slice = Some(&bytes[pos..end]);
            break;
        }
        // WAV chunks are padded to even byte boundaries.
        pos = end + (chunk_size & 1);
    }
    let data = data_slice.ok_or_else(|| eyre!("WAV file has no data chunk"))?;
    let sample_count = data.len() / 2;
    let mut samples = Vec::with_capacity(sample_count);
    for pair in data.chunks_exact(2) {
        let v = i16::from_le_bytes([pair[0], pair[1]]);
        samples.push(v as f32 / 32768.0);
    }
    Ok(samples)
}

/// High-level Tauri helper called from `cmd::transcribe::run_attempt`.
pub async fn transcribe_for_app(
    app_handle: &tauri::AppHandle,
    session_arc: std::sync::Arc<std::sync::Mutex<SherpaSession>>,
    options: &TranscribeOptions,
    force_simplified: bool,
    abort: std::sync::Arc<AtomicBool>,
) -> Result<Transcript> {
    let ffmpeg_path = crate::ffmpeg::recording_ffmpeg_path(app_handle)
        .ok_or_else(|| eyre!("未找到内置音频解码器 (ffmpeg)"))?;
    let ffmpeg_opts = read_ffmpeg_options_from_store(app_handle);
    let audio_path = PathBuf::from(&options.path);
    let lang = options.lang.clone();
    let n_threads = options.n_threads;
    let diarize = options.diarize_model.as_deref().is_some_and(|s| !s.trim().is_empty());
    let app = app_handle.clone();

    app.emit_to("main", "transcribe_stage", "preparing").log_error();
    let _ = set_progress_bar(&app, Some(0.0));

    let transcript = tokio::task::spawn_blocking(move || -> Result<Transcript> {
        let samples = convert_audio_to_pcm16k(&ffmpeg_path, &audio_path, ffmpeg_opts.normalize_loudness)?;
        if abort.load(Ordering::Relaxed) {
            return Ok(Transcript {
                processing_time_sec: 0,
                segments: Vec::new(),
            });
        }

        let mut session = session_arc
            .lock()
            .map_err(|_| eyre!("sherpa engine lock poisoned"))?;
        session.transcribe_samples(
            &samples,
            lang.as_deref(),
            n_threads,
            force_simplified,
            diarize,
            &abort,
            |stage| {
                app.emit_to("main", "transcribe_stage", stage).log_error();
                if stage == "speakers" {
                    app.emit_to("main", "transcribe_progress", 5i32).log_error();
                    let _ = set_progress_bar(&app, Some(5.0));
                }
            },
            |segment, progress| {
                app.emit_to("main", "new_segment", segment.clone()).log_error();
                app.emit_to("main", "transcribe_progress", progress.round() as i32)
                    .log_error();
                let _ = set_progress_bar(&app, Some(progress));
            },
        )
    })
    .await
    .context("sherpa transcription worker panicked")??;

    let _ = set_progress_bar(app_handle, None);
    Ok(transcript)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn c_abi_layouts_match_sherpa_onnx_v2_0_3() {
        assert_eq!(size_of::<SherpaOnnxOfflineRecognizerConfig>(), 624);
        assert_eq!(size_of::<SherpaOnnxOfflineModelConfig>(), 504);
        assert_eq!(size_of::<SherpaOnnxOfflineWhisperModelConfig>(), 48);
        assert_eq!(size_of::<SherpaOnnxOfflineFunASRNanoModelConfig>(), 88);
        assert_eq!(size_of::<SherpaOnnxOfflineQwen3ASRModelConfig>(), 64);
        assert_eq!(size_of::<SherpaOnnxOfflineCohereTranscribeModelConfig>(), 32);
        assert_eq!(size_of::<SherpaOnnxOfflineSenseVoiceModelConfig>(), 24);
        assert_eq!(size_of::<SherpaOnnxOfflineFireRedAsrModelConfig>(), 16);
        assert_eq!(size_of::<SherpaOnnxVadModelConfig>(), 88);
        assert_eq!(size_of::<SherpaOnnxSileroVadModelConfig>(), 32);
        assert_eq!(size_of::<SherpaOnnxSpeechSegment>(), 24);
        assert_eq!(size_of::<SherpaOnnxOfflineRecognizerResult>(), 128);
        assert_eq!(size_of::<SherpaOnnxOfflinePunctuationConfig>(), 24);
        assert_eq!(size_of::<SherpaOnnxOfflineSpeakerSegmentationPyannoteModelConfig>(), 16);
        assert_eq!(size_of::<SherpaOnnxOfflineSpeakerSegmentationModelConfig>(), 32);
        assert_eq!(size_of::<SherpaOnnxSpeakerEmbeddingExtractorConfig>(), 24);
        assert_eq!(size_of::<SherpaOnnxFastClusteringConfig>(), 12);
        assert_eq!(size_of::<SherpaOnnxOfflineSpeakerDiarizationConfig>(), 80);
        assert_eq!(size_of::<SherpaOnnxOfflineSpeakerDiarizationSegment>(), 16);

        assert_eq!(offset_of!(SherpaOnnxOfflineSpeakerDiarizationConfig, embedding), 32);
        assert_eq!(offset_of!(SherpaOnnxOfflineSpeakerDiarizationConfig, clustering), 56);
        assert_eq!(offset_of!(SherpaOnnxOfflineSpeakerDiarizationConfig, min_duration_on), 68);
        assert_eq!(offset_of!(SherpaOnnxOfflineSpeakerDiarizationConfig, min_duration_off), 72);
        assert_eq!(offset_of!(SherpaOnnxOfflineSpeakerDiarizationSegment, speaker), 8);

        assert_eq!(offset_of!(SherpaOnnxOfflineModelConfig, tokens), 96);
        assert_eq!(offset_of!(SherpaOnnxOfflineModelConfig, sense_voice), 152);
        assert_eq!(offset_of!(SherpaOnnxOfflineModelConfig, fire_red_asr), 216);
        assert_eq!(offset_of!(SherpaOnnxOfflineModelConfig, qwen3_asr), 408);
        assert_eq!(offset_of!(SherpaOnnxOfflineModelConfig, cohere_transcribe), 472);
        assert_eq!(
            offset_of!(SherpaOnnxOfflineRecognizerConfig, ctc_fst_decoder_config),
            608
        );
    }

    #[test]
    fn normalizes_diarized_turns_chronologically_and_merges_brief_same_speaker_gaps() {
        let raw = vec![
            DiarizedTurn { start_sec: 0.25, end_sec: 1.00, speaker: 3 },
            DiarizedTurn { start_sec: 1.05, end_sec: 1.15, speaker: 2 }, // < 0.25s blip -> filtered
            DiarizedTurn { start_sec: 1.20, end_sec: 5.00, speaker: 1 },
            DiarizedTurn { start_sec: 2.00, end_sec: 2.80, speaker: 3 }, // short overlap inside spk 1 -> dropped
            DiarizedTurn { start_sec: 5.30, end_sec: 7.00, speaker: 1 }, // same speaker, gap 0.30s -> merged
            DiarizedTurn { start_sec: 6.80, end_sec: 9.00, speaker: 3 }, // brief handoff overlap -> trimmed at midpoint 6.90
        ];
        let norm = normalize_diarized_turns(&raw);
        assert_eq!(norm.len(), 3);
        assert_eq!(norm[0], DiarizedTurn { start_sec: 0.25, end_sec: 1.00, speaker: 0 });
        assert_eq!(norm[1], DiarizedTurn { start_sec: 1.20, end_sec: 6.90, speaker: 1 });
        assert_eq!(norm[2], DiarizedTurn { start_sec: 6.90, end_sec: 9.00, speaker: 0 });
    }

    #[test]
    fn recognizes_sherpa_extension_case_insensitively() {
        assert!(is_sherpa_model_path("models/firered-asr2-aed-zh.sherpa"));
        assert!(is_sherpa_model_path("C:\\Vibe\\models\\TEST.SHERPA"));
        assert!(!is_sherpa_model_path("models/ggml-small.bin"));
        assert!(!is_sherpa_model_path("models/model.gguf"));
    }

    #[test]
    fn sense_voice_language_normalization_handles_variants() {
        assert_eq!(normalize_sense_voice_lang(Some("zh-CN"), None), "zh");
        assert_eq!(normalize_sense_voice_lang(Some("zh"), None), "zh");
        assert_eq!(normalize_sense_voice_lang(Some("yue"), None), "yue");
        assert_eq!(normalize_sense_voice_lang(Some("en-US"), None), "en");
        assert_eq!(normalize_sense_voice_lang(Some("ja"), None), "ja");
        assert_eq!(normalize_sense_voice_lang(Some("ko"), None), "ko");
        assert_eq!(normalize_sense_voice_lang(Some("auto"), Some("zh")), "auto");
        assert_eq!(normalize_sense_voice_lang(None, Some("zh")), "zh");
        assert_eq!(normalize_sense_voice_lang(Some("fr"), None), "auto");
    }

    #[test]
    fn validates_manifest_and_detects_missing_assets() {
        let dir = std::env::temp_dir().join(format!("vibe-sherpa-test-{}", crate::ffmpeg::random_string(8)));
        let sub = dir.join("sherpa").join("sv");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("model.int8.onnx"), b"fake-onnx").unwrap();
        std::fs::write(sub.join("tokens.txt"), b"a 0\n").unwrap();

        let manifest_path = dir.join("sensevoice-small.sherpa");
        std::fs::write(
            &manifest_path,
            r#"{
                "version": 1,
                "id": "sensevoice-small",
                "name": "SenseVoiceSmall",
                "engine": "sense_voice",
                "model": "sherpa/sv/model.int8.onnx",
                "tokens": "sherpa/sv/tokens.txt",
                "use_itn": true
            }"#,
        )
        .unwrap();

        assert!(validate_manifest_file(&manifest_path).is_ok());
        let meta = model_metadata(manifest_path.to_str().unwrap()).unwrap();
        assert_eq!(meta.format, "sherpa-onnx");
        assert_eq!(meta.capabilities.engine, "sherpa-sense_voice");
        assert!(!meta.capabilities.requires_vad);
        assert!(meta.capabilities.timestamps);
        assert!(meta.capabilities.languages.contains(&"yue".to_string()));

        // Missing asset fails validation clearly.
        std::fs::remove_file(sub.join("tokens.txt")).unwrap();
        assert!(validate_manifest_file(&manifest_path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_wav_pcm16_with_extra_list_chunk() {
        // Construct a minimal RIFF WAVE with a LIST metadata chunk before data.
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&0u32.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 1, 0, 0x80, 0x3e, 0, 0, 0, 0x7d, 0, 0, 2, 0, 16, 0]);
        wav.extend_from_slice(b"LIST");
        wav.extend_from_slice(&5u32.to_le_bytes());
        wav.extend_from_slice(b"12345\0"); // odd length + 1 pad byte
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&16384i16.to_le_bytes());
        wav.extend_from_slice(&(-16384i16).to_le_bytes());
        let riff_size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_size.to_le_bytes());

        let samples = decode_wav_pcm16_mono(&wav).unwrap();
        assert_eq!(samples.len(), 2);
        assert!((samples[0] - 0.5).abs() < 1e-4);
        assert!((samples[1] + 0.5).abs() < 1e-4);
    }

    #[test]
    #[ignore = "cross-platform live smoke test requiring sherpa-onnx native library, ffmpeg, and bundled models"]
    fn live_smoke_test_sherpa_engine() {
        let manifest_path = std::env::var("VIBE_TEST_SHERPA_MANIFEST").expect("VIBE_TEST_SHERPA_MANIFEST");
        let audio_path = std::env::var("VIBE_TEST_AUDIO_PATH").expect("VIBE_TEST_AUDIO_PATH");
        let ffmpeg_path = std::env::var("VIBE_TEST_FFMPEG_PATH").expect("VIBE_TEST_FFMPEG_PATH");
        let lang = std::env::var("VIBE_TEST_LANG").ok();
        let diarize = std::env::var("VIBE_TEST_DIARIZE").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

        let samples = convert_audio_to_pcm16k(Path::new(&ffmpeg_path), Path::new(&audio_path), false).unwrap();
        assert!(samples.len() > 16000, "expected >1s audio, got {} samples", samples.len());

        let mut session = SherpaSession::load(&manifest_path, None, Some(4)).unwrap();
        let abort = AtomicBool::new(false);
        let mut streamed = 0usize;
        let transcript = session
            .transcribe_samples(
                &samples,
                lang.as_deref(),
                Some(4),
                true,
                diarize,
                &abort,
                |stage| println!("[stage] {stage}"),
                |seg, progress| {
                    streamed += 1;
                    assert!(seg.stop >= seg.start);
                    assert!((0.0..=100.0).contains(&progress));
                    if diarize {
                        assert!(seg.speaker.is_some(), "expected speaker label on diarized segment");
                    }
                },
            )
            .unwrap();

        assert!(streamed > 0, "expected at least one streamed segment");
        assert_eq!(streamed, transcript.segments.len());
        let joined: String = transcript
            .segments
            .iter()
            .map(|s| match s.speaker {
                Some(spk) => format!("[{:02}:{:02} 说话人 {}] {}", s.start / 6000, (s.start / 100) % 60, spk + 1, s.text),
                None => format!("[{:02}:{:02}] {}", s.start / 6000, (s.start / 100) % 60, s.text),
            })
            .collect::<Vec<_>>()
            .join("\n");
        println!(
            "=== LIVE SHERPA SMOKE TEST ({}, diarize={}, {}s) ===\n{}",
            session.manifest.id, diarize, transcript.processing_time_sec, joined
        );
        assert!(!joined.trim().is_empty(), "transcript should not be blank");
    }

    #[test]
    #[ignore = "live integration test requiring local sherpa-onnx DLLs and models"]
    fn live_end_to_end_firered_and_sensevoice_on_chongqing_audio() {
        let manifest_path = std::env::var("VIBE_TEST_SHERPA_MANIFEST").expect("VIBE_TEST_SHERPA_MANIFEST");
        let audio_path = std::env::var("VIBE_TEST_AUDIO_PATH").expect("VIBE_TEST_AUDIO_PATH");
        let ffmpeg_path = std::env::var("VIBE_TEST_FFMPEG_PATH").expect("VIBE_TEST_FFMPEG_PATH");
        let lang = std::env::var("VIBE_TEST_LANG").ok();
        let diarize = std::env::var("VIBE_TEST_DIARIZE").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

        let samples = convert_audio_to_pcm16k(Path::new(&ffmpeg_path), Path::new(&audio_path), false).unwrap();
        assert!(samples.len() > 16000 * 10, "expected >10s audio, got {}", samples.len());

        let mut session = SherpaSession::load(&manifest_path, None, Some(4)).unwrap();
        let abort = AtomicBool::new(false);
        let mut streamed = 0usize;
        let transcript = session
            .transcribe_samples(
                &samples,
                lang.as_deref(),
                Some(4),
                true,
                diarize,
                &abort,
                |stage| println!("[stage] {stage}"),
                |seg, progress| {
                    streamed += 1;
                    assert!(seg.stop >= seg.start);
                    assert!((0.0..=100.0).contains(&progress));
                    if diarize {
                        assert!(seg.speaker.is_some(), "expected speaker label on diarized segment");
                    }
                },
            )
            .unwrap();

        assert!(streamed > 0, "expected streamed segments");
        assert_eq!(streamed, transcript.segments.len());
        let joined: String = transcript
            .segments
            .iter()
            .map(|s| match s.speaker {
                Some(spk) => format!("[{:02}:{:02} 说话人 {}] {}", s.start / 6000, (s.start / 100) % 60, spk + 1, s.text),
                None => format!("[{:02}:{:02}] {}", s.start / 6000, (s.start / 100) % 60, s.text),
            })
            .collect::<Vec<_>>()
            .join("\n");
        println!(
            "=== LIVE RUST SHERPA TRANSCRIPT ({}, diarize={}, {}s) ===\n{}",
            session.manifest.id, diarize, transcript.processing_time_sec, joined
        );
        if diarize {
            let distinct: std::collections::HashSet<i32> = transcript.segments.iter().filter_map(|s| s.speaker).collect();
            assert!(distinct.len() >= 2, "expected >=2 speakers, got {:?}", distinct);
        } else {
            assert!(joined.contains("最大化"), "missing expected keyword in transcript: {joined}");
        }
    }
}
