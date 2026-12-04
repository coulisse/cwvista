use std::f64::consts::PI;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn morse(c: char) -> Option<&'static str> {
    Some(match c {
        'A' => ".-",
        'B' => "-...",
        'C' => "-.-.",
        'D' => "-..",
        'E' => ".",
        'F' => "..-.",
        'G' => "--.",
        'H' => "....",
        'I' => "..",
        'J' => ".---",
        'K' => "-.-",
        'L' => ".-..",
        'M' => "--",
        'N' => "-.",
        'O' => "---",
        'P' => ".--.",
        'Q' => "--.-",
        'R' => ".-.",
        'S' => "...",
        'T' => "-",
        'U' => "..-",
        'V' => "...-",
        'W' => ".--",
        'X' => "-..-",
        'Y' => "-.--",
        'Z' => "--..",
        '0' => "-----",
        '1' => ".----",
        '2' => "..---",
        '3' => "...--",
        '4' => "....-",
        '5' => ".....",
        '6' => "-....",
        '7' => "--...",
        '8' => "---..",
        '9' => "----.",
        ':' => "---...",
        '.' => ".-.-.-",
        ',' => "--..--",
        '?' => "..--..",
        '@' => ".--.-.",
        '!' => "-.-.--",
        '\'' => ".----.",
        '/' => "-..-.",
        '(' => "-.--.",
        ')' => "-.--.-",
        '_' => ".-...",
        '$' => "...-..-",
        '>' => "...-.-",
        '<' => ".-.-",
        '~' => "...-.",
        '=' => "-...-",
        '+' => ".-.-.",
        '-' => "-....-",
        _ => return None,
    })
}

/// Convert supported ASCII Morse characters to uppercase and collapse whitespace.
pub fn normalize(text: &str) -> Result<String, String> {
    let mut result = String::new();
    let mut space = false;
    for c in text.chars() {
        if c.is_ascii_whitespace() {
            space = !result.is_empty();
        } else {
            let c = c.to_ascii_uppercase();
            if morse(c).is_none() {
                return Err(format!("Carattere Morse non supportato: {c:?}"));
            }
            if space {
                result.push(' ');
            }
            result.push(c);
            space = false;
        }
    }
    if result.is_empty() {
        Err("Il testo Morse è vuoto".into())
    } else {
        Ok(result)
    }
}

#[derive(Debug, PartialEq)]
struct Segment {
    tone: bool,
    units: u8,
    character: Option<char>,
}

fn segments(text: &str) -> Vec<Segment> {
    let mut result = Vec::new();
    let mut first = true;
    let mut word_gap = false;
    for c in text.chars() {
        if c == ' ' {
            word_gap = true;
            continue;
        }
        if !first {
            result.push(Segment {
                tone: false,
                units: if word_gap { 7 } else { 3 },
                character: None,
            });
        }
        for (index, symbol) in morse(c).expect("normalized text").bytes().enumerate() {
            if index != 0 {
                result.push(Segment {
                    tone: false,
                    units: 1,
                    character: None,
                });
            }
            result.push(Segment {
                tone: true,
                units: if symbol == b'.' { 1 } else { 3 },
                character: (index == 0).then_some(c),
            });
        }
        first = false;
        word_gap = false;
    }
    result
}

pub fn duration_units(text: &str) -> u64 {
    segments(text)
        .iter()
        .map(|segment| u64::from(segment.units))
        .sum::<u64>()
        + 7
}

// Round cumulative positions, rather than each segment, to avoid timing drift.
struct Timing {
    units: u128,
    samples: u128,
    rate: u32,
    wpm: u32,
}

impl Timing {
    fn next(&mut self, units: u8) -> u64 {
        self.units += u128::from(units);
        let denominator = 5 * u128::from(self.wpm);
        let end = (self.units * 6 * u128::from(self.rate) + denominator / 2) / denominator;
        let length = end - self.samples;
        self.samples = end;
        length as u64
    }
}

fn sample(position: u64, length: u64, rate: u32, frequency: f64) -> i16 {
    let ramp = (u64::from(rate) / 200).min(length / 2);
    let edge = position.min(length - 1 - position);
    let envelope = if ramp == 0 || edge >= ramp {
        1.0
    } else {
        (0.5 * PI * edge as f64 / ramp as f64).sin().powi(2)
    };
    (i16::MAX as f64
        * 0.6
        * envelope
        * (2.0 * PI * frequency * position as f64 / f64::from(rate)).sin()) as i16
}

