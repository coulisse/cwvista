use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub struct SignalGuard(Vec<signal_hook::SigId>);

pub fn adjust_frequency(current: f64, delta: i32, maximum: f64) -> f64 {
    (current + f64::from(delta)).clamp(100.0, maximum)
}

impl SignalGuard {
    pub fn register(stop: Arc<AtomicBool>) -> io::Result<Self> {
        let mut guard = Self(Vec::new());
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            guard
                .0
                .push(signal_hook::flag::register(signal, Arc::clone(&stop))?);
        }
        Ok(guard)
    }
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        for id in self.0.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

#[derive(Default)]
struct ArrowParser {
    state: u8,
    number: u32,
    /// Button, column and row of an SGR mouse report, and the field being read.
    mouse: [u32; 3],
    mouse_field: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Tune(i32),
    CursorLeft,
    CursorRight,
    PreviousTransmission,
    NextTransmission,
    ToggleNoise,
    /// A lone Esc key press (not part of an escape sequence).
    Escape,
    /// Function key F1..F12, as 1..=12.
    Macro(u8),
    Character(char),
    Backspace,
    Enter,
    /// Completes a command suggestion.
    Tab,
    /// Left mouse button pressed, at a 1-based screen position.
    Click {
        column: usize,
        row: usize,
    },
    /// Ctrl+V pastes the clipboard, the middle button the primary selection.
    Paste {
        primary: bool,
    },
    InvalidInput,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScreenCommand {
    Clear,
    ClearCalls,
    ClearAudio,
    Redraw,
    Help,
    Settings,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Submission<'a> {
    Command(ScreenCommand),
    Transmit(&'a str),
    UnknownCommand,
}

/// Commands typed in the TX bar, with a short description each.
pub const COMMANDS: &[(&str, &str)] = &[
    ("/clear", "Clear RX/TX text"),
    ("/clear calls", "Clear the recent callsigns"),
    ("/clear audio", "Clear the audio graph"),
    ("/redraw", "Redraw the screen"),
    ("/settings", "Edit the configuration file"),
    ("/help", "Show the list of commands"),
    ("/quit", "Say 73 and exit"),
];

/// Commands that start with what has been typed (a lone `/` lists them all).
pub fn suggestions(input: &str) -> Vec<(&'static str, &'static str)> {
    if !input.starts_with('/') || input.starts_with("//") {
        return Vec::new();
    }
    let typed = input.to_ascii_lowercase();
    let matches: Vec<_> = COMMANDS
        .iter()
        .copied()
        .filter(|(command, _)| command.starts_with(&typed))
        .collect();
    // Nothing left to complete when the only match is already typed in full.
    if matches.len() == 1 && matches[0].0 == typed {
        return Vec::new();
    }
    matches
}

pub fn parse_submission(input: &str) -> Submission<'_> {
    let input = input.trim();
    if input.starts_with("//") {
        return Submission::Transmit(&input[1..]);
    }
    if !input.starts_with('/') {
        return Submission::Transmit(input);
    }
    let words: Vec<_> = input.split_ascii_whitespace().collect();
    let matches = |expected: &[&str]| {
        words.len() == expected.len()
            && words
                .iter()
                .zip(expected)
                .all(|(word, expected)| word.eq_ignore_ascii_case(expected))
    };
    let command = if matches(&["/CLEAR"]) {
        ScreenCommand::Clear
    } else if matches(&["/CLEAR", "CALLS"]) {
        ScreenCommand::ClearCalls
    } else if matches(&["/CLEAR", "AUDIO"]) {
        ScreenCommand::ClearAudio
    } else if matches(&["/REDRAW"]) {
        ScreenCommand::Redraw
    } else if matches(&["/HELP"]) {
        ScreenCommand::Help
    } else if matches(&["/QUIT"]) || matches(&["/EXIT"]) {
        ScreenCommand::Quit
    } else if matches(&["/SETTINGS"]) {
        ScreenCommand::Settings
    } else {
        return Submission::UnknownCommand;
    };
    Submission::Command(command)
}

impl ArrowParser {
    fn feed(&mut self, byte: u8) -> Option<Key> {
        match (self.state, byte) {
            (_, 0x1b) => self.state = 1,
            (1, b'[') => self.state = 2,
            (1, b'O') => self.state = 6,
            (2, b'<') => {
                self.state = 8;
                self.mouse = [0; 3];
                self.mouse_field = 0;
            }
            (8, digit @ b'0'..=b'9') => {
                let value = &mut self.mouse[self.mouse_field];
                *value = (*value * 10 + u32::from(digit - b'0')).min(9999);
            }
            (8, b';') if self.mouse_field < 2 => self.mouse_field += 1,
            // `M` is a press and `m` a release; button 0 is the left one, 1 the middle.
            (8, end @ (b'M' | b'm')) => {
                self.state = 0;
                let [button, column, row] = self.mouse;
                if end == b'M' && button == 1 && self.mouse_field == 2 {
                    return Some(Key::Paste { primary: true });
                }
                if end == b'M' && button == 0 && self.mouse_field == 2 {
                    return Some(Key::Click {
                        column: column as usize,
                        row: row as usize,
                    });
                }
            }
            (8, 0x40..=0x7e) => self.state = 0,
            (2, b'5') => self.state = 3,
            (2, b'6') => self.state = 4,
            (2 | 6, key @ (b'A' | b'B' | b'C' | b'D')) => {
                self.state = 0;
                return match key {
                    b'C' => Some(Key::CursorRight),
                    b'D' => Some(Key::CursorLeft),
                    b'A' => Some(Key::PreviousTransmission),
                    b'B' => Some(Key::NextTransmission),
                    _ => None,
                };
            }
            (6, key @ b'P'..=b'S') => {
                self.state = 0;
                return Some(Key::Macro(key - b'P' + 1));
            }
            (2, digit @ (b'1' | b'2')) => {
                self.state = 7;
                self.number = u32::from(digit - b'0');
            }
            (7, digit @ b'0'..=b'9') => {
                self.number = (self.number * 10 + u32::from(digit - b'0')).min(999);
            }
            (7, b'~') => {
                self.state = 0;
                return match self.number {
                    11..=15 => Some(Key::Macro((self.number - 10) as u8)),
                    17..=21 => Some(Key::Macro((self.number - 11) as u8)),
                    23 | 24 => Some(Key::Macro((self.number - 12) as u8)),
                    _ => None,
                };
            }
            (7, 0x40..=0x7e) => self.state = 0,
            (7, 0x20..=0x3f) => self.state = 5,
            (3 | 4, b'~') => {
                let delta = if self.state == 3 { 10 } else { -10 };
                self.state = 0;
                return Some(Key::Tune(delta));
            }
            (2..=5, 0x40..=0x7e) => self.state = 0,
            (2..=5, 0x20..=0x3f) => self.state = 5,
            (0, 0x0e) => return Some(Key::ToggleNoise),
            (0, 0x16) => return Some(Key::Paste { primary: false }),
            (0, b'\r' | b'\n') => return Some(Key::Enter),
            (0, b'\t') => return Some(Key::Tab),
            (0, 0x08 | 0x7f) => return Some(Key::Backspace),
            (0, b' '..=b'~') => return Some(Key::Character(char::from(byte))),
            (0, 0x80..=0xff) => return Some(Key::InvalidInput),
            _ => self.state = 0,
        }
        None
    }
}

#[derive(Default)]
pub struct TransmissionHistory {
    sent: Vec<String>,
    browsing: Option<HistoryBrowse>,
}

struct HistoryBrowse {
    entries: Vec<String>,
    draft: String,
    position: usize,
}

impl TransmissionHistory {
    pub fn record(&mut self, text: String) {
        self.sent.push(text);
        self.browsing = None;
    }

