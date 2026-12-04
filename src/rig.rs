use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Rig {
    address: SocketAddr,
}

impl Rig {
    pub fn new(address: SocketAddr) -> Self {
        Self { address }
    }

    fn command(&self, command: &str, timeout: Duration) -> io::Result<Vec<String>> {
        let operation = command.split_whitespace().next().unwrap_or(command);
        let context = |action: &str, error: io::Error| {
            let timeout = matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            );
            let kind = if timeout {
                io::ErrorKind::TimedOut
            } else {
                error.kind()
            };
            io::Error::new(
                kind,
                if timeout {
                    format!(
                        "rigctld {}: timeout {action} ({operation}); check the radio and its connection",
                        self.address
                    )
                } else {
                    format!("rigctld {}: {action} ({operation}): {error}", self.address)
                },
            )
        };
        let mut stream = TcpStream::connect_timeout(&self.address, Duration::from_secs(2))
            .map_err(|error| context("connecting", error))?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        writeln!(stream, "+\\{command}").map_err(|error| context("sending command", error))?;
        let mut reader = BufReader::new(stream);
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            if reader
                .read_line(&mut line)
                .map_err(|error| context("waiting for response", error))?
                == 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete rigctld response",
                ));
            }
            if line.len() > 4096 || lines.len() > 64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "rigctld response too long",
                ));
            }
            let line = line.trim_end().to_owned();
            if let Some(code) = line.strip_prefix("RPRT ") {
                if code != "0" {
                    let kind = if code == "-4" || code == "-11" {
                        io::ErrorKind::Unsupported
                    } else {
                        io::ErrorKind::Other
                    };
                    return Err(io::Error::new(
                        kind,
                        format!("Hamlib {command}: RPRT {code}"),
                    ));
                }
                return Ok(lines);
            }
            lines.push(line);
        }
    }

    fn value(&self, command: &str, key: &str) -> io::Result<String> {
        let lines = self.command(command, Duration::from_secs(3))?;
        lines
            .iter()
            .find_map(|line| line.strip_prefix(key))
            .or_else(|| lines.get(1).map(String::as_str))
            .map(|value| value.trim().to_owned())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Hamlib response without {key}"),
                )
            })
    }

    pub fn frequency(&self) -> io::Result<u64> {
        self.value("get_freq", "Frequency:")?
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid radio frequency"))
    }

    pub fn strength(&self) -> io::Result<i32> {
        self.value("get_level STRENGTH", "Level Value:")?
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid radio S-meter"))
    }

    fn stop_morse(&self) -> io::Result<()> {
        self.command("stop_morse", Duration::from_secs(3))
            .map(|_| ())
    }

    pub fn transmit(
        &self,
        text: &str,
        stop: &AtomicBool,
        mut on_character: impl FnMut(char) -> io::Result<()>,
    ) -> io::Result<()> {
        let text = crate::transmit::normalize(text)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let mode = self.value("get_mode", "Mode:")?;
        if mode != "CW" && mode != "CWR" {
            return Err(io::Error::other(format!(
                "radio is in {mode} mode, CW or CWR required"
            )));
        }
        if self.value("get_func FBKIN", "Func Status:")? != "1" {
            return Err(io::Error::other(
                "enable full break-in (FBKIN) on the radio",
            ));
        }
        let speed: u32 = self
            .value("get_level KEYSPD", "Level Value:")?
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid radio CW speed"))?;
        if !(5..=100).contains(&speed) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "radio CW speed out of range",
            ));
        }
        let result = (|| {
            if stop.load(Ordering::Relaxed) {
                return Err(crate::transmit::interrupted());
            }
            // The radio's keyer buffer is small: send the message in short chunks.
            let dot = 1.2 / f64::from(speed);
            let pause = |started: Instant, units: u64| -> io::Result<()> {
                let deadline = started + Duration::from_secs_f64(units as f64 * dot);
                while Instant::now() < deadline {
                    if stop.load(Ordering::Relaxed) {
                        return Err(crate::transmit::interrupted());
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Ok(())
            };
            for (prefix_space, chunk) in chunks(&text) {
                if stop.load(Ordering::Relaxed) {
                    return Err(crate::transmit::interrupted());
                }
                if prefix_space {
                    // Short word gap between chunks.
                    pause(Instant::now(), 4)?;
                }
                self.command(&format!("send_morse {chunk}"), Duration::from_secs(3))?;
                let started = Instant::now();
                if prefix_space {
                    on_character(' ')?;
                }
                // Report each character when the keyer reaches it, staying responsive to stop.
                let mut sent = String::new();
                for c in chunk.chars() {
                    sent.push(c);
                    if c != ' ' {
                        let end = crate::transmit::duration_units(&sent) - 7;
                        let own = crate::transmit::duration_units(&c.to_string()) - 7;
                        pause(started, end - own)?;
                    }
                    on_character(c)?;
                }
                pause(started, crate::transmit::duration_units(&chunk))?;
                self.command("wait_morse", Duration::from_secs(35))?;
            }
            if stop.load(Ordering::Relaxed) {
                return Err(crate::transmit::interrupted());
            }
            Ok(())
        })();
        if let Err(error) = result {
            if let Err(stop_error) = self.stop_morse() {
                return Err(io::Error::other(format!(
                    "{error}; CW stop not confirmed: {stop_error}"
                )));
            }
            return Err(error);
        }
        Ok(())
    }
}

