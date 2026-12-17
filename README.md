![](media/logo.png)
![License](https://img.shields.io/badge/license-MIT-blue)
![rust](https://img.shields.io/badge/language-Rust-orange)

# cwvista

**cwvista** is a Linux terminal program that **reads Morse code (CW) from audio
and shows it as text, live**. It can also send Morse, either as an audio tone or
through a radio. It is written in Rust and derived from cWizard.

![cwvista decoding a CW QSO, highlighting the callsign and applying AI corrections](media/demo.gif)

*Demo on synthetic audio with deliberate keying errors, corrected by
`qwen2.5:7b` running locally.*

## At a glance

- **Decode CW** from your sound card (or from raw audio on stdin), with a level
  bar, an audio graph and an estimated speed (WPM).
- **Transmit CW**: type in the terminal and press Enter. It plays a tone, or
  keys a radio through Hamlib.
- **Callsigns** (optional): highlights callsigns and shows country, zones and
  coordinates.
- **AI correction** (optional): a local [Ollama](https://ollama.com/) model
  fixes decoding errors. Only the decoded *text* is sent, never audio, and
  nothing leaves your computer.

Everything optional is off by default. If Ollama is not available, cwvista
prints a warning and keeps working without it.

## Install

You need Linux, a terminal with colors and ALSA tools:

```console
sudo apt install alsa-utils      # arecord / aplay (Debian/Ubuntu)
```

### Prebuilt binary (x86_64)

```console
curl -LO https://github.com/coulisse/cwvista/releases/latest/download/cwvista-linux-x86_64.tar.gz
tar -xzf cwvista-linux-x86_64.tar.gz
cd cwvista-linux-x86_64
./cwvista
```

### From source (any architecture, including Raspberry Pi)

With Rust (Cargo) installed:

```console
git clone https://github.com/coulisse/cwvista.git
cd cwvista
cargo build --release
./target/release/cwvista
```

AI correction reads `ollama-prompt.md` from the current directory (or from the
`ollama-prompt` setting), so start cwvista from one of the folders above.

Optional extras:

| Feature | What you need |
| --- | --- |
| Callsigns | Internet on first use (downloads the CTY database) |
| AI correction | Ollama running locally, with a model installed |
| Radio control | Hamlib (`rigctld`) connected to your radio |

## Quick start

```console
./target/release/cwvista
```

The first time, a settings screen opens (see [Settings screen](#settings-screen)):
fill in your callsign, the tone you hear and the rest, press `S`, and the
program starts. Stop with Ctrl-C or `/quit`.

The only command-line options are:

| Option | Meaning |
| --- | --- |
| `--config FILE` | Read the settings from this TOML file |
| `-h`, `--help` | Show help |

Everything else is a setting in the configuration file.

- The level bar and the speed are always shown above the text.
- A new line starts after two seconds of silence, and after a word that
  normally ends a turn (`K`, `KN`, `AR`, `SK`). Display only.
- To save the text, redirect it: `cwvista > received.txt` (the screen goes to
  stderr only when stdout is a terminal).

### Useful keys

| Key | Action |
| --- | --- |
| Page Up / Page Down | Tone frequency +10 / -10 Hz |
| Ctrl+N | Noise-reduction filter on/off (off at startup) |
| Enter | Send the text typed in the TX line |

## Configuration file

All the settings live in one TOML file. Without arguments the program reads
`~/.config/cwvista/cwvista.toml` (or `$XDG_CONFIG_HOME/cwvista/cwvista.toml`);
`--config FILE` reads another one. Keys are listed below; flags are `true` or
`false`; omitted keys use the defaults.

| Key | Meaning | Default |
| --- | --- | --- |
| `mycallsign` | Your callsign (shown in the status bar, excluded from recognition, used by `{MYCALL}` in macros) | required in the settings screen |
| `device` | ALSA input device | `default` |
| `output-device` | ALSA output device (transmit tone) | `default` |
| `stdin` | Read raw audio from stdin instead of `arecord` | `false` |
| `rate` | Sample rate, 8000 to 192000 | `8000` |
| `frequency` | Tone frequency, 100 to rate/4 | `600` |
| `threshold` | Minimum signal level, 0.0001 to 1 | `0.01` |
| `wpm` | Starting speed guess, 5 to 60 | `20` |
| `ollama` | Enable AI correction | `false` |
| `ollama-model` | Ollama model (with `ollama`) | `qwen2.5:7b` |
| `ollama-port` | Ollama port (with `ollama`) | `11434` |
| `ollama-prompt` | Prompt file (with `ollama`) | `ollama-prompt.md` |
| `ollama-debug` | Log requests and answers (needs `ollama`, optional) | off |
| `rigctld` | Use a radio through Hamlib, `IP:PORT` | off |
| `check-callsign` | Highlight callsigns, show country data | `false` |
| `cty-url` | Where the CTY database is downloaded from (HTTPS only; with `check-callsign`) | the country-files.com URL |
| `[macros]` `f1`..`f12` | Transmit macros (see below) | none |

Older files with `callsigns` (now `check-callsign`) or `status` (obsolete: the
status bar is always shown) are still accepted.

```toml
mycallsign = "IZ1ABC"
frequency = 600
check-callsign = true
rigctld = "127.0.0.1:4532"
ollama = true
ollama-model = "qwen2.5:7b"
```

Start with:

```console
./target/release/cwvista --config cwvista.toml
```

Unknown keys and invalid values are rejected. Relative paths are relative to
the current directory.

### Reading audio from another program

Set `stdin = true` in a file and pipe the audio in:

```console
arecord -q -t raw -f S16_LE -c 1 -r 8000 | ./target/release/cwvista --config pipe.toml > received.txt
```

Raw audio must be mono, 16-bit little-endian PCM at the `rate` sample rate.
Convert WAV and other formats first. With `stdin = true` the program exits at
the end of the stream.

### Settings screen

Every key of the file can be edited from a screen inside the program, so you
never have to edit the TOML by hand:

- It opens by itself at start-up in an interactive terminal when the file does
  not exist, is empty, or has no `mycallsign`.
- Type `/settings` in the transmit bar at any time to open it again.
- `↑`/`↓` select, `Enter` edits a value (or toggles a yes/no one), `S` saves and
  `Esc` closes. Values are checked as you confirm them and again when saving.
  Empty optional values (`rigctld`, `ollama-debug`, macros) are left out of the
  file.
- Some values depend on a switch: `cty-url` can only be edited when
  `check-callsign` is on (and is then required); the Ollama options
  (`ollama-model`, `ollama-port`, `ollama-prompt`, all required, and the
  optional `ollama-debug`) only when `ollama` is on. Disabled rows are greyed.
- At the first start you cannot skip it while a required value (such as your
  callsign) is missing: `Esc` warns you, and a second `Esc` quits the program.
- The file is rewritten completely, so comments in it are not kept. Changes
  take effect the next time the program starts, except at the first start,
  where the saved values are used right away.

## Reading the screen

On start-up, in an interactive terminal, a short animation keys "CWVISTA" in
Morse, in plain ASCII and with sound (a tone at `frequency` played with
`aplay` on `output-device`, if available), then stays visible for one second
before the screen appears.

- **Level bar**: tone level from -60 to 0 dB, with a magenta peak marker. It
  also shows the frequency, filter and WPM.
- **AUDIO graph**: recent tone level over about 6 seconds (hidden on small
  terminals). Its dot is green when a tone is detected within 25 Hz of
  `frequency`, yellow with an arrow when a tone is detected but off frequency (`↑` raise
  the frequency, `↓` lower it),
  red while transmitting and gray otherwise.
- **AI dot**: green during an Ollama request, red on error, gray when idle.

### Tuning tips

- Set `frequency` close to the received tone: the detector is selective.
- Raise `threshold` if noise is decoded as letters.
- Turn on the noise filter (Ctrl+N) for noisy bands. It may still decode noise
  or miss weak signals, and it does not remove interference on the same
  frequency. With AI correction, it also removes runs of static (`E I S H T`)
  from the text before the model sees it.
- 8000 Hz is the recommended sample rate for CW.

## Callsign recognition

`check-callsign` highlights plausible callsigns in green and lists the three most
recent ones below the status, with country (DXCC), continent, CQ/ITU zones,
approximate coordinates and UTC offset.

- The CTY database is downloaded in the background to
  `${XDG_CACHE_HOME:-$HOME/.cache}/cwvista/cty_wt_mod.dat` and refreshed when it
  is a week old. If a download fails, the old copy is kept and the screen shows
  an error. Decoding is never blocked.
- The data comes from the prefix, so it is not necessarily where the station
  really is.
- The check looks at the format and the prefix only. **It does not prove that
  a callsign exists or is active.**
- It needs stdout and stderr on the same terminal; otherwise it is disabled
  with a warning.

## Transmitting Morse

Type in the TX line and press Enter (up to 512 characters, converted to
uppercase). Backspace deletes, the left/right arrows move the cursor, and
up/down recall earlier messages. Unsupported characters are reported before
sending. You can prepare the next message while one is being sent.

Screen commands (press Enter; they are not transmitted):

| Command | Action |
| --- | --- |
| `/clear` | Clear the RX/TX text |
| `/clear calls` | Clear the recent callsigns |
| `/clear audio` | Clear the audio graph |
| `/redraw` | Redraw the screen |
| `/settings` | Edit the configuration file |
| `/quit` | Say 73 and exit (also `/exit`, or Ctrl-C) |
| `/help` | Show this list |

**Copying words**: click a word in the RX / TX text to copy it, then paste it
elsewhere with Ctrl+V or the middle mouse button. In the cwvista transmit bar
the same two paste at the cursor. This needs `wl-clipboard`
(Wayland) or `xclip` / `xsel` (X11). While cwvista runs, hold Shift to select
text with the mouse as usual.

To send a text that starts with `/`, double the slash: `//P` sends `/P`.

### Macros (F1 to F12)

Pre-written messages go in a `[macros]` table of the config file, keys `f1` to
`f12`. `{MYCALL}` is replaced by your `mycallsign`:

```toml
mycallsign = "IZ1ABC"

[macros]
f1 = "CQ CQ DE {MYCALL} {MYCALL} K"
f2 = "{MYCALL}"
f3 = "UR RST 599 599 BK"
f4 = "TNX FER QSO 73 DE {MYCALL} SK"
```

Pressing a function key **inserts the text in the TX line** at the cursor. It
does not transmit: check or edit it, then press Enter. You can combine
several keys or add typed text. A key with no macro shows a message. Macros
are checked at startup: an invalid key, an unsupported character or `{MYCALL}`
without `mycallsign` stops cwvista with an error. Put the `[macros]` table
after all the other keys of the file. Macros need `--config`. Some terminals
or desktops capture some function keys (F1 for help, F10 for the menu, F11 for
full screen).

**Without a radio**, `aplay` plays a tone at the current frequency on
`output-device`. The speed follows the last received WPM (or `wpm`). This
only produces audio: it does not control PTT.

**Transmitted text** appears in pink in the RX/TX area. The whole message is
shown as soon as you press Enter, and the character being sent is shown in
bold, deeper pink; it moves along the text as the transmission proceeds.
Transmission starts immediately, even if the AI is still working on received
text; the corrections are applied to the screen later.

**Esc** stops the transmission in progress (with a radio it also sends
`stop_morse`, so the keyer is emptied). cwvista keeps running and goes back to
receiving. Without a transmission, Esc clears the text typed in the transmit
bar.

**While transmitting**, reception is paused, so anything received in the
meantime is lost. Transmit is unavailable with `stdin = true` or redirected output.

### Radio with Hamlib

Install Hamlib (`sudo apt install libhamlib-utils`) and find your radio model
with `rigctl -l`. Start `rigctld` in one terminal, for example for an IC-7300:

```console
rigctld -m 3073 -r /dev/ttyUSB0 -s 19200 -T 127.0.0.1
```

Then, in another terminal, set `rigctld = "127.0.0.1:4532"` in the
configuration file (the settings screen proposes this address) and start
`cwvista`. The status bar then shows the radio frequency (`RF`), the audio `Tone`, and
the S-meter (`S.`, refreshed about once a second). `S--` means the radio does
not support it and `S?` means the reading is unavailable. The frequency drops
the last Hz digit: 28049100 Hz is shown as `28.049.10`. RIT/XIT and split are
not taken into account.

With `rigctld` set, text is sent with the radio's own keyer instead of `aplay`:

- The radio must be in CW/CWR mode with full break-in, and Hamlib must support
  the needed keyer commands.
- The speed is the one set on the radio. Do not change it during a message.
- The message is sent to the radio's keyer in chunks of at most 25
  characters (the IC-7300 buffer holds about 30). After each chunk the program
  waits for the keyer to finish, with a short gap of 4 dots between words. The
  screen shows each character when the keyer reaches it.
- If CAT or `rigctld` stops responding, the radio may keep sending text that
  is already queued. Keep the radio's physical controls within reach and check
  mode, frequency and load before transmitting.
- `rigctld` does not authenticate clients: do not expose it to untrusted
  networks.
- This integration has not been verified on a real IC-7300.

#### Troubleshooting: USB drops when transmitting

If the radio disappears from the computer as soon as you transmit (`rigctld`
times out and `/dev/serial/by-id/` loses the radio) and only a power cycle or
a reboot brings it back, the kernel log shows something like:

```text
usb usb1-port4: disabled by hub (EMI?), re-enabling...
cp210x ttyUSB0: cp210x converter now disconnected
usb 1-4: Device not responding to setup address
```

This is radio-frequency interference from the transmitter getting into the USB
cable or the computer, not a bug in cwvista: a program cannot make the kernel
disable a USB port. It was seen with the IC-7300 at full power and solved by
**reducing the transmit power**. If you need more power, put ferrite chokes on
the USB cable (near the radio) and on the coax, keep the antenna and cables
away from the computer, and use a short shielded USB cable plugged directly
into the computer, without a hub. To recover without rebooting, switch the
radio off, unplug and replug the USB cable, then restart `rigctld`.

