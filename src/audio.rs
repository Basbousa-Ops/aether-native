//! Native Rust audio engine for Aether Native.
//!
//! Resolves audio streams via InnerTube `IOS` client (with `yt-dlp` fallback),
//! streams directly into `rodio` + `symphonia` (zero WebView2, zero browser),
//! and supports Play/Pause, Seek, Volume, and sample-accurate **Loopy Loop A–B**.

use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::Client;
use rodio::{Decoder, OutputStream, Sink};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::db::{AudioMatchRecord, Database};
use crate::models::{LoopyConfig, Track};
use crate::ytm;

const IOS_UA: &str = "com.google.ios.youtube/19.29.1 (iPhone16,2; U; CPU iOS 17_5_1 like Mac OS X;)";

#[derive(Debug, Clone)]
pub enum AudioCommand {
    LoadAndPlay {
        track: Track,
        audio_bytes: Vec<u8>,
        duration_ms: i64,
    },
    TogglePlayPause,
    Play,
    Pause,
    Stop,
    Seek(Duration),
    SetVolume(f32),
    UpdateLoopy(LoopyConfig),
}

#[derive(Debug, Clone, Default)]
pub struct AudioSnapshot {
    pub is_playing: bool,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub volume: f32,
    pub track_ended: bool,
}

pub struct AudioEngine {
    tx: mpsc::UnboundedSender<AudioCommand>,
    snapshot: Arc<Mutex<AudioSnapshot>>,
}

impl AudioEngine {
    pub fn spawn() -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<AudioCommand>();
        let snapshot = Arc::new(Mutex::new(AudioSnapshot {
            is_playing: false,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.85,
            track_ended: false,
        }));
        let snap_clone = snapshot.clone();

