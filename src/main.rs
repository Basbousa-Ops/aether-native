#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod db;
mod lyrics;
mod models;
mod spotify;
mod spotify_player;
mod taskbar;
mod theme;
mod ytm;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use iced::widget::{
    button, column, container, horizontal_space, image, row, scrollable, slider, text, text_input,
    vertical_space, Column, Row,
};
use iced::{Alignment, ContentFit, Element, Length, Size, Subscription, Task, Theme};
use reqwest::Client;
use tokio::sync::mpsc;

use crate::audio::{AudioCommand, AudioEngine};
use crate::db::Database;
use crate::models::{HomeSection, LoopyConfig, LyricsData, Playlist, SpotifyAuthStatus, Track};
use crate::spotify_player::SpotifyPlayerEngine;
use crate::taskbar::TaskbarAction;

const MAX_ARTWORK_CACHE: usize = 60;
const ARTWORK_THUMB_SIZE: u32 = 128;

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "aether_native=info".into()),
        )
        .init();

    let window_icon = load_window_icon();

    iced::application("Aether Native", AetherApp::update, AetherApp::view)
        .theme(AetherApp::theme)
        .subscription(AetherApp::subscription)
        .window(iced::window::Settings {
            size: Size::new(1240.0, 800.0),
            min_size: Some(Size::new(920.0, 620.0)),
            icon: window_icon,
            ..Default::default()
        })
        .run_with(AetherApp::new)
}

fn load_window_icon() -> Option<iced::window::Icon> {
    static EMBEDDED_ICON: &[u8] = include_bytes!("../assets/aether_icon_512.png");
    if let Ok(icon) = iced::window::icon::from_file_data(EMBEDDED_ICON, None) {
        return Some(icon);
    }
    let fallback = PathBuf::from("assets/aether_icon_512.png");
    if fallback.exists() {
        if let Ok(icon) = iced::window::icon::from_file(&fallback) {
            return Some(icon);
        }
    }
    None
}

fn resolve_db_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let p = PathBuf::from(appdata)
            .join("com.aether.player")
            .join("aether.db");
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        return p;
    }
    PathBuf::from("aether.db")
}

