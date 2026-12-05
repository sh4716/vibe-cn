//! Local LAN HTTP server for Phone Handoff.
//!
//! Replaces the overseas GitHub Pages WASM + iroh relay flow with a zero-dependency,
//! 100% local Wi-Fi server embedded directly inside `Vibe.exe`:
//! - Serves a self-contained Simplified Chinese mobile web UI (`phone_ui.html`) in < 10 ms.
//! - Uses the exact same revocable device-credential store (`handoff::devices`).
//! - Streams uploaded phone recordings/call audio straight to Vibe's active model
//!   (both native `sherpa-onnx` FireRedASR2/SenseVoice and `vibe-server` Whisper),
//!   streaming NDJSON segments live back to the phone and persisting to Desktop Recents.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use eyre::{Context, Result};
use futures_util::StreamExt;
use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use super::devices;
use super::protocol::{
    HandoffActivity, HandoffCompletion, HandoffEvent, MAX_AUDIO_BYTES, PHASE_LOADING_MODEL, PHASE_TRANSCRIBING,
};
use super::transcribe::model_settings;
use crate::error::LogError;
use crate::server::ServerEvent;
use crate::transcript::Segment;

const PHONE_UI_HTML: &str = include_str!("phone_ui.html");
const PHONE_TRANSCRIPT_NAME: &str = "手机录音";
const MAX_SMALL_JSON_BYTES: usize = 64 * 1024;
const VAD_MODEL_FILENAME: &str = "ggml-silero-v6.2.0.bin";
const DIARIZE_MODEL_FILENAME: &str = "nemotron-3-diarization-Q8_0.gguf";
const PREFERRED_LAN_PORTS: std::ops::RangeInclusive<u16> = 17865..=17875;

pub struct LanHandoffServer {
    pub origin: String,
    #[allow(dead_code)]
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LanHandoffServer {
    pub async fn start(app_handle: AppHandle) -> Result<Self> {
        let mut listener = None;
        for port in PREFERRED_LAN_PORTS {
            if let Ok(bound) = TcpListener::bind(("0.0.0.0", port)).await {
                listener = Some(bound);
                break;
            }
        }
        let listener = match listener {
            Some(bound) => bound,
            None => TcpListener::bind("0.0.0.0:0")
                .await
                .context("Failed to bind local LAN phone handoff HTTP server")?,
        };
        let local_addr = listener.local_addr().context("Failed to read bound LAN port")?;
        let lan_ip = detect_lan_ipv4();
        let origin = format!("http://{lan_ip}:{}", local_addr.port());
        tracing::info!("local LAN phone handoff listening on {} (qr origin: {})", local_addr, origin);

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        tracing::debug!("local LAN phone handoff server shutting down");
                        break;
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, peer)) => {
                                let app = app_handle.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = handle_connection(app, stream).await {
                                        tracing::debug!(%peer, "lan handoff connection ended: {err:#}");
                                    }
                                });
                            }
                            Err(err) => {
                                tracing::warn!("lan handoff accept error: {err}");
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            origin,
            local_addr,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for LanHandoffServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    (a == 192 && b == 168) || a == 10 || (a == 172 && (16..=31).contains(&b))
}

fn is_tun_benchmark_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 198 && (b == 18 || b == 19)
}

/// Detect the active private LAN IPv4 address using OS route selection (no packets are sent).
/// Prefers RFC 1918 Wi-Fi/Ethernet LAN addresses and skips VPN TUN Fake-IP ranges (198.18.0.0/15).
pub fn detect_lan_ipv4() -> Ipv4Addr {
    let probes = [
        "223.5.5.5:53",
        "114.114.114.114:53",
        "192.168.1.1:80",
        "192.168.0.1:80",
        "192.168.31.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
    ];
    let mut fallback: Option<Ipv4Addr> = None;
    for probe in probes {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    if let IpAddr::V4(ip) = addr.ip() {
                        if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || is_tun_benchmark_ipv4(ip) {
                            continue;
                        }
                        if is_private_lan_ipv4(ip) {
                            return ip;
                        }
                        if fallback.is_none() {
                            fallback = Some(ip);
                        }
                    }
                }
            }
        }
    }
    fallback.unwrap_or(Ipv4Addr::LOCALHOST)
}