    /// Forget the draft saved while browsing (the input line was discarded).
    pub fn reset(&mut self) {
        self.browsing = None;
    }

    pub fn previous(&mut self, input: &mut String) {
        if self.sent.is_empty() {
            return;
        }
        let browse = self.browsing.get_or_insert_with(|| HistoryBrowse {
            entries: self.sent.clone(),
            draft: input.clone(),
            position: self.sent.len(),
        });
        browse.save(input);
        browse.position = browse.position.saturating_sub(1);
        *input = browse.entries[browse.position].clone();
    }

    pub fn next(&mut self, input: &mut String) {
        let Some(browse) = &mut self.browsing else {
            return;
        };
        browse.save(input);
        browse.position = (browse.position + 1).min(browse.entries.len());
        *input = if browse.position == browse.entries.len() {
            browse.draft.clone()
        } else {
            browse.entries[browse.position].clone()
        };
    }
}

impl HistoryBrowse {
    fn save(&mut self, input: &str) {
        if self.position == self.entries.len() {
            self.draft = input.to_owned();
        } else {
            self.entries[self.position] = input.to_owned();
        }
    }
}

pub struct Keyboard {
    tty: File,
    original: libc::termios,
    restored: bool,
    mouse: bool,
    parser: ArrowParser,
}

/// Report button presses (1000) with SGR coordinates (1006), and stop doing so.
const MOUSE_ON: &[u8] = b"\x1b[?1000h\x1b[?1006h";
const MOUSE_OFF: &[u8] = b"\x1b[?1006l\x1b[?1000l";

impl Keyboard {
    pub fn open() -> io::Result<Option<Self>> {
        let tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
        let fd = tty.as_raw_fd();
        // Only the foreground process group may change or read the terminal.
        let foreground = unsafe { libc::tcgetpgrp(fd) };
        if foreground == -1 {
            return Err(io::Error::last_os_error());
        }
        if foreground != unsafe { libc::getpgrp() } {
            return Ok(None);
        }
        let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
        if unsafe { libc::tcgetattr(fd, original.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let original = unsafe { original.assume_init() };
        let mut settings = original;
        settings.c_iflag &= !(libc::IXON | libc::IXOFF);
        // IEXTEN off lets Ctrl+V reach the program.
        settings.c_lflag &= !(libc::ICANON | libc::ECHO | libc::IEXTEN);
        settings.c_cc[libc::VMIN] = 0;
        settings.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &settings) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(Self {
            tty,
            original,
            restored: false,
            mouse: false,
            parser: ArrowParser::default(),
        }))
    }

