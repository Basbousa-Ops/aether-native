//! Native Rust audio engine for Aether Native.
//!
//! Resolves Spotify tracks with **exact Deezer ISRC -> YouTube Music official upload**
//! matching (with cross-script + artist + duration scored fallback), downloads streams
//! via InnerTube `IOS` using bounded `Range` chunks (preventing YouTube CDN 403s) with
//! `yt-dlp` fallback, decodes directly into `rodio` + `symphonia` (zero WebView2), and
//! supports Play/Pause, Seek, Volume, and sample-accurate **Loopy Loop A–B**.

use std::collections::HashSet;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::Client;
use rodio::{Decoder, OutputStream, Sink};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::db::{AudioMatchRecord, Database};
use crate::lyrics;
use crate::models::{LoopyConfig, Track};
use crate::ytm;

const IOS_UA: &str = "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";
const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const YTM_SONGS_PARAMS: &str = "EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D";
const IOS_CHUNK_SIZE: u64 = 524_288; // 512 KiB bounded Range chunk (avoids YouTube IOS CDN 403)
const ISRC_CACHE_CLEARED_KEY: &str = "native_isrc_cache_cleared";

const VARIANT_KEYWORDS: &[&str] = &[
    "live",
    "remix",
    "cover",
    "karaoke",
    "slowed",
    "reverb",
    "sped up",
    "speed up",
    "nightcore",
    "instrumental",
    "8d",
    "8d audio",
    "acoustic",
    "concert",
    "mashup",
    "tribute",
    "piano version",
    "orchestral",
];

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

struct StreamInfo {
    url: String,
    duration_ms: i64,
    content_length: Option<u64>,
    is_ios: bool,
}

/// Resolve a Track (Spotify or YTM) to a YouTube video_id, fetch the direct audio stream
/// via InnerTube IOS (bounded Range download to prevent 403) with `yt-dlp` fallback.
pub async fn resolve_and_download_track(
    db: &Database,
    http: &Client,
    track: &Track,
) -> Result<(Vec<u8>, i64), String> {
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

    // 1. Prefer InnerTube IOS with bounded Range chunks
    if let Ok(info) = fetch_innertube_ios_audio_url(http, &video_id).await {
        match download_stream_bytes(http, &info).await {
            Ok(bytes) => return Ok((bytes, info.duration_ms.max(track.duration_ms))),
            Err(e) => {
                tracing::warn!(
                    "[Audio] IOS chunked download failed for {} ({e}), falling back to yt-dlp",
                    video_id
                );
            }
        }
    } else {
        tracing::warn!(
            "[Audio] InnerTube IOS failed for {}, falling back to yt-dlp",
            video_id
        );
    }

    // 2. Fallback: yt-dlp direct audio URL
    let info = fetch_ytdlp_audio_url(&video_id).await?;
    let bytes = download_stream_bytes(http, &info).await?;
    Ok((bytes, info.duration_ms.max(track.duration_ms)))
}