struct HttpRequestHead {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
}

async fn read_request_head(reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>) -> Result<Option<HttpRequestHead>> {
    let mut request_line = String::new();
    let n = reader.read_line(&mut request_line).await?;
    if n == 0 {
        return Ok(None);
    }
    let trimmed = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.split_whitespace();
    let method = parts.next().unwrap_or_default().to_ascii_uppercase();
    let target = parts.next().unwrap_or("/");
    let (raw_path, raw_query) = target.split_once('?').unwrap_or((target, ""));

    let mut query = HashMap::new();
    for pair in raw_query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = urlencoding::decode(k).map(|c| c.into_owned()).unwrap_or_else(|_| k.to_string());
        let val = urlencoding::decode(v).map(|c| c.into_owned()).unwrap_or_else(|_| v.to_string());
        query.insert(key, val);
    }

    let mut headers = HashMap::new();
    for _ in 0..128 {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            break;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    Ok(Some(HttpRequestHead {
        method,
        path: raw_path.to_string(),
        query,
        headers,
    }))
}

async fn write_simple_response(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(body).await?;
    writer.flush().await?;
    Ok(())
}

async fn write_json(writer: &mut tokio::net::tcp::OwnedWriteHalf, status: &str, value: &serde_json::Value) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    write_simple_response(writer, status, "application/json; charset=utf-8", &bytes).await
}

async fn write_chunk(writer: &mut tokio::net::tcp::OwnedWriteHalf, data: &[u8]) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    let prefix = format!("{:x}\r\n", data.len());
    writer.write_all(prefix.as_bytes()).await?;
    writer.write_all(data).await?;
    writer.write_all(b"\r\n").await?;
    writer.flush().await?;
    Ok(())
}

async fn finish_chunked(writer: &mut tokio::net::tcp::OwnedWriteHalf) -> Result<()> {
    writer.write_all(b"0\r\n\r\n").await?;
    writer.flush().await?;
    Ok(())
}

