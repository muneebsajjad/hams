//! Application state and the dictation flow: record → transcribe → deliver.

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hams_platform::{self as platform, HotkeyEvent, Key, MicStatus, Sound};
use serde::Serialize;
use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, LogicalPosition, Manager, Wry};

use crate::audio::{self, Recorder, SAMPLE_RATE};
use crate::core::{
    self, disk, paths, text, DictWord, Entry, ModelInfo, PolishModel, Settings, Snippet, MODELS, POLISH_MODELS,
};
use crate::download;
use crate::polish::Polisher;
use crate::transcriber::Transcriber;

/// A forgotten recording stops by itself after this long.
const RECORDING_LIMIT: Duration = Duration::from_secs(10 * 60);
/// More than this takes the cleanup model too long to rewrite.
const EDIT_MAX_WORDS: usize = 300;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Idle,
    Recording,
    Transcribing,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum ModelStatus {
    Missing,
    Loading,
    Ready,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum KeyAction {
    Begin,
    End,
    Toggle,
    Cancel,
}

/// What a key event should do. `held` remembers whether the dictation key is down.
///
/// When pressing toggles, the key acts as it comes back up: by then it is known not to be
/// part of a shortcut, which must neither start a recording nor throw away a running one.
fn key_action(press_to_toggle: bool, held: &mut bool, event: HotkeyEvent) -> Option<KeyAction> {
    let was_held = std::mem::replace(held, event == HotkeyEvent::Press);
    match (press_to_toggle, event) {
        (false, HotkeyEvent::Press) => Some(KeyAction::Begin),
        (false, HotkeyEvent::Release) => Some(KeyAction::End),
        (true, HotkeyEvent::Press) => None,
        (true, HotkeyEvent::Release) => Some(KeyAction::Toggle),
        // Another key while the dictation key is down is a shortcut; otherwise it was Escape.
        (true, HotkeyEvent::Cancel) if was_held => None,
        (_, HotkeyEvent::Cancel) => Some(KeyAction::Cancel),
    }
}

struct Inner {
    entries: Vec<Entry>,
    dictionary: Vec<DictWord>,
    snippets: Vec<Snippet>,
    scratchpad: String,
    settings: Settings,

    phase: Phase,
    notice: Option<String>,
    notice_token: u64,
    model_status: ModelStatus,
    polish_status: ModelStatus,
    input_trusted: bool,
    mic: MicStatus,
    downloads: BTreeMap<String, f64>,
    target_app: Option<String>,
    /// Whether each `Key` is down.
    key_held: [bool; 2],
    /// What the current recording is for.
    purpose: Key,
    recording_since: Option<Instant>,
}

pub struct App {
    handle: AppHandle,
    inner: Mutex<Inner>,
    recorder: Recorder,
    transcriber: Transcriber,
    polisher: Polisher,
    /// Held while the microphone is being opened, so two starts never overlap.
    mic_gate: Mutex<()>,
    tray_toggle: Mutex<Option<MenuItem<Wry>>>,
}

// MARK: - What the window sees

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ModelView {
    name: &'static str,
    title: &'static str,
    detail: &'static str,
    size_mb: u32,
    downloaded: bool,
    english_only: bool,
}

fn status_name(status: &ModelStatus) -> (&'static str, Option<String>) {
    match status {
        ModelStatus::Missing => ("missing", None),
        ModelStatus::Loading => ("loading", None),
        ModelStatus::Ready => ("ready", None),
        ModelStatus::Failed(why) => ("failed", Some(why.clone())),
    }
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    phase: Phase,
    /// The recording is an instruction for changing the selected text.
    editing: bool,
    /// Seconds after which a recording stops by itself.
    recording_limit: u64,
    notice: Option<String>,
    /// "missing" | "loading" | "ready" | "failed"
    model_status: &'static str,
    model_error: Option<String>,
    /// Same values as `model_status`, for the cleanup model. "missing" also covers "switched off".
    polish_status: &'static str,
    polish_error: Option<String>,
    polish_models: Vec<ModelView>,
    input_trusted: bool,
    mic_granted: bool,
    downloads: BTreeMap<String, f64>,
    settings: Settings,
    models: Vec<ModelView>,
}

#[derive(Serialize, Clone)]
pub struct HotkeyView {
    id: &'static str,
    label: &'static str,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    status: Status,
    entries: Vec<Entry>,
    dictionary: Vec<DictWord>,
    snippets: Vec<Snippet>,
    scratchpad: String,
    hotkeys: Vec<HotkeyView>,
    platform: &'static str,
    first_name: Option<String>,
    input_permission: &'static str,
    input_help: &'static str,
}

impl App {
    pub fn new(handle: AppHandle) -> Arc<App> {
        let mut settings: Settings = disk::load("settings.json").unwrap_or_default();
        if !platform::hotkey_options().iter().any(|k| k.id == settings.hotkey) {
            settings.hotkey = platform::hotkey_options()[0].id.to_owned();
        }
        if !MODELS.iter().any(|m| m.name == settings.model) {
            settings.model = MODELS.iter().find(|m| m.is_downloaded()).unwrap_or(&MODELS[0]).name.to_owned();
        }

        let level_handle = handle.clone();
        Arc::new(App {
            recorder: Recorder::new(move |level| {
                let _ = level_handle.emit("level", level);
            }),
            transcriber: Transcriber::new(false),
            polisher: Polisher::new(),
            mic_gate: Mutex::new(()),
            tray_toggle: Mutex::new(None),
            inner: Mutex::new(Inner {
                entries: disk::load("history.json").unwrap_or_default(),
                dictionary: disk::load("dictionary.json").unwrap_or_default(),
                snippets: disk::load("snippets.json").unwrap_or_default(),
                scratchpad: disk::load_text("scratchpad.txt"),
                settings,
                phase: Phase::Idle,
                notice: None,
                notice_token: 0,
                model_status: ModelStatus::Missing,
                polish_status: ModelStatus::Missing,
                input_trusted: platform::input_trusted(),
                mic: platform::mic_status(),
                downloads: BTreeMap::new(),
                target_app: None,
                key_held: [false; 2],
                purpose: Key::Dictate,
                recording_since: None,
            }),
            handle,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    // MARK: Lifecycle

    pub fn start(self: &Arc<Self>) {
        {
            let inner = self.lock();
            platform::set_hotkey(&inner.settings.hotkey);
            platform::set_edit_hotkey(&inner.settings.edit_hotkey);
        }
        let app = self.clone();
        platform::start_hotkeys(move |key, event| {
            let action = {
                let mut inner = app.lock();
                let press_to_toggle = inner.settings.press_to_toggle;
                key_action(press_to_toggle, &mut inner.key_held[key as usize], event)
            };
            if key == Key::Edit {
                trace(|| format!("key {event:?} in {:?}", platform::frontmost_app()));
            }
            match action {
                Some(KeyAction::Begin) => app.begin_recording(key),
                Some(KeyAction::End) => app.end_recording(),
                Some(KeyAction::Toggle) => app.toggle(key),
                Some(KeyAction::Cancel) => app.cancel_recording(),
                None => {}
            }
        });

        // Permissions can be granted at any time; keep the window's view of them current.
        let app = self.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(2));
            app.refresh_permissions();
            app.stop_if_forgotten();
        });

        // Opening the microphone once is what makes the OS ask for permission.
        if self.lock().mic == MicStatus::Undetermined {
            let app = self.clone();
            std::thread::spawn(move || {
                let _gate = app.mic_gate.lock().unwrap_or_else(|e| e.into_inner());
                if app.lock().phase == Phase::Idle && app.recorder.start().is_ok() {
                    std::thread::sleep(Duration::from_millis(250));
                    app.recorder.stop();
                }
            });
        }

        self.load_model();
        self.load_polish();
    }

    fn refresh_permissions(&self) {
        let trusted = platform::input_trusted();
        let mic = platform::mic_status();
        let changed = {
            let mut inner = self.lock();
            let changed = inner.input_trusted != trusted || inner.mic != mic;
            inner.input_trusted = trusted;
            inner.mic = mic;
            changed
        };
        if changed {
            self.emit_status();
        }
    }

    pub fn set_tray_toggle(&self, item: MenuItem<Wry>) {
        *self.tray_toggle.lock().unwrap_or_else(|e| e.into_inner()) = Some(item);
    }

    // MARK: State for the window

    fn status_of(inner: &Inner) -> Status {
        let (model_status, model_error) = status_name(&inner.model_status);
        let (polish_status, polish_error) = status_name(&inner.polish_status);
        Status {
            polish_status,
            polish_error,
            polish_models: POLISH_MODELS
                .iter()
                .map(|m| ModelView {
                    name: m.name,
                    title: m.title,
                    detail: m.detail,
                    size_mb: m.size_mb,
                    downloaded: m.is_downloaded(),
                    english_only: false,
                })
                .collect(),
            phase: inner.phase,
            editing: inner.purpose == Key::Edit,
            recording_limit: RECORDING_LIMIT.as_secs(),
            notice: inner.notice.clone(),
            model_status,
            model_error,
            input_trusted: inner.input_trusted,
            mic_granted: inner.mic == MicStatus::Granted,
            downloads: inner.downloads.clone(),
            settings: inner.settings.clone(),
            models: MODELS
                .iter()
                .map(|m| ModelView {
                    name: m.name,
                    title: m.title,
                    detail: m.detail,
                    size_mb: m.size_mb,
                    downloaded: m.is_downloaded(),
                    english_only: m.english_only(),
                })
                .collect(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        Snapshot {
            status: Self::status_of(&inner),
            entries: inner.entries.clone(),
            dictionary: inner.dictionary.clone(),
            snippets: inner.snippets.clone(),
            scratchpad: inner.scratchpad.clone(),
            hotkeys: platform::hotkey_options().iter().map(|k| HotkeyView { id: k.id, label: k.label }).collect(),
            platform: std::env::consts::OS,
            first_name: platform::user_first_name(),
            input_permission: platform::input_permission_name(),
            input_help: platform::input_help(),
        }
    }

    fn emit_status(&self) {
        let status = Self::status_of(&self.lock());
        if let Some(item) = self.tray_toggle.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = item.set_text(if status.phase == Phase::Recording { "Stop dictation" } else { "Start dictation" });
            let _ = item.set_enabled(status.phase != Phase::Transcribing);
        }
        let _ = self.handle.emit("status", status);
    }

    fn emit_entries(&self) {
        let entries = self.lock().entries.clone();
        let _ = self.handle.emit("entries", entries);
    }

    /// Shows a short message in the floating pill.
    pub fn flash(self: &Arc<Self>, message: impl Into<String>) {
        let message = message.into();
        trace(|| format!("notice {message:?}"));
        let token = {
            let mut inner = self.lock();
            inner.notice = Some(message);
            inner.notice_token += 1;
            inner.notice_token
        };
        self.place_pill();
        self.emit_status();
        let app = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(2200));
            let cleared = {
                let mut inner = app.lock();
                let current = inner.notice_token == token;
                if current {
                    inner.notice = None;
                }
                current
            };
            if cleared {
                app.emit_status();
            }
        });
    }

    /// Moves the pill to the bottom centre of whichever screen the pointer is on.
    pub fn place_pill(&self) {
        let Some(pill) = self.handle.get_webview_window("pill") else { return };
        let monitor = self
            .handle
            .cursor_position()
            .ok()
            .and_then(|p| self.handle.monitor_from_point(p.x, p.y).ok().flatten())
            .or_else(|| pill.primary_monitor().ok().flatten());
        let Some(monitor) = monitor else { return };
        // Work in that screen's points. A physical position would be read with the scale of the
        // screen the pill is on now, so moving from a 1x monitor to a 2x one put it off-screen.
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let (left, top) = (area.position.x as f64 / scale, area.position.y as f64 / scale);
        let (w, h) = (area.size.width as f64 / scale, area.size.height as f64 / scale);
        let (width, height, margin) = (260.0, 48.0, 28.0);
        let _ = pill.set_position(LogicalPosition::new(left + (w - width) / 2.0, top + h - height - margin));
    }

    // MARK: Model

    pub fn load_model(self: &Arc<Self>) {
        let info = ModelInfo::named(&self.lock().settings.model);
        if !info.is_downloaded() {
            self.lock().model_status = ModelStatus::Missing;
            self.emit_status();
            return;
        }
        self.lock().model_status = ModelStatus::Loading;
        self.emit_status();
        let app = self.clone();
        std::thread::spawn(move || {
            let path = info.local_path().to_string_lossy().into_owned();
            let result = match app.transcriber.load(&path) {
                Ok(()) => ModelStatus::Ready,
                Err(why) => ModelStatus::Failed(why),
            };
            {
                let mut inner = app.lock();
                if inner.settings.model != info.name {
                    return; // the user picked another model meanwhile
                }
                inner.model_status = result;
            }
            app.emit_status();
        });
    }

    /// Starts or stops the cleanup model to match the settings.
    pub fn load_polish(self: &Arc<Self>) {
        let (enabled, info) = {
            let inner = self.lock();
            (inner.settings.needs_polish_model(), PolishModel::named(&inner.settings.polish_model))
        };
        if !enabled || !info.is_downloaded() {
            self.polisher.stop();
            self.lock().polish_status = ModelStatus::Missing;
            self.emit_status();
            return;
        }
        self.lock().polish_status = ModelStatus::Loading;
        self.emit_status();
        let app = self.clone();
        std::thread::spawn(move || {
            let path = info.local_path().to_string_lossy().into_owned();
            let result = match app.polisher.load(&path) {
                Ok(()) => ModelStatus::Ready,
                Err(why) => ModelStatus::Failed(why),
            };
            {
                let mut inner = app.lock();
                if !inner.settings.needs_polish_model() || inner.settings.polish_model != info.name {
                    return; // switched off or changed meanwhile; that call owns the state now
                }
                inner.polish_status = result;
            }
            app.emit_status();
        });
    }

    fn download_polish_model(self: &Arc<Self>, info: &'static PolishModel) {
        {
            let mut inner = self.lock();
            if inner.downloads.contains_key(info.name) {
                return;
            }
            inner.downloads.insert(info.name.to_owned(), 0.0);
        }
        self.emit_status();
        let app = self.clone();
        std::thread::spawn(move || {
            let progress_app = app.clone();
            let result = download::fetch(info.url, &info.local_path(), move |fraction| {
                progress_app.lock().downloads.insert(info.name.to_owned(), fraction);
                progress_app.emit_status();
            });
            app.lock().downloads.remove(info.name);
            match result {
                Err(why) => app.flash(format!("Download failed: {why}")),
                Ok(()) => {
                    // Downloading a cleanup model is asking for it to be used.
                    {
                        let mut inner = app.lock();
                        inner.settings.polish = true;
                        inner.settings.polish_model = info.name.to_owned();
                        disk::save(&inner.settings, "settings.json");
                    }
                    app.load_polish();
                }
            }
        });
    }

    pub fn download_model(self: &Arc<Self>, name: &str) {
        if let Some(polish) = POLISH_MODELS.iter().find(|m| m.name == name) {
            return self.download_polish_model(polish);
        }
        let info = ModelInfo::named(name);
        {
            let mut inner = self.lock();
            if inner.downloads.contains_key(info.name) {
                return;
            }
            inner.downloads.insert(info.name.to_owned(), 0.0);
        }
        self.emit_status();
        let app = self.clone();
        std::thread::spawn(move || {
            let progress_app = app.clone();
            let result = download::fetch(&info.url(), &info.local_path(), move |fraction| {
                progress_app.lock().downloads.insert(info.name.to_owned(), fraction);
                progress_app.emit_status();
            });
            let select = {
                let mut inner = app.lock();
                inner.downloads.remove(info.name);
                result.is_ok() && (inner.settings.model == info.name || inner.model_status != ModelStatus::Ready)
            };
            match result {
                Err(why) => app.flash(format!("Download failed: {why}")),
                Ok(()) if select => {
                    app.lock().settings.model = info.name.to_owned();
                    disk::save(&app.lock().settings, "settings.json");
                    app.load_model();
                }
                Ok(()) => app.emit_status(),
            }
        });
    }

    pub fn delete_model(self: &Arc<Self>, name: &str) {
        if let Some(polish) = POLISH_MODELS.iter().find(|m| m.name == name) {
            if self.lock().settings.polish_model == polish.name {
                self.polisher.stop();
            }
            let _ = fs::remove_file(polish.local_path());
            return self.load_polish();
        }
        let info = ModelInfo::named(name);
        let _ = fs::remove_file(info.local_path());
        {
            let mut inner = self.lock();
            if inner.settings.model == info.name {
                inner.model_status = ModelStatus::Missing;
            }
        }
        self.emit_status();
    }

    // MARK: Dictation

    pub fn toggle_recording(self: &Arc<Self>) {
        self.toggle(Key::Dictate);
    }

    fn toggle(self: &Arc<Self>, purpose: Key) {
        let phase = self.lock().phase;
        match phase {
            Phase::Idle => self.begin_recording(purpose),
            Phase::Recording => self.end_recording(),
            Phase::Transcribing => {}
        }
    }

    pub fn begin_recording(self: &Arc<Self>, purpose: Key) {
        let sounds = {
            let mut inner = self.lock();
            if inner.phase != Phase::Idle {
                return;
            }
            if inner.model_status != ModelStatus::Ready {
                let message = if inner.model_status == ModelStatus::Loading {
                    "Model still loading…"
                } else {
                    "No speech model — open Settings"
                };
                drop(inner);
                self.flash(message);
                return;
            }
            if inner.mic == MicStatus::Denied {
                drop(inner);
                self.flash("Microphone access needed");
                return;
            }
            if purpose == Key::Edit && inner.polish_status != ModelStatus::Ready {
                let message = if inner.polish_status == ModelStatus::Loading {
                    "Cleanup model still loading…"
                } else {
                    "Rewriting needs the cleanup model"
                };
                drop(inner);
                self.flash(message);
                return;
            }
            // Claim the phase before the slow part so a second press cannot start twice.
            inner.phase = Phase::Recording;
            inner.purpose = purpose;
            inner.recording_since = Some(Instant::now());
            inner.notice = None;
            inner.settings.sounds
        };

        let started = {
            let _gate = self.mic_gate.lock().unwrap_or_else(|e| e.into_inner());
            self.recorder.start()
        };
        if let Err(why) = started {
            self.lock().phase = Phase::Idle;
            self.flash(why);
            return;
        }
        self.lock().target_app = platform::frontmost_app();
        self.place_pill();
        self.emit_status();
        if sounds {
            platform::play_sound(Sound::Start);
        }
    }

    pub fn cancel_recording(self: &Arc<Self>) {
        {
            let mut inner = self.lock();
            if inner.phase != Phase::Recording {
                return;
            }
            inner.phase = Phase::Idle;
        }
        self.recorder.stop();
        self.emit_status();
    }

    pub fn end_recording(self: &Arc<Self>) {
        self.stop_recording(false);
    }

    fn stop_if_forgotten(self: &Arc<Self>) {
        self.stop_recording(true);
    }

    /// Ends the recording and works on what was said. With `only_if_forgotten` it does so
    /// only past the time limit, and then types nothing: nobody may be at the keyboard.
    fn stop_recording(self: &Arc<Self>, only_if_forgotten: bool) {
        let (language, sounds, purpose) = {
            let mut inner = self.lock();
            if inner.phase != Phase::Recording {
                return;
            }
            if only_if_forgotten && inner.recording_since.is_none_or(|since| since.elapsed() < RECORDING_LIMIT) {
                return;
            }
            inner.phase = Phase::Transcribing;
            let model = ModelInfo::named(&inner.settings.model);
            let language = if model.english_only() { "en".to_owned() } else { inner.settings.language.clone() };
            (language, inner.settings.sounds, inner.purpose)
        };

        let samples = self.recorder.stop();
        if only_if_forgotten && purpose == Key::Edit {
            self.lock().phase = Phase::Idle;
            self.flash("Recording stopped after 10 minutes");
            return;
        }
        let duration = samples.len() as f64 / SAMPLE_RATE as f64;
        if duration < 0.3 {
            self.lock().phase = Phase::Idle;
            self.emit_status();
            return;
        }
        if !audio::has_speech(&samples) {
            self.lock().phase = Phase::Idle;
            self.flash("Didn't hear anything");
            return;
        }
        self.emit_status();
        if sounds {
            platform::play_sound(Sound::Stop);
        }

        let app = self.clone();
        std::thread::spawn(move || {
            if purpose == Key::Edit {
                return app.edit_selection(&samples, &language);
            }
            // The style is looked up now, not when recording began: the text goes to whatever has
            // focus at the end, and a dictation started from the hams window began with hams in front.
            let result = app.transcript(&app.transcriber, &samples, &language, platform::frontmost_app);
            app.finish(result, samples, duration, !only_if_forgotten);
        });
    }

    /// Recognises `samples` and finishes the text the way the settings say. `target` names the
    /// app whose style applies and is asked once the words are known.
    fn transcript(
        self: &Arc<Self>,
        transcriber: &Transcriber,
        samples: &[f32],
        language: &str,
        target: impl FnOnce() -> Option<String>,
    ) -> Result<text::Applied, String> {
        let dictionary = self.lock().dictionary.clone();
        let raw = transcriber.transcribe(samples, language, &text::prompt(&dictionary))?;
        let target = target();
        let (snippets, finish, polish) = {
            let inner = self.lock();
            let finish = text::Finish {
                tidy: inner.settings.tidy,
                spoken: inner.settings.spoken_formatting,
                style: inner.settings.style_for(target.as_deref()),
            };
            (inner.snippets.clone(), finish, inner.settings.polish && inner.polish_status == ModelStatus::Ready)
        };
        let applied = text::apply_with(&dictionary, &snippets, finish, &raw, |tidied| {
            if !polish {
                return None;
            }
            self.polisher.polish(tidied, &glossary(&dictionary)).ok()
        });
        self.revive_polish();
        Ok(applied)
    }

    /// A timeout stops the helper; bring it back for next time.
    fn revive_polish(self: &Arc<Self>) {
        let expected = self.lock().polish_status == ModelStatus::Ready;
        if expected && !self.polisher.is_loaded() {
            self.load_polish();
        }
    }

    // MARK: Rewriting selected text

    fn edit_selection(self: &Arc<Self>, samples: &[f32], language: &str) {
        let result = self.try_edit(samples, language);
        trace(|| format!("rewrite finished: {result:?}"));
        self.revive_polish();
        self.lock().phase = Phase::Idle;
        match result {
            Ok(None) => self.emit_status(),
            Ok(Some(notice)) => self.flash(notice),
            Err(why) => self.flash(why),
        }
    }

    /// Changes the selected text the way the recording asks. Returns something to tell the
    /// user when the result could not simply be put in place.
    fn try_edit(&self, samples: &[f32], language: &str) -> Result<Option<&'static str>, String> {
        let selected = platform::copy_selection()?;
        trace(|| format!("selected {} words", text::word_count(&selected)));
        if text::word_count(&selected) > EDIT_MAX_WORDS {
            return Err(format!("Select up to {EDIT_MAX_WORDS} words"));
        }
        let dictionary = self.lock().dictionary.clone();
        let raw = self.transcriber.transcribe(samples, language, &text::prompt(&dictionary))?;
        let instruction = text::apply_with(&dictionary, &[], text::Finish::default(), &raw, |_| None).text;
        trace(|| format!("asked for {instruction:?}"));
        if instruction.is_empty() {
            return Err("Didn't catch that".into());
        }
        if text::asks_to_translate(&instruction) {
            return Err("Translating isn't supported yet".into());
        }
        let edited = self.polisher.edit(selected.trim(), &instruction, &glossary(&dictionary)).map_err(|why| {
            trace(|| format!("model: {why}"));
            "Couldn't rewrite that".to_owned()
        })?;
        trace(|| format!("model answered with {} words", text::word_count(&edited)));
        if edited.is_empty() || edited == selected.trim() {
            return Err("Nothing changed".into());
        }
        let edited = text::with_edges_of(&selected, &edited);

        // A terminal cannot replace its selection: pasting would add to the command line, where
        // a line break can run it.
        if platform::frontmost_app().is_some_and(|app| is_terminal(&app)) {
            platform::copy(&edited)?;
            return Ok(Some("Copied — press ⌘V to paste"));
        }

        // The model takes seconds. Only replace the text if it is still what is selected.
        let auto_paste = self.lock().settings.auto_paste;
        if auto_paste && platform::copy_selection().is_ok_and(|now| now == selected) && platform::paste(&edited).is_ok()
        {
            return Ok(None);
        }
        platform::copy(&edited)?;
        Ok(Some(if auto_paste { "Copied — the selection changed" } else { "Copied to clipboard" }))
    }

    fn finish(
        self: &Arc<Self>,
        result: Result<text::Applied, String>,
        samples: Vec<f32>,
        duration: f64,
        deliver: bool,
    ) {
        self.lock().phase = Phase::Idle;
        let applied = match result {
            Err(why) => return self.flash(why),
            Ok(a) if a.text.is_empty() => return self.flash("Didn't catch that"),
            Ok(a) => a,
        };
        let transcript = applied.text;
        if transcript.trim().is_empty() {
            // Only "new line": worth typing, not worth remembering.
            self.emit_status();
            if deliver {
                self.deliver(&transcript);
            }
            return;
        }

        let mut entry = Entry {
            id: core::new_id(),
            date: core::now_iso(),
            words: text::word_count(&transcript),
            text: transcript.clone(),
            duration,
            audio_file: None,
            app: None,
            dict_fixes: applied.dict_fixes,
            tidy_fixes: applied.tidy_fixes,
            previous: None,
        };
        let keep_audio = {
            let mut inner = self.lock();
            entry.app = inner.target_app.take();
            if inner.settings.keep_audio {
                entry.audio_file = Some(format!("{}.wav", entry.id));
            }
            inner.entries.insert(0, entry.clone());
            disk::save(&inner.entries, "history.json");
            inner.settings.keep_audio
        };
        if keep_audio {
            let path = paths::audio().join(format!("{}.wav", entry.id));
            std::thread::spawn(move || {
                let _ = audio::write_wav(&samples, &path);
            });
        }
        self.emit_entries();
        self.emit_status();
        if deliver {
            self.deliver(&transcript);
        } else {
            self.flash("Stopped after 10 min — see History");
        }
    }

    fn deliver(self: &Arc<Self>, transcript: &str) {
        let typed = if transcript.ends_with('\n') { transcript.to_owned() } else { format!("{transcript} ") };
        // Inside hams itself the window decides: it types into a focused text field,
        // and otherwise asks for the text to be copied.
        let own_window = self
            .handle
            .get_webview_window("main")
            .is_some_and(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false));
        if own_window {
            let _ = self.handle.emit_to("main", "insert", typed);
            return;
        }

        let (auto_paste, trusted) = {
            let inner = self.lock();
            (inner.settings.auto_paste, inner.input_trusted)
        };
        if auto_paste && trusted {
            if let Err(why) = platform::paste(&typed) {
                let _ = platform::copy(transcript);
                self.flash(format!("Copied — {why}"));
            }
            return;
        }
        let _ = platform::copy(transcript);
        if trusted || !auto_paste {
            self.flash("Copied to clipboard");
        } else {
            self.flash(format!("Copied — allow {} to auto-type", platform::input_permission_name()));
        }
    }

    // MARK: History

    pub fn delete_entry(&self, id: &str) {
        {
            let mut inner = self.lock();
            if let Some(file) = inner.entries.iter().find(|e| e.id == id).and_then(|e| e.audio_file.clone()) {
                let _ = fs::remove_file(paths::audio().join(file));
            }
            inner.entries.retain(|e| e.id != id);
            disk::save(&inner.entries, "history.json");
        }
        self.emit_entries();
    }

    /// Transcribes a kept recording again, perhaps with another model or language. Only the
    /// history changes; nothing is typed.
    pub fn retry_entry(self: &Arc<Self>, id: &str, model: &str, language: String) {
        let info = ModelInfo::named(model);
        let language = if info.english_only() { "en".to_owned() } else { language };
        let (file, target, loaded) = {
            let mut inner = self.lock();
            let Some((file, target)) =
                inner.entries.iter().find(|e| e.id == id).and_then(|e| Some((e.audio_file.clone()?, e.app.clone())))
            else {
                return;
            };
            if inner.phase != Phase::Idle {
                drop(inner);
                return self.flash("Busy — try again in a moment");
            }
            if !info.is_downloaded() {
                drop(inner);
                return self.flash("Download that model first");
            }
            inner.phase = Phase::Transcribing;
            inner.purpose = Key::Dictate;
            (file, target, inner.model_status == ModelStatus::Ready && inner.settings.model == info.name)
        };
        self.emit_status();
        let app = self.clone();
        let id = id.to_owned();
        std::thread::spawn(move || {
            let result = audio::read_wav(&paths::audio().join(file)).and_then(|samples| {
                if loaded {
                    return app.transcript(&app.transcriber, &samples, &language, || target);
                }
                // Another model is loaded beside the usual one, and dropped straight after.
                let other = Transcriber::new(false);
                other.load(&info.local_path().to_string_lossy())?;
                app.transcript(&other, &samples, &language, || target)
            });
            app.lock().phase = Phase::Idle;
            match result {
                Err(why) => app.flash(why),
                Ok(new) if new.text.trim().is_empty() => app.flash("Didn't catch that"),
                Ok(new) => {
                    let changed = app.change_entry(&id, |entry| {
                        let changed = entry.text != new.text;
                        if changed {
                            entry.replace(new);
                        }
                        changed
                    });
                    app.flash(if changed { "Transcript updated" } else { "Same result" });
                }
            }
        });
    }

    /// Goes back to what an entry said before it was retried.
    pub fn restore_entry(&self, id: &str) {
        self.change_entry(id, |entry| {
            entry.restore();
            true
        });
    }

    /// Runs `change` on one entry, and saves and shows the history if it returns true.
    fn change_entry(&self, id: &str, change: impl FnOnce(&mut Entry) -> bool) -> bool {
        let changed = {
            let mut inner = self.lock();
            let changed = inner.entries.iter_mut().find(|e| e.id == id).is_some_and(change);
            if changed {
                disk::save(&inner.entries, "history.json");
            }
            changed
        };
        if changed {
            self.emit_entries();
        }
        changed
    }

    pub fn clear_history(&self) {
        {
            let mut inner = self.lock();
            for file in inner.entries.iter().filter_map(|e| e.audio_file.as_ref()) {
                let _ = fs::remove_file(paths::audio().join(file));
            }
            inner.entries.clear();
            disk::save(&inner.entries, "history.json");
        }
        self.emit_entries();
    }

    pub fn copy_text(self: &Arc<Self>, value: &str) {
        match platform::copy(value) {
            Ok(()) => self.flash("Copied to clipboard"),
            Err(why) => self.flash(format!("Could not copy: {why}")),
        }
    }

    pub fn paste_last(self: &Arc<Self>) {
        let (last, trusted) = {
            let inner = self.lock();
            (inner.entries.first().map(|e| e.text.clone()), inner.input_trusted)
        };
        let Some(last) = last else { return };
        if trusted && platform::paste(&format!("{last} ")).is_ok() {
            return;
        }
        self.copy_text(&last);
    }

    /// Bytes of a kept recording, for playback in the window.
    pub fn read_audio(&self, file: &str) -> Result<Vec<u8>, String> {
        // History only ever stores bare file names; refuse anything that could leave the folder.
        if file.contains(['/', '\\']) || file.contains("..") {
            return Err("Invalid file name".into());
        }
        fs::read(paths::audio().join(file)).map_err(|e| e.to_string())
    }

    // MARK: Editing

    pub fn set_dictionary(&self, words: Vec<DictWord>) {
        let mut inner = self.lock();
        inner.dictionary = words;
        disk::save(&inner.dictionary, "dictionary.json");
    }

    pub fn set_snippets(&self, snippets: Vec<Snippet>) {
        let mut inner = self.lock();
        inner.snippets = snippets;
        disk::save(&inner.snippets, "snippets.json");
    }

    pub fn set_scratchpad(&self, value: String) {
        let mut inner = self.lock();
        if inner.scratchpad != value {
            disk::write_atomic("scratchpad.txt", value.as_bytes());
            inner.scratchpad = value;
        }
    }

    pub fn set_settings(self: &Arc<Self>, mut settings: Settings) {
        if !platform::hotkey_options().iter().any(|k| k.id == settings.hotkey) {
            settings.hotkey = platform::hotkey_options()[0].id.to_owned();
        }
        // One key cannot do both.
        if settings.edit_hotkey == settings.hotkey {
            settings.edit_hotkey.clear();
        }
        settings.model = ModelInfo::named(&settings.model).name.to_owned();
        settings.polish_model = PolishModel::named(&settings.polish_model).name.to_owned();
        let (model_changed, polish_changed) = {
            let mut inner = self.lock();
            let model_changed = inner.settings.model != settings.model;
            let polish_changed = inner.settings.needs_polish_model() != settings.needs_polish_model()
                || inner.settings.polish_model != settings.polish_model;
            if inner.settings.hotkey != settings.hotkey {
                platform::set_hotkey(&settings.hotkey);
            }
            if inner.settings.edit_hotkey != settings.edit_hotkey {
                platform::set_edit_hotkey(&settings.edit_hotkey);
            }
            inner.settings = settings;
            disk::save(&inner.settings, "settings.json");
            (model_changed, polish_changed)
        };
        if polish_changed {
            self.load_polish();
        }
        if model_changed {
            self.load_model();
        } else {
            self.emit_status();
        }
    }
}