    /// Asks the terminal to send mouse clicks along with the keys.
    pub fn enable_mouse(&mut self) -> io::Result<()> {
        self.mouse = true;
        self.tty.write_all(MOUSE_ON)
    }

    pub fn read_keys(&mut self) -> io::Result<Vec<Key>> {
        let mut descriptor = libc::pollfd {
            fd: self.tty.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut descriptor, 1, 100) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(Vec::new())
            } else {
                Err(error)
            };
        }
        if descriptor.revents & (libc::POLLERR | libc::POLLNVAL | libc::POLLHUP) != 0 {
            return Err(io::Error::other("keyboard terminal unavailable"));
        }
        if ready == 0 || descriptor.revents & libc::POLLIN == 0 {
            // Nothing followed the ESC byte for a whole poll interval: a lone Esc key.
            if ready == 0 && self.parser.state == 1 {
                self.parser.state = 0;
                return Ok(vec![Key::Escape]);
            }
            return Ok(Vec::new());
        }
        let mut bytes = [0; 64];
        let count = match self.tty.read(&mut bytes) {
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Ok(bytes[..count]
            .iter()
            .filter_map(|&byte| self.parser.feed(byte))
            .collect())
    }

    pub fn restore(&mut self) -> io::Result<()> {
        if !self.restored {
            if self.mouse {
                self.tty.write_all(MOUSE_OFF)?;
            }
            if unsafe { libc::tcsetattr(self.tty.as_raw_fd(), libc::TCSANOW, &self.original) } != 0
            {
                return Err(io::Error::last_os_error());
            }
            self.restored = true;
        }
        Ok(())
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        if !self.restored {
            // Best effort if unwinding prevents the normal, checked restoration.
            if self.mouse {
                let _ = self.tty.write_all(MOUSE_OFF);
            }
            unsafe { libc::tcsetattr(self.tty.as_raw_fd(), libc::TCSANOW, &self.original) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_buttons_and_ctrl_v_become_clicks_and_pastes() {
        let mut parser = ArrowParser::default();
        let keys: Vec<_> = b"\x1b[<0;12;7M\x1b[<0;12;7m\x1b[<2;1;1M\x1b[<64;1;1Ma\x16\x1b[<1;1;1M"
            .iter()
            .filter_map(|&byte| parser.feed(byte))
            .collect();
        assert_eq!(
            keys,
            [
                Key::Click { column: 12, row: 7 },
                Key::Character('a'),
                Key::Paste { primary: false },
                Key::Paste { primary: true },
            ]
        );
    }

    #[test]
    fn lone_escape_leaves_parser_waiting_and_sequences_do_not() {
        let mut parser = ArrowParser::default();
        assert_eq!(parser.feed(0x1b), None);
        assert_eq!(parser.state, 1);
        assert_eq!(parser.feed(b'['), None);
        assert_eq!(parser.feed(b'A'), Some(Key::PreviousTransmission));
        assert_eq!(parser.state, 0);
    }

    #[test]
    fn function_keys_map_to_macros() {
        let parse = |bytes: &[u8]| {
            let mut parser = ArrowParser::default();
            bytes
                .iter()
                .filter_map(|b| parser.feed(*b))
                .collect::<Vec<_>>()
        };
        assert_eq!(parse(b"\x1bOP"), [Key::Macro(1)]);
        assert_eq!(parse(b"\x1bOS"), [Key::Macro(4)]);
        assert_eq!(parse(b"\x1b[11~"), [Key::Macro(1)]);
        assert_eq!(parse(b"\x1b[15~"), [Key::Macro(5)]);
        assert_eq!(parse(b"\x1b[17~"), [Key::Macro(6)]);
        assert_eq!(parse(b"\x1b[21~"), [Key::Macro(10)]);
        assert_eq!(parse(b"\x1b[23~"), [Key::Macro(11)]);
        assert_eq!(parse(b"\x1b[24~"), [Key::Macro(12)]);
        assert_eq!(parse(b"\x1b[15;2~a"), [Key::Character('a')]);
        assert_eq!(parse(b"\x1b[5~"), [Key::Tune(10)]);
        assert_eq!(parse(b"\x1b[A"), [Key::PreviousTransmission]);
    }

    #[test]
    fn screen_commands_are_separate_from_transmission() {
        for (input, command) in [
            ("/clear", ScreenCommand::Clear),
            (" /ClEaR   calls ", ScreenCommand::ClearCalls),
            ("/CLEAR AUDIO", ScreenCommand::ClearAudio),
            ("/REDRAW", ScreenCommand::Redraw),
            ("/HELP", ScreenCommand::Help),
            ("/quit", ScreenCommand::Quit),
            ("/EXIT", ScreenCommand::Quit),
            ("/SETTINGS", ScreenCommand::Settings),
        ] {
            assert_eq!(parse_submission(input), Submission::Command(command));
        }
        assert_eq!(parse_submission("/CLEAr extra"), Submission::UnknownCommand);
        assert_eq!(parse_submission("/CQ"), Submission::UnknownCommand);
        assert_eq!(parse_submission("//HELP"), Submission::Transmit("/HELP"));
        assert_eq!(
            parse_submission("  //CQ TEST  "),
            Submission::Transmit("/CQ TEST")
        );
        assert_eq!(parse_submission("CQ /P"), Submission::Transmit("CQ /P"));
    }

    #[test]
    fn parses_arrow_sequences_across_reads() {
        let mut parser = ArrowParser::default();
        let keys: Vec<_> = b"\x1b[C\x1b[D\x1bOA\x1b[B\x1b[5~\x1b[6~\x1b[3~\x1b[1;5CnN\x0e\r\x7f"
            .iter()
            .filter_map(|&byte| parser.feed(byte))
            .collect();
        assert_eq!(
            keys,
            [
                Key::CursorRight,
                Key::CursorLeft,
                Key::PreviousTransmission,
                Key::NextTransmission,
                Key::Tune(10),
                Key::Tune(-10),
                Key::Character('n'),
                Key::Character('N'),
                Key::ToggleNoise,
                Key::Enter,
                Key::Backspace
            ]
        );
    }

    #[test]
    fn tuning_stays_within_detector_limits() {
        assert_eq!(adjust_frequency(100.0, -50, 2000.0), 100.0);
        assert_eq!(adjust_frequency(1980.0, 50, 2000.0), 2000.0);
    }

    #[test]
    fn reset_drops_the_draft_saved_while_browsing() {
        let mut history = TransmissionHistory::default();
        history.record("CQ".into());
        let mut input = "draft".to_owned();
        history.previous(&mut input);
        assert_eq!(input, "CQ");
        history.reset();
        input.clear();
        history.next(&mut input);
        assert_eq!(input, "");
        history.previous(&mut input);
        history.next(&mut input);
        assert_eq!(input, "");
    }

    #[test]
    fn suggestions_follow_what_is_typed() {
        assert_eq!(suggestions("/").len(), COMMANDS.len());
        assert_eq!(
            suggestions("/se"),
            vec![("/settings", "Edit the configuration file")]
        );
        let clear: Vec<_> = suggestions("/clear").iter().map(|c| c.0).collect();
        assert_eq!(clear, ["/clear", "/clear calls", "/clear audio"]);
        assert_eq!(suggestions("/clear a").len(), 1);
        // Nothing to complete, or not a command at all.
        assert!(suggestions("/QUIT").is_empty() && suggestions("/quit").is_empty());
        assert!(suggestions("/nothing").is_empty());
        assert!(suggestions("//CQ").is_empty());
        assert!(suggestions("CQ TEST").is_empty());
        assert!(suggestions("").is_empty());
    }

    #[test]
    fn tab_is_a_key() {
        let mut parser = ArrowParser::default();
        assert_eq!(parser.feed(b'\t'), Some(Key::Tab));
    }

    #[test]
    fn history_navigation_preserves_draft_and_edits() {
        let mut history = TransmissionHistory::default();
        let mut input = "draft".to_owned();
        history.previous(&mut input);
        history.next(&mut input);
        assert_eq!(input, "draft");
        history.record("CQ".into());
        history.record("TEST".into());
        history.previous(&mut input);
        assert_eq!(input, "TEST");
        input.push('!');
        history.previous(&mut input);
        assert_eq!(input, "CQ");
        history.previous(&mut input);
        assert_eq!(input, "CQ");
        history.next(&mut input);
        assert_eq!(input, "TEST!");
        history.next(&mut input);
        assert_eq!(input, "draft");
        history.next(&mut input);
        assert_eq!(input, "draft");
        history.previous(&mut input);
        assert_eq!(input, "TEST!");
        history.record("TEST!".into());
        input.clear();
        history.previous(&mut input);
        assert_eq!(input, "TEST!");
        history.previous(&mut input);
        assert_eq!(input, "TEST");
    }
}