async fn handle_connection(app_handle: AppHandle, stream: TcpStream) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let Some(req) = read_request_head(&mut reader).await? else {
        return Ok(());
    };

    let content_length: u64 = req
        .headers
        .get("content-length")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_simple_response(&mut write_half, "200 OK", "text/html; charset=utf-8", PHONE_UI_HTML.as_bytes()).await
        }
        ("GET", "/favicon.ico") => {
            write_simple_response(&mut write_half, "204 No Content", "image/x-icon", &[]).await
        }
        ("GET", "/api/health") => {
            write_json(&mut write_half, "200 OK", &serde_json::json!({ "ok": true, "mode": "lan" })).await
        }
        ("POST", "/api/pair") => handle_pair(&app_handle, &mut reader, &mut write_half, content_length).await,
        ("GET", "/api/capabilities") => handle_capabilities(&app_handle, &req, &mut write_half).await,
        ("POST", "/api/transcribe") => {
            handle_transcribe(&app_handle, &req, &mut reader, &mut write_half, content_length).await
        }
        _ => {
            write_json(
                &mut write_half,
                "404 Not Found",
                &serde_json::json!({ "code": "not_found", "message": "Not found" }),
            )
            .await
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairRequest {
    invitation: String,
    device_token: String,
    #[serde(default)]
    device_name: Option<String>,
}

async fn handle_pair(
    app_handle: &AppHandle,
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    content_length: u64,
) -> Result<()> {
    if content_length == 0 || content_length > MAX_SMALL_JSON_BYTES as u64 {
        return write_json(
            writer,
            "400 Bad Request",
            &serde_json::json!({ "code": "invalid_request", "message": "配对请求体无效" }),
        )
        .await;
    }
    let mut buf = vec![0u8; content_length as usize];
    reader.read_exact(&mut buf).await?;
    let payload: PairRequest = match serde_json::from_slice(&buf) {
        Ok(p) => p,
        Err(err) => {
            return write_json(
                writer,
                "400 Bad Request",
                &serde_json::json!({ "code": "invalid_request", "message": format!("配对参数格式错误: {err}") }),
            )
            .await;
        }
    };

    let device_name = payload.device_name.as_deref().unwrap_or("手机浏览器");
    match devices::pair(app_handle, &payload.invitation, &payload.device_token, device_name) {
        Ok(device) => {
            app_handle
                .emit_to(
                    "main",
                    "handoff_paired",
                    serde_json::json!({
                        "pairingId": super::pairing_id(&payload.invitation),
                        "device": device,
                    }),
                )
                .log_error();
            write_json(
                writer,
                "200 OK",
                &serde_json::json!({ "ok": true, "device": device }),
            )
            .await
        }
        Err(err) => {
            write_json(
                writer,
                "403 Forbidden",
                &serde_json::json!({ "code": "pairing_failed", "message": err.to_string() }),
            )
            .await
        }
    }
}

fn require_authorized(app_handle: &AppHandle, req: &HttpRequestHead) -> Result<bool> {
    let Some(token) = req.headers.get("x-vibe-token") else {
        return Ok(false);
    };
    Ok(devices::authorize(app_handle, token)?.is_some())
}

fn friendly_model_label(app_handle: &AppHandle, model_path: &str) -> String {
    if let Ok(store) = crate::cmd::config::get_store(app_handle) {
        if let Some(names) = store.get("model.displayNames").and_then(|v| v.as_object().cloned()) {
            if let Some(label) = names.get(model_path).and_then(|v| v.as_str()) {
                if !label.trim().is_empty() {
                    return label.to_string();
                }
            }
        }
    }
    if crate::sherpa::is_sherpa_model_path(model_path) {
        if let Ok(manifest) = crate::sherpa::SherpaModelManifest::load(Path::new(model_path)) {
            return manifest.name;
        }
    }
    Path::new(model_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| model_path.to_string())
}

async fn handle_capabilities(
    app_handle: &AppHandle,
    req: &HttpRequestHead,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
) -> Result<()> {
    if !require_authorized(app_handle, req)? {
        return write_json(
            writer,
            "401 Unauthorized",
            &serde_json::json!({ "code": "unauthorized", "message": "设备未配对或已被电脑撤销授权" }),
        )
        .await;
    }

    let Some(settings) = model_settings(app_handle) else {
        return write_json(
            writer,
            "200 OK",
            &serde_json::json!({
                "modelLoaded": false,
                "modelName": null,
                "languages": ["zh", "en"],
                "languageDetection": true,
                "maxAudioBytes": MAX_AUDIO_BYTES
            }),
        )
        .await;
    };

    let model_name = friendly_model_label(app_handle, &settings.path);
    let (languages, language_detection) = if crate::sherpa::is_sherpa_model_path(&settings.path) {
        match crate::sherpa::model_metadata(&settings.path) {
            Ok(meta) => (meta.capabilities.languages, meta.capabilities.language_detection),
            Err(_) => (vec!["zh".into(), "en".into()], true),
        }
    } else {
        (
            vec![
                "zh".into(),
                "yue".into(),
                "en".into(),
                "ja".into(),
                "ko".into(),
                "fr".into(),
                "de".into(),
                "es".into(),
                "ru".into(),
            ],
            true,
        )
    };

    write_json(
        writer,
        "200 OK",
        &serde_json::json!({
            "modelLoaded": Path::new(&settings.path).is_file(),
            "modelName": model_name,
            "languages": languages,
            "languageDetection": language_detection,
            "maxAudioBytes": MAX_AUDIO_BYTES
        }),
    )
    .await
}

fn sanitize_ext(filename: Option<&str>) -> String {
    let ext = filename
        .and_then(|f| Path::new(f).extension())
        .and_then(|e| e.to_str())
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()));
    ext.unwrap_or_else(|| "m4a".to_string())
}

fn emit_activity(app_handle: &AppHandle, state: &'static str, message: Option<String>) {
    app_handle
        .emit_to("main", "handoff_activity", HandoffActivity::new(state, message))
        .log_error();
}