async fn download_stream_bytes(http: &Client, info: &StreamInfo) -> Result<Vec<u8>, String> {
    let ua = if info.is_ios { IOS_UA } else { BROWSER_UA };

    if info.is_ios {
        // YouTube IOS CDN rejects open-ended requests with 403; download in bounded 512 KiB chunks!
        let mut out = match info.content_length {
            Some(cl) if cl > 0 && cl < 64 * 1024 * 1024 => Vec::with_capacity(cl as usize),
            _ => Vec::new(),
        };
        let mut start: u64 = 0;
        let mut total_len: Option<u64> = info.content_length;

        loop {
            let end = match total_len {
                Some(cl) if cl > 0 => start
                    .saturating_add(IOS_CHUNK_SIZE - 1)
                    .min(cl.saturating_sub(1)),
                _ => start.saturating_add(IOS_CHUNK_SIZE - 1),
            };
            let range_hdr = format!("bytes={start}-{end}");
            let resp = http
                .get(&info.url)
                .header("User-Agent", ua)
                .header("Accept", "*/*")
                .header("Range", &range_hdr)
                .send()
                .await
                .map_err(|e| format!("IOS chunk fetch failed ({range_hdr}): {e}"))?;

            let status = resp.status();
            if !status.is_success() && status.as_u16() != 206 {
                return Err(format!("IOS stream HTTP {status} on {range_hdr}"));
            }

            if total_len.is_none() {
                if let Some(cr) = resp
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                {
                    if let Some((_, tot)) = cr.rsplit_once('/') {
                        if let Ok(parsed) = tot.trim().parse::<u64>() {
                            total_len = Some(parsed);
                        }
                    }
                }
            }

            let chunk = resp
                .bytes()
                .await
                .map_err(|e| format!("Failed reading IOS audio chunk: {e}"))?;
            if chunk.is_empty() {
                break;
            }
            let chunk_len = chunk.len() as u64;
            out.extend_from_slice(&chunk);
            start = start.saturating_add(chunk_len);

            if status.as_u16() == 200 {
                // Server ignored Range and returned the full body in one shot
                break;
            }
            if let Some(cl) = total_len {
                if start >= cl {
                    break;
                }
            } else if chunk_len < IOS_CHUNK_SIZE {
                break;
            }
            // Safety cap (64 MB)
            if out.len() > 64 * 1024 * 1024 {
                break;
            }
        }

        if out.is_empty() {
            return Err("Empty IOS audio stream".to_string());
        }
        return Ok(out);
    }

    // Non-IOS (yt-dlp URL): try standard GET first, then Range: bytes=0- fallback on 403
    let resp = http
        .get(&info.url)
        .header("User-Agent", ua)
        .send()
        .await
        .map_err(|e| format!("Audio download failed: {e}"))?;

    let resp = if resp.status().as_u16() == 403 {
        http.get(&info.url)
            .header("User-Agent", ua)
            .header("Range", "bytes=0-")
            .send()
            .await
            .map_err(|e| format!("Audio Range retry failed: {e}"))?
    } else {
        resp
    };

    if !resp.status().is_success() && resp.status().as_u16() != 206 {
        return Err(format!("Audio stream HTTP {}", resp.status()));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading audio bytes: {e}"))?;
    if bytes.is_empty() {
        return Err("Empty audio stream".to_string());
    }
    Ok(bytes.to_vec())
}

// ─── Exact ISRC + Smart Cross-Script Matching ─────────────────────────────────

fn maybe_clear_stale_audio_cache_once(db: &Database) {
    let cleared = db
        .get_setting(ISRC_CACHE_CLEARED_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    if cleared == "1" {
        return;
    }
    match db.clear_non_override_audio_matches() {
        Ok(n) => {
            tracing::info!(
                "[ISRC] Auto-cleared {n} stale non-override audio_matches entries for fresh ISRC matching"
            );
            let _ = db.set_setting(ISRC_CACHE_CLEARED_KEY, "1");
        }
        Err(e) => {
            tracing::warn!("[ISRC] Failed to clear stale audio_matches: {e}");
        }
    }
}

async fn resolve_video_id(
    db: &Database,
    http: &Client,
    track: &Track,
) -> Result<String, String> {
    maybe_clear_stale_audio_cache_once(db);

    // 1. Check SQLite audio_matches cache (trust overrides or reasonable duration delta <= 20s)
    if let Ok(Some(cached)) = db.get_audio_match(&track.id) {
        if !cached.ytm_video_id.is_empty() {
            let duration_mismatch = !cached.is_override
                && track.duration_ms > 0
                && cached.duration_ms > 0
                && (track.duration_ms - cached.duration_ms).abs() > 20_000;
            if !duration_mismatch {
                return Ok(cached.ytm_video_id);
            }
            tracing::info!(
                "[ISRC] Ignoring stale cache for '{}' (track={}ms vs cached={}ms)",
                track.title,
                track.duration_ms,
                cached.duration_ms
            );
        }
    }

    // 2. Try exact ISRC lookup first via Deezer public API -> YTM official upload
    if let Some((isrc, vid, matched_title, matched_artist, matched_dur_ms)) =
        resolve_via_deezer_isrc(db, http, track).await
    {
        tracing::info!(
            "[ISRC] Matched '{}' (isrc={}) -> video_id={} ('{}' by '{}')",
            track.title,
            isrc,
            vid,
            matched_title,
            matched_artist
        );
        let _ = db.save_audio_match(&AudioMatchRecord {
            track_id: track.id.clone(),
            ytm_video_id: vid.clone(),
            matched_title: Some(matched_title),
            matched_artist: Some(matched_artist),
            duration_ms: matched_dur_ms,
            is_override: false,
        });
        return Ok(vid);
    }

    // 3. Fallback: cross-script + artist + duration scored YTM search
    let clean_title = lyrics::clean_title(&track.title);
    let primary_artist = lyrics::primary_artist(&track.artist);
    let query = format!("{primary_artist} {clean_title}");
    let results = ytm::ytm_search(db, http, &query, "songs").await?;
    let best = results
        .into_iter()
        .enumerate()
        .filter(|(_, t)| t.ytm_video_id.is_some() || !t.id.is_empty())
        .map(|(idx, t)| {
            let s = score_candidate(track, &t, idx);
            (s, t)
        })
        .max_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        .ok_or_else(|| format!("No YouTube Music audio match found for '{}'", track.title))?;

    let (best_score, best_track) = best;
    let vid = best_track.ytm_video_id.unwrap_or(best_track.id);
    tracing::info!(
        "[Matcher] Fallback matched '{}' -> {} ('{}' by '{}', score={:.1})",
        track.title,
        vid,
        best_track.title,
        best_track.artist,
        best_score
    );
    let _ = db.save_audio_match(&AudioMatchRecord {
        track_id: track.id.clone(),
        ytm_video_id: vid.clone(),
        matched_title: Some(best_track.title),
        matched_artist: Some(best_track.artist),
        duration_ms: best_track.duration_ms,
        is_override: false,
    });
    Ok(vid)
}

async fn resolve_via_deezer_isrc(
    db: &Database,
    http: &Client,
    track: &Track,
) -> Option<(String, String, String, String, i64)> {
    let isrc = fetch_deezer_isrc(http, track).await?;
    let quoted = format!("\"{isrc}\"");

    // 1. Search YTM songs with quoted ISRC
    if let Ok(results) = ytm::ytm_search(db, http, &quoted, "songs").await {
        if let Some(best) = results
            .into_iter()
            .find(|t| t.ytm_video_id.is_some() || !t.id.is_empty())
        {
            let vid = best.ytm_video_id.unwrap_or(best.id);
            return Some((isrc, vid, best.title, best.artist, best.duration_ms));
        }
    }

    // 2. Fallback: raw YTM search endpoint for quoted ISRC (handles single Release - Topic cards)
    if let Some(vid) = search_innertube_isrc_raw(
        http,
        "https://music.youtube.com/youtubei/v1/search?prettyPrint=false",
        json!({
            "context": {
                "client": {
                    "clientName": "WEB_REMIX",
                    "clientVersion": "1.20241127.01.00",
                    "hl": "en",
                    "gl": "US"
                }
            },
            "query": quoted,
            "params": YTM_SONGS_PARAMS
        }),
    )
    .await
    {
        return Some((
            isrc,
            vid,
            track.title.clone(),
            track.artist.clone(),
            track.duration_ms,
        ));
    }

    // 3. Fallback: standard YouTube WEB search with quoted ISRC
    if let Some(vid) = search_innertube_isrc_raw(
        http,
        "https://www.youtube.com/youtubei/v1/search?prettyPrint=false",
        json!({
            "context": {
                "client": {
                    "clientName": "WEB",
                    "clientVersion": "2.20241127.01.00",
                    "hl": "en",
                    "gl": "US"
                }
            },
            "query": quoted
        }),
    )
    .await
    {
        return Some((
            isrc,
            vid,
            track.title.clone(),
            track.artist.clone(),
            track.duration_ms,
        ));
    }

    tracing::info!(
        "[ISRC] Found ISRC={} for '{}' on Deezer, but no YouTube result matched",
        isrc,
        track.title
    );
    None
}

async fn fetch_deezer_isrc(http: &Client, track: &Track) -> Option<String> {
    let clean_t = lyrics::clean_title(&track.title);
    let primary_a = lyrics::primary_artist(&track.artist);
    if clean_t.is_empty() {
        return None;
    }

    let raw_query = if primary_a.is_empty() {
        format!("track:\"{clean_t}\"")
    } else {
        format!("track:\"{clean_t}\" artist:\"{primary_a}\"")
    };
    let encoded = urlencoding::encode(&raw_query);
    let search_url = format!("https://api.deezer.com/search?q={encoded}");

    let resp = http
        .get(&search_url)
        .header("User-Agent", BROWSER_UA)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let data: Value = resp.json().await.ok()?;
    let items = data.get("data")?.as_array()?;
    if items.is_empty() {
        return None;
    }

    let orig_dur_sec = (track.duration_ms / 1000) as i64;
    let primary_a_norm = normalize_text(&primary_a);

    // Pick best matching Deezer track (prefer duration delta <= 15s and matching primary artist)
    let mut best_id: Option<u64> = None;
    let mut best_score: i64 = i64::MIN;

    for (idx, item) in items.iter().take(10).enumerate() {
        let Some(id) = item.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let dur_sec = item.get("duration").and_then(|v| v.as_i64()).unwrap_or(0);
        let artist_name = item
            .pointer("/artist/name")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let artist_norm = normalize_text(artist_name);

        let mut score: i64 = 10 - idx as i64;
        if orig_dur_sec > 0 && dur_sec > 0 {
            let diff = (orig_dur_sec - dur_sec).abs();
            if diff <= 5 {
                score += 50;
            } else if diff <= 15 {
                score += 35;
            } else if diff > 30 {
                score -= 40;
            }
        }
        if !primary_a_norm.is_empty() && !artist_norm.is_empty() {
            if artist_norm.contains(&primary_a_norm) || primary_a_norm.contains(&artist_norm) {
                score += 30;
            }
        }

        if score > best_score {
            best_score = score;
            best_id = Some(id);
        }
    }

    let track_id = best_id?;
    let detail_url = format!("https://api.deezer.com/track/{track_id}");
    let detail_resp = http
        .get(&detail_url)
        .header("User-Agent", BROWSER_UA)
        .send()
        .await
        .ok()?;
    if !detail_resp.status().is_success() {
        return None;
    }
    let detail: Value = detail_resp.json().await.ok()?;
    let isrc = detail
        .get("isrc")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() >= 10)?;

    Some(isrc)
}

async fn search_innertube_isrc_raw(http: &Client, url: &str, body: Value) -> Option<String> {
    let resp = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("User-Agent", BROWSER_UA)
        .json(&body)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.text().await.ok()?;
    let re = Regex::new(r#""videoId"\s*:\s*"([A-Za-z0-9_-]{11})""#).ok()?;
    re.captures(&text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn normalize_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

fn strip_title_extras(title: &str) -> String {
    let mut s = title.to_string();
    for delim in [" (feat.", " (ft.", " [feat.", " [ft.", " - remaster", " (remaster"] {
        if let Some(idx) = s.to_ascii_lowercase().find(delim) {
            s.truncate(idx);
        }
    }
    s.trim().to_string()
}

fn token_jaccard(a: &str, b: &str) -> f64 {
    let sa: HashSet<&str> = a.split_whitespace().collect();
    let sb: HashSet<&str> = b.split_whitespace().collect();
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count() as f64;
    let union = sa.union(&sb).count() as f64;
    inter / union
}

fn score_candidate(orig: &Track, cand: &Track, rank: usize) -> f64 {
    let orig_title_norm = normalize_text(&orig.title);
    let orig_title_clean = normalize_text(&strip_title_extras(&orig.title));
    let cand_title_norm = normalize_text(&cand.title);

    let orig_artist_norm = normalize_text(&orig.artist);
    let cand_artist_norm = normalize_text(&cand.artist);

    let mut score = 0.0;

    // Trust YouTube's top-3 relevance rank (handles Arabic/transliterated titles)
    if rank == 0 {
        score += 18.0;
    } else if rank == 1 {
        score += 10.0;
    } else if rank == 2 {
        score += 5.0;
    }

    let orig_has_non_ascii = orig.title.chars().any(|c| !c.is_ascii());
    let cand_has_non_ascii = cand.title.chars().any(|c| !c.is_ascii());
    let cross_script = orig_has_non_ascii != cand_has_non_ascii;

    let title_sim = token_jaccard(&orig_title_norm, &cand_title_norm)
        .max(token_jaccard(&orig_title_clean, &cand_title_norm));
    score += title_sim * 60.0;

    if cand_title_norm == orig_title_norm || cand_title_norm == orig_title_clean {
        score += 22.0;
    } else if (!orig_title_clean.is_empty() && cand_title_norm.contains(&orig_title_clean))
        || (!cand_title_norm.is_empty() && orig_title_clean.contains(&cand_title_norm))
    {
        score += 12.0;
    } else if title_sim == 0.0 && !cross_script {
        score -= 85.0;
    }

    let primary_artist = normalize_text(
        orig.artist
            .split(&[',', '&'][..])
            .next()
            .unwrap_or(&orig.artist),
    );
    let primary_first_token = primary_artist.split_whitespace().next().unwrap_or("");
    let artist_sim = token_jaccard(&orig_artist_norm, &cand_artist_norm);
    score += artist_sim * 30.0;

    let artist_token_matched = !primary_first_token.is_empty()
        && (cand_artist_norm.contains(primary_first_token)
            || cand_title_norm.contains(primary_first_token));

    if !primary_artist.is_empty() && cand_artist_norm.contains(&primary_artist) {
        score += 45.0;
    } else if !primary_artist.is_empty() && cand_title_norm.contains(&primary_artist) {
        score -= 10.0;
    } else if !artist_token_matched && !primary_first_token.is_empty() {
        score -= 55.0;
    }

    if orig.duration_ms > 0 && cand.duration_ms > 0 {
        let diff_sec = (orig.duration_ms - cand.duration_ms).abs() as f64 / 1000.0;
        if diff_sec <= 5.0 {
            score += 36.0;
        } else if diff_sec <= 12.0 {
            score += 24.0;
        } else if diff_sec <= 20.0 {
            score += 2.0;
        } else if diff_sec > 60.0 {
            score -= 70.0;
        } else if diff_sec > 30.0 {
            score -= 48.0;
        } else {
            score -= 22.0;
        }
    }

    let cand_artist_lower = cand.artist.to_ascii_lowercase();
    if cand_artist_lower.ends_with(" - topic") || cand_artist_lower.contains("topic") {
        score += 14.0;
    }
    if cand.album.trim().len() > 1 && !cand.album.eq_ignore_ascii_case("single") {
        score += 6.0;
    }

    let orig_lower = orig.title.to_ascii_lowercase();
    let cand_lower = cand.title.to_ascii_lowercase();
    for kw in VARIANT_KEYWORDS {
        let in_orig = orig_lower.contains(kw);
        let in_cand = cand_lower.contains(kw);
        if in_cand && !in_orig {
            score -= 60.0;
        } else if in_cand && in_orig {
            score += 14.0;
        }
    }

    score
}

// ─── Stream Resolution ────────────────────────────────────────────────────────

async fn fetch_innertube_ios_audio_url(http: &Client, video_id: &str) -> Result<StreamInfo, String> {
    let body = json!({
        "context": {
            "client": {
                "clientName": "IOS",
                "clientVersion": "20.10.4",
                "deviceMake": "Apple",
                "deviceModel": "iPhone16,2",
                "osName": "iPhone",
                "osVersion": "18.3.2.22D82",
                "hl": "en",
                "gl": "US"
            }
        },
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true
    });

    let resp = http
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("Content-Type", "application/json")
        .header("User-Agent", IOS_UA)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("InnerTube IOS request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("InnerTube IOS HTTP {}", resp.status()));
    }

    let v: Value = resp
        .json()
        .await
        .map_err(|e| format!("InnerTube IOS JSON error: {e}"))?;

    let status = v
        .pointer("/playabilityStatus/status")
        .and_then(|x| x.as_str())
        .unwrap_or("UNKNOWN");
    if status != "OK" {
        return Err(format!("InnerTube IOS playabilityStatus={status}"));
    }

    let formats = v
        .pointer("/streamingData/adaptiveFormats")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "No adaptiveFormats in InnerTube IOS response".to_string())?;

    // Prefer audio/mp4 (itag 140 / AAC) or audio/mpeg which symphonia decodes natively
    let mut best: Option<(u8, i64, StreamInfo)> = None;

    for f in formats {
        let mime = f.get("mimeType").and_then(|x| x.as_str()).unwrap_or("");
        if !mime.starts_with("audio/mp4") && !mime.starts_with("audio/mpeg") {
            continue;
        }
        let Some(url) = f
            .get("url")
            .and_then(|x| x.as_str())
            .filter(|u| u.starts_with("http"))
        else {
            continue;
        };
        let itag = f.get("itag").and_then(|x| x.as_u64()).unwrap_or(0);
        let tier: u8 = if itag == 140 { 2 } else { 1 };
        let bitrate = f.get("bitrate").and_then(|x| x.as_i64()).unwrap_or(0);
        let dur_ms = f
            .get("approxDurationMs")
            .and_then(|x| {
                x.as_i64()
                    .or_else(|| x.as_str().and_then(|s| s.parse::<i64>().ok()))
            })
            .unwrap_or(0);
        let content_length = f.get("contentLength").and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_str().and_then(|s| s.parse::<u64>().ok()))
        });

        let replace = match &best {
            None => true,
            Some((bt, bb, _)) => tier > *bt || (tier == *bt && bitrate > *bb),
        };
        if replace {
            best = Some((
                tier,
                bitrate,
                StreamInfo {
                    url: url.to_string(),
                    duration_ms: dur_ms,
                    content_length,
                    is_ios: true,
                },
            ));
        }
    }

    best.map(|(_, _, info)| info)
        .ok_or_else(|| "No playable audio/mp4 format in InnerTube IOS response".to_string())
}

async fn fetch_ytdlp_audio_url(video_id: &str) -> Result<StreamInfo, String> {
    let url = format!("https://music.youtube.com/watch?v={video_id}");
    let out = tokio::process::Command::new("yt-dlp")
        .args([
            "-f",
            "bestaudio[ext=m4a]/bestaudio",
            "-g",
            "--no-warnings",
            &url,
        ])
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
    Ok(StreamInfo {
        url: direct,
        duration_ms: 0,
        content_length: None,
        is_ios: false,
    })
}