/// Prints a step to the terminal in development builds. Never the text being worked on.
fn trace(message: impl FnOnce() -> String) {
    if cfg!(debug_assertions) {
        eprintln!("hams: {}", message());
    }
}

/// Whether `app`, a macOS display name, is a terminal.
fn is_terminal(app: &str) -> bool {
    const TERMINALS: [&str; 9] =
        ["Terminal", "iTerm", "iTerm2", "Warp", "Ghostty", "kitty", "Alacritty", "WezTerm", "Hyper"];
    TERMINALS.iter().any(|name| name.eq_ignore_ascii_case(app))
}

fn glossary(dictionary: &[DictWord]) -> Vec<String> {
    dictionary.iter().map(|d| d.word.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::HotkeyEvent::{Cancel, Press, Release};
    use super::*;

    fn actions(press_to_toggle: bool, events: &[HotkeyEvent]) -> Vec<KeyAction> {
        let mut held = false;
        events.iter().filter_map(|e| key_action(press_to_toggle, &mut held, *e)).collect()
    }

    #[test]
    fn terminals_are_recognised() {
        assert!(is_terminal("Terminal") && is_terminal("iTerm2") && is_terminal("Kitty"));
        assert!(!is_terminal("Notes") && !is_terminal("Google Chrome"));
    }

    #[test]
    fn holding_records_until_release() {
        assert_eq!(actions(false, &[Press, Release]), [KeyAction::Begin, KeyAction::End]);
        assert_eq!(actions(false, &[Press, Cancel]), [KeyAction::Begin, KeyAction::Cancel]);
    }

    #[test]
    fn each_full_press_toggles() {
        assert_eq!(actions(true, &[Press, Release, Press, Release]), [KeyAction::Toggle, KeyAction::Toggle]);
    }

    #[test]
    fn shortcuts_do_not_disturb_a_toggled_recording_but_escape_cancels_it() {
        assert_eq!(actions(true, &[Press, Release, Press, Cancel]), [KeyAction::Toggle]);
        assert_eq!(actions(true, &[Press, Release, Press, Cancel, Cancel]), [KeyAction::Toggle, KeyAction::Cancel]);
        assert_eq!(actions(true, &[Press, Release, Cancel]), [KeyAction::Toggle, KeyAction::Cancel]);
    }
}
