//! Settings screen: edits every option of the TOML configuration file.

use crate::config::{self, Config};
use crate::terminal::Display;
use crate::tuning::{Key, Keyboard};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Toggled with Enter or Space.
    Bool,
    /// Always has a value.
    Text,
    /// May be empty, which leaves the option out of the file.
    Optional,
}

pub struct Field {
    pub key: String,
    pub kind: Kind,
    pub value: String,
    pub hint: &'static str,
    /// Boolean field that must be on for this one to be editable.
    pub requires: Option<&'static str>,
}

/// What a key press did to the screen.
#[derive(Debug)]
pub enum Outcome {
    Continue,
    /// Closed without saving.
    Closed,
    /// First start only: the user gave up without a usable configuration.
    Quit,
    /// Saved to the file; the new, validated configuration.
    Saved(Box<Config>),
}

pub struct Settings {
    fields: Vec<Field>,
    selected: usize,
    editing: Option<String>,
    message: Option<(bool, String)>,
    dirty: bool,
    discard_armed: bool,
    quit_armed: bool,
    path: PathBuf,
    first_run: bool,
}

/// Suggested rigctld address (the Hamlib default port).
const RIGCTLD_DEFAULT: &str = "127.0.0.1:4532";

const NUMBERS: [&str; 2] = ["rate", "ollama-port"];
const DECIMALS: [&str; 3] = ["frequency", "threshold", "wpm"];

impl Field {
    /// Fields marked with * on screen: they must have a value.
    pub fn required(&self) -> bool {
        self.kind == Kind::Text
    }

    /// Name shown on screen: the TOML key, with macros spelled out.
    pub fn label(&self) -> String {
        match self.key.strip_prefix('f') {
            Some(number) if number.chars().all(|c| c.is_ascii_digit()) => {
                format!("macro F{number}")
            }
            _ => self.key.clone(),
        }
    }
}

fn flag(value: bool) -> String {
    value.to_string()
}

/// What the screen shows for each option: name, kind, help text and dependency.
struct Spec {
    key: &'static str,
    kind: Kind,
    hint: &'static str,
    requires: Option<&'static str>,
}

const fn spec(
    key: &'static str,
    kind: Kind,
    hint: &'static str,
    requires: Option<&'static str>,
) -> Spec {
    Spec {
        key,
        kind,
        hint,
        requires,
    }
}

/// Every option of the TOML file except the macros, in screen order.
const SPECS: [Spec; 16] = [
    spec("mycallsign", Kind::Text, "your own callsign", None),
    spec(
        "device",
        Kind::Text,
        "audio input: ALSA capture device (not used with stdin)",
        None,
    ),
    spec(
        "output-device",
        Kind::Text,
        "audio output: ALSA playback device for transmitting",
        None,
    ),
    spec(
        "stdin",
        Kind::Bool,
        "take the audio from a pipe (arecord ... | cwvista) instead of the input device",
        None,
    ),
    spec("rate", Kind::Text, "sample rate, 8000..192000 Hz", None),
    spec("frequency", Kind::Text, "CW tone, 100..rate/4 Hz", None),
    spec("threshold", Kind::Text, "minimum level, 0.0001..1", None),
    spec("wpm", Kind::Text, "initial speed, 5..60", None),
    spec("ollama", Kind::Bool, "correct text with Ollama", None),
    spec(
        "ollama-model",
        Kind::Text,
        "Ollama model name",
        Some("ollama"),
    ),
    spec(
        "ollama-port",
        Kind::Text,
        "local Ollama port",
        Some("ollama"),
    ),
    spec(
        "ollama-prompt",
        Kind::Text,
        "system prompt file",
        Some("ollama"),
    ),
    spec(
        "ollama-debug",
        Kind::Optional,
        "request/response log file",
        Some("ollama"),
    ),
    spec(
        "rigctld",
        Kind::Optional,
        "Hamlib rigctld, IP:PORT (empty = no radio)",
        None,
    ),
    spec(
        "check-callsign",
        Kind::Bool,
        "recognise callsigns with the CTY database",
        None,
    ),
    spec(
        "cty-url",
        Kind::Text,
        "CTY database URL (https)",
        Some("check-callsign"),
    ),
];

