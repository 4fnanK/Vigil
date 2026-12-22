//! The look of the setup console: a framed header, numbered steps, aligned `label  value` rows,
//! coloured status marks and a numbered menu. Colours are ANSI (VT) sequences, switched on only
//! when the console accepts them ([`init_console`]); otherwise — and always in tests — the same
//! text comes out plain. Only characters of the WGL4 set are used (`─ │ ┌ ┐ └ ┘ ● √ × · ►`), which
//! every console font (Consolas, Lucida Console, Cascadia) has.

use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::System::Console::{
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE, SetConsoleMode,
    SetConsoleTitleW,
};

use crate::util::win::wide;

static COLOR: AtomicBool = AtomicBool::new(false);

/// Width of the framed header and the rules (characters).
pub(crate) const WIDTH: usize = 66;
/// Width of the label column of [`row`].
const LABEL_WIDTH: usize = 16;

/// Title the console window and switch colours on when the console supports VT sequences
/// (Windows 10 1511+). Output redirected to a file or pipe stays plain.
pub(crate) fn init_console(title: &str) {
    let t = wide(title);
    // SAFETY: standard handle and console mode calls on our own console; failures only mean
    // "no colours" (not a console, or an old console host).
    unsafe {
        SetConsoleTitleW(t.as_ptr());
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0u32;
        if !h.is_null()
            && GetConsoleMode(h, &mut mode) != 0
            && SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
        {
            COLOR.store(true, Ordering::Relaxed);
        }
    }
}

fn paint(code: &str, s: &str) -> String {
    if COLOR.load(Ordering::Relaxed) { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
}

pub(crate) fn bold(s: &str) -> String {
    paint("1", s)
}

pub(crate) fn accent(s: &str) -> String {
    paint("1;36", s)
}

pub(crate) fn green(s: &str) -> String {
    paint("32", s)
}

pub(crate) fn yellow(s: &str) -> String {
    paint("33", s)
}

pub(crate) fn red(s: &str) -> String {
    paint("31", s)
}

pub(crate) fn dim(s: &str) -> String {
    paint("90", s)
}

/// Colour of a state dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Good,
    Warn,
    Bad,
    Neutral,
}

/// `● text` with the dot coloured by `tone`.
pub(crate) fn dot(tone: Tone, text: &str) -> String {
    let d = match tone {
        Tone::Good => green("●"),
        Tone::Warn => yellow("●"),
        Tone::Bad => red("●"),
        Tone::Neutral => dim("●"),
    };
    format!("{d} {text}")
}

/// The framed header: product and version on the first line, `subtitle` below.
pub(crate) fn banner(title: &str, subtitle: &str) -> String {
    let inner = WIDTH - 2;
    let left = format!("  VIGIL  ·  {title}");
    let right = format!("v{}  ", crate::VERSION);
    let gap = inner.saturating_sub(left.chars().count() + right.chars().count()).max(1);
    let line1 = format!("{}{}{}", accent(&left), " ".repeat(gap), dim(&right));
    let sub = format!("  {subtitle}");
    let line2 = format!("{sub}{}", " ".repeat(inner.saturating_sub(sub.chars().count())));
    let rule = "─".repeat(inner);
    format!("\n  ┌{rule}┐\n  │{line1}│\n  │{}│\n  └{rule}┘", dim(&line2))
}

/// A step heading: `STEP 2 OF 5  ·  Telegram bot` over a rule.
pub(crate) fn step(n: u32, total: u32, title: &str) -> String {
    let head = format!("STEP {n} OF {total}");
    format!("\n  {}  ·  {}\n  {}", accent(&head), bold(title), dim(&"─".repeat(WIDTH)))
}

/// A section heading without a number.
pub(crate) fn section(title: &str) -> String {
    format!("\n  {}\n  {}", bold(title), dim(&"─".repeat(WIDTH)))
}

/// `    Label         value` (the label column is padded; long labels push the value right).
pub(crate) fn row(label: &str, value: &str) -> String {
    let pad = LABEL_WIDTH.saturating_sub(label.chars().count()).max(1);
    format!("    {}{}{value}", dim(label), " ".repeat(pad))
}

/// `  √  text` (done).
pub(crate) fn done(text: &str) -> String {
    format!("  {}  {text}", green("√"))
}

/// `  !  text` (needs attention, setup goes on).
pub(crate) fn warn(text: &str) -> String {
    format!("  {}  {text}", yellow("!"))
}

/// `  ×  text` (failed).
pub(crate) fn fail(text: &str) -> String {
    format!("  {}  {text}", red("×"))
}

/// An indented, dimmed explanation (several lines allowed).
pub(crate) fn note(text: &str) -> String {
    text.lines().map(|l| format!("     {}", dim(l))).collect::<Vec<_>>().join("\n")
}

/// `    [1]  label` (a numbered choice).
pub(crate) fn choice(key: &str, label: &str) -> String {
    format!("    {}  {label}", accent(&format!("[{key}]")))
}

/// The prompt in front of the input: `  ► text `.
pub(crate) fn prompt(text: &str) -> String {
    format!("\n  {} {text} ", accent("►"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_layout() {
        // Tests never switch colours on: the text is exactly what a plain console shows.
        let b = banner("Setup", "Sign-in alerts and remote control through Telegram");
        let lines: Vec<&str> = b.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 4);
        assert!(lines.iter().all(|l| l.chars().count() == WIDTH + 2), "{b}");
        assert!(lines[1].contains("VIGIL  ·  Setup") && lines[1].contains(crate::VERSION));
        assert_eq!(row("Service", "x"), format!("    Service{}x", " ".repeat(9)));
        assert_eq!(row("Telegram users", "x"), "    Telegram users  x");
        assert!(row("A very long label here", "x").contains("here x"));
        assert_eq!(choice("1", "Status"), "    [1]  Status");
        assert_eq!(done("ok"), "  √  ok");
        assert_eq!(dot(Tone::Good, "Running"), "● Running");
        assert!(step(2, 5, "Telegram bot").contains("STEP 2 OF 5  ·  Telegram bot"));
        assert_eq!(note("a\nb"), "     a\n     b");
    }
}