async fn handle_transcribe(
    app_handle: &AppHandle,
    req: &HttpRequestHead,
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    content_length: u64,
) -> Result<()> {
    if !require_authorized(app_handle, req)? {
        return write_json(
            writer,
            "401 Unauthorized",
            &serde_json::json!({ "code": "unauthorized", "message": "设备未配对或已被电脑撤销授权" }),
        )
        .await;
    }

    if content_length == 0 || content_length > MAX_AUDIO_BYTES {
        return write_json(
            writer,
            "400 Bad Request",
            &serde_json::json!({ "code": "invalid_request", "message": "上传的音频文件为空或超过 512 MB 限制" }),
        )
        .await;
    }

    emit_activity(app_handle, "receiving", None);

    let filename = req.query.get("filename").map(String::as_str);
    let ext = sanitize_ext(filename);
    let audio_path: PathBuf = crate::ffmpeg::get_vibe_temp_folder().join(format!(
        "phone-{}-{}.{}",
        crate::ffmpeg::get_local_time(),
        crate::ffmpeg::random_string(8),
        ext
    ));
    let saved_path = audio_path.to_string_lossy().to_string();

    // Stream upload body directly to disk so large phone recordings never balloon RAM.
    {
        let mut out_file = tokio::fs::File::create(&audio_path)
            .await
            .with_context(|| format!("Failed to create {}", audio_path.display()))?;
        let mut limited = reader.take(content_length);
        let copied = tokio::io::copy(&mut limited, &mut out_file).await?;
        out_file.flush().await?;
        if copied != content_length {
            let _ = tokio::fs::remove_file(&audio_path).await;
            return write_json(
                writer,
                "400 Bad Request",
                &serde_json::json!({ "code": "invalid_request", "message": "上传中断，文件不完整" }),
            )
            .await;
        }
    }

    // Begin chunked NDJSON response stream back to the phone.
    let head = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Type: application/x-ndjson; charset=utf-8\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Cache-Control: no-cache\r\n",
        "Connection: close\r\n\r\n"
    );
    writer.write_all(head.as_bytes()).await?;
    writer.flush().await?;

    let lang = req
        .query
        .get("lang")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));

    let outcome = run_lan_transcribe(app_handle, &audio_path, &saved_path, filename, lang, writer).await;
    if let Err(err) = outcome {
        let msg = format!("{err:#}");
        tracing::error!("lan phone transcribe failed: {msg}");
        emit_activity(app_handle, "error", Some(msg.clone()));
        let line = HandoffEvent::Error {
            code: "internal_error".to_string(),
            message: msg,
        }
        .to_line();
        let _ = write_chunk(writer, line.as_bytes()).await;
    }
    let _ = finish_chunked(writer).await;
    Ok(())
}