/// The current value of an option, as text.
fn value_of(config: &Config, key: &str, first_run: bool) -> String {
    let path = |path: &Path| path.display().to_string();
    match key {
        "mycallsign" => config.mycallsign.clone().unwrap_or_default(),
        "device" => config.device.clone(),
        "output-device" => config.output_device.clone(),
        "stdin" => flag(config.stdin),
        "rate" => config.rate.to_string(),
        "frequency" => config.frequency.to_string(),
        "threshold" => config.threshold.to_string(),
        "wpm" => config.wpm.to_string(),
        "ollama" => flag(config.ollama),
        "ollama-model" => config.ollama_model.clone(),
        "ollama-port" => config.ollama_port.to_string(),
        "ollama-prompt" => path(&config.ollama_prompt),
        "ollama-debug" => config.ollama_debug.as_deref().map(path).unwrap_or_default(),
        "rigctld" => match config.rigctld {
            Some(address) => address.to_string(),
            // Suggested on the first start; clear it to run without a radio.
            None if first_run => RIGCTLD_DEFAULT.into(),
            None => String::new(),
        },
        "check-callsign" => flag(config.check_callsign),
        "cty-url" => config.cty_url.clone(),
        _ => String::new(),
    }
}

impl Settings {
    pub fn new(config: &Config, path: PathBuf, first_run: bool) -> Self {
        let mut fields: Vec<Field> = SPECS
            .iter()
            .map(|spec| Field {
                key: spec.key.into(),
                kind: spec.kind,
                value: value_of(config, spec.key, first_run),
                hint: spec.hint,
                requires: spec.requires,
            })
            .collect();
        for number in 1..=12 {
            let key = format!("f{number}");
            let value = config
                .macros
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&key))
                .map(|(_, text)| text.clone())
                .unwrap_or_default();
            fields.push(Field {
                key,
                kind: Kind::Optional,
                value,
                hint: "text sent with this function key; {MYCALL} is replaced by your callsign",
                requires: None,
            });
        }
        Self {
            fields,
            selected: 0,
            editing: None,
            message: None,
            dirty: false,
            discard_armed: false,
            quit_armed: false,
            path,
            first_run,
        }
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The text being typed into the selected field, if any.
    pub fn editing(&self) -> Option<&str> {
        self.editing.as_deref()
    }

    /// A message for the user: `true` marks an error.
    pub fn message(&self) -> Option<(bool, &str)> {
        self.message
            .as_ref()
            .map(|(error, text)| (*error, text.as_str()))
    }

    /// False when the field depends on an option that is switched off.
    pub fn enabled(&self, index: usize) -> bool {
        self.fields[index].requires.is_none_or(|key| {
            self.fields
                .iter()
                .any(|field| field.key == key && field.value == "true")
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn first_run(&self) -> bool {
        self.first_run
    }

    /// Builds and validates a configuration from the fields.
    pub fn to_config(&self) -> Result<Config, String> {
        let mut table = toml::Table::new();
        let mut macros = toml::Table::new();
        for (index, field) in self.fields.iter().enumerate() {
            let key = field.key.as_str();
            let value = field.value.trim();
            let is_macro = key.starts_with('f') && key[1..].chars().all(|c| c.is_ascii_digit());
            if field.kind == Kind::Optional && (value.is_empty() || !self.enabled(index)) {
                continue;
            }
            if field.kind == Kind::Text && value.is_empty() && self.enabled(index) {
                return Err(format!("{} is required", field.label()));
            }
            let parsed = if field.kind == Kind::Bool {
                toml::Value::Boolean(value == "true")
            } else if NUMBERS.contains(&key) {
                toml::Value::Integer(
                    value
                        .parse()
                        .map_err(|_| format!("{key}: not a valid whole number"))?,
                )
            } else if DECIMALS.contains(&key) {
                toml::Value::Float(
                    value
                        .parse()
                        .map_err(|_| format!("{key}: not a valid number"))?,
                )
            } else if is_macro {
                toml::Value::String(field.value.clone())
            } else {
                toml::Value::String(value.to_owned())
            };
            if is_macro {
                macros.insert(key.to_owned(), parsed);
            } else {
                table.insert(key.to_owned(), parsed);
            }
        }
        table.insert("macros".into(), toml::Value::Table(macros));
        let mut config: Config = toml::Value::Table(table)
            .try_into()
            .map_err(|error: toml::de::Error| error.message().to_owned())?;
        config = config::finish(config)?;
        config.path = Some(self.path.clone());
        Ok(config)
    }

    fn write(&self, config: &Config) -> io::Result<()> {
        let text = toml::to_string_pretty(config).map_err(io::Error::other)?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Write a temporary file first, so a failure cannot leave a half-written config.
        let temporary = self.path.with_extension("toml.tmp");
        std::fs::write(
            &temporary,
            format!("# cwvista configuration, written by the settings screen\n{text}"),
        )?;
        std::fs::rename(&temporary, &self.path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
    }

    fn fail(&mut self, text: impl Into<String>) {
        self.message = Some((true, text.into()));
    }

    fn save(&mut self) -> Outcome {
        let config = match self.to_config() {
            Ok(config) => config,
            Err(error) => {
                self.fail(error);
                return Outcome::Continue;
            }
        };
        if let Err(error) = self.write(&config) {
            self.fail(format!("cannot write {}: {error}", self.path.display()));
            return Outcome::Continue;
        }
        Outcome::Saved(Box::new(config))
    }

    fn move_selection(&mut self, delta: isize) {
        let last = self.fields.len() - 1;
        self.selected = self.selected.saturating_add_signed(delta).min(last);
        self.message = None;
        self.discard_armed = false;
        self.quit_armed = false;
    }

    fn commit(&mut self, value: String) {
        let previous = std::mem::replace(&mut self.fields[self.selected].value, value);
        // Check the whole configuration, but keep the edit: other fields may be
        // fixed next (for example the Ollama log needs Ollama switched on).
        self.message = match self.to_config() {
            Err(error) => Some((true, error)),
            Ok(_) => None,
        };
        self.dirty |= self.fields[self.selected].value != previous;
    }

    pub fn handle(&mut self, key: Key) -> Outcome {
        if let Some(buffer) = &mut self.editing {
            match key {
                Key::Character(character) if buffer.len() < 512 => buffer.push(character),
                Key::Backspace => {
                    buffer.pop();
                }
                Key::Enter => {
                    let value = self.editing.take().unwrap_or_default();
                    self.commit(value);
                }
                Key::Escape => self.editing = None,
                _ => {}
            }
            return Outcome::Continue;
        }
        match key {
            Key::PreviousTransmission => self.move_selection(-1),
            Key::NextTransmission => self.move_selection(1),
            Key::Tune(delta) => self.move_selection(if delta > 0 { -8 } else { 8 }),
            Key::Enter | Key::Character(' ') => {
                self.message = None;
                self.discard_armed = false;
                self.quit_armed = false;
                if !self.enabled(self.selected) {
                    let requires = self.fields[self.selected].requires.unwrap_or_default();
                    self.fail(format!("Switch {requires} on first"));
                    return Outcome::Continue;
                }
                let field = &mut self.fields[self.selected];
                if field.kind == Kind::Bool {
                    field.value = flag(field.value != "true");
                    self.dirty = true;
                    self.commit(self.fields[self.selected].value.clone());
                } else if field.key == "rigctld" && field.value.is_empty() {
                    self.editing = Some(RIGCTLD_DEFAULT.into());
                } else {
                    self.editing = Some(field.value.clone());
                }
            }
            Key::Character('s' | 'S') => return self.save(),
            Key::Escape => {
                // At the first start the program cannot go on without a valid configuration.
                if self.first_run && self.to_config().is_err() {
                    if self.quit_armed {
                        return Outcome::Quit;
                    }
                    self.quit_armed = true;
                    let reason = self.to_config().err().unwrap_or_default();
                    self.fail(format!(
                        "{reason}. Fill in the required values and press S, or Esc again to quit"
                    ));
                } else if self.dirty && !self.discard_armed {
                    self.discard_armed = true;
                    self.message = Some((
                        true,
                        "Unsaved changes: press S to save, or Esc again to discard".into(),
                    ));
                } else {
                    return Outcome::Closed;
                }
            }
            _ => {}
        }
        Outcome::Continue
    }
}

/// Shows the settings screen before anything else starts, and returns the
/// configuration to use (the saved one, or the original if closed unsaved).
pub fn first_run(config: Config) -> io::Result<Config> {
    let Some(path) = config.path.clone().or_else(config::default_path) else {
        return Ok(config);
    };
    let Some(mut keyboard) = Keyboard::open()? else {
        return Ok(config);
    };
    let mut display = Display::new(false, config.frequency);
    display.open_settings(Settings::new(&config, path, true))?;
    let mut result = config;
    let outcome = loop {
        let mut finished = None;
        for key in keyboard.read_keys()? {
            match display.settings_key(key)? {
                Outcome::Continue => {}
                outcome => {
                    finished = Some(outcome);
                    break;
                }
            }
        }
        if let Some(outcome) = finished {
            break outcome;
        }
    };
    keyboard.restore()?;
    let mut stdout = io::stdout().lock();
    write!(stdout, "\x1b[2J\x1b[H")?;
    stdout.flush()?;
    match outcome {
        Outcome::Saved(saved) => result = *saved,
        Outcome::Quit => {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "setup cancelled: required settings are missing",
            ))
        }
        _ => {}
    }
    result.needs_setup = false;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        let mut settings = Settings::new(&Config::default(), PathBuf::from("test.toml"), false);
        settings.fields[0].value = "IZ1ABC".into();
        settings
    }

    fn select(settings: &mut Settings, key: &str) {
        settings.selected = settings.fields.iter().position(|f| f.key == key).unwrap();
    }

    fn type_text(settings: &mut Settings, text: &str) {
        settings.handle(Key::Enter);
        if let Some(buffer) = &mut settings.editing {
            buffer.clear();
        }
        for character in text.chars() {
            settings.handle(Key::Character(character));
        }
        settings.handle(Key::Enter);
    }

    #[test]
    fn lists_every_option_of_the_toml_file() {
        let settings = settings();
        let keys: Vec<&str> = settings.fields().iter().map(|f| f.key.as_str()).collect();
        for expected in [
            "device",
            "output-device",
            "stdin",
            "rate",
            "frequency",
            "threshold",
            "wpm",
            "check-callsign",
            "mycallsign",
            "ollama",
            "ollama-model",
            "ollama-port",
            "ollama-prompt",
            "ollama-debug",
            "rigctld",
            "cty-url",
            "f1",
            "f12",
        ] {
            assert!(keys.contains(&expected), "missing {expected}");
        }
        // Everything the file accepts can be produced from the fields.
        let text = toml::to_string_pretty(&Config::default()).unwrap();
        let table: toml::Table = text.parse().unwrap();
        for key in table.keys().filter(|key| *key != "macros") {
            assert!(keys.contains(&key.as_str()), "field {key} not editable");
        }
    }

    #[test]
    fn defaults_round_trip_through_the_fields() {
        let config = settings().to_config().unwrap();
        assert_eq!(config.rate, 8000);
        assert_eq!(config.cty_url, crate::callsign::DEFAULT_URL);
        assert_eq!(config.path, Some(PathBuf::from("test.toml")));
        assert_eq!(config.mycallsign.as_deref(), Some("IZ1ABC"));
        assert!(config.rigctld.is_none());
    }

    #[test]
    fn editing_and_toggling_change_the_configuration() {
        let mut settings = settings();
        select(&mut settings, "frequency");
        type_text(&mut settings, "700");
        select(&mut settings, "check-callsign");
        settings.handle(Key::Enter);
        select(&mut settings, "mycallsign");
        type_text(&mut settings, "iu1bow");
        select(&mut settings, "f1");
        type_text(&mut settings, "CQ DE {MYCALL} K");
        let config = settings.to_config().unwrap();
        assert_eq!(config.frequency, 700.0);
        assert!(config.check_callsign);
        assert_eq!(config.mycallsign.as_deref(), Some("IU1BOW"));
        assert_eq!(config.macro_texts[0].as_deref(), Some("CQ DE IU1BOW K"));
        assert!(settings.dirty);
    }

    #[test]
    fn invalid_values_are_reported_and_not_saved() {
        let path =
            std::env::temp_dir().join(format!("cwvista-settings-{}.toml", std::process::id()));
        let mut settings = Settings::new(&Config::default(), path.clone(), false);
        settings.fields[0].value = "IZ1ABC".into();
        select(&mut settings, "wpm");
        type_text(&mut settings, "500");
        assert!(settings.message().is_some_and(|(error, _)| error));
        assert!(matches!(
            settings.handle(Key::Character('s')),
            Outcome::Continue
        ));
        assert!(!path.exists());
        select(&mut settings, "wpm");
        type_text(&mut settings, "abc");
        assert!(settings.to_config().unwrap_err().contains("wpm"));
        select(&mut settings, "cty-url");
        type_text(&mut settings, "http://example.com/cty.dat");
        assert!(settings.to_config().is_err());
    }

    #[test]
    fn saving_writes_a_file_that_loads_back() {
        let dir = std::env::temp_dir().join(format!("cwvista-save-{}", std::process::id()));
        let path = dir.join("nested").join("cwvista.toml");
        let mut settings = Settings::new(&Config::default(), path.clone(), true);
        select(&mut settings, "mycallsign");
        type_text(&mut settings, "IZ1ABC");
        select(&mut settings, "rigctld");
        type_text(&mut settings, "127.0.0.1:4532");
        select(&mut settings, "f2");
        type_text(&mut settings, "{MYCALL} {MYCALL}");
        let Outcome::Saved(saved) = settings.handle(Key::Character('S')) else {
            panic!("expected the file to be saved");
        };
        assert_eq!(saved.mycallsign.as_deref(), Some("IZ1ABC"));
        let content = std::fs::read_to_string(&path).unwrap();
        let loaded: Config = toml::from_str(&content).unwrap();
        let loaded = config::finish(loaded).unwrap();
        assert_eq!(loaded.mycallsign.as_deref(), Some("IZ1ABC"));
        assert_eq!(loaded.rigctld, saved.rigctld);
        assert_eq!(loaded.macro_texts[1].as_deref(), Some("IZ1ABC IZ1ABC"));
        assert_eq!(loaded.cty_url, saved.cty_url);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn escape_cancels_an_edit_and_asks_before_discarding_changes() {
        let mut settings = settings();
        select(&mut settings, "device");
        settings.handle(Key::Enter);
        settings.handle(Key::Character('x'));
        settings.handle(Key::Escape);
        assert_eq!(settings.fields()[settings.selected()].value, "default");
        assert!(matches!(settings.handle(Key::Escape), Outcome::Closed));
        select(&mut settings, "check-callsign");
        settings.handle(Key::Enter);
        assert!(matches!(settings.handle(Key::Escape), Outcome::Continue));
        assert!(settings.message().is_some_and(|(error, _)| error));
        assert!(matches!(settings.handle(Key::Escape), Outcome::Closed));
    }

    #[test]
    fn dependent_fields_need_their_switch() {
        let mut settings = settings();
        for key in [
            "ollama-model",
            "ollama-port",
            "ollama-prompt",
            "ollama-debug",
            "cty-url",
        ] {
            select(&mut settings, key);
            assert!(
                !settings.enabled(settings.selected()),
                "{key} should be off"
            );
            settings.handle(Key::Enter);
            assert!(settings.editing().is_none());
            assert!(settings.message().is_some_and(|(error, _)| error));
        }
        select(&mut settings, "ollama");
        settings.handle(Key::Enter);
        select(&mut settings, "check-callsign");
        settings.handle(Key::Enter);
        for key in [
            "ollama-model",
            "ollama-port",
            "ollama-prompt",
            "ollama-debug",
            "cty-url",
        ] {
            select(&mut settings, key);
            assert!(settings.enabled(settings.selected()), "{key} should be on");
        }
    }

    #[test]
    fn required_values_cannot_be_empty_when_enabled() {
        let mut settings = settings();
        select(&mut settings, "check-callsign");
        settings.handle(Key::Enter);
        select(&mut settings, "cty-url");
        type_text(&mut settings, "");
        assert!(settings.message().is_some_and(|(error, _)| error));
        assert!(settings.to_config().is_err());
        select(&mut settings, "ollama");
        settings.handle(Key::Enter);
        for key in ["ollama-model", "ollama-port", "ollama-prompt"] {
            select(&mut settings, key);
            type_text(&mut settings, "");
            assert!(settings.to_config().is_err(), "{key} must be required");
            type_text(
                &mut settings,
                if key == "ollama-port" { "11434" } else { "x" },
            );
        }
        select(&mut settings, "cty-url");
        type_text(&mut settings, "https://example.com/cty.dat");
        // ollama-debug stays optional.
        assert!(settings.to_config().is_ok());
    }

    #[test]
    fn switching_ollama_off_drops_its_debug_log() {
        let mut settings = settings();
        select(&mut settings, "ollama");
        settings.handle(Key::Enter);
        select(&mut settings, "ollama-debug");
        type_text(&mut settings, "/tmp/ollama.log");
        assert!(settings.to_config().unwrap().ollama_debug.is_some());
        select(&mut settings, "ollama");
        settings.handle(Key::Enter);
        assert!(settings.to_config().unwrap().ollama_debug.is_none());
    }

    #[test]
    fn rigctld_proposes_the_usual_address() {
        let mut first = Settings::new(&Config::default(), PathBuf::from("a.toml"), true);
        first.fields[0].value = "IZ1ABC".into();
        let config = first.to_config().unwrap();
        assert_eq!(config.rigctld.unwrap().to_string(), "127.0.0.1:4532");
        // Later, an empty value means "no radio" and is not re-enabled by saving.
        let mut later = settings();
        assert!(later.to_config().unwrap().rigctld.is_none());
        select(&mut later, "rigctld");
        later.handle(Key::Enter);
        assert_eq!(later.editing(), Some("127.0.0.1:4532"));
    }

    #[test]
    fn saving_is_refused_while_a_required_value_is_missing() {
        let path =
            std::env::temp_dir().join(format!("cwvista-required-{}.toml", std::process::id()));
        // A new setup has no callsign yet.
        let mut settings = Settings::new(&Config::default(), path.clone(), true);
        assert!(matches!(
            settings.handle(Key::Character('s')),
            Outcome::Continue
        ));
        assert!(settings
            .message()
            .is_some_and(|(error, text)| error && text.contains("mycallsign is required")));
        assert!(!path.exists());
        // Switched-on options bring their own required values.
        select(&mut settings, "mycallsign");
        type_text(&mut settings, "IZ1ABC");
        select(&mut settings, "check-callsign");
        settings.handle(Key::Enter);
        select(&mut settings, "cty-url");
        type_text(&mut settings, "");
        assert!(matches!(
            settings.handle(Key::Character('S')),
            Outcome::Continue
        ));
        assert!(!path.exists());
        select(&mut settings, "cty-url");
        type_text(&mut settings, "https://example.com/cty.dat");
        assert!(matches!(
            settings.handle(Key::Character('S')),
            Outcome::Saved(_)
        ));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn first_start_cannot_be_skipped_without_the_required_values() {
        let mut settings = Settings::new(&Config::default(), PathBuf::from("x.toml"), true);
        assert!(matches!(settings.handle(Key::Escape), Outcome::Continue));
        assert!(settings.message().is_some_and(|(error, _)| error));
        assert!(matches!(settings.handle(Key::Escape), Outcome::Quit));
        // Once everything required is there, Esc just closes.
        let mut settings = Settings::new(&Config::default(), PathBuf::from("x.toml"), true);
        settings.fields[0].value = "IZ1ABC".into();
        assert!(matches!(settings.handle(Key::Escape), Outcome::Closed));
    }

    #[test]
    fn selection_stays_inside_the_list() {
        let mut settings = settings();
        settings.handle(Key::PreviousTransmission);
        assert_eq!(settings.selected(), 0);
        for _ in 0..100 {
            settings.handle(Key::NextTransmission);
        }
        assert_eq!(settings.selected(), settings.fields().len() - 1);
    }
}