        std::thread::Builder::new()
            .name("aether-audio".to_string())
            .spawn(move || {
                let Ok((_stream, handle)) = OutputStream::try_default() else {
                    tracing::error!("[Audio] Failed to open default audio output device");
                    return;
                };
                let Ok(mut sink) = Sink::try_new(&handle) else {
                    tracing::error!("[Audio] Failed to create rodio Sink");
                    return;
                };
                sink.set_volume(0.85);

                let mut current_bytes: Option<Arc<Vec<u8>>> = None;
                let mut current_duration_ms: i64 = 0;
                let mut current_volume: f32 = 0.85;
                let mut loopy: Option<LoopyConfig> = None;
                let mut has_track = false;
                let mut is_playing = false;
                let mut base_pos_ms: i64 = 0;
                let mut play_started_at: Option<Instant> = None;

                loop {
                    // Drain pending commands without blocking for long
                    while let Ok(cmd) = rx.try_recv() {
                        match cmd {
                            AudioCommand::LoadAndPlay {
                                track,
                                audio_bytes,
                                duration_ms,
                            } => {
                                tracing::info!(
                                    "[Audio] Loading '{}' ({} KB, {} ms)",
                                    track.title,
                                    audio_bytes.len() / 1024,
                                    duration_ms
                                );
                                sink.stop();
                                if let Ok(new_sink) = Sink::try_new(&handle) {
                                    sink = new_sink;
                                    sink.set_volume(current_volume);
                                }
                                let shared = Arc::new(audio_bytes);
                                let cursor = Cursor::new(SharedBytes(shared.clone()));
                                match Decoder::new(cursor) {
                                    Ok(source) => {
                                        sink.append(source);
                                        sink.play();
                                        current_bytes = Some(shared);
                                        current_duration_ms = duration_ms.max(track.duration_ms);
                                        has_track = true;
                                        is_playing = true;
                                        base_pos_ms = 0;
                                        play_started_at = Some(Instant::now());
                                        if let Ok(mut s) = snap_clone.lock() {
                                            s.is_playing = true;
                                            s.position_ms = 0;
                                            s.duration_ms = current_duration_ms;
                                            s.track_ended = false;
                                        }
                                    }
                                    Err(e) => {
                                        tracing::error!("[Audio] Symphonia decode failed: {e}");
                                        has_track = false;
                                        is_playing = false;
                                    }
                                }
                            }
                            AudioCommand::TogglePlayPause => {
                                if has_track {
                                    if is_playing {
                                        if let Some(t0) = play_started_at.take() {
                                            base_pos_ms += t0.elapsed().as_millis() as i64;
                                        }
                                        sink.pause();
                                        is_playing = false;
                                    } else {
                                        sink.play();
                                        is_playing = true;
                                        play_started_at = Some(Instant::now());
                                    }
                                }
                            }
                            AudioCommand::Play => {
                                if has_track && !is_playing {
                                    sink.play();
                                    is_playing = true;
                                    play_started_at = Some(Instant::now());
                                }
                            }
                            AudioCommand::Pause => {
                                if has_track && is_playing {
                                    if let Some(t0) = play_started_at.take() {
                                        base_pos_ms += t0.elapsed().as_millis() as i64;
                                    }
                                    sink.pause();
                                    is_playing = false;
                                }
                            }
                            AudioCommand::Stop => {
                                sink.stop();
                                has_track = false;
                                is_playing = false;
                                base_pos_ms = 0;
                                play_started_at = None;
                            }
                            AudioCommand::Seek(target) => {
                                if has_track {
                                    if sink.try_seek(target).is_ok() {
                                        base_pos_ms = target.as_millis() as i64;
                                        if is_playing {
                                            play_started_at = Some(Instant::now());
                                        }
                                    } else if let Some(ref shared) = current_bytes {
                                        // Fallback: recreate decoder & seek
                                        sink.stop();
                                        if let Ok(new_sink) = Sink::try_new(&handle) {
                                            sink = new_sink;
                                            sink.set_volume(current_volume);
                                            let cursor = Cursor::new(SharedBytes(shared.clone()));
                                            if let Ok(source) = Decoder::new(cursor) {
                                                sink.append(source);
                                                let _ = sink.try_seek(target);
                                                if is_playing {
                                                    sink.play();
                                                    play_started_at = Some(Instant::now());
                                                } else {
                                                    sink.pause();
                                                }
                                                base_pos_ms = target.as_millis() as i64;
                                            }
                                        }
                                    }
                                }
                            }
                            AudioCommand::SetVolume(v) => {
                                current_volume = v.clamp(0.0, 1.0);
                                sink.set_volume(current_volume);
                            }
                            AudioCommand::UpdateLoopy(cfg) => {
                                loopy = Some(cfg);
                            }
                        }
                    }

                    // Compute current position & handle Loopy Loop A-B
                    if has_track {
                        let pos_ms = if is_playing {
                            base_pos_ms
                                + play_started_at
                                    .map(|t| t.elapsed().as_millis() as i64)
                                    .unwrap_or(0)
                        } else {
                            base_pos_ms
                        };

                        // Loopy Loop A-B enforcement
                        if is_playing {
                            if let Some(ref cfg) = loopy {
                                if cfg.loop_enabled {
                                    if let (Some(a), Some(b)) = (cfg.start_sec, cfg.end_sec) {
                                        if b > a && (pos_ms as f64 / 1000.0) >= b {
                                            let target = Duration::from_secs_f64(a.max(0.0));
                                            if sink.try_seek(target).is_ok() {
                                                base_pos_ms = target.as_millis() as i64;
                                                play_started_at = Some(Instant::now());
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        let ended = is_playing && sink.empty();
                        if ended {
                            is_playing = false;
                            play_started_at = None;
                        }

                        if let Ok(mut s) = snap_clone.lock() {
                            s.is_playing = is_playing;
                            s.position_ms = pos_ms.min(current_duration_ms.max(pos_ms));
                            s.duration_ms = current_duration_ms;
                            s.volume = current_volume;
                            s.track_ended = ended;
                        }
                    } else if let Ok(mut s) = snap_clone.lock() {
                        s.is_playing = false;
                        s.volume = current_volume;
                    }

                    // Sleep 30ms when playing (smooth lyrics/Loopy), 150ms when idle (0% CPU)
                    std::thread::sleep(Duration::from_millis(if is_playing { 30 } else { 150 }));
                }
            })
            .expect("spawn audio thread");

        Self { tx, snapshot }
    }

    pub fn send(&self, cmd: AudioCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn snapshot(&self) -> AudioSnapshot {
        self.snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }
}

/// Zero-copy `AsRef<[u8]>` wrapper around `Arc<Vec<u8>>` for `Cursor`.
#[derive(Clone)]
struct SharedBytes(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Resolve a Track (Spotify or YTM) to a YouTube video_id, fetch the direct audio stream
/// via InnerTube IOS (or yt-dlp fallback), and download the audio bytes.
pub async fn resolve_and_download_track(
    db: &Database,
    http: &Client,
    track: &Track,
) -> Result<(Vec<u8>, i64), String> {
    // 1. Determine YouTube video ID
    let video_id = if let Some(ref vid) = track.ytm_video_id {
        if !vid.is_empty() {
            vid.clone()
        } else {
            resolve_video_id(db, http, track).await?
        }
    } else if track.source == "ytm" && !track.id.is_empty() {
        track.id.clone()
    } else {
        resolve_video_id(db, http, track).await?
    };

    tracing::info!(
        "[Audio] Resolved '{}' - '{}' -> video_id={}",
        track.artist,
        track.title,
        video_id
    );

    // 2. Get direct audio URL via InnerTube IOS
    let (audio_url, duration_ms) = match fetch_innertube_ios_audio_url(http, &video_id).await {
        Ok(pair) => pair,
        Err(e) => {
            tracing::warn!("[Audio] InnerTube IOS failed ({e}), trying yt-dlp fallback");
            fetch_ytdlp_audio_url(&video_id).await?
        }
    };

    // 3. Download audio stream
    let resp = http
        .get(&audio_url)
        .header("User-Agent", IOS_UA)
        .send()
        .await
        .map_err(|e| format!("Audio download failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Audio stream HTTP {}", resp.status()));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading audio bytes: {e}"))?;

    if bytes.is_empty() {
        return Err("Empty audio stream".to_string());
    }

    Ok((bytes.to_vec(), duration_ms.max(track.duration_ms)))
}

async fn resolve_video_id(
    db: &Database,
    http: &Client,
    track: &Track,
) -> Result<String, String> {
    if let Ok(Some(cached)) = db.get_audio_match(&track.id) {
        if !cached.ytm_video_id.is_empty() {
            return Ok(cached.ytm_video_id);
        }
    }

    let query = format!("{} {}", track.artist, track.title);
    let results = ytm::ytm_search(db, http, &query, "songs").await?;
    let best = results
        .into_iter()
        .find(|t| t.ytm_video_id.is_some() || !t.id.is_empty())
        .ok_or_else(|| format!("No YouTube Music audio match found for '{}'", track.title))?;

    let vid = best.ytm_video_id.unwrap_or(best.id);
    let _ = db.save_audio_match(&AudioMatchRecord {
        track_id: track.id.clone(),
        ytm_video_id: vid.clone(),
        matched_title: Some(best.title),
        matched_artist: Some(best.artist),
        duration_ms: best.duration_ms,
        is_override: false,
    });
    Ok(vid)
}

async fn fetch_innertube_ios_audio_url(
    http: &Client,
    video_id: &str,
) -> Result<(String, i64), String> {
    let body = json!({
        "videoId": video_id,
        "context": {
            "client": {
                "clientName": "IOS",
                "clientVersion": "19.29.1",
                "deviceMake": "Apple",
                "deviceModel": "iPhone16,2",
                "hl": "en",
                "gl": "US"
            }
        }
    });

    let resp = http
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("User-Agent", IOS_UA)
        .header("X-YouTube-Client-Name", "5")
        .header("X-YouTube-Client-Version", "19.29.1")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("InnerTube IOS request failed: {e}"))?;

    let v: Value = resp
        .json()
        .await
        .map_err(|e| format!("InnerTube IOS JSON error: {e}"))?;

    let formats = v
        .pointer("/streamingData/adaptiveFormats")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "No adaptiveFormats in InnerTube IOS response".to_string())?;

    // Prefer m4a / mp4a (AAC in MP4) which symphonia-isomp4 + symphonia-aac decodes natively
    let mut best_url: Option<String> = None;
    let mut best_bitrate: i64 = -1;
    let mut best_dur: i64 = 0;

    for f in formats {
        let mime = f.get("mimeType").and_then(|x| x.as_str()).unwrap_or("");
        if !mime.starts_with("audio/mp4") && !mime.starts_with("audio/mpeg") {
            continue;
        }
        let Some(url) = f.get("url").and_then(|x| x.as_str()) else {
            continue;
        };
        let bitrate = f.get("bitrate").and_then(|x| x.as_i64()).unwrap_or(0);
        if bitrate > best_bitrate {
            best_bitrate = bitrate;
            best_url = Some(url.to_string());
            best_dur = f
                .get("approxDurationMs")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
        }
    }

    best_url
        .map(|u| (u, best_dur))
        .ok_or_else(|| "No playable audio/mp4 format in InnerTube IOS response".to_string())
}

async fn fetch_ytdlp_audio_url(video_id: &str) -> Result<(String, i64), String> {
    let url = format!("https://music.youtube.com/watch?v={video_id}");
    let out = tokio::process::Command::new("yt-dlp")
        .args(["-f", "bestaudio[ext=m4a]/bestaudio", "-g", "--no-warnings", &url])
        .output()
        .await
        .map_err(|e| format!("yt-dlp spawn failed: {e}"))?;

    if !out.status.success() {
        return Err(format!(
            "yt-dlp failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let direct = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if direct.is_empty() {
        return Err("yt-dlp returned empty URL".to_string());
    }
    Ok((direct, 0))
}
