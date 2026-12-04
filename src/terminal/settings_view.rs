use super::*;
use crate::settings::{Kind, Outcome, Settings};
use crate::tuning::Key;

const KEY_WIDTH: usize = 15;

impl Display {
    /// Replaces the normal screen with the settings screen.
    pub fn open_settings(&mut self, settings: Settings) -> io::Result<()> {
        self.settings = Some(settings);
        self.draw()
    }

    pub fn settings_active(&self) -> bool {
        self.settings.is_some()
    }

    /// Sends a key to the settings screen; it goes away once closed or saved.
    pub fn settings_key(&mut self, key: Key) -> io::Result<Outcome> {
        let Some(settings) = &mut self.settings else {
            return Ok(Outcome::Closed);
        };
        let outcome = settings.handle(key);
        if !matches!(outcome, Outcome::Continue) {
            self.settings = None;
        }
        self.draw()?;
        Ok(outcome)
    }

    pub(super) fn render_settings(
        &self,
        output: &mut impl Write,
        settings: &Settings,
        columns: usize,
        rows: usize,
    ) -> io::Result<()> {
        write!(output, "\x1b[H\x1b[2J")?;
        let title = if settings.first_run() {
            "╭─ SETTINGS · first start "
        } else {
            "╭─ SETTINGS "
        };
        let mut line = StatusLine::new(output, columns);
        line.write(title, style::ACCENT)?;
        line.write(&format!("{} ", settings.path().display()), style::MUTED)?;
        let used =
            title.chars().count() + settings.path().display().to_string().chars().count() + 1;
        line.write(&"─".repeat(columns.saturating_sub(used)), style::BORDER)?;

        let visible = rows.saturating_sub(3).max(1);
        let fields = settings.fields();
        let first = settings
            .selected()
            .saturating_sub(visible - 1)
            .min(fields.len().saturating_sub(visible));
        for (row, (index, field)) in fields
            .iter()
            .enumerate()
            .skip(first)
            .take(visible)
            .enumerate()
        {
            write!(output, "\x1b[{};1H", row + 2)?;
            let selected = index == settings.selected();
            let enabled = settings.enabled(index);
            let editing = selected.then(|| settings.editing()).flatten();
            let mut line = StatusLine::new(output, columns);
            line.write(
                if selected { "▸ " } else { "  " },
                if selected {
                    style::TRANSMIT
                } else {
                    style::RESET
                },
            )?;
            line.write(
                &format!(
                    "{:<KEY_WIDTH$}",
                    format!(
                        "{}{}",
                        field.label(),
                        if field.required() && enabled {
                            " *"
                        } else {
                            ""
                        }
                    )
                ),
                if selected {
                    style::ACCENT
                } else {
                    style::LABEL
                },
            )?;
            if let Some(buffer) = editing {
                line.write(buffer, style::OK)?;
                line.write("█", style::OK)?;
            } else if !enabled {
                line.write(
                    &format!(
                        "{}  (needs {})",
                        field.value,
                        field.requires.unwrap_or_default()
                    ),
                    style::MUTED,
                )?;
            } else if field.kind == Kind::Bool {
                let on = field.value == "true";
                line.write(
                    if on { "[x] on" } else { "[ ] off" },
                    if on { style::OK } else { style::MUTED },
                )?;
            } else if field.value.is_empty() {
                line.write("(not set)", style::MUTED)?;
            } else {
                line.write(&field.value, style::BOLD)?;
            }
        }

        write!(output, "\x1b[{};1H", rows.saturating_sub(1).max(2))?;
        let mut line = StatusLine::new(output, columns);
        match settings.message() {
            Some((true, text)) => line.write(text, style::ERROR)?,
            Some((false, text)) => line.write(text, style::OK)?,
            None => line.write(fields[settings.selected()].hint, style::HINT)?,
        }
        write!(output, "\x1b[{};1H", rows.max(3))?;
        let footer = if settings.editing().is_some() {
            "╰─ type · Enter confirm · Esc cancel"
        } else {
            "╰─ * required · ↑↓ select · Enter edit/toggle · S save · Esc close · restart to apply"
        };
        StatusLine::new(output, columns).write(footer, style::BORDER)
    }
}
