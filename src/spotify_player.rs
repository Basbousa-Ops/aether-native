//! Direct Spotify 320kbps OGG Vorbis playback engine via `librespot` 0.8.
//!
//! Connects using the user's existing `spotify_access_token` from `aether.db`
//! (`Credentials::with_access_token`). Detects Premium vs Free account tier.
//! - **Premium:** Streams the exact 320kbps Spotify track directly via `librespot-playback`
//!   (`rodio` backend) with zero YouTube matching, ~10 MB RAM, and <1% CPU.
//! - **Free / Error:** Cleanly returns `Err(reason)` so the caller falls back to the
//!   native `AudioEngine` with exact Deezer ISRC -> YTM studio matching.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librespot_core::authentication::Credentials;
use librespot_core::config::SessionConfig;
use librespot_core::session::Session;
use librespot_core::spotify_id::SpotifyId;
use librespot_core::SpotifyUri;
use librespot_playback::audio_backend;
use librespot_playback::config::{AudioFormat, Bitrate, PlayerConfig};
use librespot_playback::mixer::{self, Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEvent};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Default)]
pub struct SpotifyPlayerSnapshot {
    pub is_premium: bool,
    pub connected: bool,
    pub is_playing: bool,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub track_ended: bool,
}

enum Cmd {
    LoadAndPlay {
        spotify_id: String,
        duration_ms: i64,
    },
    Play,
    Pause,
    TogglePlayPause,
    Stop,
    Seek(u32),
    SetVolume(f32),
}

pub struct SpotifyPlayerEngine {
    tx: mpsc::UnboundedSender<Cmd>,
    snapshot: Arc<Mutex<SpotifyPlayerSnapshot>>,
}

impl fmt::Debug for SpotifyPlayerEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpotifyPlayerEngine").finish()
    }
}

