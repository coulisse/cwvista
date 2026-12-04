//! Keyboard thread: tuning keys, TX input line, macros and Esc.

use crate::output::{lock_display, DisplayHandle};
use crate::shutdown::Shutdown;
use crate::{transmit, tuning};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

/// Shared state the keyboard thread reads and updates.
pub struct Context {
    pub frequency: Arc<AtomicU64>,
    pub noise_filter: Arc<AtomicBool>,
    pub done: Shutdown,
    pub stop: Shutdown,
    pub display: Option<DisplayHandle>,
    /// True while a transmission is queued or running.
    pub busy: Arc<AtomicBool>,
    /// Raised by Esc to interrupt the running transmission.
    pub abort: Shutdown,
    pub transmit_tx: SyncSender<String>,
    pub max_frequency: f64,
    pub macros: [Option<String>; 12],
}

/// The keyboard thread's state: shared flags plus the TX input line.
struct Session {
    context: Context,
    input: String,
    cursor: usize,
    history: tuning::TransmissionHistory,
}

/// Read keys until `done` or `stop`; restores the terminal on exit.
pub fn run(mut keyboard: tuning::Keyboard, context: Context) -> io::Result<()> {
    let (done, stop) = (context.done.clone(), context.stop.clone());
    let mut session = Session {
        context,
        input: String::new(),
        cursor: 0,
        history: tuning::TransmissionHistory::default(),
    };
    let result = (|| {
        session.show(None)?;
        while !done.is_requested() && !stop.is_requested() {
            for key in keyboard.read_keys()? {
                session.handle(key)?;
            }
        }
        Ok(())
    })();
    let restore = keyboard.restore();
    if result.is_err() || restore.is_err() {
        stop.request();
    }
    result.and(restore)
}

impl Session {
    /// Redraw the input line, if there is a screen.
    fn show(&self, error: Option<String>) -> io::Result<()> {
        if let Some(display) = &self.context.display {
            lock_display(display)?.input(&self.input, self.cursor, error)?;
        }
        Ok(())
    }

    fn handle(&mut self, key: tuning::Key) -> io::Result<()> {
        match key {
            tuning::Key::Tune(delta) => self.tune(delta),
            tuning::Key::ToggleNoise => self.toggle_noise(),
            tuning::Key::PreviousTransmission | tuning::Key::NextTransmission => {
                let previous_input = self.input.clone();
                match key {
                    tuning::Key::PreviousTransmission => self.history.previous(&mut self.input),
                    _ => self.history.next(&mut self.input),
                }
                if self.input != previous_input {
                    self.cursor = self.input.len();
                }
                self.show(None)
            }
            tuning::Key::CursorLeft => {
                self.cursor = self.cursor.saturating_sub(1);
                self.show(None)
            }
            tuning::Key::CursorRight => {
                self.cursor = (self.cursor + 1).min(self.input.len());
                self.show(None)
            }
            tuning::Key::Character(character) => self.insert_character(character),
            tuning::Key::Escape => self.escape(),
            tuning::Key::Macro(number) => self.insert_macro(number),
            tuning::Key::InvalidInput => {
                if let Some(display) = &self.context.display {
                    lock_display(display)?.input(
                        &self.input,
                        self.cursor,
                        Some("Usare solo caratteri Morse ASCII".into()),
                    )?;
                }
                Ok(())
            }
            tuning::Key::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.input.remove(self.cursor);
                }
                self.show(None)
            }
            tuning::Key::Enter => self.enter(),
        }
    }

    fn tune(&self, delta: i32) -> io::Result<()> {
        let context = &self.context;
        let current = f64::from_bits(context.frequency.load(Ordering::Relaxed));
        let next = tuning::adjust_frequency(current, delta, context.max_frequency);
        if next == current {
            return Ok(());
        }
        context.frequency.store(next.to_bits(), Ordering::Relaxed);
        if let Some(display) = &context.display {
            lock_display(display)?.frequency(next)?;
        } else {
            writeln!(io::stderr().lock(), "\nFrequenza: {next} Hz")?;
        }
        Ok(())
    }

    fn toggle_noise(&self) -> io::Result<()> {
        let context = &self.context;
        let enabled = !context.noise_filter.load(Ordering::Relaxed);
        context.noise_filter.store(enabled, Ordering::Relaxed);
        if let Some(display) = &context.display {
            lock_display(display)?.noise_filter(enabled)?;
        } else {
            writeln!(
                io::stderr().lock(),
                "\nFiltro anti-fruscio: {}",
                if enabled { "ON" } else { "OFF" }
            )?;
        }
        Ok(())
    }

    fn insert_character(&mut self, character: char) -> io::Result<()> {
        let error = if self.input.len() < 512 {
            self.input.insert(self.cursor, character);
            self.cursor += 1;
            None
        } else {
            Some("Massimo 512 caratteri".into())
        };
        self.show(error)
    }

    /// Stop a transmission in progress; otherwise clear the text typed in the
    /// transmit bar.
    fn escape(&mut self) -> io::Result<()> {
        if self.context.busy.load(Ordering::SeqCst) {
            self.context.abort.request();
        } else if !self.input.is_empty() {
            self.input.clear();
            self.cursor = 0;
            self.history.reset();
            self.show(None)?;
        }
        Ok(())
    }

    fn insert_macro(&mut self, number: u8) -> io::Result<()> {
        let error = match &self.context.macros[usize::from(number) - 1] {
            None => Some(format!("Macro F{number} non definita")),
            Some(text) if self.input.len() + text.len() > 512 => {
                Some("Massimo 512 caratteri".into())
            }
            Some(text) => {
                self.input.insert_str(self.cursor, text);
                self.cursor += text.len();
                None
            }
        };
        self.show(error)
    }

    /// Run a screen command, or queue the typed text for transmission.
    fn enter(&mut self) -> io::Result<()> {
        let text = match tuning::parse_submission(&self.input) {
            tuning::Submission::Command(command) => {
                self.input.clear();
                self.cursor = 0;
                if let Some(display) = &self.context.display {
                    let mut display = lock_display(display)?;
                    display.screen_command(command);
                    display.input(&self.input, self.cursor, None)?;
                }
                return Ok(());
            }
            tuning::Submission::UnknownCommand => {
                if let Some(display) = &self.context.display {
                    lock_display(display)?.input(
                        &self.input,
                        self.cursor,
                        Some("Comando sconosciuto: /HELP".into()),
                    )?;
                }
                return Ok(());
            }
            tuning::Submission::Transmit(text) => text,
        };
        let error = match transmit::normalize(text) {
            Err(error) => Some(error),
            Ok(text) => self.start_transmission(text)?,
        };
        self.show(error)
    }

    /// Queue `text`; returns an error message for the screen if one is
    /// already being sent.
    fn start_transmission(&mut self, text: String) -> io::Result<Option<String>> {
        let context = &self.context;
        if context
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(Some("Trasmissione gia in corso".into()));
        }
        context.abort.clear();
        if context.transmit_tx.send(text.clone()).is_err() {
            return Err(io::Error::other("thread decoder terminato"));
        }
        if self.input.trim().starts_with("//") {
            self.history.record(self.input.trim().to_owned());
        } else {
            self.history.record(text);
        }
        self.input.clear();
        self.cursor = 0;
        Ok(None)
    }
}