fn chunks(text: &str) -> Vec<(bool, String)> {
    let mut result = Vec::new();
    let mut current = String::new();
    let mut prefix_space = false;
    for word in text.split_whitespace() {
        for (index, part) in word.as_bytes().chunks(25).enumerate() {
            let part = std::str::from_utf8(part).expect("normalized ASCII");
            let space = index == 0 && (!current.is_empty() || !result.is_empty());
            if !current.is_empty() && current.len() + usize::from(space) + part.len() > 25 {
                result.push((prefix_space, std::mem::take(&mut current)));
                prefix_space = space;
            }
            if !current.is_empty() && space {
                current.push(' ');
            } else if current.is_empty() && space && !result.is_empty() {
                prefix_space = true;
            }
            current.push_str(part);
        }
    }
    if !current.is_empty() {
        result.push((prefix_space, current));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn server(script: Vec<(&'static str, &'static str)>) -> (Rig, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let rig = Rig::new(listener.local_addr().unwrap());
        let worker = thread::spawn(move || {
            for (expected, response) in script {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut request)
                    .unwrap();
                assert_eq!(request.trim_end(), format!("+\\{expected}"));
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        (rig, worker)
    }

    #[test]
    fn reads_real_rigctld_extended_values() {
        let (rig, worker) = server(vec![
            ("get_freq", "get_freq:\nFrequency: 14074000\nRPRT 0\n"),
            ("get_func FBKIN", "get_func: FBKIN\n1\nRPRT 0\n"),
            ("get_level KEYSPD", "get_level: KEYSPD\n25\nRPRT 0\n"),
        ]);
        assert_eq!(rig.frequency().unwrap(), 14074000);
        assert_eq!(rig.value("get_func FBKIN", "Func Status:").unwrap(), "1");
        assert_eq!(rig.value("get_level KEYSPD", "Level Value:").unwrap(), "25");
        worker.join().unwrap();
    }

    #[test]
    fn reports_rigctld_response_timeout_with_context() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let rig = Rig::new(listener.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert_eq!(request, "+\\get_freq\n");
            thread::sleep(Duration::from_millis(150));
        });
        let error = rig
            .command("get_freq", Duration::from_millis(30))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let message = error.to_string();
        assert!(message.contains(&rig.address.to_string()));
        assert!(message.contains("timeout waiting for response (get_freq)"));
        assert!(message.contains("check the radio"));
        worker.join().unwrap();
    }

    #[test]
    fn reads_strength_and_reports_unsupported_and_invalid_values() {
        let (rig, worker) = server(vec![
            (
                "get_level STRENGTH",
                "get_level: STRENGTH\nLevel Value: -12\nRPRT 0\n",
            ),
            ("get_level STRENGTH", "get_level: STRENGTH\nRPRT -11\n"),
            (
                "get_level STRENGTH",
                "get_level: STRENGTH\nnot-a-number\nRPRT 0\n",
            ),
        ]);
        assert_eq!(rig.strength().unwrap(), -12);
        assert_eq!(
            rig.strength().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            rig.strength().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        worker.join().unwrap();
    }

    #[test]
    fn refuses_tx_without_full_break_in() {
        let (rig, worker) = server(vec![
            ("get_mode", "get_mode:\nMode: CW\nPassband: 500\nRPRT 0\n"),
            ("get_func FBKIN", "get_func: FBKIN\n0\nRPRT 0\n"),
        ]);
        assert!(rig
            .transmit("CQ", &AtomicBool::new(false), |_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("full break-in"));
        worker.join().unwrap();
    }

    #[test]
    fn abort_sends_stop_after_accepted_message() {
        let (rig, worker) = server(vec![
            ("get_mode", "get_mode:\nMode: CW\nPassband: 500\nRPRT 0\n"),
            ("get_func FBKIN", "get_func: FBKIN\n1\nRPRT 0\n"),
            ("get_level KEYSPD", "get_level: KEYSPD\n25\nRPRT 0\n"),
            ("send_morse CQ", "send_morse: CQ\nRPRT 0\n"),
            ("stop_morse", "stop_morse:\nRPRT 0\n"),
        ]);
        let stop = AtomicBool::new(false);
        let result = rig.transmit("CQ", &stop, |_| {
            stop.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        worker.join().unwrap();
    }

    #[test]
    fn long_message_is_sent_in_chunks_of_at_most_25_characters() {
        let text = "E E E E E E E E E E E E E E E E E E E E";
        let (rig, worker) = server(vec![
            ("get_mode", "get_mode:\nMode: CW\nPassband: 500\nRPRT 0\n"),
            ("get_func FBKIN", "get_func: FBKIN\n1\nRPRT 0\n"),
            ("get_level KEYSPD", "get_level: KEYSPD\n100\nRPRT 0\n"),
            (
                "send_morse E E E E E E E E E E E E E",
                "send_morse:\nRPRT 0\n",
            ),
            ("wait_morse", "wait_morse:\nRPRT 0\n"),
            ("send_morse E E E E E E E", "send_morse:\nRPRT 0\n"),
            ("wait_morse", "wait_morse:\nRPRT 0\n"),
        ]);
        let mut output = String::new();
        rig.transmit(text, &AtomicBool::new(false), |c| {
            output.push(c);
            Ok(())
        })
        .unwrap();
        assert_eq!(output, text);
        worker.join().unwrap();
    }

    #[test]
    fn sends_and_waits_for_cw_completion() {
        let (rig, worker) = server(vec![
            ("get_mode", "get_mode:\nMode: CW\nPassband: 500\nRPRT 0\n"),
            ("get_func FBKIN", "get_func: FBKIN\n1\nRPRT 0\n"),
            ("get_level KEYSPD", "get_level: KEYSPD\n100\nRPRT 0\n"),
            ("send_morse E", "send_morse: E\nRPRT 0\n"),
            ("wait_morse", "wait_morse:\nRPRT 0\n"),
        ]);
        let mut output = String::new();
        rig.transmit("E", &AtomicBool::new(false), |c| {
            output.push(c);
            Ok(())
        })
        .unwrap();
        assert_eq!(output, "E");
        worker.join().unwrap();
    }
}