struct Player(Child);

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The error reported when a transmission is stopped on request.
pub fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "trasmissione interrotta")
}

fn stopped(stop: &AtomicBool) -> io::Result<()> {
    if stop.load(Ordering::Relaxed) {
        Err(interrupted())
    } else {
        Ok(())
    }
}

fn status_error(status: ExitStatus) -> io::Error {
    io::Error::other(format!("aplay terminato con {status}"))
}

fn check_player(player: &mut Player, stop: &AtomicBool) -> io::Result<()> {
    stopped(stop)?;
    if let Some(status) = player.0.try_wait()? {
        return Err(status_error(status));
    }
    Ok(())
}

fn wait_until(deadline: Instant, player: &mut Player, stop: &AtomicBool) -> io::Result<()> {
    loop {
        check_player(player, stop)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        thread::sleep(remaining.min(Duration::from_millis(5)));
    }
}

/// Send Morse as S16_LE mono PCM to aplay. The callback runs immediately before
/// each letter is queued; a word-space callback precedes the next letter.
/// The aplay/device playback latency cannot be observed through its stdin.
pub fn transmit(
    text: &str,
    frequency: f64,
    wpm: u32,
    rate: u32,
    device: &str,
    stop: &AtomicBool,
    mut on_character: impl FnMut(char) -> io::Result<()>,
) -> io::Result<()> {
    let text = normalize(text).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    if rate == 0
        || wpm == 0
        || !frequency.is_finite()
        || frequency <= 0.0
        || frequency >= f64::from(rate) / 2.0
        || u64::from(wpm) * 5 > u64::from(rate) * 6
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "parametri audio Morse non validi",
        ));
    }
    stopped(stop)?;
    let (mut output, input) = UnixStream::pair()?;
    output.set_nonblocking(true)?;
    let mut player = Player(
        Command::new("aplay")
            .args(["-q", "-t", "raw", "-f", "S16_LE", "-c", "1", "-r"])
            .arg(rate.to_string())
            .arg("-D")
            .arg(device)
            .args(["--buffer-time=40000", "--period-time=10000"])
            .stdin(Stdio::from(OwnedFd::from(input)))
            .spawn()?,
    );
    let mut timing = Timing {
        units: 0,
        samples: 0,
        rate,
        wpm,
    };
    let mut deadline = Instant::now();
    let chunk_size = (rate / 100).clamp(1, 1024) as u64;
    let mut word_gap = false;
    for segment in segments(&text) {
        let length = timing.next(segment.units);
        if !segment.tone && segment.units == 7 {
            word_gap = true;
        }
        let mut position = 0;
        while position < length {
            wait_until(deadline, &mut player, stop)?;
            // Do not catch up by queueing an unlimited amount after a delay.
            if Instant::now().saturating_duration_since(deadline) > Duration::from_millis(10) {
                deadline = Instant::now();
            }
            if position == 0 {
                if let Some(c) = segment.character {
                    if word_gap {
                        on_character(' ')?;
                        stopped(stop)?;
                        word_gap = false;
                    }
                    on_character(c)?;
                    stopped(stop)?;
                }
            }
            let count = (length - position).min(chunk_size);
            let mut bytes = Vec::with_capacity(count as usize * 2);
            for i in position..position + count {
                let value = if segment.tone {
                    sample(i, length, rate, frequency)
                } else {
                    0
                };
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            let mut written = 0;
            while written < bytes.len() {
                check_player(&mut player, stop)?;
                match output.write(&bytes[written..]) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "aplay non accetta dati",
                        ))
                    }
                    Ok(n) => written += n,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            position += count;
            deadline += Duration::from_secs_f64(count as f64 / f64::from(rate));
        }
    }
    drop(output);
    loop {
        stopped(stop)?;
        if let Some(status) = player.0.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(status_error(status))
            };
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_validates_and_collapses_ascii_whitespace() {
        assert_eq!(normalize(" \t cq\n  test  1? ").unwrap(), "CQ TEST 1?");
        assert!(normalize(" \n\t").is_err());
        assert_eq!(normalize("a=1").unwrap(), "A=1");
        assert!(normalize("A#1").is_err());
        assert!(normalize("é").is_err());
        assert!(normalize("A\u{a0}B").is_err());
    }

    #[test]
    fn all_decoder_characters_have_their_expected_encoding() {
        let chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789:.,?@!'/()_$><~";
        let codes = [
            ".-", "-...", "-.-.", "-..", ".", "..-.", "--.", "....", "..", ".---", "-.-", ".-..",
            "--", "-.", "---", ".--.", "--.-", ".-.", "...", "-", "..-", "...-", ".--", "-..-",
            "-.--", "--..", "-----", ".----", "..---", "...--", "....-", ".....", "-....", "--...",
            "---..", "----.", "---...", ".-.-.-", "--..--", "..--..", ".--.-.", "-.-.--", ".----.",
            "-..-.", "-.--.", "-.--.-", ".-...", "...-..-", "...-.-", ".-.-", "...-.",
        ];
        assert_eq!(chars.chars().count(), codes.len());
        for (c, code) in chars.chars().zip(codes) {
            assert_eq!(morse(c), Some(code));
        }
    }

    #[test]
    fn spacing_and_letter_boundaries_follow_morse() {
        let actual: Vec<_> = segments("A E")
            .into_iter()
            .map(|s| (s.tone, s.units, s.character))
            .collect();
        assert_eq!(
            actual,
            vec![
                (true, 1, Some('A')),
                (false, 1, None),
                (true, 3, None),
                (false, 7, None),
                (true, 1, Some('E')),
            ]
        );
        assert_eq!(segments("ET")[1].units, 3);
    }

    #[test]
    fn cumulative_sample_rounding_avoids_drift() {
        let mut timing = Timing {
            units: 0,
            samples: 0,
            rate: 8000,
            wpm: 17,
        };
        let total: u64 = (0..100).map(|_| timing.next(1)).sum();
        assert_eq!(total, (100.0_f64 * 1.2 * 8000.0 / 17.0).round() as u64);
    }

    #[test]
    fn envelope_fades_both_edges_without_clipping() {
        let length = 480;
        let values: Vec<_> = (0..length)
            .map(|i| sample(i, length, 8000, 600.0))
            .collect();
        assert_eq!(values[0], 0);
        assert_eq!(values[values.len() - 1], 0);
        assert!(values.iter().any(|v| v.abs() > 10_000));
        assert!(values.iter().all(|v| v.abs() <= 19_661));
    }

    #[test]
    fn invalid_arguments_and_preexisting_stop_do_not_start_player() {
        let stop = AtomicBool::new(false);
        for (text, frequency, wpm, rate) in [
            ("", 600.0, 20, 8000),
            ("E", f64::NAN, 20, 8000),
            ("E", 4000.0, 20, 8000),
            ("E", 600.0, 0, 8000),
            ("E", 600.0, 20, 0),
        ] {
            assert_eq!(
                transmit(text, frequency, wpm, rate, "null", &stop, |_| Ok(()))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(
            transmit("E", 600.0, 20, 8000, "null", &stop, |_| Ok(()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    #[ignore = "requires aplay and ALSA's null device"]
    fn playback_callbacks_are_paced_and_errors_are_propagated() {
        let stop = AtomicBool::new(false);
        let start = Instant::now();
        let mut callbacks = Vec::new();
        transmit("E T", 600.0, 20, 8000, "null", &stop, |c| {
            callbacks.push((c, start.elapsed()));
            Ok(())
        })
        .unwrap();
        assert_eq!(callbacks.iter().map(|(c, _)| *c).collect::<String>(), "E T");
        let next = callbacks[2].1 - callbacks[0].1;
        assert!(next >= Duration::from_millis(450), "{next:?}");
        assert!(next < Duration::from_secs(2), "{next:?}");
        assert!(transmit(
            "E",
            600.0,
            20,
            8000,
            "cwvista-no-such-device",
            &stop,
            |_| Ok(())
        )
        .is_err());
    }

    #[test]
    #[ignore = "requires aplay and ALSA's null device"]
    fn callback_stop_interrupts_playback() {
        let stop = AtomicBool::new(false);
        let result = transmit("TEST", 600.0, 20, 8000, "null", &stop, |_| {
            stop.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
