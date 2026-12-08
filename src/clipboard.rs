//! Desktop clipboard access with the usual command-line tools.

use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

/// Each tool with its arguments for the clipboard (Ctrl+V) and for the primary
/// selection (middle click).
const TOOLS: [(&str, &[&str], &[&str]); 3] = [
    ("wl-copy", &[], &["--primary"]),
    (
        "xclip",
        &["-selection", "clipboard"],
        &["-selection", "primary"],
    ),
    (
        "xsel",
        &["--clipboard", "--input"],
        &["--primary", "--input"],
    ),
];

/// Puts `text` in both selections, using the first tool that works.
pub fn copy(text: &str) -> io::Result<()> {
    for (program, clipboard, primary) in TOOLS {
        if run(program, clipboard, text).is_ok() {
            // The primary selection is an extra: not every desktop has one.
            let _ = run(program, primary, text);
            return Ok(());
        }
    }
    Err(io::Error::other(
        "cannot copy: install wl-clipboard or xclip",
    ))
}

/// Reads the clipboard, or the primary selection.
pub fn paste(primary: bool) -> io::Result<String> {
    let selection = if primary { "primary" } else { "clipboard" };
    let wayland: &[&str] = if primary {
        &["--no-newline", "--primary"]
    } else {
        &["--no-newline"]
    };
    let xsel = format!("--{selection}");
    let tools: [(&str, &[&str]); 3] = [
        ("wl-paste", wayland),
        ("xclip", &["-out", "-selection", selection]),
        ("xsel", &["--output", &xsel]),
    ];
    for (program, arguments) in tools {
        let output = Command::new(program)
            .args(arguments)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(output) = output {
            if output.status.success() {
                return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
            }
        }
    }
    Err(io::Error::other("nothing to paste"))
}

fn run(program: &str, arguments: &[&str], text: &str) -> io::Result<()> {
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // The tool stays in the background to serve the text: keep Ctrl-C away from it.
        .process_group(0)
        .spawn()?;
    let written = match child.stdin.take() {
        Some(mut input) => input.write_all(text.as_bytes()),
        None => Err(io::Error::other("no pipe to the clipboard tool")),
    };
    let status = child.wait()?;
    written?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} failed")))
    }
}