/// Helper for text with full Arabic RTL & Unicode shaping.
fn shaped_text<'a>(s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).shaping(text::Shaping::Advanced)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NavView {
    Home,
    Search,
    Lyrics,
    Library,
    LikedSongs,
    Playlist(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveBackend {
    None,
    Librespot,
    FallbackAudio,
}

#[derive(Debug, Clone)]
enum Message {
    BootstrapLoaded {
        spotify_status: SpotifyAuthStatus,
        playlists: Vec<Playlist>,
        favorites: Vec<Track>,
    },
    LibrespotReady(Result<Arc<SpotifyPlayerEngine>, String>),
    HomeLoaded {
        spotify_sections: Vec<HomeSection>,
    },
    ArtworkLoaded {
        url: String,
        handle: Option<image::Handle>,
    },
    Navigate(NavView),
    SearchInputChanged(String),
    SearchSubmitted,
    SearchCompleted(Result<Vec<Track>, String>),
    PlayTrack {
        track: Track,
        queue: Vec<Track>,
        index: usize,
    },
    AudioResolved {
        track: Track,
        result: Result<(Vec<u8>, i64), String>,
    },
    LyricsLoaded(Result<LyricsData, String>),
    TogglePlayPause,
    NextTrack,
    PrevTrack,
    SeekChanged(f32),
    VolumeChanged(f32),
    ToggleLoopy,
    SetLoopyA,
    SetLoopyB,
    ClearLoopy,
    Tick,
    TaskbarEvent(TaskbarAction),
}

struct AetherApp {
    db: Arc<Database>,
    http: Client,
    audio: Arc<AudioEngine>,
    librespot: Option<Arc<SpotifyPlayerEngine>>,
    active_backend: ActiveBackend,
    taskbar_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<TaskbarAction>>>,

    view: NavView,
    status_banner: String,

    spotify_status: SpotifyAuthStatus,
    playlists: Vec<Playlist>,
    favorites: Vec<Track>,

    spotify_sections: Vec<HomeSection>,
    home_loading: bool,

    // Bounded 60-thumbnail (128x128) in-memory artwork cache (<4 MB total)
    artwork_cache: HashMap<String, image::Handle>,
    artwork_order: VecDeque<String>,
    artwork_inflight: HashSet<String>,

    search_query: String,
    search_results: Vec<Track>,
    search_loading: bool,

    queue: Vec<Track>,
    queue_index: usize,
    current_track: Option<Track>,
    is_playing: bool,
    is_buffering: bool,
    position_ms: i64,
    duration_ms: i64,
    volume: f32,

    lyrics: Option<LyricsData>,
    loopy: LoopyConfig,
}

impl AetherApp {
    fn new() -> (Self, Task<Message>) {
        let db_path = resolve_db_path();
        tracing::info!("[AetherNative] Opening shared DB: {}", db_path.display());
        let db = Arc::new(Database::open(&db_path).expect("Failed to open aether.db"));
        let http = Client::builder()
            .timeout(Duration::from_secs(25))
            .build()
            .expect("Failed to build reqwest client");
        let audio = Arc::new(AudioEngine::spawn());

        let (tb_tx, tb_rx) = mpsc::unbounded_channel();
        taskbar::install_taskbar_controls(tb_tx);

        let app = Self {
            db: db.clone(),
            http: http.clone(),
            audio,
            librespot: None,
            active_backend: ActiveBackend::None,
            taskbar_rx: Arc::new(tokio::sync::Mutex::new(tb_rx)),
            view: NavView::Home,
            status_banner: "Pure Rust • Zero WebView2 • Liquid Glass".to_string(),
            spotify_status: SpotifyAuthStatus {
                connected: false,
                display_name: None,
                product: None,
                client_id: None,
                avatar_url: None,
            },
            playlists: Vec::new(),
            favorites: Vec::new(),
            spotify_sections: Vec::new(),
            home_loading: true,
            artwork_cache: HashMap::with_capacity(MAX_ARTWORK_CACHE),
            artwork_order: VecDeque::with_capacity(MAX_ARTWORK_CACHE),
            artwork_inflight: HashSet::new(),
            search_query: String::new(),
            search_results: Vec::new(),
            search_loading: false,
            queue: Vec::new(),
            queue_index: 0,
            current_track: None,
            is_playing: false,
            is_buffering: false,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.85,
            lyrics: None,
            loopy: LoopyConfig {
                track_id: String::new(),
                loop_enabled: false,
                start_sec: None,
                end_sec: None,
                skip_zones: Vec::new(),
            },
        };

        let db_boot = db.clone();
        let boot_task = Task::perform(
            async move {
                let spotify_status = spotify::spotify_get_status(&db_boot).unwrap_or(
                    SpotifyAuthStatus {
                        connected: false,
                        display_name: None,
                        product: None,
                        client_id: None,
                        avatar_url: None,
                    },
                );
                let playlists = db_boot
                    .get_playlists()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|p| p.source == "spotify" || p.source == "local")
                    .collect();
                let favorites = db_boot.get_favorites().unwrap_or_default();
                Message::BootstrapLoaded {
                    spotify_status,
                    playlists,
                    favorites,
                }
            },
            |m| m,
        );

        let db_librespot = db.clone();
        let librespot_task = Task::perform(
            async move {
                let token = db_librespot
                    .get_setting("spotify_access_token")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                if token.is_empty() {
                    return Err("No Spotify access token in aether.db".to_string());
                }
                SpotifyPlayerEngine::connect(token).await.map(Arc::new)
            },
            Message::LibrespotReady,
        );

        let db_home = db;
        let http_home = http;
        let home_task = Task::perform(
            async move {
                let spotify_sections = spotify::spotify_home(&db_home, &http_home)
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!("[Home] Spotify home failed: {e}");
                        Vec::new()
                    });
                tracing::info!(
                    "[Home] Loaded {} Spotify sections",
                    spotify_sections.len()
                );
                Message::HomeLoaded { spotify_sections }
            },
            |m| m,
        );

        (app, Task::batch([boot_task, librespot_task, home_task]))
    }

    fn theme(&self) -> Theme {
        theme::app_theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        // Strict resource budget: 0.00% idle CPU when paused/stopped, 500ms tick when playing (<1% CPU)
        let timer = if self.is_playing || self.is_buffering {
            iced::time::every(Duration::from_millis(500)).map(|_| Message::Tick)
        } else {
            Subscription::none()
        };

        let rx = self.taskbar_rx.clone();
        let taskbar_sub = iced::Subscription::run_with_id(
            "taskbar-events",
            iced::stream::channel(16, move |mut output| async move {
                let mut guard = rx.lock().await;
                while let Some(action) = guard.recv().await {
                    let _ = output.try_send(Message::TaskbarEvent(action));
                }
                std::future::pending::<()>().await;
            }),
        );

        Subscription::batch([timer, taskbar_sub])
    }

    fn queue_artwork_fetches(&mut self, urls: Vec<String>) -> Task<Message> {
        let mut tasks = Vec::new();
        for url in urls {
            if url.is_empty()
                || self.artwork_cache.contains_key(&url)
                || self.artwork_inflight.contains(&url)
            {
                continue;
            }
            self.artwork_inflight.insert(url.clone());
            let http = self.http.clone();
            tasks.push(Task::perform(
                async move {
                    let handle = fetch_and_resize_artwork(&http, &url).await;
                    Message::ArtworkLoaded { url, handle }
                },
                |m| m,
            ));
            if tasks.len() >= 24 {
                break;
            }
        }
        Task::batch(tasks)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::BootstrapLoaded {
                spotify_status,
                playlists,
                favorites,
            } => {
                tracing::info!(
                    "[Bootstrap] Spotify connected={} ({:?}), playlists={}, favorites={}",
                    spotify_status.connected,
                    spotify_status.display_name,
                    playlists.len(),
                    favorites.len()
                );
                let mut art_urls: Vec<String> = favorites
                    .iter()
                    .take(15)
                    .map(|t| t.artwork_url.clone())
                    .collect();
                for pl in playlists.iter().take(15) {
                    if !pl.artwork_url.is_empty() {
                        art_urls.push(pl.artwork_url.clone());
                    }
                }
                self.spotify_status = spotify_status;
                self.playlists = playlists;
                self.favorites = favorites;
                self.queue_artwork_fetches(art_urls)
            }
            Message::LibrespotReady(res) => {
                match res {
                    Ok(engine) => {
                        tracing::info!("[Librespot] Direct 320kbps Spotify Premium playback ready!");
                        self.librespot = Some(engine);
                        self.status_banner =
                            "Spotify Premium • Direct 320kbps Librespot Ready".to_string();
                    }
                    Err(reason) => {
                        tracing::info!("[Librespot] Falling back to native audio engine: {reason}");
                    }
                }
                Task::none()
            }
            Message::HomeLoaded { spotify_sections } => {
                let mut art_urls = Vec::new();
                for sec in &spotify_sections {
                    for tr in sec.items.iter().take(6) {
                        art_urls.push(tr.artwork_url.clone());
                    }
                    for c in sec.cards.iter().take(6) {
                        art_urls.push(c.artwork_url.clone());
                    }
                }
                self.spotify_sections = spotify_sections;
                self.home_loading = false;
                self.queue_artwork_fetches(art_urls)
            }
            Message::ArtworkLoaded { url, handle } => {
                self.artwork_inflight.remove(&url);
                if let Some(h) = handle {
                    if !self.artwork_cache.contains_key(&url) {
                        if self.artwork_order.len() >= MAX_ARTWORK_CACHE {
                            if let Some(oldest) = self.artwork_order.pop_front() {
                                self.artwork_cache.remove(&oldest);
                            }
                        }
                        self.artwork_order.push_back(url.clone());
                    }
                    self.artwork_cache.insert(url, h);
                }
                Task::none()
            }
            Message::Navigate(v) => {
                let mut art_urls = Vec::new();
                match &v {
                    NavView::LikedSongs => {
                        for t in self.favorites.iter().take(30) {
                            art_urls.push(t.artwork_url.clone());
                        }
                    }
                    NavView::Library => {
                        for pl in self.playlists.iter().take(30) {
                            art_urls.push(pl.artwork_url.clone());
                        }
                    }
                    NavView::Playlist(id) => {
                        if let Some(pl) = self.playlists.iter().find(|p| &p.id == id) {
                            for t in pl.tracks.iter().take(30) {
                                art_urls.push(t.artwork_url.clone());
                            }
                        }
                    }
                    _ => {}
                }
                self.view = v;
                self.queue_artwork_fetches(art_urls)
            }
            Message::SearchInputChanged(q) => {
                self.search_query = q;
                Task::none()
            }
            Message::SearchSubmitted => {
                let q = self.search_query.trim().to_string();
                if q.is_empty() {
                    return Task::none();
                }
                self.search_loading = true;
                self.view = NavView::Search;
                let db = self.db.clone();
                let http = self.http.clone();
                Task::perform(
                    async move {
                        let sp = spotify::spotify_search(&db, &http, &q).await?;
                        if sp.is_empty() {
                            Err("No Spotify results found".to_string())
                        } else {
                            Ok(sp)
                        }
                    },
                    Message::SearchCompleted,
                )
            }
            Message::SearchCompleted(res) => {
                self.search_loading = false;
                match res {
                    Ok(tracks) => {
                        let art_urls: Vec<String> =
                            tracks.iter().take(24).map(|t| t.artwork_url.clone()).collect();
                        self.search_results = tracks;
                        self.status_banner =
                            format!("Found {} Spotify results", self.search_results.len());
                        return self.queue_artwork_fetches(art_urls);
                    }
                    Err(e) => {
                        self.status_banner = format!("Search error: {e}");
                    }
                }
                Task::none()
            }
            Message::PlayTrack {
                track,
                queue,
                index,
            } => {
                self.queue = queue;
                self.queue_index = index;
                self.start_playing_track(track)
            }
            Message::AudioResolved { track, result } => {
                self.is_buffering = false;
                match result {
                    Ok((bytes, dur_ms)) => {
                        self.active_backend = ActiveBackend::FallbackAudio;
                        self.duration_ms = dur_ms.max(track.duration_ms);
                        self.audio.send(AudioCommand::LoadAndPlay {
                            track: track.clone(),
                            audio_bytes: bytes,
                            duration_ms: self.duration_ms,
                        });
                        self.audio
                            .send(AudioCommand::UpdateLoopy(self.loopy.clone()));
                        self.is_playing = true;
                        taskbar::update_taskbar_playing(true);
                        self.status_banner =
                            format!("Playing {} — {}", track.title, track.artist);
                        let _ = self.db.record_play(&track, 0);
                    }
                    Err(e) => {
                        self.status_banner = format!("Playback error: {e}");
                        tracing::error!("[Playback] {e}");
                    }
                }
                Task::none()
            }
            Message::LyricsLoaded(res) => {
                if let Ok(data) = res {
                    self.lyrics = Some(data);
                }
                Task::none()
            }
            Message::TogglePlayPause => {
                match self.active_backend {
                    ActiveBackend::Librespot => {
                        if let Some(ref sp) = self.librespot {
                            sp.toggle_play_pause();
                        }
                    }
                    ActiveBackend::FallbackAudio => {
                        self.audio.send(AudioCommand::TogglePlayPause);
                    }
                    ActiveBackend::None => {}
                }
                self.is_playing = !self.is_playing;
                taskbar::update_taskbar_playing(self.is_playing);
                Task::none()
            }
            Message::NextTrack => {
                if !self.queue.is_empty() && self.queue_index + 1 < self.queue.len() {
                    self.queue_index += 1;
                    let next = self.queue[self.queue_index].clone();
                    return self.start_playing_track(next);
                }
                Task::none()
            }
            Message::PrevTrack => {
                if self.position_ms > 3000 {
                    match self.active_backend {
                        ActiveBackend::Librespot => {
                            if let Some(ref sp) = self.librespot {
                                sp.seek(Duration::from_secs(0));
                            }
                        }
                        ActiveBackend::FallbackAudio => {
                            self.audio.send(AudioCommand::Seek(Duration::from_secs(0)));
                        }
                        ActiveBackend::None => {}
                    }
                    self.position_ms = 0;
                    return Task::none();
                }
                if !self.queue.is_empty() && self.queue_index > 0 {
                    self.queue_index -= 1;
                    let prev = self.queue[self.queue_index].clone();
                    return self.start_playing_track(prev);
                }
                Task::none()
            }
            Message::SeekChanged(val) => {
                let target_ms = val as i64;
                self.position_ms = target_ms;
                let dur = Duration::from_millis(target_ms.max(0) as u64);
                match self.active_backend {
                    ActiveBackend::Librespot => {
                        if let Some(ref sp) = self.librespot {
                            sp.seek(dur);
                        }
                    }
                    ActiveBackend::FallbackAudio => {
                        self.audio.send(AudioCommand::Seek(dur));
                    }
                    ActiveBackend::None => {}
                }
                Task::none()
            }
            Message::VolumeChanged(v) => {
                self.volume = v;
                self.audio.send(AudioCommand::SetVolume(v));
                if let Some(ref sp) = self.librespot {
                    sp.set_volume(v);
                }
                Task::none()
            }
            Message::ToggleLoopy => {
                self.loopy.loop_enabled = !self.loopy.loop_enabled;
                self.audio
                    .send(AudioCommand::UpdateLoopy(self.loopy.clone()));
                let _ = self.db.save_loopy(&self.loopy);
                Task::none()
            }
            Message::SetLoopyA => {
                self.loopy.start_sec = Some(self.position_ms as f64 / 1000.0);
                self.audio
                    .send(AudioCommand::UpdateLoopy(self.loopy.clone()));
                let _ = self.db.save_loopy(&self.loopy);
                Task::none()
            }
            Message::SetLoopyB => {
                self.loopy.end_sec = Some(self.position_ms as f64 / 1000.0);
                self.loopy.loop_enabled = true;
                self.audio
                    .send(AudioCommand::UpdateLoopy(self.loopy.clone()));
                let _ = self.db.save_loopy(&self.loopy);
                Task::none()
            }
            Message::ClearLoopy => {
                self.loopy.loop_enabled = false;
                self.loopy.start_sec = None;
                self.loopy.end_sec = None;
                self.audio
                    .send(AudioCommand::UpdateLoopy(self.loopy.clone()));
                let _ = self.db.save_loopy(&self.loopy);
                Task::none()
            }
            Message::Tick => {
                let mut ended = false;
                match self.active_backend {
                    ActiveBackend::Librespot => {
                        if let Some(ref sp) = self.librespot {
                            let snap = sp.snapshot();
                            self.is_playing = snap.is_playing;
                            if self.is_playing {
                                self.position_ms = (self.position_ms + 500).min(self.duration_ms.max(self.position_ms + 500));
                            }
                            if snap.position_ms > 0 && (snap.position_ms - self.position_ms).abs() > 1500 {
                                self.position_ms = snap.position_ms;
                            }
                            if snap.duration_ms > 0 {
                                self.duration_ms = snap.duration_ms;
                            }
                            ended = snap.track_ended;
                            // Loopy A-B support on Librespot too
                            if self.loopy.loop_enabled {
                                if let Some(b_sec) = self.loopy.end_sec {
                                    let b_ms = (b_sec * 1000.0) as i64;
                                    let a_ms = (self.loopy.start_sec.unwrap_or(0.0) * 1000.0) as i64;
                                    if self.position_ms >= b_ms {
                                        sp.seek(Duration::from_millis(a_ms.max(0) as u64));
                                        self.position_ms = a_ms;
                                    }
                                }
                            }
                        }
                    }
                    ActiveBackend::FallbackAudio => {
                        let snap = self.audio.snapshot();
                        self.is_playing = snap.is_playing;
                        self.position_ms = snap.position_ms;
                        if snap.duration_ms > 0 {
                            self.duration_ms = snap.duration_ms;
                        }
                        ended = snap.track_ended;
                    }
                    ActiveBackend::None => {}
                }
                taskbar::update_taskbar_playing(self.is_playing);
                if ended && self.queue_index + 1 < self.queue.len() {
                    self.queue_index += 1;
                    let next = self.queue[self.queue_index].clone();
                    return self.start_playing_track(next);
                }
                Task::none()
            }
            Message::TaskbarEvent(act) => match act {
                TaskbarAction::Previous => self.update(Message::PrevTrack),
                TaskbarAction::TogglePlayPause => self.update(Message::TogglePlayPause),
                TaskbarAction::Next => self.update(Message::NextTrack),
            },
        }
    }

    fn start_playing_track(&mut self, track: Track) -> Task<Message> {
        self.current_track = Some(track.clone());
        self.position_ms = 0;
        self.duration_ms = track.duration_ms;
        self.lyrics = None;
        self.loopy = self.db.get_loopy(&track.id).unwrap_or(LoopyConfig {
            track_id: track.id.clone(),
            loop_enabled: false,
            start_sec: None,
            end_sec: None,
            skip_zones: Vec::new(),
        });

        let art_task = self.queue_artwork_fetches(vec![track.artwork_url.clone()]);

        let db_lyr = self.db.clone();
        let http_lyr = self.http.clone();
        let track_lyr = track.clone();
        let lyrics_task = Task::perform(
            async move { lyrics::get_lyrics(&db_lyr, &http_lyr, &track_lyr, false).await },
            Message::LyricsLoaded,
        );

        // If Premium Librespot is connected and track has a Spotify ID, stream 320kbps directly!
        let sp_id = track
            .spotify_id
            .clone()
            .or_else(|| {
                if track.source == "spotify" && track.id.len() == 22 {
                    Some(track.id.clone())
                } else {
                    None
                }
            });

        if let (Some(ref sp_engine), Some(sid)) = (&self.librespot, sp_id) {
            self.audio.send(AudioCommand::Stop);
            self.active_backend = ActiveBackend::Librespot;
            self.is_buffering = false;
            self.is_playing = true;
            sp_engine.load_and_play(sid, track.duration_ms);
            taskbar::update_taskbar_playing(true);
            self.status_banner = format!("320kbps Direct • {} — {}", track.title, track.artist);
            let _ = self.db.record_play(&track, 0);
            return Task::batch([art_task, lyrics_task]);
        }

        // Fallback for Free accounts or non-Spotify tracks
        if let Some(ref sp_engine) = self.librespot {
            sp_engine.stop();
        }
        self.is_buffering = true;
        self.status_banner = format!("Resolving stream for {}...", track.title);

        let db_audio = self.db.clone();
        let http_audio = self.http.clone();
        let track_audio = track;
        let audio_task = Task::perform(
            async move {
                let res =
                    audio::resolve_and_download_track(&db_audio, &http_audio, &track_audio).await;
                Message::AudioResolved {
                    track: track_audio,
                    result: res,
                }
            },
            |m| m,
        );

        Task::batch([art_task, audio_task, lyrics_task])
    }

    fn view_artwork<'a>(&'a self, url: &str, size: f32) -> Element<'a, Message> {
        if let Some(handle) = self.artwork_cache.get(url) {
            container(
                image(handle.clone())
                    .width(size)
                    .height(size)
                    .content_fit(ContentFit::Cover),
            )
            .width(size)
            .height(size)
            .style(theme::transparent_style)
            .into()
        } else {
            container(text("♪").size((size * 0.42).max(14.0)).color(theme::TEXT_MUTED))
                .width(size)
                .height(size)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(theme::artwork_placeholder_style)
                .into()
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let sidebar = self.view_sidebar();
        let main_content = match &self.view {
            NavView::Home => self.view_home(),
            NavView::Search => self.view_search(),
            NavView::Lyrics => self.view_lyrics(),
            NavView::Library => self.view_library(),
            NavView::LikedSongs => self.view_liked_songs(),
            NavView::Playlist(id) => self.view_playlist(id),
        };
        let player_bar = self.view_player_bar();

        let body = row![
            sidebar,
            container(main_content)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(22)
        ]
        .height(Length::Fill);

        container(column![body, player_bar].width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::app_bg_style)
            .into()
    }

    fn view_sidebar(&self) -> Element<'_, Message> {
        let brand = column![
            text("AETHER").size(22).color(theme::TEXT_PRIMARY),
            text("NATIVE • LIQUID GLASS")
                .size(10)
                .color(theme::ACCENT_CYAN),
        ]
        .spacing(2);

        let nav_items = column![
            self.nav_btn("⌂  Home", NavView::Home),
            self.nav_btn("⌕  Search", NavView::Search),
            self.nav_btn("♪  Spicy Lyrics", NavView::Lyrics),
            self.nav_btn("▤  Library", NavView::Library),
            self.nav_btn(
                &format!("♥  Liked Songs ({})", self.favorites.len()),
                NavView::LikedSongs
            ),
        ]
        .spacing(4);

        let tier_label = if self.librespot.is_some() {
            "Spotify Premium • 320kbps"
        } else if self.spotify_status.connected {
            "Spotify Connected"
        } else {
            "Spotify Offline"
        };

        let sp_badge = container(
            shaped_text(if self.spotify_status.connected {
                format!(
                    "{} • {}",
                    self.spotify_status
                        .display_name
                        .as_deref()
                        .unwrap_or("User"),
                    if self.librespot.is_some() {
                        "320k"
                    } else {
                        "Free"
                    }
                )
            } else {
                tier_label.to_string()
            })
            .size(11),
        )
        .padding([5, 10])
        .style(theme::badge_style(if self.spotify_status.connected {
            theme::ACCENT_SPOTIFY
        } else {
            theme::TEXT_MUTED
        }));

        let mut pl_col = Column::new().spacing(4);
        pl_col = pl_col.push(text("PLAYLISTS").size(11).color(theme::TEXT_MUTED));
        for pl in &self.playlists {
            let active = self.view == NavView::Playlist(pl.id.clone());
            pl_col = pl_col.push(
                button(
                    shaped_text(format!("{} ({})", truncate(&pl.name, 20), pl.track_count))
                        .size(12),
                )
                .width(Length::Fill)
                .padding([6, 10])
                .style(theme::nav_button_style(active))
                .on_press(Message::Navigate(NavView::Playlist(pl.id.clone()))),
            );
        }

        let content = column![
            brand,
            vertical_space().height(12),
            nav_items,
            vertical_space().height(10),
            sp_badge,
            vertical_space().height(12),
            scrollable(pl_col)
                .height(Length::Fill)
                .style(theme::scrollable_style),
        ]
        .spacing(6)
        .padding(16)
        .width(244)
        .height(Length::Fill);

        container(content).style(theme::sidebar_style).into()
    }

    fn nav_btn<'a>(&self, label: &str, target: NavView) -> Element<'a, Message> {
        let active = self.view == target;
        button(shaped_text(label.to_string()).size(14))
            .width(Length::Fill)
            .padding([9, 12])
            .style(theme::nav_button_style(active))
            .on_press(Message::Navigate(target))
            .into()
    }

    fn view_home(&self) -> Element<'_, Message> {
        let header = row![
            column![
                text("Home").size(28).color(theme::TEXT_PRIMARY),
                shaped_text(&self.status_banner)
                    .size(12)
                    .color(theme::TEXT_SECONDARY),
            ]
            .spacing(2),
            horizontal_space(),
            container(
                text(if self.librespot.is_some() {
                    "SPOTIFY 320KBPS"
                } else {
                    "SPOTIFY"
                })
                .size(10)
            )
            .padding([4, 10])
            .style(theme::badge_style(theme::ACCENT_SPOTIFY)),
        ]
        .align_y(Alignment::Center);

        let mut sections_col = Column::new().spacing(24);

        if self.home_loading {
            sections_col = sections_col.push(
                container(
                    text("Loading personalized Spotify feed...")
                        .size(14)
                        .color(theme::TEXT_SECONDARY),
                )
                .padding(24)
                .style(theme::glass_card_style),
            );
        } else if self.spotify_sections.is_empty() {
            sections_col = sections_col.push(
                container(
                    text("No Spotify feed sections loaded yet. Try Search or Liked Songs.")
                        .size(14)
                        .color(theme::TEXT_SECONDARY),
                )
                .padding(24)
                .style(theme::glass_card_style),
            );
        } else {
            for sec in &self.spotify_sections {
                let sec_header = shaped_text(&sec.title)
                    .size(19)
                    .color(theme::TEXT_PRIMARY);

                let mut tracks: Vec<Track> = sec.items.clone();
                if tracks.is_empty() {
                    for c in &sec.cards {
                        if let Some(ref t) = c.track {
                            tracks.push(t.clone());
                        }
                    }
                }

                let mut cards_row = Row::new().spacing(14);
                if !tracks.is_empty() {
                    for (idx, tr) in tracks.iter().take(6).enumerate() {
                        let is_curr = self
                            .current_track
                            .as_ref()
                            .map(|c| c.id == tr.id)
                            .unwrap_or(false);
                        let card = button(
                            column![
                                self.view_artwork(&tr.artwork_url, 132.0),
                                vertical_space().height(6),
                                shaped_text(truncate(&tr.title, 20))
                                    .size(13)
                                    .color(theme::TEXT_PRIMARY),
                                shaped_text(truncate(&tr.artist, 20))
                                    .size(11)
                                    .color(theme::TEXT_SECONDARY),
                            ]
                            .spacing(3)
                            .width(132),
                        )
                        .padding(12)
                        .style(theme::track_row_button_style(is_curr))
                        .on_press(Message::PlayTrack {
                            track: tr.clone(),
                            queue: tracks.clone(),
                            index: idx,
                        });
                        cards_row = cards_row.push(card);
                    }
                } else {
                    for c in sec.cards.iter().take(6) {
                        let card = container(
                            column![
                                self.view_artwork(&c.artwork_url, 132.0),
                                vertical_space().height(6),
                                shaped_text(truncate(&c.title, 20))
                                    .size(13)
                                    .color(theme::TEXT_PRIMARY),
                                shaped_text(truncate(&c.subtitle, 20))
                                    .size(11)
                                    .color(theme::TEXT_SECONDARY),
                            ]
                            .spacing(3)
                            .width(132),
                        )
                        .padding(12)
                        .style(theme::glass_card_style);
                        cards_row = cards_row.push(card);
                    }
                }

                sections_col = sections_col.push(column![sec_header, cards_row].spacing(10));
            }
        }

        column![
            header,
            vertical_space().height(16),
            scrollable(sections_col)
                .height(Length::Fill)
                .style(theme::scrollable_style),
        ]
        .into()
    }

    fn view_search(&self) -> Element<'_, Message> {
        let search_bar = row![
            text_input(
                "Search Spotify songs, artists, or lyrics...",
                &self.search_query
            )
            .on_input(Message::SearchInputChanged)
            .on_submit(Message::SearchSubmitted)
            .padding(12)
            .size(14)
            .style(theme::search_input_style),
            button(
                text(if self.search_loading {
                    "Searching..."
                } else {
                    "Search"
                })
                .size(14)
            )
            .padding([12, 22])
            .style(theme::accent_button_style)
            .on_press(Message::SearchSubmitted),
        ]
        .spacing(10);

        let list = self.view_track_list(
            &self.search_results,
            "Type a query and press Enter to search Spotify.",
        );

        column![
            text("Search").size(26).color(theme::TEXT_PRIMARY),
            vertical_space().height(12),
            search_bar,
            vertical_space().height(16),
            list,
        ]
        .into()
    }

    fn view_lyrics(&self) -> Element<'_, Message> {
        let header = if let Some(ref tr) = self.current_track {
            column![
                text("Spicy Lyrics").size(26).color(theme::TEXT_PRIMARY),
                shaped_text(format!("{} — {}", tr.title, tr.artist))
                    .size(14)
                    .color(theme::ACCENT_CYAN),
            ]
            .spacing(2)
        } else {
            column![
                text("Spicy Lyrics").size(26).color(theme::TEXT_PRIMARY),
                text("Play a track to view real-time synced LRCLIB lyrics (English + Arabic RTL)")
                    .size(13)
                    .color(theme::TEXT_SECONDARY),
            ]
            .spacing(2)
        };

        let mut col = Column::new().spacing(12).padding([12, 20]);
        if let Some(ref lyr) = self.lyrics {
            let pos = self.position_ms + lyr.offset_ms;
            if lyr.lines.is_empty() {
                col = col.push(
                    shaped_text(&lyr.plain_text)
                        .size(16)
                        .color(theme::TEXT_SECONDARY),
                );
            } else {
                for (i, line) in lyr.lines.iter().enumerate() {
                    let next_start = lyr
                        .lines
                        .get(i + 1)
                        .map(|n| n.start_ms)
                        .unwrap_or(i64::MAX);
                    let active = pos >= line.start_ms && pos < next_start;
                    let color = if active {
                        theme::TEXT_PRIMARY
                    } else if pos >= next_start {
                        theme::TEXT_MUTED
                    } else {
                        theme::TEXT_SECONDARY
                    };
                    let size = if active { 24 } else { 18 };
                    let line_widget = container(shaped_text(&line.text).size(size).color(color))
                        .padding(if active { [8, 14] } else { [2, 14] })
                        .style(if active {
                            theme::glass_card_active_style as fn(&Theme) -> container::Style
                        } else {
                            theme::transparent_style as fn(&Theme) -> container::Style
                        });
                    col = col.push(line_widget);
                }
            }
        } else {
            col = col.push(
                text("No lyrics loaded for current track.")
                    .size(15)
                    .color(theme::TEXT_MUTED),
            );
        }

        column![
            header,
            vertical_space().height(12),
            container(
                scrollable(col)
                    .height(Length::Fill)
                    .style(theme::scrollable_style)
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::glass_card_style),
        ]
        .into()
    }

    fn view_library(&self) -> Element<'_, Message> {
        let mut col = Column::new().spacing(10);
        for pl in &self.playlists {
            col = col.push(
                button(
                    row![
                        self.view_artwork(&pl.artwork_url, 48.0),
                        column![
                            shaped_text(&pl.name).size(15).color(theme::TEXT_PRIMARY),
                            text(format!("{} tracks", pl.track_count))
                                .size(12)
                                .color(theme::TEXT_SECONDARY),
                        ]
                        .spacing(2),
                        horizontal_space(),
                        text("→").size(16).color(theme::ACCENT_CYAN),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([10, 14])
                .style(theme::track_row_button_style(false))
                .on_press(Message::Navigate(NavView::Playlist(pl.id.clone()))),
            );
        }

        column![
            text("Your Library").size(26).color(theme::TEXT_PRIMARY),
            vertical_space().height(12),
            scrollable(col)
                .height(Length::Fill)
                .style(theme::scrollable_style),
        ]
        .into()
    }

    fn view_liked_songs(&self) -> Element<'_, Message> {
        column![
            text(format!("Liked Songs ({})", self.favorites.len()))
                .size(26)
                .color(theme::TEXT_PRIMARY),
            vertical_space().height(12),
            self.view_track_list(&self.favorites, "No liked songs in aether.db yet."),
        ]
        .into()
    }

    fn view_playlist(&self, id: &str) -> Element<'_, Message> {
        if let Some(pl) = self.playlists.iter().find(|p| p.id == id) {
            column![
                shaped_text(&pl.name).size(26).color(theme::TEXT_PRIMARY),
                text(format!("{} tracks", pl.tracks.len()))
                    .size(12)
                    .color(theme::TEXT_SECONDARY),
                vertical_space().height(12),
                self.view_track_list(&pl.tracks, "Playlist is empty."),
            ]
            .into()
        } else {
            text("Playlist not found").into()
        }
    }

    fn view_track_list<'a>(&'a self, tracks: &'a [Track], empty_msg: &'a str) -> Element<'a, Message> {
        if tracks.is_empty() {
            return container(text(empty_msg).size(14).color(theme::TEXT_SECONDARY))
                .padding(24)
                .style(theme::glass_card_style)
                .into();
        }

        let mut col = Column::new().spacing(6);
        for (idx, tr) in tracks.iter().enumerate() {
            let is_curr = self
                .current_track
                .as_ref()
                .map(|c| c.id == tr.id)
                .unwrap_or(false);
            let row_btn = button(
                row![
                    self.view_artwork(&tr.artwork_url, 44.0),
                    column![
                        shaped_text(&tr.title).size(14).color(theme::TEXT_PRIMARY),
                        shaped_text(format!("{} • {}", tr.artist, tr.album))
                            .size(12)
                            .color(theme::TEXT_SECONDARY),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    text(format_ms(tr.duration_ms))
                        .size(12)
                        .color(theme::TEXT_MUTED),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding([8, 12])
            .style(theme::track_row_button_style(is_curr))
            .on_press(Message::PlayTrack {
                track: tr.clone(),
                queue: tracks.to_vec(),
                index: idx,
            });
            col = col.push(row_btn);
        }

        scrollable(col)
            .height(Length::Fill)
            .style(theme::scrollable_style)
            .into()
    }

    fn view_player_bar(&self) -> Element<'_, Message> {
        // Left: Album cover + Track info + release date badge
        let track_info: Element<'_, Message> = if let Some(ref tr) = self.current_track {
            let mut meta = row![shaped_text(truncate(&tr.artist, 24))
                .size(12)
                .color(theme::TEXT_SECONDARY)]
            .spacing(8)
            .align_y(Alignment::Center);
            if let Some(ref rd) = tr.release_date {
                if !rd.is_empty() {
                    meta = meta.push(
                        container(text(rd).size(10))
                            .padding([1, 6])
                            .style(theme::badge_style(theme::ACCENT_CYAN)),
                    );
                }
            }
            row![
                self.view_artwork(&tr.artwork_url, 52.0),
                column![
                    shaped_text(truncate(&tr.title, 28))
                        .size(14)
                        .color(theme::TEXT_PRIMARY),
                    meta,
                ]
                .spacing(3),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(280)
            .into()
        } else {
            row![
                self.view_artwork("", 52.0),
                column![
                    text("Nothing playing").size(14).color(theme::TEXT_SECONDARY),
                    text("Select any track to start")
                        .size(11)
                        .color(theme::TEXT_MUTED),
                ]
                .spacing(2),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(280)
            .into()
        };

        // Center: Clean Unicode Transport Symbols + Seekbar + Loopy Loop A-B
        let play_icon = if self.is_buffering {
            "⋯"
        } else if self.is_playing {
            "⏸"
        } else {
            "▶"
        };
        let transport = row![
            button(text("⏮").size(16))
                .padding([6, 12])
                .style(theme::ghost_button_style)
                .on_press(Message::PrevTrack),
            button(text(play_icon).size(16))
                .padding([8, 18])
                .style(theme::accent_button_style)
                .on_press(Message::TogglePlayPause),
            button(text("⏭").size(16))
                .padding([6, 12])
                .style(theme::ghost_button_style)
                .on_press(Message::NextTrack),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let max_ms = self.duration_ms.max(1000) as f32;
        let cur_ms = (self.position_ms as f32).clamp(0.0, max_ms);
        let seek_row = row![
            text(format_ms(self.position_ms))
                .size(11)
                .color(theme::TEXT_MUTED),
            slider(0.0..=max_ms, cur_ms, Message::SeekChanged)
                .width(Length::Fill)
                .style(theme::slider_style),
            text(format_ms(self.duration_ms))
                .size(11)
                .color(theme::TEXT_MUTED),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let loopy_row = row![
            button(
                text(if self.loopy.loop_enabled {
                    "↻ ON"
                } else {
                    "↻ Loop"
                })
                .size(11)
            )
            .padding([3, 10])
            .style(theme::pill_button_style(self.loopy.loop_enabled))
            .on_press(Message::ToggleLoopy),
            button(
                text(match self.loopy.start_sec {
                    Some(a) => format!("A:{:.0}s", a),
                    None => "A".to_string(),
                })
                .size(11)
            )
            .padding([3, 8])
            .style(theme::ghost_button_style)
            .on_press(Message::SetLoopyA),
            button(
                text(match self.loopy.end_sec {
                    Some(b) => format!("B:{:.0}s", b),
                    None => "B".to_string(),
                })
                .size(11)
            )
            .padding([3, 8])
            .style(theme::ghost_button_style)
            .on_press(Message::SetLoopyB),
            button(text("✕").size(11))
                .padding([3, 8])
                .style(theme::ghost_button_style)
                .on_press(Message::ClearLoopy),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let center = column![
            row![transport, horizontal_space(), loopy_row].align_y(Alignment::Center),
            seek_row,
        ]
        .spacing(6)
        .width(Length::Fill);

        // Right: Volume
        let right = row![
            text(format!("🔊 {}%", (self.volume * 100.0) as u32))
                .size(11)
                .color(theme::TEXT_SECONDARY),
            slider(0.0..=1.0, self.volume, Message::VolumeChanged)
                .step(0.02_f32)
                .width(96)
                .style(theme::slider_style),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        container(
            row![track_info, center, right]
                .spacing(20)
                .align_y(Alignment::Center)
                .padding([12, 20]),
        )
        .width(Length::Fill)
        .style(theme::player_bar_style)
        .into()
    }
}

/// Fetches album art and downscales it to a crisp 128x128 RGBA thumbnail
/// so 60 cached covers use <4 MB RAM total.
async fn fetch_and_resize_artwork(http: &Client, url: &str) -> Option<image::Handle> {
    let resp = http.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let img = ::image::load_from_memory(&bytes).ok()?;
        let thumb = img.resize_to_fill(
            ARTWORK_THUMB_SIZE,
            ARTWORK_THUMB_SIZE,
            ::image::imageops::FilterType::Triangle,
        );
        let mut rgba = thumb.to_rgba8();
        apply_rounded_corners(&mut rgba, 14.0);
        let (w, h) = rgba.dimensions();
        Some(image::Handle::from_rgba(w, h, rgba.into_raw()))
    })
    .await
    .ok()
    .flatten()
}

/// Applies crisp anti-aliased rounded corners to an RGBA thumbnail buffer (zero GPU cost).
fn apply_rounded_corners(buf: &mut ::image::RgbaImage, radius: f32) {
    let (w, h) = buf.dimensions();
    if w == 0 || h == 0 || radius <= 0.0 {
        return;
    }
    let wf = w as f32;
    let hf = h as f32;
    let r = radius.min(wf * 0.5).min(hf * 0.5);
    for y in 0..h {
        let py = y as f32 + 0.5;
        let dy = if py < r {
            r - py
        } else if py > hf - r {
            py - (hf - r)
        } else {
            0.0
        };
        if dy == 0.0 {
            continue;
        }
        for x in 0..w {
            let px = x as f32 + 0.5;
            let dx = if px < r {
                r - px
            } else if px > wf - r {
                px - (wf - r)
            } else {
                0.0
            };
            if dx == 0.0 {
                continue;
            }
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > r + 0.5 {
                buf.get_pixel_mut(x, y)[3] = 0;
            } else if dist > r - 0.5 {
                let coverage = (r + 0.5 - dist).clamp(0.0, 1.0);
                let a = &mut buf.get_pixel_mut(x, y)[3];
                *a = (*a as f32 * coverage) as u8;
            }
        }
    }
}

fn format_ms(ms: i64) -> String {
    let total_sec = (ms.max(0)) / 1000;
    let m = total_sec / 60;
    let s = total_sec % 60;
    format!("{m}:{s:02}")
}

fn truncate(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}