impl SpotifyPlayerEngine {
    /// Attempts to connect a `librespot` Session using the given Spotify access token.
    /// Returns `Ok(engine)` if Premium (or non-free/unknown) and ready, or `Err(reason)` for explicit Free / failure.
    pub async fn connect(access_token: String) -> Result<Self, String> {
        let session = Session::new(SessionConfig::default(), None);
        session
            .connect(Credentials::with_access_token(access_token), false)
            .await
            .map_err(|e| format!("librespot connect failed: {e}"))?;

        // Wait up to 1.2s for Spotify's ProductInfo AP packet to populate user attributes
        let mut account_type = String::new();
        for _ in 0..24 {
            let t = session
                .get_user_attribute("type")
                .or_else(|| session.get_user_attribute("product"))
                .unwrap_or_default()
                .to_lowercase();
            if !t.is_empty() {
                account_type = t;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // Only treat as Free if Spotify explicitly reports "free" or "open"
        let is_explicit_free = account_type == "free" || account_type == "open";
        let is_premium = !is_explicit_free;

        tracing::info!(
            "[Librespot] Connected as user='{}' account_type='{}' premium={}",
            session.username(),
            account_type,
            is_premium
        );

        if !is_premium {
            session.shutdown();
            return Err(format!(
                "Spotify account tier is '{account_type}' (Free tier — using exact ISRC native audio engine)"
            ));
        }

        let backend = audio_backend::find(Some("rodio".to_string()))
            .or_else(|| audio_backend::find(None))
            .ok_or_else(|| "No librespot audio backend available".to_string())?;

        let mixer_builder = mixer::find(None)
            .ok_or_else(|| "No software mixer available for librespot".to_string())?;
        let mixer: Arc<dyn Mixer> = mixer_builder(MixerConfig::default())
            .map_err(|e| format!("Failed to initialize librespot mixer: {e}"))?;
        mixer.set_volume((0.85_f32 * 65535.0) as u16);

        let player_config = PlayerConfig {
            bitrate: Bitrate::Bitrate320,
            ..Default::default()
        };

        let player = Player::new(
            player_config,
            session.clone(),
            mixer.get_soft_volume(),
            move || backend(None, AudioFormat::default()),
        );

        let snapshot = Arc::new(Mutex::new(SpotifyPlayerSnapshot {
            is_premium: true,
            connected: true,
            is_playing: false,
            position_ms: 0,
            duration_ms: 0,
            track_ended: false,
        }));

        let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
        let snap_cmd = snapshot.clone();
        let snap_evt = snapshot.clone();

        // Spawn event listener for real-time playback state & track-end detection
        let mut evt_rx = player.get_player_event_channel();
        tokio::spawn(async move {
            let mut last_sync = Instant::now();
            while let Some(evt) = evt_rx.recv().await {
                if let Ok(mut s) = snap_evt.lock() {
                    match evt {
                        PlayerEvent::Playing { position_ms, .. } => {
                            s.is_playing = true;
                            s.position_ms = position_ms as i64;
                            s.track_ended = false;
                            last_sync = Instant::now();
                        }
                        PlayerEvent::Paused { position_ms, .. } => {
                            s.is_playing = false;
                            s.position_ms = position_ms as i64;
                        }
                        PlayerEvent::TrackChanged { audio_item } => {
                            s.duration_ms = audio_item.duration_ms as i64;
                        }
                        PlayerEvent::PositionCorrection { position_ms, .. }
                        | PlayerEvent::Seeked { position_ms, .. } => {
                            s.position_ms = position_ms as i64;
                            last_sync = Instant::now();
                        }
                        PlayerEvent::EndOfTrack { .. } => {
                            s.is_playing = false;
                            s.track_ended = true;
                        }
                        PlayerEvent::Stopped { .. } => {
                            s.is_playing = false;
                        }
                        PlayerEvent::Unavailable { .. } => {
                            s.is_playing = false;
                            tracing::warn!("[Librespot] Track unavailable");
                        }
                        _ => {
                            let _ = last_sync;
                        }
                    }
                }
            }
        });

        // Spawn command processor
        tokio::spawn(async move {
            let mut playing = false;
            while let Some(cmd) = rx.recv().await {
                match cmd {
                    Cmd::LoadAndPlay {
                        spotify_id,
                        duration_ms,
                    } => {
                        let clean_id = spotify_id
                            .trim()
                            .strip_prefix("spotify:track:")
                            .unwrap_or(spotify_id.trim());
                        match SpotifyId::from_base62(clean_id) {
                            Ok(track_id) => {
                                tracing::info!("[Librespot] Streaming 320kbps spotify:track:{clean_id}");
                                if let Ok(mut s) = snap_cmd.lock() {
                                    s.duration_ms = duration_ms;
                                    s.position_ms = 0;
                                    s.track_ended = false;
                                    s.is_playing = true;
                                }
                                player.load(SpotifyUri::Track { id: track_id }, true, 0);
                                playing = true;
                            }
                            Err(e) => {
                                tracing::error!("[Librespot] Invalid track ID '{clean_id}': {e}");
                            }
                        }
                    }
                    Cmd::Play => {
                        player.play();
                        playing = true;
                        if let Ok(mut s) = snap_cmd.lock() {
                            s.is_playing = true;
                        }
                    }
                    Cmd::Pause => {
                        player.pause();
                        playing = false;
                        if let Ok(mut s) = snap_cmd.lock() {
                            s.is_playing = false;
                        }
                    }
                    Cmd::TogglePlayPause => {
                        if playing {
                            player.pause();
                            playing = false;
                        } else {
                            player.play();
                            playing = true;
                        }
                        if let Ok(mut s) = snap_cmd.lock() {
                            s.is_playing = playing;
                        }
                    }
                    Cmd::Stop => {
                        player.stop();
                        playing = false;
                        if let Ok(mut s) = snap_cmd.lock() {
                            s.is_playing = false;
                            s.position_ms = 0;
                        }
                    }
                    Cmd::Seek(pos_ms) => {
                        player.seek(pos_ms);
                        if let Ok(mut s) = snap_cmd.lock() {
                            s.position_ms = pos_ms as i64;
                        }
                    }
                    Cmd::SetVolume(vol) => {
                        let clamped = vol.clamp(0.0, 1.0);
                        mixer.set_volume((clamped * 65535.0) as u16);
                    }
                }
            }
            session.shutdown();
        });

        Ok(Self { tx, snapshot })
    }

    pub fn load_and_play(&self, spotify_id: String, duration_ms: i64) {
        let _ = self.tx.send(Cmd::LoadAndPlay {
            spotify_id,
            duration_ms,
        });
    }

    #[allow(dead_code)]
    pub fn play(&self) {
        let _ = self.tx.send(Cmd::Play);
    }

    pub fn toggle_play_pause(&self) {
        let _ = self.tx.send(Cmd::TogglePlayPause);
    }

    #[allow(dead_code)]
    pub fn pause(&self) {
        let _ = self.tx.send(Cmd::Pause);
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    pub fn seek(&self, pos: Duration) {
        let _ = self.tx.send(Cmd::Seek(pos.as_millis() as u32));
    }

    pub fn set_volume(&self, volume_0_to_1: f32) {
        let _ = self.tx.send(Cmd::SetVolume(volume_0_to_1));
    }

    pub fn snapshot(&self) -> SpotifyPlayerSnapshot {
        self.snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }
}