async fn run_lan_transcribe(
    app_handle: &AppHandle,
    audio_path: &Path,
    saved_path: &str,
    original_filename: Option<&str>,
    lang: Option<String>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
) -> Result<()> {
    let Some(settings) = model_settings(app_handle) else {
        eyre::bail!("电脑端尚未选择转录模型，请先在电脑端 Vibe 中选择模型");
    };

    write_chunk(writer, HandoffEvent::status(PHASE_LOADING_MODEL).to_line().as_bytes()).await?;
    emit_activity(app_handle, "loading_model", None);

    crate::cmd::server_cmd::load_model(
        app_handle.clone(),
        settings.path.clone(),
        settings.gpu_device,
        settings.unload_timeout_minutes,
        Some(settings.no_gpu),
    )
    .await
    .map_err(|e| eyre::eyre!("加载电脑端模型失败: {}", e.message))?;

    write_chunk(writer, HandoffEvent::status(PHASE_TRANSCRIBING).to_line().as_bytes()).await?;
    emit_activity(app_handle, "transcribing", None);

    let force_simplified = crate::zh_convert::is_enabled_in_store(app_handle);
    let diarize_enabled = crate::cmd::config::get_store(app_handle)
        .ok()
        .and_then(|s| s.get("transcription.recognizeSpeakers"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let server_state = app_handle.state::<tokio::sync::Mutex<crate::setup::ServerState>>();
    let sherpa_session = {
        let state = server_state.lock().await;
        state.sherpa.clone()
    };

    let started = Instant::now();
    let mut segments: Vec<Segment> = Vec::new();

    if let Some(session_arc) = sherpa_session {
        let ffmpeg_path = crate::ffmpeg::recording_ffmpeg_path(app_handle)
            .ok_or_else(|| eyre::eyre!("电脑端缺少音频解码器 (ffmpeg.exe)"))?;
        let audio_buf = audio_path.to_path_buf();
        let lang_clone = lang.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<HandoffEvent>();

        let worker = tokio::task::spawn_blocking(move || -> Result<Vec<Segment>> {
            let samples = crate::sherpa::convert_audio_to_pcm16k(&ffmpeg_path, &audio_buf, false)?;
            let abort = AtomicBool::new(false);
            let mut session = session_arc
                .lock()
                .map_err(|_| eyre::eyre!("sherpa engine lock poisoned"))?;
            let transcript = session.transcribe_samples(
                &samples,
                lang_clone.as_deref(),
                None,
                force_simplified,
                diarize_enabled,
                &abort,
                |_stage| {},
                |seg, progress| {
                    let _ = tx.send(HandoffEvent::Progress {
                        progress: progress.round() as i32,
                    });
                    let _ = tx.send(HandoffEvent::Segment {
                        start: seg.start,
                        stop: seg.stop,
                        text: seg.text.clone(),
                        speaker: seg.speaker,
                    });
                },
            )?;
            Ok(transcript.segments)
        });

        while let Some(ev) = rx.recv().await {
            write_chunk(writer, ev.to_line().as_bytes()).await?;
        }
        segments = worker.await.context("sherpa worker panicked")??;
    } else {
        let (client, base_url) = {
            let state = server_state.lock().await;
            let process = state
                .process
                .as_ref()
                .ok_or_else(|| eyre::eyre!("电脑端转录引擎未就绪，请重试"))?;
            (process.client(), process.base_url())
        };
        let models_folder = crate::cmd::app::get_models_folder(app_handle.clone())
            .map_err(|e| eyre::eyre!("{e:#}"))?;
        let vad_candidate = models_folder.join(VAD_MODEL_FILENAME);
        let vad_model = if vad_candidate.is_file() {
            Some(vad_candidate.to_string_lossy().into_owned())
        } else {
            None
        };
        let diarize_model = if diarize_enabled {
            let cand = models_folder.join(DIARIZE_MODEL_FILENAME);
            cand.is_file().then(|| cand.to_string_lossy().into_owned())
        } else {
            None
        };
        let init_prompt = if force_simplified {
            crate::zh_convert::apply_simplified_prompt(lang.as_deref(), false, None)
        } else {
            None
        };
        let options = crate::cmd::TranscribeOptions {
            path: saved_path.to_string(),
            lang: lang.clone(),
            verbose: None,
            n_threads: None,
            init_prompt,
            temperature: None,
            translate: Some(false),
            max_text_ctx: None,
            word_timestamps: None,
            max_sentence_len: None,
            sampling_strategy: None,
            best_of: None,
            beam_size: None,
            diarize_model,
            stable_timestamps: None,
            vad_model,
            force_simplified_chinese: Some(force_simplified),
        };
        let stream = crate::server::ServerProcess::transcribe_stream(&client, &base_url, &options).await?;
        tokio::pin!(stream);
        while let Some(item) = stream.next().await {
            match item? {
                ServerEvent::Stage { .. } => {}
                ServerEvent::Progress { progress } => {
                    write_chunk(writer, HandoffEvent::Progress { progress }.to_line().as_bytes()).await?;
                }
                ServerEvent::Segment {
                    start,
                    end,
                    mut text,
                    speaker,
                    mut words,
                } => {
                    if force_simplified && crate::zh_convert::should_convert_segment(lang.as_deref(), &text) {
                        text = crate::zh_convert::to_simplified(&text);
                        if let Some(ref mut ws) = words {
                            for w in ws.iter_mut() {
                                w.text = crate::zh_convert::to_simplified(&w.text);
                            }
                        }
                    }
                    let seg = Segment::from_server(start, end, text, speaker, words);
                    write_chunk(
                        writer,
                        HandoffEvent::Segment {
                            start: seg.start,
                            stop: seg.stop,
                            text: seg.text.clone(),
                            speaker: seg.speaker,
                        }
                        .to_line()
                        .as_bytes(),
                    )
                    .await?;
                    segments.push(seg);
                }
                ServerEvent::Result { .. } => {}
                ServerEvent::Error { message, .. } => eyre::bail!("{message}"),
            }
        }
    }

    let processing_time_sec = started.elapsed().as_secs();
    let full_text = segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n");
    let display_name = original_filename
        .and_then(|f| Path::new(f).file_stem())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(PHONE_TRANSCRIPT_NAME)
        .to_string();

    app_handle
        .emit_to(
            "main",
            "handoff_activity",
            HandoffActivity::done(HandoffCompletion {
                name: display_name,
                saved_path: saved_path.to_string(),
                segments,
                language: lang,
                model_path: Some(settings.path),
            }),
        )
        .log_error();

    write_chunk(
        writer,
        HandoffEvent::Done {
            text: full_text,
            processing_time_sec,
            saved_path: Some(saved_path.to_string()),
        }
        .to_line()
        .as_bytes(),
    )
    .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_valid_ipv4_and_sanitizes_extensions() {
        let ip = detect_lan_ipv4();
        assert!(!ip.is_unspecified());
        assert!(!is_tun_benchmark_ipv4(ip));
        assert!(is_private_lan_ipv4(Ipv4Addr::new(192, 168, 1, 88)));
        assert!(is_private_lan_ipv4(Ipv4Addr::new(10, 0, 0, 5)));
        assert!(is_private_lan_ipv4(Ipv4Addr::new(172, 16, 4, 2)));
        assert!(!is_private_lan_ipv4(Ipv4Addr::new(198, 18, 0, 1)));
        assert!(is_tun_benchmark_ipv4(Ipv4Addr::new(198, 18, 0, 1)));
        assert_eq!(sanitize_ext(Some("重庆通话录音.M4A")), "m4a");
        assert_eq!(sanitize_ext(Some("call.amr")), "amr");
        assert_eq!(sanitize_ext(Some("../../evil.exe;rm")), "m4a");
        assert_eq!(sanitize_ext(None), "m4a");
    }

    #[test]
    fn embedded_phone_ui_is_chinese_and_self_contained() {
        assert!(PHONE_UI_HTML.contains("Vibe 手机局域网转文字"));
        assert!(PHONE_UI_HTML.contains("点击选择手机录音或音视频文件"));
        assert!(PHONE_UI_HTML.contains("检测到正在微信内打开"));
        assert!(!PHONE_UI_HTML.contains("github.io"));
        assert!(!PHONE_UI_HTML.contains("handoff_wasm"));
    }

    #[tokio::test]
    async fn parses_http_head_with_encoded_chinese_filename_and_token_header() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            let raw = concat!(
                "POST /api/transcribe?filename=%E9%87%8D%E5%BA%86%E9%80%9A%E8%AF%9D.m4a&lang=zh HTTP/1.1\r\n",
                "Host: 192.168.1.5:17865\r\n",
                "X-Vibe-Token: 0123456789abcdef0123456789abcdef\r\n",
                "Content-Length: 4\r\n\r\n",
                "test"
            );
            s.write_all(raw.as_bytes()).await.unwrap();
            s.flush().await.unwrap();
        });
        let (stream, _) = listener.accept().await.unwrap();
        let (read_half, _write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let req = read_request_head(&mut reader).await.unwrap().unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/api/transcribe");
        assert_eq!(req.query.get("filename").map(String::as_str), Some("重庆通话.m4a"));
        assert_eq!(req.query.get("lang").map(String::as_str), Some("zh"));
        assert_eq!(
            req.headers.get("x-vibe-token").map(String::as_str),
            Some("0123456789abcdef0123456789abcdef")
        );
        client.await.unwrap();
    }
}
